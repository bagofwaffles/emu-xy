//! Draws the unit to a PNG file.
//!
//!     shot [silver|black|FILE.svg] [width=1200] [ground=RRGGBB] [SETTING...] OUT.png
//!
//! Settings, each the unit's state from there on: `knob=V`, `knob-R-T=V`, `fader=V`,
//! `fader-T=V` (0 to 255), `hold=NAME` (track-1 ... track-6, encoder, fx-1, fx-2, shift, aux,
//! cue), `encoder=COUNTS`, `dot-T-N=R,G`, `track-dot-T=R,G,B`, `side=R,G,B` (as the drivers are
//! sent them), `display=FILE` (64 lines of 48 characters, a space or a point is dark),
//! `contrast=V`, `off` (the display), `power=0`, `adapter=0`, `demo` (a bit of everything), and
//! `times` (how long drawing takes, printed).

use std::time::Instant;

use tx6_face::face::{Face, Look, DOTS, KNOB_ROWS, TRACKS};
use tx6_face::{png, Finish};

const HOLD: [&str; 6] = ["encoder", "fx-1", "fx-2", "shift", "aux", "cue"];

fn main() {
    if let Err(e) = run(std::env::args().skip(1).collect()) {
        eprintln!("shot: {e}");
        std::process::exit(1);
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    let mut face = None;
    let mut look = Look {
        power: true,
        ..Look::default()
    };
    let (mut width, mut ground, mut out, mut times) = (1200, None, None, false);
    for a in args {
        let (name, v) = a.split_once('=').unwrap_or((&a, ""));
        match name {
            "silver" => face = Some(Face::new(Finish::Silver)),
            "black" => face = Some(Face::new(Finish::Black)),
            "width" => width = number(v)?,
            "ground" => ground = Some(u32::from_str_radix(v, 16).map_err(|e| e.to_string())?),
            "times" => times = true,
            _ if name.ends_with(".svg") => {
                let svg = std::fs::read_to_string(name).map_err(|e| format!("{name}: {e}"))?;
                let t = Instant::now();
                face = Some(Face::from_svg(&svg)?);
                println!("read in {:.1} ms", ms(t));
            }
            _ if name.ends_with(".png") => out = Some(name.to_string()),
            _ => set(&mut look, name, v)?,
        }
    }
    let mut face = face.unwrap_or_else(|| Face::new(Finish::Silver));
    if times {
        measure(&mut face, width, &look);
    }
    let mut p = face.render(width, &look).clone();
    if let Some(g) = ground {
        p = p.on(g);
    }
    if let Some(out) = out {
        std::fs::write(&out, png::encode(&p)).map_err(|e| format!("{out}: {e}"))?;
    }
    Ok(())
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

fn number<T: std::str::FromStr>(v: &str) -> Result<T, String> {
    v.parse().map_err(|_| format!("not a number: {v:?}"))
}

fn numbers<const N: usize>(v: &str) -> Result<[u8; N], String> {
    let all: Result<Vec<u8>, String> = v.split(',').map(number).collect();
    all?.try_into()
        .map_err(|_| format!("not {N} numbers: {v:?}"))
}

fn set(l: &mut Look, name: &str, v: &str) -> Result<(), String> {
    let part = |prefix: &str| -> Option<Vec<usize>> {
        let rest = name.strip_prefix(prefix)?;
        rest.split('-')
            .map(|n| n.parse::<usize>().ok()?.checked_sub(1))
            .collect()
    };
    let unknown = || format!("unknown setting {name:?}");
    match name {
        "knob" => l.knob = [[number(v)?; TRACKS]; KNOB_ROWS],
        "fader" => l.fader = [number(v)?; TRACKS],
        "encoder" => l.encoder = number(v)?,
        "side" => l.side = numbers(v)?,
        "contrast" => l.contrast = number(v)?,
        "off" => l.display_on = false,
        "power" => l.power = v != "0",
        "adapter" => l.adapter = v != "0",
        "demo" => demo(l),
        "display" => {
            let text = std::fs::read_to_string(v).map_err(|e| format!("{v}: {e}"))?;
            l.display_on = true;
            for (row, line) in l.pixel.iter_mut().zip(text.lines()) {
                for (p, c) in row.iter_mut().zip(line.chars()) {
                    *p = u8::from(c != ' ' && c != '.');
                }
            }
        }
        "hold" => {
            let track = v
                .strip_prefix("track-")
                .and_then(|n| n.parse::<usize>().ok());
            let i = match track {
                Some(t @ 1..=TRACKS) => t - 1,
                _ => 6 + HOLD.iter().position(|h| *h == v).ok_or_else(unknown)?,
            };
            l.held[i] = true;
        }
        _ => {
            if let Some([r @ 0..KNOB_ROWS, t @ 0..TRACKS]) = part("knob-").as_deref() {
                l.knob[*r][*t] = number(v)?;
            } else if let Some([t @ 0..TRACKS]) = part("fader-").as_deref() {
                l.fader[*t] = number(v)?;
            } else if let Some([t @ 0..TRACKS, n @ 0..DOTS]) = part("dot-").as_deref() {
                l.row[*t][*n] = numbers(v)?;
            } else if let Some([t @ 0..TRACKS]) = part("track-dot-").as_deref() {
                l.track[*t] = numbers(v)?;
            } else {
                return Err(unknown());
            }
        }
    }
    Ok(())
}

/// Something of everything: meters at six levels, knobs and faders all over, a full display.
fn demo(l: &mut Look) {
    let color = [[47, 17], [30, 30], [0, 58], [0, 58], [0, 58]];
    for t in 0..TRACKS {
        for r in 0..KNOB_ROWS {
            l.knob[r][t] = (20 + 47 * t + 60 * r).min(255) as u8;
        }
        l.fader[t] = (t * 51) as u8;
        for (n, c) in color.iter().enumerate() {
            l.row[t][n] = if t + n >= 5 { *c } else { [0, 0] };
        }
    }
    l.row[4][0] = [0, 0];
    l.row[4][1] = [6, 6];
    l.track = [
        [0; 3],
        [58, 0, 0],
        [0, 58, 0],
        [0, 0, 255],
        [0; 3],
        [58, 0, 0],
    ];
    l.side = [0, 200, 0];
    l.display_on = true;
    l.contrast = 136;
    l.held[2] = true;
    for (y, row) in l.pixel.iter_mut().enumerate() {
        for (x, p) in row.iter_mut().enumerate() {
            let frame = x == 0 || y == 0 || x == 47 || y == 63;
            let bar = (6..14).contains(&y) && (4..44).contains(&x);
            let checks = (18..34).contains(&y) && (4..44).contains(&x) && (x + y) % 2 == 0;
            let steps = (38..60).contains(&y) && (4..44).contains(&x) && 60 - y <= (x - 3) / 2;
            *p = u8::from(frame || bar || checks || steps);
        }
    }
}

/// Print how long the still picture and each kind of change take.
fn measure(face: &mut Face, width: u32, look: &Look) {
    let t = Instant::now();
    face.render(width, look);
    println!("first picture, {width} pixels wide: {:.1} ms", ms(t));
    let mut look = look.clone();
    let mut time = |name: &str, change: &dyn Fn(&mut Look, usize)| {
        const TIMES: usize = 50;
        let t = Instant::now();
        for i in 0..TIMES {
            change(&mut look, i);
            face.render(width, &look);
        }
        println!("{name}: {:.2} ms", ms(t) / TIMES as f64);
    };
    time("one knob", &|l, i| l.knob[1][2] = i as u8 * 5);
    time("one fader", &|l, i| l.fader[3] = i as u8 * 5);
    time("one dot", &|l, i| l.row[0][0] = [0, i as u8 + 1]);
    time("a button", &|l, i| l.held[1] = i % 2 == 0);
    time("fx-1", &|l, i| l.held[7] = i % 2 == 0);
    time("shift", &|l, i| l.held[9] = i % 2 == 0);
    time("the encoder", &|l, i| l.encoder += 26 + i as i32);
    time("the display", &|l, i| {
        l.display_on = true;
        l.pixel[i % 64] = [(i % 2) as u8; 48];
    });
    time("the adapter", &|l, i| l.adapter = i % 2 == 0);
    time("the power switch", &|l, i| l.power = i % 2 == 0);
    time("all dots and the display", &|l, i| {
        l.row = [[[0, i as u8 + 1]; DOTS]; TRACKS];
        l.pixel[i % 64] = [(i % 2) as u8; 48];
    });
    time("everything", &|l, i| {
        l.knob = [[i as u8 * 5; TRACKS]; KNOB_ROWS];
        l.fader = [i as u8 * 5; TRACKS];
        l.row = [[[0, i as u8 + 1]; DOTS]; TRACKS];
        l.held = [i % 2 == 0; 12];
        l.encoder += 26;
        l.contrast = i as u8;
    });
}
