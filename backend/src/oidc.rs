use std::{
    collections::HashMap,
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};

use axum::http::{HeaderMap, HeaderValue, StatusCode};
use openidconnect::{
    AccessToken, AccessTokenHash, AdditionalProviderMetadata, AsyncHttpClient, AuthenticationFlow,
    AuthorizationCode, ClaimsVerificationError, ClientId, ClientSecret, CsrfToken,
    EndpointMaybeSet, EndpointNotSet, EndpointSet, HttpRequest, HttpResponse, IntrospectionUrl,
    IssuerUrl, Nonce, OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, ProviderMetadata,
    RedirectUrl, RequestTokenError, Scope, SignatureVerificationError, TokenIntrospectionResponse,
    TokenResponse,
    core::{
        CoreAuthDisplay, CoreClaimName, CoreClaimType, CoreClient, CoreClientAuthMethod,
        CoreGrantType, CoreJsonWebKey, CoreJweContentEncryptionAlgorithm,
        CoreJweKeyManagementAlgorithm, CoreResponseMode, CoreResponseType,
        CoreSubjectIdentifierType,
    },
    reqwest::{self, Url},
};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::{ApiError, Result, auth::cookie_value};

const COOKIE: &str = "__Host-warmpost-oidc";
const TRANSACTION_SECONDS: u64 = 600;
const TRANSACTION_TTL: Duration = Duration::from_secs(TRANSACTION_SECONDS);
const MAX_TRANSACTIONS: usize = 1024;
const MAX_PROVIDER_BODY: usize = 256 * 1024;
const KEY_REFRESH_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Deserialize, Serialize)]
struct PocketIdMetadata {
    introspection_endpoint: IntrospectionUrl,
    code_challenge_methods_supported: Vec<String>,
}

impl AdditionalProviderMetadata for PocketIdMetadata {}

type Discovery = ProviderMetadata<
    PocketIdMetadata,
    CoreAuthDisplay,
    CoreClientAuthMethod,
    CoreClaimName,
    CoreClaimType,
    CoreGrantType,
    CoreJweContentEncryptionAlgorithm,
    CoreJweKeyManagementAlgorithm,
    CoreJsonWebKey,
    CoreResponseMode,
    CoreResponseType,
    CoreSubjectIdentifierType,
>;

type ProviderClient = CoreClient<
    EndpointSet,
    EndpointNotSet,
    EndpointSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

pub struct Oidc {
    settings: ProviderSettings,
    client: RwLock<Arc<ProviderClient>>,
    refresh_after: tokio::sync::Mutex<Instant>,
    http: ProviderHttp,
    pending: PendingLogins,
}

pub struct OidcIdentity {
    pub issuer: String,
    pub subject: String,
    pub name: String,
}

pub struct OidcLogin {
    pub identity: OidcIdentity,
    pub invitation: Option<String>,
    pub access_token: String,
    pub expires_in: Duration,
}

