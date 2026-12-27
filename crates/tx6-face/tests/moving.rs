//! The moving and shining parts, on a small drawing whose every place is known.

use tx6_face::face::{Control, Face, Look, AUX, CUE, ENCODER, FX_1, SHIFT};
use tx6_face::picture::Picture;

/// A unit 400 by 600: tracks 50 apart from x = 40; rows of knobs at 50, 100 and 150; dots from
/// 200 on 15 apart; faders from 300 to 400; the dots of the buttons at 430, the buttons at 460.
/// The right column at x = 350.
fn drawing() -> String {
    let mut s = String::from(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 400 600\"><defs>\
         <filter id=\"soft\" x=\"-1\" y=\"-1\" width=\"3\" height=\"3\"><feGaussianBlur stdDeviation=\"3\"/></filter></defs>\
         <g id=\"power\"><rect id=\"power-slide\" x=\"2\" y=\"300\" width=\"10\" height=\"30\" fill=\"#ffffff\" data-travel=\"20\"/></g>\
         <rect id=\"body\" x=\"12\" y=\"10\" width=\"376\" height=\"500\" fill=\"#808080\"/>",
    );
    for t in 1..=6 {
        let x = 50 * t - 10;
        for r in 1..=3 {
            let y = 50 * r;
            s += &format!(
                "<g id=\"knob-{r}-{t}\"><circle cx=\"{}\" cy=\"{}\" r=\"15\" opacity=\"0.5\" filter=\"url(#soft)\"/>\
                 <g id=\"knob-{r}-{t}-turn\"><circle cx=\"{x}\" cy=\"{y}\" r=\"15\" fill=\"#c0c0c0\"/>\
                 <rect x=\"{}\" y=\"{}\" width=\"4\" height=\"10\" fill=\"#ff0000\"/></g></g>",
                x + 5, y + 5, x - 2, y - 14
            );
        }
        for n in 1..=5 {
            let y = 185 + 15 * n;
            s += &format!(
                "<circle id=\"dot-{t}-{n}\" cx=\"{x}\" cy=\"{y}\" r=\"3\" fill=\"#606060\"/>"
            );
        }
        s += &format!(
            "<g id=\"fader-{t}\" data-travel=\"-80\"><rect x=\"{}\" y=\"300\" width=\"20\" height=\"100\" fill=\"#000000\"/>\
             <g id=\"fader-{t}-cap\"><circle cx=\"{x}\" cy=\"390\" r=\"8\" fill=\"#00ff00\"/></g></g>\
             <circle id=\"track-dot-{t}\" cx=\"{x}\" cy=\"430\" r=\"3\" fill=\"#606060\"/>",
            x - 10
        );
        s += &button(&format!("track-{t}"), x, 460, 20, 30);
    }
    s += "<rect id=\"display\" x=\"320\" y=\"20\" width=\"60\" height=\"76\" fill=\"#101014\"/>\
          <rect id=\"display-pixels\" x=\"326\" y=\"26\" width=\"48\" height=\"64\" fill=\"none\"/>\
          <g id=\"encoder\"><g id=\"encoder-turn\" transform=\"translate(350 150)\"><circle r=\"20\" fill=\"#e0e0e0\"/>\
          <rect x=\"-2\" y=\"-19\" width=\"4\" height=\"10\" fill=\"#0000ff\"/></g></g>";
    s += &button("fx-1", 350, 230, 40, 40);
    s += &button("fx-2", 350, 290, 40, 40);
    s += &button("shift", 350, 460, 50, 30);
    s += &button("aux", 150, 520, 20, 10);
    s += &button("cue", 200, 520, 20, 10);
    s += "<g id=\"main\"><rect x=\"320\" y=\"512\" width=\"60\" height=\"60\" fill=\"#a0a0a0\"/></g></svg>";
    s
}

