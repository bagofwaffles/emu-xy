//! The TX-6 on the emulation thread: its machine with what is plugged into it, worked by the
//! window's inputs.

use std::path::Path;
use std::sync::Arc;

use devices::psoc::{Battery, LEDS};
use devices::script::Input;

use super::kept::{Keeper, Placed};
use super::midi_stream::MidiStream;
use super::source::{Inputs, Source};
use super::unit::{Unit, HZ, MAIN_JACK, OUTS, RATE};
use super::wave::Wave;
use super::{Listen, Look, Plug, Socket, State};
use super::{BATTERY, CUE, FADER, FADERS, KEYS, KNOB, KNOBS, LISTEN, MAIN_PLUG, POWER};
use super::{SOCKET, SOURCE, SOURCES, STEP_COUNTS, TRACKS, TURN, TURN_FINE};
use crate::metrics::Metrics;
use crate::platform::{Frame, Platform, PlatformError, Power};
use crate::runner::Start;

/// Milliseconds in the machine's cycles.
const fn ms(n: u64) -> u64 {
    n * (HZ / 1000)
}

/// How long a finger is on a button at least, however quick the mouse was.
const PRESS: u64 = ms(60);
/// How long cue is held over a start for the update mode.
const HOLD_FOR_UPDATE: u64 = ms(1500);
/// How long the socket is empty between two that are plugged in.
const REPLUG: u64 = ms(400);
/// The longest piece of the unit's time at once: its inputs are filled further ahead.
const PIECE: u64 = ms(4);
/// How often what the unit keeps is looked at.
const KEEP: u64 = ms(2000);
/// How long its display has been dark when it counts as off, and the longest it is waited for.
const DARK: u64 = ms(500);
const SWITCH_OFF: u64 = ms(2000);
/// The most sound kept when nobody listens, frames.
const SOUND_CAP: usize = RATE as usize;

/// What is done some time later.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Later {
    Release(u8),
    Plug(Socket),
}

/// The TX-6 for the window.
pub struct Tx6Platform {
    unit: Box<dyn Unit>,
    name: &'static str,
    inputs: Inputs,
    /// What is in the socket now, and what the window asked for.
    socket: Socket,
    wanted: Socket,
    listen: Listen,
    battery: u8,
    switch: bool,
    /// When each button went down.
    down: [u64; MAIN_PLUG as usize],
    later: Vec<(u64, Later)>,
    /// Up to where the machine was to run: it may go a little further than it was asked.
    until: u64,
    keeper: Option<Keeper>,
    kept_at: u64,
    sound: Vec<[f32; OUTS]>,
    heard: Vec<[f32; 2]>,
    midi: MidiStream,
    message: Option<String>,
}

impl Tx6Platform {
    /// `unit` before its first moment, its controls as they were left in `folder`, where its
    /// memories are kept.
    pub fn new(unit: Box<dyn Unit>, name: &'static str, folder: Option<&Path>) -> Tx6Platform {
        let keeper = folder.map(|f| Keeper::new(f, unit.as_ref()));
        let placed = keeper.as_ref().and_then(Keeper::controls);
        let mut p = Tx6Platform {
            unit,
            name,
            inputs: Inputs::default(),
            socket: Socket::Empty,
            wanted: Socket::Empty,
            listen: Listen::Main,
            battery: State::default().battery,
            switch: true,
            down: [0; MAIN_PLUG as usize],
            later: Vec::new(),
            until: 0,
            keeper,
            kept_at: 0,
            sound: vec![[0.0; OUTS]; 4800],
            heard: Vec::new(),
            midi: MidiStream::default(),
            message: None,
        };
        p.place(&placed.unwrap_or_else(|| {
            // as it comes out of the box: the levels up, the adapter in
            Placed {
                fader: [255; TRACKS as usize],
                ..Placed::of(&Look::default(), Listen::Main)
            }
        }));
        p.unit.power_switch(true);
        p.gauge();
        p
    }

