//! Coordinate radio power through the task that owns the Wi-Fi controller.
use embassy_futures::select::{Either, select};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use embassy_time::{Duration, Timer, with_timeout};
use esp_println::println;
use esp_radio::wifi::{PowerSaveMode, WifiController};

// There is one print loop. A newer request supersedes an unprocessed request,
// so cancellation always leaves a request to restore idle modem power saving.
static REQUEST: Signal<CriticalSectionRawMutex, bool> = Signal::new();
static APPLIED: Signal<CriticalSectionRawMutex, (bool, bool)> = Signal::new();

async fn set_active(active: bool) -> Result<(), ()> {
    APPLIED.reset();
    REQUEST.signal(active);
    with_timeout(Duration::from_secs(10), async {
        loop {
            let (mode, success) = APPLIED.wait().await;
            if mode == active {
                return if success { Ok(()) } else { Err(()) };
            }
        }
    })
    .await
    .map_err(|_| ())?
}

pub struct ActiveBluetooth {
    armed: bool,
}

impl ActiveBluetooth {
    pub async fn acquire() -> Result<Self, ()> {
        let guard = Self { armed: true };
        set_active(true).await?;
        Ok(guard)
    }

    pub async fn release(mut self) {
        match set_active(false).await {
            Ok(()) => self.armed = false,
            Err(_) => println!("RADIO: idle power restore pending"),
        }
        // Drop requeues the idle request after a timeout or failed setting.
    }
}

impl Drop for ActiveBluetooth {
    fn drop(&mut self) {
        if self.armed {
            REQUEST.signal(false);
        }
    }
}

fn apply(controller: &mut WifiController<'_>, active: bool) {
    let mode = if active {
        PowerSaveMode::None
    } else {
        PowerSaveMode::Minimum
    };
    let success = controller.set_power_saving(mode).is_ok();
    println!("RADIO: Bluetooth active={active}; Wi-Fi power mode applied={success}");
    APPLIED.signal((active, success));
}

#[embassy_executor::task]
pub async fn wifi(mut controller: WifiController<'static>) {
    loop {
        if let Some(active) = REQUEST.try_take() {
            apply(&mut controller, active);
        }
        // Bound the SDK event wait so an idle-power request cannot be stranded.
        // The SDK attempt may finish after timeout, so check state before retrying.
        let connected = if controller.is_connected() {
            true
        } else {
            match with_timeout(Duration::from_secs(20), controller.connect_async()).await {
                Ok(Ok(_)) => true,
                Ok(Err(err)) => {
                    println!("NET: Wi-Fi connect error {err:?}");
                    false
                }
                Err(_) => {
                    println!("NET: Wi-Fi connect wait timed out");
                    false
                }
            }
        };
        if connected {
            println!("NET: Wi-Fi connected");
            loop {
                match select(controller.wait_for_disconnect_async(), REQUEST.wait()).await {
                    Either::First(_) => break,
                    Either::Second(active) => apply(&mut controller, active),
                }
            }
            println!("NET: Wi-Fi disconnected");
        }
        let delay = Timer::after_secs(5);
        let mut delay = core::pin::pin!(delay);
        loop {
            match select(delay.as_mut(), REQUEST.wait()).await {
                Either::First(_) => break,
                Either::Second(active) => apply(&mut controller, active),
            }
        }
    }
}
