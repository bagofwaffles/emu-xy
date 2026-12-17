//! A lock-free single-producer, single-consumer ring of stereo `f32` frames between the
//! emulation thread (producer) and the audio callback (consumer). Safe code only: each sample
//! is an `AtomicU32` holding `f32::to_bits`, the head and tail are monotonically increasing
//! counters. The producer drops what does not fit (counted as overrun frames); the consumer
//! counts a short read as an underrun.
//!
//! The consumer can be gated by a cushion ([`Ring::set_cushion`], read by [`Ring::play`]): it
//! plays silence until the ring first holds the prefill plus one request (the frames the
//! callback asks for), and after an underrun until it holds the low-water mark plus one request,
//! so a long stall is one gap rather than a stutter. Silence while gated is not an underrun.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// The ring.
#[derive(Debug)]
pub struct Ring {
    slots: Vec<AtomicU32>,
    cap: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
    underruns: AtomicU64,
    overrun_frames: AtomicU64,
    /// The cushion's prefill, frames (0: no gate, [`Ring::play`] is [`Ring::pop`]).
    prefill: AtomicUsize,
    /// What the gate waits for after an underrun, frames.
    low_water: AtomicUsize,
    /// What the gate waits for now (the prefill, then the low-water mark); consumer only.
    waiting_for: AtomicUsize,
    /// The gate is open; consumer only.
    playing: AtomicBool,
    /// Frames the consumer last asked for.
    last_request: AtomicUsize,
}

impl Ring {
    /// A ring holding `frames` stereo frames.
    pub fn new(frames: usize) -> Ring {
        let cap = frames.max(1);
        Ring {
            slots: (0..cap * 2).map(|_| AtomicU32::new(0)).collect(),
            cap,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            underruns: AtomicU64::new(0),
            overrun_frames: AtomicU64::new(0),
            prefill: AtomicUsize::new(0),
            low_water: AtomicUsize::new(0),
            waiting_for: AtomicUsize::new(0),
            playing: AtomicBool::new(false),
            last_request: AtomicUsize::new(0),
        }
    }

    /// Gate the consumer: [`Ring::play`] waits for `prefill` frames (plus its request) before
    /// it starts, and for `low_water` (plus its request) after each underrun. `prefill` 0 turns
    /// the gate off. Both are clamped to half the capacity. Restarts the prefill.
    pub fn set_cushion(&self, prefill: usize, low_water: usize) {
        let prefill = prefill.min(self.cap / 2);
        self.low_water
            .store(low_water.min(prefill), Ordering::Relaxed);
        self.waiting_for.store(prefill, Ordering::Relaxed);
        self.playing.store(false, Ordering::Relaxed);
        self.prefill.store(prefill, Ordering::Release);
    }

    /// The cushion's prefill, frames (0: no gate).
    pub fn prefill(&self) -> usize {
        self.prefill.load(Ordering::Acquire)
    }

    /// Frames the consumer has taken so far (a wrapping counter; only its changes mean
    /// anything).
    pub fn consumed(&self) -> usize {
        self.head.load(Ordering::Acquire)
    }

    /// Frames the consumer last asked for (0 before its first call).
    pub fn last_request(&self) -> usize {
        self.last_request.load(Ordering::Relaxed)
    }

    /// Whether the consumer's gate is open (always, without a cushion).
    pub fn playing(&self) -> bool {
        self.prefill() == 0 || self.playing.load(Ordering::Relaxed)
    }

    /// Capacity, frames.
    pub fn capacity(&self) -> usize {
        self.cap
    }

    /// Frames waiting.
    pub fn len(&self) -> usize {
        self.tail
            .load(Ordering::Acquire)
            .wrapping_sub(self.head.load(Ordering::Acquire))
    }

    /// Nothing waiting.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Producer: append as many frames as fit; returns how many were taken.
    pub fn push(&self, frames: &[[f32; 2]]) -> usize {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        let free = self.cap - tail.wrapping_sub(head);
        let n = frames.len().min(free);
        for (i, f) in frames[..n].iter().enumerate() {
            let s = (tail.wrapping_add(i) % self.cap) * 2;
            self.slots[s].store(f[0].to_bits(), Ordering::Relaxed);
            self.slots[s + 1].store(f[1].to_bits(), Ordering::Relaxed);
        }
        self.tail.store(tail.wrapping_add(n), Ordering::Release);
        if n < frames.len() {
            self.overrun_frames
                .fetch_add((frames.len() - n) as u64, Ordering::Relaxed);
        }
        n
    }

    /// Consumer: fill `out` from the ring; frames the ring cannot supply are zeroed and the
    /// call counts as one underrun. Returns the frames read.
    pub fn pop(&self, out: &mut [[f32; 2]]) -> usize {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let n = out.len().min(tail.wrapping_sub(head));
        for (i, f) in out[..n].iter_mut().enumerate() {
            let s = (head.wrapping_add(i) % self.cap) * 2;
            f[0] = f32::from_bits(self.slots[s].load(Ordering::Relaxed));
            f[1] = f32::from_bits(self.slots[s + 1].load(Ordering::Relaxed));
        }
        self.head.store(head.wrapping_add(n), Ordering::Release);
        if n < out.len() {
            out[n..].fill([0.0; 2]);
            self.underruns.fetch_add(1, Ordering::Relaxed);
        }
        n
    }