    fn place(&mut self, h: &Placed) {
        for track in 0..usize::from(TRACKS) {
            for (row, knobs) in h.knob.iter().enumerate() {
                self.unit.knob(row, track, knobs[track]);
            }
            self.unit.fader(track, h.fader[track]);
        }
        self.unit.jack(MAIN_JACK, h.adapter);
        self.listen = h.listen;
    }

    /// The machine.
    pub fn unit(&self) -> &dyn Unit {
        self.unit.as_ref()
    }

    fn key(&mut self, index: u8, down: bool) {
        let now = self.unit.cycles();
        match index {
            MAIN_PLUG if down => {
                let there = self.unit.look().adapter;
                self.unit.jack(MAIN_JACK, !there);
            }
            POWER if down => {
                self.switch = !self.switch;
                self.unit.power_switch(self.switch);
            }
            MAIN_PLUG..KEYS => {}
            _ => {
                let i = usize::from(index);
                let Some(since) = self.down.get_mut(i) else {
                    return;
                };
                self.later.retain(|l| l.1 != Later::Release(index));
                if down {
                    *since = now;
                    self.unit.button(i, true);
                } else if now < *since + PRESS {
                    self.later.push((*since + PRESS, Later::Release(index)));
                } else {
                    self.unit.button(i, false);
                }
            }
        }
    }

    fn control(&mut self, index: u8, value: u16) {
        let place = value.min(255) as u8;
        let tracks = usize::from(TRACKS);
        match index {
            TURN => self.unit.turn(i32::from(value as i16) * STEP_COUNTS),
            TURN_FINE => self.unit.turn(i32::from(value as i16)),
            SOCKET => {
                if let Some(s) = Socket::of(value) {
                    self.plug(s);
                }
            }
            LISTEN => self.listen = Listen::of(value).unwrap_or(self.listen),
            BATTERY => {
                self.battery = value.min(100) as u8;
                self.gauge();
            }
            _ if SOURCES.contains(&index) => {
                let s = match Plug::of(value) {
                    Some(Plug::Nothing) => Source::Nothing,
                    Some(Plug::Silence) => Source::Silence,
                    Some(Plug::Tone) => Source::Tone,
                    // it comes with its file (`play_at`)
                    Some(Plug::File) | None => return,
                };
                let track = usize::from(index - SOURCE);
                self.inputs.set(self.unit.as_mut(), track, s);
            }
            _ if FADERS.contains(&index) => self.unit.fader(usize::from(index - FADER), place),
            _ if KNOBS.contains(&index) => {
                let i = usize::from(index - KNOB);
                self.unit.knob(i / tracks, i % tracks, place);
            }
            _ => {}
        }
    }

    fn plug(&mut self, s: Socket) {
        if s == self.wanted {
            return;
        }
        self.wanted = s;
        let empty = self.socket == Socket::Empty;
        match self.socket {
            Socket::Empty => {}
            Socket::Charger => self.unit.charger(false),
            Socket::Computer => self.unit.computer(false),
        }
        self.later.retain(|l| !matches!(l.1, Later::Plug(_)));
        self.socket = Socket::Empty;
        self.gauge();
        if s != Socket::Empty {
            let at = self.unit.cycles() + if empty { 0 } else { REPLUG };
            self.later.push((at, Later::Plug(s)));
        }
    }

    /// The current of the battery, mA: it goes in when there is a supply.
    fn current(&self) -> i32 {
        match self.socket {
            Socket::Empty => -150,
            _ if self.battery == 100 => 0,
            Socket::Charger => 900,
            Socket::Computer => 400,
        }
    }

    fn millivolt(&self) -> i32 {
        3500 + i32::from(self.battery) * 7
    }

    fn gauge(&mut self) {
        let (current, mv) = (self.current(), self.millivolt());
        self.unit.battery(i32::from(self.battery), 25, current, mv);
    }