fn button(id: &str, x: i32, y: i32, w: i32, h: i32) -> String {
    let (x0, y0) = (x - w / 2, y - h / 2);
    format!(
        "<g id=\"{id}\"><rect x=\"{}\" y=\"{}\" width=\"{w}\" height=\"{h}\" filter=\"url(#soft)\"/>\
         <g id=\"{id}-cap\"><rect x=\"{x0}\" y=\"{y0}\" width=\"{w}\" height=\"{h}\" fill=\"#d0d0d0\"/></g></g>",
        x0 + 6,
        y0 + 6
    )
}

fn face() -> Face {
    Face::from_svg(&drawing()).unwrap()
}

/// The picture at 2 pixels to a unit, and the colour at a point of the drawing.
fn shot(f: &mut Face, look: &Look) -> Picture {
    f.render(800, look).clone()
}

fn at(p: &Picture, x: f32, y: f32) -> [u8; 4] {
    p.at((x * 2.0) as u32, (y * 2.0) as u32)
}

fn red(c: [u8; 4]) -> bool {
    c[0] > 200 && c[1] < 60 && c[2] < 60
}

#[test]
fn a_change_draws_the_same_as_a_new_start() {
    let mut f = face();
    let mut look = Look::default();
    shot(&mut f, &look);
    let mut step = |change: &dyn Fn(&mut Look)| {
        change(&mut look);
        let now = shot(&mut f, &look);
        let fresh = shot(&mut face(), &look);
        // where two cells meet, the last bit of a number may round to the next colour
        let mut other = 0;
        for (a, b) in now.pixels.iter().zip(&fresh.pixels) {
            assert!(
                a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 1),
                "{a:?} {b:?}"
            );
            other += usize::from(a != b);
        }
        assert!(other < 500, "{other} of {}", now.pixels.len());
    };
    step(&|l| l.knob[1][2] = 3);
    step(&|l| l.fader = [255, 1, 90, 0, 128, 254]);
    step(&|l| l.held = [true; 12]);
    step(&|l| l.row[0] = [[0, 58], [0, 58], [0, 30], [30, 30], [47, 17]]);
    step(&|l| l.row[0][2] = [0, 0]);
    step(&|l| {
        l.display_on = true;
        l.pixel[10] = [1; 48];
    });
    step(&|l| l.contrast = 20);
    step(&|l| l.encoder = -100);
    step(&|l| l.held = [false; 12]);
    step(&|l| l.adapter = false);
    step(&|l| {
        l.side = [0, 200, 0];
        l.power = true;
    });
    step(&|l| *l = Look::default());
}

#[test]
fn only_what_changes_is_drawn() {
    let mut f = face();
    let mut look = Look::default();
    let before = shot(&mut f, &look);
    assert_eq!(f.changed(), [before.area()]);
    shot(&mut f, &look);
    assert!(f.changed().is_empty());
    look.knob[0][0] = 0;
    let after = shot(&mut f, &look);
    let [cell] = f.changed() else {
        panic!("{:?}", f.changed());
    };
    // the knob is 30 units wide: 60 pixels and an edge
    assert!((60..=66).contains(&cell.width()) && (60..=66).contains(&cell.height()));
    for y in 0..before.height {
        for x in 0..before.width {
            let inside = (cell.x0..cell.x1).contains(&(x as i32))
                && (cell.y0..cell.y1).contains(&(y as i32));
            assert!(inside || before.at(x, y) == after.at(x, y));
        }
    }
    assert!(before != after);
}

#[test]
fn knobs_turn_from_lower_left_to_lower_right() {
    let mut f = face();
    let mut look = Look::default();
    look.knob[0][0] = 0;
    look.knob[0][1] = 255;
    look.knob[1][0] = 64;
    let p = shot(&mut f, &look);
    // the slot's middle is 9 from the centre
    let slot = |x: f32, y: f32, deg: f32| {
        let (s, c) = deg.to_radians().sin_cos();
        at(&p, x + 9.0 * s, y - 9.0 * c)
    };
    assert!(red(slot(40.0, 50.0, -150.0)));
    assert!(red(slot(90.0, 50.0, 150.0)));
    assert!(red(slot(40.0, 100.0, 64.0 / 255.0 * 300.0 - 150.0)));
    assert!(red(slot(140.0, 50.0, 0.6)), "in the middle it points up");
    assert!(!red(slot(40.0, 50.0, 0.0)));
}

