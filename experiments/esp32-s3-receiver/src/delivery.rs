use core::fmt;
use sha2::{Digest, Sha256};

pub const WIDTH: usize = 384;
pub const ROW_BYTES: usize = WIDTH / 8;
pub const MAX_ROWS: usize = 1600;
pub const MAX_BYTES: usize = ROW_BYTES * MAX_ROWS;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Key {
    pub id: [u8; 16],
    pub sha256: [u8; 32],
}

impl Key {
    pub fn parse(id: &[u8], sha256: &[u8]) -> Option<Self> {
        if id.len() != 36 || sha256.len() != 64 {
            return None;
        }
        let mut compact = [0u8; 32];
        let mut next = 0;
        for (index, &value) in id.iter().enumerate() {
            if matches!(index, 8 | 13 | 18 | 23) {
                if value != b'-' {
                    return None;
                }
            } else {
                compact[next] = value;
                next += 1;
            }
        }
        Some(Self {
            id: lower_hex(&compact)?,
            sha256: lower_hex(sha256)?,
        })
    }

    pub fn id(&self) -> impl fmt::Display + '_ {
        DeliveryId(&self.id)
    }

    pub fn digest(&self) -> impl fmt::Display + '_ {
        LowerHex(&self.sha256)
    }

    pub fn matches(&self, bytes: &[u8]) -> bool {
        Sha256::digest(bytes)[..] == self.sha256
    }
}

pub fn lower_hex<const N: usize>(encoded: &[u8]) -> Option<[u8; N]> {
    if encoded.len() != N * 2 {
        return None;
    }
    let nibble = |byte| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let mut decoded = [0; N];
    for (value, pair) in decoded.iter_mut().zip(encoded.chunks_exact(2)) {
        *value = nibble(pair[0])? << 4 | nibble(pair[1])?;
    }
    Some(decoded)
}

struct DeliveryId<'a>(&'a [u8; 16]);

impl fmt::Display for DeliveryId<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, value) in self.0.iter().enumerate() {
            if matches!(index, 4 | 6 | 8 | 10) {
                f.write_str("-")?;
            }
            write!(f, "{value:02x}")?;
        }
        Ok(())
    }
}

struct LowerHex<'a>(&'a [u8]);

impl fmt::Display for LowerHex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for value in self.0 {
            write!(f, "{value:02x}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum State {
    Received = 1,
    Attempting,
    Sent,
    Failed,
    Uncertain,
    Expired,
}

impl State {
    pub fn from_byte(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Received),
            2 => Some(Self::Attempting),
            3 => Some(Self::Sent),
            4 => Some(Self::Failed),
            5 => Some(Self::Uncertain),
            6 => Some(Self::Expired),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Received => "received",
            Self::Attempting => "attempting",
            Self::Sent => "sent",
            Self::Failed => "failed",
            Self::Uncertain => "uncertain",
            Self::Expired => "expired",
        }
    }

    pub fn terminal(self) -> bool {
        matches!(
            self,
            Self::Sent | Self::Failed | Self::Uncertain | Self::Expired
        )
    }
}
