use crate::delivery::ROW_BYTES;

const STATE: (u8, &[u8]) = (0xa3, &[0]);
const FEED: (u8, &[u8]) = (0xa1, &[0x30, 0]);
const START: &[(u8, &[u8])] = &[
    STATE,
    (0xa4, &[0x32]),
    (0xaf, &[0xff, 0xff]),
    (0xbe, &[1]),
    (
        0xa6,
        &[
            0xaa, 0x55, 0x17, 0x38, 0x44, 0x5f, 0x5f, 0x5f, 0x44, 0x38, 0x2c,
        ],
    ),
];
const END: &[(u8, &[u8])] = &[
    (0xbd, &[0x19]),
    FEED,
    FEED,
    FEED,
    (0xa6, &[0xaa, 0x55, 0x17, 0, 0, 0, 0, 0, 0, 0, 0x17]),
    STATE,
];

pub fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0;
    for value in data {
        crc ^= value;
        for _ in 0..8 {
            let high = crc & 0x80 != 0;
            crc <<= 1;
            if high {
                crc ^= 0x07;
            }
        }
    }
    crc
}

type Frame = [u8; ROW_BYTES + 8];

fn encode(command: u8, data: &[u8], output: &mut Frame) -> usize {
    let footer = 6 + data.len();
    output[..6].copy_from_slice(&[0x51, 0x78, command, 0, data.len() as u8, 0]);
    output[6..footer].copy_from_slice(data);
    output[footer..footer + 2].copy_from_slice(&[crc8(data), 0xff]);
    footer + 2
}

fn row(pixels: &[u8], output: &mut Frame) -> usize {
    let mut runs = [0u8; ROW_BYTES];
    let mut count = 0u8;
    let mut last = pixels[0] >> 7;
    let mut used = 0;
    for colour in pixels
        .iter()
        .flat_map(|value| (0..8).rev().map(move |bit| (value >> bit) & 1))
    {
        if colour != last || count == 127 {
            runs[used] = (last << 7) | count;
            used += 1;
            if used == runs.len() {
                let mut raw = [0; ROW_BYTES];
                for (wire, value) in raw.iter_mut().zip(pixels) {
                    *wire = value.reverse_bits();
                }
                return encode(0xa2, &raw, output);
            }
            last = colour;
            count = 0;
        }
        count += 1;
    }
    runs[used] = (last << 7) | count;
    encode(0xbf, &runs[..=used], output)
}

pub struct PrintStream<'a> {
    pixels: &'a [u8],
    cursor: usize,
    frame: Frame,
    frame_at: usize,
    frame_end: usize,
}

impl<'a> PrintStream<'a> {
    pub fn new(pixels: &'a [u8]) -> Self {
        assert!(!pixels.is_empty() && pixels.len().is_multiple_of(ROW_BYTES));
        Self {
            pixels,
            cursor: 0,
            frame: [0; ROW_BYTES + 8],
            frame_at: 0,
            frame_end: 0,
        }
    }

