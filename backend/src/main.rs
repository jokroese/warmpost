mod auth;
mod firmware;
mod store;

use std::{
    env,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{ConnectInfo, Path, Query, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::stream;
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tokio::sync::{Semaphore, watch};
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

use auth::{Auth, KeyedRateLimit, RateLimit, Session};
use store::{ReportState, Store};
use warmpost_renderer as render;

type Result<T> = std::result::Result<T, ApiError>;
const MAX_RASTER_BODY: usize = 110 * 1024;
const SMALL_BODY: usize = 8192;

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    detail: &'static str,
}

impl ApiError {
    const fn new(status: StatusCode, detail: &'static str) -> Self {
        Self { status, detail }
    }

    fn unauthorised(detail: &'static str) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, detail)
    }

    fn forbidden(detail: &'static str) -> Self {
        Self::new(StatusCode::FORBIDDEN, detail)
    }

    fn missing(detail: &'static str) -> Self {
        Self::new(StatusCode::NOT_FOUND, detail)
    }

    fn conflict(detail: &'static str) -> Self {
        Self::new(StatusCode::CONFLICT, detail)
    }

    fn limited(detail: &'static str) -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, detail)
    }

    fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Warmpost could not complete this request.",
        )
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.detail)
    }
}

impl std::error::Error for ApiError {}

impl From<rusqlite::Error> for ApiError {
    fn from(error: rusqlite::Error) -> Self {
        // SQL text is static and user inputs are bound parameters.
        eprintln!("SQLite error: {error}");
        Self::internal()
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct ErrorBody {
            detail: &'static str,
        }
        (
            self.status,
            Json(ErrorBody {
                detail: self.detail,
            }),
        )
            .into_response()
    }
}

struct App {
    store: Store,
    auth: Auth,
    firmware: Option<firmware::Hosting>,
    render_rate: RateLimit,
    preview_account_rate: KeyedRateLimit,
    pairing_rate: RateLimit,
    pairing_address_rate: KeyedRateLimit,
    render_slots: Arc<Semaphore>,
    shutdown: watch::Sender<bool>,
}

impl App {
    fn new(store: Store, auth: Auth, firmware: Option<firmware::Hosting>) -> Self {
        let (shutdown, _) = watch::channel(false);
        Self::with_shutdown(store, auth, firmware, shutdown)
    }

    fn with_shutdown(
        store: Store,
        auth: Auth,
        firmware: Option<firmware::Hosting>,
        shutdown: watch::Sender<bool>,
    ) -> Self {
        Self {
            store,
            auth,
            firmware,
            render_rate: RateLimit::per_minute(600),
            preview_account_rate: KeyedRateLimit::per_minute(60, 4096),
            pairing_rate: RateLimit::per_minute(120),
            pairing_address_rate: KeyedRateLimit::per_minute(30, 4096),
            render_slots: Arc::new(Semaphore::new(2)),
            shutdown,
        }
    }
}

