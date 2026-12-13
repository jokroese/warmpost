//! Bounded HTTP chunk and SSE decoding for the idle notification connection.
//! Events are hints only: delivery authorisation remains in the claim protocol.

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    TooLong,
    Closed,
}

pub struct Decoder {
    framing: Framing,
    event: Event,
}

enum Framing {
    Plain,
    Size { bytes: [u8; 96], len: usize },
    SizeLf(usize),
    Data(usize),
    DataCr,
    DataLf,
}

impl Decoder {
    pub fn new(chunked: bool) -> Self {
        Self {
            framing: if chunked {
                Self::size()
            } else {
                Framing::Plain
            },
            event: Event::new(),
        }
    }

    fn size() -> Framing {
        Framing::Size {
            bytes: [0; 96],
            len: 0,
        }
    }

    /// Returns true only for a complete `work` event with `data: available`.
    pub fn push(&mut self, byte: u8) -> Result<bool, Error> {
        match &mut self.framing {
            Framing::Plain => return self.event.push(byte),
            Framing::Size { bytes, len } => {
                if byte == b'\r' {
                    let digits = bytes[..*len].split(|b| *b == b';').next().unwrap();
                    if digits.is_empty() {
                        return Err(Error::Invalid);
                    }
                    let mut size = 0usize;
                    for digit in digits {
                        let value = match digit {
                            b'0'..=b'9' => digit - b'0',
                            b'a'..=b'f' => digit - b'a' + 10,
                            b'A'..=b'F' => digit - b'A' + 10,
                            _ => return Err(Error::Invalid),
                        };
                        size = size
                            .checked_mul(16)
                            .and_then(|n| n.checked_add(value as usize))
                            .ok_or(Error::Invalid)?;
                    }
                    self.framing = Framing::SizeLf(size);
                } else {
                    if *len == bytes.len() {
                        return Err(Error::TooLong);
                    }
                    bytes[*len] = byte;
                    *len += 1;
                }
            }
            Framing::SizeLf(size) => {
                if byte != b'\n' {
                    return Err(Error::Invalid);
                }
                if *size == 0 {
                    return Err(Error::Closed);
                }
                self.framing = Framing::Data(*size);
            }
            Framing::Data(left) => {
                *left -= 1;
                if *left == 0 {
                    self.framing = Framing::DataCr;
                }
                return self.event.push(byte);
            }
            Framing::DataCr => {
                if byte != b'\r' {
                    return Err(Error::Invalid);
                }
                self.framing = Framing::DataLf;
            }
            Framing::DataLf => {
                if byte != b'\n' {
                    return Err(Error::Invalid);
                }
                self.framing = Self::size();
            }
        }
        Ok(false)
    }
}

struct Event {
    line: [u8; 256],
    len: usize,
    skip_lf: bool,
    work: bool,
    available: bool,
    data_seen: bool,
}

impl Event {
    fn new() -> Self {
        Self {
            line: [0; 256],
            len: 0,
            skip_lf: false,
            work: false,
            available: false,
            data_seen: false,
        }
    }

    fn push(&mut self, byte: u8) -> Result<bool, Error> {
        if self.skip_lf {
            self.skip_lf = false;
            if byte == b'\n' {
                return Ok(false);
            }
        }
        if byte == b'\r' || byte == b'\n' {
            self.skip_lf = byte == b'\r';
            let ready = self.finish_line();
            self.len = 0;
            return Ok(ready);
        }
        if self.len == self.line.len() {
            return Err(Error::TooLong);
        }
        self.line[self.len] = byte;
        self.len += 1;
        Ok(false)
    }

    fn finish_line(&mut self) -> bool {
        let line = &self.line[..self.len];
        if line.is_empty() {
            let ready = self.work && self.available;
            self.work = false;
            self.available = false;
            self.data_seen = false;
            return ready;
        }
        let colon = line.iter().position(|b| *b == b':').unwrap_or(line.len());
        let name = &line[..colon];
        let value = line.get(colon + 1..).unwrap_or_default();
        let value = value.strip_prefix(b" ").unwrap_or(value);
        match name {
            b"event" => self.work = value == b"work",
            b"data" => {
                self.available = !self.data_seen && value == b"available";
                self.data_seen = true;
            }
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(bytes: &[u8], chunked: bool) -> Result<usize, Error> {
        let mut decoder = Decoder::new(chunked);
        let mut count = 0;
        for byte in bytes {
            count += usize::from(decoder.push(*byte)?);
        }
        Ok(count)
    }

    #[test]
    fn comments_unknown_events_and_incomplete_events_do_not_trigger_work() {
        assert_eq!(
            events(
                b": keepalive\n\nevent: other\ndata: available\n\nevent: work\ndata: available\n",
                false
            ),
            Ok(0)
        );
        assert_eq!(
            events(
                b"event: work\ndata: available\n\ndata: available\n\n",
                false
            ),
            Ok(1)
        );
        assert_eq!(
            events(b"event: work\ndata: available\ndata: extra\n\n", false),
            Ok(0)
        );
    }

    #[test]
    fn accepts_sse_line_endings_and_field_order() {
        for bytes in [
            b"data:available\nevent:work\n\n".as_slice(),
            b"event: work\r\ndata: available\r\n\r\n",
            b"event: work\rdata: available\r\r",
        ] {
            assert_eq!(events(bytes, false), Ok(1));
        }
    }

    #[test]
    fn chunks_can_split_anywhere_including_inside_sse_crlf() {
        let body = b": keepalive\r\n\r\nevent: work\r\ndata: available\r\n\r\n";
        // Every possible two-chunk split, fed byte by byte like fragmented TCP/TLS reads.
        for split in 1..body.len() {
            let mut decoder = Decoder::new(true);
            let mut count = 0;
            for chunk in [&body[..split], &body[split..]] {
                let mut header = [0; 2];
                let hex = b"0123456789abcdef";
                header[0] = hex[chunk.len() / 16];
                header[1] = hex[chunk.len() % 16];
                for byte in header.iter().chain(b";x=y\r\n").chain(chunk).chain(b"\r\n") {
                    count += usize::from(decoder.push(*byte).unwrap());
                }
            }
            assert_eq!(count, 1);
        }
    }

    #[test]
    fn malformed_or_closed_streams_require_reconnection() {
        assert_eq!(events(b"0\r\n\r\n", true), Err(Error::Closed));
        assert_eq!(events(b"z\r\n", true), Err(Error::Invalid));
        assert_eq!(events(b"1\r\nx!", true), Err(Error::Invalid));
        assert_eq!(events(&[b'x'; 257], false), Err(Error::TooLong));
        assert_eq!(events(&[b'f'; 97], true), Err(Error::TooLong));
    }
}
