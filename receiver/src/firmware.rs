use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, VerifyingKey};
use heapless::String;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::delivery::lower_hex;

pub const SLOT_BYTES: u32 = 0x18_0000;
pub const SECTOR_BYTES: u32 = 0x1000;
pub const ENVELOPE_BYTES: usize = 1024;
pub const VERSION_BYTES: usize = 31;
pub const IMAGE_PREFIX: &str = "/api/device/firmware/images/";

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub build: String<40>,
    pub kind: String<7>,
    pub schema: u32,
    pub sequence: u32,
    pub sha256: String<64>,
    pub size: u32,
    pub target: String<7>,
    pub url: String<96>,
    pub version: String<VERSION_BYTES>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<'a> {
    manifest: &'a str,
    signature: &'a str,
}

impl Manifest {
    pub fn verify(body: &[u8], key: &[u8; 32]) -> Option<Self> {
        if body.len() > ENVELOPE_BYTES {
            return None;
        }
        let (envelope, used) = serde_json_core::from_slice::<Envelope<'_>>(body).ok()?;
        if used != body.len() {
            return None;
        }
        let signature = Signature::from_bytes(&lower_hex(envelope.signature.as_bytes())?);
        let mut decoded = [0; 512];
        let len = URL_SAFE_NO_PAD
            .decode_slice(envelope.manifest.as_bytes(), &mut decoded)
            .ok()?;
        let signed = &decoded[..len];
        VerifyingKey::from_bytes(key)
            .ok()?
            .verify_strict(signed, &signature)
            .ok()?;
        let (manifest, used) = serde_json_core::from_slice::<Self>(signed).ok()?;
        if used != len
            || manifest.schema != 1
            || manifest.target != "esp32s3"
            || manifest.kind != "esp-app"
            || manifest.sequence == 0
            || !(304..=SLOT_BYTES).contains(&manifest.size)
            || !valid_version(&manifest.version)
            || lower_hex::<20>(manifest.build.as_bytes()).is_none()
            || lower_hex::<32>(manifest.sha256.as_bytes()).is_none()
            || manifest.url.strip_prefix(IMAGE_PREFIX) != Some(manifest.sha256.as_str())
        {
            return None;
        }
        Some(manifest)
    }
}

