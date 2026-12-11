//! Host-side USB setup for the ESP32-S3 receiver.

#[cfg(not(unix))]
compile_error!("warmpost-provision requires a Unix serial device");

use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::fd::AsRawFd,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const DEADLINE: Duration = Duration::from_secs(90);
const RETRY: Duration = Duration::from_millis(200);
const PACE: Duration = Duration::from_millis(20);

struct Port {
    file: File,
    original: libc::termios,
}

impl Port {
    fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(path)?;
        let fd = file.as_raw_fd();
        let mut original = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut original) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut raw = original;
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { file, original })
    }

    fn readable(&self) -> io::Result<bool> {
        let mut descriptor = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let result = unsafe { libc::poll(&mut descriptor, 1, 300) };
        if result < 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok(false)
            } else {
                Err(error)
            };
        }
        if descriptor.revents & libc::POLLIN != 0 {
            return Ok(true);
        }
        if descriptor.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(io::Error::from_raw_os_error(libc::ENXIO));
        }
        Ok(false)
    }

    fn write_all(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            match self.file.write(bytes) {
                Ok(0) => return Err(io::Error::from_raw_os_error(libc::ENXIO)),
                Ok(n) => bytes = &bytes[n..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(PACE),
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn write_config(&mut self, bytes: &[u8]) -> io::Result<()> {
        for chunk in bytes.chunks(16) {
            self.write_all(chunk)?;
            thread::sleep(PACE);
        }
        self.write_all(b"\n")
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        // A hardware reset can remove the device before its settings are restored.
        unsafe { libc::tcsetattr(self.file.as_raw_fd(), libc::TCSANOW, &self.original) };
    }
}

fn config_bytes(path: &Path, now: u64) -> io::Result<Vec<u8>> {
    let source = fs::read(path)?;
    let mut value: serde_json::Value = serde_json::from_slice(&source)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let fields = value.as_object_mut().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "configuration must be a JSON object",
        )
    })?;
    fields
        .entry("earliest_unix_time")
        .or_insert_with(|| serde_json::Value::from(now.saturating_sub(60)));
    let bytes = serde_json::to_vec(&value)?;
    if bytes.len() > 2048 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "provisioning data exceeds the receiver's setup limit",
        ));
    }
    Ok(bytes)
}

fn retryable_open(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ENOENT | libc::ENXIO | libc::EBUSY)
    )
}

fn disconnected(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ENXIO | libc::EIO | libc::ENODEV)
    )
}

fn setup(path: &Path, config: Option<&[u8]>) -> io::Result<()> {
    println!("Listening for the receiver. Tap RST if it has already booted.");
    let command: &[u8] = if config.is_some() {
        b"provision\n"
    } else {
        b"scan\n"
    };
    let deadline = Instant::now() + DEADLINE;
    while Instant::now() < deadline {
        let mut port = match Port::open(path) {
            Ok(port) => port,
            Err(error) if retryable_open(&error) => {
                thread::sleep(RETRY);
                continue;
            }
            Err(error) => return Err(error),
        };
        println!("USB serial connected");
        let opened_at = Instant::now();
        let mut command_sent = false;
        let mut pending = Vec::new();
        let session = (|| -> io::Result<bool> {
            while Instant::now() < deadline {
                if !port.readable()? {
                    if !command_sent && opened_at.elapsed() > Duration::from_secs(1) {
                        port.write_all(command)?;
                        command_sent = true;
                    }
                    continue;
                }
                let mut buffer = [0; 4096];
                let count = match port.file.read(&mut buffer) {
                    Ok(0) => return Err(io::Error::from_raw_os_error(libc::ENXIO)),
                    Ok(count) => count,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(error) => return Err(error),
                };
                pending.extend_from_slice(&buffer[..count]);
                if pending.len() > 8192 && !pending.contains(&b'\n') {
                    pending.clear();
                }
                while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                    let mut line: Vec<u8> = pending.drain(..=end).collect();
                    line.pop();
                    if line.last() == Some(&b'\r') {
                        line.pop();
                    }
                    if (line.starts_with(b"SCAN:") || line.starts_with(b"BLE ")) && config.is_none()
                    {
                        println!("{}", String::from_utf8_lossy(&line));
                    } else if line.starts_with(b"BOOT:") || line.starts_with(b"SETUP:") {
                        println!("{}", String::from_utf8_lossy(&line));
                    }
                    if (line.starts_with(b"BOOT:") || line.starts_with(b"SETUP:")) && !command_sent
                    {
                        port.write_all(command)?;
                        command_sent = true;
                    } else if line.starts_with(b"PROVISION: send ") {
                        if let Some(config) = config {
                            port.write_config(config)?;
                        }
                    } else if line == b"PROVISION: saved" {
                        println!("PROVISION: saved");
                        return Ok(true);
                    } else if line.starts_with(b"SCAN: complete") && config.is_none() {
                        return Ok(true);
                    } else if line.starts_with(b"PROVISION: invalid") {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "receiver rejected the configuration; check its values and flash",
                        ));
                    }
                }
            }
            Ok(false)
        })();
        match session {
            Ok(true) => return Ok(()),
            Ok(false) => break,
            Err(error) if disconnected(&error) => {
                println!("USB reset; waiting for serial to return");
                thread::sleep(RETRY);
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "no setup completion; check the USB port and tap RST",
    ))
}

