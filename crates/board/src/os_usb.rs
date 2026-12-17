//! USB0 on the OS board's master (`devices::usb`, `docs/devices/usb.md`) and the `[usb]` board
//! option that puts a host at the other end of the cable.
//!
//! HRM chapter 28: the controller at `0x200d0000` (Table A-77), SEC sources 77 (`0x4d`,
//! `USB0_STAT`) and 78 (`0x4e`, `USB0_DATA`, the controller's own DMA; Table 28-3, p. 1229). The
//! controller is a bus master of its own (`USB_DMAn_*`), so it needs no system DMA channel. Both
//! sources are level-style in the model and re-raise on the SEC's retire notification, so the
//! board registers the controller as a retire listener of both (`docs/devices/usb.md`,
//! "Interrupts").
//!
//! Without `[usb] host`, nothing is on the cable: VBUS stays 0, `DEV_CTL.SESSION` stays clear and
//! every register reads its Table A-77 reset value until the OS writes it. With it, the host
//! stack of `devices::usb::host` (CDC ACM, MSC BOT and USB-MIDI bridges) sits behind the cable,
//! which is plugged at `plug_ms` (unless `plug = false`); the host enumerates the device once
//! the OS connects it. The input script's USB events (`usb plug`/`unplug`, `usb msc ...`,
//! `usb cdc ...`) reach it through `devices::usb::host::script`, and
//! a run with an output writes what they did ([`write_outputs`]: `usb.log`, `cdc.log`, the read
//! files).

use bus::{DeviceId, Machine, SystemBus};
use devices::usb::host::cdc::{CdcBridge, CdcHandle, LineCoding, MemPipe};
use devices::usb::host::desc::Configuration;
use devices::usb::host::midi::{MidiBridge, MidiHandle, MidiPacket};
use devices::usb::host::msc::{MscBridge, MscHandle};
use devices::usb::host::script::{ScriptHandle, ScriptHost};
use devices::usb::host::uac::{UacBridge, UacHandle};
use devices::usb::host::{Host, HostHandle, HostState, HostTiming};
use devices::usb::Usb;

use crate::os::{OsBoard, MASTER};

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `[usb]`: the host on the master's USB0 cable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbSection {
    /// `host`: attach the host stack (CDC, MSC and MIDI bridges) behind the cable.
    pub host: bool,
    /// `plug_ms`: when the cable goes in, guest ms (default [`DEFAULT_PLUG_MS`]).
    pub plug_ms: Option<u64>,
    /// `plug`: plug the cable in at `plug_ms` (default true); `false` leaves it out until the
    /// input script's `usb plug`.
    pub plug: bool,
    /// `config`: which configuration the host sets, a 1-based ordinal over the device's
    /// configuration descriptors (default 1; `docs/devices/usb.md`, "On the OS board").
    pub config: Option<u8>,
    /// `audio`: add the USB Audio 1.0 bridge (`devices::usb::host::uac`): the host starts both
    /// AudioStreaming interfaces and streams every frame (`docs/devices/usb.md`, "Audio").
    pub audio: bool,
}

impl Default for UsbSection {
    fn default() -> UsbSection {
        UsbSection {
            host: false,
            plug_ms: None,
            plug: true,
            config: None,
            audio: false,
        }
    }
}

/// The default plug time: after the master's `init usb` boot step (about 2.89 s into a content
/// run, observed). Assumed: a unit plugged in at power-on would see VBUS from
/// the bootloader on, a path not exercised here.
pub const DEFAULT_PLUG_MS: u64 = 3_000;

/// The keys of `[usb]`.
pub const USB_KEYS: &[&str] = &["host", "plug_ms", "plug", "config", "audio"];

/// The attached host and its bridges' handles, for tests and the front end. Derefs to the
/// host's own view.
pub struct UsbHost {
    /// The controller's device id on the master's bus (for [`wake`]).
    pub id: DeviceId,
    pub host: HostHandle,
    pub midi: MidiHandle,
    pub cdc: CdcHandle,
    /// The CDC bridge's host-side byte pipe.
    pub cdc_pipe: MemPipe,
    pub msc: MscHandle,
    /// The audio bridge's handle, with `[usb] audio`.
    pub audio: Option<UacHandle>,
    /// The input script's USB events (`devices::usb::host::script`).
    pub script: ScriptHandle,
}

impl std::ops::Deref for UsbHost {
    type Target = HostHandle;
    fn deref(&self) -> &HostHandle {
        &self.host
    }
}

