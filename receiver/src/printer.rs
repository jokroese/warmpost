use core::cell::RefCell;
use embassy_futures::select::{Either, select};
use embassy_time::{Duration, Instant, Timer, with_deadline, with_timeout};
use esp_println::println;
use esp_radio::ble::controller::BleConnector;
use heapless::Vec;
use trouble_host::prelude::*;
use warmpost_receiver::craftsco;
use warmpost_receiver::pd01::{Feedback as PdFeedback, PrintStream as PdPrintStream};

pub type Ble<'d> = ExternalController<BleConnector<'d>, 4>;
pub type BleStack<'a> = trouble_host::Stack<'a, Ble<'a>, DefaultPacketPool>;
type Client<'a> = GattClient<'a, Ble<'a>, DefaultPacketPool, 20>;

#[derive(Debug)]
pub enum Error {
    Prepare(&'static str),
    Deferred,
    Transfer(&'static str),
}

pub async fn scan(
    central: Central<'_, Ble<'_>, DefaultPacketPool>,
    mut runner: Runner<'_, Ble<'_>, DefaultPacketPool>,
) {
    let mut scanner = Scanner::new(central);
    let found = Advertisements(RefCell::new(Vec::new()));
    println!("SCAN: 12 s; advertisement inspection only");
    let scan = async {
        let mut config = ScanConfig::default();
        config.active = true;
        match scanner.scan(&config).await {
            Ok(_session) => Timer::after_secs(12).await,
            Err(err) => println!("SCAN: {err:?}"),
        }
    };
    let _ = select(runner.run_with_handler(&found), scan).await;
    println!("SCAN: complete; reset to provision");
}

struct Advertisements(RefCell<Vec<(Address, bool), 64>>);

impl EventHandler for Advertisements {
    fn on_adv_reports(&self, reports: LeAdvReportsIter<'_>) {
        for report in reports.flatten() {
            let address = Address {
                kind: report.addr_kind,
                addr: report.addr,
            };
            let display_kind = if address.kind == AddrKind::PUBLIC {
                "public"
            } else {
                "random"
            };
            let mut name = "";
            let mut service = false;
            let mut data = report.data;
            while let Some((&len, rest)) = data.split_first() {
                let Some((field, tail)) = rest.split_at_checked(usize::from(len)) else {
                    break;
                };
                match field.split_first() {
                    Some((0x08 | 0x09, value)) => name = core::str::from_utf8(value).unwrap_or(""),
                    Some((0x02 | 0x03, value)) => {
                        service |= value.chunks_exact(2).any(|uuid| uuid == [0x30, 0xaf]);
                    }
                    _ => {}
                }
                data = tail;
            }
            let identified = !name.is_empty() || service;
            let mut seen = self.0.borrow_mut();
            if let Some((_, old)) = seen.iter_mut().find(|(previous, _)| *previous == address) {
                if *old || !identified {
                    continue;
                }
                *old = true;
            } else if seen.push((address, identified)).is_err() {
                continue;
            }
            let name = if name.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
                name
            } else {
                ""
            };
            println!(
                "BLE {address} {display_kind} RSSI={} AF30={} NAME={name}",
                report.rssi, service
            );
        }
    }
}

/// Keep the BLE controller powered only for a bounded print attempt.
/// Dropping the stack drops BleConnector, which deinitialises the controller.
pub async fn print_on_demand(
    bt: &mut esp_hal::peripherals::BT<'static>,
    address: [u8; 6],
    peer: Address,
    raster: &[u8],
    expires: Instant,
    begin: impl AsyncFnOnce() -> bool,
) -> Result<(), Error> {
    if Instant::now() >= expires {
        return Err(Error::Deferred);
    }
    let Ok(power) = crate::radio_power::ActiveBluetooth::acquire().await else {
        println!("RADIO: unable to prepare Wi-Fi power mode; deferring print");
        return Err(Error::Deferred);
    };
    let result = print_with_radio(bt, address, peer, raster, expires, begin).await;
    power.release().await;
    result
}

async fn print_with_radio(
    bt: &mut esp_hal::peripherals::BT<'static>,
    address: [u8; 6],
    peer: Address,
    raster: &[u8],
    expires: Instant,
    begin: impl AsyncFnOnce() -> bool,
) -> Result<(), Error> {
    let mut begin = Some(begin);
    for attempt in 0..2 {
        if Instant::now() >= expires {
            return Err(Error::Deferred);
        }
        let result = print_once(bt, address, peer, raster, expires, async || {
            match begin.take() {
                Some(authorise) => authorise().await,
                None => false,
            }
        })
        .await;
        // Reconnecting is safe only before the authorisation callback has run.
        // A transfer or ambiguous authorisation must never become a retry.
        if attempt == 0
            && begin.is_some()
            && matches!(result, Err(Error::Prepare(_)))
            && Instant::now() + Duration::from_millis(500) < expires
        {
            println!("BLE: retrying preparation before authorisation: {result:?}");
            Timer::after_millis(500).await;
            continue;
        }
        return result;
    }
    unreachable!()
}

async fn print_once(
    bt: &mut esp_hal::peripherals::BT<'static>,
    address: [u8; 6],
    peer: Address,
    raster: &[u8],
    expires: Instant,
    begin: impl AsyncFnOnce() -> bool,
) -> Result<(), Error> {
    // esp-radio retains received HCI data globally across controller instances.
    // Events from the previous controller must not reach the next host.
    let mut discarded = [0u8; 256];
    for _ in 0..64 {
        if esp_radio::ble::read_hci(&mut discarded) == 0 {
            break;
        }
    }
    if esp_radio::ble::have_hci_read_data() {
        return Err(Error::Prepare("stale HCI queue did not drain"));
    }
    let started = Instant::now();
    let result = {
        let connector = BleConnector::new(bt.reborrow(), Default::default())
            .map_err(|_| Error::Prepare("BLE initialisation"))?;
        let ble: Ble<'_> = ExternalController::new(connector);
        let mut resources = HostResources::<DefaultPacketPool, 1, 2>::new();
        let stack =
            trouble_host::new(ble, &mut resources).set_random_address(Address::random(address));
        let Host {
            mut central,
            mut runner,
            ..
        } = stack.build();
        println!(
            "BLE: active for print; init {} ms",
            (Instant::now() - started).as_millis()
        );
        match select(
            runner.run(),
            print(&stack, &mut central, peer, raster, expires, begin),
        )
        .await
        {
            Either::First(_) => Err(Error::Transfer("BLE host stopped")),
            Either::Second(result) => result,
        }
    };
    println!(
        "BLE: off; cycle {} ms",
        (Instant::now() - started).as_millis()
    );
    result
}

pub async fn print<'stack>(
    stack: &'stack BleStack<'stack>,
    central: &mut Central<'stack, Ble<'stack>, DefaultPacketPool>,
    peer: Address,
    raster: &[u8],
    expires: Instant,
    begin: impl AsyncFnOnce() -> bool,
) -> Result<(), Error> {
    let started = Instant::now();
    let overall = started + Duration::from_secs(90);
    let prep_deadline = (Instant::now() + Duration::from_secs(20)).min(expires);
    let found = [(peer.kind, &peer.addr)];
    let connect = ConnectConfig {
        scan_config: ScanConfig {
            filter_accept_list: &found,
            ..ScanConfig::default()
        },
        connect_params: Default::default(),
    };
    let conn = with_deadline(prep_deadline, central.connect(&connect))
        .await
        .map_err(|_| prep_error(expires, "connect timeout"))?
        .map_err(|_| prep_error(expires, "connect"))?;

    println!(
        "BLE: connected after {} ms",
        (Instant::now() - started).as_millis()
    );
    let result = async {
        // The PD01 may accept the link before its ATT server is ready. Give
        // its connection setup a short settling period before MTU exchange.
        Timer::after_millis(500).await;
        let client = with_deadline(prep_deadline, Client::new(stack, &conn))
            .await
            .map_err(|_| prep_error(expires, "ATT MTU timeout"))?
            .map_err(|_| prep_error(expires, "ATT MTU"))?;

        let prepare_and_transfer = async {
            let profile = with_deadline(prep_deadline, discover(&client))
                .await
                .map_err(|_| prep_error(expires, "GATT discovery timeout"))?
                .map_err(|cause| prep_error(expires, cause))?;
            if Instant::now() >= expires {
                return Err(Error::Deferred);
            }
            let (tx, mut listener) = match profile {
                Profile::CraftsCo {
                    tx,
                    mut replies,
                    mut status,
                } => {
                    // At 20 bytes per 20 ms the largest raster alone takes over 76 s.
                    let deadline = expires.min(started + Duration::from_secs(180));
                    return print_craftsco(
                        &client,
                        &conn,
                        &tx,
                        &mut replies,
                        &mut status,
                        raster,
                        deadline,
                        begin,
                    )
                    .await;
                }
                Profile::Pd01 { tx, listener } => (tx, listener),
            };
            if !begin().await {
                return Err(Error::Deferred);
            }

            let mut feedback = PdFeedback::new();
            // Process any queued flow control before we make the first write.
            observe(&mut listener, &mut feedback, Duration::from_millis(20)).await?;
            feedback.ready = false;
            let size = usize::from(conn.att_mtu()).saturating_sub(3).min(245);
            if size == 0 {
                return Err(Error::Transfer("invalid ATT MTU"));
            }
            let mut data = [0u8; 245];
            let mut stream = PdPrintStream::new(raster);
            let mut count = 0;
            loop {
                let n = stream.next_chunk(&mut data[..size]);
                if n == 0 {
                    break;
                }
                let limit = expires.min(overall);
                if !conn.is_connected() || Instant::now() >= limit {
                    return Err(Error::Transfer("printer disconnected or delivery expired"));
                }
                let flow = (Instant::now() + Duration::from_secs(5)).min(limit);
                while feedback.paused {
                    let note = with_deadline(flow, listener.next())
                        .await
                        .map_err(|_| Error::Transfer("flow timeout"))?;
                    feedback
                        .accept(note.as_ref())
                        .map_err(|_| Error::Transfer("invalid feedback"))?;
                }
                let write = (Instant::now() + Duration::from_secs(5)).min(limit);
                if Instant::now() >= write || !conn.is_connected() {
                    return Err(Error::Transfer("printer disconnected or delivery expired"));
                }
                with_deadline(
                    write,
                    client.write_characteristic_without_response(&tx, &data[..n]),
                )
                .await
                .map_err(|_| Error::Transfer("write timeout"))?
                .map_err(|_| Error::Transfer("write submission"))?;
                count += n;
                observe(&mut listener, &mut feedback, Duration::from_millis(20)).await?;
            }
            let ready = (Instant::now() + Duration::from_secs(30)).min(overall);
            while !feedback.ready || feedback.paused {
                let note = with_deadline(ready, listener.next())
                    .await
                    .map_err(|_| Error::Transfer("no printer ready notification"))?;
                feedback
                    .accept(note.as_ref())
                    .map_err(|_| Error::Transfer("invalid feedback"))?;
            }
            observe(&mut listener, &mut feedback, Duration::from_millis(500)).await?;
            if feedback.pending() || feedback.paused || !conn.is_connected() {
                return Err(Error::Transfer("incomplete final feedback or disconnected"));
            }
            println!(
                "PD01: {count} bytes submitted at ATT MTU {}, AE 00 observed",
                conn.att_mtu()
            );
            Ok(())
        };
        match select(prepare_and_transfer, client.task()).await {
            Either::First(result) => result,
            Either::Second(_) => Err(Error::Transfer("GATT runner stopped")),
        }
    }
    .await;
    conn.disconnect();
    // Keep the host runner alive until it consumes the disconnect event before
    // the enclosing attempt drops the controller. Cleanup cannot change a
    // completed transfer into a retry.
    let disconnected = with_timeout(Duration::from_secs(2), async {
        loop {
            if matches!(conn.next().await, ConnectionEvent::Disconnected { .. }) {
                break;
            }
        }
    })
    .await;
    match disconnected {
        Ok(()) => println!("BLE: disconnect confirmed"),
        Err(_) => println!("BLE: disconnect timed out; forcing controller teardown"),
    }
    result
}

