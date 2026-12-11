use std::{
    collections::VecDeque,
    io::{self, Read},
    sync::Mutex,
    time::{Duration, Instant},
};

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::http::{HeaderMap, HeaderValue, Uri, header};
use hmac::{Hmac, Mac};
use rand::{RngCore, rngs::OsRng};
use serde::Serialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::{ApiError, Result};

const COOKIE: &str = "__Host-warmpost";
pub const SESSION_SECONDS: i64 = 12 * 3600;

pub struct Auth {
    pub origin: HeaderValue,
    pub password_hash: String,
    key: [u8; 32],
    device_digest: [u8; 32],
}

#[derive(Serialize)]
pub struct Session {
    pub csrf_token: String,
    #[serde(skip)]
    pub key: [u8; 32],
}

impl Auth {
    pub fn new(
        origin: &str,
        password_hash: String,
        session_secret: &str,
        device_token: &str,
    ) -> anyhow::Result<Self> {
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
        let hash = PasswordHash::new(&password_hash)
            .map_err(|_| anyhow::anyhow!("invalid WARMPOST_PASSWORD_HASH"))?;
        anyhow::ensure!(
            hash.algorithm.as_str() == "argon2id"
                && hash.salt.is_some()
                && hash.hash.is_some()
                && argon2::Params::try_from(&hash).is_ok(),
            "WARMPOST_PASSWORD_HASH must contain an Argon2id PHC hash"
        );
        let mut key = [0; 32];
        hex::decode_to_slice(session_secret, &mut key).map_err(|_| {
            anyhow::anyhow!("WARMPOST_SESSION_SECRET must contain 64 hexadecimal digits")
        })?;
        anyhow::ensure!(
            (32..=128).contains(&device_token.len())
                && device_token.bytes().all(|b| b.is_ascii_graphic()),
            "WARMPOST_DEVICE_TOKEN must contain 32 to 128 printable ASCII characters without whitespace"
        );
        Ok(Self {
            origin: origin.parse()?,
            password_hash,
            key,
            device_digest: Sha256::digest(device_token).into(),
        })
    }

    pub fn check_origin(&self, headers: &HeaderMap) -> Result<()> {
        if headers.get(header::ORIGIN) != Some(&self.origin) {
            return Err(ApiError::forbidden("The request origin is not allowed."));
        }
        Ok(())
    }

    pub fn check_device(&self, headers: &HeaderMap) -> Result<()> {
        let token = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "))
            .filter(|token| (32..=128).contains(&token.len()))
            .ok_or_else(|| ApiError::unauthorised("Device authentication required."))?;
        let digest = Sha256::digest(token);
        if !bool::from(self.device_digest.ct_eq(digest.as_slice())) {
            return Err(ApiError::unauthorised("Device authentication required."));
        }
        Ok(())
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
        let token = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|cookies| cookies.split(';'))
            .filter_map(|cookie| cookie.trim().split_once('='))
            .find_map(|(name, token)| (name == COOKIE).then_some(token))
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

pub fn verify_password(password: &str, encoded_hash: &str) -> bool {
    password.len() <= 1024
        && PasswordHash::new(encoded_hash).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(password.as_bytes(), &hash)
                .is_ok()
        })
}

pub fn hash_password() -> anyhow::Result<()> {
    let mut password = String::new();
    io::stdin().take(1027).read_to_string(&mut password)?;
    let password = password.strip_suffix('\n').unwrap_or(&password);
    let password = password.strip_suffix('\r').unwrap_or(password);
    anyhow::ensure!(
        (1..=1024).contains(&password.len()),
        "Enter a password of 1 to 1024 bytes."
    );
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|_| anyhow::anyhow!("could not hash password"))?;
    println!("{hash}");
    Ok(())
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
