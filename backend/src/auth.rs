use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use reqwest::{Client, Method, Response, Url, redirect::Policy};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::{ApiError, Result};

pub const ISSUER: &str = "better-auth";
const MAX_SESSION_BODY: usize = 16 * 1024;

pub struct Auth {
    origin: HeaderValue,
    key: [u8; 32],
    provider: Url,
    client: Client,
}

#[derive(Serialize)]
pub struct Session {
    pub csrf_token: String,
    pub account_id: String,
    pub account_name: String,
}

pub struct VerifiedSession {
    pub csrf_token: String,
    pub subject: String,
    pub account_name: String,
}

#[derive(Deserialize)]
struct ProviderResponse {
    session: ProviderSession,
    user: ProviderUser,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderSession {
    id: String,
    user_id: String,
    expires_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderUser {
    id: String,
    email_verified: bool,
    name: String,
}

impl Auth {
    pub fn new(origin: &str, session_secret: &str, provider: &str) -> anyhow::Result<Self> {
        let uri: Uri = origin.parse()?;
        let is_loopback = matches!(uri.host(), Some("localhost" | "127.0.0.1" | "[::1]"));
        let authority = uri
            .authority()
            .ok_or_else(|| anyhow::anyhow!("missing origin host"))?;
        anyhow::ensure!(
            (uri.scheme_str() == Some("https") || is_loopback && uri.scheme_str() == Some("http"))
                && origin == format!("{}://{authority}", uri.scheme_str().unwrap_or_default())
                && !authority.as_str().contains('@'),
            "WARMPOST_ORIGIN must be an HTTPS browser origin without a path or trailing slash (HTTP allowed for localhost)"
        );
        let mut key = [0; 32];
        hex::decode_to_slice(session_secret, &mut key).map_err(|_| {
            anyhow::anyhow!("WARMPOST_SESSION_SECRET must contain 64 hexadecimal digits")
        })?;
        let provider = Url::parse(provider)?;
        let provider_loopback = matches!(
            provider.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]")
        );
        anyhow::ensure!(
            (provider.scheme() == "https" || provider_loopback && provider.scheme() == "http")
                && provider.host().is_some()
                && provider.path() == "/"
                && provider.username().is_empty()
                && provider.password().is_none()
                && provider.query().is_none()
                && provider.fragment().is_none(),
            "WARMPOST_AUTH_URL must be an HTTPS origin or an HTTP loopback origin"
        );
        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self {
            origin: origin.parse()?,
            key,
            provider,
            client,
        })
    }

    pub fn check_origin(&self, headers: &HeaderMap) -> Result<()> {
        if headers.get(header::ORIGIN) != Some(&self.origin) {
            return Err(ApiError::forbidden("The request origin is not allowed."));
        }
        Ok(())
    }

    pub fn verify_internal_secret(&self, candidate: &[u8]) -> bool {
        let Ok(candidate) = std::str::from_utf8(candidate) else {
            return false;
        };
        let mut key = [0; 32];
        if hex::decode_to_slice(candidate, &mut key).is_err() {
            return false;
        }
        bool::from(self.key.ct_eq(&key))
    }

    pub fn device_token<'a>(&self, headers: &'a HeaderMap) -> Result<&'a str> {
        let token = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "))
            .filter(|token| (32..=128).contains(&token.len()))
            .ok_or_else(|| ApiError::unauthorised("Device authentication required."))?;
        std::str::from_utf8(token)
            .map_err(|_| ApiError::unauthorised("Device authentication required."))
    }

    pub async fn verify(&self, headers: &HeaderMap) -> Result<VerifiedSession> {
        let mut response = self
            .provider_request(
                Method::GET,
                "/api/auth/get-session?disableCookieCache=true&disableRefresh=true",
                headers,
            )
            .await?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| provider_unavailable())? {
            if body.len() + chunk.len() > MAX_SESSION_BODY {
                return Err(invalid_provider_response());
            }
            body.extend_from_slice(&chunk);
        }
        let ProviderResponse { session, user } =
            serde_json::from_slice::<Option<ProviderResponse>>(&body)
                .map_err(|_| invalid_provider_response())?
                .ok_or_else(sign_in_required)?;
        let expires_at = DateTime::parse_from_rfc3339(&session.expires_at)
            .map_err(|_| invalid_provider_response())?;
        if !valid_id(&session.id) || !valid_id(&user.id) || session.user_id != user.id {
            return Err(invalid_provider_response());
        }
        if !user.email_verified || expires_at <= DateTime::<Utc>::from(SystemTime::now()) {
            return Err(sign_in_required());
        }
        let name: String = user
            .name
            .chars()
            .filter(|character| !character.is_control())
            .collect();
        Ok(VerifiedSession {
            csrf_token: self.csrf_token(&session.id),
            subject: user.id,
            account_name: name.trim().chars().take(120).collect(),
        })
    }

    pub async fn sign_out(&self, headers: &HeaderMap) -> Result<HeaderMap> {
        let response = self
            .provider_request(Method::POST, "/api/auth/sign-out", headers)
            .await?;
        let mut headers = HeaderMap::new();
        for value in response.headers().get_all(header::SET_COOKIE) {
            headers.append(header::SET_COOKIE, value.clone());
        }
        Ok(headers)
    }

    async fn provider_request(
        &self,
        method: Method,
        path: &str,
        headers: &HeaderMap,
    ) -> Result<Response> {
        if !headers.contains_key(header::COOKIE) {
            return Err(sign_in_required());
        }
        let url = self
            .provider
            .join(path)
            .expect("fixed Better Auth endpoint");
        let mut upstream = self.client.request(method.clone(), url);
        for value in headers.get_all(header::COOKIE) {
            let mut cookie = value.clone();
            cookie.set_sensitive(true);
            upstream = upstream.header(header::COOKIE, cookie);
        }
        if method == Method::POST {
            upstream = upstream
                .header(header::ORIGIN, self.origin.clone())
                .header(header::CONTENT_TYPE, "application/json")
                .body("{}");
        }
        let response = upstream.send().await.map_err(|_| provider_unavailable())?;
        if !response.status().is_success() {
            return Err(provider_unavailable());
        }
        Ok(response)
    }

    pub fn check_csrf(&self, headers: &HeaderMap, token: &str) -> Result<()> {
        self.check_origin(headers)?;
        let valid = headers
            .get("x-csrf-token")
            .is_some_and(|value| bool::from(value.as_bytes().ct_eq(token.as_bytes())));
        if !valid {
            return Err(ApiError::forbidden(
                "The session could not verify this request.",
            ));
        }
        Ok(())
    }

    pub(crate) fn csrf_token(&self, session_id: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("valid HMAC key");
        mac.update(b"warmpost/better-auth/csrf\0");
        mac.update(session_id.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 255 && id.bytes().all(|byte| byte.is_ascii_graphic())
}

fn sign_in_required() -> ApiError {
    ApiError::unauthorised("Sign in to continue.")
}

fn provider_unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "Sign-in is unavailable. Try again shortly.",
    )
}

