//! Remote serial protocol framing: `$data#cs` packets with a modulo-256 checksum in two hex
//! digits, `+`/`-` acknowledgements, the out-of-band interrupt byte 0x03, and the `}` escape
//! (GDB manual, "Remote Protocol", "Overview" and "Packet Acknowledgment").

/// The interrupt byte a client sends to stop a running target.
pub const INTERRUPT: u8 = 0x03;

/// What one input byte completed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A packet with a correct checksum (payload unescaped).
    Packet(Vec<u8>),
    /// A packet whose checksum did not match; the stub answers `-`.
    BadChecksum,
    /// `+`.
    Ack,
    /// `-`: the client wants the last reply again.
    Nack,
    /// 0x03.
    Interrupt,
}

#[derive(Clone, Debug, Default)]
enum State {
    #[default]
    Idle,
    Body,
    Escape,
    Sum1,
    Sum2(u8),
}

/// Incremental packet decoder: feed bytes, get events.
#[derive(Clone, Debug, Default)]
pub struct Decoder {
    state: State,
    buf: Vec<u8>,
    sum: u8,
}

impl Decoder {
    /// A decoder between packets.
    pub fn new() -> Decoder {
        Decoder::default()
    }

    /// Whether the decoder is between packets (an interrupt byte there is out of band).
    pub fn idle(&self) -> bool {
        matches!(self.state, State::Idle)
    }

    /// Feed one byte.
    pub fn feed(&mut self, b: u8) -> Option<Event> {
        match self.state {
            State::Idle => match b {
                b'$' => {
                    self.buf.clear();
                    self.sum = 0;
                    self.state = State::Body;
                    None
                }
                b'+' => Some(Event::Ack),
                b'-' => Some(Event::Nack),
                INTERRUPT => Some(Event::Interrupt),
                _ => None, // noise between packets is ignored
            },
            State::Body => {
                match b {
                    b'#' => self.state = State::Sum1,
                    b'}' => {
                        self.sum = self.sum.wrapping_add(b);
                        self.state = State::Escape;
                    }
                    _ => {
                        self.sum = self.sum.wrapping_add(b);
                        self.buf.push(b);
                    }
                }
                None
            }
            State::Escape => {
                self.sum = self.sum.wrapping_add(b);
                self.buf.push(b ^ 0x20);
                self.state = State::Body;
                None
            }
            State::Sum1 => {
                self.state = match hex_val(b) {
                    Some(h) => State::Sum2(h),
                    None => {
                        self.state = State::Idle;
                        return Some(Event::BadChecksum);
                    }
                };
                None
            }
            State::Sum2(h) => {
                self.state = State::Idle;
                match hex_val(b) {
                    Some(l) if (h << 4 | l) == self.sum => {
                        Some(Event::Packet(std::mem::take(&mut self.buf)))
                    }
                    _ => Some(Event::BadChecksum),
                }
            }
        }
    }
}

/// Frame a payload: `$`, the payload with `#`, `$`, `}` and `*` escaped, `#`, checksum.
pub fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 4);
    out.push(b'$');
    let mut sum = 0u8;
    for &b in payload {
        if matches!(b, b'#' | b'$' | b'}' | b'*') {
            out.push(b'}');
            out.push(b ^ 0x20);
            sum = sum.wrapping_add(b'}').wrapping_add(b ^ 0x20);
        } else {
            out.push(b);
            sum = sum.wrapping_add(b);
        }
    }
    out.push(b'#');
    out.extend_from_slice(format!("{sum:02x}").as_bytes());
    out
}

/// One hex digit's value.
pub fn hex_val(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|v| v as u8)
}

/// Bytes as lowercase hex.
pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Hex text to bytes; `None` on an odd length or a non-hex digit.
pub fn from_hex(s: &[u8]) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    s.chunks(2)
        .map(|c| Some(hex_val(c[0])? << 4 | hex_val(c[1])?))
        .collect()
}

/// A big-endian hex number (addresses, lengths, register numbers, thread ids).
pub fn parse_num(s: &[u8]) -> Option<u64> {
    if s.is_empty() || s.len() > 16 {
        return None;
    }
    s.iter()
        .try_fold(0u64, |acc, &b| Some(acc << 4 | u64::from(hex_val(b)?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_all(bytes: &[u8]) -> Vec<Event> {
        let mut d = Decoder::new();
        bytes.iter().filter_map(|&b| d.feed(b)).collect()
    }

    #[test]
    fn frames_and_decodes_with_checksum() {
        // `g` is 0x67, `O` + `K` is 0x9a.
        assert_eq!(frame(b"g"), b"$g#67");
        assert_eq!(frame(b"OK"), b"$OK#9a");
        assert_eq!(decode_all(b"$g#67"), vec![Event::Packet(b"g".to_vec())]);
        assert_eq!(decode_all(b"$g#68"), vec![Event::BadChecksum]);
        assert_eq!(decode_all(b"$g#zz"), vec![Event::BadChecksum]);
        assert_eq!(
            decode_all(b"+-\x03junk$OK#9a"),
            vec![
                Event::Ack,
                Event::Nack,
                Event::Interrupt,
                Event::Packet(b"OK".to_vec())
            ]
        );
    }

    #[test]
    fn escapes_round_trip() {
        let payload = b"a#b$c}d*e";
        let f = frame(payload);
        assert!(!f[1..f.len() - 3].contains(&b'#'));
        assert_eq!(decode_all(&f), vec![Event::Packet(payload.to_vec())]);
    }

    #[test]
    fn hex_helpers() {
        assert_eq!(to_hex(&[0x01, 0xab]), "01ab");
        assert_eq!(from_hex(b"01AB"), Some(vec![0x01, 0xab]));
        assert_eq!(from_hex(b"1"), None);
        assert_eq!(parse_num(b"11a00000"), Some(0x11a0_0000));
        assert_eq!(parse_num(b""), None);
        assert_eq!(parse_num(b"x"), None);
    }
}