#[test]
fn faders_go_all_the_way_up() {
    let mut f = face();
    let look = Look {
        fader: [0, 255, 128, 0, 0, 0],
        ..Look::default()
    };
    let p = shot(&mut f, &look);
    let green = |x: f32, y: f32| at(&p, x, y) == [0, 255, 0, 255];
    assert!(green(40.0, 390.0) && !green(40.0, 310.0));
    assert!(green(90.0, 310.0) && !green(90.0, 390.0));
    assert!(green(140.0, 390.0 - 80.0 * 128.0 / 255.0));
    assert_eq!(f.fader_at(0, 390.0), 0);
    assert_eq!(f.fader_at(0, 310.0), 255);
    assert_eq!(f.fader_at(0, 350.0), 128);
    assert_eq!(f.fader_at(0, 0.0), 255);
    assert_eq!(f.fader_at(0, 500.0), 0);
}

#[test]
fn a_held_button_is_smaller_and_darker_and_its_shadow_shorter() {
    let mut f = face();
    let up = shot(&mut f, &Look::default());
    let mut look = Look::default();
    look.held[2] = true;
    let down = shot(&mut f, &look);
    // track 3 is at 140, 460, 20 by 30
    assert_eq!(at(&up, 140.0, 460.0), [208, 208, 208, 255]);
    let cap = at(&down, 140.0, 460.0)[0];
    assert!((180..200).contains(&cap), "{cap}");
    let edge = |p: &Picture| at(p, 130.2, 460.0)[0];
    assert!(
        edge(&up) > 200 && edge(&down) < 160,
        "{} {}",
        edge(&up),
        edge(&down)
    );
    let shadow = |p: &Picture| at(p, 154.0, 470.0)[0];
    assert!(
        shadow(&up) + 20 < shadow(&down),
        "{} {}",
        shadow(&up),
        shadow(&down)
    );
    assert_eq!(at(&up, 190.0, 460.0), at(&down, 190.0, 460.0));
}

#[test]
fn a_button_in_the_edge_goes_in() {
    let mut f = face();
    let up = shot(&mut f, &Look::default());
    let mut look = Look::default();
    look.held[AUX] = true;
    let down = shot(&mut f, &look);
    // aux is at 150, 520, 20 by 10: it goes in by 3
    assert_eq!(at(&up, 150.0, 524.0), [208, 208, 208, 255]);
    assert_eq!(at(&up, 150.0, 513.0)[0], 0);
    assert_eq!(at(&down, 150.0, 513.0), [208, 208, 208, 255]);
    assert_ne!(at(&down, 150.0, 524.0), [208, 208, 208, 255]);
}

#[test]
fn the_encoder_turns_with_its_counts() {
    let mut f = face();
    let blue = |p: &Picture, x: f32, y: f32| at(p, x, y)[2] > 240 && at(p, x, y)[0] < 40;
    let p = shot(&mut f, &Look::default());
    assert!(blue(&p, 350.0, 136.0));
    let quarter = Look {
        encoder: 256 + 5 * 1024,
        ..Look::default()
    };
    let p = shot(&mut f, &quarter);
    assert!(blue(&p, 364.0, 150.0) && !blue(&p, 350.0, 136.0));
    let back = Look {
        encoder: -256,
        ..Look::default()
    };
    let p = shot(&mut f, &back);
    assert!(blue(&p, 336.0, 150.0));
}