#[derive(Deserialize)]
struct LoginQuery {
    invite: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submit {
    preview_id: String,
    #[serde(default)]
    printer_ids: Vec<String>,
    #[serde(default)]
    recipient_ids: Vec<String>,
    #[serde(default)]
    all: bool,
    idempotency_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateGrant {
    allowed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteAccount {
    subject: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeliveryQuery {
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreatePrinter {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdatePrinter {
    name: Option<String>,
    enabled: Option<bool>,
}

#[derive(Serialize)]
struct PrinterWithToken {
    #[serde(flatten)]
    printer: store::Printer,
    token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    sha256: String,
    state: ReportState,
}

#[derive(Serialize)]
struct PreviewId {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewUpload {
    version: u8,
    height: u32,
    raster: String,
}

fn router(app: Arc<App>, static_dir: PathBuf) -> Router {
    Router::new()
        .route("/healthz", get(ready))
        .route("/api/internal/delete-account", post(delete_account))
        .route("/api/session", get(current_session).delete(logout))
        .route("/api/auth/login", get(legacy_sign_in))
        .route("/api/auth/callback", get(legacy_sign_in))
        .route("/api/auth/signup", get(legacy_sign_in))
        .route("/api/auth/email", get(legacy_sign_in))
        .route("/api/auth/account", get(legacy_sign_in))
        .route("/api/connections", get(connections))
        .route("/api/receiving", get(receiving).put(set_receiving))
        .route("/api/invitations/{token}", get(inspect_invitation))
        .route("/api/invitations/{token}/accept", post(accept_invitation))
        .route("/api/previews", post(create_preview))
        .route("/api/previews/{image}", get(preview_png))
        .route("/api/jobs", get(recent).post(submit))
        .route("/api/jobs/{id}/cancel", post(cancel))
        .route("/api/jobs/{id}/resolve", post(resolve))
        .route("/api/printers", get(printers).post(create_printer))
        .route(
            "/api/printers/{id}",
            axum::routing::patch(update_printer).delete(delete_printer),
        )
        .route(
            "/api/printers/{id}/settings",
            get(printer_settings).put(update_printer_settings),
        )
        .route("/api/invitations", get(invitations).post(create_invitation))
        .route("/api/invitations/{token}/cancel", post(cancel_invitation))
        .route("/api/senders", get(grants))
        .route("/api/senders/{account}", axum::routing::patch(update_grant))
        .route("/api/printers/{id}/rotate", post(rotate_printer))
        .route("/api/receiver-setups", post(create_receiver_setup))
        .route(
            "/api/receiver-setups/{id}",
            get(receiver_setup).delete(cancel_receiver_setup),
        )
        .route("/api/device/setup", post(redeem_receiver_setup))
        .route("/api/device/pair", post(register_receiver_pairing))
        .route("/api/device/pair/status", post(receiver_pairing_status))
        .route(
            "/api/receiver-pairings/lookup",
            post(lookup_receiver_pairing),
        )
        .route("/api/receiver-pairings/claim", post(claim_receiver_pairing))
        .route("/api/device/claim", post(claim))
        .route("/api/device/events", get(device_events))
        .route("/api/device/jobs/{id}/report", post(report))
        .route("/api/device/jobs/{id}/status", post(delivery_status))
        .merge(firmware::routes())
        .route_service("/", ServeFile::new(static_dir.join("index.html")))
        .nest_service("/assets", ServeDir::new(static_dir.join("assets")))
        .layer(middleware::from_fn(response_headers))
        .with_state(app)
}

async fn response_headers(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let static_asset = path.starts_with("/assets/");
    let firmware_artifact = path.starts_with("/api/device/firmware/");
    let mut response = next.run(request).await;
    let cache_asset = static_asset && response.status().is_success();
    let headers = response.headers_mut();
    for (name, value) in [
        (
            "cache-control",
            if cache_asset {
                "public, max-age=31536000, immutable"
            } else if firmware_artifact {
                "no-store, no-transform"
            } else {
                "no-store"
            },
        ),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
        (
            "content-security-policy",
            "default-src 'self'; img-src 'self' blob: data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
        ),
    ] {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    response
}

async fn read_json<T: DeserializeOwned>(request: Request, limit: usize) -> Result<T> {
    let json = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
    if !json {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Send a JSON request.",
        ));
    }
    let bytes = tokio::time::timeout(
        Duration::from_secs(20),
        to_bytes(request.into_body(), limit),
    )
    .await
    .map_err(|_| ApiError::new(StatusCode::REQUEST_TIMEOUT, "The upload took too long."))?
    .map_err(|_| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "This request is too large."))?;
    Json::<T>::from_bytes(&bytes)
        .map(|Json(value)| value)
        .map_err(|_| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "The request data is invalid.",
            )
        })
}

async fn blocking<T: Send + 'static>(
    task: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(task).await.map_err(|error| {
        eprintln!("Server task failed: {error}");
        ApiError::internal()
    })?
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after 1970")
        .as_secs() as i64
}

fn client_address_key(headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
    let proxy_address = peer
        .filter(|address| address.ip().is_loopback())
        .and_then(|_| headers.get("x-warmpost-client-ip"))
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<IpAddr>().ok());
    proxy_address
        .or_else(|| peer.map(|address| address.ip()))
        .map_or_else(|| "unknown".to_owned(), |address| address.to_string())
}

fn canonical_id(value: &str, missing_detail: &'static str) -> Result<String> {
    if Uuid::parse_str(value).is_ok_and(|id| id.hyphenated().to_string() == value) {
        return Ok(value.to_owned());
    }
    Err(ApiError::missing(missing_detail))
}

async fn ready(State(app): State<Arc<App>>) -> StatusCode {
    match blocking(move || app.store.ready()).await {
        Ok(()) => StatusCode::OK,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn delete_account(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    request: Request,
) -> Result<StatusCode> {
    let authenticated = headers
        .get("x-warmpost-internal-secret")
        .is_some_and(|secret| app.auth.verify_internal_secret(secret.as_bytes()));
    if !authenticated {
        return Err(ApiError::unauthorised(
            "Request could not be authenticated.",
        ));
    }
    let DeleteAccount { subject } = read_json(request, SMALL_BODY).await?;
    if subject.is_empty()
        || subject.len() > 255
        || !subject.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "The account deletion request is invalid.",
        ));
    }
    blocking(move || app.store.delete_identity(auth::ISSUER, &subject, now())).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn authenticate(app: &App, headers: &HeaderMap, mutation: bool) -> Result<Session> {
    let verified = app.auth.verify(headers).await?;
    if mutation {
        app.auth.check_csrf(headers, &verified.csrf_token)?;
    }
    let store = app.store.clone();
    let account = blocking(move || {
        store.upsert_identity(auth::ISSUER, &verified.subject, &verified.account_name)
    })
    .await?;
    Ok(Session {
        csrf_token: verified.csrf_token,
        account_id: account.id,
        account_name: account.name,
    })
}

async fn legacy_sign_in(Query(query): Query<LoginQuery>) -> Redirect {
    match query
        .invite
        .filter(|token| validate_invitation_token(token).is_ok())
    {
        Some(token) => Redirect::to(&format!("/?invite={token}")),
        None => Redirect::to("/"),
    }
}

async fn current_session(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Json<Session>> {
    Ok(Json(authenticate(&app, &headers, false).await?))
}

async fn logout(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<impl IntoResponse> {
    let verified = app.auth.verify(&headers).await?;
    app.auth.check_csrf(&headers, &verified.csrf_token)?;
    let cookies = app.auth.sign_out(&headers).await?;
    Ok((StatusCode::NO_CONTENT, cookies))
}

async fn create_preview(State(app): State<Arc<App>>, request: Request) -> Result<Json<PreviewId>> {
    let session = authenticate(&app, request.headers(), true).await?;
    app.render_rate
        .check("Too many previews. Try again in a minute.")?;
    app.preview_account_rate.check(
        &session.account_id,
        "Too many previews. Try again in a minute.",
    )?;
    let slot = app
        .render_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::limited("The renderer is busy. Try again shortly."))?;
    let upload: PreviewUpload = read_json(request, MAX_RASTER_BODY).await?;
    blocking(move || {
        let _slot = slot;
        if upload.version != render::VERSION {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "The preview version is unsupported. Refresh the page.",
            ));
        }
        if upload.raster.len()
            > render::MAX_ROWS as usize * (render::WIDTH as usize / 8).div_ceil(3) * 4
        {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "The preview raster is too large.",
            ));
        }
        let bytes = STANDARD.decode(&upload.raster).map_err(|_| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "The preview raster is invalid.",
            )
        })?;
        let raster = render::Raster::from_packed(upload.height, bytes)
            .map_err(|message| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, message))?;
        Ok(Json(PreviewId {
            id: app
                .store
                .create_preview(&session.account_id, raster, now())?,
        }))
    })
    .await
}

