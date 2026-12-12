use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::http::{HeaderMap, HeaderValue, Uri, header};
use hmac::{Hmac, Mac};
use rand::{RngCore, rngs::OsRng};
use serde::Serialize;
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::{ApiError, Result};

const COOKIE: &str = "__Host-warmpost";
pub const SESSION_SECONDS: i64 = 12 * 3600;

pub struct Auth {
    pub origin: HeaderValue,
    key: [u8; 32],
}

#[derive(Serialize)]
pub struct Session {
    pub csrf_token: String,
    pub account_id: String,
    pub account_name: String,
    #[serde(skip)]
    pub key: [u8; 32],
}

impl Auth {
    pub fn new(origin: &str, session_secret: &str) -> anyhow::Result<Self> {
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
        Ok(Self {
            origin: origin.parse()?,
            key,
        })
    }

    pub fn check_origin(&self, headers: &HeaderMap) -> Result<()> {
        if headers.get(header::ORIGIN) != Some(&self.origin) {
            return Err(ApiError::forbidden("The request origin is not allowed."));
        }
        Ok(())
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

    pub fn mint(&self) -> (Session, HeaderValue) {
        let mut token = [0_u8; 32];
        OsRng.fill_bytes(&mut token);
        let cookie = format!(
            "{COOKIE}={}; Max-Age={SESSION_SECONDS}; Path=/; Secure; HttpOnly; SameSite=Strict",
            hex::encode(token)
        );
        (self.session(&token), cookie.parse().expect("valid header"))
    }

    pub fn read_session(&self, headers: &HeaderMap) -> Result<Session> {
        let token = cookie_value(headers, COOKIE)
            .ok_or_else(|| ApiError::unauthorised("Sign in to continue."))?;
        let mut bytes = [0; 32];
        hex::decode_to_slice(token, &mut bytes)
            .map_err(|_| ApiError::unauthorised("Sign in to continue."))?;
        Ok(self.session(&bytes))
    }

    pub fn check_csrf(&self, headers: &HeaderMap, session: &Session) -> Result<()> {
        self.check_origin(headers)?;
        let valid = headers
            .get("x-csrf-token")
            .is_some_and(|value| bool::from(value.as_bytes().ct_eq(session.csrf_token.as_bytes())));
        if !valid {
            return Err(ApiError::forbidden(
                "The session could not verify this request.",
            ));
        }
        Ok(())
    }

    fn session(&self, token: &[u8; 32]) -> Session {
        Session {
            key: self.mac(b"session", token),
            csrf_token: hex::encode(self.mac(b"csrf", token)),
            account_id: String::new(),
            account_name: String::new(),
        }
    }

    fn mac(&self, purpose: &[u8], token: &[u8; 32]) -> [u8; 32] {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("valid HMAC key");
        mac.update(purpose);
        mac.update(token);
        mac.finalize().into_bytes().into()
    }
}

pub fn expired_cookie() -> HeaderValue {
    HeaderValue::from_static(
        "__Host-warmpost=; Max-Age=0; Path=/; Secure; HttpOnly; SameSite=Strict",
    )
}

pub(crate) fn cookie_value<'a>(headers: &'a HeaderMap, cookie_name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find_map(|(name, value)| (name == cookie_name).then_some(value))
}

pub struct RateLimit {
    recent: Mutex<VecDeque<Instant>>,
    count: usize,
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
