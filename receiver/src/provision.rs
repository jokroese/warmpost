use embassy_time::{Duration, with_timeout};
use embedded_io_async::Read;
use esp_hal::{Async, usb_serial_jtag::UsbSerialJtagRx};
use esp_println::println;
use heapless::String;
use serde::{Deserialize, Serialize};
use trouble_host::prelude::{AddrKind, Address, BdAddr};
use warmpost_receiver::delivery::lower_hex;

use crate::storage::{CONFIG_BYTES, Storage};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Provisioning {
    pub wifi_ssid: String<32>,
    pub wifi_password: String<64>,
    pub host: String<253>,
    pub token: String<256>,
    pub printer_mac: String<17>,
    pub printer_address_type: AddressType,
    pub earliest_unix_time: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AddressType {
    Public,
    Random,
}

pub enum Selected {
    Scan,
    Setup,
    Run(Provisioning),
}

impl Provisioning {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let mut scratch = [0; 256];
        let (config, bytes_read) =
            serde_json_core::from_slice_escaped::<Self>(bytes, &mut scratch).ok()?;
        let valid_host = config.host.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && part.as_bytes()[0].is_ascii_alphanumeric()
                && part.as_bytes()[part.len() - 1].is_ascii_alphanumeric()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
        if bytes_read != bytes.len()
            || config.wifi_ssid.is_empty()
            || !(8..=63).contains(&config.wifi_password.len())
            || config.wifi_ssid.as_bytes().contains(&0)
            || config.wifi_password.as_bytes().contains(&0)
            || !valid_host
            || !config.host.contains('.')
            || config.token.len() < 16
            || !config
                .token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
            || !(1_750_000_000..=4_000_000_000).contains(&config.earliest_unix_time)
            || config.address().is_none()
        {
            return None;
        }
        Some(config)
    }

    pub fn address(&self) -> Option<Address> {
        let mut compact = [0; 12];
        let mut count = 0;
        if self.printer_mac.len() != 17 {
            return None;
        }
        for (i, ch) in self.printer_mac.bytes().enumerate() {
            if i % 3 == 2 {
                if ch != b':' {
                    return None;
                }
            } else {
                compact[count] = ch.to_ascii_lowercase();
                count += 1;
            }
        }
        let mut addr: [u8; 6] = lower_hex(&compact)?;
        addr.reverse();
        Some(Address {
            kind: match self.printer_address_type {
                AddressType::Public => AddrKind::PUBLIC,
                AddressType::Random => AddrKind::RANDOM,
            },
            addr: BdAddr::new(addr),
        })
    }
}

pub fn configured(storage: &mut Storage) -> Option<Provisioning> {
    let mut buf = [0; CONFIG_BYTES];
    let loaded = storage
        .load_config(&mut buf)
        .and_then(|n| Provisioning::parse(&buf[..n]));
    buf.fill(0);
    loaded
}

pub async fn read(mut rx: UsbSerialJtagRx<'static, Async>, storage: &mut Storage) -> Selected {
    let mut buf = [0; CONFIG_BYTES];
    let loaded = configured(storage);
    if loaded.is_some() {
        println!("BOOT: send scan or provision within 5 s");
    } else {
        return Selected::Setup;
    }
    loop {
        let command = if loaded.is_some() {
            with_timeout(Duration::from_secs(5), line(&mut rx, &mut buf))
                .await
                .ok()
                .flatten()
        } else {
            line(&mut rx, &mut buf).await
        };
        match command.map(|n| &buf[..n]) {
            Some(b"scan") => return Selected::Scan,
            Some(b"hotspot") => return Selected::Setup,
            Some(b"provision") => {
                println!("PROVISION: send one JSON line");
                match with_timeout(Duration::from_secs(60), line(&mut rx, &mut buf)).await {
                    Ok(Some(n)) => {
                        if let Some(config) = Provisioning::parse(&buf[..n]) {
                            if storage.save_config(&buf[..n]).is_ok() {
                                buf.fill(0);
                                println!("PROVISION: saved");
                                return Selected::Run(config);
                            }
                        }
                        println!("PROVISION: invalid or storage failure");
                        buf.fill(0);
                    }
                    _ => println!("PROVISION: no complete JSON line"),
                }
            }
            _ => {
                if let Some(config) = loaded {
                    return Selected::Run(config);
                }
                println!("SETUP: send scan or provision");
            }
        }
    }
}

async fn line(rx: &mut UsbSerialJtagRx<'static, Async>, buf: &mut [u8]) -> Option<usize> {
    let mut one = [0];
    let mut used = 0;
    let mut overflow = false;
    loop {
        if Read::read(rx, &mut one).await.ok()? != 1 {
            continue;
        }
        match one[0] {
            b'\n' => return (!overflow).then_some(used),
            b'\r' => {}
            byte if used < buf.len() => {
                buf[used] = byte;
                used += 1;
            }
            _ => overflow = true,
        }
    }
}
