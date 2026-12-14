use std::{env, fs, io::ErrorKind, path::Path};

fn main() {
    const KEY_FILE: &str = "firmware-public-key.hex";
    const KEY_ENV: &str = "WARMPOST_FIRMWARE_PUBLIC_KEY";
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={KEY_FILE}");
    println!("cargo:rerun-if-env-changed={KEY_ENV}");
    let key = env::var(KEY_ENV)
        .ok()
        .or_else(|| match fs::read_to_string(Path::new(KEY_FILE)) {
            Ok(key) => Some(key),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => panic!("could not read {KEY_FILE}: {error}"),
        });
    if let Some(key) = key {
        let key = key.trim();
        assert!(
            key.len() == 64
                && key
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
            "{KEY_ENV} or {KEY_FILE} must contain 64 lowercase hexadecimal characters"
        );
        println!("cargo:rustc-env={KEY_ENV}={key}");
    }
}
