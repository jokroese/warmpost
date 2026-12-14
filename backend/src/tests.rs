mod firmware_ota;

use futures_util::StreamExt;
use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    ColorType, DynamicImage, GrayImage, ImageFormat, Luma, Rgb, RgbImage, Rgba, RgbaImage,
    codecs::jpeg::JpegEncoder,
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;

const ORIGIN: &str = "https://warmpost.example";
const SECRET: &str = "ef36f91d7b32e8fa22f0cdf4841bfe9c72e4203c51487630852035c89b950c77";

#[derive(Default)]
struct TestProvider {
    sessions: Mutex<HashMap<String, Value>>,
    unavailable: AtomicBool,
}

impl TestProvider {
    async fn get_session(
        State(provider): State<Arc<Self>>,
        Query(query): Query<HashMap<String, String>>,
        headers: HeaderMap,
    ) -> Response {
        assert_eq!(
            query.get("disableCookieCache").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            query.get("disableRefresh").map(String::as_str),
            Some("true")
        );
        if provider.unavailable.load(Ordering::Relaxed) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let cookie = headers[header::COOKIE].to_str().unwrap();
        let session = provider.sessions.lock().unwrap().get(cookie).cloned();
        Json(session).into_response()
    }

    async fn sign_out(State(provider): State<Arc<Self>>, headers: HeaderMap) -> Response {
        assert_eq!(headers[header::ORIGIN], ORIGIN);
        let cookie = headers[header::COOKIE].to_str().unwrap();
        provider.sessions.lock().unwrap().remove(cookie);
        let mut response = Json(json!({"success": true})).into_response();
        for value in [
            "better-auth.session_token=; Max-Age=0; Path=/; HttpOnly",
            "better-auth.session_data=; Max-Age=0; Path=/; HttpOnly",
        ] {
            response
                .headers_mut()
                .append(header::SET_COOKIE, HeaderValue::from_static(value));
        }
        response
    }
}

struct TestDir {
    path: PathBuf,
    provider: Arc<TestProvider>,
}