fn prep_error(deadline: Instant, message: &'static str) -> Error {
    if Instant::now() >= deadline {
        Error::Deferred
    } else {
        Error::Prepare(message)
    }
}

enum Profile<'a> {
    Pd01 {
        tx: Characteristic<[u8]>,
        listener: NotificationListener<'a, 512>,
    },
    CraftsCo {
        tx: Characteristic<[u8]>,
        replies: NotificationListener<'a, 512>,
        status: NotificationListener<'a, 512>,
    },
}

async fn print_craftsco<'a>(
    client: &'a Client<'_>,
    conn: &Connection<'_, DefaultPacketPool>,
    tx: &Characteristic<[u8]>,
    replies: &mut NotificationListener<'a, 512>,
    status: &mut NotificationListener<'a, 512>,
    raster: &[u8],
    deadline: Instant,
    begin: impl AsyncFnOnce() -> bool,
) -> Result<(), Error> {
    let model = crafts_query(client, tx, replies, status, craftsco::MODEL_QUERY, deadline).await?;
    let firmware = crafts_query(
        client,
        tx,
        replies,
        status,
        craftsco::FIRMWARE_QUERY,
        deadline,
    )
    .await?;
    if !craftsco::supported(&model, &firmware) {
        return Err(Error::Prepare("unsupported Crafts & Co model or firmware"));
    }
    let state = crafts_query(
        client,
        tx,
        replies,
        status,
        craftsco::STATUS_QUERY,
        deadline,
    )
    .await?;
    if !craftsco::idle(&state) {
        return Err(Error::Prepare(
            "Crafts & Co printer did not report idle status",
        ));
    }
    let size = usize::from(conn.att_mtu()).saturating_sub(3).min(20);
    if size < craftsco::INIT_PAYLOAD.len() || !conn.is_connected() {
        return Err(Error::Prepare("Crafts & Co link unavailable"));
    }
    if Instant::now() >= deadline || !begin().await {
        return Err(Error::Deferred);
    }
    // Reject faults queued while awaiting relay authorisation.
    let mut feedback = craftsco::Feedback::new();
    crafts_feedback(replies, status, &mut feedback, Duration::from_millis(1)).await?;
    for command in [craftsco::INIT, craftsco::INIT_PAYLOAD] {
        crafts_write(client, tx, command, deadline).await?;
        crafts_feedback(replies, status, &mut feedback, Duration::from_millis(20)).await?;
    }
    // Only an acknowledgement during or after the raster counts.
    if feedback.pending() {
        return Err(Error::Transfer("incomplete initialisation feedback"));
    }
    feedback.ack = false;
    let mut buffer = [0; 20];
    let mut stream = craftsco::PrintStream::new(raster);
    let mut raster_bytes = 0usize;
    loop {
        let count = stream.next_chunk(&mut buffer[..size]);
        if count == 0 {
            break;
        }
        crafts_write(client, tx, &buffer[..count], deadline).await?;
        raster_bytes += count;
        crafts_feedback(replies, status, &mut feedback, Duration::from_millis(20)).await?;
    }
    crafts_feedback(replies, status, &mut feedback, Duration::from_millis(500)).await?;
    if !feedback.ack || feedback.pending() {
        return Err(Error::Transfer(
            "Crafts & Co raster acknowledgement missing or incomplete",
        ));
    }
    for command in [
        craftsco::FEED_PREFIX,
        craftsco::UNKNOWN_END_MARKER,
        craftsco::ENDING_COMMAND,
    ] {
        crafts_write(client, tx, command, deadline).await?;
        crafts_feedback(replies, status, &mut feedback, Duration::from_millis(20)).await?;
    }
    crafts_feedback(replies, status, &mut feedback, Duration::from_secs(1)).await?;
    let final_state = crafts_query(
        client,
        tx,
        replies,
        status,
        craftsco::STATUS_QUERY,
        deadline,
    )
    .await
    .map_err(|_| Error::Transfer("Crafts & Co final status query failed"))?;
    if !craftsco::idle(&final_state) {
        return Err(Error::Transfer(
            "Crafts & Co printer did not return to idle",
        ));
    }
    if feedback.fault.is_some() || feedback.pending() || !conn.is_connected() {
        return Err(Error::Transfer("Crafts & Co fault or incomplete feedback"));
    }
    println!("Crafts & Co: {raster_bytes} raster bytes submitted, ACK and idle status observed");
    Ok(())
}

