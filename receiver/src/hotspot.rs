use crate::{
    clock, printer,
    provision::{AddressType, Provisioning},
    relay::Relay,
    storage::{CONFIG_BYTES, Storage},
};
use core::fmt::Write as _;
use embassy_futures::{join::join4, select::select};
use embassy_net::{
    IpEndpoint, Ipv4Address, Ipv4Cidr, Stack, StackResources, StaticConfigV4,
    tcp::TcpSocket,
    udp::{PacketMetadata, UdpSocket},
};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_io_async::Write as _;
use esp_hal::{
    peripherals::{BT, WIFI},
    rng::Trng,
};
use esp_radio::wifi::{
    AuthenticationMethod, Config, ControllerConfig, PowerSaveMode, WifiController,
    ap::AccessPointConfig, sta::StationConfig,
};
use heapless::{String, Vec};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Saved {
    password: String<32>,
    suffix: String<6>,
    pending: Option<Pending>,
    #[serde(default)]
    setup_token: String<256>,
    #[serde(default)]
    setup_claim: String<64>,
}
#[derive(Serialize, Deserialize, Clone)]
struct Pending {
    config: Provisioning,
    code: String<64>,
    #[serde(default)]
    pairing: bool,
    #[serde(default)]
    network_ready: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    wifi_ssid: String<32>,
    wifi_password: String<64>,
    printer_mac: String<17>,
    printer_address_type: AddressType,
}
fn random_hex<const N: usize>(rng: &Trng, bytes: usize) -> String<N> {
    let mut result = String::new();
    for _ in 0..bytes {
        let _ = write!(result, "{:02x}", rng.random() as u8);
    }
    result
}
fn readable_password(rng: &Trng) -> String<32> {
    let mut password = String::new();
    for _ in 0..4 {
        password
            .push_str(warmpost_receiver::setup_words::WORDS[(rng.random() & 255) as usize])
            .unwrap();
        password.push('-').unwrap();
    }
    write!(password, "{:04}", rng.random() % 10000).unwrap();
    password
}
fn save(storage: &mut Storage, saved: &Saved) -> Result<(), &'static str> {
    let mut buf = [0; CONFIG_BYTES];
    let n = serde_json_core::to_slice(saved, &mut buf).map_err(|_| "Setup is too large.")?;
    let result = storage.save_setup(&buf[..n]);
    buf.fill(0);
    result
}
fn load(storage: &mut Storage) -> Option<Saved> {
    let mut buf = [0; CONFIG_BYTES];
    let mut scratch = [0; 256];
    let result = storage.load_setup(&mut buf).and_then(|n| {
        serde_json_core::from_slice_escaped::<Saved>(&buf[..n], &mut scratch)
            .ok()
            .filter(|(_, used)| *used == n)
            .map(|s| s.0)
    });
    buf.fill(0);
    scratch.fill(0);
    result
}
pub fn pending(storage: &mut Storage) -> bool {
    let mut buf = [0; CONFIG_BYTES];
    let saved = load(storage);
    buf.fill(0);
    let Some(Pending {
        config,
        network_ready,
        ..
    }) = saved.and_then(|s| s.pending)
    else {
        return false;
    };
    let active = storage
        .load_config(&mut buf)
        .and_then(|n| Provisioning::parse(&buf[..n]));
    buf.fill(0);
    !network_ready && !active.is_some_and(|a| a.token == config.token)
}

pub fn awaiting_claim(storage: &mut Storage) -> Option<Provisioning> {
    let pending = load(storage)?.pending?;
    if !pending.pairing || !pending.network_ready {
        return None;
    }
    let mut buf = [0; CONFIG_BYTES];
    let active = storage
        .load_config(&mut buf)
        .and_then(|n| Provisioning::parse(&buf[..n]));
    buf.fill(0);
    if active.is_some_and(|a| a.token == pending.config.token) {
        None
    } else {
        Some(pending.config)
    }
}
pub fn activate(storage: &mut Storage, config: &Provisioning) -> Result<(), &'static str> {
    let mut buf = [0; CONFIG_BYTES];
    let n = serde_json_core::to_slice(config, &mut buf)
        .map_err(|_| "Could not encode receiver settings.")?;
    let result = storage.save_config(&buf[..n]);
    buf.fill(0);
    result
}
const SETUP_HOST: &str = match option_env!("WARMPOST_SETUP_HOST") {
    Some(host) => host,
    None => "warmpost.jobi.is",
};