impl TestDir {
    fn new() -> Self {
        let path = env::temp_dir().join(format!("warmpost-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self {
            path,
            provider: Arc::new(TestProvider::default()),
        }
    }

    fn store(&self) -> Store {
        Store::open(self.path.join("test.sqlite3")).unwrap()
    }

    async fn router(&self) -> Router {
        self.router_with_firmware(None).await
    }

    async fn router_with_firmware(&self, firmware: Option<firmware::Hosting>) -> Router {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider_url = format!("http://{}", listener.local_addr().unwrap());
        let upstream = Router::new()
            .route("/api/auth/get-session", get(TestProvider::get_session))
            .route("/api/auth/sign-out", post(TestProvider::sign_out))
            .with_state(self.provider.clone());
        tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        super::router(
            Arc::new(App::new(
                self.store(),
                Auth::new(ORIGIN, SECRET, &provider_url).unwrap(),
                firmware,
            )),
            self.path.clone(),
        )
    }

    fn account(&self, name: &str) -> (String, String, String) {
        let account = self
            .store()
            .upsert_identity(auth::ISSUER, name, name)
            .unwrap();
        let id = Uuid::new_v4().to_string();
        let cookie = format!("better-auth.session_token={id}");
        let expires_at = chrono::DateTime::from_timestamp(now() + 3600, 0)
            .unwrap()
            .to_rfc3339();
        self.provider.sessions.lock().unwrap().insert(cookie.clone(), json!({
            "session": {"id": id, "userId": name, "expiresAt": expires_at, "token": "provider-token"},
            "user": {"id": name, "emailVerified": true, "name": name},
        }));
        let csrf_token = Auth::new(ORIGIN, SECRET, "http://127.0.0.1")
            .unwrap()
            .csrf_token(&id);
        (account.id, cookie, csrf_token)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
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

#[tokio::test]
async fn sessions_require_csrf_and_remain_separate_from_device_credentials() {
    let dir = TestDir::new();
    let app = dir.router().await;
    let (_, cookie, csrf) = dir.account("alice");
    assert_eq!(
        request(&app, "GET", "/api/printers", None, &[])
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/session",
            Some(json!({"password":"test"})),
            &[]
        )
        .await
        .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/printers",
            Some(json!({"name":"Desk"})),
            &[("cookie", &cookie)]
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let browser = [
        ("cookie", cookie.as_str()),
        ("origin", ORIGIN),
        ("x-csrf-token", csrf.as_str()),
    ];
    let result = request(
        &app,
        "POST",
        "/api/printers",
        Some(json!({"name":"Desk"})),
        &browser,
    )
    .await;
    assert_eq!(result.status(), StatusCode::OK);
    let printer = response_json(result).await;
    let token = format!("Bearer {}", printer["token"].as_str().unwrap());
    assert_eq!(
        request(
            &app,
            "GET",
            "/api/printers",
            None,
            &[("authorization", &token)]
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/device/claim",
            None,
            &[("authorization", &token)]
        )
        .await
        .status(),
        StatusCode::UPGRADE_REQUIRED
    );
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/device/claim",
            None,
            &[("authorization", &token), ("x-warmpost-protocol", "2")]
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    let logout = request(&app, "DELETE", "/api/session", None, &browser).await;
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    let cookies: Vec<_> = logout
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .collect();
    assert_eq!(cookies.len(), 2);
    assert!(
        cookies
            .iter()
            .all(|cookie| cookie.to_str().unwrap().contains("Max-Age=0"))
    );
    assert_eq!(
        request(&app, "GET", "/api/session", None, &browser)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let repeat = request(&app, "DELETE", "/api/session", None, &browser).await;
    assert_eq!(repeat.status(), StatusCode::UNAUTHORIZED);
    assert!(!repeat.headers().contains_key(header::SET_COOKIE));
}

#[tokio::test]
async fn provider_sessions_are_current_verified_and_bound_to_csrf() {
    let dir = TestDir::new();
    let app = dir.router().await;
    let (account, cookie, csrf) = dir.account("alice");
    let (_, second_cookie, second_csrf) = dir.account("alice");
    assert_ne!(csrf, second_csrf);
    let headers = [("cookie", cookie.as_str())];
    let second_headers = [("cookie", second_cookie.as_str())];
    let first = request(&app, "GET", "/api/session", None, &headers).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(
        response_json(first).await,
        json!({
            "account_id": account, "account_name": "alice", "csrf_token": csrf,
        })
    );
    let second = request(&app, "GET", "/api/session", None, &second_headers).await;
    assert_eq!(
        response_json(second).await,
        json!({
            "account_id": account, "account_name": "alice", "csrf_token": second_csrf,
        })
    );
    let wrong_csrf = [
        ("cookie", second_cookie.as_str()),
        ("origin", ORIGIN),
        ("x-csrf-token", csrf.as_str()),
    ];
    assert_eq!(
        request(&app, "DELETE", "/api/session", None, &wrong_csrf)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    let provider_record = dir
        .provider
        .sessions
        .lock()
        .unwrap()
        .get(&cookie)
        .unwrap()
        .clone();
    let mut record = provider_record.clone();
    record["user"]["name"] = json!("");
    dir.provider
        .sessions
        .lock()
        .unwrap()
        .insert(cookie.clone(), record);
    let updated = request(&app, "GET", "/api/session", None, &headers).await;
    assert_eq!(
        response_json(updated).await,
        json!({
            "account_id": account, "account_name": "", "csrf_token": csrf,
        })
    );

    for (field, value, status) in [
        (
            ["user", "emailVerified"],
            json!(false),
            StatusCode::UNAUTHORIZED,
        ),
        (
            ["session", "expiresAt"],
            json!("2000-01-01T00:00:00Z"),
            StatusCode::UNAUTHORIZED,
        ),
        (
            ["session", "expiresAt"],
            json!("invalid"),
            StatusCode::BAD_GATEWAY,
        ),
        (
            ["session", "userId"],
            json!("wrong-user"),
            StatusCode::BAD_GATEWAY,
        ),
        (["session", "id"], json!(""), StatusCode::BAD_GATEWAY),
    ] {
        let mut record = provider_record.clone();
        record[field[0]][field[1]] = value;
        dir.provider
            .sessions
            .lock()
            .unwrap()
            .insert(cookie.clone(), record);
        assert_eq!(
            request(&app, "GET", "/api/session", None, &headers)
                .await
                .status(),
            status
        );
    }
    dir.provider.unavailable.store(true, Ordering::Relaxed);
    assert_eq!(
        request(&app, "GET", "/api/session", None, &second_headers)
            .await
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn invitation_grants_only_send_access_and_preview_stays_private() {
    let dir = TestDir::new();
    let app = dir.router().await;
    let (bob_id, bob_cookie, bob_csrf) = dir.account("bob");
    let (_, alice_cookie, alice_csrf) = dir.account("alice");
    let bob = [
        ("cookie", bob_cookie.as_str()),
        ("origin", ORIGIN),
        ("x-csrf-token", bob_csrf.as_str()),
    ];
    let alice = [
        ("cookie", alice_cookie.as_str()),
        ("origin", ORIGIN),
        ("x-csrf-token", alice_csrf.as_str()),
    ];
    let printer = response_json(
        request(
            &app,
            "POST",
            "/api/printers",
            Some(json!({"name":"Bob's desk"})),
            &bob,
        )
        .await,
    )
    .await;
    let printer_id = printer["id"].as_str().unwrap();
    let path = format!("/api/printers/{printer_id}");
    let invitation =
        response_json(request(&app, "POST", "/api/invitations", None, &bob).await).await;
    let invite_path = format!("/api/invitations/{}", invitation["token"].as_str().unwrap());
    assert_eq!(
        request(&app, "GET", &invite_path, None, &[]).await.status(),
        StatusCode::OK
    );
    assert!(
        response_json(request(&app, "GET", "/api/connections", None, &alice).await)
            .await
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        request(&app, "POST", &format!("{invite_path}/accept"), None, &alice)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        request(&app, "PATCH", &path, Some(json!({"name":"Stolen"})), &alice)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&app, "DELETE", &path, None, &alice).await.status(),
        StatusCode::NOT_FOUND
    );
    let preview = response_json(
        request(
            &app,
            "POST",
            "/api/previews",
            Some(preview_upload(render::Post {
                text: "Hello Bob".into(),
                ..Default::default()
            })),
            &alice,
        )
        .await,
    )
    .await;
    let preview_id = preview["id"].as_str().unwrap();
    assert_eq!(
        request(
            &app,
            "GET",
            &format!("/api/previews/{preview_id}.png"),
            None,
            &bob
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    let send = json!({"preview_id":preview_id,"recipient_ids":[bob_id],"all":false,"idempotency_key":Uuid::new_v4().to_string()});
    let response = request(&app, "POST", "/api/jobs", Some(send.clone()), &alice).await;
    assert_eq!(response.status(), StatusCode::OK);
    let sent = response_json(response).await;
    assert_eq!(
        sent,
        response_json(request(&app, "POST", "/api/jobs", Some(send), &alice).await).await
    );
    let token = format!("Bearer {}", printer["token"].as_str().unwrap());
    let device = [
        ("authorization", token.as_str()),
        ("x-warmpost-protocol", "2"),
    ];
    let claim = request(&app, "POST", "/api/device/claim", None, &device).await;
    assert_eq!(claim.status(), StatusCode::OK);
    let delivery = claim.headers()["x-delivery-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let digest = claim.headers()["x-raster-sha256"]
        .to_str()
        .unwrap()
        .to_owned();
    let report_path = format!("/api/device/jobs/{delivery}/report");
    assert_eq!(
        request(
            &app,
            "POST",
            &report_path,
            Some(json!({"sha256":digest,"state":"received"})),
            &device
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    let settings = json!({"timezone":"Europe/Amsterdam","windows":[],"paused":true,"per_sender_limit":null,"total_limit":null});
    assert_eq!(
        request(
            &app,
            "PUT",
            &format!("{path}/settings"),
            Some(settings),
            &bob
        )
        .await
        .status(),
        StatusCode::OK
    );
    let denial = request(
        &app,
        "POST",
        &report_path,
        Some(json!({"sha256":digest,"state":"attempting"})),
        &device,
    )
    .await;
    assert_eq!(denial.status(), StatusCode::CONFLICT);
    assert_eq!(denial.headers()["x-warmpost-decision"], "deferred");
    let generic_error = request(
        &app,
        "POST",
        &report_path,
        Some(json!({"sha256":"bad","state":"attempting"})),
        &device,
    )
    .await;
    assert!(!generic_error.headers().contains_key("x-warmpost-decision"));
}

#[tokio::test]
async fn only_first_print_authorisation_permits_output_and_missing_status_is_scoped() {
    let dir = TestDir::new();
    let app = dir.router().await;
    let (owner, cookie, csrf) = dir.account("owner");
    let browser = [
        ("cookie", cookie.as_str()),
        ("origin", ORIGIN),
        ("x-csrf-token", csrf.as_str()),
    ];
    let printer = response_json(
        request(
            &app,
            "POST",
            "/api/printers",
            Some(json!({"name":"Desk"})),
            &browser,
        )
        .await,
    )
    .await;
    let token = format!("Bearer {}", printer["token"].as_str().unwrap());
    let device = [
        ("authorization", token.as_str()),
        ("x-warmpost-protocol", "2"),
    ];
    let raster = render::render(render::Post {
        text: "Once".into(),
        ..Default::default()
    })
    .unwrap();
    let digest = raster.sha256.clone();
    let preview = dir.store().create_preview(&owner, raster, now()).unwrap();
    let submission = dir
        .store()
        .submit(
            &owner,
            &preview,
            &[],
            &[printer["id"].as_str().unwrap().to_owned()],
            false,
            "one-shot-fixture",
            now(),
        )
        .unwrap();
    let id = &submission.deliveries[0].id;
    assert_eq!(
        request(&app, "POST", "/api/device/claim", None, &device)
            .await
            .status(),
        StatusCode::OK
    );
    let path = format!("/api/device/jobs/{id}/report");
    assert_eq!(
        request(
            &app,
            "POST",
            &path,
            Some(json!({"sha256":digest,"state":"received"})),
            &device
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    let first = request(
        &app,
        "POST",
        &path,
        Some(json!({"sha256":digest,"state":"attempting"})),
        &device,
    )
    .await;
    assert_eq!(first.status(), StatusCode::NO_CONTENT);
    assert_eq!(first.headers()["x-warmpost-decision"], "authorised");
    let retry = request(
        &app,
        "POST",
        &path,
        Some(json!({"sha256":digest,"state":"attempting"})),
        &device,
    )
    .await;
    assert_eq!(retry.status(), StatusCode::NO_CONTENT);
    assert!(!retry.headers().contains_key("x-warmpost-decision"));
    let missing = format!("/api/device/jobs/{}/status", Uuid::new_v4());
    let response = request(
        &app,
        "POST",
        &missing,
        Some(json!({"sha256":digest})),
        &device,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(response.headers()["x-warmpost-decision"], "unrelated");
    let unauthorised = request(&app, "POST", &missing, Some(json!({"sha256":digest})), &[]).await;
    assert_eq!(unauthorised.status(), StatusCode::UNAUTHORIZED);
    assert!(!unauthorised.headers().contains_key("x-warmpost-decision"));
    let wrong_digest = request(
        &app,
        "POST",
        &format!("/api/device/jobs/{id}/status"),
        Some(json!({"sha256":"wrong"})),
        &device,
    )
    .await;
    assert!(!wrong_digest.headers().contains_key("x-warmpost-decision"));
}

#[tokio::test]
async fn preview_rejects_invalid_protocol_and_raster() {
    let dir = TestDir::new();
    let app = dir.router().await;
    let (_, cookie, csrf) = dir.account("alice");
    let headers = [
        ("cookie", cookie.as_str()),
        ("origin", ORIGIN),
        ("x-csrf-token", csrf.as_str()),
    ];
    for payload in [
        json!({"version":255,"height":1,"raster":"AA=="}),
        json!({"version":render::VERSION,"height":1,"raster":"invalid"}),
        json!({"version":render::VERSION,"height":1,"raster":"AA=="}),
    ] {
        assert_eq!(
            request(&app, "POST", "/api/previews", Some(payload), &headers)
                .await
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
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

#[tokio::test]
async fn legacy_account_routes_redirect_to_the_app_and_keep_valid_invitation_tokens() {
    let dir = TestDir::new();
    let app = dir.router().await;
    let valid_invitation = "f".repeat(64);
    for path in [
        "/api/auth/login",
        "/api/auth/signup",
        "/api/auth/account",
        "/api/auth/email",
        "/api/auth/callback",
    ] {
        for (query, destination) in [
            ("".to_owned(), "/".to_owned()),
            ("?invite=invalid&code=stale".to_owned(), "/".to_owned()),
            (
                format!("?invite={valid_invitation}"),
                format!("/?invite={valid_invitation}"),
            ),
        ] {
            let response = request(&app, "GET", &format!("{path}{query}"), None, &[]).await;
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            assert_eq!(response.headers()[header::LOCATION], destination);
            assert!(!response.headers().contains_key(header::SET_COOKIE));
        }
    }
}

#[tokio::test]
async fn receiving_and_sender_controls_are_account_scoped_and_require_csrf() {
    let dir = TestDir::new();
    let app = dir.router().await;
    let (owner_id, owner_cookie, owner_csrf) = dir.account("owner");
    let (sender_id, sender_cookie, sender_csrf) = dir.account("sender");
    let owner = [
        ("cookie", owner_cookie.as_str()),
        ("origin", ORIGIN),
        ("x-csrf-token", owner_csrf.as_str()),
    ];
    let sender = [
        ("cookie", sender_cookie.as_str()),
        ("origin", ORIGIN),
        ("x-csrf-token", sender_csrf.as_str()),
    ];
    let store = dir.store();
    let printer = store
        .create_printer(
            &owner_id,
            "Private device name",
            &Sha256::digest("test-device").into(),
        )
        .unwrap();
    let choice = json!({"printer_id":printer.id});
    assert_eq!(
        request(
            &app,
            "PUT",
            "/api/receiving",
            Some(choice.clone()),
            &[("cookie", owner_cookie.as_str())]
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(&app, "PUT", "/api/receiving", Some(choice.clone()), &sender)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&app, "PUT", "/api/receiving", Some(choice), &owner)
            .await
            .status(),
        StatusCode::OK
    );
    let invite = response_json(request(&app, "POST", "/api/invitations", None, &owner).await).await;
    let cancel_path = format!(
        "/api/invitations/{}/cancel",
        invite["invitation"]["id"].as_str().unwrap()
    );
    assert_eq!(
        request(&app, "POST", &cancel_path, None, &sender)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let accept_path = format!(
        "/api/invitations/{}/accept",
        invite["token"].as_str().unwrap()
    );
    let person = response_json(request(&app, "POST", &accept_path, None, &sender).await).await;
    assert_eq!(person["id"], owner_id);
    assert_eq!(person["name"], "owner");
    assert!(person.get("printer_id").is_none());
    assert!(person.get("printer_name").is_none());
    let blocked = json!({"allowed":false});
    let block_path = format!("/api/senders/{sender_id}");
    assert_eq!(
        request(&app, "PATCH", &block_path, Some(blocked.clone()), &sender)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&app, "PATCH", &block_path, Some(blocked), &owner)
            .await
            .status(),
        StatusCode::OK
    );
    assert!(store.connections(&sender_id).unwrap().is_empty());
}

#[tokio::test]
async fn device_events_require_protocol_two_and_emit_only_work_hints() {
    let dir = TestDir::new();
    let app = dir.router().await;
    assert_eq!(
        request(&app, "GET", "/api/device/events", None, &[])
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    let token = "ab".repeat(32);
    let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    let owner = dir.account("event-owner").0;
    let store = dir.store();
    let printer = store.create_printer(&owner, "Events", &digest).unwrap();
    let raster = render::render(render::Post {
        text: "SSE hint".into(),
        ..Default::default()
    })
    .unwrap();
    let preview = store.create_preview(&owner, raster, now()).unwrap();
    store
        .submit(
            &owner,
            &preview,
            &[],
            std::slice::from_ref(&printer.id),
            false,
            "sse-hint",
            now(),
        )
        .unwrap();

    let authorization = format!("Bearer {token}");
    let headers = [("authorization", authorization.as_str())];
    assert_eq!(
        request(&app, "GET", "/api/device/events", None, &headers)
            .await
            .status(),
        StatusCode::UPGRADE_REQUIRED
    );

    let device = [
        ("authorization", authorization.as_str()),
        ("x-warmpost-protocol", "2"),
    ];
    let response = request(&app, "GET", "/api/device/events", None, &device).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream; charset=utf-8"
    );
    let events = String::from_utf8(
        tokio::time::timeout(std::time::Duration::from_secs(3), body(response))
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(events.starts_with(": connected\n\n"));
    assert!(events.contains("event: work\ndata: available\n\n"));
    assert!(!events.contains("authorised"));
}

#[tokio::test]
async fn device_events_notify_work_queued_after_connecting() {
    let dir = TestDir::new();
    let app = dir.router().await;
    let token = "cd".repeat(32);
    let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    let owner = dir.account("event-arrival-owner").0;
    let store = dir.store();
    let printer = store.create_printer(&owner, "Events", &digest).unwrap();
    let authorization = format!("Bearer {token}");
    let device = [
        ("authorization", authorization.as_str()),
        ("x-warmpost-protocol", "2"),
    ];
    let response = request(&app, "GET", "/api/device/events", None, &device).await;
    let mut events = response.into_body().into_data_stream();
    assert_eq!(
        events.next().await.unwrap().unwrap().as_ref(),
        b": connected\n\n"
    );

    let next = tokio::spawn(async move { events.next().await });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let raster = render::render(render::Post {
        text: "Arrived after connect".into(),
        ..Default::default()
    })
    .unwrap();
    let preview = store.create_preview(&owner, raster, now()).unwrap();
    store
        .submit(
            &owner,
            &preview,
            &[],
            std::slice::from_ref(&printer.id),
            false,
            "sse-arrival",
            now(),
        )
        .unwrap();

    let event = tokio::time::timeout(std::time::Duration::from_secs(6), next)
        .await
        .expect("the stream did not report newly queued work")
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(event.as_ref(), b"event: work\ndata: available\n\n");
}

#[tokio::test]
async fn device_events_close_when_the_token_is_revoked() {
    let dir = TestDir::new();
    let app = dir.router().await;
    let token = "ef".repeat(32);
    let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    let owner = dir.account("event-revocation-owner").0;
    let store = dir.store();
    let printer = store.create_printer(&owner, "Events", &digest).unwrap();
    let authorization = format!("Bearer {token}");
    let device = [
        ("authorization", authorization.as_str()),
        ("x-warmpost-protocol", "2"),
    ];
    let response = request(&app, "GET", "/api/device/events", None, &device).await;
    let mut events = response.into_body().into_data_stream();
    assert_eq!(
        events.next().await.unwrap().unwrap().as_ref(),
        b": connected\n\n"
    );

    let next = tokio::spawn(async move { events.next().await });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    store.delete_printer(&owner, &printer.id, now()).unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(6), next)
            .await
            .expect("the stream stayed open after token revocation")
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn receiver_setup_routes_require_owner_session_csrf_and_device_protocol() {
    let dir = TestDir::new();
    let app = dir.router().await;
    let (_, cookie, csrf) = dir.account("Owner");
    let (_, other, other_csrf) = dir.account("Other");
    let headers = [
        ("cookie", cookie.as_str()),
        ("origin", ORIGIN),
        ("x-csrf-token", csrf.as_str()),
    ];
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/receiver-setups",
            Some(json!({"name":"Kitchen"})),
            &[]
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/receiver-setups",
            Some(json!({"name":"Kitchen"})),
            &[("cookie", cookie.as_str())]
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let response = request(
        &app,
        "POST",
        "/api/receiver-setups",
        Some(json!({"name":"Kitchen"})),
        &headers,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let setup = response_json(response).await;
    let path = format!("/api/receiver-setups/{}", setup["id"].as_str().unwrap());
    assert_eq!(
        request(&app, "GET", &path, None, &[("cookie", other.as_str())])
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            &app,
            "DELETE",
            &path,
            None,
            &[
                ("cookie", other.as_str()),
                ("origin", ORIGIN),
                ("x-csrf-token", other_csrf.as_str())
            ]
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    let status = response_json(request(&app, "GET", &path, None, &headers).await).await;
    assert!(status.get("code").is_none());
    assert_eq!(status["state"], "waiting");
    let payload = json!({"code":setup["code"],"token":"a".repeat(64)});
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/device/setup",
            Some(payload.clone()),
            &[]
        )
        .await
        .status(),
        StatusCode::UPGRADE_REQUIRED
    );
    let linked = request(
        &app,
        "POST",
        "/api/device/setup",
        Some(payload),
        &[("x-warmpost-protocol", "2")],
    )
    .await;
    assert_eq!(linked.status(), StatusCode::OK);
    let printer = response_json(linked).await;
    assert!(printer.get("token").is_none());
    let status = response_json(request(&app, "GET", &path, None, &headers).await).await;
    assert_eq!(status["state"], "linked");
    assert_eq!(status["printer_id"], printer["id"]);
    assert!(dir.store().device_printer(&"a".repeat(64), now()).is_ok());
}

#[tokio::test]
async fn pairing_link_claim_requires_session_and_csrf() {
    let dir = TestDir::new();
    let app = dir.router().await;
    let (_, cookie, csrf) = dir.account("Owner");
    let token = "a".repeat(64);
    let claim = "b".repeat(64);
    let bearer = format!("Bearer {token}");
    let device = [
        ("authorization", bearer.as_str()),
        ("x-warmpost-protocol", "2"),
    ];
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/device/pair",
            Some(json!({"claim":claim})),
            &device
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(&app, "POST", "/api/device/pair/status", None, &device)
            .await
            .status(),
        StatusCode::ACCEPTED
    );
    let path = "/api/receiver-pairings/claim";
    let body = Some(json!({"name":"Desk", "claim":claim}));
    assert_eq!(
        request(&app, "POST", &path, body.clone(), &[])
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(
            &app,
            "POST",
            &path,
            body.clone(),
            &[("cookie", cookie.as_str())]
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let response = request(
        &app,
        "POST",
        &path,
        body,
        &[
            ("cookie", cookie.as_str()),
            ("origin", ORIGIN),
            ("x-csrf-token", csrf.as_str()),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response_json(response).await.get("token").is_none());
    let ready = request(&app, "POST", "/api/device/pair/status", None, &device).await;
    assert_eq!(ready.status(), StatusCode::OK);
    assert_eq!(ready.headers().get("x-warmpost-pairing").unwrap(), "linked");
}
