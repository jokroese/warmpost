use embassy_time::{Duration, Instant, Timer, with_timeout};
use esp_bootloader_esp_idf::ota::OtaImageState;
use esp_hal::system::software_reset;
use esp_println::println;
use serde::Serialize;
use warmpost_receiver::{
    delivery::lower_hex,
    firmware::{Attempt, ENVELOPE_BYTES, Manifest, Phase, Slot, valid_version, verify_image},
};

use crate::{
    ota_flash,
    relay::{self, Relay},
    stall::Recovery,
    storage::Storage,
};

pub const VERSION: &str = match option_env!("WARMPOST_FIRMWARE_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
pub const BUILD: &str = match option_env!("WARMPOST_FIRMWARE_BUILD") {
    Some(build) => {
        assert!(lower_hex::<20>(build.as_bytes()).is_some());
        build
    }
    None => "development",
};
const _: () = assert!(valid_version(VERSION));
pub const TRIAL_SECONDS: u64 = 120;
const POLL_SECS: u64 = 300;
const FIRST_RETRY_SECS: u64 = 15;

// Development builds without a configured trust root have OTA disabled.
fn verification_key() -> Option<[u8; 32]> {
    lower_hex(option_env!("WARMPOST_FIRMWARE_PUBLIC_KEY")?.as_bytes())
}

#[derive(Serialize)]
struct Status<'a> {
    installed_version: &'a str,
    attempted_sequence: Option<u32>,
    attempted_version: Option<&'a str>,
    outcome: Option<Phase>,
    watchdog_event_id: Option<&'a str>,
    last_reset_reason: Option<&'a str>,
    last_progress_stage: Option<&'a str>,
}

pub struct Updater {
    running: Option<Slot>,
    trial: bool,
    next_check: Instant,
    retry_secs: u64,
    recovery: Option<Recovery>,
}

impl Updater {
    pub fn boot(storage: &mut Storage) -> Self {
        let mut updater = Self {
            running: None,
            trial: false,
            next_check: Instant::now(),
            retry_secs: FIRST_RETRY_SECS,
            recovery: None,
        };
        let has_ota_layout = storage.ota_flash().is_some();
        if let Err(error) = updater.inspect_boot(storage) {
            println!("OTA: {error}");
            if updater.trial || (has_ota_layout && updater.running.is_none()) {
                if let (Some(flash), Some(running)) = (storage.ota_flash(), updater.running) {
                    let _ = ota_flash::set_trial_state(flash, running, OtaImageState::Invalid);
                }
                // An unreadable selection on an OTA layout may be a trial.
                // Keep it from reaching the delivery loop without confirmation.
                software_reset();
            }
            updater.running = None;
        }
        println!(
            "OTA: firmware version {VERSION}, build {BUILD}, slot {:?}",
            updater.running
        );
        updater
    }