pub const fn valid_version(version: &str) -> bool {
    let bytes = version.as_bytes();
    if bytes.is_empty() || bytes.len() > VERSION_BYTES {
        return false;
    }
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if !byte.is_ascii_alphanumeric() && !matches!(byte, b'.' | b'_' | b'+' | b'-') {
            return false;
        }
        index += 1;
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub const fn offset(self) -> u32 {
        match self {
            Self::A => 0x1_0000,
            Self::B => 0x19_0000,
        }
    }

    pub const fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }

    pub fn sector_address(self, position: u32, len: usize) -> Option<u32> {
        (position < SLOT_BYTES
            && position.is_multiple_of(SECTOR_BYTES)
            && len > 0
            && len <= SECTOR_BYTES as usize
            && len.is_multiple_of(4))
        .then_some(self.offset() + position.min(SLOT_BYTES))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Phase {
    Downloading = 1,
    Armed,
    Succeeded,
    FailedTrial,
    Interrupted,
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub generation: u32,
    pub watermark: u32,
    pub sequence: u32,
    pub version: String<VERSION_BYTES>,
    pub slot: Slot,
    pub phase: Phase,
}

pub const ATTEMPT_BYTES: usize = 84;

impl Attempt {
    pub fn suppresses(&self, sequence: u32) -> bool {
        sequence <= self.watermark || (sequence == self.sequence && self.phase == Phase::Rejected)
    }

    pub fn settle_armed(
        &mut self,
        running: Slot,
        confirmed: bool,
        selected_for_boot: bool,
    ) -> bool {
        if self.phase != Phase::Armed {
            return false;
        }
        self.phase = if running == self.slot && confirmed {
            Phase::Succeeded
        } else if selected_for_boot {
            Phase::FailedTrial
        } else {
            Phase::Interrupted
        };
        true
    }

    pub fn encode(&self) -> [u8; ATTEMPT_BYTES] {
        let mut bytes = [0; ATTEMPT_BYTES];
        bytes[..4].copy_from_slice(b"WPO1");
        bytes[4..8].copy_from_slice(&self.generation.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.watermark.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.sequence.to_le_bytes());
        bytes[16] = self.phase as u8;
        bytes[17] = self.slot as u8;
        bytes[18..18 + self.version.len()].copy_from_slice(self.version.as_bytes());
        let checksum = Sha256::digest(&bytes[..ATTEMPT_BYTES - 32]);
        bytes[ATTEMPT_BYTES - 32..].copy_from_slice(&checksum);
        bytes
    }

    fn decode(bytes: &[u8; ATTEMPT_BYTES]) -> Option<Self> {
        if &bytes[..4] != b"WPO1"
            || Sha256::digest(&bytes[..ATTEMPT_BYTES - 32])[..] != bytes[ATTEMPT_BYTES - 32..]
        {
            return None;
        }
        let phase = match bytes[16] {
            1 => Phase::Downloading,
            2 => Phase::Armed,
            3 => Phase::Succeeded,
            4 => Phase::FailedTrial,
            5 => Phase::Interrupted,
            6 => Phase::Rejected,
            _ => return None,
        };
        let slot = match bytes[17] {
            0 => Slot::A,
            1 => Slot::B,
            _ => return None,
        };
        let len = bytes[18..49]
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(VERSION_BYTES);
        let version = core::str::from_utf8(&bytes[18..18 + len]).ok()?;
        let sequence = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
        let watermark = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
        if sequence == 0 {
            if phase != Phase::Rejected || !version.is_empty() {
                return None;
            }
        } else if !valid_version(version) {
            return None;
        }
        if matches!(phase, Phase::Armed | Phase::Succeeded | Phase::FailedTrial)
            && watermark != sequence
        {
            return None;
        }
        Some(Self {
            generation: u32::from_le_bytes(bytes[4..8].try_into().ok()?),
            watermark,
            sequence,
            version: String::try_from(version).ok()?,
            slot,
            phase,
        })
    }

    pub fn recover(
        a: &[u8; ATTEMPT_BYTES],
        b: &[u8; ATTEMPT_BYTES],
    ) -> Result<Option<(usize, Self)>, &'static str> {
        match (Self::decode(a), Self::decode(b)) {
            (Some(a), Some(b))
                if b.generation == a.generation.wrapping_add(1) && b.watermark >= a.watermark =>
            {
                Ok(Some((1, b)))
            }
            (Some(a), Some(b))
                if a.generation == b.generation.wrapping_add(1) && a.watermark >= b.watermark =>
            {
                Ok(Some((0, a)))
            }
            (Some(_), Some(_)) => Err("inconsistent OTA metadata"),
            (Some(record), None) => Ok(Some((0, record))),
            (None, Some(record)) => Ok(Some((1, record))),
            (None, None)
                if a.iter().all(|&byte| byte == 0xff) || b.iter().all(|&byte| byte == 0xff) =>
            {
                Ok(None)
            }
            (None, None) => Err("corrupt OTA metadata"),
        }
    }
}