impl Oidc {
    pub async fn new(
        origin: &str,
        issuer: &str,
        client_id: &str,
        client_secret: &str,
    ) -> anyhow::Result<Self> {
        let issuer_url =
            Url::parse(issuer).map_err(|_| anyhow::anyhow!("Invalid OIDC issuer URL"))?;
        let allow_http = issuer_url.scheme() == "http";
        anyhow::ensure!(
            allowed_url(&issuer_url, allow_http) && issuer_url.query().is_none(),
            "The OIDC issuer must use HTTPS (HTTP is allowed for localhost) and have no credentials, query or fragment"
        );
        anyhow::ensure!(
            !client_id.trim().is_empty() && !client_secret.trim().is_empty(),
            "The OIDC client ID and secret are required"
        );
        let settings = ProviderSettings {
            issuer: IssuerUrl::new(issuer.to_owned())?,
            callback: RedirectUrl::new(format!("{origin}/api/auth/callback"))?,
            client_id: ClientId::new(client_id.to_owned()),
            client_secret: ClientSecret::new(client_secret.to_owned()),
        };
        let http = ProviderHttp {
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(8))
                .build()?,
            allow_http,
        };
        let client = settings.discover(&http).await?;
        Ok(Self {
            settings,
            client: RwLock::new(Arc::new(client)),
            refresh_after: tokio::sync::Mutex::new(Instant::now()),
            http,
            pending: PendingLogins::default(),
        })
    }

    pub fn account_page(&self, signup: bool) -> String {
        let page = if signup { "signup" } else { "settings/account" };
        format!(
            "{}/{page}",
            self.settings.issuer.as_str().trim_end_matches('/')
        )
    }

    pub fn email_login_page(&self) -> String {
        format!(
            "{}/login/alternative/email",
            self.settings.issuer.as_str().trim_end_matches('/')
        )
    }

    fn client(&self) -> Arc<ProviderClient> {
        self.client.read().expect("OIDC client lock").clone()
    }

    async fn refresh_client(&self, previous: &Arc<ProviderClient>) -> Result<Arc<ProviderClient>> {
        let mut refresh_after = self.refresh_after.lock().await;
        let current = self.client();
        if !Arc::ptr_eq(previous, &current) {
            return Ok(current);
        }
        let now = Instant::now();
        if now < *refresh_after {
            return Err(sign_in_failed());
        }
        *refresh_after = now + KEY_REFRESH_INTERVAL;
        let refreshed = Arc::new(
            self.settings
                .discover(&self.http)
                .await
                .map_err(|_| provider_unavailable())?,
        );
        *self.client.write().expect("OIDC client lock") = refreshed.clone();
        Ok(refreshed)
    }

    pub fn begin(&self, invitation: Option<String>) -> Result<(String, HeaderValue)> {
        let mut browser = [0; 32];
        OsRng.fill_bytes(&mut browser);
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let (url, state, nonce) = self
            .client()
            .authorize_url(
                AuthenticationFlow::<CoreResponseType>::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .set_pkce_challenge(challenge)
            .add_scope(Scope::new("profile".into()))
            .add_scope(Scope::new("email".into()))
            .url();
        let now = Instant::now();
        self.pending.insert(
            state.secret().to_owned(),
            PendingLogin {
                browser,
                verifier,
                nonce,
                invitation,
                expires: now + TRANSACTION_TTL,
            },
            now,
        )?;
        Ok((url.into(), login_cookie(&browser)))
    }

    pub async fn complete(
        &self,
        headers: &HeaderMap,
        state: &str,
        code: Option<&str>,
    ) -> Result<OidcLogin> {
        let login = self.pending.take(headers, state, Instant::now())?;
        let code = code
            .filter(|code| !code.is_empty())
            .ok_or_else(sign_in_failed)?;
        let client = self.client();
        let token_response = client
            .exchange_code(AuthorizationCode::new(code.to_owned()))
            .map_err(|_| ApiError::internal())?
            .set_pkce_verifier(login.verifier)
            .request_async(&self.http)
            .await
            .map_err(|error| match error {
                RequestTokenError::ServerResponse(_) => sign_in_failed(),
                _ => provider_unavailable(),
            })?;
        let verifier = client.id_token_verifier();
        let id_token = token_response.id_token().ok_or_else(sign_in_failed)?;
        let refreshed;
        let (claims, verifier) = match id_token.claims(&verifier, &login.nonce) {
            Ok(claims) => (claims, verifier),
            Err(ClaimsVerificationError::SignatureVerification(
                SignatureVerificationError::NoMatchingKey
                | SignatureVerificationError::DisallowedAlg(_),
            )) => {
                refreshed = self.refresh_client(&client).await?;
                let verifier = refreshed.id_token_verifier();
                let claims = id_token
                    .claims(&verifier, &login.nonce)
                    .map_err(|_| sign_in_failed())?;
                (claims, verifier)
            }
            Err(_) => return Err(sign_in_failed()),
        };
        if claims
            .authorized_party()
            .is_some_and(|party| party != &self.settings.client_id)
        {
            return Err(sign_in_failed());
        }
        if claims.email_verified() != Some(true)
            || !claims
                .email()
                .is_some_and(|email| !email.as_str().trim().is_empty())
        {
            return Err(ApiError::forbidden(
                "Verify your Warmpost account’s email address, then sign in again.",
            ));
        }
        let access_token = token_response.access_token();
        if let Some(expected) = claims.access_token_hash() {
            let actual = AccessTokenHash::from_token(
                access_token,
                id_token.signing_alg().map_err(|_| sign_in_failed())?,
                id_token
                    .signing_key(&verifier)
                    .map_err(|_| sign_in_failed())?,
            )
            .map_err(|_| sign_in_failed())?;
            if &actual != expected {
                return Err(sign_in_failed());
            }
        }
        let subject = claims.subject().as_str();
        if subject.is_empty()
            || subject.len() > 255
            || !subject.is_ascii()
            || access_token.secret().is_empty()
        {
            return Err(sign_in_failed());
        }
        let expires_in = token_response
            .expires_in()
            .filter(|expires_in| expires_in.as_secs() > 0)
            .ok_or_else(sign_in_failed)?;
        let name = claims
            .name()
            .and_then(|names| names.get(None))
            .map(|name| name.as_str())
            .into_iter()
            .chain(
                claims
                    .preferred_username()
                    .map(|username| username.as_str()),
            )
            .map(str::trim)
            .find(|name| !name.is_empty() && !name.chars().any(char::is_control))
            .unwrap_or("Warmpost account")
            .chars()
            .take(100)
            .collect();
        Ok(OidcLogin {
            identity: OidcIdentity {
                issuer: claims.issuer().as_str().to_owned(),
                subject: subject.to_owned(),
                name,
            },
            invitation: login.invitation,
            access_token: access_token.secret().to_owned(),
            expires_in,
        })
    }

    pub async fn is_active(&self, access_token: &str) -> Result<bool> {
        let token = AccessToken::new(access_token.to_owned());
        let response = self
            .client()
            .introspect(&token)
            .set_token_type_hint("access_token")
            .request_async(&self.http)
            .await
            .map_err(|_| provider_unavailable())?;
        Ok(response.active())
    }
}

