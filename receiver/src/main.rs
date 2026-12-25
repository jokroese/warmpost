#![no_std]
#![no_main]
#![cfg_attr(feature = "panic-recovery-test", feature(asm_experimental_arch))]

mod clock;
mod firmware_update;
mod hotspot;
mod ota_flash;
mod printer;
mod provision;
mod radio_power;
mod relay;
mod stall;
mod storage;

use embassy_executor::Spawner;
use embassy_net::{Runner, StackResources};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    interrupt::software::SoftwareInterruptControl,
    psram::Psram,
    ram,
    rng::{Trng, TrngSource},
    timer::timg::{MwdtStage, TimerGroup, TimerGroupInstance, Wdt},
    usb_serial_jtag::UsbSerialJtag,
};
use esp_println::println;
use esp_radio::{
    ble::controller::BleConnector,
    wifi::{Config, ControllerConfig, Interface, PowerSaveMode, sta::StationConfig},
};
use esp_storage::FlashStorage;
use mbedtls_rs::Tls;
use static_cell::StaticCell;
use tinyrlibc as _;
use trouble_host::prelude::*;
use warmpost_receiver::{
    delivery::{Key, MAX_BYTES, ReportOutcome, State},
    journal::Record,
};

use crate::stall::Stage;
use crate::{firmware_update::Updater, relay::Relay, storage::Storage};

esp_bootloader_esp_idf::esp_app_desc!(
    firmware_update::VERSION,
    env!("CARGO_PKG_NAME"),
    esp_bootloader_esp_idf::BUILD_TIME,
    esp_bootloader_esp_idf::BUILD_DATE,
    esp_bootloader_esp_idf::ESP_IDF_COMPATIBLE_VERSION,
    esp_bootloader_esp_idf::MMU_PAGE_SIZE,
    0,
    u16::MAX,
    esp_bootloader_esp_idf::SECURE_VERSION
);