pub async fn run(
    wifi: WIFI<'static>,
    bt: &mut BT<'static>,
    address: [u8; 6],
    storage: &mut Storage,
    rng: &Trng,
) -> ! {
    let mut buf = [0; CONFIG_BYTES];
    let loaded = load(storage);
    let mut changed = loaded.is_none();
    let mut saved = loaded.unwrap_or_else(|| Saved {
        password: readable_password(rng),
        suffix: random_hex(rng, 3),
        pending: None,
        setup_token: String::new(),
        setup_claim: String::new(),
    });
    buf.fill(0);
    // Completed pending data is retained until the next deliberate setup. This
    // avoids an erase between acknowledging enrolment and saving the active config.
    let active = storage
        .load_config(&mut buf)
        .and_then(|n| Provisioning::parse(&buf[..n]));
    buf.fill(0);
    if saved
        .pending
        .as_ref()
        .is_some_and(|p| active.as_ref().is_some_and(|a| a.token == p.config.token))
    {
        saved.pending = None;
        changed = true;
    }
    if saved.setup_token.is_empty() {
        saved.setup_token = saved
            .pending
            .as_ref()
            .map(|p| p.config.token.clone())
            .unwrap_or_else(|| random_hex(rng, 32));
        saved.setup_claim = saved
            .pending
            .as_ref()
            .map(|p| p.code.clone())
            .unwrap_or_else(|| random_hex(rng, 32));
        changed = true;
    }
    if changed {
        save(storage, &saved).expect("save hotspot identity");
    }
    let mut ssid = String::<32>::try_from("Warmpost-").unwrap();
    ssid.push_str(&saved.suffix).unwrap();
    // Manufacturing/development output. Never log home Wi-Fi or account secrets.
    esp_println::println!(
        "SETUP WIFI: {} PASSWORD: {} URL: http://192.168.4.1",
        ssid,
        saved.password
    );
    esp_println::println!(
        "SETUP LINK: https://{}/#receiver={}",
        SETUP_HOST,
        saved.setup_claim
    );
    let ap = AccessPointConfig::default()
        .with_ssid(ssid.as_str())
        .with_password(saved.password.as_str().into())
        .with_auth_method(AuthenticationMethod::Wpa2Personal)
        .with_max_connections(1);
    let initial = Config::AccessPointStation(StationConfig::default(), ap.clone());
    let (mut controller, interfaces) = esp_radio::wifi::new(
        wifi,
        ControllerConfig::default().with_initial_config(initial),
    )
    .expect("hotspot Wi-Fi");
    controller
        .set_power_saving(PowerSaveMode::None)
        .expect("hotspot radio power");
    let mut ap_resources = StackResources::<4>::new();
    let mut sta_resources = StackResources::<4>::new();
    let (ap_stack, mut ap_net) = embassy_net::new(
        interfaces.access_point,
        embassy_net::Config::ipv4_static(StaticConfigV4 {
            address: Ipv4Cidr::new(Ipv4Address::new(192, 168, 4, 1), 24),
            gateway: None,
            dns_servers: Default::default(),
        }),
        &mut ap_resources,
        u64::from(rng.random()),
    );
    let (station, mut station_net) = embassy_net::new(
        interfaces.station,
        embassy_net::Config::dhcpv4(Default::default()),
        &mut sta_resources,
        u64::from(rng.random()),
    );
    let key = random_hex::<32>(rng, 16);
    let servers = join4(
        ap_net.run(),
        station_net.run(),
        dhcp(ap_stack),
        dns(ap_stack),
    );
    static TLS_RNG: static_cell::StaticCell<Trng> = static_cell::StaticCell::new();
    let tls = mbedtls_rs::Tls::new(TLS_RNG.init(Trng::try_new().expect("TLS entropy")))
        .expect("setup TLS");
    let service = serve(
        ap_stack,
        station,
        &mut controller,
        &ap,
        bt,
        address,
        storage,
        rng,
        &mut saved,
        &key,
        &tls,
    );
    let _ = select(servers, service).await;
    esp_hal::system::software_reset();
}