struct ProviderSettings {
    issuer: IssuerUrl,
    callback: RedirectUrl,
    client_id: ClientId,
    client_secret: ClientSecret,
}

impl ProviderSettings {
    async fn discover(&self, http: &ProviderHttp) -> anyhow::Result<ProviderClient> {
        let metadata = Discovery::discover_async(self.issuer.clone(), http)
            .await
            .map_err(|_| {
                anyhow::anyhow!("Could not discover the OIDC provider or its signing keys")
            })?;
        let provider = metadata.additional_metadata();
        let introspection = provider.introspection_endpoint.clone();
        let token = metadata
            .token_endpoint()
            .ok_or_else(|| anyhow::anyhow!("The OIDC provider has no token endpoint"))?;
        anyhow::ensure!(
            provider
                .code_challenge_methods_supported
                .iter()
                .any(|method| method == "S256"),
            "The OIDC provider must support S256 PKCE"
        );
        anyhow::ensure!(
            [
                metadata.authorization_endpoint().url(),
                token.url(),
                introspection.url()
            ]
            .into_iter()
            .all(|url| allowed_url(url, http.allow_http)),
            "The OIDC provider returned an insecure or invalid endpoint"
        );
        Ok(CoreClient::from_provider_metadata(
            metadata,
            self.client_id.clone(),
            Some(self.client_secret.clone()),
        )
        .set_redirect_uri(self.callback.clone())
        .set_introspection_url(introspection))
    }
}