// Reconcile occasionally even if a notification is lost. During normal idle
// operation the SSE stream carries only small heartbeats, not repeated claims.
const RECONCILE_INTERVAL: Duration = Duration::from_secs(300);
const STREAM_RETRY_DELAY: Duration = Duration::from_secs(30);
// The idle stream can last five minutes; printing and OTA downloads have
// separate 90-second limits. A ten-minute watchdog catches lost progress.
const NORMAL_WATCHDOG_SECONDS: u64 = 600;

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    // Leave headroom for TLS and BLE without running at the maximum 240 MHz.
    let peripherals = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::_160MHz));
    let watchdog_stage = stall::watchdog_stage();
    stall::mark(Stage::Boot);
    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: 64 * 1024);
    esp_alloc::heap_allocator!(size: 132 * 1024);

    let timg = TimerGroup::new(peripherals.TIMG0);
    let sw = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg.timer0, sw.software_interrupt0);
    let mut watchdog = timg.wdt;
    // Arm before accessing local storage so early trial hangs also reset.
    let trial_deadline = Instant::now() + Duration::from_secs(firmware_update::TRIAL_SECONDS);
    watchdog.set_timeout(
        MwdtStage::Stage0,
        esp_hal::time::Duration::from_secs(firmware_update::TRIAL_SECONDS),
    );
    watchdog.enable();

    let mut storage = Storage::open(FlashStorage::new(peripherals.FLASH)).expect("open journal");
    let mut updater = Updater::boot(&mut storage);
    if !updater.in_trial() {
        watchdog.set_timeout(
            MwdtStage::Stage0,
            esp_hal::time::Duration::from_secs(NORMAL_WATCHDOG_SECONDS),
        );
        watchdog.feed();
    }

    let psram = Psram::new(peripherals.PSRAM, Default::default());
    let (psram_ptr, psram_size) = psram.raw_parts();
    println!("Warmpost receiver ESP32-S3; PSRAM {psram_size} bytes");
    assert!(psram_size >= MAX_BYTES, "missing raster PSRAM");
    // The PSRAM driver owns the mapping for the lifetime of main. The first
    // MAX_BYTES are reserved solely for the receiver's raster buffer.
    let raster = unsafe { core::slice::from_raw_parts_mut(psram_ptr, MAX_BYTES) };
    raster.fill(0);

    if let Some(record) = storage.record()
        && let Some(state) = record.state.interrupted_attempt()
    {
        store(&mut storage, record.key, state);
        println!("RECOVER {} uncertain", record.key.id());
    }

    let (rx, _) = UsbSerialJtag::new(peripherals.USB_DEVICE)
        .into_async()
        .split();
    let mut setup_button = esp_hal::gpio::Input::new(
        peripherals.GPIO0,
        esp_hal::gpio::InputConfig::default().with_pull(esp_hal::gpio::Pull::Up),
    );
    stall::mark(Stage::Provisioning);
    let awaiting_claim = hotspot::awaiting_claim(&mut storage);
    let selected = if updater.in_trial() {
        provision::Selected::Run(
            provision::configured(&mut storage).expect("trial receiver configuration"),
        )
    } else if hotspot::pending(&mut storage) {
        provision::Selected::Setup
    } else {
        match embassy_futures::select::select(
            async {
                if let Some(config) = awaiting_claim.clone() {
                    Timer::after_secs(5).await;
                    provision::Selected::Run(config)
                } else {
                    provision::read(rx, &mut storage).await
                }
            },
            async {
                loop {
                    setup_button.wait_for_low().await;
                    Timer::after_secs(2).await;
                    if setup_button.is_low() {
                        break;
                    }
                }
            },
        )
        .await
        {
            embassy_futures::select::Either::First(selected) => selected,
            embassy_futures::select::Either::Second(()) => provision::Selected::Setup,
        }
    };
    let _entropy = TrngSource::new(peripherals.RNG, peripherals.ADC1);
    let entropy = Trng::try_new().expect("initialise hardware entropy");
    let mut address = [0; 6];
    entropy.read(&mut address);
    address[5] |= 0xc0; // BLE static random address for the lifetime of this boot.

    let mut bt = peripherals.BT;
    let config = match selected {
        provision::Selected::Run(config) => config,
        provision::Selected::Setup => {
            watchdog.disable();
            hotspot::run(peripherals.WIFI, &mut bt, address, &mut storage, &entropy).await
        }
        provision::Selected::Scan => {
            watchdog.disable();
            {
                let ble: printer::Ble<'_> = ExternalController::new(
                    BleConnector::new(bt.reborrow(), Default::default()).expect("start BLE radio"),
                );
                let mut resources = HostResources::<DefaultPacketPool, 1, 2>::new();
                let bluetooth = trouble_host::new(ble, &mut resources)
                    .set_random_address(Address::random(address));
                let Host {
                    central, runner, ..
                } = bluetooth.build();
                printer::scan(central, runner).await;
            }
            core::future::pending::<()>().await;
            return;
        }
    };
    let peer = config.address().expect("provisioned printer address");
    updater.set_recovery(watchdog_stage.map(|stage| stall::Recovery::new(stage, &entropy)));
    stall::mark(Stage::Network);
    watchdog.feed();

    let station = Config::Station(
        StationConfig::default()
            .with_ssid(config.wifi_ssid.as_str())
            .with_password(config.wifi_password.as_str().into()),
    );
    let (mut controller, interfaces) = esp_radio::wifi::new(
        peripherals.WIFI,
        ControllerConfig::default().with_initial_config(station),
    )
    .expect("configure Wi-Fi");
    // Stay associated, but let the modem sleep between DTIM beacons.
    controller
        .set_power_saving(PowerSaveMode::Minimum)
        .expect("enable Wi-Fi modem power saving");
    controller
        .set_max_tx_power(80)
        .expect("set Wi-Fi transmit power");

    static STACK_RESOURCES: StaticCell<StackResources<4>> = StaticCell::new();
    let seed = (u64::from(entropy.random()) << 32) | u64::from(entropy.random());
    let (stack, net) = embassy_net::new(
        interfaces.station,
        embassy_net::Config::dhcpv4(Default::default()),
        STACK_RESOURCES.init_with(StackResources::new),
        seed,
    );
    spawner.spawn(network(net).expect("network task"));
    spawner.spawn(radio_power::wifi(controller).expect("Wi-Fi task"));

    println!("NET: waiting for DHCP and SNTP");
    let epoch = loop {
        stack.wait_config_up().await;
        match with_timeout(
            Duration::from_secs(10),
            clock::sntp(stack, config.earliest_unix_time, &entropy),
        )
        .await
        {
            Ok(Some(epoch)) => break epoch,
            _ => {
                println!("NET: SNTP unavailable; relay waits");
                Timer::after_secs(10).await;
            }
        }
    };
    clock::initialise(epoch);
    static TLS_ENTROPY: StaticCell<Trng> = StaticCell::new();
    let tls = Tls::new(TLS_ENTROPY.init(entropy)).expect("initialise TLS");
    let relay = Relay::new(stack, tls.reference(), &config.host, &config.token);

    if updater.in_trial() {
        stall::mark(Stage::HealthContact);
        updater.confirm(&relay, &mut storage, trial_deadline).await;
        watchdog.set_timeout(
            MwdtStage::Stage0,
            esp_hal::time::Duration::from_secs(NORMAL_WATCHDOG_SECONDS),
        );
        watchdog.feed();
    }

    if awaiting_claim
        .as_ref()
        .is_some_and(|p| p.token == config.token)
    {
        println!("SETUP: waiting for account confirmation");
        loop {
            watchdog.feed();
            if matches!(relay.pairing_ready().await, Ok(true))
                && hotspot::activate(&mut storage, &config).is_ok()
            {
                break;
            }
            Timer::after_secs(5).await;
        }
    }
    updater.report(&relay, &storage).await;
    println!("READY: verified HTTPS required for {}", config.host);
    // Test builds stop only after trial confirmation. A watchdog reboot skips
    // injection so the same image can reconnect and fetch its replacement.
    #[cfg(any(feature = "watchdog-recovery-test", feature = "panic-recovery-test"))]
    if watchdog_stage.is_none() {
        watchdog.feed();
        stall::mark(Stage::IdleWait);
        #[cfg(feature = "panic-recovery-test")]
        {
            println!("RECOVERY TEST: IllegalInstruction; watchdog in {NORMAL_WATCHDOG_SECONDS}s");
            // Deliberately enter the real CPU exception handler, including its
            // interrupt masking and halt behaviour, rather than simulating it.
            unsafe { core::arch::asm!("ill", options(noreturn)) };
        }
        #[cfg(not(feature = "panic-recovery-test"))]
        println!("RECOVERY TEST: main task stalled; watchdog in {NORMAL_WATCHDOG_SECONDS}s");
        #[cfg(not(feature = "panic-recovery-test"))]
        core::future::pending::<()>().await;
    }
    #[cfg(feature = "ble-lifecycle-test")]
    {
        for cycle in 1..=8 {
            let mut packets: heapless::Vec<_, 32> = heapless::Vec::new();
            while let Some(packet) = DefaultPacketPool::allocate() {
                if packets.push(packet).is_err() {
                    break;
                }
            }
            println!(
                "BLE TEST: free packets {} / {}",
                packets.len(),
                DefaultPacketPool::capacity()
            );
            drop(packets);
            let ready = core::cell::Cell::new(false);
            let outcome = printer::print_on_demand(
                &mut bt,
                address,
                peer,
                &[],
                Instant::now() + Duration::from_secs(60),
                async || {
                    ready.set(true);
                    false
                },
            )
            .await;
            println!(
                "BLE TEST: cycle {cycle} ready={} outcome={outcome:?}",
                ready.get()
            );
            Timer::after_secs(5).await;
        }
        println!("BLE TEST: complete; printing disabled, reset with production firmware");
        core::future::pending::<()>().await;
    }
    #[cfg(not(feature = "ble-lifecycle-test"))]
    receive(
        &relay,
        &mut storage,
        &mut updater,
        &mut watchdog,
        &mut bt,
        address,
        peer,
        raster,
    )
    .await;
}

