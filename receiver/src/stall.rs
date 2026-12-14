use core::{fmt::Write as _, ptr};

use esp_hal::rng::Trng;
use esp_hal::{ram, rtc_cntl::SocResetReason, system};
use heapless::String;

const MAGIC: u32 = 0x5750_5354;

// The runtime preserves RTC fast RAM across a watchdog reset. A checksum
// prevents a torn stage write or random power-on contents becoming a report.
#[ram(unstable(rtc_fast, persistent))]
static mut LAST_STAGE: [u32; 3] = [0; 3];

#[derive(Clone, Copy)]
#[repr(u32)]
pub enum Stage {
    Boot = 1,
    Provisioning = 2,
    Network = 3,
    HealthContact = 4,
    Claim = 5,
    Printing = 6,
    OtaCheck = 7,
    IdleWait = 8,
    Halted = 9,
}

impl Stage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Boot => "boot",
            Self::Provisioning => "provisioning",
            Self::Network => "network",
            Self::HealthContact => "health_contact",
            Self::Claim => "claim",
            Self::Printing => "printing",
            Self::OtaCheck => "ota_check",
            Self::IdleWait => "idle_wait",
            Self::Halted => "halted",
        }
    }

    fn from_code(code: u32) -> Option<Self> {
        Some(match code {
            1 => Self::Boot,
            2 => Self::Provisioning,
            3 => Self::Network,
            4 => Self::HealthContact,
            5 => Self::Claim,
            6 => Self::Printing,
            7 => Self::OtaCheck,
            8 => Self::IdleWait,
            9 => Self::Halted,
            _ => return None,
        })
    }
}

fn read_stage() -> Option<Stage> {
    let base = ptr::addr_of_mut!(LAST_STAGE).cast::<u32>();
    // Only the main receiver task writes this static. Volatile accesses keep
    // the breadcrumb in RTC RAM before a hardware reset.
    let (magic, stage, check) = unsafe {
        (
            ptr::read_volatile(base),
            ptr::read_volatile(base.add(1)),
            ptr::read_volatile(base.add(2)),
        )
    };
    (magic == MAGIC && check == (MAGIC ^ stage ^ u32::MAX))
        .then(|| Stage::from_code(stage))
        .flatten()
}

pub fn mark(stage: Stage) {
    let base = ptr::addr_of_mut!(LAST_STAGE).cast::<u32>();
    unsafe {
        ptr::write_volatile(base, 0);
        ptr::write_volatile(base.add(1), stage as u32);
        ptr::write_volatile(base.add(2), MAGIC ^ stage as u32 ^ u32::MAX);
        ptr::write_volatile(base, MAGIC);
    }
}

pub fn watchdog_stage() -> Option<Stage> {
    let reason = system::reset_reason()?;
    let watchdog = matches!(
        reason,
        SocResetReason::CoreMwdt0
            | SocResetReason::CoreMwdt1
            | SocResetReason::CpuMwdt0
            | SocResetReason::SysRtcWdt
            | SocResetReason::CoreRtcWdt
            | SocResetReason::CpuRtcWdt
            | SocResetReason::SysSuperWdt
    );
    watchdog.then(read_stage).flatten()
}

pub struct Recovery {
    pub event_id: String<32>,
    pub stage: Stage,
}

impl Recovery {
    pub fn new(stage: Stage, rng: &Trng) -> Self {
        let mut bytes = [0; 16];
        rng.read(&mut bytes);
        let mut event_id = String::new();
        for byte in bytes {
            write!(event_id, "{byte:02x}").expect("watchdog event ID length");
        }
        Self { event_id, stage }
    }
}