fn invalid_provider_response() -> ApiError {
    ApiError::new(StatusCode::BAD_GATEWAY, "Sign-in could not be verified.")
}

pub struct RateLimit {
    recent: Mutex<VecDeque<Instant>>,
    count: usize,
}

struct KeyedWindow {
    recent: VecDeque<Instant>,
    last_seen: Instant,
}

pub struct KeyedRateLimit {
    windows: Mutex<HashMap<String, KeyedWindow>>,
    count: usize,
    max_keys: usize,
}

impl RateLimit {
    pub fn per_minute(count: usize) -> Self {
        Self {
            recent: Mutex::new(VecDeque::with_capacity(count)),
            count,
        }
    }

    pub fn check(&self, message: &'static str) -> Result<()> {
        let now = Instant::now();
        let mut recent = self.recent.lock().expect("rate limiter lock");
        while recent
            .front()
            .is_some_and(|time| now.duration_since(*time) >= Duration::from_secs(60))
        {
            recent.pop_front();
        }
        if recent.len() >= self.count {
            return Err(ApiError::limited(message));
        }
        recent.push_back(now);
        Ok(())
    }
}

impl KeyedRateLimit {
    pub fn per_minute(count: usize, max_keys: usize) -> Self {
        Self {
            windows: Mutex::new(HashMap::with_capacity(max_keys)),
            count,
            max_keys: max_keys.max(1),
        }
    }

    pub fn check(&self, key: &str, message: &'static str) -> Result<()> {
        let now = Instant::now();
        let mut windows = self.windows.lock().expect("keyed rate limiter lock");
        if let Some(window) = windows.get_mut(key) {
            while window
                .recent
                .front()
                .is_some_and(|time| now.duration_since(*time) >= Duration::from_secs(60))
            {
                window.recent.pop_front();
            }
            window.last_seen = now;
            if window.recent.len() >= self.count {
                return Err(ApiError::limited(message));
            }
            window.recent.push_back(now);
            return Ok(());
        }

        if windows.len() >= self.max_keys {
            if let Some(oldest) = windows
                .iter()
                .min_by_key(|(_, window)| window.last_seen)
                .map(|(key, _)| key.clone())
            {
                windows.remove(&oldest);
            }
        }
        let mut recent = VecDeque::with_capacity(self.count);
        recent.push_back(now);
        windows.insert(
            key.to_owned(),
            KeyedWindow {
                recent,
                last_seen: now,
            },
        );
        Ok(())
    }
}

#[cfg(test)]
mod keyed_rate_limit_tests {
    use super::KeyedRateLimit;

    #[test]
    fn rate_limits_each_key_independently() {
        let limit = KeyedRateLimit::per_minute(1, 4);

        assert!(limit.check("198.51.100.1", "limited").is_ok());
        assert!(limit.check("198.51.100.1", "limited").is_err());
        assert!(limit.check("198.51.100.2", "limited").is_ok());
    }

    #[test]
    fn bounds_keyed_state() {
        let limit = KeyedRateLimit::per_minute(10, 3);

        for index in 0..20 {
            limit.check(&format!("account-{index}"), "limited").unwrap();
        }

        assert_eq!(limit.windows.lock().unwrap().len(), 3);
    }
}
