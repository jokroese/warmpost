mod auth;
mod store;

use std::{
    env,
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

use auth::{Auth, RateLimit, SESSION_SECONDS, Session};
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
    login_rate: RateLimit,
    render_rate: RateLimit,
    login_slots: Arc<Semaphore>,
    render_slots: Arc<Semaphore>,
}

impl App {
    fn new(store: Store, auth: Auth) -> Self {
        Self {
            store,
            auth,
            login_rate: RateLimit::per_minute(6),
            render_rate: RateLimit::per_minute(30),
            login_slots: Arc::new(Semaphore::new(1)),
            render_slots: Arc::new(Semaphore::new(2)),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submit {
    preview_id: String,
    printer_id: String,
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
        .route(
            "/api/session",
            get(current_session).post(login).delete(logout),
        )
        .route("/api/previews", post(create_preview))
        .route("/api/previews/{image}", get(preview_png))
        .route("/api/jobs", get(recent).post(submit))
        .route("/api/jobs/{id}/cancel", post(cancel))
        .route("/api/jobs/{id}/resolve", post(resolve))
        .route("/api/printers", get(printers).post(create_printer))
        .route("/api/printers/{id}", axum::routing::patch(update_printer))
        .route("/api/printers/{id}/rotate", post(rotate_printer))
        .route("/api/device/claim", post(claim))
        .route("/api/device/jobs/{id}/report", post(report))
        .route_service("/", ServeFile::new(static_dir.join("index.html")))
        .nest_service("/assets", ServeDir::new(static_dir.join("assets")))
        .layer(middleware::from_fn(response_headers))
        .with_state(app)
}

async fn response_headers(request: Request, next: Next) -> Response {
    let static_asset = request.uri().path().starts_with("/assets/");
    let mut response = next.run(request).await;
    let cache_asset = static_asset && response.status().is_success();
    let headers = response.headers_mut();
    for (name, value) in [
        (
            "cache-control",
            if cache_asset {
                "public, max-age=31536000, immutable"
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

async fn authenticate(app: &App, headers: &HeaderMap, mutation: bool) -> Result<Session> {
    let session = app.auth.read_session(headers)?;
    if mutation {
        app.auth.check_csrf(headers, &session)?;
    }
    let store = app.store.clone();
    let key = session.key;
    if !blocking(move || store.has_session(&key, now())).await? {
        return Err(ApiError::unauthorised("Sign in to continue."));
    }
    Ok(session)
}

async fn login(State(app): State<Arc<App>>, request: Request) -> Result<impl IntoResponse> {
    app.auth.check_origin(request.headers())?;
    app.login_rate
        .check("Too many sign-in attempts. Try again in a minute.")?;
    let slot = app
        .login_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::limited("Another sign-in is in progress. Try again shortly."))?;
    let Login { password } = read_json(request, SMALL_BODY).await?;
    let (session, cookie) = blocking(move || {
        let _slot = slot;
        if !auth::verify_password(&password, &app.auth.password_hash) {
            return Err(ApiError::unauthorised("The password is incorrect."));
        }
        let (session, cookie) = app.auth.mint();
        app.store
            .create_session(&session.key, now() + SESSION_SECONDS)?;
        Ok((session, cookie))
    })
    .await?;
    Ok(([(header::SET_COOKIE, cookie)], Json(session)))
}

async fn current_session(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Json<Session>> {
    Ok(Json(authenticate(&app, &headers, false).await?))
}

async fn logout(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<impl IntoResponse> {
    let session = authenticate(&app, &headers, true).await?;
    blocking(move || app.store.delete_session(&session.key)).await?;
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, auth::expired_cookie())],
    ))
}

async fn create_preview(State(app): State<Arc<App>>, request: Request) -> Result<Json<PreviewId>> {
    authenticate(&app, request.headers(), true).await?;
    app.render_rate
        .check("Too many previews. Try again in a minute.")?;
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
            id: app.store.create_preview(raster, now())?,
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
    authenticate(&app, &headers, false).await?;
    let id = canonical_id(image.strip_suffix(".png").unwrap_or_default(), MISSING)?;
    app.render_rate
        .check("Too many previews. Try again in a minute.")?;
    let slot = app
        .render_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::limited("The renderer is busy. Try again shortly."))?;
    let png = blocking(move || {
        let _slot = slot;
        let raster = app
            .store
            .raster(&id, now())?
            .ok_or_else(|| ApiError::missing(MISSING))?;
        raster.preview().map_err(|error| {
            eprintln!("Preview encoding failed: {error}");
            ApiError::internal()
        })
    })
    .await?;
    Ok(([(header::CONTENT_TYPE, "image/png")], png))
}

async fn submit(State(app): State<Arc<App>>, request: Request) -> Result<Json<store::Job>> {
    authenticate(&app, request.headers(), true).await?;
    let body: Submit = read_json(request, SMALL_BODY).await?;
    let id = canonical_id(&body.preview_id, "Preview not found. Make a new preview.")?;
    let printer_id = canonical_id_or_default(&body.printer_id)?;
    Ok(Json(
        blocking(move || app.store.submit(&id, &printer_id, now())).await?,
    ))
}

fn canonical_id_or_default(value: &str) -> Result<String> {
    if value == "default" {
        return Ok(value.to_owned());
    }
    canonical_id(value, "Printer not found.")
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
    authenticate(&app, &headers, false).await?;
    Ok(Json(blocking(move || app.store.printers()).await?))
}

async fn create_printer(
    State(app): State<Arc<App>>,
    request: Request,
) -> Result<Json<PrinterWithToken>> {
    authenticate(&app, request.headers(), true).await?;
    let CreatePrinter { name } = read_json(request, SMALL_BODY).await?;
    let (token, digest) = new_device_token();
    let printer = blocking(move || app.store.create_printer(&name, &digest)).await?;
    Ok(Json(PrinterWithToken { printer, token }))
}

async fn update_printer(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Json<store::Printer>> {
    authenticate(&app, request.headers(), true).await?;
    let id = canonical_id_or_default(&id)?;
    let update: UpdatePrinter = read_json(request, SMALL_BODY).await?;
    if update.name.is_none() && update.enabled.is_none() {
        return Err(ApiError::conflict("No printer change was supplied."));
    }
    Ok(Json(
        blocking(move || {
            app.store
                .update_printer(&id, update.name.as_deref(), update.enabled)
        })
        .await?,
    ))
}

async fn rotate_printer(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Json<PrinterWithToken>> {
    authenticate(&app, request.headers(), true).await?;
    let id = canonical_id_or_default(&id)?;
    let _: serde_json::Value = read_json(request, SMALL_BODY).await?;
    let (token, digest) = new_device_token();
    let printer = blocking(move || app.store.rotate_printer(&id, &digest)).await?;
    Ok(Json(PrinterWithToken { printer, token }))
}

async fn recent(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Json<Vec<store::Job>>> {
    authenticate(&app, &headers, false).await?;
    Ok(Json(blocking(move || app.store.recent(now())).await?))
}

async fn cancel(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>> {
    authenticate(&app, &headers, true).await?;
    let id = canonical_id(&id, "Post not found.")?;
    if !blocking(move || app.store.cancel(&id, now())).await? {
        return Err(ApiError::conflict("The post can no longer be cancelled."));
    }
    Ok(Json(serde_json::json!({"state": "cancelled"})))
}

async fn resolve(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<store::Job>> {
    authenticate(&app, &headers, true).await?;
    let id = canonical_id(&id, "Post not found.")?;
    Ok(Json(blocking(move || app.store.resolve(&id)).await?))
}

async fn claim(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Response> {
    let token = app.auth.device_token(&headers)?.to_owned();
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

async fn report(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> Result<StatusCode> {
    let token = app.auth.device_token(request.headers())?.to_owned();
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
    blocking(move || app.store.report(&printer_id, &id, &sha256, state, now())).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if let Some(command) = env::args().nth(1) {
        anyhow::ensure!(command == "hash-password", "unknown command");
        return auth::hash_password();
    }
    let required = |key: &str| env::var(key).with_context(|| format!("{key} is required"));
    let origin = required("WARMPOST_ORIGIN")?;
    let auth = Auth::new(
        &origin,
        required("WARMPOST_PASSWORD_HASH")?,
        &required("WARMPOST_SESSION_SECRET")?,
    )?;
    let static_dir =
        env::var_os("WARMPOST_STATIC").map_or_else(|| "frontend/dist".into(), PathBuf::from);
    let data_dir = env::var_os("WARMPOST_DATA").map_or_else(|| ".data".into(), PathBuf::from);
    std::fs::create_dir_all(&data_dir).context("could not create the inbox data directory")?;
    let legacy_token = env::var("WARMPOST_DEVICE_TOKEN").ok();
    let store = Store::open(data_dir.join("hosted.sqlite3"), legacy_token.as_deref())?;
    store.cleanup(now())?;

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
        .unwrap_or_else(|_| "127.0.0.1:8000".into())
        .parse()
        .context("invalid WARMPOST_BIND socket address")?;
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .context("could not bind server socket")?;
    eprintln!("Warmpost listening on {}", listener.local_addr()?);
    axum::serve(
        listener,
        router(Arc::new(App::new(store, auth)), static_dir),
    )
    .with_graceful_shutdown(shutdown())
    .await?;
    Ok(())
}

async fn shutdown() {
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
}

#[cfg(test)]
mod tests;