async fn crafts_query<'a>(
    client: &Client<'_>,
    tx: &Characteristic<[u8]>,
    replies: &mut NotificationListener<'a, 512>,
    status: &mut NotificationListener<'a, 512>,
    command: &[u8],
    deadline: Instant,
) -> Result<heapless::Vec<u8, 128>, Error> {
    crafts_write(client, tx, command, deadline)
        .await
        .map_err(|_| Error::Prepare("Crafts & Co query write failed"))?;
    Timer::after_millis(20).await;
    let reply_deadline = deadline.min(Instant::now() + Duration::from_secs(5));
    let mut collected = heapless::Vec::<u8, 128>::new();
    // Only FF01 fragments extend the quiet window. FF03 can be busy
    // throughout the query and carries no part of the reply.
    let mut quiet_until = None;
    loop {
        let until = quiet_until.unwrap_or(reply_deadline).min(reply_deadline);
        if Instant::now() >= until {
            if until < reply_deadline {
                return Ok(collected);
            }
            return Err(Error::Prepare("Crafts & Co query timed out"));
        }
        match with_deadline(until, select(replies.next(), status.next())).await {
            Ok(Either::First(note)) => {
                collected
                    .extend_from_slice(note.as_ref())
                    .map_err(|_| Error::Prepare("Crafts & Co reply too large"))?;
                quiet_until = Some(Instant::now() + Duration::from_millis(150));
            }
            Ok(Either::Second(_)) | Err(_) => continue,
        }
    }
}