#[test]
fn dots_glow_and_go_dark_again() {
    let mut f = face();
    let dark = shot(&mut f, &Look::default());
    assert_eq!(at(&dark, 40.0, 200.0), [96, 96, 96, 255]);
    let mut look = Look::default();
    look.row[0][0] = [0, 58];
    look.row[1][0] = [58, 0];
    look.row[2][0] = [30, 30];
    look.row[3][0] = [0, 4];
    look.track[0] = [0, 0, 255];
    let p = shot(&mut f, &look);
    // at the edge of a dot its colour is purest
    let [r, g, b, _] = at(&p, 42.0, 200.0);
    assert!(g > 230 && r < 180 && b < 180, "{r} {g} {b}");
    let [r, g, b, _] = at(&p, 92.0, 200.0);
    assert!(r > 240 && g < 170 && b < 170, "{r} {g} {b}");
    let [r, g, b, _] = at(&p, 142.0, 200.0);
    assert!(r > 240 && g > 140 && g < 230 && b < 160, "{r} {g} {b}");
    let [r, g, b, _] = at(&p, 42.0, 430.0);
    assert!(b > 240 && r < 190 && g < 200, "{r} {g} {b}");
    // the lowest level can be seen, and is much darker
    let (low, full) = (at(&p, 190.0, 200.0), at(&p, 40.0, 200.0));
    assert!(low[1] > 110 && low[1] < full[1] - 40, "{low:?} {full:?}");
    // the shine: 8 from the middle there is some, 15 away none
    let there = at(&p, 48.0, 200.0);
    assert!(there[1] > there[0] + 8, "{there:?}");
    assert_eq!(at(&p, 55.5, 200.0), [128, 128, 128, 255]);
    let again = shot(&mut f, &Look::default());
    assert!(again == dark);
}

#[test]
fn the_display_shows_its_pixels() {
    let mut f = face();
    let mut look = Look::default();
    look.pixel[0][0] = 1;
    look.pixel[63][47] = 1;
    look.pixel[20][10] = 1;
    let off = shot(&mut f, &look);
    assert_eq!(at(&off, 326.5, 26.5), [16, 16, 20, 255]);
    look.display_on = true;
    look.contrast = 255;
    // large, so that a pixel of 1 unit is 10 wide
    let p = f.render(4000, &look).clone();
    let at = |x: f32, y: f32| p.at((x * 10.0) as u32, (y * 10.0) as u32);
    for (x, y) in [(326.5, 26.5), (373.5, 89.5), (336.5, 46.5)] {
        let c = at(x, y);
        assert!(c[0] > 225 && c[2] >= c[0], "{c:?}");
    }
    // the ones beside them stay dark
    for (x, y) in [(328.5, 26.5), (373.5, 87.5), (335.5, 48.5)] {
        let c = at(x, y);
        assert!(c[0] < 40, "{c:?}");
    }
    // dimmer at a lower contrast, dark when it is off or all are out
    look.contrast = 23;
    let dim = f.render(4000, &look).at(3265, 265);
    assert!(dim[0] > 90 && dim[0] < 160, "{dim:?}");
    look.pixel = [[0; 48]; 64];
    assert_eq!(f.render(4000, &look).at(3265, 265), [16, 16, 20, 255]);
}

#[test]
fn the_adapter_and_the_power_switch() {
    let mut f = face();
    let mut look = Look::default();
    let p = shot(&mut f, &look);
    assert_eq!(at(&p, 350.0, 540.0), [160, 160, 160, 255]);
    // off: down by 20 from where it is drawn
    assert_eq!(at(&p, 6.0, 305.0), [0; 4]);
    assert_eq!(at(&p, 6.0, 345.0), [255; 4]);
    look.adapter = false;
    look.power = true;
    let p = shot(&mut f, &look);
    assert_eq!(at(&p, 350.0, 540.0), [0; 4]);
    assert_eq!(at(&p, 6.0, 305.0), [255; 4]);
    assert_eq!(at(&p, 6.0, 345.0), [0; 4]);
}