/// Kick the host at the master's current time: something was put into a bridge's queue or
/// pipe (`devices::usb::input_host_wake`). The event is on the master's timeline, so a run
/// that queues at the same guest times sees the same host polls.
pub fn wake(m: &mut Machine, id: DeviceId) {
    let now = m.now_ns();
    m.with_bus(MASTER, |b| {
        b.timeline_mut()
            .schedule_at(now, MASTER, id, devices::usb::input_host_wake());
    });
}

/// Queue raw MIDI bytes for the device's MIDIStreaming bulk OUT endpoint (cable 0) and kick
/// the host. Returns false without a host.
pub fn midi_send(b: &mut OsBoard, bytes: &[u8]) -> bool {
    let Some(u) = &b.usb else { return false };
    u.midi.send_bytes(0, bytes);
    let id = u.id;
    wake(b.machine(), id);
    true
}

/// Drain what the device sent on its MIDIStreaming bulk IN endpoint.
pub fn midi_receive(b: &OsBoard) -> Vec<MidiPacket> {
    b.usb.as_ref().map(|u| u.midi.receive()).unwrap_or_default()
}

/// What [`install`] leaves for the board: the host's view, if a host is attached.
pub struct UsbWiring {
    pub id: DeviceId,
    pub host: Option<UsbHost>,
    plug_ns: Option<u64>,
}

/// Add the controller to the master's bus (`sec` is the SEC's id there). The board registers
/// it as the retire listener of [`devices::usb::SID_STAT`] and [`devices::usb::SID_DATA`]
/// (`retire_listeners`) when it installs the SEC.
pub fn install(
    mb: &mut SystemBus,
    sec: DeviceId,
    cfg: Option<&UsbSection>,
) -> Result<UsbWiring, String> {
    let mut usb = Usb::new(sec);
    let mut host_handle = None;
    let mut plug_ns = None;
    if let Some(c) = cfg.filter(|c| c.host) {
        let pipe = MemPipe::new();
        let (cdc, cdc_h) = CdcBridge::new(Box::new(pipe.clone()), LineCoding::default());
        let (msc, msc_h) = MscBridge::new();
        let (midi, midi_h) = MidiBridge::new();
        let (host, handle) = Host::new(HostTiming::default());
        let mut host = host
            .with_configuration(c.config.unwrap_or(1))
            .with_bridge(Box::new(midi))
            .with_bridge(Box::new(cdc))
            .with_bridge(Box::new(msc));
        let mut audio_h = None;
        if c.audio {
            let (uac, h) = UacBridge::new();
            host = host.with_bridge(Box::new(uac));
            audio_h = Some(h);
        }
        let (host, script) = ScriptHost::new(
            host,
            handle.clone(),
            msc_h.clone(),
            cdc_h.clone(),
            pipe.clone(),
        );
        let host = host.with_midi(midi_h.clone());
        usb = usb.with_peer(Box::new(host));
        host_handle = Some((handle, midi_h, cdc_h, pipe, msc_h, audio_h, script));
        plug_ns = c
            .plug
            .then(|| c.plug_ms.unwrap_or(DEFAULT_PLUG_MS) * 1_000_000);
    }
    let id = mb.add_device(Box::new(usb)).map_err(|e| e.to_string())?;
    Ok(UsbWiring {
        id,
        host: host_handle.map(|(host, midi, cdc, cdc_pipe, msc, audio, script)| UsbHost {
            id,
            host,
            midi,
            cdc,
            cdc_pipe,
            msc,
            audio,
            script,
        }),
        plug_ns,
    })
}

/// The SEC retire listeners the controller needs once it is device `id`.
pub fn retire_listeners(id: DeviceId) -> [(u32, DeviceId); 2] {
    [(devices::usb::SID_STAT, id), (devices::usb::SID_DATA, id)]
}

impl UsbWiring {
    /// After the machine's reset: schedule the cable plug on `core`'s timeline.
    pub fn plug(&self, m: &mut Machine, core: bus::CoreId) {
        if let Some(at) = self.plug_ns {
            let id = self.id;
            m.with_bus(core, |b| {
                b.timeline_mut()
                    .schedule_at(at, core, id, devices::usb::input_cable(true));
            });
        }
    }
}