async fn crafts_write(
    client: &Client<'_>,
    tx: &Characteristic<[u8]>,
    bytes: &[u8],
    deadline: Instant,
) -> Result<(), Error> {
    if Instant::now() >= deadline {
        return Err(Error::Transfer("Crafts & Co transfer expired"));
    }
    with_deadline(
        deadline.min(Instant::now() + Duration::from_secs(5)),
        client.write_characteristic_without_response(tx, bytes),
    )
    .await
    .map_err(|_| Error::Transfer("Crafts & Co write timeout"))?
    .map_err(|_| Error::Transfer("Crafts & Co write submission"))
}

async fn crafts_feedback<'a>(
    replies: &mut NotificationListener<'a, 512>,
    status: &mut NotificationListener<'a, 512>,
    feedback: &mut craftsco::Feedback,
    duration: Duration,
) -> Result<(), Error> {
    if duration == Duration::from_millis(0) {
        return Ok(());
    }
    let end = Instant::now() + duration;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left == Duration::from_millis(0) {
            return Ok(());
        }
        match with_timeout(left, select(replies.next(), status.next())).await {
            Ok(Either::First(note)) => feedback
                .accept(note.as_ref())
                .map_err(|_| Error::Transfer("invalid Crafts & Co feedback"))?,
            Ok(Either::Second(_)) => {}
            Err(_) => return Ok(()),
        }
        if feedback.fault.is_some() {
            return Err(Error::Transfer("Crafts & Co printer fault"));
        }
    }
}

