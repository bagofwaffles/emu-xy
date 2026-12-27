//! The two drawings of the unit, drawn small so that it is quick.

use tx6_face::face::{Control, Look, AUX, CUE, FX_1, FX_2, SHIFT};
use tx6_face::{Face, Finish, Picture};

const WIDTH: u32 = 600;

/// The columns of the tracks and the rows of the knobs, as the photos have them.
const COLUMNS: [f32; 6] = [1307.0, 1523.0, 1738.0, 1954.0, 2170.0, 2386.0];
const ROWS: [f32; 3] = [1014.0, 1338.0, 1662.0];

/// The mean colour round a point of the drawing, of a square `size` pixels wide.
fn round(p: &Picture, x: f32, y: f32, size: u32) -> [i32; 3] {
    let k = WIDTH as f32 / 1990.0;
    let (x, y) = (((x - 1010.0) * k) as u32, ((y - 535.0) * k) as u32);
    let mut sum = [0i32; 3];
    for j in 0..size {
        for i in 0..size {
            let c = p.at(x + i - size / 2, y + j - size / 2);
            (0..3).for_each(|n| sum[n] += i32::from(c[n]));
        }
    }
    sum.map(|v| v / (size * size) as i32)
}

#[test]
fn every_control_is_where_the_photos_have_it() {
    for finish in Finish::ALL {
        let f = Face::new(finish);
        assert_eq!(f.height(1200), 1827);
        for (track, x) in COLUMNS.into_iter().enumerate() {
            for (row, y) in ROWS.into_iter().enumerate() {
                assert_eq!(f.hit(x, y), Some(Control::Knob { row, track }));
                assert_eq!(f.hit(x + 60.0, y), Some(Control::Knob { row, track }));
            }
            for y in [2070.0, 2300.0, 2675.0] {
                assert_eq!(f.hit(x, y), Some(Control::Fader(track)));
            }
            assert_eq!(f.hit(x, 2946.0), Some(Control::Button(track)));
            assert_eq!(f.hit(x + 108.0, 2300.0), None);
            assert!(f.fader_at(track, 2661.0) <= 1 && f.fader_at(track, 2080.0) == 255);
        }
        for (at, control) in [
            ((2702.0, 1660.0), Control::Encoder),
            ((2702.0, 2193.0), Control::Button(FX_1)),
            ((2702.0, 2550.0), Control::Button(FX_2)),
            ((2702.0, 2946.0), Control::Button(SHIFT)),
            ((1631.0, 3170.0), Control::Button(AUX)),
            ((1847.0, 3170.0), Control::Button(CUE)),
            ((2703.0, 3360.0), Control::Main),
            ((1105.0, 2660.0), Control::Power),
        ] {
            assert_eq!(f.hit(at.0, at.1), Some(control), "{finish:?}");
        }
        assert_eq!(f.hit(2702.0, 1150.0), None, "the display");
    }
}

#[test]
fn a_unit_that_is_off_looks_off() {
    for finish in Finish::ALL {
        let mut f = Face::new(finish);
        let off = f.render(WIDTH, &Look::default()).clone();
        // all of the display is dark
        for (x, y) in [
            (2600.0, 1010.0),
            (2702.0, 1150.0),
            (2800.0, 1010.0),
            (2620.0, 1300.0),
        ] {
            let c = round(&off, x, y, 9);
            assert!(c.iter().all(|&v| v < 24), "{finish:?} {x} {y} {c:?}");
        }
        // no dot has a colour
        for x in COLUMNS {
            for y in [1791.0, 1834.0, 1877.0, 1920.0, 1963.0, 2774.0] {
                let c = round(&off, x, y, 3);
                let (least, most) = (c.iter().min().unwrap(), c.iter().max().unwrap());
                assert!(most - least < 12, "{finish:?} {x} {y} {c:?}");
            }
        }
    }
}

#[test]
fn every_light_shines_at_its_place() {
    for finish in Finish::ALL {
        let mut f = Face::new(finish);
        for (t, x) in COLUMNS.into_iter().enumerate() {
            let mut look = Look::default();
            for (n, y) in [1791.0, 1834.0, 1877.0, 1920.0, 1963.0]
                .into_iter()
                .enumerate()
            {
                look.row = Default::default();
                look.row[t][n] = [0, 58];
                let c = round(f.render(WIDTH, &look), x, y, 3);
                assert!(c[1] > c[0] + 60 && c[1] > c[2] + 60, "{finish:?} {c:?}");
            }
            look.track[t] = [0, 0, 255];
            let c = round(f.render(WIDTH, &look), x, 2774.0, 3);
            assert!(c[2] > c[0] + 60, "{finish:?} {c:?}");
        }
        let look = Look {
            display_on: true,
            contrast: 255,
            pixel: [[1; 48]; 64],
            ..Look::default()
        };
        let c = round(f.render(WIDTH, &look), 2702.0, 1150.0, 40);
        assert!(c.iter().all(|&v| v > 170), "{finish:?} {c:?}");
    }
}

/// Where the middle of a fader's cap is at the top of its way.
fn top(f: &Face, track: usize) -> f32 {
    let least = (0..2000).find(|i| f.fader_at(track, 2661.0 - *i as f32 / 2.0) == 255);
    // the value is 255 from half a step before the end on
    2661.0 - least.expect("a way to the top") as f32 / 2.0 - 1.0
}

#[test]
fn a_faders_cap_is_whole_at_both_ends() {
    for finish in Finish::ALL {
        let mut f = Face::new(finish);
        let low = f.render(WIDTH, &Look::default()).clone();
        let look = Look {
            fader: [255; 6],
            ..Look::default()
        };
        let high = f.render(WIDTH, &look).clone();
        for (track, x) in COLUMNS.into_iter().enumerate() {
            let top = top(&f, track);
            for (dx, dy) in [(0.0, 0.0), (-15.0, -15.0), (15.0, -15.0), (0.0, -20.0)] {
                let a = round(&low, x + dx, 2660.0 + dy, 3);
                let b = round(&high, x + dx, top + dy, 3);
                let near = a.iter().zip(&b).all(|(a, b)| (a - b).abs() < 25);
                assert!(near, "{finish:?} {x} {dx} {dy}: {a:?} {b:?}");
            }
            // above the slot there is only metal
            let c = round(&high, x, 2020.0, 3);
            let metal = round(&high, x + 60.0, 2020.0, 3);
            assert!((c[0] - metal[0]).abs() < 12, "{finish:?} {c:?} {metal:?}");
        }
    }
}

#[test]
fn a_change_draws_the_same_as_a_new_start() {
    let mut look = Look::default();
    let mut f = Face::new(Finish::Silver);
    f.render(WIDTH, &look);
    look.knob = [[0, 40, 90, 140, 200, 255]; 3];
    look.fader = [255, 0, 30, 250, 128, 70];
    look.held = [true; 12];
    look.encoder = 700;
    look.row = [[[30, 30]; 5]; 6];
    look.power = true;
    let now = f.render(WIDTH, &look).clone();
    let mut other = Face::new(Finish::Silver);
    let fresh = other.render(WIDTH, &look);
    let far = |(a, b): (&[u8; 4], &[u8; 4])| a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 1);
    let far = now
        .pixels
        .iter()
        .zip(&fresh.pixels)
        .filter(|&p| far(p))
        .count();
    assert_eq!(far, 0);
}
