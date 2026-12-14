use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::Context;
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{
    ApiError, App, Result, blocking, now, read_json,
    store::{FirmwareStatus, StagedRelease},
};

const MAX_ENVELOPE: usize = 1024;
const MAX_MANIFEST: usize = 512;
const MIN_IMAGE: usize = 304;
const MAX_IMAGE: usize = 0x180000;
const MAX_UPLOAD: usize = 4 + MAX_ENVELOPE + MAX_IMAGE;
const BINARY: &str = "application/octet-stream";
const IMAGE_ROUTE: &str = "/api/device/firmware/images/";
const OPERATOR_PREFIX: &str = "wp_ota_";

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/device/firmware/manifest", get(active_manifest))
        .route("/api/device/firmware/images/{digest}", get(active_image))
        .route("/api/device/firmware/status", post(receiver_status))
        .route("/api/operator/firmware/releases", put(stage_release))
        .route(
            "/api/operator/firmware/active/{sequence}",
            put(activate_release),
        )
        .route("/api/operator/firmware/active", delete(withdraw_release))
}

pub struct Hosting {
    images: PathBuf,
    public_key: [u8; 32],
    operator_digest: Option<[u8; 32]>,
    upload_slot: Semaphore,
}

impl Hosting {
    pub fn from_environment(data_dir: &FsPath) -> anyhow::Result<Option<Self>> {
        let public_key = env::var_os("WARMPOST_FIRMWARE_PUBLIC_KEY");
        let operator = env::var_os("WARMPOST_OTA_OPERATOR_TOKEN");
        let Some(public_key) = public_key else {
            anyhow::ensure!(
                operator.is_none(),
                "WARMPOST_OTA_OPERATOR_TOKEN requires WARMPOST_FIRMWARE_PUBLIC_KEY"
            );
            return Ok(None);
        };
        let public_key = public_key
            .to_str()
            .and_then(hex_array)
            .context("WARMPOST_FIRMWARE_PUBLIC_KEY must contain 64 lowercase hex digits")?;
        let operator = operator
            .as_deref()
            .map(|value| {
                value
                    .to_str()
                    .context("WARMPOST_OTA_OPERATOR_TOKEN must be ASCII")
            })
            .transpose()?;
        Self::new(data_dir, public_key, operator).map(Some)
    }

    pub(crate) fn new(
        data_dir: &FsPath,
        public_key: [u8; 32],
        operator: Option<&str>,
    ) -> anyhow::Result<Self> {
        let operator_digest = operator
            .map(|token| {
                anyhow::ensure!(
                    token.strip_prefix(OPERATOR_PREFIX).is_some_and(|tail| is_hex(tail, 64)),
                    "WARMPOST_OTA_OPERATOR_TOKEN must contain wp_ota_ followed by 64 lowercase hex digits"
                );
                Ok(Sha256::digest(token).into())
            })
            .transpose()?;
        let directory = data_dir.join("firmware");
        let images = directory.join("images");
        fs::create_dir_all(&images).context("could not create the firmware image directory")?;
        sync_directory(&directory).context("could not persist the firmware image directory")?;
        sync_directory(data_dir).context("could not persist the firmware data directory")?;
        Ok(Self {
            images,
            public_key,
            operator_digest,
            upload_slot: Semaphore::new(1),
        })
    }

    fn require_operator(&self, headers: &HeaderMap) -> Result<()> {
        let credential = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "))
            .filter(|value| value.starts_with(OPERATOR_PREFIX.as_bytes()));
        if let (Some(credential), Some(expected)) = (credential, self.operator_digest) {
            let supplied: [u8; 32] = Sha256::digest(credential).into();
            if bool::from(expected.ct_eq(&supplied)) {
                return Ok(());
            }
        }
        Err(operator_unauthorised())
    }

    fn open_image(&self, release: &StagedRelease) -> io::Result<File> {
        let file = File::open(self.images.join(&release.digest))?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() != u64::from(release.image_size) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "firmware image length mismatch",
            ));
        }
        Ok(file)
    }

    fn verify_image(release: &StagedRelease, mut file: File) -> io::Result<()> {
        let mut digest = Sha256::new();
        let mut buffer = [0; 16384];
        loop {
            let length = file.read(&mut buffer)?;
            if length == 0 {
                break;
            }
            digest.update(&buffer[..length]);
        }
        if hex::encode(digest.finalize()) != release.digest {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "firmware image digest mismatch",
            ));
        }
        Ok(())
    }

    fn persist_image(&self, release: &StagedRelease, image: &[u8]) -> io::Result<()> {
        match self.open_image(release) {
            Ok(file) => Self::verify_image(release, file)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let temporary = self.images.join(format!(".{}.upload", Uuid::new_v4()));
                let mut file = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&temporary)?;
                let result = (|| {
                    file.write_all(image)?;
                    file.sync_all()?;
                    // A file named by its digest is installed once and is never replaced.
                    fs::hard_link(&temporary, self.images.join(&release.digest))
                })();
                drop(file);
                let cleanup = fs::remove_file(&temporary);
                result?;
                cleanup?;
            }
            Err(error) => return Err(error),
        }
        sync_directory(&self.images)
    }
}

