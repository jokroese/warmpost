use core::{ffi::CStr, fmt::Write as _};
use embassy_net::{IpEndpoint, Stack, dns::DnsQueryType, tcp::TcpSocket};
use embassy_time::{Duration, Instant, with_timeout};
use heapless::String;
use mbedtls_rs::{
    AuthMode, Certificate, ClientSessionConfig, Session, SessionConfig, TlsReference, X509,
};
use serde::Deserialize;
use warmpost_receiver::{
    delivery::{DeliveryStatus, Key, MAX_ROWS, ROW_BYTES, ReportOutcome, State},
    firmware::{ENVELOPE_BYTES, Manifest, SECTOR_BYTES, SLOT_BYTES},
};

use mbedtls_rs::io::Write as _;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const STATUS_BODY_BYTES: usize = 128;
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
    FirmwareWrite(&'static str),
}

pub struct Claim {
    pub key: Key,
    pub server_time: u64,
    pub server_attempting: bool,
    pub expires: u64,
    pub deadline: Instant,
    pub len: Option<usize>,
}

enum Request<'a> {
    Claim(&'a mut [u8], Instant),
    Report(State),
    Status,
    Setup,
    Pair,
    PairStatus,
    FirmwareStatus,
}

enum Response {
    Claim(Option<Claim>),
    Report(ReportOutcome),
    Status(DeliveryStatus),
    Setup,
    Paired(bool),
    FirmwareStatus,
}

