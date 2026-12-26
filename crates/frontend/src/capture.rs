//! Screenshots and videos (`docs/frontend.md`, "Screenshots and video").
//!
//! - **Screenshots** are the window's: the display at [`SHOT_SCALE`] (each display pixel a
//!   square of pixels, no filtering) or the whole window, written as PNG by [`crate::png`] into
//!   [`pictures_dir`] under a timestamped name ([`stamp`]).
//! - **Video** is the emulator's ([`VideoRecorder`], driven by the emulation thread through
//!   `runner::Command::StartVideo` / `StopVideo`): the display at [`VIDEO_FPS`] frames a second
//!   of *guest* time and the platform's audio (the samples the meter taps, at the platform's
//!   rate, before the host resampler), so a run slower than real time still makes a video of
//!   the right speed. The emulation thread only hands over what it has each slice (the frame
//!   when one is due, the slice's samples); a writer thread renders, writes and encodes.
//!
//! Encoding: when an `ffmpeg` executable is on `PATH` it is run as a separate program (never
//! linked or shipped): the frames are piped to it as raw RGB (H.264, each display pixel
//! [`VIDEO_SCALE`] × [`VIDEO_SCALE`]), the audio is written to a WAV beside it, and at the stop
//! the two are muxed into `NAME.mp4` (AAC) and the intermediates removed. Without `ffmpeg` the
//! recording stays lossless: `NAME.rgb` (raw RGB24 frames at the display's size), `NAME.wav`
//! (16-bit PCM) and `NAME.txt` with the `ffmpeg` command that makes the `.mp4`.

use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use devices::display::Frame;

use crate::view::{self, ViewOpts, UI_H, UI_W};

/// The display screenshot's scale (each display pixel this many pixels a side).
pub const SHOT_SCALE: u32 = 2;
/// Video frames per second of guest time.
pub const VIDEO_FPS: u32 = 30;
/// The video's scale in the `.mp4` (pixel replication, done by `ffmpeg`).
pub const VIDEO_SCALE: u32 = 2;
/// The audio rate assumed until the platform reports one.
pub const DEFAULT_RATE: u32 = 48_000;

/// `t` as `YYYY-MM-DD_HH-MM-SS` in UTC (the standard library has no time zones).
pub fn stamp(t: SystemTime) -> String {
    let s = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rem) = (s / 86_400, s % 86_400);
    // days since 1970-01-01 to a civil date (H. Hinnant's algorithm)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}_{:02}-{:02}-{:02}",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// The user's home folder: `HOME`, on Windows `USERPROFILE` (where `Pictures`, `Videos` and