struct ProviderHttp {
    client: reqwest::Client,
    allow_http: bool,
}

impl<'a> AsyncHttpClient<'a> for ProviderHttp {
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<HttpResponse>> + Send + 'a>>;

    fn call(&'a self, request: HttpRequest) -> Self::Future {
        Box::pin(async move {
            let request = reqwest::Request::try_from(request).map_err(io::Error::other)?;
            if !allowed_url(request.url(), self.allow_http) {
                return Err(io::Error::other("Invalid OIDC provider endpoint"));
            }
            let mut response = self
                .client
                .execute(request)
                .await
                .map_err(io::Error::other)?;
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(io::Error::other)? {
                if chunk.len() > MAX_PROVIDER_BODY - body.len() {
                    return Err(io::Error::other(
                        "OIDC provider response exceeded the size limit",
                    ));
                }
                body.extend_from_slice(&chunk);
            }
            let mut output = HttpResponse::new(body);
            *output.status_mut() = response.status();
            *output.version_mut() = response.version();
            *output.headers_mut() = std::mem::take(response.headers_mut());
            Ok(output)
        })
    }
}

fn allowed_url(url: &Url, allow_http: bool) -> bool {
    let host = url.host_str();
    let loopback = matches!(host, Some("localhost" | "127.0.0.1" | "[::1]"));
    host.is_some()
        && (url.scheme() == "https" || allow_http && loopback && url.scheme() == "http")
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

#[derive(Default)]
struct PendingLogins(Mutex<HashMap<String, PendingLogin>>);

struct PendingLogin {
    browser: [u8; 32],
    verifier: PkceCodeVerifier,
    nonce: Nonce,
    invitation: Option<String>,
    expires: Instant,
}

impl PendingLogins {
    fn insert(&self, state: String, login: PendingLogin, now: Instant) -> Result<()> {
        let mut pending = self.0.lock().expect("OIDC state lock");
        pending.retain(|_, transaction| transaction.expires > now);
        if pending.len() >= MAX_TRANSACTIONS {
            return Err(ApiError::limited(
                "Too many sign-in attempts. Try again shortly.",
            ));
        }
        pending.insert(state, login);
        Ok(())
    }

    fn take(&self, headers: &HeaderMap, state: &str, now: Instant) -> Result<PendingLogin> {
        let value = cookie_value(headers, COOKIE).ok_or_else(sign_in_failed)?;
        let mut browser = [0; 32];
        hex::decode_to_slice(value, &mut browser).map_err(|_| sign_in_failed())?;
        let mut pending = self.0.lock().expect("OIDC state lock");
        let login = pending.get(state).ok_or_else(sign_in_failed)?;
        if login.expires <= now || !bool::from(login.browser.ct_eq(&browser)) {
            return Err(sign_in_failed());
        }
        pending.remove(state).ok_or_else(sign_in_failed)
    }
}

fn sign_in_failed() -> ApiError {
    ApiError::unauthorised("Could not sign in. Start a new sign-in and try again.")
}

fn provider_unavailable() -> ApiError {
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        "The sign-in service is temporarily unavailable.",
    )
}

fn login_cookie(browser: &[u8; 32]) -> HeaderValue {
    format!(
        "{COOKIE}={}; Max-Age={TRANSACTION_SECONDS}; Path=/; Secure; HttpOnly; SameSite=Lax",
        hex::encode(browser)
    )
    .parse()
    .expect("valid OIDC cookie")
}

