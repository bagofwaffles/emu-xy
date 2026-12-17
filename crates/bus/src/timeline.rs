//! The global event timeline: one nanosecond clock for the whole machine and a queue of device
//! events ordered by (due time, registration sequence). Ties fire in registration order, so a
//! run is a function of its inputs (deterministic tie-breaking).

use crate::device::DeviceId;
use crate::CoreId;
use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use std::collections::BTreeMap;
use std::io::{Read, Write};

/// A scheduled event's identity, for cancellation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EventHandle {
    due: u64,
    seq: u64,
}

impl EventHandle {
    /// When the event is due.
    pub fn due(&self) -> u64 {
        self.due
    }

    /// The registration sequence number.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Serialize (for a device's snapshot).
    pub fn write_to(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u64(self.due)?;
        w.put_u64(self.seq)
    }

    /// The inverse of [`EventHandle::write_to`].
    pub fn read_from(r: &mut dyn Read) -> std::io::Result<EventHandle> {
        Ok(EventHandle {
            due: r.get_u64()?,
            seq: r.get_u64()?,
        })
    }
}

/// An event taken off the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    /// Due time, ns.
    pub due: u64,
    /// Registration sequence number; unique and increasing.
    pub seq: u64,
    /// The bus whose device gets it.
    pub core: CoreId,
    /// The device.
    pub device: DeviceId,
    /// The device's own tag.
    pub token: u64,
}

/// The queue and the clock.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Timeline {
    now: u64,
    seq: u64,
    queue: BTreeMap<(u64, u64), (CoreId, DeviceId, u64)>,
    /// The first key's due time, kept with the queue: `peek_due` is asked for every turn and
    /// every yield test, the queue changes far less often. Not in a snapshot.
    first: Option<u64>,
}

impl Timeline {
    /// An empty timeline at time 0.
    pub fn new() -> Timeline {
        Timeline::default()
    }

    /// An empty timeline at `now` whose next event takes sequence number `seq` (a board that
    /// builds a second machine to stand for its own at that time, `docs/board.md` "Resets").
    pub fn starting_at(now: u64, seq: u64) -> Timeline {
        Timeline {
            now,
            seq,
            ..Timeline::default()
        }
    }

    /// The sequence number the next scheduled event takes.
    pub fn next_seq(&self) -> u64 {
        self.seq
    }

    /// The current time, ns.
    pub fn now(&self) -> u64 {
        self.now
    }

    /// Move the clock; never backwards.
    pub fn set_now(&mut self, now: u64) {
        debug_assert!(now >= self.now, "time runs forward");
        self.now = self.now.max(now);
    }

    /// Schedule for `due` (clamped to now); returns the handle. Registration order is the
    /// sequence number, so two events with the same `due` fire in the order they were scheduled.
    pub fn schedule_at(
        &mut self,
        due: u64,
        core: CoreId,
        device: DeviceId,
        token: u64,
    ) -> EventHandle {
        let due = due.max(self.now);
        let seq = self.seq;
        self.seq += 1;
        self.queue.insert((due, seq), (core, device, token));
        self.first = Some(self.first.map_or(due, |f| f.min(due)));
        EventHandle { due, seq }
    }

    /// Remove a scheduled event; `false` if it already fired or was cancelled.
    pub fn cancel(&mut self, h: EventHandle) -> bool {
        let gone = self.queue.remove(&(h.due, h.seq)).is_some();
        if gone && self.first == Some(h.due) {
            self.refirst();
        }
        gone
    }

    /// The due time of the next event.
    #[inline]
    pub fn peek_due(&self) -> Option<u64> {
        debug_assert_eq!(self.first, self.queue.keys().next().map(|k| k.0));
        self.first
    }

    /// `first` from the queue, after a removal.
    fn refirst(&mut self) {
        self.first = self.queue.keys().next().map(|k| k.0);
    }

    /// Pop the first event if it is due at or before `limit`.
    pub fn pop_due(&mut self, limit: u64) -> Option<Event> {
        if self.first? > limit {
            return None;
        }
        let (&(due, seq), _) = self.queue.iter().next()?;
        let (core, device, token) = self.queue.remove(&(due, seq))?;
        self.refirst();
        Some(Event {
            due,
            seq,
            core,
            device,
            token,
        })
    }

    /// Remove every event addressed to `core`, in firing order (the board moves them to that
    /// core's own timeline, `docs/board.md` "Two cores"). The other events keep their keys, so
    /// their handles still cancel them; the moved ones are re-registered by the receiver and
    /// cannot be cancelled through the old handle.
    pub fn take_core(&mut self, core: CoreId) -> Vec<Event> {
        let keys: Vec<(u64, u64)> = self
            .queue
            .iter()
            .filter(|(_, v)| v.0 == core)
            .map(|(k, _)| *k)
            .collect();
        let taken = keys
            .into_iter()
            .map(|(due, seq)| {
                let (core, device, token) = self.queue.remove(&(due, seq)).expect("listed");
                Event {
                    due,
                    seq,
                    core,
                    device,
                    token,
                }
            })
            .collect();
        self.refirst();
        taken
    }

    /// Keep only the events `keep(core, device, token)` accepts; the kept ones keep their
    /// keys, so their handles still cancel them.
    pub fn retain(&mut self, mut keep: impl FnMut(CoreId, DeviceId, u64) -> bool) {
        self.queue.retain(|_, &mut (c, d, t)| keep(c, d, t));
        self.refirst();
    }

