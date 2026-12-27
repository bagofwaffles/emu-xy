//! The bytes of a MIDI cable as whole messages, which is what a computer's MIDI ports take.

/// What has come of a message that is not whole yet.
#[derive(Debug, Default)]
pub struct MidiStream {
    message: Vec<u8>,
}

/// How long a message with this first byte is; 0 for system exclusive.
fn length(status: u8) -> usize {
    match status {
        0xf0 => 0,
        0x80..=0xbf | 0xe0..=0xef | 0xf2 => 3,
        0xc0..=0xdf | 0xf1 | 0xf3 => 2,
        _ => 1,
    }
}

impl MidiStream {
    /// Takes the next bytes and gives each message that they make whole.
    pub fn push(&mut self, bytes: &[u8], mut whole: impl FnMut(&[u8])) {
        for &b in bytes {
            if b >= 0xf8 {
                // the clock and its like may stand inside another message
                whole(&[b]);
                continue;
            }
            if b == 0xf7 && self.message.first() != Some(&0xf0) {
                self.message.clear();
                continue;
            }
            if b >= 0x80 && b != 0xf7 {
                self.message.clear();
            } else if self.message.is_empty() {
                continue; // the rest of something whose beginning was lost
            }
            self.message.push(b);
            let status = self.message[0];
            let done = if status == 0xf0 {
                b == 0xf7
            } else {
                self.message.len() >= length(status)
            };
            if done {
                whole(&self.message);
                self.message.clear();
                if status < 0xf0 {
                    // the next may leave its first byte out when it is the same
                    self.message.push(status);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(pieces: &[&[u8]]) -> Vec<Vec<u8>> {
        let (mut s, mut out) = (MidiStream::default(), Vec::new());
        for p in pieces {
            s.push(p, |m| out.push(m.to_vec()));
        }
        out
    }

    #[test]
    fn messages_come_out_whole_however_the_bytes_come_in() {
        let bytes = [
            0x90, 60, 100, 0xc1, 5, 0xf0, 0x7e, 0xf8, 0x7f, 0xf7, 0xb0, 7, 1,
        ];
        let want: [&[u8]; 5] = [
            &[0x90, 60, 100],
            &[0xc1, 5],
            &[0xf8],
            &[0xf0, 0x7e, 0x7f, 0xf7],
            &[0xb0, 7, 1],
        ];
        assert_eq!(all(&[&bytes]), want);
        let single: Vec<&[u8]> = bytes.chunks(1).collect();
        assert_eq!(all(&single), want);
    }

    #[test]
    fn a_status_holds_on_and_a_lost_beginning_is_left_out() {
        assert_eq!(
            all(&[&[0x90, 60, 100, 61, 0]]),
            [[0x90, 60, 100], [0x90, 61, 0]]
        );
        assert!(all(&[&[60, 100, 0xf7]]).is_empty());
        assert_eq!(all(&[&[0xc0, 1, 0xf7, 2, 0xc0, 3]]), [[0xc0, 1], [0xc0, 3]]);
        assert_eq!(all(&[&[0xf0, 1, 0x80, 60, 0]]), [[0x80, 60, 0]]);
    }
}