async fn discover<'a>(client: &'a Client<'_>) -> Result<Profile<'a>, &'static str> {
    let services = client.services().await.map_err(|error| {
        println!("GATT: primary service discovery {error:?}");
        "service discovery"
    })?;
    let mut pd01 = None;
    let mut craftsco_profile = None;
    for service in &services {
        if service.uuid() == Uuid::new_short(0xff00) {
            let Some(tx_handle) = characteristic_handle(client, service, 0xff02).await? else {
                continue;
            };
            let Some(rx_handle) = characteristic_handle(client, service, 0xff01).await? else {
                continue;
            };
            let Some(status_handle) = characteristic_handle(client, service, 0xff03).await? else {
                continue;
            };
            let characteristics = client
                .characteristics::<24>(service)
                .await
                .map_err(|error| {
                    println!("GATT: Crafts & Co characteristic listing {error:?}");
                    "Crafts & Co characteristic discovery"
                })?;
            let mut tx = None;
            let mut rx = None;
            let mut status = None;
            for characteristic in characteristics {
                if characteristic.handle == tx_handle
                    && characteristic
                        .props
                        .any(&[CharacteristicProp::WriteWithoutResponse])
                {
                    tx = Some(characteristic);
                } else if characteristic.handle == rx_handle
                    && characteristic.props.any(&[CharacteristicProp::Notify])
                    && characteristic.cccd_handle.is_some()
                {
                    rx = Some(characteristic);
                } else if characteristic.handle == status_handle
                    && characteristic.props.any(&[CharacteristicProp::Notify])
                    && characteristic.cccd_handle.is_some()
                {
                    status = Some(characteristic);
                }
            }
            if let (Some(tx), Some(rx), Some(status)) = (tx, rx, status) {
                if craftsco_profile.replace((tx, rx, status)).is_some() {
                    return Err("multiple Crafts & Co profiles");
                }
            }
            continue;
        }
        let Some(tx_handle) = characteristic_handle(client, service, 0xae01).await? else {
            continue;
        };
        let Some(rx_handle) = characteristic_handle(client, service, 0xae02).await? else {
            continue;
        };

        // Trouble 0.6's UUID lookup can copy the next declaration's properties
        // onto a notifying characteristic. Use the handles from UUID lookup
        // and the properties and descriptor bounds from the service listing.
        let characteristics = client
            .characteristics::<24>(service)
            .await
            .map_err(|error| {
                println!(
                    "GATT: service {:?} characteristic listing {error:?}",
                    service.uuid()
                );
                "characteristic discovery"
            })?;
        let mut tx = None;
        let mut rx = None;
        for characteristic in characteristics {
            if characteristic.handle == tx_handle
                && characteristic
                    .props
                    .any(&[CharacteristicProp::WriteWithoutResponse])
            {
                tx = Some(characteristic);
            } else if characteristic.handle == rx_handle
                && characteristic.props.any(&[CharacteristicProp::Notify])
                && characteristic.cccd_handle.is_some()
            {
                rx = Some(characteristic);
            }
        }
        if let (Some(tx), Some(rx)) = (tx, rx) {
            if pd01.replace((tx, rx)).is_some() {
                return Err("multiple PD01 profiles");
            }
            println!("GATT: PD01 AE01/AE02 in service {:?}", service.uuid());
        }
    }
    if pd01.is_some() && craftsco_profile.is_some() {
        return Err("multiple printer profiles");
    }
    if let Some((tx, rx, status)) = craftsco_profile {
        let replies = client.subscribe(&rx, false).await.map_err(|error| {
            println!("GATT: FF01 notification subscription {error:?}");
            "Crafts & Co reply notification subscription"
        })?;
        let status = client.subscribe(&status, false).await.map_err(|error| {
            println!("GATT: FF03 notification subscription {error:?}");
            "Crafts & Co status notification subscription"
        })?;
        return Ok(Profile::CraftsCo {
            tx,
            replies,
            status,
        });
    }
    let (tx, rx) = pd01.ok_or("printer profile absent")?;
    let listener = client.subscribe(&rx, false).await.map_err(|error| {
        println!("GATT: AE02 notification subscription {error:?}");
        "notification subscription"
    })?;
    Ok(Profile::Pd01 { tx, listener })
}