pub fn expired_cookie() -> HeaderValue {
    HeaderValue::from_static(
        "__Host-warmpost-oidc=; Max-Age=0; Path=/; Secure; HttpOnly; SameSite=Lax",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header;

    fn browser_cookie(browser: &[u8; 32]) -> HeaderMap {
        let cookie = login_cookie(browser);
        let cookie_pair = cookie.to_str().unwrap().split(';').next().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_str(cookie_pair).unwrap());
        headers
    }

    #[tokio::test]
    async fn exchanges_code_and_checks_provider_session() {
        use std::{
            sync::atomic::{AtomicBool, Ordering},
            time::SystemTime,
        };

        use axum::{
            Form, Json, Router,
            routing::{get, post},
        };
        use base64::{
            Engine,
            engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
        };
        use hmac::{Hmac, Mac};
        use serde_json::json;
        use sha2::{Digest, Sha256};
        use tokio::net::TcpListener;

        const APP_ORIGIN: &str = "https://warmpost.example";
        const CLIENT_SECRET: &str = "test-secret-for-local-oidc-provider";
        const CALLBACK: &str = "https://warmpost.example/api/auth/callback";
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let metadata = json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "introspection_endpoint": format!("{issuer}/introspect"),
            "jwks_uri": format!("{issuer}/jwks"),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["HS512"],
            "code_challenge_methods_supported": ["S256"]
        });
        let signing_changed = Arc::new(AtomicBool::new(false));
        let current_signing = signing_changed.clone();
        let requested = Arc::new(Mutex::new(HashMap::<String, String>::new()));
        let authorisation = requested.clone();
        let token_issuer = issuer.clone();
        let provider = Router::new()
            .route("/.well-known/openid-configuration", get(move || async move {
                let mut metadata = metadata;
                if current_signing.load(Ordering::Relaxed) {
                    metadata["id_token_signing_alg_values_supported"] = json!(["HS256"]);
                }
                Json(metadata)
            }))
            .route("/jwks", get(|| async { Json(json!({"keys": []})) }))
            .route("/token", post(move |headers: HeaderMap, Form(form): Form<HashMap<String, String>>| async move {
                let expected = format!("Basic {}", STANDARD.encode(format!("warmpost:{CLIENT_SECRET}")));
                assert_eq!(headers[header::AUTHORIZATION], expected);
                assert_eq!(form["redirect_uri"], CALLBACK);
                let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&form["code_verifier"]));
                let query = authorisation.lock().unwrap();
                assert_eq!(challenge, query["code_challenge"]);
                let nonce = if form["code"] == "mismatched-nonce" { "different-nonce" } else { &query["nonce"] };
                let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
                let claims = json!({
                    "iss": token_issuer, "sub": "pocket-id-subject", "aud": "warmpost",
                    "iat": now, "exp": now + 60, "nonce": nonce,
                    "name": "Jules Example", "email": "jules@example.test", "email_verified": form["code"] != "unverified-email"
                });
                let signed = format!("{}.{}",
                    URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#),
                    URL_SAFE_NO_PAD.encode(claims.to_string()));
                let mut mac = Hmac::<Sha256>::new_from_slice(CLIENT_SECRET.as_bytes()).unwrap();
                mac.update(signed.as_bytes());
                let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
                Json(json!({
                    "id_token": format!("{signed}.{signature}"), "access_token": "provider-token",
                    "token_type": "Bearer", "expires_in": 60
                }))
            }))
            .route("/introspect", post(|Form(form): Form<HashMap<String, String>>| async move {
                assert_eq!(form["token_type_hint"], "access_token");
                Json(json!({"active": form["token"] == "provider-token"}))
            }));
        let server = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
        let oidc = Oidc::new(APP_ORIGIN, &issuer, "warmpost", CLIENT_SECRET)
            .await
            .unwrap();
        assert_eq!(
            oidc.email_login_page(),
            format!("{issuer}/login/alternative/email")
        );
        assert_eq!(oidc.account_page(true), format!("{issuer}/signup"));
        assert_eq!(
            oidc.account_page(false),
            format!("{issuer}/settings/account")
        );
        signing_changed.store(true, Ordering::Relaxed);
        let begin = || {
            let (url, cookie) = oidc.begin(Some("invitation".into())).unwrap();
            let query: HashMap<String, String> = Url::parse(&url)
                .unwrap()
                .query_pairs()
                .into_owned()
                .collect();
            assert_eq!(query["response_type"], "code");
            assert_eq!(query["redirect_uri"], CALLBACK);
            assert_eq!(query["code_challenge_method"], "S256");
            assert!(!url.contains("invitation"));
            let state = query["state"].clone();
            *requested.lock().unwrap() = query;
            let mut headers = HeaderMap::new();
            let pair = cookie.to_str().unwrap().split(';').next().unwrap();
            headers.insert(header::COOKIE, pair.parse().unwrap());
            (headers, state)
        };
        let (headers, state) = begin();
        let login = oidc
            .complete(&headers, &state, Some("valid-code"))
            .await
            .unwrap();
        assert_eq!(login.identity.issuer, issuer);
        assert_eq!(login.identity.subject, "pocket-id-subject");
        assert_eq!(login.identity.name, "Jules Example");
        assert_eq!(login.invitation.as_deref(), Some("invitation"));
        assert_eq!(login.expires_in, Duration::from_secs(60));
        assert!(oidc.is_active(&login.access_token).await.unwrap());
        assert!(!oidc.is_active("revoked-token").await.unwrap());
        let (headers, state) = begin();
        assert!(
            oidc.complete(&headers, &state, Some("mismatched-nonce"))
                .await
                .is_err()
        );
        let (headers, state) = begin();
        let error = oidc
            .complete(&headers, &state, Some("unverified-email"))
            .await
            .err()
            .unwrap();
        assert_eq!(error.status, StatusCode::FORBIDDEN);
        server.abort();
    }

    #[test]
    fn sign_in_state_expires_and_can_only_be_used_once_by_the_original_browser() {
        let browser = [3; 32];
        let headers = browser_cookie(&browser);
        let now = Instant::now();
        let pending = PendingLogins::default();
        let new_login = || PendingLogin {
            browser,
            verifier: PkceCodeVerifier::new("verifier".into()),
            nonce: Nonce::new("nonce".into()),
            invitation: Some("invitation".into()),
            expires: now + TRANSACTION_TTL,
        };
        pending.insert("state".into(), new_login(), now).unwrap();
        assert!(pending.take(&HeaderMap::new(), "state", now).is_err());
        assert!(
            pending
                .take(&browser_cookie(&[4; 32]), "state", now)
                .is_err()
        );
        assert!(pending.take(&headers, "other-state", now).is_err());
        let taken = pending.take(&headers, "state", now).unwrap();
        assert_eq!(taken.invitation.as_deref(), Some("invitation"));
        assert!(pending.take(&headers, "state", now).is_err());
        pending.insert("state".into(), new_login(), now).unwrap();
        assert!(
            pending
                .take(&headers, "state", now + TRANSACTION_TTL)
                .is_err()
        );
    }

    #[test]
    fn sign_in_cookie_is_host_bound_and_allows_the_provider_redirect() {
        let cookie = login_cookie(&[5; 32]);
        let text = cookie.to_str().unwrap();
        assert!(text.starts_with("__Host-warmpost-oidc="));
        assert!(text.ends_with("; Max-Age=600; Path=/; Secure; HttpOnly; SameSite=Lax"));
        assert!(expired_cookie().to_str().unwrap().contains("Max-Age=0"));
    }

    #[test]
    fn provider_urls_require_https_except_for_local_development() {
        let allows = |url: &str, local| allowed_url(&Url::parse(url).unwrap(), local);
        assert!(allows("https://id.example.test/issuer", false));
        assert!(allows("http://localhost:3000/issuer", true));
        assert!(allows("http://[::1]:3000/issuer", true));
        assert!(!allows("http://localhost:3000/issuer", false));
        assert!(!allows("http://id.example.test/issuer", true));
        assert!(!allows("https://username@id.example.test/issuer", false));
        assert!(!allows("https://id.example.test/issuer#fragment", false));
    }
}