/// `Downloads` are).
pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// Where screenshots go: `over` (`--capture-dir`), else `~/Pictures/emu-xy`, else the working
/// directory.
pub fn pictures_dir(over: Option<&Path>) -> PathBuf {
    over.map(Path::to_path_buf)
        .or_else(|| home().map(|h| h.join("Pictures").join("emu-xy")))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Where videos go: `over` (`--capture-dir`), else `~/Movies/emu-xy` on macOS
/// (`~/Videos/emu-xy` elsewhere), else the working directory.
pub fn movies_dir(over: Option<&Path>) -> PathBuf {
    let sub = if cfg!(target_os = "macos") {
        "Movies"
    } else {
        "Videos"
    };
    over.map(Path::to_path_buf)
        .or_else(|| home().map(|h| h.join(sub).join("emu-xy")))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// A free path `dir/PREFIX-STAMP.EXT` (`-2`, `-3`, ... after the stamp if taken).
pub fn free_path(dir: &Path, prefix: &str, stamp: &str, ext: &str) -> PathBuf {
    let mut p = dir.join(format!("{prefix}-{stamp}.{ext}"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{prefix}-{stamp}-{n}.{ext}"));
        n += 1;
    }
    p
}

/// `px` (`w` × `h`) with each pixel an `n` × `n` square.
pub fn scale_up(w: u32, h: u32, px: &[u32], n: u32) -> Vec<u32> {
    let n = n.max(1);
    let (w, h) = (w as usize, h as usize);
    let mut out = Vec::with_capacity(w * h * (n * n) as usize);
    for y in 0..h {
        let row = &px[y * w..(y + 1) * w];
        let line: Vec<u32> = row
            .iter()
            .flat_map(|&p| std::iter::repeat_n(p, n as usize))
            .collect();
        for _ in 0..n {
            out.extend_from_slice(&line);
        }
    }
    out
}

/// Write `w` × `h` pixels as a PNG at a free `dir/PREFIX-STAMP.png`, creating `dir`; the path.
pub fn save_png(dir: &Path, prefix: &str, w: u32, h: u32, px: &[u32]) -> io::Result<PathBuf> {
    save_png_as(
        &free_path(dir, prefix, &stamp(SystemTime::now()), "png"),
        w,
        h,
        px,
    )
}

/// The same at `path`, in place of a file already there.
pub fn save_png_as(path: &Path, w: u32, h: u32, px: &[u32]) -> io::Result<PathBuf> {
    if px.len() != (w as usize) * (h as usize) || w == 0 || h == 0 {
        return Err(io::Error::other("no picture yet"));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, crate::png::encode_deflated(w, h, px))?;
    Ok(path.to_path_buf())
}

/// The display's screenshot: the frame in `opts`'s view at [`SHOT_SCALE`].
pub fn save_display(dir: &Path, f: &Frame, opts: &ViewOpts) -> io::Result<PathBuf> {
    let (w, h, px) = view::render(f, opts);
    let n = SHOT_SCALE;
    save_png(dir, "emu-xy-display", w * n, h * n, &scale_up(w, h, &px, n))
}

/// The video's frame times: frame k is shown at `start + k / fps` of guest time. Which frames
/// are due by a guest time ([`VideoPacer::due`]), and the audio that goes with a number of
/// frames ([`samples_for`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoPacer {
    /// Guest time of frame 0, ns.
    pub start_ns: u64,
    /// Frames per second of guest time.
    pub fps: u32,
    /// Frames emitted so far.
    pub frames: u64,
}

impl VideoPacer {
    /// A pacer whose frame 0 is at `start_ns`.
    pub fn new(start_ns: u64, fps: u32) -> VideoPacer {
        VideoPacer {
            start_ns,
            fps: fps.max(1),
            frames: 0,
        }
    }

    /// Guest time of frame `k`, ns.
    pub fn time_of(&self, k: u64) -> u64 {
        self.start_ns + k * 1_000_000_000 / u64::from(self.fps)
    }

    /// How many frames are due at guest time `now_ns` (each frame whose time is at or before
    /// it and was not emitted yet); counts them as emitted. 0 before the start.
    pub fn due(&mut self, now_ns: u64) -> u64 {
        if now_ns < self.start_ns {
            return 0;
        }
        let k = (now_ns - self.start_ns) as u128 * u128::from(self.fps) / 1_000_000_000;
        let total = k as u64 + 1;
        let n = total.saturating_sub(self.frames);
        self.frames = self.frames.max(total);
        n
    }

    /// The video's length so far, guest ns (frames over the rate).
    pub fn length_ns(&self) -> u64 {
        self.frames * 1_000_000_000 / u64::from(self.fps)
    }
}

/// The audio frames that go with `frames` video frames at `fps` and `rate` Hz (rounded).
pub fn samples_for(frames: u64, fps: u32, rate: u32) -> u64 {
    (u128::from(frames) * u128::from(rate) + u128::from(fps.max(1)) / 2) as u64
        / u64::from(fps.max(1))
}

/// What the emulation thread hands the writer.
enum Msg {
    /// One frame, `n` times (frames due together show the same picture).
    Frame(Box<Frame>, u64),
    /// A slice's samples at their rate.
    Audio(Vec<[f32; 2]>, u32),
    /// Stop: the number of video frames written.
    End(u64),
}

/// An `ffmpeg` on `PATH`, if there is one (`ffmpeg.exe` on Windows).
pub fn find_ffmpeg() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let name = format!("ffmpeg{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&path)
        .map(|d| d.join(&name))
        .find(|p| p.is_file())
}

/// A recording in progress, owned by the emulation thread.
pub struct VideoRecorder {
    pacer: VideoPacer,
    tx: Sender<Msg>,
    writer: Option<JoinHandle<Result<PathBuf, String>>>,
    last_ns: u64,
}

impl VideoRecorder {
    /// Start recording at guest time `now_ns` into `base` (a path without extension; the
    /// files are `base.mp4`, or `base.rgb`, `base.wav`, `base.txt` without `ffmpeg`).
    /// `ffmpeg`: the encoder to run, if any.
    pub fn start(base: &Path, now_ns: u64, ffmpeg: Option<PathBuf>) -> io::Result<VideoRecorder> {
        if let Some(d) = base.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(d)?;
        }
        let (tx, rx) = channel();
        let w = Writer::open(base, ffmpeg)?;
        let writer = std::thread::Builder::new()
            .name("emu-xy video".into())
            .spawn(move || w.run(rx))?;
        Ok(VideoRecorder {
            pacer: VideoPacer::new(now_ns, VIDEO_FPS),
            tx,
            writer: Some(writer),
            last_ns: now_ns,
        })
    }

    /// The video's length so far, guest ns.
    pub fn length_ns(&self) -> u64 {
        self.pacer.length_ns()
    }

    /// After a slice that ended at guest time `now_ns` with `audio` (at `rate` Hz, 0 for
    /// none): the frames due (`frame` gives the display now) and the samples go to the writer.
    /// False when guest time went back (a reload, a snapshot load, a rewind): the recording
    /// should stop.
    pub fn slice(
        &mut self,
        now_ns: u64,
        audio: &[[f32; 2]],
        rate: u32,
        frame: impl FnOnce() -> Frame,
    ) -> bool {
        if now_ns < self.last_ns {
            return false;
        }
        self.last_ns = now_ns;
        if !audio.is_empty() && rate > 0 {
            let _ = self.tx.send(Msg::Audio(audio.to_vec(), rate));
        }
        let n = self.pacer.due(now_ns);
        if n > 0 {
            let _ = self.tx.send(Msg::Frame(Box::new(frame()), n));
        }
        true
    }

    /// Stop: the writer finishes (and encodes) on its own thread; [`Finishing::poll`] says
    /// when it is done.
    pub fn stop(mut self) -> Finishing {
        let _ = self.tx.send(Msg::End(self.pacer.frames));
        Finishing(self.writer.take())
    }
}

impl Drop for VideoRecorder {
    fn drop(&mut self) {
        // dropped without a stop (the emulator quits): finish the files anyway, and wait
        if let Some(w) = self.writer.take() {
            let _ = self.tx.send(Msg::End(self.pacer.frames));
            let _ = w.join();
        }
    }
}

/// A recording being finished by its writer thread.
pub struct Finishing(Option<JoinHandle<Result<PathBuf, String>>>);

impl Finishing {
    /// `Some` once the writer is done: the file written (the `.mp4`, or the `.rgb` without
    /// `ffmpeg`) or why it failed.
    pub fn poll(&mut self) -> Option<Result<PathBuf, String>> {
        if !self.0.as_ref()?.is_finished() {
            return None;
        }
        let h = self.0.take()?;
        Some(
            h.join()
                .unwrap_or_else(|_| Err("the video writer panicked".into())),
        )
    }

    /// Wait for it.
    pub fn wait(mut self) -> Result<PathBuf, String> {
        match self.0.take() {
            Some(h) => h
                .join()
                .unwrap_or_else(|_| Err("the video writer panicked".into())),
            None => Err("already taken".into()),
        }
    }
}

/// The 44-byte header of a 16-bit stereo PCM WAV of `frames` frames at `rate` Hz.
pub fn wav_header(rate: u32, frames: u64) -> [u8; 44] {
    let data = (frames * 4).min(u64::from(u32::MAX - 36)) as u32;
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + data).to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&2u16.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * 4).to_le_bytes());
    h[32..34].copy_from_slice(&4u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data.to_le_bytes());
    h
}