async fn characteristic_handle(
    client: &Client<'_>,
    service: &ServiceHandle,
    uuid: u16,
) -> Result<Option<u16>, &'static str> {
    match client
        .characteristic_by_uuid::<[u8]>(service, &Uuid::new_short(uuid))
        .await
    {
        Ok(characteristic) => Ok(Some(characteristic.handle)),
        Err(BleHostError::BleHost(trouble_host::Error::NotFound)) => Ok(None),
        Err(BleHostError::BleHost(trouble_host::Error::Att(code)))
            if code == AttErrorCode::INVALID_HANDLE =>
        {
            // Trouble 0.6 can ask for start = service end + 1 when a missing
            // UUID search reaches a service's final value handle.
            println!(
                "GATT: service {:?} UUID {uuid:04x} lookup ended at invalid handle",
                service.uuid()
            );
            Ok(None)
        }
        Err(error) => {
            println!(
                "GATT: service {:?} UUID {uuid:04x} lookup {error:?}",
                service.uuid()
            );
            Err("characteristic discovery")
        }
    }
}

async fn observe(
    listener: &mut NotificationListener<'_, 512>,
    feedback: &mut PdFeedback,
    duration: Duration,
) -> Result<(), Error> {
    let end = Instant::now() + duration;
    while Instant::now() < end {
        match with_timeout(
            end.saturating_duration_since(Instant::now()),
            listener.next(),
        )
        .await
        {
            Ok(note) => feedback
                .accept(note.as_ref())
                .map_err(|_| Error::Transfer("invalid feedback"))?,
            Err(_) => break,
        }
    }
    Ok(())
}