/// Verify the application-only ESP32-S3 image from flash, including its
/// segment framing, application descriptor, legacy checksum and appended hash.
pub fn verify_image(manifest: &Manifest, mut read: impl FnMut(u32, &mut [u8]) -> bool) -> bool {
    fn verify(manifest: &Manifest, read: &mut impl FnMut(u32, &mut [u8]) -> bool) -> Option<()> {
        let mut header = [0; 24];
        if !read(0, &mut header)
            || header[0] != 0xe9
            || !(1..=16).contains(&header[1])
            || header[12..14] != [9, 0]
            || header[23] != 1
        {
            return None;
        }
        let payload_end = manifest.size.checked_sub(32)?;
        let mut image_hash = Sha256::new();
        image_hash.update(header);
        let mut checksum = 0xef;
        let mut offset = 24u32;
        let mut data = [0; 1024];
        for index in 0..header[1] {
            let mut segment = [0; 8];
            if offset.checked_add(8)? > payload_end || !read(offset, &mut segment) {
                return None;
            }
            let len = u32::from_le_bytes(segment[4..].try_into().ok()?);
            let end = offset.checked_add(8)?.checked_add(len)?;
            if len % 4 != 0 || end >= payload_end || (index == 0 && len < 256) {
                return None;
            }
            image_hash.update(segment);
            offset += 8;
            let mut first_chunk = true;
            while offset < end {
                let n = (end - offset).min(data.len() as u32) as usize;
                let bytes = &mut data[..n];
                if !read(offset, bytes) {
                    return None;
                }
                if index == 0 && first_chunk {
                    let version = &bytes[16..48];
                    let end = version.iter().position(|&byte| byte == 0)?;
                    if bytes[..4] != 0xabcd5432u32.to_le_bytes()
                        || &version[..end] != manifest.version.as_bytes()
                    {
                        return None;
                    }
                }
                image_hash.update(&*bytes);
                checksum = bytes.iter().fold(checksum, |sum, byte| sum ^ byte);
                offset += n as u32;
                first_chunk = false;
            }
        }
        let padding_len = (16 - offset % 16) as usize;
        let padding = &mut data[..padding_len];
        if offset + padding_len as u32 != payload_end
            || !read(offset, padding)
            || padding[padding_len - 1] != checksum
            || padding[..padding_len - 1].iter().any(|&byte| byte != 0)
        {
            return None;
        }
        image_hash.update(padding);
        let mut internal_hash = [0; 32];
        if !read(payload_end, &mut internal_hash)
            || image_hash.clone().finalize()[..] != internal_hash
        {
            return None;
        }
        image_hash.update(internal_hash);
        (image_hash.finalize()[..] == lower_hex::<32>(manifest.sha256.as_bytes())?).then_some(())
    }
    verify(manifest, &mut read).is_some()
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use std::{format, string::String as StdString, vec, vec::Vec};

    const KEY: [u8; 32] =
        lower_hex::<32>(b"d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
            .unwrap();
    const FIXTURE: &[u8] = include_bytes!("../tests/fixtures/firmware-envelope.json");
    // RFC 8032 test vector 1. This seed is published for tests.
    const TEST_SEED: [u8; 32] =
        lower_hex::<32>(b"9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
            .unwrap();

    fn hex(data: &[u8]) -> StdString {
        data.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn manifest() -> Manifest {
        Manifest::verify(FIXTURE, &KEY).unwrap()
    }

    fn envelope_for(contents: &[u8]) -> StdString {
        let signature = SigningKey::from_bytes(&TEST_SEED).sign(contents);
        let mut encoded = [0; 768];
        let len = URL_SAFE_NO_PAD
            .encode_slice(contents, &mut encoded)
            .unwrap();
        let payload = core::str::from_utf8(&encoded[..len]).unwrap();
        format!(
            r#"{{"manifest":"{payload}","signature":"{}"}}"#,
            hex(&signature.to_bytes())
        )
    }

    #[test]
    fn manifest_verifies_the_shared_vector_and_rejects_altered_envelopes() {
        let manifest = manifest();
        assert_eq!(manifest.sequence, 42);
        assert_eq!(manifest.size, 512);
        assert_eq!(manifest.version, "0.4.2");
        assert_eq!(manifest.sha256.as_str(), hex(&Sha256::digest([0x35; 512])));

        let mut wrong_key = KEY;
        wrong_key[0] ^= 0x01;
        assert!(Manifest::verify(FIXTURE, &wrong_key).is_none());
        for cut in [0, FIXTURE.len() - 1] {
            assert!(Manifest::verify(&FIXTURE[..cut], &KEY).is_none());
        }
        let mut altered = FIXTURE.to_vec();
        let signature = altered.len() - 3;
        altered[signature] = if altered[signature] == b'0' {
            b'1'
        } else {
            b'0'
        };
        assert!(Manifest::verify(&altered, &KEY).is_none());

        let (envelope, _) = serde_json_core::from_slice::<Envelope<'_>>(FIXTURE).unwrap();
        let mut decoded = [0; 512];
        let len = URL_SAFE_NO_PAD
            .decode_slice(envelope.manifest, &mut decoded)
            .unwrap();
        let signed = core::str::from_utf8(&decoded[..len]).unwrap();
        for (old, new) in [
            ("\"target\":\"esp32s3\"", "\"target\":\"esp32c3\""),
            ("\"kind\":\"esp-app\"", "\"kind\":\"bootloader\""),
            ("\"schema\":1", "\"schema\":2"),
            ("\"size\":512", "\"size\":1572865"),
            ("\"sequence\":42", "\"sequence\":0"),
            ("\"sequence\":42", "\"sequence\":42,\"sequence\":43"),
            (IMAGE_PREFIX, "/different-origin/"),
            ("0.4.2", "invalid version"),
        ] {
            let invalid = signed.replace(old, new);
            assert!(
                Manifest::verify(envelope_for(invalid.as_bytes()).as_bytes(), &KEY).is_none(),
                "{new}"
            );
        }
    }

    fn app_image() -> Vec<u8> {
        let mut image = vec![0; 24 + 8 + 256 + 16];
        image[0] = 0xe9;
        image[1] = 1;
        image[12] = 9;
        image[23] = 1;
        image[24..28].copy_from_slice(&0x3c00_0020u32.to_le_bytes());
        image[28..32].copy_from_slice(&256u32.to_le_bytes());
        image[32..36].copy_from_slice(&0xabcd_5432u32.to_le_bytes());
        image[48..53].copy_from_slice(b"0.4.2");
        let checksum = image[32..288].iter().fold(0xef, |sum, byte| sum ^ byte);
        image[303] = checksum;
        let digest = Sha256::digest(&image);
        image.extend_from_slice(&digest);
        image
    }

    fn validate(image: &[u8], manifest: &Manifest) -> bool {
        verify_image(manifest, |start, destination| {
            let start = start as usize;
            let Some(bytes) = image.get(start..start + destination.len()) else {
                return false;
            };
            destination.copy_from_slice(bytes);
            true
        })
    }

    #[test]
    fn validates_application_image_size_format_and_digest() {
        let mut manifest = manifest();
        let mut image = app_image();
        manifest.size = image.len() as u32;
        manifest.sha256 = String::try_from(hex(&Sha256::digest(&image)).as_str()).unwrap();
        assert!(validate(&image, &manifest));
        assert!(!validate(&image[..image.len() - 1], &manifest));

        for offset in [0, 12, 28, 32, 48, 302, 303, 304] {
            image[offset] ^= 1;
            // A release signed over the altered bytes still has to pass
            // the Espressif format and matching app-version checks.
            manifest.sha256 = String::try_from(hex(&Sha256::digest(&image)).as_str()).unwrap();
            assert!(!validate(&image, &manifest), "changed byte {offset}");
            image[offset] ^= 1;
        }
        let bytes = image.len();
        assert!(!validate(&image, &manifest), "full image digest differs");
        manifest.sha256 = String::try_from(hex(&Sha256::digest(&image)).as_str()).unwrap();
        manifest.size -= 4;
        assert!(!validate(&image[..bytes], &manifest), "wrong signed length");
    }

    #[test]
    fn interrupted_metadata_updates_keep_the_previous_watermark() {
        let committed = Attempt {
            generation: u32::MAX,
            watermark: 42,
            sequence: 42,
            version: String::try_from("1234567890123456789012345678901").unwrap(),
            slot: Slot::B,
            phase: Phase::Armed,
        };
        let confirmed = Attempt {
            generation: 0,
            phase: Phase::Succeeded,
            ..committed.clone()
        };
        let a = committed.encode();
        let b = confirmed.encode();
        assert_eq!(Attempt::recover(&a, &b), Ok(Some((1, confirmed))));
        for n in 0..ATTEMPT_BYTES {
            let mut torn = [0xff; ATTEMPT_BYTES];
            torn[..n].copy_from_slice(&b[..n]);
            assert_eq!(
                Attempt::recover(&a, &torn),
                Ok(Some((0, committed.clone()))),
                "partial write size {n}"
            );
        }
        let older_watermark = Attempt {
            generation: 0,
            watermark: 41,
            sequence: 41,
            ..committed.clone()
        };
        assert!(Attempt::recover(&a, &older_watermark.encode()).is_err());
        let interrupted = Attempt {
            generation: 0,
            watermark: 42,
            sequence: 43,
            phase: Phase::Downloading,
            ..committed.clone()
        };
        assert_eq!(
            Attempt::recover(&a, &interrupted.encode()),
            Ok(Some((1, interrupted)))
        );
        assert!(Attempt::recover(&[0; ATTEMPT_BYTES], &[0; ATTEMPT_BYTES]).is_err());
    }

    #[test]
    fn trial_confirmation_and_rollback_both_suppress_the_committed_publication() {
        let mut trial = Attempt {
            generation: 0,
            watermark: 42,
            sequence: 42,
            version: String::try_from("0.4.2").unwrap(),
            slot: Slot::B,
            phase: Phase::Armed,
        };
        for (running, confirmed, selected, outcome) in [
            (Slot::A, false, true, Phase::FailedTrial),
            (Slot::A, false, false, Phase::Interrupted),
            (Slot::B, true, true, Phase::Succeeded),
        ] {
            let mut observed = trial.clone();
            assert!(observed.settle_armed(running, confirmed, selected));
            assert_eq!(observed.phase, outcome);
            assert!(!observed.settle_armed(running, confirmed, selected));
            assert!(observed.suppresses(41));
            assert!(observed.suppresses(42));
            assert!(!observed.suppresses(43));
        }
        trial.watermark = 41;
        trial.phase = Phase::Downloading;
        assert!(!trial.suppresses(42), "interrupted downloads may retry");
        trial.phase = Phase::Rejected;
        assert!(trial.suppresses(42));
        assert!(!trial.suppresses(43));
    }

    #[test]
    fn flash_sector_addresses_cannot_leave_the_selected_slot() {
        for slot in [Slot::A, Slot::B] {
            assert_eq!(slot.sector_address(0, 4), Some(slot.offset()));
            assert_eq!(
                slot.sector_address(SLOT_BYTES - SECTOR_BYTES, SECTOR_BYTES as usize),
                Some(slot.offset() + SLOT_BYTES - SECTOR_BYTES)
            );
            for (offset, size) in [
                (1, 4),
                (0, 3),
                (0, 0),
                (0, 4097),
                (SLOT_BYTES, 4),
                (u32::MAX, 4),
            ] {
                assert!(slot.sector_address(offset, size).is_none());
            }
        }
    }
}