#[test]
fn a_point_is_the_control_under_it() {
    let f = face();
    let knob = |row, track| Some(Control::Knob { row, track });
    assert_eq!(f.hit(40.0, 50.0), knob(0, 0));
    assert_eq!(f.hit(290.0, 150.0), knob(2, 5));
    assert_eq!(f.hit(190.0, 310.0), Some(Control::Fader(3)));
    assert_eq!(f.hit(190.0, 399.0), Some(Control::Fader(3)));
    assert_eq!(f.hit(40.0, 460.0), Some(Control::Button(0)));
    assert_eq!(f.hit(350.0, 150.0), Some(Control::Encoder));
    assert_eq!(f.hit(350.0, 230.0), Some(Control::Button(FX_1)));
    assert_eq!(f.hit(350.0, 460.0), Some(Control::Button(SHIFT)));
    assert_eq!(f.hit(150.0, 520.0), Some(Control::Button(AUX)));
    assert_eq!(f.hit(200.0, 520.0), Some(Control::Button(CUE)));
    assert_eq!(f.hit(6.0, 310.0), Some(Control::Power));
    assert_eq!(f.hit(350.0, 560.0), Some(Control::Main));
    assert_eq!(f.hit(350.0, 60.0), None);
    assert_eq!(f.point(800, 80.0, 100.0), (40.0, 50.0));
    assert!(f.place(Control::Encoder).is_some());
    assert_ne!(ENCODER, FX_1);
}

#[test]
fn a_drawing_without_a_part_is_an_error_that_names_it() {
    let error = |from: &str, to: &str| match Face::from_svg(&drawing().replace(from, to)) {
        Ok(_) => panic!("{to} was taken"),
        Err(e) => e,
    };
    assert!(error("knob-2-3-turn", "knob").contains("no knob-2-3-turn"));
    assert!(error("shift-cap", "cap").contains("no shift-cap"));
    assert!(error("data-travel=\"-80\"", "").contains("data-travel"));
    let e = error("<g id=\"fader-2\"", "<g opacity=\"0.5\" id=\"fader-2\"");
    assert!(e.contains("fader-2-cap") && e.contains("opacity"), "{e}");
}