#[derive(Clone, serde::Serialize)]
pub struct NearbyPrinter {
    pub mac: heapless::String<17>,
    pub address_type: &'static str,
    pub name: heapless::String<32>,
}

pub async fn discover_nearby(
    bt: &mut esp_hal::peripherals::BT<'static>,
    address: [u8; 6],
) -> Vec<NearbyPrinter, 16> {
    use core::fmt::Write;
    struct Found(RefCell<Vec<NearbyPrinter, 16>>);
    impl EventHandler for Found {
        fn on_adv_reports(&self, reports: LeAdvReportsIter<'_>) {
            for report in reports.flatten() {
                let Some(name) = warmpost_receiver::advertisement::printer_name(report.data) else {
                    continue;
                };
                let address = Address {
                    kind: report.addr_kind,
                    addr: report.addr,
                };
                let mut mac = heapless::String::new();
                let _ = write!(mac, "{address}");
                let address_type = if address.kind == AddrKind::PUBLIC {
                    "public"
                } else {
                    "random"
                };
                let mut found = self.0.borrow_mut();
                if found
                    .iter()
                    .any(|p| p.mac == mac && p.address_type == address_type)
                {
                    continue;
                }
                let name = heapless::String::try_from(name)
                    .unwrap_or_else(|_| heapless::String::try_from("Thermal printer").unwrap());
                let _ = found.push(NearbyPrinter {
                    mac,
                    address_type,
                    name,
                });
            }
        }
    }
    let Ok(connector) = BleConnector::new(bt.reborrow(), Default::default()) else {
        return Vec::new();
    };
    let ble: Ble<'_> = ExternalController::new(connector);
    let mut resources = HostResources::<DefaultPacketPool, 1, 2>::new();
    let bluetooth =
        trouble_host::new(ble, &mut resources).set_random_address(Address::random(address));
    let Host {
        central,
        mut runner,
        ..
    } = bluetooth.build();
    let mut scanner = Scanner::new(central);
    let found = Found(RefCell::new(Vec::new()));
    let scan = async {
        let mut config = ScanConfig::default();
        config.active = true;
        if let Ok(_session) = scanner.scan(&config).await {
            Timer::after_secs(8).await;
        }
    };
    let _ = select(runner.run_with_handler(&found), scan).await;
    found.0.into_inner()
}
