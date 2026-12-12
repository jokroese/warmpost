mod auth;
mod oidc;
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
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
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
    oidc: Option<oidc::Oidc>,
    render_slots: Arc<Semaphore>,
}

impl App {
    fn new(store: Store, auth: Auth, oidc: Option<oidc::Oidc>) -> Self {
        Self {
            store,
            auth,
            login_rate: RateLimit::per_minute(120),
            render_rate: RateLimit::per_minute(600),
            oidc,
            render_slots: Arc::new(Semaphore::new(2)),
        }
    }
}

#[derive(Deserialize)]
struct LoginQuery {
    invite: Option<String>,
}

#[derive(Deserialize)]
struct CallbackQuery {
    state: Option<String>,
    code: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submit {
    preview_id: String,
    #[serde(default)]
    printer_ids: Vec<String>,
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
        .route("/api/session", get(current_session).delete(logout))
        .route("/api/auth/login", get(login))
        .route("/api/auth/callback", get(login_callback))
        .route("/api/auth/signup", get(signup))
        .route("/api/auth/email", get(email_signin))
        .route("/api/auth/account", get(account_settings))
        .route("/api/connections", get(connections))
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
        .route(
            "/api/printers/{id}/invitations",
            get(invitations).post(create_invitation),
        )
        .route(
            "/api/printers/{id}/invitations/{invitation}",
            axum::routing::delete(cancel_invitation),
        )
        .route("/api/printers/{id}/connections", get(grants))
        .route(
            "/api/printers/{id}/connections/{account}",
            axum::routing::patch(update_grant),
        )
        .route("/api/printers/{id}/rotate", post(rotate_printer))
        .route("/api/device/claim", post(claim))
        .route("/api/device/jobs/{id}/report", post(report))
        .route("/api/device/jobs/{id}/status", post(delivery_status))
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
    let mut session = app.auth.read_session(headers)?;
    if mutation {
        app.auth.check_csrf(headers, &session)?;
    }
    let store = app.store.clone();
    let key = session.key;
    let mut record = blocking(move || store.session_account(&key, now()))
        .await?
        .ok_or_else(|| ApiError::unauthorised("Sign in to continue."))?;
    if let Some(provider) = &app.oidc {
        if now() - record.checked_at >= 60 {
            match provider.is_active(&record.provider_token).await {
                Ok(false) => {
                    let store = app.store.clone();
                    blocking(move || store.delete_session(&key)).await?;
                    return Err(ApiError::unauthorised(
                        "Your sign-in has ended. Sign in again.",
                    ));
                }
                Ok(true) => {
                    let store = app.store.clone();
                    blocking(move || store.touch_session(&key, now())).await?;
                }
                // An outage does not extend the fixed, token-bounded session expiry.
                Err(_) => eprintln!("Identity provider revalidation unavailable"),
            }
            let store = app.store.clone();
            record = blocking(move || store.session_account(&key, now()))
                .await?
                .ok_or_else(|| ApiError::unauthorised("Your sign-in has ended. Sign in again."))?;
        }
    }
    session.account_id = record.account.id;
    session.account_name = record.account.name;
    Ok(session)
}

async fn login(State(app): State<Arc<App>>, Query(query): Query<LoginQuery>) -> Response {
    match begin_login(app, query) {
        Ok(response) => response,
        Err(error) => sign_in_error(error),
    }
}

fn begin_login(app: Arc<App>, query: LoginQuery) -> Result<Response> {
    app.login_rate
        .check("Too many sign-in requests. Try again shortly.")?;
    let provider = app
        .oidc
        .as_ref()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "Sign-in is unavailable."))?;
    if let Some(token) = &query.invite {
        validate_invitation_token(token)?;
    }
    let (url, cookie) = provider.begin(query.invite)?;
    let mut response = Redirect::to(&url).into_response();
    response.headers_mut().append(header::SET_COOKIE, cookie);
    Ok(response)
}

fn sign_in_error(error: ApiError) -> Response {
    let reason = match error.status {
        StatusCode::FORBIDDEN => "verify-email",
        StatusCode::SERVICE_UNAVAILABLE => "unavailable",
        StatusCode::TOO_MANY_REQUESTS => "rate-limit",
        _ => "retry",
    };
    Redirect::to(&format!("/?signin_error={reason}")).into_response()
}

async fn email_signin(State(app): State<Arc<App>>) -> Response {
    match &app.oidc {
        Some(provider) => Redirect::to(&provider.email_login_page()).into_response(),
        None => sign_in_error(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Sign-in is unavailable.",
        )),
    }
}

async fn signup(State(app): State<Arc<App>>) -> Response {
    account_page(app, true)
}

async fn account_settings(State(app): State<Arc<App>>) -> Response {
    account_page(app, false)
}

fn account_page(app: Arc<App>, signup: bool) -> Response {
    match &app.oidc {
        Some(provider) => Redirect::to(&provider.account_page(signup)).into_response(),
        None => sign_in_error(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Sign-in is unavailable.",
        )),
    }
}

