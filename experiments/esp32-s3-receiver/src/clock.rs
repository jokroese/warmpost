use core::sync::atomic::{AtomicU32, Ordering};
use embassy_net::{
    IpEndpoint, Stack,
    dns::DnsQueryType,
    udp::{PacketMetadata, UdpSocket},
};
use embassy_time::Instant;
use esp_hal::rng::Trng;
use mbedtls_rs::sys::{
    hook::{
        backend::embassy::timer::EmbassyTimer,
        timer::hook_timer,
        wall_clock::{MbedtlsWallClock, hook_wall_clock},
    },
    tm,
};
use time::OffsetDateTime;

const NTP_EPOCH: u64 = 2_208_988_800;

static WALL_CLOCK: WallClock = WallClock(AtomicU32::new(0));
static TIMER: EmbassyTimer = EmbassyTimer;

struct WallClock(AtomicU32);

impl MbedtlsWallClock for WallClock {
    fn instant(&self) -> Option<tm> {
        let base = self.0.load(Ordering::Relaxed);
        if base == 0 {
            return None;
        }
        let epoch = u64::from(base) + Instant::now().as_secs();
        let now = OffsetDateTime::from_unix_timestamp(epoch.try_into().ok()?).ok()?;
        Some(tm {
            tm_sec: now.second().into(),
            tm_min: now.minute().into(),
            tm_hour: now.hour().into(),
            tm_mday: now.day().into(),
            tm_mon: i32::from(now.month() as u8) - 1,
            tm_year: now.year() - 1900,
            tm_wday: now.weekday().number_days_from_sunday().into(),
            tm_yday: i32::from(now.ordinal()) - 1,
            tm_isdst: 0,
        })
    }
}

pub fn initialise(epoch: u64) {
    use_authenticated_time(epoch);
    // Both hooks borrow static, thread-safe implementations for the entire run.
    unsafe {
        hook_timer(Some(&TIMER));
        hook_wall_clock(Some(&WALL_CLOCK));
    }
}

pub fn use_authenticated_time(epoch: u64) {
    if let Ok(base) = u32::try_from(epoch.saturating_sub(Instant::now().as_secs())) {
        WALL_CLOCK.0.fetch_max(base, Ordering::Relaxed);
    }
}

pub async fn sntp(stack: Stack<'_>, minimum: u64, rng: &Trng) -> Option<u64> {
    let ip = *stack
        .dns_query("time.cloudflare.com", DnsQueryType::A)
        .await
        .ok()?
        .first()?;
    let server = IpEndpoint::new(ip, 123);
    let mut rx_meta = [PacketMetadata::EMPTY; 1];
    let mut tx_meta = [PacketMetadata::EMPTY; 1];
    let mut rx = [0; 128];
    let mut tx = [0; 48];
    let mut socket = UdpSocket::new(stack, &mut rx_meta, &mut rx, &mut tx_meta, &mut tx);
    let port = 49152 + (rng.random() % 16384) as u16;
    socket.bind(port).ok()?;

    let mut request = [0; 48];
    request[0] = 0b0010_0011; // NTPv4 client with transmit timestamp echoed by the server.
    rng.read(&mut request[40..]);
    socket.send_to(&request, server).await.ok()?;

    let mut response = [0; 128];
    loop {
        let (n, sender) = socket.recv_from(&mut response).await.ok()?;
        if sender.endpoint != server || n < 48 || response[24..32] != request[40..48] {
            continue;
        }
        let flags = response[0];
        if flags >> 6 == 3
            || flags & 7 != 4
            || !(3..=4).contains(&((flags >> 3) & 7))
            || !(1..=15).contains(&response[1])
            || response[40..48] == [0; 8]
        {
            return None;
        }
        let seconds = u64::from(u32::from_be_bytes(response[40..44].try_into().ok()?));
        let era = if seconds < NTP_EPOCH { 1 << 32 } else { 0 };
        let epoch = era + seconds - NTP_EPOCH;
        return (minimum..=4_000_000_000).contains(&epoch).then_some(epoch);
    }
}
