//! Measured Crafts & Co 4777 (Lujiang) print stream.
//!
//! The command sequence and feedback framing are based on thermal-lab's
//! `craftsco-4777-lj20c-v3.1.10` profile. Fault bit meanings remain unverified.

use crate::delivery::{MAX_ROWS, ROW_BYTES};

pub const MODEL_QUERY: &[u8] = &[0x10, 0xff, 0x20, 0xf0];
pub const FIRMWARE_QUERY: &[u8] = &[0x10, 0xff, 0x20, 0xf1];
pub const STATUS_QUERY: &[u8] = &[0x10, 0xff, 0x40];
pub const INIT: &[u8] = &[0x10, 0xff, 0xf1, 0x03];
pub const INIT_PAYLOAD: &[u8] = &[0; 12];
pub const FEED_PREFIX: &[u8] = &[0x1b, 0x4a, 0x50];
pub const UNKNOWN_END_MARKER: &[u8] = &[0x1b, 0xbb, 0xbb];
pub const ENDING_COMMAND: &[u8] = &[0x10, 0xff, 0xf1, 0x45];

/// Match only the measured unit's identity. The reference sender strips
/// padding at either end of text replies, never within the identifier.
pub fn supported(model: &[u8], firmware: &[u8]) -> bool {
    fn text(bytes: &[u8]) -> &str {
        core::str::from_utf8(bytes)
            .unwrap_or_default()
            .trim_matches(['\0', '\r', '\n', ' '])
    }
    text(model) == "D1_LJ20C_KS" && text(firmware) == "V3.1.10"
}

/// A status query has a one-byte reply. Do not apply text trimming here.
pub fn idle(status: &[u8]) -> bool {
    status == [0]
}

const TAIL: [u8; ROW_BYTES] = [0; ROW_BYTES];

/// Streams the GS v 0 raster and required blank tail row without copying the
/// caller's buffer. Control commands stay in separate BLE phases.
pub struct PrintStream<'a> {
    pixels: &'a [u8],
    cursor: usize,
}

impl<'a> PrintStream<'a> {
    /// `pixels` is packed Warmpost raster data. A blank row is appended for
    /// the 4777's measured final-row behaviour.
    pub fn new(pixels: &'a [u8]) -> Self {
        assert!(!pixels.is_empty());
        assert!(pixels.len().is_multiple_of(ROW_BYTES));
        assert!(pixels.len() / ROW_BYTES <= MAX_ROWS);
        Self { pixels, cursor: 0 }
    }

    fn byte_at(&self, index: usize) -> Option<u8> {
        let rows = self.pixels.len() / ROW_BYTES + 1;
        let raster_len = rows * ROW_BYTES;
        let header = [
            0x1d,
            0x76,
            0x30,
            0,
            ROW_BYTES as u8,
            0,
            rows as u8,
            (rows >> 8) as u8,
        ];
        if index < header.len() {
            return Some(header[index]);
        }
        let index = index - header.len();
        if index < raster_len {
            return Some(if index < self.pixels.len() {
                self.pixels[index]
            } else {
                TAIL[index - self.pixels.len()]
            });
        }
        None
    }