    /// Consumer, through the cushion's gate: while the gate is shut, `out` is silence, nothing
    /// is taken and nothing is counted; it opens once the ring holds what the gate waits for
    /// plus `out.len()`. A short read while open plays what there is, counts one underrun and
    /// shuts the gate until the low-water mark. Without a cushion this is [`Ring::pop`].
    /// Returns the frames read.
    pub fn play(&self, out: &mut [[f32; 2]]) -> usize {
        self.last_request.store(out.len(), Ordering::Relaxed);
        if self.prefill() == 0 {
            return self.pop(out);
        }
        if !self.playing.load(Ordering::Relaxed) {
            let need = self.waiting_for.load(Ordering::Relaxed) + out.len();
            if self.len() < need.min(self.cap) {
                out.fill([0.0; 2]);
                return 0;
            }
            self.playing.store(true, Ordering::Relaxed);
        }
        let n = self.pop(out);
        if n < out.len() {
            self.playing.store(false, Ordering::Relaxed);
            self.waiting_for
                .store(self.low_water.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        n
    }

    /// Short reads so far.
    pub fn underruns(&self) -> u64 {
        self.underruns.load(Ordering::Relaxed)
    }

    /// Frames dropped because the ring was full.
    pub fn overrun_frames(&self) -> u64 {
        self.overrun_frames.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn fifo_wrap_overrun_underrun() {
        let r = Ring::new(4);
        assert!(r.is_empty());
        assert_eq!(r.push(&[[1.0, -1.0], [2.0, -2.0], [3.0, -3.0]]), 3);
        let mut out = [[0.0; 2]; 2];
        assert_eq!(r.pop(&mut out), 2);
        assert_eq!(out, [[1.0, -1.0], [2.0, -2.0]]);
        // Wraps: one waiting, room for three.
        assert_eq!(r.push(&[[4.0, 0.0], [5.0, 0.0], [6.0, 0.0], [7.0, 0.0]]), 3);
        assert_eq!(r.overrun_frames(), 1);
        assert_eq!(r.len(), 4);
        let mut out = [[9.0; 2]; 6];
        assert_eq!(r.pop(&mut out), 4);
        assert_eq!(out[0][0], 3.0);
        assert_eq!(out[3][0], 6.0);
        assert_eq!(out[4], [0.0, 0.0]);
        assert_eq!(r.underruns(), 1);
        assert_eq!(r.underruns(), 1);
    }

    #[test]
    fn the_gate_prefills_and_rebuffers_once_per_underrun() {
        let r = Ring::new(100);
        // No cushion: play is pop.
        let mut out = [[1.0; 2]; 4];
        assert_eq!(r.play(&mut out), 0);
        assert_eq!(r.underruns(), 1);
        assert!(r.playing());
        // Prefill 10, low water 4: silence, uncounted, until 10 + the 4 asked for are there.
        r.set_cushion(10, 4);
        assert!(!r.playing());
        r.push(&[[0.5; 2]; 13]);
        out = [[1.0; 2]; 4];
        assert_eq!(r.play(&mut out), 0);
        assert_eq!(out, [[0.0; 2]; 4]);
        assert_eq!((r.len(), r.underruns(), r.last_request()), (13, 1, 4));
        r.push(&[[0.5; 2]]);
        assert_eq!(r.play(&mut out), 4);
        assert_eq!(out, [[0.5; 2]; 4]);
        assert!(r.playing());
        // Open: plays down to the last frame, then one short read is one underrun.
        for _ in 0..2 {
            assert_eq!(r.play(&mut out), 4);
        }
        assert_eq!(r.len(), 2);
        assert_eq!(r.play(&mut out), 2);
        assert_eq!(out[2], [0.0; 2]);
        assert_eq!(r.underruns(), 2);
        assert!(!r.playing());
        // Re-buffering waits for 4 + 4, silently.
        r.push(&[[0.25; 2]; 7]);
        for _ in 0..3 {
            assert_eq!(r.play(&mut out), 0);
        }
        assert_eq!(r.underruns(), 2);
        r.push(&[[0.25; 2]]);
        assert_eq!(r.play(&mut out), 4);
        assert_eq!(r.consumed(), 4 + 2 * 4 + 2 + 4);
        // Clamped to half the capacity, and off again with 0.
        r.set_cushion(1000, 1000);
        assert_eq!(r.prefill(), 50);
        r.set_cushion(0, 0);
        assert!(r.playing());
    }

    #[test]
    fn threads_see_every_frame_in_order() {
        let r = Arc::new(Ring::new(64));
        let p = r.clone();
        let n = 20_000usize;
        let t = std::thread::spawn(move || {
            let (mut i, mut refused) = (0usize, 0u64);
            while i < n {
                let f = [i as f32, -(i as f32)];
                if p.push(&[f]) == 1 {
                    i += 1;
                } else {
                    refused += 1;
                    std::thread::yield_now();
                }
            }
            refused
        });
        let mut next = 0usize;
        let mut buf = [[0.0; 2]; 16];
        while next < n {
            let got = r.pop(&mut buf);
            for f in &buf[..got] {
                assert_eq!(f[0], next as f32);
                assert_eq!(f[1], -(next as f32));
                next += 1;
            }
            if got == 0 {
                std::thread::yield_now();
            }
        }
        // Every refused push (retried by the producer) counts as one overrun frame.
        let refused = t.join().unwrap();
        assert_eq!(r.overrun_frames(), refused);
    }
}