    /// Pending events.
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// No pending events.
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Serialize clock, sequence and queue.
    pub fn write_to(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"TIMELIN1")?;
        w.put_u64(self.now)?;
        w.put_u64(self.seq)?;
        w.put_u64(self.queue.len() as u64)?;
        for (&(due, seq), &(core, dev, token)) in &self.queue {
            w.put_u64(due)?;
            w.put_u64(seq)?;
            w.put_u8(core.0)?;
            w.put_u16(dev.0)?;
            w.put_u64(token)?;
        }
        Ok(())
    }

    /// The inverse of [`Timeline::write_to`].
    pub fn read_from(r: &mut dyn Read) -> std::io::Result<Timeline> {
        r.expect_tag(b"TIMELIN1", "timeline")?;
        let now = r.get_u64()?;
        let seq = r.get_u64()?;
        let n = r.get_u64()?;
        if n > 1 << 32 {
            return Err(invalid("timeline: too many events"));
        }
        let mut queue = BTreeMap::new();
        for _ in 0..n {
            let due = r.get_u64()?;
            let s = r.get_u64()?;
            let core = CoreId(r.get_u8()?);
            let dev = DeviceId(r.get_u16()?);
            let token = r.get_u64()?;
            if s >= seq {
                return Err(invalid("timeline: event sequence beyond counter"));
            }
            queue.insert((due, s), (core, dev, token));
        }
        let mut t = Timeline {
            now,
            seq,
            queue,
            first: None,
        };
        t.refirst();
        Ok(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_is_time_then_registration() {
        let mut t = Timeline::new();
        let c = CoreId(0);
        let h_b = t.schedule_at(10, c, DeviceId(1), 1);
        t.schedule_at(5, c, DeviceId(2), 2);
        t.schedule_at(10, c, DeviceId(3), 3);
        t.schedule_at(0, c, DeviceId(4), 4);
        assert_eq!(t.peek_due(), Some(0));
        let order: Vec<u64> = std::iter::from_fn(|| t.pop_due(10))
            .map(|e| e.token)
            .collect();
        assert_eq!(order, vec![4, 2, 1, 3]);
        assert!(!t.cancel(h_b));
    }

    #[test]
    fn take_core_moves_only_that_core_and_keeps_the_rest_cancellable() {
        let mut t = Timeline::new();
        let (a, b) = (CoreId(0), CoreId(1));
        let h0 = t.schedule_at(7, a, DeviceId(1), 1);
        t.schedule_at(9, b, DeviceId(2), 2);
        t.schedule_at(3, b, DeviceId(3), 3);
        let h1 = t.schedule_at(5, a, DeviceId(4), 4);
        let moved: Vec<(u64, u64)> = t.take_core(b).iter().map(|e| (e.due, e.token)).collect();
        assert_eq!(moved, vec![(3, 3), (9, 2)]);
        assert!(t.take_core(b).is_empty());
        assert_eq!(t.len(), 2);
        assert!(t.cancel(h1));
        assert!(t.cancel(h0));
        assert!(t.is_empty());
    }

    #[test]
    fn clamp_cancel_snapshot() {
        let mut t = Timeline::new();
        t.set_now(100);
        let h = t.schedule_at(50, CoreId(1), DeviceId(7), 9);
        assert_eq!(h.due(), 100);
        t.schedule_at(200, CoreId(0), DeviceId(1), 1);
        let mut buf = Vec::new();
        t.write_to(&mut buf).unwrap();
        let back = Timeline::read_from(&mut buf.as_slice()).unwrap();
        assert_eq!(back, t);
        assert!(t.cancel(h));
        assert_eq!(t.len(), 1);
        assert_eq!(t.pop_due(150), None);
        assert_eq!(t.pop_due(200).unwrap().token, 1);
        assert!(t.is_empty());
    }

    /// The cached first due time against a plain queue, through every operation that
    /// changes the queue, including a snapshot round trip: `peek_due` and `pop_due` answer as
    /// the queue's first key does.
    #[test]
    fn first_due_follows_the_queue() {
        let mut t = Timeline::new();
        let mut model: BTreeMap<(u64, u64), u64> = BTreeMap::new();
        let mut handles = Vec::new();
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for step in 0..20_000u64 {
            let r = next();
            match r % 8 {
                0..=3 => {
                    let due = t.now() + next() % 64;
                    let core = CoreId((r >> 8) as u8 & 1);
                    let h = t.schedule_at(due, core, DeviceId(1), step);
                    model.insert((h.due(), h.seq()), u64::from(core.0));
                    handles.push(h);
                }
                4 if !handles.is_empty() => {
                    let h = handles.swap_remove((next() % handles.len() as u64) as usize);
                    assert_eq!(t.cancel(h), model.remove(&(h.due(), h.seq())).is_some());
                }
                5 => {
                    let limit = t.now() + next() % 16;
                    let want = model.keys().next().copied().filter(|k| k.0 <= limit);
                    let got = t.pop_due(limit).map(|e| (e.due, e.seq));
                    assert_eq!(got, want);
                    if let Some(k) = want {
                        model.remove(&k);
                    }
                }
                6 if step % 64 == 6 => {
                    let core = CoreId((r >> 8) as u8 & 1);
                    let moved = t.take_core(core);
                    model.retain(|_, c| *c != u64::from(core.0));
                    assert!(moved.iter().all(|e| e.core == core));
                }
                7 if step % 32 == 7 => {
                    let mut buf = Vec::new();
                    t.write_to(&mut buf).unwrap();
                    let back = Timeline::read_from(&mut buf.as_slice()).unwrap();
                    assert_eq!(back, t);
                    t = back;
                }
                _ => t.set_now(t.now() + next() % 4),
            }
            assert_eq!(
                t.peek_due(),
                model.keys().next().map(|k| k.0),
                "step {step}"
            );
            assert_eq!(t.len(), model.len());
        }
    }
}