fn main() -> io::Result<()> {
    let mut arguments = env::args_os().skip(1);
    let usage = "usage: warmpost-provision PORT (--scan | --config FILE)";
    let port = PathBuf::from(
        arguments
            .next()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, usage))?,
    );
    let action = arguments
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, usage))?;
    let config_path = if action == "--scan" {
        None
    } else if action == "--config" {
        Some(PathBuf::from(arguments.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, usage)
        })?))
    } else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, usage));
    };
    if arguments.next().is_some() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, usage));
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    let config = config_path
        .as_deref()
        .map(|path| config_bytes(path, now))
        .transpose()?;
    setup(&port, config.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    fn paired_port() -> (File, File, PathBuf) {
        let (mut master, mut slave) = (0, 0);
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            },
            0
        );
        let mut name = [0_i8; 256];
        assert_eq!(
            unsafe { libc::ttyname_r(slave, name.as_mut_ptr(), name.len()) },
            0
        );
        let mut raw = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::tcgetattr(slave, &mut raw) }, 0);
        unsafe { libc::cfmakeraw(&mut raw) };
        assert_eq!(unsafe { libc::tcsetattr(slave, libc::TCSANOW, &raw) }, 0);
        let name = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) };
        let path = PathBuf::from(name.to_str().unwrap());
        (
            unsafe { File::from_raw_fd(master) },
            unsafe { File::from_raw_fd(slave) },
            path,
        )
    }

    #[test]
    fn scan_sends_command_and_waits_for_completion() {
        let (mut master, slave, path) = paired_port();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let receiver = thread::spawn(move || {
            let mut command = [0; 5];
            master
                .write_all(b"SETUP: send scan or provision\n")
                .unwrap();
            master.read_exact(&mut command).unwrap();
            assert_eq!(&command, b"scan\n");
            master
                .write_all(b"SCAN: complete; reset to provision\n")
                .unwrap();
            done_rx.recv().unwrap();
        });
        setup(&path, None).unwrap();
        done_tx.send(()).unwrap();
        receiver.join().unwrap();
        drop(slave);
    }

    #[test]
    fn provisioning_sends_one_json_line_after_receiver_request() {
        let (mut master, slave, path) = paired_port();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let receiver = thread::spawn(move || {
            master
                .write_all(b"SETUP: send scan or provision\n")
                .unwrap();
            let mut command = [0; 10];
            master.read_exact(&mut command).unwrap();
            assert_eq!(&command, b"provision\n");
            master
                .write_all(b"PROVISION: send one JSON line\n")
                .unwrap();
            let mut received = Vec::new();
            loop {
                let mut byte = [0];
                master.read_exact(&mut byte).unwrap();
                if byte[0] == b'\n' {
                    break;
                }
                received.push(byte[0]);
            }
            assert_eq!(&received, br#"{"token":"private"}"#);
            master.write_all(b"PROVISION: saved\n").unwrap();
            done_rx.recv().unwrap();
        });
        setup(&path, Some(br#"{"token":"private"}"#)).unwrap();
        done_tx.send(()).unwrap();
        receiver.join().unwrap();
        drop(slave);
    }

    #[test]
    fn config_sets_date_floor_and_keeps_existing_value() {
        let path = env::temp_dir().join(format!("warmpost-provision-{}", std::process::id()));
        fs::write(&path, br#"{"host":"example.org"}"#).unwrap();
        let result = config_bytes(&path, 1_800_000_000).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(value["earliest_unix_time"], 1_799_999_940);
        fs::write(&path, br#"{"earliest_unix_time":1750000000}"#).unwrap();
        let result = config_bytes(&path, 1_800_000_000).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(value["earliest_unix_time"], 1_750_000_000);
        fs::remove_file(path).unwrap();
    }
}