fn sync_directory(path: &FsPath) -> io::Result<()> {
    #[cfg(unix)]
    return File::open(path)?.sync_all();
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

fn operator_unauthorised() -> ApiError {
    ApiError::unauthorised("Firmware operator authentication required.")
}

fn operator<'a>(app: &'a App, headers: &HeaderMap) -> Result<&'a Hosting> {
    let hosting = app.firmware.as_ref().ok_or_else(operator_unauthorised)?;
    hosting.require_operator(headers)?;
    Ok(hosting)
}

fn is_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn hex_array<const N: usize>(value: &str) -> Option<[u8; N]> {
    if !is_hex(value, N * 2) {
        return None;
    }
    let mut bytes = [0; N];
    hex::decode_to_slice(value, &mut bytes).ok()?;
    Some(bytes)
}

fn valid_version(version: &str) -> bool {
    (1..=31).contains(&version.len())
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<'a> {
    manifest: &'a str,
    signature: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest<'a> {
    build: &'a str,
    kind: &'a str,
    schema: u8,
    sequence: u32,
    sha256: &'a str,
    size: u32,
    target: &'a str,
    url: &'a str,
    version: &'a str,
}

fn invalid_release() -> ApiError {
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "The firmware release is invalid.",
    )
}

fn verify_envelope(envelope_bytes: &[u8], public_key: &[u8; 32]) -> Result<StagedRelease> {
    if !(1..=MAX_ENVELOPE).contains(&envelope_bytes.len()) {
        return Err(invalid_release());
    }
    let envelope: Envelope<'_> =
        serde_json::from_slice(envelope_bytes).map_err(|_| invalid_release())?;
    let manifest_bytes = URL_SAFE_NO_PAD
        .decode(envelope.manifest)
        .map_err(|_| invalid_release())?;
    if manifest_bytes.len() > MAX_MANIFEST {
        return Err(invalid_release());
    }
    let signature = hex_array::<64>(envelope.signature).ok_or_else(invalid_release)?;
    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(&manifest_bytes, &signature)
        .map_err(|_| invalid_release())?;
    let manifest: Manifest<'_> =
        serde_json::from_slice(&manifest_bytes).map_err(|_| invalid_release())?;
    if manifest.schema != 1
        || manifest.target != "esp32s3"
        || manifest.kind != "esp-app"
        || manifest.sequence == 0
        || !valid_version(manifest.version)
        || !is_hex(manifest.build, 40)
        || !is_hex(manifest.sha256, 64)
        || manifest.url.strip_prefix(IMAGE_ROUTE) != Some(manifest.sha256)
        || !(MIN_IMAGE..=MAX_IMAGE).contains(&(manifest.size as usize))
    {
        return Err(invalid_release());
    }
    Ok(StagedRelease {
        sequence: manifest.sequence,
        digest: manifest.sha256.into(),
        image_size: manifest.size,
        envelope: envelope_bytes.to_vec(),
    })
}

fn verify_bundle<'a>(body: &'a [u8], public_key: &[u8; 32]) -> Result<(StagedRelease, &'a [u8])> {
    let (envelope_length, bundle) = body.split_first_chunk::<4>().ok_or_else(invalid_release)?;
    let envelope_length = u32::from_be_bytes(*envelope_length) as usize;
    let (envelope_bytes, image) = bundle
        .split_at_checked(envelope_length)
        .ok_or_else(invalid_release)?;
    let release = verify_envelope(envelope_bytes, public_key)?;
    if image.len() != release.image_size as usize
        || hex::encode(Sha256::digest(image)) != release.digest
    {
        return Err(invalid_release());
    }
    Ok((release, image))
}