    fn do_due(&mut self) {
        let now = self.unit.cycles();
        let all = std::mem::take(&mut self.later);
        let (due, rest) = all.into_iter().partition(|l| l.0 <= now);
        self.later = rest;
        let due: Vec<(u64, Later)> = due;
        for (_, l) in due {
            match l {
                Later::Release(i) => self.unit.button(usize::from(i), false),
                Later::Plug(s) => {
                    self.socket = s;
                    match s {
                        Socket::Empty => {}
                        Socket::Charger => self.unit.charger(true),
                        Socket::Computer => self.unit.computer(true),
                    }
                    self.gauge();
                }
            }
        }
    }

    /// Takes the sound that has come out.
    fn listen(&mut self) {
        let at = self.listen as usize * 2;
        loop {
            let n = self.unit.sound_out(&mut self.sound);
            self.heard
                .extend(self.sound[..n].iter().map(|f| [f[at], f[at + 1]]));
            if n < self.sound.len() {
                break;
            }
        }
        // nobody pulls: the last second stays
        let old = self.heard.len().saturating_sub(SOUND_CAP);
        self.heard.drain(..old);
    }

    /// Its power switch goes to off, as a person would before leaving it: only then does the
    /// firmware write its settings down. The unit runs until its display has been dark for a
    /// while (the write comes in the first quarter of a second, the supply goes in half of one).
    fn switch_off(&mut self) {
        // a supply in the socket would keep it on, to charge
        match self.socket {
            Socket::Empty => {}
            Socket::Charger => self.unit.charger(false),
            Socket::Computer => self.unit.computer(false),
        }
        self.unit.power_switch(false);
        let from = self.unit.cycles();
        let mut lit = from;
        while self.unit.cycles() < lit + DARK && self.unit.cycles() < from + SWITCH_OFF {
            if !self.unit.run(PIECE) {
                break;
            }
            if self.unit.look().display_on {
                lit = self.unit.cycles();
            }
        }
        // nobody hears that
        self.listen();
        self.heard.clear();
        // and as they were, for a restart
        match self.socket {
            Socket::Empty => {}
            Socket::Charger => self.unit.charger(true),
            Socket::Computer => self.unit.computer(true),
        }
        self.unit.power_switch(true);
    }

    fn keep(&mut self, wait: bool) -> Result<(), String> {
        let placed = Placed::of(&self.unit.look(), self.listen);
        let Some(k) = &mut self.keeper else {
            return Ok(());
        };
        if wait {
            k.done()?;
        }
        k.keep(self.unit.as_ref(), &placed)?;
        if wait {
            k.done()?;
        }
        Ok(())
    }
}

impl Platform for Tx6Platform {
    fn name(&self) -> String {
        self.name.into()
    }

    fn model(&self) -> images::Model {
        images::Model::Tx6
    }

    fn guest_ns(&self) -> u64 {
        // the cycles are 2.5 ns long
        self.unit.cycles() * 5 / 2
    }

    fn step(&mut self, ns: u64) -> Result<(), PlatformError> {
        let now = self.unit.cycles();
        self.until = self.until.max(now.saturating_sub(PIECE)) + ns * 2 / 5;
        while self.unit.cycles() < self.until {
            self.do_due();
            self.inputs.feed(self.unit.as_mut());
            let left = self.until - self.unit.cycles();
            if !self.unit.run(left.min(PIECE)) {
                let why = self.unit.halted().unwrap_or_default();
                return Err(PlatformError::Failed(format!(
                    "the device has halted: {why}"
                )));
            }
        }
        self.listen();
        if self.unit.cycles() >= self.kept_at + KEEP {
            self.kept_at = self.unit.cycles();
            if let Err(e) = self.keep(false) {
                self.message = Some(e);
            }
        }
        Ok(())
    }

    /// The display's points, for the screenshots and the videos; the window draws the face from
    /// [`Platform::unit_state`].
    fn frame(&self) -> Frame {
        let l = self.unit.look();
        Frame {
            width: l.pixel[0].len() as u32,
            height: l.pixel.len() as u32,
            pixels: l
                .pixel
                .iter()
                .flatten()
                .map(|&p| if p != 0 { 0xffff } else { 0 })
                .collect(),
            madctl: 0,
            display_on: l.display_on,
            sleeping: false,
            inverted: false,
            te_pulses: 0,
        }
    }

