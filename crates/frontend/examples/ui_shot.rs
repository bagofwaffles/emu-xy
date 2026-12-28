//! Render one window picture to a PNG without opening a window: a check of the layout, the
//! face, the panel and the help. The window's own egui code draws it (`frontend::gui::window`)
//! and the software painter (`frontend::gui::soft`) rasterises egui's output, so no GPU is
//! needed; the fonts are the window's (all bundled). `--spectrum` shows the Audio section's
//! spectrum in place of the trace; `--menu-bar` draws the in-window menu bar (Linux and
//! Windows; macOS has its menus in the system's bar).
//!
//! `cargo run --release -p frontend --example ui_shot -- OUT.png [WIDTH HEIGHT] [--help]
//! [--no-panel] [--raw] [--ui-scale N] [--density D] [--display-zoom Z] [--busy]
//! [--board BOARD.toml [--ms GUEST_MS]] [--debugger [--fold NAME,..] [--rewind]] [--keys]
//! [--recording] [--spectrum] [--menu-bar] [--storage [--changed]] [--settings STATE]
//! [--theme light|dark] [--device op-xy|op-1-field|tx-6] [--says MESSAGE] [--click X:Y,..]
//! [--crop X,Y,W,H]`
//!
//! `--says` shows a message under the device: `stopped`, `starting`, `update`, `downloading`,
//! `downloaded`, `switch`. `--click` clicks at these places (points), one after the other.
//!
//! `--storage` shows the Storage tab on a made-up listing; `--changed` as after a change,
//! with the unit stopped until it is refreshed.
//!
//! `--settings STATE` shows the Settings window on a made-up setup: a category (`setup`,
//! `display`, `audio`, `keys`, `folders`, `advanced`), or its devices with changes waiting
//! (`waiting`), with one that needs a file first (`needs`), or given a board file and options
//! on the command line (`command-line`). Three show the main window instead, before a device is
//! set up: the very first start (`first-run`), the firmware imported (`firmware`) and
//! waffle-boot on its way (`downloading`).
//!
//! `--busy` replaces the monitors with a synthetic two-core panel (made-up names), so the
//! panel's every section shows without images.
//!
//! Without `--board` it shows the fake platform after 1.5 s; with it, the OS board run from
//! reset to `GUEST_MS` (default 4000) through the runner's engine, publishing as the window
//! does, so the monitors show live values. A picture of the OS board shows the firmware's
//! screen: keep it under `target/`, never in the repository.

use eframe::egui;
use frontend::face::FaceState;
use frontend::fake::FakePlatform;
use frontend::gui::{self, face_view, face_view::FaceView, window, window::Tab};
use frontend::keymap::KeyMap;
use frontend::metrics::{self, CoreMetrics, Metrics, Monitor, Place, RegionUse, TranslatorFigures};
use frontend::os::{load_board_file, OsPlatform};
use frontend::platform::{Platform, LEDS};
use frontend::runner::{Engine, Published, RunConfig, Startup};
use frontend::theme::Theme;
use frontend::ui;
use frontend::view::{self, Orientation, ViewOpts};

fn arg<'a>(args: &'a [String], name: &str) -> Option<&'a String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
}

/// Run `p` through an engine to `until_ns`, publishing every 16 ms of guest time into the
/// monitor (with the wall time, as the window does).
fn run<P: Platform>(
    p: P,
    until_ns: u64,
    mon: &mut Monitor,
    debug: bool,
    rewind: bool,
) -> Published {
    let cfg = RunConfig {
        rewind: rewind.then(Default::default),
        ..RunConfig::default()
    };
    let mut e = Engine::new(p, cfg, None);
    if debug {
        // the debugger open, as the window asks when Ctrl+E opens it
        let mut d = frontend::debugger::DebuggerUi::new();
        d.open = true;
        for c in frontend::debugger::requests(&mut d) {
            e.handle(c);
        }
    }
    let mut out = Published::default();
    let t0 = std::time::Instant::now();
    let mut n = 0u64;
    while e.status().guest_ns < until_ns {
        e.run_slice().expect("slice");
        n += 1;
        if n.is_multiple_of(16) {
            let speed = e.status().guest_ns as f64 / 1e9 / t0.elapsed().as_secs_f64();
            e.publish(&mut out, Some(speed));
            let m = out.metrics.clone().unwrap_or_default();
            mon.update(t0.elapsed().as_secs_f64(), &m, out.status.speed);
        }
    }
    let speed = e.status().guest_ns as f64 / 1e9 / t0.elapsed().as_secs_f64();
    e.publish(&mut out, Some(speed));
    let m = out.metrics.clone().unwrap_or_default();
    mon.update(t0.elapsed().as_secs_f64(), &m, out.status.speed);
    out
}