    pub fn next_chunk(&mut self, buffer: &mut [u8]) -> usize {
        let rows = self.pixels.len() / ROW_BYTES;
        let mut written = 0;
        while written < buffer.len() {
            if self.frame_at == self.frame_end {
                self.frame_end = match self.cursor {
                    index if index < START.len() => {
                        let (command, payload) = START[index];
                        encode(command, payload, &mut self.frame)
                    }
                    index if index < START.len() + rows => {
                        let offset = (index - START.len()) * ROW_BYTES;
                        row(&self.pixels[offset..offset + ROW_BYTES], &mut self.frame)
                    }
                    index if index < START.len() + rows + END.len() => {
                        let (command, payload) = END[index - START.len() - rows];
                        encode(command, payload, &mut self.frame)
                    }
                    _ => break,
                };
                self.frame_at = 0;
                self.cursor += 1;
            }
            let size = (buffer.len() - written).min(self.frame_end - self.frame_at);
            buffer[written..written + size]
                .copy_from_slice(&self.frame[self.frame_at..self.frame_at + size]);
            written += size;
            self.frame_at += size;
        }
        written
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidReply;

pub struct Feedback {
    bytes: [u8; 263],
    used: usize,
    total: usize,
    failed: bool,
    pub paused: bool,
    pub ready: bool,
}

impl Feedback {
    pub fn new() -> Self {
        Self {
            bytes: [0; 263],
            used: 0,
            total: 0,
            failed: false,
            paused: false,
            ready: false,
        }
    }

    pub fn accept(&mut self, bytes: &[u8]) -> Result<(), InvalidReply> {
        if self.failed {
            return Err(InvalidReply);
        }
        let result = self.feed(bytes);
        self.failed = result.is_err();
        result
    }

    fn feed(&mut self, bytes: &[u8]) -> Result<(), InvalidReply> {
        self.total = self.total.saturating_add(bytes.len());
        if self.total > 65_536 {
            return Err(InvalidReply);
        }
        for &value in bytes {
            self.bytes[self.used] = value;
            self.used += 1;
            match self.used {
                1 if value != 0x51 => return Err(InvalidReply),
                2 if value != 0x78 => return Err(InvalidReply),
                4 if value != 1 => return Err(InvalidReply),
                6 if value != 0 => return Err(InvalidReply),
                _ => {}
            }
            if self.used < 8 || self.used != usize::from(self.bytes[4]) + 8 {
                continue;
            }
            let payload = &self.bytes[6..self.used - 2];
            if self.bytes[self.used - 2] != crc8(payload) || value != 0xff {
                return Err(InvalidReply);
            }
            if self.bytes[2] == 0xae {
                match payload {
                    [0x10] => self.paused = true,
                    [0] => {
                        self.paused = false;
                        self.ready = true;
                    }
                    _ => return Err(InvalidReply),
                }
            }
            self.used = 0;
        }
        Ok(())
    }

    pub fn pending(&self) -> bool {
        self.used != 0
    }
}

impl Default for Feedback {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pd01_rows_follow_reference_wire_order() {
        let mut frame = [0; ROW_BYTES + 8];
        let len = row(&[0; ROW_BYTES], &mut frame);
        assert_eq!(
            &frame[..len],
            &[0x51, 0x78, 0xbf, 0, 4, 0, 127, 127, 127, 3, 0xa8, 0xff]
        );
        let len = row(&[0xaa; ROW_BYTES], &mut frame);
        assert_eq!(len, 56);
        assert_eq!(frame[2], 0xa2);
        assert_eq!(&frame[6..54], &[0x55; ROW_BYTES]);
    }

    #[test]
    fn complete_stream_matches_thermal_lab_reference_at_all_chunk_sizes() {
        use crate::delivery::lower_hex;
        use sha2::{Digest, Sha256};
        let mut raster = [0; 2 * ROW_BYTES];
        raster[ROW_BYTES..].fill(0xaa);
        let expected: [u8; 32] =
            lower_hex(b"56e75dba3b2e144a8f7cd9e5b6fd53d258f7afd7acf9894f99985b6c86504260").unwrap();
        for length in 1..=245 {
            let mut stream = PrintStream::new(&raster);
            let mut bytes = [0; 245];
            let mut digest = Sha256::new();
            let mut count = 0;
            loop {
                let n = stream.next_chunk(&mut bytes[..length]);
                if n == 0 {
                    break;
                }
                digest.update(&bytes[..n]);
                count += n;
            }
            assert_eq!(count, 191);
            assert_eq!(digest.finalize()[..], expected);
        }
    }

    #[test]
    fn split_and_coalesced_flow_frames() {
        let mut bytes = [0; 18];
        let mut temp = [0; ROW_BYTES + 8];
        let len = encode(0xae, &[0x10], &mut temp);
        bytes[..len].copy_from_slice(&temp[..len]);
        let len = encode(0xae, &[0], &mut temp);
        bytes[9..].copy_from_slice(&temp[..len]);
        bytes[3] = 1;
        bytes[12] = 1;
        for split in 0..=bytes.len() {
            let mut feedback = Feedback::new();
            feedback.accept(&bytes[..split]).unwrap();
            feedback.accept(&bytes[split..]).unwrap();
            assert!(feedback.ready);
            assert!(!feedback.paused);
            assert!(!feedback.pending());
        }
        bytes[16] = 7;
        assert_eq!(Feedback::new().accept(&bytes), Err(InvalidReply));
    }
}