    fn unit_state(&self) -> Option<Arc<State>> {
        let mut look = self.unit.look();
        look.power = self.switch;
        Some(Arc::new(State {
            look,
            socket: self.wanted,
            listen: self.listen,
            plugs: self.inputs.plugs(),
            battery: self.battery,
        }))
    }

    fn leds(&self) -> [u16; LEDS] {
        [0; LEDS]
    }

    fn power(&self) -> Power {
        Power {
            mode: 0,
            battery: Battery {
                state: if self.current() > 0 { 2 } else { 1 },
                charge: self.battery,
                temp_c: 25,
                current_ma: self.current() as i16,
                mv: self.millivolt() as u16,
            },
        }
    }

    fn push_input(&mut self, input: Input) {
        match input {
            Input::Key { index, down } => self.key(index, down),
            Input::Ctl { index, value } => self.control(index, value),
            _ => {}
        }
    }

    fn play_at(&mut self, track: u8, file: &Path) -> Result<(), PlatformError> {
        let w = Wave::read(file)
            .map_err(|e| PlatformError::Failed(format!("{}: {e}", file.display())))?;
        let s = Source::Wave(Arc::new(w), file.to_path_buf());
        self.inputs.set(self.unit.as_mut(), usize::from(track), s);
        Ok(())
    }

    /// There is one machine to a process, so it is not made anew: its supply goes off and on.
    fn restart(&mut self, start: Start) -> Option<Result<(), PlatformError>> {
        if start == Start::Reload {
            return Some(Err(PlatformError::Unsupported(
                "the TX-6's firmware is read when the emulator starts".into(),
            )));
        }
        self.later.retain(|l| !matches!(l.1, Later::Release(_)));
        for i in 0..self.down.len() {
            self.unit.button(i, false);
        }
        if self.switch {
            self.switch_off();
        }
        if start == Start::Bootloader {
            self.unit.button(usize::from(CUE), true);
            let at = self.unit.cycles() + HOLD_FOR_UPDATE;
            self.later.push((at, Later::Release(CUE)));
        }
        self.unit.reset();
        Some(Ok(()))
    }

    fn pull_audio(&mut self, out: &mut Vec<[f32; 2]>) -> u32 {
        out.append(&mut self.heard);
        RATE
    }

    fn push_usb_midi(&mut self, msg: &[u8]) {
        self.unit.midi_in(msg);
    }

    fn pull_usb_midi(&mut self, out: &mut Vec<Vec<u8>>) {
        let mut b = [0; 1024];
        loop {
            let n = self.unit.midi_out(&mut b);
            self.midi.push(&b[..n], |m| out.push(m.to_vec()));
            if n < b.len() {
                break;
            }
        }
    }

    /// Also when it is paused: the firmware has its settings nowhere else.
    fn leave(&mut self, _running: bool) -> Option<String> {
        if self.switch && self.keeper.is_some() {
            self.switch_off();
        }
        self.keep(true).err()
    }

    fn take_message(&mut self) -> Option<String> {
        self.message.take()
    }