#[embassy_executor::task]
async fn network(mut runner: Runner<'static, Interface<'static>>) {
    runner.run().await;
}

async fn receive<T: TimerGroupInstance>(
    relay: &Relay<'_>,
    storage: &mut Storage,
    updater: &mut Updater,
    watchdog: &mut Wdt<T>,
    bt: &mut esp_hal::peripherals::BT<'static>,
    address: [u8; 6],
    peer: Address,
    raster: &mut [u8],
) -> core::convert::Infallible {
    let mut acknowledged = None;
    // Terminal reports precede the next claim. The last terminal record stays
    // in flash until a different job is verified, including after a report ACK.
    loop {
        watchdog.feed();
        if let Some(record) = storage.record()
            && record.state.terminal()
            && record.state != State::Closed
            && acknowledged != Some(record)
        {
            if report(relay, record.key, record.state).await == Some(ReportOutcome::Accepted) {
                acknowledged = Some(record);
            } else {
                if !reconcile(relay, storage, record).await {
                    Timer::after_secs(5).await;
                }
                continue;
            }
        }

        stall::mark(Stage::Claim);
        match relay.claim(raster).await {
            Ok(Some(job)) => {
                clock::use_authenticated_time(job.server_time);
                let key = job.key;
                if let Some(record) = storage.record() {
                    if record.key.id == key.id && (record.key != key || record.state.terminal()) {
                        println!("HALT: unexpected repeat or changed raster for {}", key.id());
                        stall::mark(Stage::Halted);
                        core::future::pending::<()>().await;
                    }
                    if record.key != key && record.state == State::Received {
                        // Policy can release or cancel the previous claim while the receiver is offline.
                        if !reconcile(relay, storage, record).await {
                            Timer::after_secs(5).await;
                        }
                        continue;
                    }
                }
                if job.server_attempting {
                    store(storage, key, State::Uncertain);
                    continue;
                }
                if job.expires <= job.server_time {
                    store(storage, key, State::Expired);
                    continue;
                }

                let Some(pixels) = job
                    .len
                    .map(|len| &raster[..len])
                    .filter(|pixels| key.matches(pixels))
                else {
                    println!("REJECT {} invalid raster metadata or SHA-256", key.id());
                    store(storage, key, State::Failed);
                    continue;
                };
                if job.deadline <= Instant::now() {
                    Timer::after_secs(2).await;
                    continue;
                }

                if !matches!(storage.record(), Some(record) if record.key == key && record.state == State::Received)
                {
                    store(storage, key, State::Received);
                }
                match report(relay, key, State::Received).await {
                    Some(ReportOutcome::Accepted) => {}
                    Some(ReportOutcome::Closed) => {
                        store(storage, key, State::Closed);
                        continue;
                    }
                    _ => {
                        Timer::after_secs(5).await;
                        continue;
                    }
                }
                stall::mark(Stage::Printing);
                let print =
                    printer::print_on_demand(bt, address, peer, pixels, job.deadline, async || {
                        if Instant::now() >= job.deadline {
                            return false;
                        }
                        store(storage, key, State::Attempting);
                        let outcome = report(relay, key, State::Attempting).await;
                        if let Some(state) = outcome.and_then(ReportOutcome::journal_update) {
                            store(storage, key, state);
                        }
                        outcome.is_some_and(ReportOutcome::permits_transfer)
                            && Instant::now() < job.deadline
                    })
                    .await;

                let state = storage.record().expect("delivery journal record").state;
                let terminal = match print {
                    Ok(()) => Some(State::Sent),
                    Err(error) => {
                        match error {
                            printer::Error::Prepare(cause) | printer::Error::Transfer(cause) => {
                                println!("Printer {}: {cause}", key.id());
                            }
                            printer::Error::Deferred => {}
                        }
                        state.after_print_error(matches!(error, printer::Error::Deferred))
                    }
                };
                if let Some(state) = terminal {
                    store(storage, key, state);
                    continue;
                }
            }
            Ok(None) => {
                if let Some(record) = storage.record()
                    && record.state == State::Received
                {
                    if reconcile(relay, storage, record).await {
                        continue;
                    }
                }
                let settled = !storage.record().is_some_and(|record| {
                    matches!(record.state, State::Received | State::Attempting)
                });
                let wait = if settled {
                    stall::mark(Stage::OtaCheck);
                    updater.check_idle(relay, storage).await;
                    RECONCILE_INTERVAL.min(updater.delay())
                } else {
                    RECONCILE_INTERVAL
                };
                stall::mark(Stage::IdleWait);
                match with_timeout(wait, relay.wait_for_work()).await {
                    Ok(Ok(())) | Err(_) => {}
                    Ok(Err(error)) => {
                        println!("EVENTS: {error:?}; retrying with a claim");
                        // Also supports an older relay without the SSE endpoint.
                        Timer::after(STREAM_RETRY_DELAY).await;
                    }
                }
                continue;
            }
            Err(error) => match error {
                relay::Error::Status(status) => println!("CLAIM: HTTP {status}"),
                relay::Error::Tls(error) => println!("CLAIM: TLS {error:?}"),
                error => println!("CLAIM: {error:?}"),
            },
        }
        Timer::after_secs(5).await;
    }
}

fn store(storage: &mut Storage, key: Key, state: State) {
    storage
        .save(key, state)
        .expect("durable delivery journal write");
    println!("JOURNAL {} {}", key.id(), state.as_str());
}

async fn reconcile(relay: &Relay<'_>, storage: &mut Storage, record: Record) -> bool {
    match relay.status(record.key).await {
        Ok(status) => {
            if let Some(state) = status.reconcile(record.state) {
                store(storage, record.key, state);
                return true;
            }
            println!("STATUS {} {status:?}", record.key.id());
        }
        Err(error) => println!("STATUS {} {error:?}", record.key.id()),
    }
    false
}

async fn report(relay: &Relay<'_>, key: Key, state: State) -> Option<ReportOutcome> {
    match relay.report(key, state).await {
        Ok(outcome) => {
            println!("REPORT {} {} {outcome:?}", key.id(), state.as_str());
            Some(outcome)
        }
        Err(error) => {
            println!("REPORT {} {} {error:?}", key.id(), state.as_str());
            None
        }
    }
}
