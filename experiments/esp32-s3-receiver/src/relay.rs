use core::{ffi::CStr, fmt::Write as _};
use embassy_net::{IpEndpoint, Stack, dns::DnsQueryType, tcp::TcpSocket};
use embassy_time::{Duration, Instant, with_timeout};
use heapless::String;
use mbedtls_rs::{
    AuthMode, Certificate, ClientSessionConfig, Session, SessionConfig, TlsReference, X509,
};
use warmpost_receiver::delivery::{Key, MAX_ROWS, ROW_BYTES, State};

use mbedtls_rs::io::Write as _;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const CA: &CStr = match CStr::from_bytes_with_nul(
    concat!(
        include_str!("../isrg-root-x1.pem"),
        include_str!("../gts-root-r4.pem"),
        "\0"
    )
    .as_bytes(),
) {
    Ok(ca) => ca,
    Err(_) => panic!("invalid CA file"),
};

#[derive(Clone, Copy, Debug)]
pub enum Error {
    Dns,
    Connect,
    Tls(mbedtls_rs::SessionError),
    Headers,
    Timeout,
    Request,
    Status(u16),
}

pub struct Claim {
    pub key: Key,
    pub server_time: u64,
    pub server_attempting: bool,
    pub expires: u64,
    pub deadline: Instant,
    pub len: Option<usize>,
}

pub struct Relay<'a> {
    stack: Stack<'a>,
    tls: TlsReference<'a>,
    host: &'a str,
    host_name: String<254>,
    token: &'a str,
    ca: Certificate<'static>,
}

impl<'a> Relay<'a> {
    pub fn new(stack: Stack<'a>, tls: TlsReference<'a>, host: &'a str, token: &'a str) -> Self {
        let mut host_name = String::try_from(host).expect("relay host length");
        host_name.push('\0').expect("relay host terminator");
        Self {
            stack,
            tls,
            host,
            host_name,
            token,
            ca: Certificate::new(X509::PEM(CA)).expect("parse TLS trust roots"),
        }
    }

    pub async fn claim(&self, buffer: &mut [u8]) -> Result<Option<Claim>, Error> {
        let started = Instant::now();
        with_timeout(
            REQUEST_TIMEOUT,
            self.post("/api/device/claim", b"", Some((buffer, started))),
        )
        .await
        .map_err(|_| Error::Timeout)?
    }

    pub async fn report(&self, key: Key, state: State) -> Result<(), Error> {
        let mut path = String::<80>::new();
        write!(path, "/api/device/jobs/{}/report", key.id()).map_err(|_| Error::Request)?;
        let mut body = String::<120>::new();
        write!(
            body,
            "{{\"sha256\":\"{}\",\"state\":\"{}\"}}",
            key.digest(),
            state.as_str()
        )
        .map_err(|_| Error::Request)?;
        with_timeout(REQUEST_TIMEOUT, self.post(&path, body.as_bytes(), None))
            .await
            .map_err(|_| Error::Timeout)??;
        Ok(())
    }