/// The same unit with its parts made as the real drawing makes them: groups with their own
/// units, shades that fade out from their middle, and only what must move in what moves.
fn real() -> String {
    let mut s = drawing();
    let mut swap = |from: &str, to: String| {
        assert_eq!(s.matches(from).count(), 1, "{from}");
        s = s.replacen(from, &to, 1);
    };
    swap(
        "<defs>",
        "<defs><radialGradient id=\"fade\"><stop offset=\"0\" stop-color=\"#000000\" stop-opacity=\"0.6\"/>\
         <stop offset=\"1\" stop-color=\"#000000\" stop-opacity=\"0\"/></radialGradient>\
         <linearGradient id=\"across\" gradientUnits=\"userSpaceOnUse\" x1=\"-20\" y1=\"0\" x2=\"20\" y2=\"0\">\
         <stop offset=\"0\" stop-color=\"#ffffff\"/><stop offset=\"1\" stop-color=\"#000000\"/></linearGradient>"
            .into(),
    );
    // a knob whose mark alone turns, with a shade far off and one ridge that sticks out
    swap(
        "<g id=\"knob-1-1-turn\"><circle cx=\"40\" cy=\"50\" r=\"15\" fill=\"#c0c0c0\"/>\
                 <rect x=\"38\" y=\"36\" width=\"4\" height=\"10\" fill=\"#ff0000\"/></g>",
        "<g transform=\"translate(40 50)\"><circle cx=\"12\" cy=\"9\" r=\"25\" fill=\"url(#fade)\"/>\
         <circle r=\"15\" fill=\"#c0c0c0\"/><rect x=\"14\" y=\"-1\" width=\"2\" height=\"2\" fill=\"#c0c0c0\"/></g>"
            .into(),
    );
    let old = "<g id=\"knob-1-1\"><circle cx=\"45\" cy=\"55\" r=\"15\" opacity=\"0.5\" filter=\"url(#soft)\"/>\
                 <g transform=\"translate(40 50)\">";
    swap(
        old,
        "<g id=\"knob-1-1\" transform=\"translate(40 50)\"><g>".into(),
    );
    swap(
        "<rect x=\"14\" y=\"-1\" width=\"2\" height=\"2\" fill=\"#c0c0c0\"/></g>",
        "<rect x=\"14\" y=\"-1\" width=\"2\" height=\"2\" fill=\"#c0c0c0\"/></g>\
         <g id=\"knob-1-1-turn\"><rect x=\"-2\" y=\"-14\" width=\"4\" height=\"10\" fill=\"#ff0000\"/></g>"
            .into(),
    );
    // a fader with a carrier in the slot, seen above the cap
    swap(
        "<g id=\"fader-1-cap\">",
        "<g id=\"fader-1-cap\"><circle cx=\"44\" cy=\"394\" r=\"20\" fill=\"url(#fade)\"/>\
         <rect x=\"34\" y=\"365\" width=\"12\" height=\"25\" fill=\"#ff0000\"/>"
            .into(),
    );
    // an encoder with ridges that turn round a smooth cap, both lit from the left
    swap(
        "<circle r=\"20\" fill=\"#e0e0e0\"/>\
          <rect x=\"-2\" y=\"-19\" width=\"4\" height=\"10\" fill=\"#0000ff\"/></g>",
        "<rect x=\"-2\" y=\"-20\" width=\"4\" height=\"40\" fill=\"url(#across)\"/>\
         <g id=\"encoder-cap\"><circle r=\"14\" fill=\"url(#across)\"/></g></g>"
            .into(),
    );
    // a display with something on it, whose pixels go beyond the round glass
    swap(
        "<rect id=\"display-pixels\" x=\"326\" y=\"26\" width=\"48\" height=\"64\" fill=\"none\"/>",
        "<rect id=\"glass\" x=\"322\" y=\"22\" width=\"56\" height=\"72\" rx=\"10\" fill=\"#d0e0f0\"/>\
         <g id=\"home\"><rect x=\"330\" y=\"30\" width=\"30\" height=\"30\" fill=\"#ff0000\"/></g>\
         <rect id=\"display-pixels\" x=\"320\" y=\"18\" width=\"60\" height=\"80\" fill=\"none\"/>"
            .into(),
    );
    s
}

#[test]
fn a_mark_turns_round_its_knob() {
    let mut f = Face::from_svg(&real()).unwrap();
    let mut look = Look::default();
    let p = shot(&mut f, &look);
    assert!(red(at(&p, 40.0, 41.0)));
    look.knob[0][0] = 0;
    let p = shot(&mut f, &look);
    assert!(red(at(&p, 40.0 - 9.0 * 0.5, 50.0 + 9.0 * 0.866)));
    assert!(!red(at(&p, 40.0, 41.0)));
    // the knob is hit, not its shade
    let knob = Some(Control::Knob { row: 0, track: 0 });
    assert_eq!(f.hit(40.0, 62.0), knob);
    let b = f.place(Control::Knob { row: 0, track: 0 }).unwrap();
    assert!(b.width() < 30.0 + 2.0 + 36.5, "{b:?}");
}

#[test]
fn what_is_in_a_faders_slot_ends_with_the_slot() {
    let mut f = Face::from_svg(&real()).unwrap();
    let mut look = Look::default();
    let p = shot(&mut f, &look);
    assert!(red(at(&p, 40.0, 370.0)) && red(at(&p, 35.0, 370.0)));
    // the cap at 330, the carrier from 305 on, the round end of the slot's hole from 304 on
    look.fader[0] = 191;
    let p = shot(&mut f, &look);
    assert!(red(at(&p, 40.0, 308.0)) && !red(at(&p, 34.5, 305.5)));
    // at the top it would reach up to 285
    look.fader[0] = 255;
    let p = shot(&mut f, &look);
    for y in [286.0, 292.0, 298.0, 301.0] {
        assert_eq!(at(&p, 40.0, y)[0], at(&p, 40.0, y)[1], "{y}");
    }
    assert_eq!(at(&p, 40.0, 310.0), [0, 255, 0, 255]);
    // the slot is hit, not what the cap's shade reaches
    let b = f.place(Control::Fader(0)).unwrap();
    assert_eq!((b.width(), b.height()), (20.0 + 28.0, 100.0 + 28.0));
}