async fn login_callback(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(query): Query<CallbackQuery>,
) -> Response {
    match complete_login(app, headers, query).await {
        Ok(mut response) => {
            response
                .headers_mut()
                .append(header::SET_COOKIE, oidc::expired_cookie());
            response
        }
        // A stale callback must not clear a newer browser-bound sign-in transaction.
        Err(error) => sign_in_error(error),
    }
}

async fn complete_login(
    app: Arc<App>,
    headers: HeaderMap,
    query: CallbackQuery,
) -> Result<Response> {
    let provider = app
        .oidc
        .as_ref()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "Sign-in is unavailable."))?;
    let login = provider
        .complete(
            &headers,
            query.state.as_deref().unwrap_or_default(),
            query.code.as_deref(),
        )
        .await?;
    let destination = match login.invitation {
        Some(token) => {
            validate_invitation_token(&token)?;
            format!("/?invite={token}")
        }
        None => "/".to_owned(),
    };
    let (session, cookie) = app.auth.mint();
    let expires =
        now() + SESSION_SECONDS.min(login.expires_in.as_secs().min(i64::MAX as u64) as i64);
    blocking(move || {
        let account = app.store.upsert_identity(
            &login.identity.issuer,
            &login.identity.subject,
            &login.identity.name,
        )?;
        app.store.create_session(
            &session.key,
            &account.id,
            expires,
            &login.access_token,
            now(),
        )
    })
    .await?;
    let mut response = Redirect::to(&destination).into_response();
    response.headers_mut().append(header::SET_COOKIE, cookie);
    Ok(response)
}

async fn current_session(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Json<Session>> {
    Ok(Json(authenticate(&app, &headers, false).await?))
}

async fn logout(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<impl IntoResponse> {
    let session = app.auth.read_session(&headers)?;
    app.auth.check_csrf(&headers, &session)?;
    blocking(move || app.store.delete_session(&session.key)).await?;
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, auth::expired_cookie())],
    ))
}

async fn create_preview(State(app): State<Arc<App>>, request: Request) -> Result<Json<PreviewId>> {
    let session = authenticate(&app, request.headers(), true).await?;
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
    for id in &body.printer_ids {
        canonical_id(id, "Printer not found.")?;
    }
    Ok(Json(
        blocking(move || {
            app.store.submit(
                &session.account_id,
                &id,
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
) -> Result<Json<Vec<store::Printer>>> {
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
) -> Result<Json<store::Printer>> {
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

async fn invitations(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<store::Invitation>>> {
    let session = authenticate(&app, &headers, false).await?;
    let id = canonical_id(&id, "Printer not found.")?;
    Ok(Json(
        blocking(move || app.store.invitations(&session.account_id, &id, now())).await?,
    ))
}

async fn create_invitation(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<store::CreatedInvitation>> {
    let session = authenticate(&app, &headers, true).await?;
    let id = canonical_id(&id, "Printer not found.")?;
    Ok(Json(
        blocking(move || app.store.create_invitation(&session.account_id, &id, now())).await?,
    ))
}

async fn cancel_invitation(
    State(app): State<Arc<App>>,
    Path((id, invitation)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode> {
    let session = authenticate(&app, &headers, true).await?;
    let id = canonical_id(&id, "Printer not found.")?;
    let invitation = canonical_id(&invitation, "Invitation not found.")?;
    blocking(move || {
        app.store
            .cancel_invitation(&session.account_id, &id, &invitation, now())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn grants(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<store::Grant>>> {
    let session = authenticate(&app, &headers, false).await?;
    let id = canonical_id(&id, "Printer not found.")?;
    Ok(Json(
        blocking(move || app.store.grants(&session.account_id, &id)).await?,
    ))
}

async fn update_grant(
    State(app): State<Arc<App>>,
    Path((id, sender)): Path<(String, String)>,
    request: Request,
) -> Result<Json<store::Grant>> {
    let session = authenticate(&app, request.headers(), true).await?;
    let id = canonical_id(&id, "Printer not found.")?;
    let sender = canonical_id(&sender, "Connection not found.")?;
    let update: UpdateGrant = read_json(request, SMALL_BODY).await?;
    Ok(Json(
        blocking(move || {
            app.store
                .update_grant(&session.account_id, &id, &sender, update.allowed, now())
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
    let auth = Auth::new(&origin, &required("WARMPOST_SESSION_SECRET")?)?;
    let oidc = oidc::Oidc::new(
        &origin,
        &required("WARMPOST_OIDC_ISSUER")?,
        &required("WARMPOST_OIDC_CLIENT_ID")?,
        &required("WARMPOST_OIDC_CLIENT_SECRET")?,
    )
    .await?;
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
        router(Arc::new(App::new(store, auth, Some(oidc))), static_dir),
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