async fn dhcp(stack: Stack<'_>) {
    let mut rxm = [PacketMetadata::EMPTY; 2];
    let mut txm = [PacketMetadata::EMPTY; 2];
    let mut rx = [0; 1024];
    let mut tx = [0; 640];
    let mut socket = UdpSocket::new(stack, &mut rxm, &mut rx, &mut txm, &mut tx);
    socket.bind(67).unwrap();
    let mut packet = [0; 576];
    let mut response = [0; 320];
    loop {
        if let Ok((n, _)) = socket.recv_from(&mut packet).await {
            if let Some(n) = warmpost_receiver::setup_net::dhcp(&packet[..n], &mut response) {
                let _ = socket
                    .send_to(
                        &response[..n],
                        IpEndpoint::new(Ipv4Address::BROADCAST.into(), 68),
                    )
                    .await;
            }
        }
    }
}
async fn dns(stack: Stack<'_>) {
    let mut rxm = [PacketMetadata::EMPTY; 2];
    let mut txm = [PacketMetadata::EMPTY; 2];
    let mut rx = [0; 1024];
    let mut tx = [0; 1024];
    let mut socket = UdpSocket::new(stack, &mut rxm, &mut rx, &mut txm, &mut tx);
    socket.bind(53).unwrap();
    let mut packet = [0; 512];
    let mut response = [0; 512];
    loop {
        if let Ok((n, peer)) = socket.recv_from(&mut packet).await {
            if let Some(n) = warmpost_receiver::setup_net::dns(&packet[..n], &mut response) {
                let _ = socket.send_to(&response[..n], peer.endpoint).await;
            }
        }
    }
}

#[derive(Serialize)]
struct Info<'a> {
    key: &'a str,
    pending: bool,
    connected: bool,
    continue_url: String<384>,
    message: &'a str,
    error: Option<&'a str>,
}
#[derive(Serialize)]
struct Nearby {
    networks: Vec<String<32>, 48>,
    printers: Vec<printer::NearbyPrinter, 16>,
}
async fn reply(socket: &mut TcpSocket<'_>, status: &str, kind: &str, body: &[u8]) {
    let mut header = String::<512>::new();
    let _ = write!(
        header,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = socket.write_all(header.as_bytes()).await;
    let _ = socket.write_all(body).await;
    let _ = socket.flush().await;
    socket.close();
    let _ = with_timeout(Duration::from_secs(2), socket.flush()).await;
}
async fn json<T: Serialize>(socket: &mut TcpSocket<'_>, value: &T) {
    let mut buf = [0; 8192];
    if let Ok(n) = serde_json_core::to_slice(value, &mut buf) {
        reply(socket, "200 OK", "application/json", &buf[..n]).await;
    }
}
async fn error(socket: &mut TcpSocket<'_>, message: &str) {
    #[derive(Serialize)]
    struct Message<'a> {
        message: &'a str,
    }
    let mut buf = [0; 256];
    if let Ok(n) = serde_json_core::to_slice(&Message { message }, &mut buf) {
        reply(socket, "400 Bad Request", "application/json", &buf[..n]).await;
    }
}