fn pcm16(v: f32) -> [u8; 2] {
    ((v.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes()
}

/// The writer thread's side.
struct Writer {
    base: PathBuf,
    /// `ffmpeg` encoding the frames from its stdin, when there is one.
    enc: Option<(PathBuf, Child)>,
    /// The raw frames without `ffmpeg`.
    raw: Option<io::BufWriter<std::fs::File>>,
    wav: io::BufWriter<std::fs::File>,
    rate: u32,
    samples: u64,
}

fn with_ext(base: &Path, ext: &str) -> PathBuf {
    let mut s = base.as_os_str().to_owned();
    s.push(".");
    s.push(ext);
    PathBuf::from(s)
}

impl Writer {
    fn open(base: &Path, ffmpeg: Option<PathBuf>) -> io::Result<Writer> {
        let mut wav = io::BufWriter::new(std::fs::File::create(with_ext(base, "wav"))?);
        wav.write_all(&wav_header(DEFAULT_RATE, 0))?;
        let (enc, raw) = match ffmpeg {
            Some(ff) => {
                let child = Process::new(&ff)
                    .args([
                        "-y",
                        "-loglevel",
                        "error",
                        "-f",
                        "rawvideo",
                        "-pix_fmt",
                        "rgb24",
                    ])
                    .args(["-s", &format!("{UI_W}x{UI_H}")])
                    .args(["-r", &VIDEO_FPS.to_string(), "-i", "-"])
                    .args([
                        "-vf",
                        &format!("scale=iw*{VIDEO_SCALE}:ih*{VIDEO_SCALE}:flags=neighbor"),
                    ])
                    .args(["-c:v", "libx264", "-preset", "veryfast", "-crf", "16"])
                    .args(["-pix_fmt", "yuv420p"])
                    .arg(with_ext(base, "video.mp4"))
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::inherit())
                    .spawn()?;
                (Some((ff, child)), None)
            }
            None => (
                None,
                Some(io::BufWriter::new(std::fs::File::create(with_ext(
                    base, "rgb",
                ))?)),
            ),
        };
        Ok(Writer {
            base: base.to_path_buf(),
            enc,
            raw,
            wav,
            rate: 0,
            samples: 0,
        })
    }

    fn frame(&mut self, f: &Frame, n: u64) -> io::Result<()> {
        let (_, _, px) = view::render(f, &ViewOpts::default());
        let rgb: Vec<u8> = px
            .iter()
            .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8])
            .collect();
        for _ in 0..n {
            match (&mut self.enc, &mut self.raw) {
                (Some((_, c)), _) => c
                    .stdin
                    .as_mut()
                    .ok_or_else(|| io::Error::other("ffmpeg's stdin"))?
                    .write_all(&rgb)?,
                (None, Some(r)) => r.write_all(&rgb)?,
                (None, None) => {}
            }
        }
        Ok(())
    }

    fn audio(&mut self, a: &[[f32; 2]], rate: u32) -> io::Result<()> {
        if self.rate == 0 {
            self.rate = rate;
        }
        let mut b = Vec::with_capacity(a.len() * 4);
        for [l, r] in a {
            b.extend_from_slice(&pcm16(*l));
            b.extend_from_slice(&pcm16(*r));
        }
        self.samples += a.len() as u64;
        self.wav.write_all(&b)
    }

    /// Make the audio exactly as long as `frames` video frames (silence added or the tail cut)
    /// and finish the WAV's header.
    fn finish_wav(&mut self, frames: u64) -> io::Result<u64> {
        let rate = if self.rate == 0 {
            DEFAULT_RATE
        } else {
            self.rate
        };
        let want = samples_for(frames, VIDEO_FPS, rate);
        if want > self.samples {
            let pad = vec![0u8; ((want - self.samples) * 4) as usize];
            self.wav.write_all(&pad)?;
        }
        self.wav.flush()?;
        let f = self.wav.get_mut();
        f.set_len(44 + want * 4)?;
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&wav_header(rate, want))?;
        f.flush()?;
        Ok(want)
    }

    fn run(mut self, rx: Receiver<Msg>) -> Result<PathBuf, String> {
        let e = |e: io::Error| e.to_string();
        let mut frames = 0;
        let mut failed: Option<String> = None;
        for m in rx.iter() {
            let r = match m {
                Msg::Frame(f, n) => self.frame(&f, n),
                Msg::Audio(a, rate) => self.audio(&a, rate),
                Msg::End(n) => {
                    frames = n;
                    break;
                }
            };
            if let Err(x) = r {
                failed.get_or_insert(x.to_string());
            }
        }
        self.finish_wav(frames).map_err(e)?;
        let rate = if self.rate == 0 {
            DEFAULT_RATE
        } else {
            self.rate
        };
        // The WAV is complete: closed before ffmpeg reads it and it is removed (Windows keeps
        // the name of a file that is open).
        let Writer {
            base,
            enc,
            raw,
            wav,
            ..
        } = self;
        drop(wav);
        let wav = with_ext(&base, "wav");
        if let Some((ff, mut child)) = enc {
            drop(child.stdin.take());
            let st = child.wait().map_err(e)?;
            let video = with_ext(&base, "video.mp4");
            if !st.success() || failed.is_some() {
                return Err(format!(
                    "ffmpeg ended with {st}{}; the audio is in {}",
                    failed.map(|f| format!(" ({f})")).unwrap_or_default(),
                    wav.display()
                ));
            }
            let out = with_ext(&base, "mp4");
            let st = Process::new(&ff)
                .args(["-y", "-loglevel", "error", "-i"])
                .arg(&video)
                .arg("-i")
                .arg(&wav)
                .args(["-map", "0:v", "-map", "1:a", "-c:v", "copy"])
                .args(["-c:a", "aac", "-b:a", "192k"])
                .arg(&out)
                .stdout(Stdio::null())
                .status()
                .map_err(e)?;
            if !st.success() {
                return Err(format!(
                    "ffmpeg (mux) ended with {st}; {} and {} are kept",
                    video.display(),
                    wav.display()
                ));
            }
            let _ = std::fs::remove_file(&video);
            let _ = std::fs::remove_file(&wav);
            return Ok(out);
        }
        if let Some(mut r) = raw {
            r.flush().map_err(e)?;
        }
        if let Some(f) = failed {
            return Err(f);
        }
        let rgb = with_ext(&base, "rgb");
        let mp4 = with_ext(&base, "mp4");
        let txt = format!(
            "# no ffmpeg was found on PATH; this makes {mp4} from the raw frames and the audio:\n\
             ffmpeg -f rawvideo -pix_fmt rgb24 -s {UI_W}x{UI_H} -r {VIDEO_FPS} -i '{rgb}' -i '{wav}' \
             -vf scale=iw*{VIDEO_SCALE}:ih*{VIDEO_SCALE}:flags=neighbor -c:v libx264 -crf 16 \
             -pix_fmt yuv420p -c:a aac -b:a 192k '{mp4}'\n# ({frames} frames at {VIDEO_FPS} fps, \
             audio {rate} Hz)\n",
            mp4 = mp4.display(),
            rgb = rgb.display(),
            wav = wav.display(),
        );
        std::fs::write(with_ext(&base, "txt"), txt).map_err(e)?;
        Ok(rgb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_are_utc_dates() {
        assert_eq!(stamp(UNIX_EPOCH), "1970-01-01_00-00-00");
        let t = UNIX_EPOCH + std::time::Duration::from_secs(1_796_123_456);
        // 2026-12-01 11:10:56 UTC
        assert_eq!(stamp(t), "2026-12-01_11-10-56");
        let leap = UNIX_EPOCH + std::time::Duration::from_secs(951_782_400);
        assert_eq!(stamp(leap), "2000-02-29_00-00-00");
    }

    #[test]
    fn frames_are_placed_by_guest_time() {
        let mut p = VideoPacer::new(1_000_000_000, 30);
        // nothing before the start; frame 0 at the start
        assert_eq!(p.due(999_999_999), 0);
        assert_eq!(p.due(1_000_000_000), 1);
        assert_eq!(p.due(1_000_000_000), 0);
        // 1 ms slices for one second of guest time: 30 more frames, each at its time
        let mut at = Vec::new();
        for ms in 1..=1000u64 {
            let now = 1_000_000_000 + ms * 1_000_000;
            let n = p.due(now);
            for _ in 0..n {
                at.push(now);
            }
        }
        assert_eq!(p.frames, 31);
        assert_eq!(at.len(), 30);
        for (k, &t) in at.iter().enumerate() {
            let want = p.time_of(k as u64 + 1);
            // emitted at the first slice end at or after its time
            assert!(t >= want && t < want + 1_000_000, "frame {} at {t}", k + 1);
        }
        assert_eq!(p.length_ns(), 1_033_333_333);
        // a long slice (a slow host does not matter: guest time does) emits every frame due
        let mut q = VideoPacer::new(0, 30);
        assert_eq!(q.due(100_000_000), 4); // 0, 33.3, 66.7, 100 ms
                                           // the audio that goes with the frames
        assert_eq!(samples_for(30, 30, 48_000), 48_000);
        assert_eq!(samples_for(31, 30, 48_000), 49_600);
        assert_eq!(samples_for(1, 30, 44_100), 1470);
    }

    #[test]
    fn pictures_scale_by_whole_pixels_and_save_as_png() {
        let px = [1u32, 2, 3, 4];
        assert_eq!(
            scale_up(2, 2, &px, 2),
            vec![1, 1, 2, 2, 1, 1, 2, 2, 3, 3, 4, 4, 3, 3, 4, 4]
        );
        let dir = std::env::temp_dir().join(format!("emu-xy-capture-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = save_png(&dir, "t", 2, 2, &px).unwrap();
        let b = std::fs::read(&p).unwrap();
        assert_eq!(&b[..8], b"\x89PNG\r\n\x1a\n");
        // IHDR: 2 x 2
        assert_eq!(&b[16..24], &[0, 0, 0, 2, 0, 0, 0, 2]);
        // a second shot in the same second gets its own name
        let q = save_png(&dir, "t", 2, 2, &px).unwrap();
        assert_ne!(p, q);
        assert!(save_png(&dir, "t", 3, 3, &px).is_err());
        // the display at 2x
        let f = Frame {
            width: devices::display::GRAM_W,
            height: devices::display::GRAM_H,
            pixels: vec![0xffff; (devices::display::GRAM_W * devices::display::GRAM_H) as usize],
            madctl: 0x98,
            display_on: true,
            sleeping: false,
            inverted: false,
            te_pulses: 0,
        };
        let s = save_display(&dir, &f, &ViewOpts::default()).unwrap();
        let b = std::fs::read(&s).unwrap();
        assert_eq!(&b[16..20], &(UI_W * 2).to_be_bytes());
        assert_eq!(&b[20..24], &(UI_H * 2).to_be_bytes());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn frame_of(v: u16) -> Frame {
        Frame {
            width: devices::display::GRAM_W,
            height: devices::display::GRAM_H,
            pixels: vec![v; (devices::display::GRAM_W * devices::display::GRAM_H) as usize],
            madctl: 0x98,
            display_on: true,
            sleeping: false,
            inverted: false,
            te_pulses: 0,
        }
    }

    #[test]
    fn a_recording_without_ffmpeg_is_frames_and_audio_of_one_length() {
        let dir = std::env::temp_dir().join(format!("emu-xy-video-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let base = dir.join("v");
        let mut r = VideoRecorder::start(&base, 5_000_000, None).unwrap();
        // 500 ms of guest time in 1 ms slices, 48 frames of audio each (48 kHz)
        let audio = vec![[0.5f32, -0.5]; 48];
        for ms in 1..=500u64 {
            assert!(
                r.slice(5_000_000 + ms * 1_000_000, &audio, 48_000, || frame_of(
                    0xf800
                ))
            );
        }
        // 0..500 ms: frames at 0, 33.3, ..., 500 = 16
        assert_eq!(r.length_ns(), 533_333_333);
        // time going back ends it
        assert!(!r.slice(1_000_000, &audio, 48_000, || frame_of(0)));
        let out = r.stop().wait().unwrap();
        assert_eq!(out, dir.join("v.rgb"));
        let rgb = std::fs::metadata(&out).unwrap().len();
        assert_eq!(rgb, 16 * u64::from(UI_W * UI_H) * 3);
        // the audio: 16 frames at 30 fps = 25600 samples, the last few padded with silence
        let wav = std::fs::read(dir.join("v.wav")).unwrap();
        assert_eq!(&wav[..44], &wav_header(48_000, 25_600));
        assert_eq!(wav.len(), 44 + 25_600 * 4);
        assert_eq!(&wav[44..48], &[0x00, 0x40, 0x00, 0xc0]); // 16384, -16384
        assert_eq!(&wav[wav.len() - 4..], &[0, 0, 0, 0]);
        let txt = std::fs::read_to_string(dir.join("v.txt")).unwrap();
        assert!(txt.contains("ffmpeg -f rawvideo") && txt.contains("16 frames"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_recording_with_ffmpeg_is_an_mp4_with_picture_and_sound() {
        let Some(ff) = find_ffmpeg() else {
            eprintln!("skipped: no ffmpeg on PATH");
            return;
        };
        let dir = std::env::temp_dir().join(format!("emu-xy-mp4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let base = dir.join("v");
        let mut r = VideoRecorder::start(&base, 0, Some(ff.clone())).unwrap();
        let mut audio = Vec::new();
        for ms in 0..=1000u64 {
            audio.clear();
            for i in 0..48 {
                let t = (ms * 48 + i) as f32 / 48_000.0;
                let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.5;
                audio.push([v, v]);
            }
            let c = if ms < 500 { 0xf800 } else { 0x07e0 };
            r.slice(ms * 1_000_000, &audio, 48_000, || frame_of(c));
        }
        let out = r.stop().wait().unwrap();
        assert_eq!(out, dir.join("v.mp4"));
        assert!(!dir.join("v.wav").exists() && !dir.join("v.video.mp4").exists());
        // ffprobe, beside ffmpeg, says what is in it
        let probe = ff.with_file_name(format!("ffprobe{}", std::env::consts::EXE_SUFFIX));
        if probe.is_file() {
            let o = Process::new(probe)
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=codec_type,width,height,duration",
                ])
                .args(["-of", "compact"])
                .arg(&out)
                .output()
                .unwrap();
            let s = String::from_utf8_lossy(&o.stdout);
            assert!(
                s.contains("codec_type=video") && s.contains("width=960"),
                "{s}"
            );
            assert!(
                s.contains("height=444") && s.contains("codec_type=audio"),
                "{s}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