/// The host's view as report lines: its state, the device descriptor's class triple and ids,
/// each interface alternate with its class and endpoints, the bridges that bound, the MSC and
/// CDC bridges' state (READ CAPACITY as the device answered it) and the script's summary.
pub fn describe(u: &UsbHost) -> String {
    let h = &u.host;
    let info = h.info();
    let mut s = format!("usb host: {:?}, address {}\n", info.state, info.address);
    if let Some(d) = &info.device {
        s += &format!(
            "  device: bcdUSB {:04x}, class {:02x}/{:02x}/{:02x}, ep0 {}, vid {:04x} pid {:04x} \
             bcdDevice {:04x}, {} configuration(s)\n",
            d.usb,
            d.class,
            d.subclass,
            d.protocol,
            d.max_packet0,
            d.vendor,
            d.product,
            d.device,
            d.num_configurations
        );
    }
    for (k, raw) in info.configs_raw.iter().enumerate() {
        let chosen = *raw == info.config_raw;
        match Configuration::parse(raw) {
            Ok(c) => {
                s += &format!(
                    "  configuration index {k}: value {}, {} bytes, {} interfaces{}\n",
                    c.value,
                    raw.len(),
                    c.num_interfaces,
                    if chosen { " (set)" } else { "" }
                )
            }
            Err(e) => s += &format!("  configuration index {k}: {} bytes, {e:?}\n", raw.len()),
        }
        s += &format!("    raw {}\n", hex(raw));
    }
    if let Ok(c) = Configuration::parse(&info.config_raw) {
        s += &format!(
            "  configuration {}: {} bytes, {} interfaces, attributes {:02x}, {} mA\n",
            c.value,
            c.total_length,
            c.num_interfaces,
            c.attributes,
            u32::from(c.max_power) * 2
        );
        for a in &c.associations {
            s += &format!(
                "  iad: interfaces {}..{}, class {:02x}/{:02x}/{:02x}\n",
                a.first_interface,
                a.first_interface + a.count,
                a.class,
                a.subclass,
                a.protocol
            );
        }
        for i in &c.interfaces {
            let eps: Vec<String> = i
                .endpoints
                .iter()
                .map(|e| format!("{:02x} {:?} {}", e.address, e.transfer, e.max_packet))
                .collect();
            s += &format!(
                "  interface {} alt {}: class {:02x}/{:02x}/{:02x}, endpoints [{}]\n",
                i.number,
                i.alternate,
                i.class,
                i.subclass,
                i.protocol,
                eps.join(", "),
            );
        }
    }
    for (name, ifs) in &info.bound {
        s += &format!("  bound: {name} {ifs:?}\n");
    }
    if !info.unclaimed.is_empty() {
        s += &format!("  unclaimed (interface, class): {:?}\n", info.unclaimed);
    }
    if info.state != HostState::Configured {
        for e in info.events.iter().rev().take(8).rev() {
            s += &format!("  event: {e}\n");
        }
    }
    let m = u.msc.status();
    if let Some(i) = m.interface {
        s += &format!(
            "  msc: interface {i}, max lun {}, ready {}, write protected {}",
            m.max_lun,
            m.ready,
            m.write_protected
                .map_or("?", |w| if w { "yes" } else { "no" })
        );
        if let Some(q) = &m.inquiry {
            s += &format!(
                ", inquiry type {:02x} removable {} {:?} {:?} {:?}",
                q.peripheral_type, q.removable, q.vendor, q.product, q.revision
            );
        }
        s.push('\n');
    }
    // the last answer seen, also after the unit went away
    if let Some((last, len)) = u.script.capacity() {
        s += &format!(
            "  msc read capacity: last lba 0x{last:08x}, block length {len} ({} blocks, {} \
             bytes)\n",
            u64::from(last) + 1,
            (u64::from(last) + 1) * u64::from(len)
        );
    }
    let c = u.cdc.status();
    if let Some((ci, di)) = c.interfaces {
        s += &format!(
            "  cdc: interfaces {ci}/{di}, control lines {:#x}, line coding {}\n",
            c.control_lines,
            c.line_coding.map_or("none".to_string(), |l| {
                // PSTN 1.2 Table 17
                let parity = ["N", "O", "E", "M", "S"].get(usize::from(l.parity));
                let stop = ["1", "1.5", "2"].get(usize::from(l.stop_bits));
                format!(
                    "{} {}{}{}",
                    l.rate,
                    l.data_bits,
                    parity.unwrap_or(&"?"),
                    stop.unwrap_or(&"?")
                )
            })
        );
    }
    s += &u.script.summary();
    s
}

/// Output names the board itself writes: a script's `usb msc read`/`dump` may not take them.
pub const RESERVED_OUTPUTS: &[&str] = &[
    "os_report.txt",
    "usb.log",
    "cdc.log",
    "link.log",
    "nordic.log",
    "psoc.log",
    "psoc_rows.cyacd",
    "reset.log",
    "flash.bin",
    "card.emmc",
    "emmc.log",
    "inputs.txt",
    "screen.txt",
    "levels.txt",
    "leds.txt",
    "audio.wav",
    "display.txt",
    "master.log",
    "slave.log",
    "inputs.rec",
    "end.txt",
    "midi.log",
    "perf.txt",
];