async fn preview_png(
    State(app): State<Arc<App>>,
    Path(image): Path<String>,
    headers: HeaderMap,
) -> Result<impl IntoResponse> {
    const MISSING: &str = "Preview not found. Make a new preview.";
    let session = authenticate(&app, &headers, false).await?;
    let id = canonical_id(image.strip_suffix(".png").unwrap_or_default(), MISSING)?;
    app.render_rate
        .check("Too many previews. Try again in a minute.")?;
    app.preview_account_rate.check(
        &session.account_id,
        "Too many previews. Try again in a minute.",
    )?;
    let slot = app
        .render_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::limited("The renderer is busy. Try again shortly."))?;
    let png = blocking(move || {
        let _slot = slot;
        let raster = app
            .store
            .raster(&session.account_id, &id, now())?
            .ok_or_else(|| ApiError::missing(MISSING))?;
        raster.preview().map_err(|error| {
            eprintln!("Preview encoding failed: {error}");
            ApiError::internal()
        })
    })
    .await?;
    Ok(([(header::CONTENT_TYPE, "image/png")], png))
}

async fn submit(State(app): State<Arc<App>>, request: Request) -> Result<Json<store::Submission>> {
    let session = authenticate(&app, request.headers(), true).await?;
    let body: Submit = read_json(request, SMALL_BODY).await?;
    let id = canonical_id(&body.preview_id, "Preview not found. Make a new preview.")?;
    canonical_id(&body.idempotency_key, "The submission key is invalid.")?;
    for id in body.printer_ids.iter().chain(body.recipient_ids.iter()) {
        canonical_id(id, "Recipient or printer not found.")?;
    }
    Ok(Json(
        blocking(move || {
            app.store.submit(
                &session.account_id,
                &id,
                &body.recipient_ids,
                &body.printer_ids,
                body.all,
                &body.idempotency_key,
                now(),
            )
        })
        .await?,
    ))
}

