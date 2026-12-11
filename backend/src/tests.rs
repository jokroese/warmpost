use std::sync::LazyLock;

use argon2::{Argon2, PasswordHasher, password_hash::SaltString};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    ColorType, DynamicImage, GrayImage, ImageFormat, Luma, Rgb, RgbImage, Rgba, RgbaImage,
    codecs::jpeg::JpegEncoder,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

use super::*;

const ORIGIN: &str = "https://warmpost.example";
const DEVICE_TOKEN: &str = "device-token-fixture-not-a-real-credential";
const SECRET: &str = "ef36f91d7b32e8fa22f0cdf4841bfe9c72e4203c51487630852035c89b950c77";
static HASH: LazyLock<String> = LazyLock::new(|| {
    Argon2::default()
        .hash_password(
            b"test",
            &SaltString::encode_b64(b"test-server-salt").unwrap(),
        )
        .unwrap()
        .to_string()
});

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let dir = env::temp_dir().join(format!("warmpost-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn store(&self) -> Store {
        Store::open(self.0.join("test.sqlite3"), None).unwrap()
    }

    fn register_printer(&self) -> String {
        self.store()
            .create_printer("Desk", &Sha256::digest(DEVICE_TOKEN).into())
            .unwrap()
            .id
    }

    fn router(&self) -> Router {
        let auth = Auth::new(ORIGIN, HASH.clone(), SECRET).unwrap();
        super::router(Arc::new(App::new(self.store(), auth)), self.0.clone())
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn request(
    app: &Router,
    method: &str,
    path: &str,
    json: Option<Value>,
    headers: &[(&str, &str)],
) -> Response {
    let mut request = Request::builder().method(method).uri(path);
    for (key, value) in headers {
        request = request.header(*key, *value);
    }
    let body = if let Some(value) = json {
        request = request.header(header::CONTENT_TYPE, "application/json");
        Body::from(value.to_string())
    } else {
        Body::empty()
    };
    app.clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap()
}

async fn body(response: Response) -> Vec<u8> {
    to_bytes(response.into_body(), 2 * MAX_RASTER_BODY)
        .await
        .unwrap()
        .to_vec()
}

async fn response_json(response: Response) -> Value {
    serde_json::from_slice(&body(response).await).unwrap()
}

fn preview_upload(post: render::Post) -> Value {
    let raster = render::render(post).unwrap();
    json!({
        "version": render::VERSION,
        "height": raster.height,
        "raster": STANDARD.encode(raster.bytes),
    })
}

async fn sign_in(app: &Router) -> (String, String) {
    let response = request(
        app,
        "POST",
        "/api/session",
        Some(json!({"password":"test"})),
        &[("origin", ORIGIN)],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(cookie.contains("; Secure; HttpOnly; SameSite=Strict"));
    let cookie = cookie.split_once(';').unwrap().0.to_owned();
    let csrf = response_json(response).await["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();
    (cookie, csrf)
}

#[tokio::test]
async fn checks_credential_separation_csrf_and_logout() {
    let dir = TestDir::new();
    dir.register_printer();
    let app = dir.router();
    assert_eq!(
        request(&app, "GET", "/healthz", None, &[]).await.status(),
        StatusCode::OK
    );
    let bearer = format!("Bearer {DEVICE_TOKEN}");
    let device = [("authorization", bearer.as_str())];
    let denied = request(&app, "GET", "/api/jobs", None, &device).await;
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let absent = request(&app, "GET", "/api/previews/missing.png", None, &[]).await;
    assert_eq!(absent.status(), StatusCode::UNAUTHORIZED);
    let forbidden = request(
        &app,
        "POST",
        "/api/session",
        Some(json!({"password":"test"})),
        &[],
    )
    .await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    let bad = request(
        &app,
        "POST",
        "/api/session",
        Some(json!({"password":"wrong"})),
        &[("origin", ORIGIN)],
    )
    .await;
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    let (cookie, csrf) = sign_in(&app).await;
    let browser = [
        ("cookie", cookie.as_str()),
        ("x-csrf-token", csrf.as_str()),
        ("origin", ORIGIN),
    ];
    assert_eq!(
        request(&app, "GET", "/api/session", None, &browser)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        request(&app, "POST", "/api/device/claim", None, &browser)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let wrong_csrf = [
        ("cookie", cookie.as_str()),
        ("x-csrf-token", "wrong"),
        ("origin", ORIGIN),
    ];
    assert_eq!(
        request(&app, "POST", "/api/previews", None, &wrong_csrf)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let wrong_origin = [
        ("cookie", cookie.as_str()),
        ("x-csrf-token", csrf.as_str()),
        ("origin", "https://example.org"),
    ];
    assert_eq!(
        request(&app, "DELETE", "/api/session", None, &wrong_origin)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(&app, "DELETE", "/api/session", None, &browser)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(&app, "GET", "/api/session", None, &browser)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn renders_submits_reopens_and_replays_with_identical_pixels() {
    let dir = TestDir::new();
    let printer_id = dir.register_printer();
    let app = dir.router();
    let (cookie, csrf) = sign_in(&app).await;
    let browser = [
        ("cookie", cookie.as_str()),
        ("x-csrf-token", csrf.as_str()),
        ("origin", ORIGIN),
    ];
    let bearer = format!("Bearer {DEVICE_TOKEN}");
    let device = [("authorization", bearer.as_str())];
    let draft = request(
        &app,
        "POST",
        "/api/previews",
        Some(preview_upload(render::Post {
            text: "Première visite\n\nQué alegría.".into(),
            name: "Jo".into(),
            image: None,
        })),
        &browser,
    )
    .await;
    assert_eq!(draft.status(), StatusCode::OK);
    let id = response_json(draft).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let preview = request(
        &app,
        "GET",
        &format!("/api/previews/{id}.png"),
        None,
        &browser,
    )
    .await;
    assert_eq!(preview.status(), StatusCode::OK);
    let preview = image::load_from_memory(&body(preview).await)
        .unwrap()
        .into_luma8();
    let job = json!({"preview_id": id, "printer_id": &printer_id});
    let sent = request(&app, "POST", "/api/jobs", Some(job.clone()), &browser).await;
    assert_eq!(response_json(sent).await["id"], id);
    drop(app);
    let app = dir.router();
    let repeat = request(&app, "POST", "/api/jobs", Some(job.clone()), &browser).await;
    assert_eq!(response_json(repeat).await["id"], id);

    let claim = request(&app, "POST", "/api/device/claim", None, &device).await;
    assert_eq!(claim.status(), StatusCode::OK);
    assert_eq!(claim.headers()["x-delivery-id"], id);
    assert_eq!(claim.headers()["x-delivery-state"], "queued");
    assert_eq!(claim.headers()["x-raster-width"], "384");
    assert_eq!(claim.headers()["x-raster-version"], "1");
    assert_eq!(
        claim.headers()["x-raster-height"],
        preview.height().to_string()
    );
    let digest = claim.headers()["x-raster-sha256"]
        .to_str()
        .unwrap()
        .to_owned();
    let bytes = body(claim).await;
    assert_eq!(hex::encode(Sha256::digest(&bytes)), digest);
    assert_eq!(bytes.len(), preview.height() as usize * 48);
    for (i, pixel) in preview.pixels().enumerate() {
        assert_eq!(pixel.0[0] == 0, bytes[i / 8] & (0x80 >> (i % 8)) != 0);
    }
    let replay = request(&app, "POST", "/api/device/claim", None, &device).await;
    assert_eq!(replay.headers()["x-delivery-id"], id);
    assert_eq!(body(replay).await, bytes);
    let cancel = request(
        &app,
        "POST",
        &format!("/api/jobs/{id}/cancel"),
        None,
        &browser,
    )
    .await;
    assert_eq!(cancel.status(), StatusCode::CONFLICT);

    let path = format!("/api/device/jobs/{id}/report");
    let wrong = json!({"sha256": "0".repeat(64), "state":"received"});
    assert_eq!(
        request(&app, "POST", &path, Some(wrong), &device)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    for state in ["received", "received", "attempting", "sent", "sent"] {
        let payload = json!({"sha256": digest, "state": state});
        assert_eq!(
            request(&app, "POST", &path, Some(payload), &device)
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
    }
    let repeat = request(&app, "POST", "/api/jobs", Some(job), &browser).await;
    assert_eq!(response_json(repeat).await["state"], "sent");
    assert_eq!(
        request(&app, "POST", "/api/device/claim", None, &device)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn rejects_invalid_packed_previews() {
    let dir = TestDir::new();
    let app = dir.router();
    let (cookie, csrf) = sign_in(&app).await;
    let browser = [
        ("cookie", cookie.as_str()),
        ("x-csrf-token", csrf.as_str()),
        ("origin", ORIGIN),
    ];
    for upload in [
        json!({"version": 2, "height": 1, "raster": STANDARD.encode([0; 48])}),
        json!({"version": 1, "height": 0, "raster": ""}),
        json!({"version": 1, "height": 1, "raster": STANDARD.encode([0; 47])}),
        json!({"version": 1, "height": 1, "raster": "invalid!"}),
    ] {
        assert_eq!(
            request(&app, "POST", "/api/previews", Some(upload), &browser)
                .await
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
}

fn text_raster() -> render::Raster {
    render::render(render::Post {
        text: "One note".to_owned(),
        ..Default::default()
    })
    .unwrap()
}

fn queue(store: &Store, printer_id: &str, at: i64) -> String {
    let id = store.create_preview(text_raster(), at).unwrap();
    assert!(store.submit(&id, printer_id, at).unwrap().can_cancel);
    id
}

#[test]
fn delivery_transitions_expiry_and_retention_keep_old_attempts_closed() {
    let dir = TestDir::new();
    let printer_id = dir.register_printer();
    let store = dir.store();
    let at = 100;
    let first = queue(&store, &printer_id, at);
    let second = queue(&store, &printer_id, at + 1);
    let claimed = store.claim(&printer_id, at + 2).unwrap().unwrap();
    assert_eq!(claimed.id, first);
    assert_eq!(claimed.state, "queued");
    let digest = claimed.raster.sha256;
    store
        .report(&printer_id, &first, &digest, ReportState::Received, at + 3)
        .unwrap();
    assert_eq!(
        store.claim(&printer_id, at + 3).unwrap().unwrap().state,
        "received"
    );
    store
        .report(&printer_id, &first, &digest, ReportState::Uncertain, at + 4)
        .unwrap();
    assert!(store.claim(&printer_id, at + 5).unwrap().is_none());
    assert!(!store.resolve(&first).unwrap().can_resolve);
    assert_eq!(
        store.claim(&printer_id, at + 6).unwrap().unwrap().id,
        second
    );
    let expired_at = at + store::DELIVERY_LIFETIME + 1;
    assert_eq!(
        store.claim(&printer_id, expired_at).unwrap().unwrap().id,
        second
    );
    store
        .report(
            &printer_id,
            &second,
            &digest,
            ReportState::Received,
            expired_at,
        )
        .unwrap();
    assert_eq!(
        store
            .report(
                &printer_id,
                &second,
                &digest,
                ReportState::Attempting,
                expired_at
            )
            .unwrap_err()
            .status,
        StatusCode::CONFLICT,
    );
    store
        .report(
            &printer_id,
            &second,
            &digest,
            ReportState::Expired,
            expired_at,
        )
        .unwrap();
    let later = expired_at + 8 * 24 * 3600;
    store.cleanup(later).unwrap();
    assert!(store.raster(&first, later).unwrap().is_none());
    assert_eq!(
        store.submit(&first, &printer_id, later).unwrap().state,
        "uncertain"
    );
    store
        .report(&printer_id, &first, &digest, ReportState::Uncertain, later)
        .unwrap();
    store
        .report(&printer_id, &second, &digest, ReportState::Expired, later)
        .unwrap();
    assert!(store.claim(&printer_id, later).unwrap().is_none());

    let cancelled = queue(&store, &printer_id, later);
    assert!(store.cancel(&cancelled, later).unwrap());
    assert!(store.cancel(&cancelled, later).unwrap());
    assert!(store.claim(&printer_id, later).unwrap().is_none());
    let unclaimed = queue(&store, &printer_id, later);
    assert!(
        store
            .claim(&printer_id, later + store::DELIVERY_LIFETIME)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .submit(&unclaimed, &printer_id, later + store::DELIVERY_LIFETIME)
            .unwrap()
            .state,
        "expired"
    );
}

#[test]
fn claim_and_cancel_are_mutually_exclusive_under_concurrency() {
    let dir = TestDir::new();
    let printer_id = dir.register_printer();
    let store = dir.store();
    for time in 100..108 {
        let id = queue(&store, &printer_id, time);
        let (claim, cancel) = std::thread::scope(|scope| {
            let claim = scope.spawn(|| store.claim(&printer_id, time).unwrap());
            let cancel = scope.spawn(|| store.cancel(&id, time).unwrap());
            (claim.join().unwrap(), cancel.join().unwrap())
        });
        assert_eq!(claim.is_none(), cancel);
        if let Some(delivery) = claim {
            assert_eq!(delivery.id, id);
            store
                .report(
                    &printer_id,
                    &id,
                    &delivery.raster.sha256,
                    ReportState::Failed,
                    time,
                )
                .unwrap();
        }
    }
}

#[test]
fn new_install_waits_for_printer_registration() {
    let dir = TestDir::new();
    let store = dir.store();
    assert!(store.printers().unwrap().is_empty());
    let draft = store.create_preview(text_raster(), 1).unwrap();
    assert_eq!(
        store.submit(&draft, "default", 1).unwrap_err().status,
        StatusCode::NOT_FOUND
    );
    let receiver = dir.register_printer();
    assert_eq!(
        store.submit(&draft, &receiver, 2).unwrap().printer_id,
        receiver
    );
    let fresh_with_environment_token =
        Store::open(dir.0.join("other.sqlite3"), Some(DEVICE_TOKEN)).unwrap();
    assert!(fresh_with_environment_token.printers().unwrap().is_empty());
}

#[test]
fn migrates_existing_deliveries_sessions_and_receiver_once() {
    let dir = TestDir::new();
    let path = dir.0.join("test.sqlite3");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE deliveries (
            id TEXT PRIMARY KEY, created INTEGER NOT NULL, state TEXT NOT NULL,
            claimed INTEGER DEFAULT 0, resolved INTEGER DEFAULT 0, received INTEGER DEFAULT 0,
            attempted INTEGER DEFAULT 0, expires INTEGER, finished INTEGER,
            height INTEGER NOT NULL, sha256 TEXT NOT NULL, raster BLOB
         );
         CREATE UNIQUE INDEX one_claimed_delivery ON deliveries(claimed)
            WHERE claimed=1 AND state IN ('queued','received','attempting');
         CREATE INDEX delivery_queue ON deliveries(state,created);
         CREATE TABLE sessions(id BLOB PRIMARY KEY, expires INTEGER NOT NULL);
         INSERT INTO sessions VALUES(zeroblob(32), 1000);
         INSERT INTO deliveries VALUES('inflight',1,'attempting',1,0,1,1,1000,NULL,1,'ink',x'01');
         INSERT INTO deliveries VALUES('tombstone',2,'sent',1,0,1,1,1000,3,1,'ink',NULL);
         INSERT INTO deliveries VALUES('draft',3,'draft',0,0,0,0,NULL,NULL,1,'ink',x'01');",
        )
        .unwrap();
    drop(connection);
    assert!(Store::open(path.clone(), None).is_err());
    assert!(Store::open(path.clone(), Some("short")).is_err());
    let store = Store::open(path, Some(DEVICE_TOKEN)).unwrap();
    assert!(store.has_session(&[0; 32], 10).unwrap());
    let jobs = store.recent(10).unwrap();
    assert_eq!(jobs.len(), 2);
    assert!(jobs.iter().all(|job| job.printer_id == "default"));
    assert_eq!(store.device_printer(DEVICE_TOKEN, 10).unwrap(), "default");
    let replay = store.claim("default", 10).unwrap().unwrap();
    assert_eq!(
        (replay.id.as_str(), replay.state.as_str()),
        ("inflight", "attempting")
    );
    assert_eq!(replay.raster.bytes, [1]);
    assert!(store.raster("tombstone", 10).unwrap().is_none());
    let other = store.create_printer("Kitchen", &[3; 32]).unwrap();
    store.submit("draft", &other.id, 10).unwrap();
    assert_eq!(store.claim(&other.id, 10).unwrap().unwrap().id, "draft");
    store
        .report("default", "inflight", "ink", ReportState::Sent, 11)
        .unwrap();
    store
        .rotate_printer("default", &Sha256::digest("rotated-token").into())
        .unwrap();
    drop(store);
    let reopened = dir.store();
    assert_eq!(reopened.printers().unwrap().len(), 2);
    assert_eq!(
        reopened
            .device_printer(DEVICE_TOKEN, 12)
            .unwrap_err()
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        reopened.device_printer("rotated-token", 12).unwrap(),
        "default"
    );
    assert_eq!(reopened.claim(&other.id, 12).unwrap().unwrap().id, "draft");
}

#[test]
fn queue_capacity_and_uncertainty_are_per_printer() {
    let dir = TestDir::new();
    let printer_id = dir.register_printer();
    let store = dir.store();
    let other = store.create_printer("Garden", &[7; 32]).unwrap();
    for at in 1..=20 {
        queue(&store, &printer_id, at);
    }
    let draft = store.create_preview(text_raster(), 21).unwrap();
    assert_eq!(
        store.submit(&draft, &printer_id, 21).unwrap_err().status,
        StatusCode::TOO_MANY_REQUESTS
    );
    store.submit(&draft, &other.id, 21).unwrap();
    let active = store.claim(&printer_id, 22).unwrap().unwrap();
    store
        .report(
            &printer_id,
            &active.id,
            &active.raster.sha256,
            ReportState::Received,
            22,
        )
        .unwrap();
    store
        .report(
            &printer_id,
            &active.id,
            &active.raster.sha256,
            ReportState::Uncertain,
            22,
        )
        .unwrap();
    assert!(store.claim(&printer_id, 23).unwrap().is_none());
    let independent = store.claim(&other.id, 23).unwrap().unwrap();
    assert_eq!(independent.id, draft);
    assert_eq!(
        store
            .report(
                &printer_id,
                &draft,
                &independent.raster.sha256,
                ReportState::Failed,
                24
            )
            .unwrap_err()
            .status,
        StatusCode::NOT_FOUND
    );
    store.resolve(&active.id).unwrap();
    assert_ne!(store.claim(&printer_id, 25).unwrap().unwrap().id, active.id);
}

#[test]
fn competing_sends_bind_a_preview_to_one_printer() {
    let dir = TestDir::new();
    let printer_id = dir.register_printer();
    let store = dir.store();
    let other = store.create_printer("Hall", &[7; 32]).unwrap();
    let draft = store.create_preview(text_raster(), 1).unwrap();
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| store.submit(&draft, &printer_id, 2));
        let b = scope.spawn(|| store.submit(&draft, &other.id, 2));
        (a.join().unwrap(), b.join().unwrap())
    });
    let (winner, loser) = if a.is_ok() { (a, b) } else { (b, a) };
    assert_eq!(loser.unwrap_err().status, StatusCode::CONFLICT);
    let job = winner.unwrap();
    assert_eq!(store.submit(&draft, &job.printer_id, 3).unwrap().id, draft);
    let jobs = store.recent(3).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].printer_id, job.printer_id);
}

#[tokio::test]
async fn manages_receiver_tokens_and_finishes_disabled_printer_claims() {
    let dir = TestDir::new();
    dir.register_printer();
    let app = dir.router();
    let (cookie, csrf) = sign_in(&app).await;
    let browser = [
        ("cookie", cookie.as_str()),
        ("x-csrf-token", csrf.as_str()),
        ("origin", ORIGIN),
    ];
    let create = || Some(json!({"name":"  Kitchen  "}));
    assert_eq!(
        request(&app, "POST", "/api/printers", create(), &browser[..1])
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let printer =
        response_json(request(&app, "POST", "/api/printers", create(), &browser).await).await;
    assert_eq!(printer["name"], "Kitchen");
    let id = printer["id"].as_str().unwrap();
    let path = format!("/api/printers/{id}");
    let auth_header = format!("Bearer {}", printer["token"].as_str().unwrap());
    let device = [("authorization", auth_header.as_str())];
    assert_eq!(
        request(&app, "GET", "/api/printers", None, &device)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    let store = dir.store();
    let timestamp = now();
    let draft = store.create_preview(text_raster(), timestamp).unwrap();
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/jobs",
            Some(json!({"preview_id":draft})),
            &browser
        )
        .await
        .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let job = response_json(
        request(
            &app,
            "POST",
            "/api/jobs",
            Some(json!({"preview_id":draft,"printer_id":id})),
            &browser,
        )
        .await,
    )
    .await;
    assert_eq!(job["printer_id"], id);
    assert_eq!(job["printer_name"], "Kitchen");
    let claim = request(&app, "POST", "/api/device/claim", None, &device).await;
    assert_eq!(claim.headers()["x-delivery-id"], draft);
    let digest = claim.headers()["x-raster-sha256"].to_str().unwrap();
    let next = store.create_preview(text_raster(), timestamp).unwrap();
    store.submit(&next, id, timestamp).unwrap();
    let status = response_json(
        request(
            &app,
            "PATCH",
            &path,
            Some(json!({"enabled":false,"name":"Pantry"})),
            &browser,
        )
        .await,
    )
    .await;
    assert_eq!(status["enabled"], false);
    assert_eq!(status["name"], "Pantry");
    assert!(status["last_contact"].is_i64());
    assert!(status.get("token").is_none());
    let unsent = store.create_preview(text_raster(), timestamp).unwrap();
    assert_eq!(
        store.submit(&unsent, id, timestamp).unwrap_err().status,
        StatusCode::CONFLICT
    );
    let rotated = response_json(
        request(
            &app,
            "POST",
            &format!("{path}/rotate"),
            Some(json!({})),
            &browser,
        )
        .await,
    )
    .await;
    assert_ne!(rotated["token"], printer["token"]);
    assert_eq!(
        request(&app, "POST", "/api/device/claim", None, &device)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let new_header = format!("Bearer {}", rotated["token"].as_str().unwrap());
    let new_device = [("authorization", new_header.as_str())];
    assert_eq!(
        request(&app, "POST", "/api/device/claim", None, &new_device)
            .await
            .headers()["x-delivery-id"],
        draft
    );
    let report_path = format!("/api/device/jobs/{draft}/report");
    let failed = json!({"state":"failed","sha256":digest});
    let legacy = format!("Bearer {DEVICE_TOKEN}");
    assert_eq!(
        request(
            &app,
            "POST",
            &report_path,
            Some(failed.clone()),
            &[("authorization", &legacy)]
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&app, "POST", &report_path, Some(failed), &new_device)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(&app, "POST", "/api/device/claim", None, &new_device)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(
            &app,
            "PATCH",
            &path,
            Some(json!({"enabled":true})),
            &browser
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        request(&app, "POST", "/api/device/claim", None, &new_device)
            .await
            .headers()["x-delivery-id"],
        next
    );
    let printers = response_json(request(&app, "GET", "/api/printers", None, &browser).await).await;
    assert_eq!(printers.as_array().unwrap().len(), 2);
    assert!(
        printers
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p.get("token").is_none() && p.get("token_digest").is_none())
    );
}

fn raster_from_image(format: ImageFormat, image: DynamicImage) -> render::Raster {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, format).unwrap();
    render::render(render::Post {
        image: Some(STANDARD.encode(bytes.into_inner())),
        ..Default::default()
    })
    .unwrap()
}

fn preview(raster: &render::Raster) -> GrayImage {
    image::load_from_memory(&raster.preview().unwrap())
        .unwrap()
        .into_luma8()
}

#[test]
fn render_text_wraps_and_preserves_paragraphs_and_signature() {
    let note = render::Post {
        text: format!("cafe\u{0301} et piñata\n\n{}", "long".repeat(120)),
        name: "André".into(),
        ..Default::default()
    };
    let raster = render::render(note).unwrap();
    let png = preview(&raster);
    assert_eq!(png.width(), 384);
    assert!(png.height() > 200);
    assert!(png.rows().take(24).flatten().all(|px| px.0[0] == 255));
    assert!(
        png.rows()
            .skip(53)
            .take(29)
            .flatten()
            .all(|px| px.0[0] == 255)
    );
    assert!(
        png.rows()
            .skip((raster.height - 55) as usize)
            .any(|row| row.into_iter().any(|px| px.0[0] == 0))
    );
    assert!(
        render::render(render::Post {
            text: "repeat\n".repeat(70),
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        render::render(render::Post {
            text: "🙂".into(),
            ..Default::default()
        })
        .is_err()
    );
}

#[test]
fn render_white_compositing_webp_and_floyd_steinberg() {
    let pixels = RgbaImage::from_fn(120, 60, |x, _| {
        if x < 40 {
            Rgba([0, 0, 0, 0])
        } else if x < 80 {
            Rgba([0, 0, 0, 128])
        } else {
            Rgba([0, 0, 0, 255])
        }
    });
    let image = DynamicImage::ImageRgba8(pixels);
    let png = raster_from_image(ImageFormat::Png, image.clone());
    let webp = raster_from_image(ImageFormat::WebP, image);
    assert_eq!(png.bytes, webp.bytes);
    let output = preview(&png);
    let x = (output.width() - 120) / 2;
    for y in 36..96 {
        for split in 0..40 {
            assert_eq!(*output.get_pixel(x + split, y), Luma([255]));
            assert_eq!(*output.get_pixel(x + 80 + split, y), Luma([0]));
        }
    }
    let grey_area = output
        .rows()
        .skip(36)
        .take(60)
        .flat_map(|row| row.into_iter().skip((x + 40) as usize).take(40))
        .filter(|px| px.0[0] == 0)
        .count();
    assert!((1100..1300).contains(&grey_area));
}

#[test]
fn render_jpeg_exif_rotates_before_layout_and_rejects_invalid_inputs() {
    let mut jpg = Vec::new();
    let rgb = RgbImage::from_pixel(3, 60, Rgb([20, 20, 20]));
    JpegEncoder::new(&mut jpg)
        .encode(rgb.as_raw(), 3, 60, ColorType::Rgb8.into())
        .unwrap();
    let exif = [
        0xff, 0xe1, 0, 34, b'E', b'x', b'i', b'f', 0, 0, b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12,
        1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
    ];
    jpg.splice(2..2, exif);
    let rotated = render::render(render::Post {
        image: Some(STANDARD.encode(jpg)),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(rotated.height, 48 + 24 + 3);
    assert!(
        render::render(render::Post {
            image: Some("abc".into()),
            ..Default::default()
        })
        .is_err()
    );
    let pixels = DynamicImage::ImageLuma8(GrayImage::new(4000, 2001));
    let mut png = std::io::Cursor::new(Vec::new());
    pixels.write_to(&mut png, ImageFormat::Png).unwrap();
    assert!(
        render::render(render::Post {
            image: Some(STANDARD.encode(png.into_inner())),
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        render::render(render::Post {
            image: Some("A".repeat(render::MAX_IMAGE_BYTES.div_ceil(3) * 4 + 1)),
            ..Default::default()
        })
        .is_err()
    );
}