    fn metrics(&mut self, out: &mut Metrics) {
        out.guest_ns = self.guest_ns();
        // its firmware waits in loops and never idles: a load would always be 100 %
        out.cores.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::super::unit::FakeUnit;
    use super::*;
    use std::cell::{Ref, RefCell};
    use std::rc::Rc;

    /// The fake where the test can look at it.
    #[derive(Clone)]
    struct Seen(Rc<RefCell<FakeUnit>>);

    macro_rules! pass {
        ($($f:ident($($a:ident: $t:ty),*) $(-> $r:ty)?;)*) => {
            $(fn $f(&mut self, $($a: $t),*) $(-> $r)? { self.0.borrow_mut().$f($($a),*) })*
        };
    }

    impl Unit for Seen {
        pass! {
            run(c: u64) -> bool;
            reset();
            button(i: usize, d: bool);
            knob(r: usize, t: usize, v: u8);
            fader(t: usize, v: u8);
            turn(c: i32);
            jack(i: usize, t: bool);
            power_switch(on: bool);
            battery(p: i32, t: i32, a: i32, v: i32);
            charger(t: bool);
            computer(t: bool);
            sound_out(f: &mut [[f32; OUTS]]) -> usize;
            sound_in(t: usize, f: &[[f32; 2]]);
            midi_in(b: &[u8]);
            midi_out(b: &mut [u8]) -> usize;
        }
        fn halted(&self) -> Option<String> {
            None
        }
        fn cycles(&self) -> u64 {
            self.0.borrow().cycles()
        }
        fn look(&self) -> Look {
            self.0.borrow().look()
        }
        fn memories(&self) -> Vec<(&'static str, &[u8])> {
            Vec::new()
        }
    }

    fn made() -> (Tx6Platform, Seen) {
        let u = Seen(Rc::new(RefCell::new(FakeUnit::new())));
        (Tx6Platform::new(Box::new(u.clone()), "TX-6", None), u)
    }

    fn at(u: &Seen) -> Ref<'_, FakeUnit> {
        u.0.borrow()
    }

    const MS: u64 = 1_000_000;

    fn key(p: &mut Tx6Platform, index: u8, down: bool) {
        p.push_input(Input::Key { index, down });
    }

    fn ctl(p: &mut Tx6Platform, index: u8, value: i16) {
        p.push_input(Input::Ctl {
            index,
            value: value as u16,
        });
    }

    fn state(p: &Tx6Platform) -> Arc<State> {
        p.unit_state().expect("a unit")
    }

    #[test]
    fn a_quick_press_lasts_as_long_as_a_fingers() {
        let (mut p, _) = made();
        key(&mut p, 3, true);
        key(&mut p, 3, false);
        p.step(50 * MS).unwrap();
        assert!(state(&p).look.held[3]);
        p.step(20 * MS).unwrap();
        assert!(!state(&p).look.held[3]);
        // a long one ends when it is let go
        key(&mut p, 3, true);
        p.step(100 * MS).unwrap();
        key(&mut p, 3, false);
        assert!(!state(&p).look.held[3]);
    }

    #[test]
    fn each_control_goes_where_it_is_put() {
        let (mut p, _) = made();
        ctl(&mut p, FADER + 2, 77);
        ctl(&mut p, super::super::knob(1, 4), 3);
        ctl(&mut p, TURN, -2);
        ctl(&mut p, TURN_FINE, 5);
        key(&mut p, MAIN_PLUG, true);
        key(&mut p, MAIN_PLUG, false);
        key(&mut p, POWER, true);
        let l = &state(&p).look;
        assert_eq!((l.fader[2], l.knob[1][4], l.encoder), (77, 3, -47));
        assert!(!l.adapter && !l.power);
        // numbers that are nothing's do nothing
        key(&mut p, 200, true);
        ctl(&mut p, 255, 1);
        ctl(&mut p, SOCKET, 9);
        assert_eq!(state(&p).look, *l);
    }

    #[test]
    fn a_charger_then_a_computer_with_the_socket_empty_between() {
        let (mut p, u) = made();
        ctl(&mut p, SOCKET, Socket::Charger as i16);
        p.step(MS).unwrap();
        assert!(at(&u).charging && p.power().battery.current_ma > 0);
        ctl(&mut p, SOCKET, Socket::Computer as i16);
        assert!(!at(&u).charging);
        p.push_usb_midi(&[0x90, 1, 2]);
        p.step(390 * MS).unwrap();
        let mut heard = Vec::new();
        p.pull_usb_midi(&mut heard);
        assert!(heard.is_empty(), "nobody there yet");
        assert_eq!(state(&p).socket, Socket::Computer, "what was asked for");
        p.step(20 * MS).unwrap();
        p.push_usb_midi(&[0x90, 1, 2, 0xf8]);
        p.pull_usb_midi(&mut heard);
        assert_eq!(heard, [vec![0x90, 1, 2], vec![0xf8]]);
    }

