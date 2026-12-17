//! USB-MIDI event packets from the guest's MIDIStreaming bulk IN endpoint as whole MIDI
//! messages, for a host MIDI port (`--usb-midi`, `docs/frontend.md`).
//!
//! USB-MIDI 1.0 §4, Table 4-1: CIN 0x4 starts or continues a SysEx with three bytes, CINs
//! 0x5 to 0x7 end one with one to three (0x5 is also a one-byte System Common message), every
//! other CIN carries one complete message. A port API sends whole messages, so SysEx is
//! gathered until its end.

use devices::usb::host::midi::MidiPacket;

/// Reassembles messages across packets (only SysEx spans packets).
#[derive(Default)]
pub struct Assembler {
    sysex: Vec<u8>,
}

impl Assembler {
    /// Append the complete messages in `packets` to `out`.
    pub fn push(&mut self, packets: &[MidiPacket], out: &mut Vec<Vec<u8>>) {
        for p in packets {
            let b = p.midi();
            if b.is_empty() {
                continue;
            }
            match p.cin() {
                0x4 => self.sysex.extend_from_slice(b),
                0x5..=0x7 if !self.sysex.is_empty() || b[0] == 0xf0 => {
                    self.sysex.extend_from_slice(b);
                    out.push(std::mem::take(&mut self.sysex));
                }
                _ => out.push(b.to_vec()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_messages_pass_whole_and_sysex_is_gathered() {
        let mut a = Assembler::default();
        let mut out = Vec::new();
        let ps = [
            MidiPacket::new(0, 0x9, [0x90, 60, 100]),
            MidiPacket::new(0, 0x4, [0xf0, 0x7e, 0x7f]),
            MidiPacket::new(0, 0xf, [0xf8, 0, 0]),
            MidiPacket::new(0, 0x6, [0x06, 0xf7, 0]),
            MidiPacket::new(0, 0x5, [0xf6, 0, 0]),
            MidiPacket([0, 0, 0, 0]),
        ];
        a.push(&ps, &mut out);
        assert_eq!(
            out,
            [
                vec![0x90, 60, 100],
                vec![0xf8],
                vec![0xf0, 0x7e, 0x7f, 0x06, 0xf7],
                vec![0xf6],
            ]
        );
    }
}