/// Check a script's USB events before a run: they need `[usb] host = true`; each read or dump
/// names its own output file, not one the board writes; each host file can be read.
pub fn check_events(
    cfg: Option<&UsbSection>,
    events: &[devices::script::Event],
) -> Result<(), String> {
    use devices::script::{Input, Target};
    let mut names = std::collections::BTreeSet::new();
    for e in events.iter().filter(|e| e.input.target() == Target::Usb) {
        if !cfg.is_some_and(|c| c.host) {
            return Err(format!(
                "the input script's USB events need [usb] host = true ({} ns)",
                e.at_ns
            ));
        }
        match &e.input {
            Input::MscRead { name, .. } | Input::MscDump { name } => {
                if RESERVED_OUTPUTS.contains(&name.as_str())
                    || name.starts_with("mmr_")
                    || name.starts_with("screen_")
                    || name.starts_with("snap_")
                    || name.starts_with(crate::os_io::NORDIC_IMAGE_PREFIX)
                {
                    return Err(format!(
                        "usb msc: {name} is one of the run's own output files"
                    ));
                }
                if !names.insert(name.clone()) {
                    return Err(format!("usb msc: two events write {name}"));
                }
            }
            Input::MscWrite { path, .. } | Input::CdcSendFile { path } => {
                std::fs::metadata(path).map_err(|e| format!("usb: {path}: {e}"))?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// The bytes of a USB event's host file (`usb msc write`, `usb cdc sendfile`); `None` for the
/// others and for a file that cannot be read (the event then fails in `usb.log`).
pub fn event_file(input: &devices::script::Input) -> Option<Vec<u8>> {
    use devices::script::Input;
    match input {
        Input::MscWrite { path, .. } | Input::CdcSendFile { path } => std::fs::read(path).ok(),
        _ => None,
    }
}

/// `usb.log`, `cdc.log` and the files the script's reads and dumps name, into `out` (a run
/// with an output and `[usb] host`; `docs/cli.md` "Outputs").
pub fn write_outputs(b: &mut OsBoard, out: &std::path::Path) -> Result<(), String> {
    let now = b.machine().now_ns();
    let Some(u) = &b.usb else { return Ok(()) };
    let mut files = vec![
        ("usb.log".to_string(), u.script.usb_log(now).into_bytes()),
        ("cdc.log".to_string(), u.script.cdc_log().into_bytes()),
    ];
    files.extend(u.script.outputs());
    for (name, d) in files {
        let p = out.join(&name);
        std::fs::write(&p, d).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use devices::script::parse;

    fn usb(text: &str) -> Option<UsbSection> {
        crate::BoardFile::parse(text, std::path::Path::new("/"))
            .expect("board file")
            .usb
    }

    #[test]
    fn plug_key_defaults_to_true() {
        let u = usb("[usb]\nhost = true\n").expect("usb");
        assert!(u.host && u.plug);
        let u = usb("[usb]\nhost = true\nplug = false\n").expect("usb");
        assert!(!u.plug);
        assert!(
            crate::BoardFile::parse("[usb]\nplugged = 1\n", std::path::Path::new("/")).is_err()
        );
    }

    #[test]
    fn usb_events_are_checked_before_a_run() {
        let host = UsbSection {
            host: true,
            ..UsbSection::default()
        };
        let ev = |t: &str| parse(t).expect("script");
        let keys = ev("0 key 1 down");
        assert!(
            check_events(None, &keys).is_ok(),
            "no USB events, no [usb] needed"
        );
        let read = ev("1s usb msc read 0 1 a.bin");
        assert!(check_events(None, &read)
            .unwrap_err()
            .contains("[usb] host = true"));
        assert!(check_events(Some(&UsbSection::default()), &read).is_err());
        assert!(check_events(Some(&host), &read).is_ok());
        for (t, want) in [
            ("0 usb msc read 0 1 usb.log", "own output"),
            ("0 usb msc dump mmr_master.tsv", "own output"),
            (
                "0 usb msc read 0 1 a.bin\n1 usb msc dump a.bin",
                "two events",
            ),
            ("0 usb msc write 0 /no/such/file.bin", "/no/such/file.bin"),
            ("0 usb cdc sendfile /no/such/file.bin", "/no/such/file.bin"),
        ] {
            let e = check_events(Some(&host), &ev(t)).unwrap_err();
            assert!(e.contains(want), "{t}: {e}");
        }
        let file = std::env::current_exe().expect("exe");
        let w = ev(&format!("0 usb msc write 0 {}", file.display()));
        assert!(check_events(Some(&host), &w).is_ok());
        assert!(event_file(&w[0].input).is_some_and(|d| !d.is_empty()));
    }
}