#[test]
fn the_light_does_not_turn_with_the_encoder() {
    let mut f = Face::from_svg(&real()).unwrap();
    let near = |a: [u8; 4], b: [u8; 4]| a.iter().zip(&b).all(|(a, b)| a.abs_diff(*b) <= 3);
    let turned = |f: &mut Face, encoder| {
        let look = Look {
            encoder,
            ..Look::default()
        };
        shot(f, &look)
    };
    let (up, quarter, half) = (turned(&mut f, 0), turned(&mut f, 256), turned(&mut f, 512));
    // the ridge is upright, then level; its colour is that of the place where it is
    let ridge = at(&up, 350.0, 132.0);
    assert!(near(ridge, [128, 128, 128, 255]) && near(ridge, at(&half, 350.0, 132.0)));
    assert!(at(&quarter, 332.0, 150.0)[0] > 235 && at(&quarter, 368.0, 150.0)[0] < 20);
    for x in [338.0, 345.0, 350.0, 355.0, 362.0] {
        let c = at(&up, x, 150.0);
        assert!(near(c, at(&quarter, x, 150.0)) && near(c, at(&half, x, 150.0)));
    }
}

#[test]
fn the_display_is_dark_glass_whose_frame_covers_the_outermost_pixels() {
    let mut f = Face::from_svg(&real()).unwrap();
    let mut look = Look::default();
    let p = shot(&mut f, &look);
    let glass = at(&p, 350.0, 58.0);
    assert!(glass[..3].iter().all(|&c| c < 20), "{glass:?}");
    assert_eq!(
        glass,
        at(&p, 340.0, 40.0),
        "the drawing's own screen is gone"
    );
    // all lit: the glass is full up to its round corners, and nothing shows outside of it
    look.display_on = true;
    look.contrast = 255;
    look.pixel = [[1; 48]; 64];
    let on = f.render(4000, &look).clone();
    look.display_on = false;
    let off = f.render(4000, &look).clone();
    let red_at = |p: &Picture, x: f32, y: f32| p.at((x * 10.0) as u32, (y * 10.0) as u32)[0];
    let inside = |x: f32, y: f32| {
        let over = |v: f32, half: f32| ((v).abs() - (half - 10.0)).max(0.0);
        over(x - 350.0, 28.0).hypot(over(y - 58.0, 36.0)) <= 10.15
    };
    let (mut left, mut top) = (f32::MAX, f32::MAX);
    for y in 180..980 {
        for x in 3180..3820 {
            let (x, y) = (x as f32 / 10.0 + 0.05, y as f32 / 10.0 + 0.05);
            if inside(x, y) {
                if red_at(&on, x, y) > red_at(&off, x, y).saturating_add(90) {
                    (left, top) = (left.min(x), top.min(y));
                }
            } else {
                assert_eq!(red_at(&on, x, y), red_at(&off, x, y), "{x} {y}");
            }
        }
    }
    assert!((322.0..322.3).contains(&left), "{left}");
    assert!((22.0..22.3).contains(&top), "{top}");
}

#[test]
fn a_change_of_the_real_kind_draws_the_same_as_a_new_start() {
    let mut f = Face::from_svg(&real()).unwrap();
    shot(&mut f, &Look::default());
    let mut look = Look::default();
    look.fader[0] = 240;
    look.encoder = 77;
    look.knob[0][0] = 200;
    let now = shot(&mut f, &look);
    let fresh = shot(&mut Face::from_svg(&real()).unwrap(), &look);
    let far = |(a, b): (&[u8; 4], &[u8; 4])| a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 1);
    assert!(!now.pixels.iter().zip(&fresh.pixels).any(far));
}