    #[test]
    fn a_tone_at_an_input_is_heard_at_the_chosen_output() {
        let (mut p, _) = made();
        ctl(&mut p, FADER, 0);
        ctl(&mut p, SOURCE, Plug::Tone as i16);
        assert_eq!(state(&p).plugs[0], Plug::Tone);
        let loudest = |p: &mut Tx6Platform| {
            let mut out = Vec::new();
            p.step(100 * MS).unwrap();
            assert_eq!(p.pull_audio(&mut out), 48_000);
            assert!((4700..=4900).contains(&out.len()), "{}", out.len());
            out.iter().map(|f| f[0].abs()).fold(0.0, f32::max)
        };
        assert_eq!(loudest(&mut p), 0.0, "its fader is down");
        ctl(&mut p, LISTEN, Listen::Cue as i16);
        assert!(loudest(&mut p) > 0.1);
        ctl(&mut p, LISTEN, Listen::Main as i16);
        ctl(&mut p, FADER, 255);
        assert!(loudest(&mut p) > 0.1);
    }

    #[test]
    fn it_starts_again_where_it_stands_and_with_cue_held_for_an_update() {
        let (mut p, u) = made();
        key(&mut p, 0, true);
        p.restart(Start::Restart).unwrap().unwrap();
        assert!(at(&u).resets == 1 && !state(&p).look.held[0]);
        p.restart(Start::Bootloader).unwrap().unwrap();
        p.step(1400 * MS).unwrap();
        assert!(state(&p).look.held[usize::from(CUE)]);
        p.step(200 * MS).unwrap();
        assert!(!state(&p).look.held[usize::from(CUE)] && at(&u).resets == 2);
        assert!(p.restart(Start::Reload).unwrap().is_err());
    }

    #[test]
    fn the_controls_come_back_in_the_next_run() {
        let dir = std::env::temp_dir().join(format!("emu-xy-tx6-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let new = || Tx6Platform::new(Box::new(FakeUnit::new()), "TX-6", Some(&dir));
        let mut p = new();
        assert_eq!(state(&p).look.fader, [255; 6]);
        ctl(&mut p, FADER + 5, 12);
        ctl(&mut p, LISTEN, Listen::Aux as i16);
        assert_eq!(p.leave(true), None);
        let s = state(&new());
        assert_eq!((s.look.fader[5], s.listen), (12, Listen::Aux));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn it_is_switched_off_before_it_is_left_and_on_again_for_a_restart() {
        let dir = std::env::temp_dir().join(format!("emu-xy-tx6-off-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let u = Seen(Rc::new(RefCell::new(FakeUnit::new())));
        let mut p = Tx6Platform::new(Box::new(u.clone()), "TX-6", Some(&dir));
        ctl(&mut p, SOCKET, Socket::Charger as i16);
        p.step(1500 * MS).unwrap();
        let ran = |p: &mut Tx6Platform| {
            let from = at(&u).cycles();
            assert_eq!(p.leave(true), None);
            at(&u).cycles() - from
        };
        // the fake is dark at once
        assert!((DARK..DARK + 2 * PIECE).contains(&ran(&mut p)));
        assert!(at(&u).look().power && at(&u).charging, "as they were");
        let from = at(&u).cycles();
        p.restart(Start::Restart).unwrap().unwrap();
        assert!(at(&u).cycles() >= from + DARK && at(&u).look().power);
        key(&mut p, POWER, true);
        assert_eq!(ran(&mut p), 0, "it is off already");
        assert!(!at(&u).look().power);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn guest_time_does_not_drift_from_what_was_asked() {
        let (mut p, _) = made();
        for _ in 0..1000 {
            p.step(MS).unwrap();
        }
        assert_eq!(p.guest_ns(), 1000 * MS);
    }
}