    /// Fill `buffer` with the next contiguous portion of the command stream.
    pub fn next_chunk(&mut self, buffer: &mut [u8]) -> usize {
        let total = 8 + self.pixels.len() + ROW_BYTES;
        let count = buffer.len().min(total.saturating_sub(self.cursor));
        for (offset, byte) in buffer[..count].iter_mut().enumerate() {
            *byte = self
                .byte_at(self.cursor + offset)
                .expect("stream length is consistent");
        }
        self.cursor += count;
        count
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidReply;

/// Decoder for FF01 acknowledgements and fault messages. FF03 is a separate
/// opaque channel and must not be passed here.
#[derive(Default)]
pub struct Feedback {
    pending: Option<u8>,
    total: usize,
    pub ack: bool,
    pub fault: Option<u8>,
}

impl Feedback {
    pub const fn new() -> Self {
        Self {
            pending: None,
            total: 0,
            ack: false,
            fault: None,
        }
    }

    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn accept(&mut self, bytes: &[u8]) -> Result<(), InvalidReply> {
        self.total = self.total.saturating_add(bytes.len());
        if self.total > 65_536 {
            return Err(InvalidReply);
        }
        let mut i = 0;
        while i < bytes.len() {
            if let Some(first) = self.pending.take() {
                let second = bytes[i];
                if first == b'O' && second == b'K' {
                    self.ack = true;
                } else if first == 0xff && second <= 0x0f {
                    if second != 0 && self.fault.is_none() {
                        self.fault = Some(second);
                    }
                } else {
                    return Err(InvalidReply);
                }
                i += 1;
                continue;
            }
            match bytes[i] {
                b'O' | 0xff => self.pending = Some(bytes[i]),
                0xaa => self.ack = true,
                _ => return Err(InvalidReply),
            }
            i += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(pixels: &[u8], chunk_size: usize) -> [u8; 8 + 2 * ROW_BYTES] {
        let mut stream = PrintStream::new(pixels);
        let mut out = [0; 8 + 2 * ROW_BYTES];
        let mut offset = 0;
        let mut chunk = [0; 245];
        while offset < out.len() {
            let size = chunk_size.min(chunk.len());
            let n = stream.next_chunk(&mut chunk[..size]);
            if n == 0 {
                break;
            }
            out[offset..offset + n].copy_from_slice(&chunk[..n]);
            offset += n;
        }
        assert_eq!(offset, out.len());
        out
    }

    #[test]
    fn preflight_requires_exact_profile_and_single_idle_byte() {
        assert!(supported(b"D1_LJ20C_KS\0", b"V3.1.10\r\n"));
        assert!(!supported(b"D1_LJ20C", b"V3.1.10"));
        assert!(!supported(b"D1_LJ20C_KS", b"V3.1.11"));
        assert!(!supported(b"D1_LJ20C_KS", b"V3.1.10\xff\x04"));
        assert!(idle(&[0]));
        assert!(!idle(&[]));
        assert!(!idle(&[0, 0]));
        assert!(!idle(&[4]));
        assert!(!idle(b"OK"));
    }

    #[test]
    fn stream_matches_thermal_lab_raster_and_adds_one_blank_row() {
        let pixels = [0x81; ROW_BYTES];
        let bytes = collect(&pixels, 245);
        assert_eq!(&bytes[..8], &[0x1d, 0x76, 0x30, 0, 48, 0, 2, 0]);
        assert_eq!(&bytes[8..8 + ROW_BYTES], &pixels);
        assert_eq!(&bytes[8 + ROW_BYTES..8 + ROW_BYTES * 2], &[0; ROW_BYTES]);
        assert_eq!(FEED_PREFIX, &[0x1b, 0x4a, 80]);
        assert_eq!(UNKNOWN_END_MARKER, &[0x1b, 0xbb, 0xbb]);
        assert_eq!(ENDING_COMMAND, &[0x10, 0xff, 0xf1, 0x45]);
        assert_eq!(collect(&pixels, 1), bytes);
    }

    #[test]
    fn feedback_accepts_split_and_coalesced_ack_and_fault_messages() {
        let mut feedback = Feedback::new();
        feedback.accept(b"O").unwrap();
        assert!(feedback.pending());
        feedback.accept(b"K\xaa\xff\x04").unwrap();
        assert!(feedback.ack);
        assert_eq!(feedback.fault, Some(4));
        assert!(!feedback.pending());
    }

    #[test]
    fn feedback_rejects_unknown_messages_and_keeps_fault_latched() {
        let mut feedback = Feedback::new();
        assert_eq!(feedback.accept(b"x"), Err(InvalidReply));
        let mut feedback = Feedback::new();
        feedback.accept(&[0xff, 1]).unwrap();
        assert_eq!(feedback.fault, Some(1));
        feedback.accept(b"OK").unwrap();
        assert_eq!(feedback.fault, Some(1));
    }

    #[test]
    fn ff00_is_normal_feedback_not_an_acknowledgement() {
        let mut feedback = Feedback::new();
        feedback.accept(&[0xff, 0]).unwrap();
        assert!(!feedback.ack);
        assert_eq!(feedback.fault, None);
    }

    #[test]
    fn maximum_raster_keeps_last_content_row_and_declares_one_tail_row() {
        let mut pixels = [0; MAX_ROWS * ROW_BYTES];
        pixels[pixels.len() - 1] = 0x80;
        let mut stream = PrintStream::new(&pixels);
        let mut header = [0; 8];
        assert_eq!(stream.next_chunk(&mut header), 8);
        assert_eq!(header, [0x1d, 0x76, 0x30, 0, 48, 0, 0x41, 0x06]);
        let mut final_content = [0; 1];
        let mut remaining = MAX_ROWS * ROW_BYTES - 1;
        let mut scratch = [0; 245];
        while remaining != 0 {
            let size = remaining.min(scratch.len());
            let n = stream.next_chunk(&mut scratch[..size]);
            assert!(n > 0);
            remaining -= n;
        }
        assert_eq!(stream.next_chunk(&mut final_content), 1);
        assert_eq!(final_content, [0x80]);
        let mut tail = [0xff; ROW_BYTES];
        assert_eq!(stream.next_chunk(&mut tail), ROW_BYTES);
        assert_eq!(tail, [0; ROW_BYTES]);
        let mut eof = [0];
        assert_eq!(stream.next_chunk(&mut eof), 0);
    }
}