async fn serve(
    stack: Stack<'_>,
    station: Stack<'_>,
    controller: &mut WifiController<'_>,
    ap: &AccessPointConfig,
    bt: &mut BT<'static>,
    address: [u8; 6],
    storage: &mut Storage,
    rng: &Trng,
    saved: &mut Saved,
    key: &str,
    tls: &mbedtls_rs::Tls<'_>,
) {
    let mut message = "Choose your home Wi-Fi and printer.";
    let mut linked = false;
    let mut connection_error = None;
    let mut last_poll = Instant::now();
    let mut closing_at = None;
    if saved.pending.is_some() {
        message = "An unfinished setup was saved. Retry it, or leave setup to keep the previous configuration.";
    }
    loop {
        if closing_at.is_some_and(|deadline| Instant::now() >= deadline) {
            return;
        }
        let mut rx = [0; 2048];
        let mut tx = [0; 2048];
        let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
        socket.set_timeout(Some(Duration::from_secs(45)));
        if linked && Instant::now() - last_poll >= Duration::from_secs(5) {
            last_poll = Instant::now();
            if let Some(p) = &saved.pending {
                let relay = Relay::new(station, tls.reference(), &p.config.host, &p.config.token);
                if matches!(relay.pairing_ready().await, Ok(true))
                    && activate(storage, &p.config).is_ok()
                {
                    return;
                }
            }
        }
        if !matches!(
            with_timeout(Duration::from_secs(3), socket.accept(80)).await,
            Ok(Ok(()))
        ) {
            continue;
        }
        let mut raw = [0; 4096];
        let received = with_timeout(Duration::from_secs(10), async {
            let mut used = 0;
            loop {
                let n = socket.read(&mut raw[used..]).await.ok()?;
                if n == 0 {
                    return None;
                }
                used += n;
                let mut fields = [httparse::EMPTY_HEADER; 24];
                let mut req = httparse::Request::new(&mut fields);
                if let httparse::Status::Complete(start) = req.parse(&raw[..used]).ok()? {
                    let mut lengths = req
                        .headers
                        .iter()
                        .filter(|h| h.name.eq_ignore_ascii_case("content-length"));
                    let len = lengths
                        .next()
                        .map(|h| core::str::from_utf8(h.value).ok()?.parse::<usize>().ok())
                        .unwrap_or(Some(0))?;
                    if lengths.next().is_some()
                        || req
                            .headers
                            .iter()
                            .any(|h| h.name.eq_ignore_ascii_case("transfer-encoding"))
                        || start.checked_add(len)? > raw.len()
                    {
                        return None;
                    }
                    if used >= start + len {
                        return Some((start, len, used));
                    }
                }
                if used == raw.len() {
                    return None;
                }
            }
        })
        .await;
        let Ok(Some((start, len, used))) = received else {
            error(&mut socket, "Invalid or incomplete request.").await;
            continue;
        };
        let mut fields = [httparse::EMPTY_HEADER; 24];
        let mut request = httparse::Request::new(&mut fields);
        if request.parse(&raw[..used]).is_err() {
            continue;
        }
        let path = request.path.unwrap_or("");
        let method = request.method.unwrap_or("");
        let host = request
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case("host"))
            .map(|h| h.value);
        let local = matches!(host, Some(b"192.168.4.1" | b"192.168.4.1:80"));
        if !local {
            let _=socket.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://192.168.4.1/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
            socket.close();
            let _ = socket.flush().await;
            continue;
        }
        let origin_ok = request
            .headers
            .iter()
            .filter(|h| h.name.eq_ignore_ascii_case("origin"))
            .all(|h| h.value == b"http://192.168.4.1");
        let key_ok = request
            .headers
            .iter()
            .filter(|h| h.name.eq_ignore_ascii_case("x-setup-key"))
            .count()
            == 1
            && request
                .headers
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case("x-setup-key") && h.value == key.as_bytes());
        if path == "/api/info" && method == "GET" {
            json(
                &mut socket,
                &Info {
                    key,
                    pending: saved.pending.is_some(),
                    connected: linked,
                    continue_url: {
                        let mut url = String::new();
                        let _ = write!(
                            url,
                            "https://{}/#receiver={}",
                            SETUP_HOST, saved.setup_claim
                        );
                        url
                    },
                    message,
                    error: connection_error,
                },
            )
            .await;
            continue;
        }
        if path.starts_with("/api/") && (!origin_ok || !key_ok) {
            error(&mut socket, "Reopen the receiver setup page.").await;
            continue;
        }
        if path == "/api/nearby" && method == "GET" {
            let mut nearby = Nearby {
                networks: Vec::new(),
                printers: Vec::new(),
            };
            if let Ok(Ok(networks)) = with_timeout(
                Duration::from_secs(15),
                controller.scan_async(
                    &esp_radio::wifi::scan::ScanConfig::default()
                        .with_max(48)
                        .with_scan_type(esp_radio::wifi::scan::ScanTypeConfig::Active {
                            min: esp_hal::time::Duration::from_millis(100),
                            max: esp_hal::time::Duration::from_millis(300),
                        }),
                ),
            )
            .await
            {
                for network in networks {
                    if let Ok(ssid) = String::try_from(network.ssid.as_str()) {
                        if !nearby.networks.contains(&ssid) && !ssid.is_empty() {
                            let _ = nearby.networks.push(ssid);
                        }
                    }
                }
            }
            nearby.printers = printer::discover_nearby(bt, address).await;
            json(&mut socket, &nearby).await;
            continue;
        }
        if path == "/api/details" && method == "GET" && !linked {
            #[derive(Serialize)]
            struct Details<'a> {
                wifi_ssid: &'a str,
            }
            if let Some(p) = &saved.pending {
                json(
                    &mut socket,
                    &Details {
                        wifi_ssid: &p.config.wifi_ssid,
                    },
                )
                .await;
            } else {
                error(&mut socket, "No saved setup.").await;
            }
            continue;
        }
        if path == "/api/cancel" && method == "POST" {
            saved.pending = None;
            if save(storage, saved).is_err() {
                error(&mut socket, "Could not save. Try again.").await;
                continue;
            }
            json(&mut socket, &true).await;
            Timer::after_millis(250).await;
            return;
        }
        if path == "/api/finish" && method == "POST" && linked {
            json(&mut socket, &true).await;
            Timer::after_millis(250).await;
            return;
        }
        if (path == "/api/connect" || path == "/api/retry") && method == "POST" && !linked {
            if path == "/api/connect" {
                let mut scratch = [0; 256];
                let Ok((input, count)) = serde_json_core::from_slice_escaped::<Input>(
                    &raw[start..start + len],
                    &mut scratch,
                ) else {
                    error(&mut socket, "Check your setup details.").await;
                    continue;
                };
                if count != len {
                    error(&mut socket, "Check your setup details.").await;
                    continue;
                }
                let previous = saved.pending.as_ref().filter(|p| p.pairing);
                let token = previous
                    .map(|p| p.config.token.clone())
                    .unwrap_or_else(|| saved.setup_token.clone());
                let code = previous
                    .map(|p| p.code.clone())
                    .unwrap_or_else(|| saved.setup_claim.clone());
                let config = Provisioning {
                    wifi_ssid: input.wifi_ssid,
                    wifi_password: input.wifi_password,
                    host: String::try_from(SETUP_HOST).expect("setup host length"),
                    token,
                    printer_mac: input.printer_mac,
                    printer_address_type: input.printer_address_type,
                    earliest_unix_time: 1_797_000_000,
                };
                let mut check = [0; CONFIG_BYTES];
                let valid = serde_json_core::to_slice(&config, &mut check)
                    .ok()
                    .and_then(|n| Provisioning::parse(&check[..n]))
                    .is_some();
                check.fill(0);
                if !valid {
                    error(&mut socket, "Check the network name and Wi-Fi password.").await;
                    continue;
                }
                saved.pending = Some(Pending {
                    config,
                    code,
                    pairing: true,
                    network_ready: false,
                });
                if save(storage, saved).is_err() {
                    error(&mut socket, "Could not save setup. Try again.").await;
                    continue;
                }
            }
            if let Some(pending) = saved.pending.as_ref() {
                connection_error = None;
                json(&mut socket, &true).await;
                drop(socket);
                raw.fill(0);
                match connect(station, controller, ap, pending, storage, rng, tls).await {
                    Ok(()) => {
                        linked = true;
                        if let Some(p) = &mut saved.pending {
                            p.network_ready = true;
                        }
                        if save(storage, saved).is_err() {
                            linked = false;
                            message = "Could not save setup. Retry the connection.";
                            continue;
                        }
                        // Serve the success state and return link before closing the
                        // hotspot so the phone can restore its normal connection.
                        message = "Connected to home Wi-Fi. Return to Warmpost to finish setup.";
                        closing_at = Some(Instant::now() + Duration::from_secs(8));
                        esp_println::println!("SETUP: registered; closing hotspot");
                    }
                    Err(reason) => {
                        esp_println::println!("SETUP: connection failed: {}", reason);
                        message = reason;
                        connection_error = Some(reason);
                    }
                }
            } else {
                error(&mut socket, "Enter your setup details first.").await;
            }
            continue;
        }
        if method == "GET" {
            reply(
                &mut socket,
                "200 OK",
                "text/html; charset=utf-8",
                include_bytes!("setup.html"),
            )
            .await;
        } else {
            error(&mut socket, "This action is unavailable.").await;
        }
    }
}