    async fn post(
        &self,
        path: &str,
        body: &[u8],
        claim: Option<(&mut [u8], Instant)>,
    ) -> Result<Option<Claim>, Error> {
        let ip = *self
            .stack
            .dns_query(self.host, DnsQueryType::A)
            .await
            .map_err(|_| Error::Dns)?
            .first()
            .ok_or(Error::Dns)?;
        let mut rx = [0; 2048];
        let mut tx = [0; 1024];
        let mut socket = TcpSocket::new(self.stack, &mut rx, &mut tx);
        socket
            .connect(IpEndpoint::new(ip, 443))
            .await
            .map_err(|_| Error::Connect)?;
        let server_name =
            CStr::from_bytes_with_nul(self.host_name.as_bytes()).map_err(|_| Error::Request)?;
        let mut session = Session::new(
            self.tls,
            socket,
            &SessionConfig::Client(ClientSessionConfig {
                ca_chain: Some(self.ca.clone()),
                server_name: Some(server_name),
                auth_mode: AuthMode::Required,
                ..ClientSessionConfig::new()
            }),
        )
        .map_err(Error::Tls)?;

        let mut header = String::<768>::new();
        write!(
            header,
            "POST {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nConnection: close\r\nContent-Length: {}\r\n",
            self.host, self.token, body.len()
        ).map_err(|_| Error::Request)?;
        if !body.is_empty() {
            header
                .push_str("Content-Type: application/json\r\n")
                .map_err(|_| Error::Request)?;
        }
        header.push_str("\r\n").map_err(|_| Error::Request)?;
        // Mbed TLS completes chain, date and hostname verification before accepting writes.
        session
            .write_all(header.as_bytes())
            .await
            .map_err(Error::Tls)?;
        if !body.is_empty() {
            session.write_all(body).await.map_err(Error::Tls)?;
        }
        session.flush().await.map_err(Error::Tls)?;

        let mut raw = [0; 4096];
        let mut used = 0;
        let parsed = loop {
            let n = session.read(&mut raw[used..]).await.map_err(Error::Tls)?;
            if n == 0 {
                return Err(Error::Headers);
            }
            used += n;
            let mut fields = [httparse::EMPTY_HEADER; 32];
            let mut response = httparse::Response::new(&mut fields);
            match response.parse(&raw[..used]).map_err(|_| Error::Headers)? {
                httparse::Status::Complete(start) => {
                    let status = response.code.ok_or(Error::Headers)?;
                    if status == 204 {
                        return Ok(None);
                    }
                    let Some((_, started)) = claim.as_ref() else {
                        return Err(Error::Status(status));
                    };
                    if status != 200 {
                        return Err(Error::Status(status));
                    }
                    break (start, parse_claim(response.headers, *started)?);
                }
                httparse::Status::Partial if used < raw.len() => {}
                httparse::Status::Partial => return Err(Error::Headers),
            }
        };

        let (start, metadata) = parsed;
        let (buffer, _) = claim.ok_or(Error::Request)?;
        if let Some(len) = metadata.len {
            let raster = buffer.get_mut(..len).ok_or(Error::Headers)?;
            let incoming = raw.get(start..used).ok_or(Error::Headers)?;
            let mut copied = incoming.len();
            if copied > len {
                return Err(Error::Headers);
            }
            raster[..copied].copy_from_slice(incoming);
            while copied < len {
                let n = session
                    .read(&mut raster[copied..])
                    .await
                    .map_err(Error::Tls)?;
                if n == 0 {
                    return Err(Error::Headers);
                }
                copied += n;
            }
        }
        Ok(Some(metadata))
    }
}

fn parse_claim(headers: &[httparse::Header<'_>], started: Instant) -> Result<Claim, Error> {
    fn field<'a>(headers: &[httparse::Header<'a>], name: &str) -> Result<&'a [u8], Error> {
        let mut matching = headers
            .iter()
            .filter(|header| header.name.eq_ignore_ascii_case(name));
        let first = matching.next().ok_or(Error::Headers)?;
        if matching.next().is_some() {
            return Err(Error::Headers);
        }
        Ok(first.value)
    }
    let number = |name| -> Result<u64, Error> {
        let value = field(headers, name)?;
        if value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
            return Err(Error::Headers);
        }
        core::str::from_utf8(value)
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or(Error::Headers)
    };

    let key = Key::parse(
        field(headers, "X-Delivery-Id")?,
        field(headers, "X-Raster-Sha256")?,
    )
    .ok_or(Error::Headers)?;
    let server_attempting = match field(headers, "X-Delivery-State")? {
        b"attempting" => true,
        b"queued" | b"received" => false,
        _ => return Err(Error::Headers),
    };
    let server_time = number("X-Server-Time")?;
    let expires = number("X-Expires-At")?;
    if server_time > 4_000_000_000 || expires > 4_000_000_000 {
        return Err(Error::Headers);
    }
    // Server time is in whole seconds. Use the beginning of the request and
    // subtract one second to account for response latency and rounding.
    let seconds_left = expires.saturating_sub(server_time).saturating_sub(1);
    let deadline = started + Duration::from_secs(seconds_left);
    let height = number("X-Raster-Height").ok();
    let len = height
        .filter(|n| (1..=MAX_ROWS as u64).contains(n))
        .map(|n| n as usize * ROW_BYTES)
        .filter(|len| number("Content-Length").ok() == Some(*len as u64))
        .filter(|_| {
            field(headers, "Content-Type").ok() == Some(b"application/octet-stream")
                && field(headers, "X-Raster-Version").ok() == Some(b"1")
                && field(headers, "X-Raster-Width").ok() == Some(b"384")
                && !headers
                    .iter()
                    .any(|header| header.name.eq_ignore_ascii_case("Transfer-Encoding"))
        });
    Ok(Claim {
        key,
        server_time,
        server_attempting,
        expires,
        deadline,
        len,
    })
}
