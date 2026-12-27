//! WAV files as frames at the unit's rate.

use std::path::Path;

use super::unit::RATE;
use crate::resample::Resampler;

/// A sound: its frames at 48 kHz.
#[derive(Debug, Default, PartialEq)]
pub struct Wave {
    pub frames: Vec<[f32; 2]>,
}

fn word(b: &[u8], at: usize, n: usize) -> Option<u32> {
    let b = b.get(at..at + n)?;
    Some(b.iter().rev().fold(0, |v, &b| v << 8 | u32::from(b)))
}

/// A sample of `n` bytes, 1.0 the most.
fn sample(b: &[u8], float: bool) -> f32 {
    match (b.len(), float) {
        (4, true) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        (8, true) => f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32,
        (1, _) => (f32::from(b[0]) - 128.0) / 128.0,
        _ => {
            // the bytes stand at the top of a word of 32 bits
            let v = b.iter().fold(0u32, |v, &b| v >> 8 | u32::from(b) << 24);
            (f64::from(v as i32) / 2_147_483_648.0) as f32
        }
    }
}

impl Wave {
    /// PCM of 8 to 32 bits or floating point, any rate; the first two channels, or one for both
    /// sides.
    pub fn parse(b: &[u8]) -> Result<Wave, String> {
        if b.get(..4) != Some(b"RIFF") || b.get(8..12) != Some(b"WAVE") {
            return Err("not a WAV file".into());
        }
        let (mut at, mut format, mut data) = (12, None, None);
        while let Some(size) = word(b, at + 4, 4) {
            let from = at + 8;
            let to = from.saturating_add(size as usize).min(b.len());
            match &b[at..at + 4] {
                b"fmt " => {
                    let mut kind = word(b, from, 2);
                    if kind == Some(0xfffe) {
                        kind = word(b, from + 24, 2);
                    }
                    format = Some((
                        kind,
                        word(b, from + 2, 2).unwrap_or(0) as usize,
                        word(b, from + 4, 4).unwrap_or(0),
                        word(b, from + 14, 2).unwrap_or(0) as usize / 8,
                    ));
                }
                b"data" => data = data.or(Some(&b[from..to])),
                _ => {}
            }
            at = to + (size as usize & 1);
        }
        let (Some((kind, channels, rate, bytes)), Some(data)) = (format, data) else {
            return Err("a WAV file without sound".into());
        };
        let float = match (kind, bytes) {
            (Some(1), 1..=4) => false,
            (Some(3), 4 | 8) => true,
            _ => return Err("a WAV file in a form that is not known here".into()),
        };
        if channels == 0 || rate == 0 {
            return Err("a WAV file without sound".into());
        }
        let own: Vec<[f32; 2]> = data
            .chunks_exact(channels * bytes)
            .map(|f| {
                let of = |c: usize| sample(&f[c * bytes..(c + 1) * bytes], float);
                [of(0), of(1.min(channels - 1))]
            })
            .collect();
        if own.is_empty() {
            return Err("a WAV file without sound".into());
        }
        if rate == RATE {
            return Ok(Wave { frames: own });
        }
        let mut frames = Vec::new();
        Resampler::new(rate, RATE).process(&own, &mut frames);
        Ok(Wave { frames })
    }

    pub fn read(path: &Path) -> Result<Wave, String> {
        let b = std::fs::read(path).map_err(|e| e.to_string())?;
        Wave::parse(&b)
    }
}

/// `frames` at the unit's rate as a WAV file of floating point samples.
pub fn file(frames: &[[f32; 2]]) -> Vec<u8> {
    let size = 8 * frames.len() as u32;
    let mut b = b"RIFF".to_vec();
    b.extend((36 + size).to_le_bytes());
    b.extend(b"WAVEfmt \x10\0\0\0\x03\0\x02\0");
    b.extend(RATE.to_le_bytes());
    b.extend((8 * RATE).to_le_bytes());
    b.extend(b"\x08\0\x20\0data");
    b.extend(size.to_le_bytes());
    b.extend(frames.iter().flatten().flat_map(|s| s.to_le_bytes()));
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(kind: u16, channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        let mut b = b"RIFF\0\0\0\0WAVELIST\x03\0\0\0abc\0fmt \x10\0\0\0".to_vec();
        b.extend(kind.to_le_bytes());
        b.extend(channels.to_le_bytes());
        b.extend(rate.to_le_bytes());
        b.extend((rate * u32::from(channels) * u32::from(bits / 8)).to_le_bytes());
        b.extend((channels * bits / 8).to_le_bytes());
        b.extend(bits.to_le_bytes());
        b.extend(b"data");
        b.extend((data.len() as u32).to_le_bytes());
        b.extend(data);
        b
    }

    #[test]
    fn every_form_of_sample_is_read() {
        let of = |b: Vec<u8>| Wave::parse(&b).unwrap().frames;
        // half of the most on the left, a quarter below nothing on the right
        let want = [[0.5, -0.25]];
        assert_eq!(of(file(1, 2, 48_000, 16, &[0, 0x40, 0, 0xe0])), want);
        assert_eq!(of(file(1, 2, 48_000, 24, &[0, 0, 0x40, 0, 0, 0xe0])), want);
        assert_eq!(
            of(file(1, 2, 48_000, 32, &[0, 0, 0, 0x40, 0, 0, 0, 0xe0])),
            want
        );
        assert_eq!(of(file(1, 2, 48_000, 8, &[192, 96])), want);
        let mut f = 0.5f32.to_le_bytes().to_vec();
        f.extend((-0.25f32).to_le_bytes());
        assert_eq!(of(file(3, 2, 48_000, 32, &f)), want);
        // one channel goes to both sides
        assert_eq!(of(file(1, 1, 48_000, 16, &[0, 0x40])), [[0.5, 0.5]]);
    }

    #[test]
    fn another_rate_keeps_its_length_in_time() {
        let data = vec![0u8; 44_100 * 2];
        let w = Wave::parse(&file(1, 1, 44_100, 16, &data)).unwrap();
        assert!((w.frames.len() as i64 - 48_000).abs() <= 2);
    }

    #[test]
    fn what_is_written_is_read() {
        let frames = vec![[0.25, -1.0], [0.0, 1.5]];
        assert_eq!(Wave::parse(&super::file(&frames)).unwrap().frames, frames);
    }

    #[test]
    fn what_is_no_sound_is_refused() {
        assert!(Wave::parse(b"").is_err());
        assert!(Wave::parse(b"RIFF\0\0\0\0WAVE").is_err());
        assert!(Wave::parse(&file(1, 2, 48_000, 16, &[])).is_err());
        assert!(Wave::parse(&file(85, 2, 48_000, 16, &[0; 8])).is_err());
        assert!(Wave::parse(&file(1, 0, 48_000, 16, &[0; 8])).is_err());
    }
}