async fn connect(
    stack: Stack<'_>,
    controller: &mut WifiController<'_>,
    ap: &AccessPointConfig,
    pending: &Pending,
    storage: &mut Storage,
    rng: &Trng,
    tls: &mbedtls_rs::Tls<'_>,
) -> Result<(), &'static str> {
    if controller.is_connected() {
        let _ = with_timeout(Duration::from_secs(3), controller.disconnect_async()).await;
    }
    controller
        .set_config(&Config::AccessPointStation(
            StationConfig::default()
                .with_ssid(pending.config.wifi_ssid.as_str())
                .with_password(pending.config.wifi_password.as_str().into()),
            ap.clone(),
        ))
        .map_err(|_| "Could not configure Wi-Fi. Leave setup and try again.")?;
    match with_timeout(Duration::from_secs(25), controller.connect_async()).await {
        Ok(Ok(_)) => {}
        _ => {
            return Err(
                "Could not join home Wi-Fi. Check its password using Change details, or retry.",
            );
        }
    }
    with_timeout(Duration::from_secs(20), stack.wait_config_up())
        .await
        .map_err(|_| "Home Wi-Fi did not supply an address. Retry setup.")?;
    let epoch = with_timeout(
        Duration::from_secs(10),
        clock::sntp(stack, pending.config.earliest_unix_time, rng),
    )
    .await
    .ok()
    .flatten()
    .ok_or("Could not check the time. Check home internet access, then retry.")?;
    clock::initialise(epoch);
    let relay = Relay::new(
        stack,
        tls.reference(),
        &pending.config.host,
        &pending.config.token,
    );
    if pending.pairing {
        relay.register_pairing(&pending.code).await.map_err(
            |_| "Could not reach Warmpost. Check internet access, then retry the connection.",
        )?;
        Ok(())
    } else {
        relay
            .setup(&pending.code)
            .await
            .map_err(|_| "This older setup could not finish. Cancel it and start again.")?;
        activate(storage, &pending.config)
    }
}
