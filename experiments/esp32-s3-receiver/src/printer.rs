use core::cell::RefCell;
use embassy_futures::select::{Either, select};
use embassy_time::{Duration, Instant, Timer, with_deadline, with_timeout};
use esp_println::println;
use esp_radio::ble::controller::BleConnector;
use heapless::Vec;
use trouble_host::prelude::*;
use warmpost_receiver::pd01::{Feedback, PrintStream};

pub type Ble = ExternalController<BleConnector<'static>, 4>;
pub type BleStack<'a> = trouble_host::Stack<'a, Ble, DefaultPacketPool>;
type Client<'a> = GattClient<'a, Ble, DefaultPacketPool, 20>;

#[derive(Debug)]
pub enum Error {
    Prepare(&'static str),
    Deferred,
    Transfer(&'static str),
}

pub async fn scan(
    central: Central<'_, Ble, DefaultPacketPool>,
    mut runner: Runner<'_, Ble, DefaultPacketPool>,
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

pub async fn print<'stack>(
    stack: &'stack BleStack<'stack>,
    central: &mut Central<'stack, Ble, DefaultPacketPool>,
    peer: Address,
    raster: &[u8],
    expires: Instant,
    begin: impl AsyncFnOnce() -> bool,
) -> Result<(), Error> {
    let overall = Instant::now() + Duration::from_secs(90);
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

    let result = async {
        let client = with_deadline(prep_deadline, Client::new(stack, &conn))
            .await
            .map_err(|_| prep_error(expires, "ATT MTU timeout"))?
            .map_err(|_| prep_error(expires, "ATT MTU"))?;

        let prepare_and_transfer = async {
            let (tx, mut listener) = with_deadline(prep_deadline, discover(&client))
                .await
                .map_err(|_| prep_error(expires, "GATT discovery timeout"))?
                .map_err(|cause| prep_error(expires, cause))?;
            if Instant::now() >= expires {
                return Err(Error::Deferred);
            }
            if !begin().await {
                return Err(Error::Deferred);
            }

            let mut feedback = Feedback::new();
            // Process any queued flow control before we make the first write.
            observe(&mut listener, &mut feedback, Duration::from_millis(20)).await?;
            feedback.ready = false;
            let size = usize::from(conn.att_mtu()).saturating_sub(3).min(245);
            if size == 0 {
                return Err(Error::Transfer("invalid ATT MTU"));
            }
            let mut data = [0u8; 245];
            let mut stream = PrintStream::new(raster);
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
    result
}

fn prep_error(deadline: Instant, message: &'static str) -> Error {
    if Instant::now() >= deadline {
        Error::Deferred
    } else {
        Error::Prepare(message)
    }
}

async fn discover<'a>(
    client: &'a Client<'_>,
) -> Result<(Characteristic<[u8]>, NotificationListener<'a, 512>), &'static str> {
    let services = client.services().await.map_err(|error| {
        println!("GATT: primary service discovery {error:?}");
        "service discovery"
    })?;
    let mut pair = None;
    for service in &services {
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
            if pair.replace((tx, rx)).is_some() {
                return Err("multiple PD01 profiles");
            }
            println!("GATT: PD01 AE01/AE02 in service {:?}", service.uuid());
        }
    }
    let (tx, rx) = pair.ok_or("AE01/AE02 profile absent")?;
    let listener = client.subscribe(&rx, false).await.map_err(|error| {
        println!("GATT: AE02 notification subscription {error:?}");
        "notification subscription"
    })?;
    Ok((tx, listener))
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
    feedback: &mut Feedback,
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