#[derive(Deserialize)]
struct StatusBody<'a> {
    state: &'a str,
    attempted: bool,
    claimed: bool,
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

    /// Keep a single verified TLS connection open while idle. Returning only
    /// wakes the claim loop; an event is never permission to print.
    pub async fn wait_for_work(&self) -> Result<(), Error> {
        let mut rx = [0; 2048];
        let mut tx = [0; 1024];
        let mut raw = [0; 4096];
        let socket = TcpSocket::new(self.stack, &mut rx, &mut tx);
        let mut session = with_timeout(REQUEST_TIMEOUT, self.connect(socket))
            .await
            .map_err(|_| Error::Timeout)??;
        let (start, used, chunked) = with_timeout(REQUEST_TIMEOUT, async {
            let mut header = String::<768>::new();
            write!(header,
                "GET /api/device/events HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nX-Warmpost-Protocol: 2\r\nAccept: text/event-stream\r\nAccept-Encoding: identity\r\nConnection: keep-alive\r\n\r\n",
                self.host, self.token).map_err(|_| Error::Request)?;
            // As with claims, TLS verifies the peer before sending the token.
            session.write_all(header.as_bytes()).await.map_err(Error::Tls)?;
            session.flush().await.map_err(Error::Tls)?;
            let mut used = 0;
            loop {
                let n = session.read(&mut raw[used..]).await.map_err(Error::Tls)?;
                if n == 0 { return Err(Error::Headers); }
                used += n;
                let mut fields = [httparse::EMPTY_HEADER; 32];
                let mut response = httparse::Response::new(&mut fields);
                match response.parse(&raw[..used]).map_err(|_| Error::Headers)? {
                    httparse::Status::Complete(start) => {
                        let status = response.code.ok_or(Error::Headers)?;
                        if status != 200 { return Err(Error::Status(status)); }
                        let content_type = field(response.headers, "Content-Type")?;
                        if !content_type.split(|b| *b == b';').next()
                            .is_some_and(|media| media.trim_ascii().eq_ignore_ascii_case(b"text/event-stream"))
                            || response.headers.iter().any(|h| h.name.eq_ignore_ascii_case("Content-Length"))
                        { return Err(Error::Headers); }
                        if response.headers.iter().any(|h| h.name.eq_ignore_ascii_case("Content-Encoding"))
                            && !field(response.headers, "Content-Encoding")?.eq_ignore_ascii_case(b"identity")
                        { return Err(Error::Headers); }
                        let chunked = transfer_encoded(response.headers);
                        if chunked && !field(response.headers, "Transfer-Encoding")?.eq_ignore_ascii_case(b"chunked")
                        { return Err(Error::Headers); }
                        return Ok((start, used, chunked));
                    }
                    httparse::Status::Partial if used < raw.len() => {}
                    httparse::Status::Partial => return Err(Error::Headers),
                }
            }
        }).await.map_err(|_| Error::Timeout)??;
        let mut decoder = warmpost_receiver::events::Decoder::new(chunked);
        let mut incoming = &raw[start..used];
        loop {
            for byte in incoming {
                if decoder.push(*byte).map_err(|_| Error::Headers)? {
                    return Ok(());
                }
            }
            // The server sends a heartbeat every 20 seconds. A silent or closed
            // stream is abandoned so an outage cannot strand queued work.
            let n = with_timeout(Duration::from_secs(45), session.read(&mut raw))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(Error::Tls)?;
            if n == 0 {
                return Err(Error::Connect);
            }
            incoming = &raw[..n];
        }
    }

    pub async fn register_pairing(&self, claim: &str) -> Result<(), Error> {
        let mut body = String::<96>::new();
        write!(body, "{{\"claim\":\"{}\"}}", claim).map_err(|_| Error::Request)?;
        match self
            .request("/api/device/pair", body.as_bytes(), Request::Pair)
            .await?
        {
            Response::Paired(_) => Ok(()),
            _ => Err(Error::Request),
        }
    }
    pub async fn pairing_ready(&self) -> Result<bool, Error> {
        match self
            .request("/api/device/pair/status", b"", Request::PairStatus)
            .await?
        {
            Response::Paired(ready) => Ok(ready),
            _ => Err(Error::Request),
        }
    }

    pub async fn setup(&self, code: &str) -> Result<(), Error> {
        let mut body = String::<160>::new();
        write!(
            body,
            "{{\"code\":\"{}\",\"token\":\"{}\"}}",
            code, self.token
        )
        .map_err(|_| Error::Request)?;
        match self
            .request("/api/device/setup", body.as_bytes(), Request::Setup)
            .await?
        {
            Response::Setup => Ok(()),
            _ => Err(Error::Request),
        }
    }

    pub async fn claim(&self, buffer: &mut [u8]) -> Result<Option<Claim>, Error> {
        match self
            .request(
                "/api/device/claim",
                b"",
                Request::Claim(buffer, Instant::now()),
            )
            .await?
        {
            Response::Claim(claim) => Ok(claim),
            _ => Err(Error::Request),
        }
    }

    pub async fn report(&self, key: Key, state: State) -> Result<ReportOutcome, Error> {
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
        match self
            .request(&path, body.as_bytes(), Request::Report(state))
            .await?
        {
            Response::Report(outcome) => Ok(outcome),
            _ => Err(Error::Request),
        }
    }

    pub async fn status(&self, key: Key) -> Result<DeliveryStatus, Error> {
        let mut path = String::<80>::new();
        write!(path, "/api/device/jobs/{}/status", key.id()).map_err(|_| Error::Request)?;
        let mut body = String::<80>::new();
        write!(body, "{{\"sha256\":\"{}\"}}", key.digest()).map_err(|_| Error::Request)?;
        match self
            .request(&path, body.as_bytes(), Request::Status)
            .await?
        {
            Response::Status(status) => Ok(status),
            _ => Err(Error::Request),
        }
    }

    pub async fn firmware_status(&self, body: &[u8]) -> Result<(), Error> {
        match self
            .request("/api/device/firmware/status", body, Request::FirmwareStatus)
            .await?
        {
            Response::FirmwareStatus => Ok(()),
            _ => Err(Error::Request),
        }
    }

    pub async fn firmware_manifest(
        &self,
        buffer: &mut [u8; ENVELOPE_BYTES],
    ) -> Result<Option<usize>, Error> {
        let size = self
            .firmware_get("/api/device/firmware/manifest", true, None, |_, bytes| {
                buffer[..bytes.len()].copy_from_slice(bytes);
                Ok(())
            })
            .await?;
        Ok(size)
    }

    pub async fn firmware_image(
        &self,
        manifest: &Manifest,
        mut write_sector: impl FnMut(u32, &[u8]) -> Result<(), &'static str>,
    ) -> Result<(), Error> {
        let result = self.firmware_get(
            &manifest.url,
            false,
            Some(manifest.size),
            |offset, bytes| write_sector(offset, bytes).map_err(Error::FirmwareWrite),
        );
        with_timeout(Duration::from_secs(90), result)
            .await
            .map_err(|_| Error::Timeout)??;
        Ok(())
    }

    async fn firmware_get(
        &self,
        path: &str,
        manifest_request: bool,
        expected_size: Option<u32>,
        mut write_chunk: impl FnMut(u32, &[u8]) -> Result<(), Error>,
    ) -> Result<Option<usize>, Error> {
        let mut rx = [0; 2048];
        let mut tx = [0; 1024];
        let mut session = with_timeout(
            REQUEST_TIMEOUT,
            self.connect(TcpSocket::new(self.stack, &mut rx, &mut tx)),
        )
        .await
        .map_err(|_| Error::Timeout)??;
        let mut raw = [0; 4096];
        let (start, used, size) = with_timeout(REQUEST_TIMEOUT, async {
            let mut header = String::<768>::new();
            write!(header,
                "GET {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nX-Warmpost-Protocol: 2\r\nAccept: application/octet-stream\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n",
                self.host, self.token,
            ).map_err(|_| Error::Request)?;
            session.write_all(header.as_bytes()).await.map_err(Error::Tls)?;
            session.flush().await.map_err(Error::Tls)?;
            let mut used = 0;
            loop {
                let n = session.read(&mut raw[used..]).await.map_err(Error::Tls)?;
                if n == 0 {
                    return Err(Error::Connect);
                }
                used += n;
                let mut fields = [httparse::EMPTY_HEADER; 32];
                let mut response = httparse::Response::new(&mut fields);
                match response.parse(&raw[..used]).map_err(|_| Error::Headers)? {
                    httparse::Status::Complete(start) => {
                        let status = response.code.ok_or(Error::Headers)?;
                        if manifest_request && status == 204 && start == used {
                            return Ok((start, used, None));
                        }
                        if status != 200 {
                            return Err(Error::Status(status));
                        }
                        let size = number(response.headers, "Content-Length")?;
                        let cap = if manifest_request { ENVELOPE_BYTES as u64 } else { u64::from(SLOT_BYTES) };
                        if !(1..=cap).contains(&size)
                            || expected_size.is_some_and(|expected| u64::from(expected) != size)
                            || (used - start) as u64 > size
                            || transfer_encoded(response.headers)
                            || !field(response.headers, "Content-Type")?.eq_ignore_ascii_case(b"application/octet-stream")
                            || (response.headers.iter().any(|h| h.name.eq_ignore_ascii_case("Content-Encoding"))
                                && !field(response.headers, "Content-Encoding")?.eq_ignore_ascii_case(b"identity"))
                        {
                            return Err(Error::Headers);
                        }
                        return Ok((start, used, Some(size as usize)));
                    }
                    httparse::Status::Partial if used < raw.len() => {}
                    httparse::Status::Partial => return Err(Error::Headers),
                }
            }
        }).await.map_err(|_| Error::Timeout)??;
        let Some(size) = size else {
            return Ok(None);
        };

        let mut chunk = [0xff; SECTOR_BYTES as usize];
        let mut incoming = &raw[start..used];
        let mut offset = 0usize;
        while offset < size {
            let len = (size - offset).min(chunk.len());
            let mut copied = incoming.len().min(len);
            chunk[..copied].copy_from_slice(&incoming[..copied]);
            incoming = &incoming[copied..];
            while copied < len {
                let n = with_timeout(REQUEST_TIMEOUT, session.read(&mut chunk[copied..len]))
                    .await
                    .map_err(|_| Error::Timeout)?
                    .map_err(Error::Tls)?;
                if n == 0 {
                    return Err(Error::Connect);
                }
                copied += n;
            }
            let write_len = if manifest_request {
                len
            } else {
                len.next_multiple_of(4)
            };
            chunk[len..write_len].fill(0xff);
            write_chunk(offset as u32, &chunk[..write_len])?;
            offset += len;
        }
        Ok(Some(size))
    }

    async fn connect<'b>(
        &'b self,
        mut socket: TcpSocket<'b>,
    ) -> Result<Session<'b, TcpSocket<'b>>, Error> {
        let ip = *self
            .stack
            .dns_query(self.host, DnsQueryType::A)
            .await
            .map_err(|_| Error::Dns)?
            .first()
            .ok_or(Error::Dns)?;
        socket
            .connect(IpEndpoint::new(ip, 443))
            .await
            .map_err(|_| Error::Connect)?;
        let server_name =
            CStr::from_bytes_with_nul(self.host_name.as_bytes()).map_err(|_| Error::Request)?;
        Session::new(
            self.tls,
            socket,
            &SessionConfig::Client(ClientSessionConfig {
                ca_chain: Some(self.ca.clone()),
                server_name: Some(server_name),
                auth_mode: AuthMode::Required,
                ..ClientSessionConfig::new()
            }),
        )
        .map_err(Error::Tls)
    }

    async fn request(
        &self,
        path: &str,
        body: &[u8],
        request: Request<'_>,
    ) -> Result<Response, Error> {
        with_timeout(REQUEST_TIMEOUT, self.post(path, body, request))
            .await
            .map_err(|_| Error::Timeout)?
    }

    async fn post(&self, path: &str, body: &[u8], request: Request<'_>) -> Result<Response, Error> {
        let mut rx = [0; 2048];
        let mut tx = [0; 1024];
        let mut session = self
            .connect(TcpSocket::new(self.stack, &mut rx, &mut tx))
            .await?;

        let mut header = String::<768>::new();
        write!(
            header,
            "POST {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nX-Warmpost-Protocol: 2\r\nConnection: close\r\nContent-Length: {}\r\n",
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
        loop {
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
                    let incoming = raw.get(start..used).ok_or(Error::Headers)?;
                    return read_response(
                        &mut session,
                        request,
                        status,
                        response.headers,
                        incoming,
                    )
                    .await;
                }
                httparse::Status::Partial if used < raw.len() => {}
                httparse::Status::Partial => return Err(Error::Headers),
            }
        }
    }
}

