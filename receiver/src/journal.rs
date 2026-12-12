use crate::delivery::{Key, State};
use sha2::{Digest, Sha256};

// Each slot occupies its own erase sector. Keep the previous generation intact
// until the new record has been erased, programmed and read back.
pub const SLOT_BYTES: usize = 92;
pub const SECTOR_BYTES: u32 = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Record {
    pub key: Key,
    pub state: State,
    pub generation: u32,
}

impl Record {
    pub fn encode(self) -> [u8; SLOT_BYTES] {
        let mut encoded = [0; SLOT_BYTES];
        encoded[..4].copy_from_slice(b"WPJ1");
        encoded[4..8].copy_from_slice(&self.generation.to_le_bytes());
        encoded[8] = self.state as u8;
        encoded[12..28].copy_from_slice(&self.key.id);
        encoded[28..60].copy_from_slice(&self.key.sha256);
        let digest = Sha256::digest(&encoded[..60]);
        encoded[60..].copy_from_slice(&digest);
        encoded
    }

    fn decode(encoded: &[u8; SLOT_BYTES]) -> Option<Self> {
        if &encoded[..4] != b"WPJ1" || Sha256::digest(&encoded[..60])[..] != encoded[60..] {
            return None;
        }
        Some(Self {
            key: Key {
                id: encoded[12..28].try_into().ok()?,
                sha256: encoded[28..60].try_into().ok()?,
            },
            state: State::from_byte(encoded[8])?,
            generation: u32::from_le_bytes(encoded[4..8].try_into().ok()?),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CorruptJournal;

pub fn recover(
    a: &[u8; SLOT_BYTES],
    b: &[u8; SLOT_BYTES],
) -> Result<Option<(usize, Record)>, CorruptJournal> {
    match (Record::decode(a), Record::decode(b)) {
        (None, None) if a.iter().chain(b).all(|&byte| byte == 0xff) => Ok(None),
        (None, None) => Err(CorruptJournal),
        (Some(record), None) => Ok(Some((0, record))),
        (None, Some(record)) => Ok(Some((1, record))),
        (Some(a), Some(b)) if a.generation.wrapping_add(1) == b.generation => Ok(Some((1, b))),
        (Some(a), Some(b)) if b.generation.wrapping_add(1) == a.generation => Ok(Some((0, a))),
        _ => Err(CorruptJournal),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(generation: u32, state: State) -> Record {
        Record {
            key: Key {
                id: [1; 16],
                sha256: [2; 32],
            },
            generation,
            state,
        }
    }

    #[test]
    fn reopens_attempting_and_terminal_records() {
        let received = record(0, State::Received);
        let attempting = record(1, State::Attempting);
        let sent = record(2, State::Sent);
        assert_eq!(
            recover(&received.encode(), &attempting.encode()),
            Ok(Some((1, attempting)))
        );
        assert_eq!(
            recover(&sent.encode(), &attempting.encode()),
            Ok(Some((0, sent)))
        );
    }

    #[test]
    fn interrupted_record_retains_previous_generation() {
        let attempting = record(1, State::Attempting);
        let completed = record(2, State::Sent).encode();
        for length in 0..SLOT_BYTES {
            let mut interrupted = [0xff; SLOT_BYTES];
            interrupted[..length].copy_from_slice(&completed[..length]);
            assert_eq!(
                recover(&interrupted, &attempting.encode()),
                Ok(Some((1, attempting)))
            );
        }
    }

    #[test]
    fn reboot_requires_reconciliation_until_the_policy_denial_is_durable() {
        use crate::delivery::ReportOutcome;

        let received = record(0, State::Received).encode();
        let attempting = record(1, State::Attempting).encode();
        let (_, pending) = recover(&received, &attempting).unwrap().unwrap();
        assert_eq!(pending.state.interrupted_attempt(), Some(State::Uncertain));
        assert_eq!(
            pending.state.after_print_error(true),
            Some(State::Uncertain)
        );

        for (code, decision) in [(409, b"deferred".as_slice()), (410, b"cancelled")] {
            let denial =
                ReportOutcome::from_status(State::Attempting, code, Some(decision)).unwrap();
            let denied = record(2, denial.journal_update().unwrap());
            let encoded = denied.encode();

            // A power cut while persisting the denial keeps the old pending attempt.
            let mut interrupted = [0xff; SLOT_BYTES];
            interrupted[..60].copy_from_slice(&encoded[..60]);
            assert_eq!(recover(&interrupted, &attempting), Ok(Some((1, pending))));

            let (_, restored) = recover(&encoded, &attempting).unwrap().unwrap();
            assert_eq!(restored, denied);
            assert_eq!(restored.state.interrupted_attempt(), None);
            assert_eq!(restored.state.after_print_error(true), None);
        }
    }

    #[test]
    fn refuses_ambiguous_journal() {
        assert_eq!(recover(&[0xff; SLOT_BYTES], &[0xff; SLOT_BYTES]), Ok(None));
        assert_eq!(
            recover(&[0xff; SLOT_BYTES], &[0; SLOT_BYTES]),
            Err(CorruptJournal)
        );
        assert_eq!(
            recover(
                &record(0, State::Received).encode(),
                &record(3, State::Sent).encode()
            ),
            Err(CorruptJournal)
        );
    }
}