/// A synthetic busy panel (`--busy`): two cores with a long "where" list each, regions, the
/// translator, I/O rows and watches, fed through the monitor as 40 publishes a quarter second
/// apart. The names are made up; nothing comes from a firmware.
fn busy(mon: &mut Monitor) {
    let core = |name: &str, i: u64, seed: u32| {
        let mut top = vec![Place {
            name: "(idle)".into(),
            at: String::new(),
            samples: 311 + seed,
        }];
        let mut left = 1000 - 311 - seed;
        for n in 0..30u32 {
            let s = (left / 3).max(1);
            left = left.saturating_sub(s);
            top.push(Place {
                name: if n == 2 {
                    "a_long_synthetic_function_name_cut_to_fit".into()
                } else if n.is_multiple_of(5) {
                    format!("0x{:08x}", 0x0040_0000 + n * 0x1d4 + seed)
                } else {
                    format!("task_{:02}", n + 1)
                },
                at: if n.is_multiple_of(5) {
                    String::new()
                } else {
                    format!("+0x{:x}", 0x40 + n * 0x2c + seed)
                },
                samples: s,
            });
        }
        top.retain(|p| p.samples > 0);
        CoreMetrics {
            name: name.into(),
            hz: 400_000_000,
            executed: i * (60_000_000 + u64::from(seed) * 1_000_000),
            instructions: Some(i * (52_000_000 + u64::from(seed) * 700_000)),
            pc: 0x0040_1234 + seed,
            sp: 0x0010_1f80 - seed,
            ipend: 0x8010,
            top,
            samples: 1000,
            regions: vec![
                RegionUse {
                    name: "L1 data".into(),
                    base: 0xff80_0000,
                    size: 0x8000,
                    written: Some(0x6000),
                },
                RegionUse {
                    name: "L2".into(),
                    base: 0x0800_0000,
                    size: 0x10_0000,
                    written: Some(0xa_4000 + u64::from(seed) * 4096),
                },
                RegionUse {
                    name: "DDR".into(),
                    base: 0x8000_0000,
                    size: 0x1000_0000,
                    written: Some((96 << 20) + u64::from(seed) * (1 << 20)),
                },
            ],
            translator: Some(TranslatorFigures {
                blocks: 18_204 + seed as usize,
                compiled: 18_950 + u64::from(seed),
                compile_us: 0,
                cache_hits: 17_002,
                cache_misses: 1_948 + u64::from(seed),
                code_bytes: 6_152_000 + seed as usize * 1000,
                invalidations: 746,
            }),
            ..CoreMetrics::default()
        }
    };
    for i in 0..40u64 {
        let m = Metrics {
            guest_ns: i * 250_000_000,
            cores: vec![core("master", i, 0), core("slave", i, 17)],
            io: vec![
                ("eMMC written".into(), "6 152 sectors".into()),
                ("eMMC cache".into(), "12 sectors, 3 flushes".into()),
                ("flash written".into(), "0 B".into()),
                ("USB host".into(), "configured, 3 interfaces".into()),
                ("inputs queued".into(), "0".into()),
            ],
            watches: vec![
                ("tick".into(), "0x0001e240  123456".into()),
                ("flags".into(), "0x3c  60".into()),
            ],
        };
        mon.update(i as f64 * 0.25, &m, Some(1.0 + 0.02 * (i % 7) as f64));
    }
    let _ = metrics::HISTORY_HZ;
}

const DEVICES: [images::Model; 3] = [
    images::Model::OpXy,
    images::Model::Op1Field,
    images::Model::Tx6,
];