async fn read_response(
    session: &mut Session<'_, TcpSocket<'_>>,
    request: Request<'_>,
    status: u16,
    headers: &[httparse::Header<'_>],
    incoming: &[u8],
) -> Result<Response, Error> {
    match (request, status) {
        (Request::FirmwareStatus, 204) => Ok(Response::FirmwareStatus),
        (Request::Pair, 204) if field(headers, "X-Warmpost-Pairing")? == b"registered" => {
            Ok(Response::Paired(false))
        }
        (Request::PairStatus, 200) if field(headers, "X-Warmpost-Pairing")? == b"linked" => {
            Ok(Response::Paired(true))
        }
        (Request::PairStatus, 202) if field(headers, "X-Warmpost-Pairing")? == b"waiting" => {
            Ok(Response::Paired(false))
        }
        (Request::Setup, 200) => Ok(Response::Setup),
        (Request::Report(state), _) => {
            let decision = field(headers, "X-Warmpost-Decision").ok();
            ReportOutcome::from_status(state, status, decision)
                .map(Response::Report)
                .ok_or(Error::Status(status))
        }
        (Request::Claim(..), 204) => Ok(Response::Claim(None)),
        (Request::Claim(buffer, started), 200) => {
            let metadata = parse_claim(headers, started)?;
            if let Some(len) = metadata.len {
                let raster = buffer.get_mut(..len).ok_or(Error::Headers)?;
                read_body(session, incoming, raster).await?;
            }
            Ok(Response::Claim(Some(metadata)))
        }
        (Request::Status, 200) => {
            let len = number(headers, "Content-Length")?;
            if !(1..=STATUS_BODY_BYTES as u64).contains(&len)
                || field(headers, "Content-Type")? != b"application/json"
                || transfer_encoded(headers)
            {
                return Err(Error::Headers);
            }
            let mut buffer = [0; STATUS_BODY_BYTES];
            let body = &mut buffer[..len as usize];
            read_body(session, incoming, body).await?;
            let (status, used) =
                serde_json_core::from_slice::<StatusBody<'_>>(body).map_err(|_| Error::Headers)?;
            if used != body.len() {
                return Err(Error::Headers);
            }
            DeliveryStatus::parse(status.state, status.attempted, status.claimed)
                .map(Response::Status)
                .ok_or(Error::Headers)
        }
        (Request::Status, _) => {
            let decision = field(headers, "X-Warmpost-Decision").ok();
            DeliveryStatus::from_http_status(status, decision)
                .map(Response::Status)
                .ok_or(Error::Status(status))
        }
        _ => Err(Error::Status(status)),
    }
}

async fn read_body(
    session: &mut Session<'_, TcpSocket<'_>>,
    incoming: &[u8],
    buffer: &mut [u8],
) -> Result<(), Error> {
    let mut copied = incoming.len();
    if copied > buffer.len() {
        return Err(Error::Headers);
    }
    buffer[..copied].copy_from_slice(incoming);
    while copied < buffer.len() {
        let n = session
            .read(&mut buffer[copied..])
            .await
            .map_err(Error::Tls)?;
        if n == 0 {
            return Err(Error::Headers);
        }
        copied += n;
    }
    Ok(())
}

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

fn number(headers: &[httparse::Header<'_>], name: &str) -> Result<u64, Error> {
    let value = field(headers, name)?;
    if value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
        return Err(Error::Headers);
    }
    core::str::from_utf8(value)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or(Error::Headers)
}

fn transfer_encoded(headers: &[httparse::Header<'_>]) -> bool {
    headers
        .iter()
        .any(|header| header.name.eq_ignore_ascii_case("Transfer-Encoding"))
}

fn parse_claim(headers: &[httparse::Header<'_>], started: Instant) -> Result<Claim, Error> {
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
    let server_time = number(headers, "X-Server-Time")?;
    let expires = number(headers, "X-Expires-At")?;
    if server_time > 4_000_000_000 || expires > 4_000_000_000 {
        return Err(Error::Headers);
    }
    // Server time is in whole seconds. Use the beginning of the request and
    // subtract one second to account for response latency and rounding.
    let seconds_left = expires.saturating_sub(server_time).saturating_sub(1);
    let deadline = started + Duration::from_secs(seconds_left);
    let height = number(headers, "X-Raster-Height").ok();
    let len = height
        .filter(|n| (1..=MAX_ROWS as u64).contains(n))
        .map(|n| n as usize * ROW_BYTES)
        .filter(|len| number(headers, "Content-Length").ok() == Some(*len as u64))
        .filter(|_| {
            field(headers, "Content-Type").ok() == Some(b"application/octet-stream")
                && field(headers, "X-Raster-Version").ok() == Some(b"1")
                && field(headers, "X-Raster-Width").ok() == Some(b"384")
                && !transfer_encoded(headers)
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