fn new_device_token() -> (String, [u8; 32]) {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let token = hex::encode(bytes);
    let digest = Sha256::digest(token.as_bytes()).into();
    (token, digest)
}

async fn printers(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Json<Vec<store::Printer>>> {
    let session = authenticate(&app, &headers, false).await?;
    Ok(Json(
        blocking(move || app.store.printers(&session.account_id)).await?,
    ))
}

async fn create_printer(
    State(app): State<Arc<App>>,
    request: Request,
) -> Result<Json<PrinterWithToken>> {
    let session = authenticate(&app, request.headers(), true).await?;
    let CreatePrinter { name } = read_json(request, SMALL_BODY).await?;
    let (token, digest) = new_device_token();
    let printer = blocking(move || {
        app.store
            .create_printer(&session.account_id, &name, &digest)
    })
    .await?;
    Ok(Json(PrinterWithToken { printer, token }))
}

async fn update_printer(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Json<store::Printer>> {
    let session = authenticate(&app, request.headers(), true).await?;
    let id = canonical_id(&id, "Printer not found.")?;
    let update: UpdatePrinter = read_json(request, SMALL_BODY).await?;
    if update.name.is_none() && update.enabled.is_none() {
        return Err(ApiError::conflict("No printer change was supplied."));
    }
    Ok(Json(
        blocking(move || {
            app.store.update_printer(
                &session.account_id,
                &id,
                update.name.as_deref(),
                update.enabled,
            )
        })
        .await?,
    ))
}

async fn rotate_printer(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Json<PrinterWithToken>> {
    let session = authenticate(&app, request.headers(), true).await?;
    let id = canonical_id(&id, "Printer not found.")?;
    let _: serde_json::Value = read_json(request, SMALL_BODY).await?;
    let (token, digest) = new_device_token();
    let printer = blocking(move || {
        app.store
            .rotate_printer(&session.account_id, &id, &digest, now())
    })
    .await?;
    Ok(Json(PrinterWithToken { printer, token }))
}

async fn recent(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Json<Vec<store::Job>>> {
    let session = authenticate(&app, &headers, false).await?;
    Ok(Json(
        blocking(move || app.store.recent(&session.account_id, now())).await?,
    ))
}

async fn cancel(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>> {
    let session = authenticate(&app, &headers, true).await?;
    let id = canonical_id(&id, "Post not found.")?;
    if !blocking(move || app.store.cancel(&session.account_id, &id, now())).await? {
        return Err(ApiError::conflict("The post can no longer be cancelled."));
    }
    Ok(Json(serde_json::json!({"state": "cancelled"})))
}

async fn resolve(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<store::Job>> {
    let session = authenticate(&app, &headers, true).await?;
    let id = canonical_id(&id, "Post not found.")?;
    Ok(Json(
        blocking(move || app.store.resolve(&session.account_id, &id)).await?,
    ))
}

async fn claim(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Response> {
    let token = app.auth.device_token(&headers)?.to_owned();
    check_device_protocol(&headers)?;
    let printer_id = blocking({
        let store = app.store.clone();
        move || store.device_printer(&token, now())
    })
    .await?;
    let Some(delivery) = blocking(move || app.store.claim(&printer_id, now())).await? else {
        return Ok(StatusCode::NO_CONTENT.into_response());
    };
    let metadata = [
        ("x-delivery-id", delivery.id),
        ("x-delivery-state", delivery.state),
        ("x-raster-version", render::VERSION.to_string()),
        ("x-raster-width", render::WIDTH.to_string()),
        ("x-raster-height", delivery.raster.height.to_string()),
        ("x-raster-sha256", delivery.raster.sha256),
        ("x-expires-at", delivery.expires.to_string()),
        ("x-server-time", now().to_string()),
        ("content-length", delivery.raster.bytes.len().to_string()),
    ];
    let mut response = Response::new(Body::from(delivery.raster.bytes));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    for (name, value) in metadata {
        response.headers_mut().insert(
            HeaderName::from_static(name),
            value.parse().map_err(|_| ApiError::internal())?,
        );
    }
    Ok(response)
}

async fn device_events(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Response> {
    let token = app.auth.device_token(&headers)?.to_owned();
    check_device_protocol(&headers)?;
    let store = app.store.clone();
    let device = blocking(move || store.device_printer(&token, now())).await?;

    // This stream carries hints only. It never claims or authorises a delivery. Check at
    // connection time to close the claim-to-subscribe race, then periodically while idle.
    let events = stream::unfold(
        (
            app.clone(),
            app.shutdown.subscribe(),
            device,
            tokio::time::Instant::now(),
            true,
            false,
            false,
        ),
        |(app, mut shutdown, mut device, mut last_keepalive, mut first_check, done, connected)| async move {
            if done {
                return None;
            }
            if !connected {
                return Some((
                    Ok::<_, std::convert::Infallible>(Bytes::from_static(b": connected\n\n")),
                    (
                        app,
                        shutdown,
                        device,
                        last_keepalive,
                        first_check,
                        false,
                        true,
                    ),
                ));
            }
            loop {
                if !first_check {
                    if shutdown_or_timeout(&mut shutdown, Duration::from_secs(5)).await {
                        return None;
                    }
                }
                first_check = false;

                let store = app.store.clone();
                let available = blocking(move || {
                    let available = store.has_claimable_delivery(&device, now())?;
                    Ok((available, device))
                })
                .await;
                match available {
                    Ok((true, device)) => {
                        return Some((
                            Ok::<_, std::convert::Infallible>(Bytes::from_static(
                                b"event: work\ndata: available\n\n",
                            )),
                            (
                                app,
                                shutdown,
                                device,
                                last_keepalive,
                                first_check,
                                true,
                                true,
                            ),
                        ));
                    }
                    Ok((false, returned_device)) => device = returned_device,
                    Err(_) => return None,
                }

                if tokio::time::Instant::now().duration_since(last_keepalive)
                    >= Duration::from_secs(20)
                {
                    last_keepalive = tokio::time::Instant::now();
                    return Some((
                        Ok(Bytes::from_static(b": keepalive\n\n")),
                        (
                            app,
                            shutdown,
                            device,
                            last_keepalive,
                            first_check,
                            false,
                            true,
                        ),
                    ));
                }
            }
        },
    );
    let mut response = Response::new(Body::from_stream(events));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store, no-transform"),
    );
    response.headers_mut().insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    Ok(response)
}

async fn shutdown_or_timeout(shutdown: &mut watch::Receiver<bool>, duration: Duration) -> bool {
    if *shutdown.borrow() {
        return true;
    }
    tokio::select! {
        result = shutdown.changed() => result.is_err() || *shutdown.borrow(),
        _ = tokio::time::sleep(duration) => *shutdown.borrow(),
    }
}

async fn report(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response> {
    let token = app.auth.device_token(request.headers())?.to_owned();
    check_device_protocol(request.headers())?;
    let printer_id = blocking({
        let store = app.store.clone();
        move || store.device_printer(&token, now())
    })
    .await?;
    let id = canonical_id(&id, "Delivery not found.")?;
    let Report { sha256, state } = read_json(request, SMALL_BODY).await?;
    if sha256.len() != 64
        || !sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ApiError::conflict(
            "The raster digest does not match this delivery.",
        ));
    }
    let outcome = blocking(move || app.store.report_live(&printer_id, &id, &sha256, state)).await?;
    Ok(match outcome {
        store::ReportOutcome::Authorised => (
            StatusCode::NO_CONTENT,
            [("x-warmpost-decision", "authorised")],
        )
            .into_response(),
        store::ReportOutcome::Accepted => StatusCode::NO_CONTENT.into_response(),
        store::ReportOutcome::Deferred => {
            (StatusCode::CONFLICT, [("x-warmpost-decision", "deferred")]).into_response()
        }
        store::ReportOutcome::Cancelled => {
            (StatusCode::GONE, [("x-warmpost-decision", "cancelled")]).into_response()
        }
    })
}

fn validate_invitation_token(token: &str) -> Result<()> {
    if token.len() == 64
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(())
    } else {
        Err(ApiError::missing("Invitation not found."))
    }
}

fn check_device_protocol(headers: &HeaderMap) -> Result<()> {
    if headers
        .get("x-warmpost-protocol")
        .and_then(|v| v.to_str().ok())
        == Some("2")
    {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::UPGRADE_REQUIRED,
            "Update this receiver to protocol 2.",
        ))
    }
}

async fn connections(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Json<Vec<store::Recipient>>> {
    let session = authenticate(&app, &headers, false).await?;
    Ok(Json(
        blocking(move || app.store.connections(&session.account_id)).await?,
    ))
}

async fn inspect_invitation(
    State(app): State<Arc<App>>,
    Path(token): Path<String>,
) -> Result<Json<store::InvitationView>> {
    validate_invitation_token(&token)?;
    Ok(Json(
        blocking(move || app.store.inspect_invitation(&token, now()))
            .await?
            .ok_or_else(|| ApiError::missing("Invitation not found or expired."))?,
    ))
}

async fn accept_invitation(
    State(app): State<Arc<App>>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Result<Json<store::Recipient>> {
    let session = authenticate(&app, &headers, true).await?;
    validate_invitation_token(&token)?;
    Ok(Json(
        blocking(move || {
            app.store
                .accept_invitation_live(&session.account_id, &token)
        })
        .await?,
    ))
}

async fn delete_printer(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode> {
    let session = authenticate(&app, &headers, true).await?;
    let id = canonical_id(&id, "Printer not found.")?;
    blocking(move || app.store.delete_printer(&session.account_id, &id, now())).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn printer_settings(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<store::PrinterPolicy>> {
    let session = authenticate(&app, &headers, false).await?;
    let id = canonical_id(&id, "Printer not found.")?;
    Ok(Json(
        blocking(move || app.store.printer_policy(&session.account_id, &id)).await?,
    ))
}

async fn update_printer_settings(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Json<store::PrinterPolicy>> {
    let session = authenticate(&app, request.headers(), true).await?;
    let id = canonical_id(&id, "Printer not found.")?;
    let policy: store::PrinterPolicy = read_json(request, SMALL_BODY).await?;
    Ok(Json(
        blocking(move || {
            app.store
                .update_printer_policy(&session.account_id, &id, &policy)
        })
        .await?,
    ))
}

async fn receiving(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Json<store::Receiving>> {
    let session = authenticate(&app, &headers, false).await?;
    Ok(Json(
        blocking(move || app.store.receiving(&session.account_id)).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceivingUpdate {
    printer_id: Option<String>,
}

async fn set_receiving(
    State(app): State<Arc<App>>,
    request: Request,
) -> Result<Json<store::Receiving>> {
    let session = authenticate(&app, request.headers(), true).await?;
    let update: ReceivingUpdate = read_json(request, SMALL_BODY).await?;
    if let Some(id) = &update.printer_id {
        canonical_id(id, "Printer not found.")?;
    }
    Ok(Json(
        blocking(move || {
            app.store
                .set_receiving(&session.account_id, update.printer_id.as_deref())
        })
        .await?,
    ))
}

async fn invitations(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Json<Vec<store::Invitation>>> {
    let session = authenticate(&app, &headers, false).await?;
    Ok(Json(
        blocking(move || app.store.invitations(&session.account_id, now())).await?,
    ))
}

async fn create_invitation(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Json<store::CreatedInvitation>> {
    let session = authenticate(&app, &headers, true).await?;
    Ok(Json(
        blocking(move || app.store.create_invitation(&session.account_id, now())).await?,
    ))
}

async fn cancel_invitation(
    State(app): State<Arc<App>>,
    Path(invitation): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode> {
    let session = authenticate(&app, &headers, true).await?;
    let invitation = canonical_id(&invitation, "Invitation not found.")?;
    blocking(move || {
        app.store
            .cancel_invitation(&session.account_id, &invitation, now())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn grants(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Json<Vec<store::Grant>>> {
    let session = authenticate(&app, &headers, false).await?;
    Ok(Json(
        blocking(move || app.store.grants(&session.account_id)).await?,
    ))
}

async fn update_grant(
    State(app): State<Arc<App>>,
    Path(sender): Path<String>,
    request: Request,
) -> Result<Json<store::Grant>> {
    let session = authenticate(&app, request.headers(), true).await?;
    let sender = canonical_id(&sender, "Connection not found.")?;
    let update: UpdateGrant = read_json(request, SMALL_BODY).await?;
    Ok(Json(
        blocking(move || {
            app.store
                .update_grant(&session.account_id, &sender, update.allowed, now())
        })
        .await?,
    ))
}

async fn delivery_status(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response> {
    let token = app.auth.device_token(request.headers())?.to_owned();
    check_device_protocol(request.headers())?;
    let id = canonical_id(&id, "Delivery not found.")?;
    let query: DeliveryQuery = read_json(request, SMALL_BODY).await?;
    let result = blocking(move || {
        let device = app.store.device_printer(&token, now())?;
        match app.store.delivery_state(&device, &id, &query.sha256, now()) {
            Ok(status) => Ok(Some(status)),
            Err(error) if error.status == StatusCode::NOT_FOUND => Ok(None),
            Err(error) => Err(error),
        }
    })
    .await?;
    Ok(match result {
        Some(status) => Json(status).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            [("x-warmpost-decision", "unrelated")],
        )
            .into_response(),
    })
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let required = |key: &str| env::var(key).with_context(|| format!("{key} is required"));
    let origin = required("WARMPOST_ORIGIN")?;
    let auth_url = env::var("WARMPOST_AUTH_URL").unwrap_or_else(|_| "http://127.0.0.1:8000".into());
    let auth = Auth::new(&origin, &required("WARMPOST_SESSION_SECRET")?, &auth_url)?;
    let static_dir =
        env::var_os("WARMPOST_STATIC").map_or_else(|| "frontend/dist".into(), PathBuf::from);
    let data_dir = env::var_os("WARMPOST_DATA").map_or_else(|| ".data".into(), PathBuf::from);
    let mut directory = std::fs::DirBuilder::new();
    directory.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory
        .create(&data_dir)
        .context("could not create the private inbox data directory")?;
    let store = Store::open(data_dir.join("hosted.sqlite3"))?;
    store.cleanup(now())?;
    let firmware = firmware::Hosting::from_environment(&data_dir)?;

    let cleanup_store = store.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(300));
        interval.tick().await;
        loop {
            interval.tick().await;
            let store = cleanup_store.clone();
            if blocking(move || store.cleanup(now())).await.is_err() {
                eprintln!("Inbox cleanup failed; will retry.");
            }
        }
    });

    let bind: SocketAddr = env::var("WARMPOST_BIND")
        .unwrap_or_else(|_| "127.0.0.1:8001".into())
        .parse()
        .context("invalid WARMPOST_BIND socket address")?;
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .context("could not bind server socket")?;
    eprintln!("Warmpost listening on {}", listener.local_addr()?);
    let (shutdown_tx, _) = watch::channel(false);
    axum::serve(
        listener,
        router(
            Arc::new(App::with_shutdown(
                store,
                auth,
                firmware,
                shutdown_tx.clone(),
            )),
            static_dir,
        )
        .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown(shutdown_tx))
    .await?;
    Ok(())
}

async fn shutdown(cancel: watch::Sender<bool>) {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("register SIGTERM handler");
        tokio::select! {
            _ = terminate.recv() => {},
            _ = tokio::signal::ctrl_c() => {},
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
    let _ = cancel.send(true);
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;

    #[tokio::test]
    async fn sse_wait_is_interrupted_when_shutdown_is_signalled() {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut shutdown_rx = shutdown_rx;
        let wait = tokio::spawn(async move {
            shutdown_or_timeout(&mut shutdown_rx, Duration::from_secs(30)).await
        });
        tokio::task::yield_now().await;
        shutdown_tx.send(true).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), wait)
                .await
                .unwrap()
                .unwrap()
        );
    }
}

#[cfg(test)]
mod client_address_tests {
    use super::*;

    #[test]
    fn ignores_forwarded_address_from_non_loopback_peer() {
        let headers = HeaderMap::from_iter([(
            HeaderName::from_static("x-warmpost-client-ip"),
            HeaderValue::from_static("198.51.100.42"),
        )]);
        let peer = Some("203.0.113.9:43100".parse().unwrap());

        assert_eq!(client_address_key(&headers, peer), "203.0.113.9");
    }

    #[test]
    fn trusts_forwarded_address_from_loopback_proxy() {
        let headers = HeaderMap::from_iter([(
            HeaderName::from_static("x-warmpost-client-ip"),
            HeaderValue::from_static("198.51.100.42"),
        )]);
        let peer = Some("127.0.0.1:43100".parse().unwrap());

        assert_eq!(client_address_key(&headers, peer), "198.51.100.42");
    }
}

#[cfg(test)]
mod tests;

async fn create_receiver_setup(
    State(app): State<Arc<App>>,
    request: Request,
) -> Result<Json<store::CreatedReceiverSetup>> {
    let session = authenticate(&app, request.headers(), true).await?;
    let CreatePrinter { name } = read_json(request, SMALL_BODY).await?;
    Ok(Json(
        blocking(move || {
            app.store
                .create_receiver_setup(&session.account_id, &name, now())
        })
        .await?,
    ))
}

async fn receiver_setup(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<store::ReceiverSetup>> {
    let session = authenticate(&app, &headers, false).await?;
    Ok(Json(
        blocking(move || app.store.receiver_setup(&session.account_id, &id, now())).await?,
    ))
}

async fn cancel_receiver_setup(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> Result<StatusCode> {
    let session = authenticate(&app, request.headers(), true).await?;
    blocking(move || {
        app.store
            .cancel_receiver_setup(&session.account_id, &id, now())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RedeemReceiverSetup {
    code: String,
    token: String,
}

async fn redeem_receiver_setup(
    State(app): State<Arc<App>>,
    request: Request,
) -> Result<impl IntoResponse> {
    check_device_protocol(request.headers())?;
    let RedeemReceiverSetup { code, token } = read_json(request, SMALL_BODY).await?;
    let printer = blocking(move || app.store.redeem_receiver_setup(&code, &token, now())).await?;
    Ok(Json(serde_json::json!({
        "id": printer.id,
        "name": printer.name,
        "enabled": printer.enabled,
        "last_contact": printer.last_contact,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PairReceiver {
    claim: String,
}
async fn register_receiver_pairing(
    State(app): State<Arc<App>>,
    request: Request,
) -> Result<Response> {
    check_device_protocol(request.headers())?;
    let token = app.auth.device_token(request.headers())?.to_owned();
    app.pairing_rate
        .check("Receiver setup is busy. Please try again shortly.")?;
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(address)| *address);
    app.pairing_address_rate.check(
        &client_address_key(request.headers(), peer),
        "Receiver setup is busy. Please try again shortly.",
    )?;
    let PairReceiver { claim } = read_json(request, SMALL_BODY).await?;
    blocking(move || app.store.register_receiver_pairing(&token, &claim, now())).await?;
    Ok((
        StatusCode::NO_CONTENT,
        [("x-warmpost-pairing", "registered")],
    )
        .into_response())
}
async fn receiver_pairing_status(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Response> {
    check_device_protocol(&headers)?;
    let token = app.auth.device_token(&headers)?.to_owned();
    let ready = blocking(move || app.store.receiver_pairing_ready(&token, now())).await?;
    Ok((
        if ready {
            StatusCode::OK
        } else {
            StatusCode::ACCEPTED
        },
        [(
            "x-warmpost-pairing",
            if ready { "linked" } else { "waiting" },
        )],
    )
        .into_response())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimReceiverPairing {
    claim: String,
    name: String,
}

async fn claim_receiver_pairing(
    State(app): State<Arc<App>>,
    request: Request,
) -> Result<Json<store::Printer>> {
    let session = authenticate(&app, request.headers(), true).await?;
    let ClaimReceiverPairing { claim: code, name } = read_json(request, SMALL_BODY).await?;
    Ok(Json(
        blocking(move || {
            app.store
                .claim_receiver_pairing(&session.account_id, &code, &name, now())
        })
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LookupReceiverPairing {
    claim: String,
}

async fn lookup_receiver_pairing(
    State(app): State<Arc<App>>,
    request: Request,
) -> Result<Json<Option<store::Printer>>> {
    let session = authenticate(&app, request.headers(), true).await?;
    let LookupReceiverPairing { claim } = read_json(request, SMALL_BODY).await?;
    Ok(Json(
        blocking(move || {
            app.store
                .linked_receiver_pairing(&session.account_id, &claim)
        })
        .await?,
    ))
}