/// A click at `pos`: there, down and up.
fn click(pos: egui::Pos2) -> [egui::Event; 3] {
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    [egui::Event::PointerMoved(pos), button(true), button(false)]
}

/// The options that take a value.
const VALUED: [&str; 12] = [
    "--theme",
    "--device",
    "--says",
    "--click",
    "--settings",
    "--fold",
    "--ui-scale",
    "--board",
    "--ms",
    "--density",
    "--display-zoom",
    "--crop",
];

/// A made-up debugger view (`--debugger` without `--board`): two cores, the master at a small
/// program of our own (assembled with the Blackfin+ GNU assembler: `P0.L = 0x2000; P0.H =
/// 0x1fc0; R1 = 1; [P2] = R1; CALL isr; NOP; NOP; isr: RTS; NOP; NOP`), a memory view.
fn synthetic_view() -> frontend::debug::DebugView {
    use frontend::debug::{CoreView, DebugView, MemView};
    let words: [u16; 13] = [
        0xe108, 0x2000, 0xe148, 0x1fc0, 0x6009, 0x9311, 0xe300, 0x0004, 0x0000, 0x0000, 0x0010,
        0x0000, 0x0000,
    ];
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let mut regs = cpu_api::Regs::reset(0x11a0_000a);
    regs.r = [0, 1, 0x1234, 0xdead_beef, 5, 6, 7, 8];
    regs.p[0] = 0x1fc0_2000;
    regs.sp = 0x1180_7f00;
    regs.a0 = 0x12_3456_789a;
    regs.cycles = 123_456;
    let mut slave = cpu_api::Regs::reset(0x0800_0100);
    slave.sp = 0x0800_7ff0;
    DebugView {
        cores: vec![
            CoreView {
                name: "master".into(),
                regs,
                run: frontend::metrics::CoreRun::Running,
                code_at: 0x11a0_0000,
                code,
                frames: vec![frontend::debug::StackFrame {
                    fp: 0x1180_7f08,
                    ret: 0x11a0_0014,
                }],
                frames_end: frontend::debug::Unwound::Outermost,
                history: vec![(0x11a0_0008, 2), (0x11a0_000a, 2), (0x11a0_0000, 4)],
            },
            CoreView {
                name: "slave".into(),
                regs: slave,
                run: frontend::metrics::CoreRun::Idle,
                code_at: 0x0800_0100,
                code: vec![0x20, 0x00, 0xff, 0x2f],
                ..CoreView::default()
            },
        ],
        mem: Some(MemView {
            core: 0,
            addr: 0x1180_7f00,
            bytes: Some(
                b"emu-xy debugger, memory view: 16 bytes a row.......\x00\x01\x02\x03\xfe\xff"
                    .iter()
                    .copied()
                    .cycle()
                    .take(96)
                    .collect(),
            ),
        }),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let help = args.iter().any(|a| a == "--help");
    let panel = !args.iter().any(|a| a == "--no-panel");
    let raw = args.iter().any(|a| a == "--raw");
    let ui_scale: u32 = arg(&args, "--ui-scale").map_or(1, |s| s.parse().expect("--ui-scale"));
    let density: f32 = arg(&args, "--density").map_or(1.0, |s| s.parse().expect("--density"));
    let theme = arg(&args, "--theme").map_or(Theme::default(), |s| {
        let all = Theme::ALL.into_iter();
        let mut of = all.filter(|t| t.name() == s);
        of.next().expect("--theme: light or dark")
    });
    let device = arg(&args, "--device").map_or(images::Model::OpXy, |s| {
        let title = |m: &images::Model| m.title().to_lowercase().replace(' ', "-");
        let mut all = DEVICES.into_iter().filter(|m| title(m) == *s);
        all.next().expect("--device: op-xy, op-1-field or tx-6")
    });
    let says = arg(&args, "--says").map(String::as_str);
    let clicks: Vec<egui::Pos2> = arg(&args, "--click").map_or(Vec::new(), |s| {
        let of = |p: &str| {
            let (x, y) = p.split_once(':').expect("--click X:Y,X:Y");
            egui::pos2(x.parse().expect("X"), y.parse().expect("Y"))
        };
        s.split(',').map(of).collect()
    });
    let zoom = arg(&args, "--display-zoom").map_or(ui::DisplayZoom::default(), |s| {
        ui::DisplayZoom::parse(s).expect("--display-zoom: off, 1, 1.5 or 2")
    });
    // --crop X,Y,W,H in points: the rectangle also written alone, as OUT less .png plus -crop.png
    let crop: Option<Vec<u32>> = arg(&args, "--crop").map(|s| {
        s.split(',')
            .map(|v| v.parse().expect("--crop X,Y,W,H"))
            .collect()
    });
    let board = arg(&args, "--board");
    let debugging = args.iter().any(|a| a == "--debugger");
    // --rewind: the run keeps the rewind ring, so the debugger shows its Timeline
    let rewinding = args.iter().any(|a| a == "--rewind");
    let ms: u64 = arg(&args, "--ms").map_or(4000, |s| s.parse().expect("--ms"));
    let mut pos = Vec::new();
    let mut skip = false;
    for a in &args {
        if skip {
            skip = false;
        } else if VALUED.contains(&a.as_str()) {
            skip = true;
        } else if !a.starts_with("--") {
            pos.push(a.clone());
        }
    }
    let out = pos.first().map_or("ui_shot.png", |s| s.as_str());
    let o = if raw {
        Orientation::Panel
    } else {
        Orientation::Landscape
    };
    let g = ui::Geometry {
        orientation: o,
        ui: ui_scale,
        density,
        zoom,
        panel,
    };
    // the states before a device is set up are the main window's
    let state = arg(&args, "--settings").map(String::as_str);
    let setting_up = matches!(state, Some("first-run" | "firmware" | "downloading"));
    let settings_window = state.is_some() && !setting_up;
    // the window's size in points (the menu and status bars added, as the window opens)
    let size = match (pos.get(1), pos.get(2)) {
        (Some(w), Some(h)) => (w.parse().expect("width"), h.parse().expect("height")),
        _ if settings_window => (800 * ui_scale, 570 * ui_scale),
        _ => {
            let (w, h) = ui::natural_size(&g, ui::default_face_w(ui_scale));
            (w, h + window::CHROME_H as u32 * ui_scale)
        }
    };
    let mut mon = Monitor::new();
    let published = match board {
        Some(b) => {
            let file = load_board_file(b.as_ref()).expect("board file");
            let p = OsPlatform::start(&file, None).expect("board");
            run(p, ms * 1_000_000, &mut mon, debugging, rewinding)
        }
        None => run(
            FakePlatform::new(),
            1_500_000_000,
            &mut mon,
            debugging,
            rewinding,
        ),
    };
    let frame = published.frame.clone().expect("a frame");
    let land = view::render(&frame, &ViewOpts::default()).2;
    let enlarged = view::render(
        &frame,
        &ViewOpts {
            orientation: o,
            ..ViewOpts::default()
        },
    );
    let leds = published.leds;
    let model = device;
    // the meter over what the run published last
    let mut meter = frontend::meter::MeterView::new();
    meter.add(published.meter.clone());
    meter.refresh(0.0);
    if args.iter().any(|a| a == "--busy") {
        // a synthetic sound: a loud sine left, a quieter one right that clipped once
        let mut tap = frontend::meter::MeterTap::new();
        let s: Vec<[f32; 2]> = (0..4800)
            .map(|i| {
                let t = i as f32 / 48_000.0;
                let l = 0.7 * (t * 440.0 * std::f32::consts::TAU).sin();
                let r = 0.2 * (t * 660.0 * std::f32::consts::TAU).sin();
                [l, if i == 100 { 1.0 } else { r }]
            })
            .collect();
        tap.push(&s, 48_000);
        let mut m = frontend::meter::Meter::default();
        tap.publish(&mut m);
        meter = frontend::meter::MeterView::new();
        meter.add(m);
        meter.refresh(0.0);
    }
    let mut pressed = [false; LEDS];
    let map = KeyMap::default_map(model);
    // C4, which a TX-6 does not have
    if let Some(&k) = map.keys().notes.get(7) {
        pressed[usize::from(k)] = true;
    }
    let legend: Vec<String> = (0..map.keys().count)
        .map(|k| map.key_labels(k).into_iter().next().unwrap_or_default())
        .collect();
    // --keys: the key editor on, PLAY selected (as a click on it selects it)
    let keys_on = args.iter().any(|a| a == "--keys");
    let mut editor = frontend::keyedit::KeyEditor {
        model,
        ..Default::default()
    };
    if keys_on {
        editor.set_on(true);
        let play = map.keys().labels.iter().position(|l| *l == "PLAY");
        editor.select(frontend::keymap::Bind::Key(play.unwrap_or(0) as u8));
    }
    let fs = FaceState {
        model,
        leds: &leds,
        blink_on: true,
        pressed: &pressed,
        volume: frontend::keymap::DEFAULT_VOLUME,
        legend: (help || keys_on).then_some(legend.as_slice()),
        selected: editor.highlight(),
    };
    // Sample audio figures, so that the picture shows the audio rows.
    let audio = ui::AudioReport {
        rate: 48_000,
        latency_ms: 42.0,
        underruns: 3,
        overrun_frames: 0,
    };
    // --debugger: the debugger's sections, from the board's view, or a synthetic one (our own
    // small program, made-up names) on the fake
    let mut dbg = debugging.then(|| {
        let mut d = frontend::debugger::DebuggerUi::new();
        (d.open, d.focused) = (true, true);
        d.line = "b master isr".into();
        // --fold NAME,NAME: those sections folded (a prefix of a title, as `fold NAME`)
        for name in arg(&args, "--fold").into_iter().flat_map(|f| f.split(',')) {
            d.run(&format!("fold {name}"));
        }
        let mut status = published.status.clone();
        let view = match (&published.debug, &published.names) {
            (Some(v), names) if !v.cores.is_empty() => {
                d.set_names(names.clone().unwrap_or_default());
                v.clone()
            }
            _ => {
                d.names = frontend::metrics::Names::new([
                    (0x11a0_0000, "start".into()),
                    (0x11a0_0014, "isr".into()),
                ]);
                status.breaks = vec![(0, 0x11a0_0014)];
                status.paused = true;
                synthetic_view()
            }
        };
        (d, view, status)
    });
    // the Controls section as the window builds it (--recording: a video of 1:15 running)
    let video = args
        .iter()
        .any(|a| a == "--recording")
        .then_some(75_000_000_000);
    let mut status = published.status.clone();
    status.video = video;
    status.model = device;
    status.message.clear();
    if says.is_none() && status.speed.is_some() {
        status.speed = Some(1.0);
    }
    let release = frontend::update::Found::sample(frontend::update::Version(9, 8, 7));
    let mut update = gui::update::NoticeView::default();
    use frontend::update::Notice;
    match says {
        Some("stopped") => status.stopped = Some("master: double fault at 11a00a4e".into()),
        Some("starting") => {
            let s = Startup::new("Booting to the fast-start mark", "1.8 of 3.6 s guest time");
            status.startup = Some(s.at(0.5));
        }
        Some("update") => update.notice = Notice::Found(release),
        Some("downloading") => {
            update.notice = Notice::Downloading {
                found: release,
                got: 3_100_000,
                total: Some(8_700_000),
            }
        }
        Some("downloaded") => {
            update.notice = Notice::Ready {
                found: release,
                file: "Downloads/emu-xy.zip".into(),
                had: false,
            }
        }
        Some("switch") => {}
        Some(s) => panic!("--says {s}"),
        None => {}
    }
    let devices: Vec<gui::toolbar::DeviceRow> = DEVICES
        .into_iter()
        .map(|m| gui::toolbar::DeviceRow {
            model: m,
            line: match m {
                _ if m == device && !setting_up => "Firmware 1.2.3",
                _ => "No firmware yet",
            }
            .into(),
            here: true,
            current: m == device && state != Some("first-run"),
        })
        .collect();
    let said = gui::strips::Note::default();
    let unit_state = frontend::tx6::State::default();
    let unit_files = Default::default();
    let mut unit_view = gui::unit_view::UnitView::default();
    let mut mapper = frontend::keymap::Mapper::new(KeyMap::default_map(device));
    if let Some((_, _, s)) = &dbg {
        status.paused = s.paused;
        status.breaks.clone_from(&s.breaks);
    }
    editor.model = device;
    let keys_view = editor.view(
        &KeyMap::default_map(device),
        "~/Library/Application Support/emu-xy/keymap.txt",
    );
    let more = args.iter().any(|a| a == "--more");
    if args.iter().any(|a| a == "--busy") {
        mon = Monitor::new();
        busy(&mut mon);
    }
    let ctx = egui::Context::default();
    ctx.set_fonts(gui::fonts());
    let audio_view = if args.iter().any(|a| a == "--spectrum") {
        frontend::settings::AudioView::Spectrum
    } else {
        frontend::settings::AudioView::Waveform
    };
    let menu_bar = args.iter().any(|a| a == "--menu-bar");
    gui::style(&ctx, ui_scale);
    gui::set_theme(&ctx, theme);
    // what fades in is all there
    ctx.all_styles_mut(|s| s.animation_time = 0.0);
    let mut painter = gui::soft::Painter::new();
    let mut view = FaceView::new();
    let help_text = ui::help_lines(&map);
    let storage_on = args.iter().any(|a| a == "--storage");
    let mut storage = storage_on.then(|| made_up_storage(args.iter().any(|a| a == "--changed")));
    let settings = state.map(made_up_settings);
    let tab = if debugging {
        Tab::Debugger
    } else if storage_on {
        Tab::Storage
    } else if keys_on {
        Tab::Keys
    } else {
        Tab::Monitors
    };
    // as the window does: the list of where the time goes grows or shrinks to the room the panel
    // has, a few frames to settle
    let mut where_n = ui::WHERE_MIN;
    let mut picture = (0, 0, Vec::new());
    let mut lay = None;
    let t = std::time::Instant::now();
    for pass in 0..4 {
        let display = match lay {
            Some(l) => ui::DisplayInfo {
                seen: true,
                on: frame.display_on,
                sleeping: frame.sleeping,
                te_pulses: frame.te_pulses,
                madctl: frame.madctl,
                ..ui::DisplayInfo::default()
            }
            .of(&l),
            None => ui::DisplayInfo::default(),
        };
        let c = ui::Context {
            status: &status,
            audio: Some(&audio),
            midi_ins: 1,
            volume: frontend::keymap::DEFAULT_VOLUME,
            display,
            meter: Some(&meter),
        };
        let monitors = ui::panel_with(&c, &mon, where_n).sections;
        let cores = mon.now.cores.iter().zip(&mon.cores);
        let loads: Vec<_> = cores.map(|(c, r)| (ui::capital(&c.name), r.load)).collect();
        let debugger = match &dbg {
            Some((d, v, s)) => d.sections(Some(v), s, &mon.now.watches),
            None => Vec::new(),
        };
        let mut line = dbg.as_ref().map(|d| d.0.line.clone()).unwrap_or_default();
        let note = dbg.as_ref().and_then(|d| d.0.note.clone());
        let mut spare = None;
        picture = gui::soft::render(
            &ctx,
            &mut painter,
            (size.0 as f32, size.1 as f32),
            density,
            // the last pass has the clicks, all else having settled
            match pass {
                3 => clicks.iter().copied().flat_map(click).collect(),
                _ => Vec::new(),
            },
            |ui| {
                let col = face_view::Column {
                    face: &fs,
                    screen: &land,
                    enlarged: (enlarged.0, enlarged.1, &enlarged.2),
                    seq: 1,
                };
                let mut chrome = window::Chrome {
                    status: &status,
                    tab,
                    panel,
                    scale: ui_scale,
                    monitors: &monitors,
                    debugger: &debugger,
                    keys: &keys_view,
                    setup: settings.as_ref(),
                    first: state == Some("first-run"),
                    switch: (says == Some("switch")).then(|| {
                        let mut all = DEVICES.into_iter();
                        all.find(|m| *m != device).expect("another device")
                    }),
                    storage: storage.as_mut(),
                    note: note.as_ref().map(|(n, c)| (n.as_str(), *c)),
                    prompt: "master >",
                    line: &mut line,
                    line_focused: debugging,
                    help: help.then_some(help_text.as_slice()),
                    said: &said,
                    hint: None,
                    devices: &devices,
                    ready: !setting_up,
                    restart_why: None,
                    finish: Default::default(),
                    about: false,
                    switches: window::Switches {
                        orientation: o,
                        zoom,
                        help,
                        ..window::Switches::default()
                    },
                    debugger_to_top: false,
                    startup_elapsed: std::time::Duration::ZERO,
                    live: gui::panel::Live {
                        meter: Some(&meter),
                        audio_view,
                        now_s: None,
                        more,
                    },
                    bar: gui::strips::Bar {
                        loads: if device.on_the_board() { &loads } else { &[] },
                        speed: true,
                        audio: true,
                    },
                    menu_bar,
                    update: &update,
                    unit: (!device.on_the_board()).then(|| gui::unit_panel::UnitPanel {
                        state: &unit_state,
                        files: &unit_files,
                        finish: Default::default(),
                    }),
                };
                if let Some(v) = settings.as_ref().filter(|_| settings_window) {
                    let menus = gui::menu::tree(&window::menu_state(&chrome));
                    let keys = gui::settings::shortcuts(&menus);
                    gui::settings::show(ui, v, &keys, &mut Vec::new());
                    return;
                }
                let points = egui::vec2(size.0 as f32, size.1 as f32);
                let share = gui::size::Share::plain(&window::shows(&chrome), density, points);
                if chrome.unit.is_some() {
                    let shown = gui::unit_view::Shown {
                        finish: Default::default(),
                        keys: None,
                        editing: false,
                        selected: None,
                    };
                    window::frame_beside(
                        ui,
                        &mut chrome,
                        &mut unit_view,
                        shown,
                        &mut mapper,
                        &share,
                    );
                    return;
                }
                let (drawn, l) =
                    window::frame(ui, &mut chrome, &mut view, &col, g, density, &share);
                spare = drawn.spare;
                lay = Some(l);
            },
        );
        if let Some((tb, s, row)) = spare {
            if tb == Tab::Monitors {
                where_n = window::fit(where_n, s, row, ui::WHERE_MIN, ui::WHERE_MAX);
            }
            println!("pass {pass}: {s:.0} points spare, row {row:.0}: where {where_n}");
        }
    }
    let _ = dbg.as_mut();
    let took = t.elapsed();
    let (w, h, buf) = &picture;
    std::fs::write(out, frontend::png::encode_deflated(*w, *h, buf)).expect("write");
    let Some(l) = lay else { return };
    println!(
        "{out}: {w}x{h} pixels ({}x{} points, density {density}), face k {:.3} {:?}, display \
         {:?}; four frames rendered in software in {:.0} ms",
        size.0,
        size.1,
        l.k,
        l.face_wh,
        l.display,
        took.as_secs_f64() * 1e3
    );
    if let Some(c) = crop {
        let at = |v: u32| (v as f32 * density) as u32;
        let (x, y, cw, ch) = (at(c[0]), at(c[1]), at(c[2]), at(c[3]));
        let (cw, ch) = (cw.min(w - x), ch.min(h - y));
        let px: Vec<u32> = (y..y + ch)
            .flat_map(|r| {
                let at = (r * w + x) as usize;
                buf[at..at + cw as usize].to_vec()
            })
            .collect();
        let name = format!("{}-crop.png", out.trim_end_matches(".png"));
        std::fs::write(&name, frontend::png::encode_deflated(cw, ch, &px)).expect("write");
        println!("{name}: {cw}x{ch} pixels from ({x}, {y})");
    }
}

/// A made-up storage listing for `--storage`: a folder of samples open, one selected.
fn made_up_storage(changed: bool) -> gui::storage::StorageView {
    use frontend::storage::{StorageListing, VolumeListing};
    use images::card::{Kind, Listing, Node, Volume};
    let node = |parent, name: &str, kind, size| Node {
        parent,
        name: name.into(),
        kind,
        size,
        mtime: 1_796_120_430,
    };
    let mut v = gui::storage::StorageView::default();
    v.set_listing(StorageListing {
        stored: Some((
            "/Volumes/Disk/Library/Application Support/emu-xy/storage/board-0123456789abcdef.emmc"
                .into(),
            true,
        )),
        changed,
        volumes: vec![
            VolumeListing {
                volume: Volume::Yaffs,
                listing: Ok(Listing {
                    used: 12_000_000,
                    free: 400_000_000,
                    nodes: vec![
                        node(0, "content", Kind::Dir, 0),
                        node(0, "settings.json", Kind::File, 2_100),
                    ],
                    ..Listing::default()
                }),
            },
            VolumeListing {
                volume: Volume::Fat,
                listing: Ok(Listing {
                    used: 40_000_000,
                    free: 3_000_000_000,
                    label: Some("XY".into()),
                    nodes: vec![
                        node(0, "kits", Kind::Dir, 0),
                        node(1, "kick-one.wav", Kind::File, 412_000),
                        node(1, "snare-two.wav", Kind::File, 388_000),
                        node(0, "loops", Kind::Dir, 0),
                    ],
                }),
            },
        ],
    });
    v
}

/// A made-up setup for `--settings` in `state`, its files in a temporary folder.
fn made_up_settings(state: &str) -> gui::settings::SettingsView {
    use frontend::bootsrc::{Desk, Download, Mode, Source};
    use frontend::settings::{Category, Change, Prefs, Settings};
    use frontend::setup::{self, Setup};
    let dir = std::env::temp_dir().join(format!("ui_shot-settings-{}", std::process::id()));
    let fw = dir.join("firmware/1.2.1");
    std::fs::create_dir_all(fw.join("blackfin/bin")).expect("a folder");
    std::fs::create_dir_all(fw.join("blackfin/content")).expect("a folder");
    std::fs::write(fw.join("firmware.version"), "1.2.1").expect("a file");
    std::fs::write(setup::os_ldr(&fw), "").expect("a file");
    if state != "needs" {
        std::fs::write(setup::firmware_bootloader(&fw), "").expect("a file");
    }
    let first = ["first-run", "firmware", "downloading"].contains(&state);
    let category = Category::ALL.into_iter().find(|c| c.name() == state);
    let settings = Settings {
        category: category.unwrap_or_default(),
        ..Settings::default()
    };
    let line = state == "command-line";
    let given = if line {
        vec![Change::Sound(false), Change::AudioDelay(120)]
    } else {
        Vec::new()
    };
    let setup = Setup {
        firmware: (state != "first-run").then(|| fw.clone()),
        ..Setup::default()
    };
    let source = board::boot::BootSource::WaffleBoot;
    let mut desk = Desk::new(
        if line {
            Mode::Board("/boards/os-content.toml".into())
        } else {
            Mode::Setup
        },
        Some(dir.clone()),
        setup,
        Prefs::new(settings, given, None),
        (!first).then_some(&source),
        (!first).then(|| "0.9.59".to_string()),
    );
    let mut download = Download::Idle;
    match state {
        "waiting" => {
            desk.pick(Source::Firmware).1.expect("saved");
            desk.prefs.set(&Change::AudioDelay(120)).expect("set");
        }
        "needs" => desk.pick(Source::Firmware).1.expect("saved"),
        "downloading" => {
            desk.start_after_download(true);
            download = Download::Busy("downloading: 41 of 96 KB (42 %)".into());
        }
        "setup" => {
            let f = dir.join("dumps of my unit/2026-12-01/opxy_flash.bin");
            std::fs::create_dir_all(f.parent().expect("a folder")).expect("a folder");
            std::fs::write(&f, "").expect("a file");
            desk.chose_file(Source::FlashDump, f).expect("saved");
            desk.pick(Source::WaffleBoot).1.expect("saved");
        }
        _ => {}
    }
    let v = gui::settings::SettingsView {
        download,
        midi_open: Some(vec!["Keystation 49".into()]),
        saves: dir.join("saves"),
        home: Some(dir.clone()),
        screenshots: dir.join("Pictures/emu-xy"),
        videos: dir.join("Movies/emu-xy"),
        cli: Some("/Applications/emu-xy.app/Contents/MacOS/emu-xy".into()),
        ..gui::settings::SettingsView::new(desk)
    };
    let _ = std::fs::remove_dir_all(&dir);
    v
}