    fn inspect_boot(&mut self, storage: &mut Storage) -> Result<(), &'static str> {
        let flash = storage.ota_flash().ok_or("partition layout unavailable")?;
        let (running, entries) = ota_flash::boot_state(flash)?;
        self.running = Some(running);
        let entry = entries
            .iter()
            .flatten()
            .filter(|entry| entry.slot() == running)
            .max_by_key(|entry| entry.sequence);
        self.trial = entry.is_some_and(|entry| {
            matches!(
                entry.state,
                OtaImageState::New | OtaImageState::PendingVerify
            )
        });
        let attempt = storage.ota_attempt()?.cloned();
        if entry.is_some_and(|entry| {
            matches!(entry.state, OtaImageState::Invalid | OtaImageState::Aborted)
        }) || (entry.is_none()
            && (running == Slot::B
                || attempt.as_ref().is_some_and(|attempt| {
                    attempt.phase == Phase::Armed && attempt.slot == running
                })))
        {
            self.trial = true;
            return Err("running slot has no usable boot selection");
        }
        if self.trial {
            let entry = entry.ok_or("trial boot entry missing")?;
            if entry.state != OtaImageState::PendingVerify {
                return Err("bootloader did not enable rollback for the trial");
            }
            if !attempt.as_ref().is_some_and(|attempt| {
                attempt.phase == Phase::Armed
                    && attempt.slot == running
                    && entry.release == Some(attempt.sequence)
                    && attempt.version == VERSION
            }) {
                return Err("trial does not match committed release");
            }
            println!("OTA: trial is pending confirmation");
        } else if let Some(mut attempt) = attempt {
            let confirmed = entry.is_some_and(|entry| {
                entry.state == OtaImageState::Valid && entry.release == Some(attempt.sequence)
            });
            let selected = entries.iter().flatten().any(|entry| {
                entry.slot() == attempt.slot && entry.release == Some(attempt.sequence)
            });
            if attempt.settle_armed(running, confirmed, selected) {
                println!("OTA: release {} {:?}", attempt.sequence, attempt.phase);
                storage.save_attempt(attempt)?;
            }
        }
        Ok(())
    }

    pub fn in_trial(&self) -> bool {
        self.trial
    }

    pub fn set_recovery(&mut self, recovery: Option<Recovery>) {
        self.recovery = recovery;
    }

    pub async fn confirm(&mut self, relay: &Relay<'_>, storage: &mut Storage, deadline: Instant) {
        if !self.trial {
            return;
        }
        #[cfg(feature = "ota-trial-fail-test")]
        wait_for_trial_watchdog().await;

        let contact = with_timeout(deadline.saturating_duration_since(Instant::now()), async {
            loop {
                match relay.firmware_status(b"{}").await {
                    Ok(()) => break,
                    Err(error) => println!("OTA: trial health contact {error:?}"),
                }
                Timer::after_secs(5).await;
            }
        })
        .await;
        if contact.is_err() || Instant::now() >= deadline {
            println!("OTA: trial health deadline expired");
            software_reset();
        }

        let flash = storage.ota_flash().expect("trial OTA layout");
        let running = self.running.expect("trial running slot");
        ota_flash::set_trial_state(flash, running, OtaImageState::Valid)
            .expect("confirm trial boot state");
        self.trial = false;
        let mut attempt = storage
            .ota_attempt()
            .expect("trial metadata")
            .expect("committed trial")
            .clone();
        println!("OTA: confirmed release {}", attempt.sequence);
        attempt.phase = Phase::Succeeded;
        if let Err(error) = storage.save_attempt(attempt) {
            // The bootloader has confirmed the app. Reconcile this record from
            // the confirmed boot entry on the next boot if the write was torn.
            println!("OTA: could not persist confirmation: {error}");
        }
    }

    pub fn delay(&self) -> Duration {
        self.next_check.saturating_duration_since(Instant::now())
    }

    pub async fn check_idle(&mut self, relay: &Relay<'_>, storage: &mut Storage) {
        if Instant::now() < self.next_check {
            return;
        }
        let transient = match self.check_offer(relay, storage).await {
            Ok(()) => false,
            Err(CheckError::Relay(relay::Error::Headers)) => {
                println!("OTA: rejected malformed firmware response");
                if let Err(error) = self.record_rejected_offer(storage) {
                    println!("OTA: could not save rejected offer: {error}");
                }
                false
            }
            Err(CheckError::Relay(relay::Error::Status(404))) => false,
            Err(CheckError::Relay(error)) => {
                println!("OTA: firmware request {error:?}");
                true
            }
            Err(CheckError::Flash(error)) => {
                println!("OTA: {error}");
                true
            }
        };
        self.report(relay, storage).await;
        let seconds = if transient {
            self.retry_secs
        } else {
            POLL_SECS
        };
        self.retry_secs = if transient {
            (self.retry_secs * 2).min(POLL_SECS)
        } else {
            FIRST_RETRY_SECS
        };
        self.next_check = Instant::now() + Duration::from_secs(seconds);
    }

    async fn check_offer(
        &mut self,
        relay: &Relay<'_>,
        storage: &mut Storage,
    ) -> Result<(), CheckError> {
        let (Some(key), Some(running)) = (verification_key(), self.running) else {
            return Ok(());
        };
        let mut body = [0; ENVELOPE_BYTES];
        let Some(size) = relay.firmware_manifest(&mut body).await? else {
            return Ok(());
        };
        let Some(manifest) = Manifest::verify(&body[..size], &key) else {
            self.record_rejected_offer(storage)?;
            println!("OTA: rejected firmware manifest");
            return Ok(());
        };
        let previous = storage.ota_attempt()?;
        let watermark = previous.map_or(0, |attempt| attempt.watermark);
        if previous.is_some_and(|attempt| attempt.suppresses(manifest.sequence)) {
            return Ok(());
        }
        let previous = previous.cloned();
        let flash = storage.ota_flash().ok_or("OTA flash unavailable")?;
        let slot = ota_flash::inactive_slot(flash, running)?;
        let mut attempt = Attempt {
            generation: 0,
            watermark,
            sequence: manifest.sequence,
            version: manifest.version.clone(),
            slot,
            phase: Phase::Downloading,
        };
        if !previous.is_some_and(|previous| {
            previous.sequence == attempt.sequence && previous.phase == Phase::Downloading
        }) {
            storage.save_attempt(attempt.clone())?;
        }
        println!("OTA: downloading release {} to {slot:?}", manifest.sequence);
        match relay
            .firmware_image(&manifest, |position, data| {
                storage.write_candidate(slot, position, data)
            })
            .await
        {
            Ok(()) => {}
            Err(relay::Error::Headers) => {
                attempt.phase = Phase::Rejected;
                storage.save_attempt(attempt)?;
                println!("OTA: rejected firmware HTTP framing");
                return Ok(());
            }
            Err(relay::Error::FirmwareWrite(error)) => return Err(CheckError::Flash(error)),
            Err(error) => return Err(error.into()),
        }
        if !verify_image(&manifest, |position, data| {
            storage.read_candidate(slot, position, data)
        }) {
            attempt.phase = Phase::Rejected;
            storage.save_attempt(attempt)?;
            println!("OTA: rejected firmware image format or digest");
            return Ok(());
        }

        // This watermark survives activation/reboot and is advanced only
        // after verifying the complete candidate as read back from flash.
        attempt.phase = Phase::Armed;
        attempt.watermark = manifest.sequence;
        storage.save_attempt(attempt.clone())?;
        let flash = storage.ota_flash().ok_or("OTA flash unavailable")?;
        if let Err(error) = ota_flash::activate(flash, running, slot, manifest.sequence) {
            // Activation may have completed even if readback failed. Reboot
            // so a committed trial cannot leave this old app operating.
            println!("OTA: activation needs boot recovery: {error}");
            software_reset();
        }
        println!("OTA: rebooting into release {}", attempt.sequence);
        software_reset();
    }

    fn record_rejected_offer(&self, storage: &mut Storage) -> Result<(), &'static str> {
        let previous = storage.ota_attempt()?;
        if previous.is_some_and(|attempt| attempt.phase == Phase::Rejected && attempt.sequence == 0)
        {
            return Ok(());
        }
        storage.save_attempt(Attempt {
            generation: 0,
            watermark: previous.map_or(0, |attempt| attempt.watermark),
            sequence: 0,
            version: heapless::String::new(),
            slot: self.running.ok_or("unknown running slot")?.other(),
            phase: Phase::Rejected,
        })
    }

    pub async fn report(&self, relay: &Relay<'_>, storage: &Storage) {
        let attempt = storage.ota_attempt().ok().flatten();
        let outcome = attempt.map(|attempt| match attempt.phase {
            Phase::Armed | Phase::Downloading => Phase::Interrupted,
            phase => phase,
        });
        let identified = attempt.filter(|attempt| attempt.sequence != 0);
        let body = Status {
            installed_version: VERSION,
            attempted_sequence: identified.map(|attempt| attempt.sequence),
            attempted_version: identified.map(|attempt| attempt.version.as_str()),
            outcome,
            watchdog_event_id: self.recovery.as_ref().map(|event| event.event_id.as_str()),
            last_reset_reason: self.recovery.as_ref().map(|_| "watchdog"),
            last_progress_stage: self.recovery.as_ref().map(|event| event.stage.as_str()),
        };
        let mut buffer = [0; 384];
        if let Ok(len) = serde_json_core::to_slice(&body, &mut buffer)
            && let Err(error) = relay.firmware_status(&buffer[..len]).await
        {
            println!("OTA: status {error:?}");
        }
    }
}

#[cfg(feature = "ota-trial-fail-test")]
async fn wait_for_trial_watchdog() {
    println!("OTA: intentionally leaving the trial unconfirmed");
    core::future::pending::<()>().await;
}

enum CheckError {
    Relay(relay::Error),
    Flash(&'static str),
}

impl From<relay::Error> for CheckError {
    fn from(error: relay::Error) -> Self {
        Self::Relay(error)
    }
}

impl From<&'static str> for CheckError {
    fn from(error: &'static str) -> Self {
        Self::Flash(error)
    }
}
