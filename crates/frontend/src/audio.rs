//! Audio output through cpal: the default output device at its default configuration, fed
//! from a [`Ring`]. Opening a device happens only in [`AudioOut::open`], at run time; nothing
//! here runs in tests. The `cpal::Stream` is not `Send` on macOS, so the window thread owns
//! the [`AudioOut`]; the emulation thread only sees the ring.
//!
//! Stereo goes to channels 0 and 1 (a mono device gets the average; other channels get
//! silence). The callback reads through the ring's cushion gate ([`Ring::play`]): silence until
//! the ring first holds the cushion (the emulation thread sets it, `RunConfig::audio_lead`), and
//! after an underrun until it holds the low-water mark. A callback the ring cannot fill while
//! playing plays silence for the rest and counts one underrun. Latency is the ring's fill plus
//! the device's callback-to-playback delay.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

use crate::ring::Ring;
use crate::ui::AudioReport;

/// Figures the callback updates.
#[derive(Debug, Default)]
pub struct AudioStats {
    /// Callbacks so far.
    pub callbacks: AtomicU64,
    /// Frames the last callback asked for.
    pub last_frames: AtomicU64,
    /// Callback-to-playback delay the device last reported, ns.
    pub device_latency_ns: AtomicU64,
}

/// An open output stream.
pub struct AudioOut {
    _stream: cpal::Stream,
    /// Device name.
    pub device: String,
    /// Device rate, Hz.
    pub rate: u32,
    /// Device channels.
    pub channels: u16,
    /// Sample format.
    pub format: String,
    /// The ring the stream drains.
    pub ring: Arc<Ring>,
    /// Callback figures.
    pub stats: Arc<AudioStats>,
}

impl AudioOut {
    /// Open the default output with a ring of `ring_ms` milliseconds.
    pub fn open(ring_ms: u32) -> Result<AudioOut, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or("no default audio output device")?;
        let name = device.name().unwrap_or_else(|_| "?".into());
        let supported = device
            .default_output_config()
            .map_err(|e| format!("output config: {e}"))?;
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let rate = config.sample_rate.0;
        let channels = config.channels;
        let frames = (rate as usize * ring_ms as usize / 1000).max(256);
        let ring = Arc::new(Ring::new(frames));
        let stats = Arc::new(AudioStats::default());
        let (r, s) = (ring.clone(), stats.clone());
        let stream = match format {
            SampleFormat::F32 => build::<f32>(&device, &config, r, s),
            SampleFormat::I16 => build::<i16>(&device, &config, r, s),
            SampleFormat::U16 => build::<u16>(&device, &config, r, s),
            other => return Err(format!("unsupported sample format {other:?}")),
        }?;
        stream.play().map_err(|e| format!("play: {e}"))?;
        Ok(AudioOut {
            _stream: stream,
            device: name,
            rate,
            channels,
            format: format!("{format:?}"),
            ring,
            stats,
        })
    }

    /// Figures for the status line.
    pub fn report(&self) -> AudioReport {
        let ring_ms = self.ring.len() as f64 * 1000.0 / f64::from(self.rate.max(1));
        let dev_ms = self.stats.device_latency_ns.load(Ordering::Relaxed) as f64 / 1e6;
        AudioReport {
            rate: self.rate,
            latency_ms: ring_ms + dev_ms,
            underruns: self.ring.underruns(),
            overrun_frames: self.ring.overrun_frames(),
        }
    }
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    ring: Arc<Ring>,
    stats: Arc<AudioStats>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let ch = usize::from(config.channels.max(1));
    let mut scratch: Vec<[f32; 2]> = Vec::with_capacity(16_384);
    device
        .build_output_stream(
            config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                let frames = data.len() / ch;
                scratch.resize(frames, [0.0; 2]);
                ring.play(&mut scratch[..frames]);
                for (f, s) in data.chunks_mut(ch).zip(scratch.iter()) {
                    for (c, out) in f.iter_mut().enumerate() {
                        let v = match (ch, c) {
                            (1, _) => (s[0] + s[1]) * 0.5,
                            (_, 0) => s[0],
                            (_, 1) => s[1],
                            _ => 0.0,
                        };
                        *out = T::from_sample(v);
                    }
                }
                let ts = info.timestamp();
                if let Some(d) = ts.playback.duration_since(&ts.callback) {
                    stats
                        .device_latency_ns
                        .store(d.as_nanos() as u64, Ordering::Relaxed);
                }
                stats.callbacks.fetch_add(1, Ordering::Relaxed);
                stats.last_frames.store(frames as u64, Ordering::Relaxed);
            },
            |e| eprintln!("emu-xy-gui: audio stream error: {e}"),
            None,
        )
        .map_err(|e| format!("build stream: {e}"))
}