async fn stage_release(State(app): State<Arc<App>>, request: Request) -> Result<StatusCode> {
    let hosting = operator(&app, request.headers())?;
    if request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        != Some(BINARY)
    {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Send a binary firmware bundle.",
        ));
    }
    let _upload = hosting
        .upload_slot
        .try_acquire()
        .map_err(|_| ApiError::limited("A release upload is already in progress."))?;
    let bytes = tokio::time::timeout(
        Duration::from_secs(25),
        to_bytes(request.into_body(), MAX_UPLOAD),
    )
    .await
    .map_err(|_| {
        ApiError::new(
            StatusCode::REQUEST_TIMEOUT,
            "The firmware upload took too long.",
        )
    })?
    .map_err(|_| {
        ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The firmware upload is too large.",
        )
    })?;
    let app = app.clone();
    blocking(move || {
        let hosting = app.firmware.as_ref().ok_or_else(operator_unauthorised)?;
        let (release, image) = verify_bundle(&bytes, &hosting.public_key)?;
        app.store.stage_firmware(&release, || {
            hosting
                .persist_image(&release, image)
                .map_err(storage_error)
        })
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn activate_release(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(sequence): Path<u32>,
) -> Result<StatusCode> {
    operator(&app, &headers)?;
    blocking(move || {
        let hosting = app.firmware.as_ref().ok_or_else(operator_unauthorised)?;
        app.store.activate_firmware(sequence, |release| {
            if verify_envelope(&release.envelope, &hosting.public_key)? != *release {
                return Err(invalid_release());
            }
            let file = hosting.open_image(release).map_err(storage_error)?;
            Hosting::verify_image(release, file).map_err(storage_error)
        })
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn withdraw_release(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<StatusCode> {
    operator(&app, &headers)?;
    blocking(move || app.store.withdraw_firmware()).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn storage_error(error: io::Error) -> ApiError {
    eprintln!("Firmware storage error: {error}");
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "Firmware storage is temporarily unavailable.",
    )
}

fn binary_response(body: Body, length: u64) -> Result<Response> {
    let mut response = Response::new(body);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        BINARY.parse().map_err(|_| ApiError::internal())?,
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        length
            .to_string()
            .parse()
            .map_err(|_| ApiError::internal())?,
    );
    Ok(response)
}

async fn active_manifest(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Response> {
    let token = app.auth.device_token(&headers)?.to_owned();
    let release = blocking(move || {
        app.store.device_printer(&token, now())?;
        let Some(hosting) = &app.firmware else {
            return Ok(None);
        };
        let release = app.store.active_firmware()?;
        if let Some(release) = &release {
            hosting.open_image(release).map_err(storage_error)?;
        }
        Ok(release)
    })
    .await?;
    let Some(release) = release else {
        return Ok(StatusCode::NO_CONTENT.into_response());
    };
    let size = release.envelope.len() as u64;
    binary_response(Body::from(release.envelope), size)
}

async fn active_image(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(digest): Path<String>,
) -> Result<Response> {
    let token = app.auth.device_token(&headers)?.to_owned();
    let (file, size) = blocking(move || {
        app.store.device_printer(&token, now())?;
        let missing = || ApiError::missing("This firmware image is not currently offered.");
        let hosting = app.firmware.as_ref().ok_or_else(missing)?;
        let release = app
            .store
            .active_firmware()?
            .filter(|release| release.digest == digest)
            .ok_or_else(missing)?;
        let file = hosting.open_image(&release).map_err(storage_error)?;
        Ok((file, u64::from(release.image_size)))
    })
    .await?;
    let file = tokio::fs::File::from_std(file);
    binary_response(
        Body::from_stream(ReaderStream::with_capacity(file, 16384)),
        size,
    )
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ReceiverContact {
    Status(FirmwareStatus),
    Health(HealthPing),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HealthPing {}

async fn receiver_status(State(app): State<Arc<App>>, request: Request) -> Result<StatusCode> {
    let token = app.auth.device_token(request.headers())?.to_owned();
    let store = app.store.clone();
    let device = blocking(move || store.device_printer(&token, now())).await?;
    let ReceiverContact::Status(report) = read_json(request, 512).await? else {
        return Ok(StatusCode::NO_CONTENT);
    };
    if !valid_version(&report.installed_version)
        || report.attempted_sequence == Some(0)
        || report.attempted_sequence.is_some() != report.attempted_version.is_some()
        || report
            .attempted_version
            .as_deref()
            .is_some_and(|version| !valid_version(version))
        || (report.attempted_sequence.is_some() && report.outcome.is_none())
        || report
            .watchdog_event_id
            .as_deref()
            .is_some_and(|id| !valid_watchdog_event_id(id))
        || report
            .last_reset_reason
            .as_deref()
            .is_some_and(|reason| !valid_watchdog_label(reason))
        || report
            .last_progress_stage
            .as_deref()
            .is_some_and(|stage| !valid_watchdog_label(stage))
        || (report.watchdog_event_id.is_some()
            && (report.last_reset_reason.is_none() || report.last_progress_stage.is_none()))
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "The firmware status is invalid.",
        ));
    }
    blocking(move || app.store.record_firmware(&device, report, now())).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn valid_watchdog_event_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_watchdog_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 48
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}
