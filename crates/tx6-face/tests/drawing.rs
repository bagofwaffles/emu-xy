//! What each element and attribute draws, against numbers worked out by hand.

use tx6_face::document::Document;
use tx6_face::picture::{draw_document, Picture};

/// `inner` in a drawing 100 units square, `k` pixels to a unit.
fn draw_at(inner: &str, k: u32) -> Picture {
    let svg =
        format!("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 100\">{inner}</svg>");
    let doc = Document::parse(&svg).unwrap_or_else(|e| panic!("{e}\n{inner}"));
    draw_document(&doc, 100 * k)
}

fn draw(inner: &str) -> Picture {
    draw_at(inner, 1)
}

/// The colours may be off by the one step that the last rounding is spread over.
#[track_caller]
fn near(got: [u8; 4], want: [f32; 4]) {
    near_by(got, want, 1.01);
}

#[track_caller]
fn near_by(got: [u8; 4], want: [f32; 4], by: f32) {
    for (g, w) in got.iter().zip(want) {
        assert!((f32::from(*g) - w).abs() <= by, "{got:?} is not {want:?}");
    }
}

/// The sum of one channel over the picture, in whole pixels.
fn sum(p: &Picture, channel: usize) -> f64 {
    p.pixels.iter().map(|p| f64::from(p[channel])).sum::<f64>() / 255.0
}

/// The part of a gaussian below `x` deviations, by its series.
fn below(x: f64) -> f64 {
    let (mut term, mut sum) = (x, x);
    for n in 1..60 {
        term *= x * x / f64::from(2 * n + 1);
        sum += term;
    }
    0.5 + sum * (-x * x / 2.0).exp() / std::f64::consts::TAU.sqrt()
}

#[test]
fn shapes_cover_their_area() {
    let p = draw("<rect x=\"10.5\" y=\"20\" width=\"4\" height=\"2\" fill=\"#ffffff\"/>");
    near(p.at(10, 20), [127.5; 4]);
    near(p.at(11, 21), [255.0; 4]);
    near(p.at(14, 21), [127.5; 4]);
    near(p.at(12, 22), [0.0; 4]);
    let area = |s: &str| sum(&draw(s), 3);
    let pi = std::f64::consts::PI;
    let circle = area("<circle cx=\"50.3\" cy=\"49.8\" r=\"20\"/>");
    assert!((circle - pi * 400.0).abs() < 1.5, "{circle}");
    let ellipse =
        area("<ellipse cx=\"50\" cy=\"50\" rx=\"30\" ry=\"10\" transform=\"rotate(30 50 50)\"/>");
    assert!((ellipse - pi * 300.0).abs() < 1.5, "{ellipse}");
    let round = area("<rect x=\"10\" y=\"10\" width=\"60\" height=\"40\" rx=\"12\"/>");
    assert!(
        (round - (2400.0 - (4.0 - pi) * 144.0)).abs() < 1.5,
        "{round}"
    );
    // a hole runs the other way round
    let hole = area("<path d=\"M10 10H50V50H10ZM20 20V40H40V20Z\"/>");
    assert!((hole - 1200.0).abs() < 0.5, "{hole}");
    // what lies outside the picture on the left does not reach into it, nor does the right side
    let out = draw(
        "<path d=\"M-50 10H20V20H-50ZM90 30H300V40H90ZM-90 50H-10V60H-90Z\" fill=\"#ffffff\"/>",
    );
    assert!((sum(&out, 3) - 300.0).abs() < 0.5);
    near(out.at(0, 15), [255.0; 4]);
    near(out.at(99, 35), [255.0; 4]);
    near(out.at(0, 55), [0.0; 4]);
}

#[test]
fn strokes_are_as_wide_as_they_say() {
    let pi = std::f64::consts::PI;
    let area = |s: &str| sum(&draw(s), 3);
    let line = |more: &str| {
        area(&format!(
            "<path d=\"M20 50H70\" fill=\"none\" stroke=\"#000000\" stroke-width=\"8\" {more}/>"
        ))
    };
    assert!((line("") - 400.0).abs() < 0.5);
    assert!((line("stroke-linecap=\"square\"") - 464.0).abs() < 0.5);
    assert!((line("stroke-linecap=\"round\"") - (400.0 + pi * 16.0)).abs() < 0.8);
    // dashes of 10 with gaps of 5: 0-10, 15-25, 30-40, 45-50
    assert!((line("stroke-dasharray=\"10 5\"") - 8.0 * 35.0).abs() < 0.5);
    let ring = "<circle cx=\"50\" cy=\"50\" r=\"30\" fill=\"none\" stroke=\"#ffffff\" stroke-width=\"7\"/>";
    assert!(
        (area(ring) - pi * 2.0 * 30.0 * 7.0).abs() < 2.0,
        "{}",
        area(ring)
    );
    // no seams, and nothing more than whole, along the ring
    let p = draw(ring);
    for deg in 0..360 {
        let (s, c) = f64::from(deg).to_radians().sin_cos();
        for r in [28.0, 30.0, 32.0] {
            let at = ((50.0 + r * c) as u32, (50.0 + r * s) as u32);
            assert!(
                p.at(at.0, at.1)[3] >= 250,
                "{deg} {r}: {:?}",
                p.at(at.0, at.1)
            );
        }
    }
    // a line wider than the circle it goes round leaves no hole
    let blob = "<circle cx=\"50\" cy=\"50\" r=\"5\" fill=\"none\" stroke=\"#000000\" stroke-width=\"30\"/>";
    assert!((area(blob) - pi * 400.0).abs() < 2.0, "{}", area(blob));
    // the corner of a square: 1 wide outside, by its join
    let corner = |join: &str| {
        let p = draw_at(
            &format!(
                "<rect x=\"20\" y=\"20\" width=\"40\" height=\"40\" fill=\"none\" stroke=\"#000000\" \
                 stroke-width=\"8\" stroke-linejoin=\"{join}\"/>"
            ),
            1,
        );
        sum(&p, 3) - (48.0 * 48.0 - 32.0 * 32.0)
    };
    assert!(corner("miter").abs() < 0.5);
    assert!(
        (corner("bevel") + 4.0 * 8.0).abs() < 0.5,
        "{}",
        corner("bevel")
    );
    assert!(
        (corner("round") + (4.0 - pi) * 16.0).abs() < 0.8,
        "{}",
        corner("round")
    );
}

#[test]
fn linear_gradients_in_both_units() {
    let stops =
        "<stop offset=\"0\" stop-color=\"#000000\"/><stop offset=\"1\" stop-color=\"#ffffff\"/>";
    let p = draw(&format!(
        "<defs><linearGradient id=\"g\" gradientUnits=\"userSpaceOnUse\" x1=\"10\" y1=\"0\" x2=\"90\" y2=\"0\">\
         {stops}</linearGradient></defs><rect width=\"100\" height=\"100\" fill=\"url(#g)\"/>"
    ));
    for x in [30u32, 50, 77] {
        let v = (x as f32 + 0.5 - 10.0) / 80.0 * 255.0;
        near(p.at(x, 40), [v, v, v, 255.0]);
    }
    near(p.at(3, 3), [0.0, 0.0, 0.0, 255.0]);
    near(p.at(97, 3), [255.0; 4]);
    // in the box of the shape, turned downwards: the box is 40 high from 20
    let p = draw(&format!(
        "<linearGradient id=\"g\" gradientTransform=\"rotate(90)\">{stops}</linearGradient>\
         <rect x=\"30\" y=\"20\" width=\"10\" height=\"40\" fill=\"url(#g)\"/>"
    ));
    let v = (50.5 - 20.0) / 40.0 * 255.0;
    near(p.at(35, 50), [v, v, v, 255.0]);
    // the box squeezes a slanted gradient: along the diagonal of a wide box
    let p = draw(&format!(
        "<linearGradient id=\"g\" x1=\"0%\" y1=\"0%\" x2=\"100%\" y2=\"100%\">{stops}</linearGradient>\
         <rect x=\"0\" y=\"0\" width=\"80\" height=\"20\" fill=\"url(#g)\"/>"
    ));
    let v = (60.5 / 80.0 + 4.5 / 20.0) / 2.0 * 255.0;
    near(p.at(60, 4), [v, v, v, 255.0]);
}

#[test]
fn stops_mix_before_alpha_and_come_through_href() {
    let p = draw(
        "<linearGradient id=\"base\"><stop offset=\"25%\" stop-color=\"#f00\"/>\
         <stop offset=\"75%\" stop-color=\"#00f\" stop-opacity=\"0\"/></linearGradient>\
         <linearGradient id=\"g\" href=\"#base\" gradientUnits=\"userSpaceOnUse\" x1=\"0\" x2=\"100\"/>\
         <rect width=\"100\" height=\"100\" fill=\"#ffffff\"/>\
         <rect width=\"100\" height=\"100\" fill=\"url(#g)\"/>",
    );
    // at 50.5: 0.51 on the way from red to nothing of blue, on white
    let k = 0.51;
    let a = 1.0 - k;
    let on_white = |c: f32| (c * a + (1.0 - a)) * 255.0;
    near(
        p.at(50, 50),
        [on_white(1.0 - k), on_white(0.0), on_white(k), 255.0],
    );
    near(p.at(10, 50), [255.0, 0.0, 0.0, 255.0]);
    near(p.at(90, 50), [255.0; 4]);
}

#[test]
fn radial_gradients_with_and_without_a_focus() {
    let stops = "<stop offset=\"0\" stop-color=\"#000\"/><stop offset=\"1\" stop-color=\"#fff\"/>";
    let p = draw(&format!(
        "<radialGradient id=\"g\" gradientUnits=\"userSpaceOnUse\" cx=\"50\" cy=\"50\" r=\"40\" fx=\"70\" fy=\"50\">\
         {stops}</radialGradient><rect width=\"100\" height=\"100\" fill=\"url(#g)\"/>"
    ));
    // circle t has its centre at 70 - 20 t and the radius 40 t: to the right 70 + 20 t, to the
    // left 70 - 60 t
    let v = (80.5 - 70.0) / 20.0 * 255.0;
    near_by(p.at(80, 50), [v, v, v, 255.0], 1.5);
    let v = (70.0 - 40.5) / 60.0 * 255.0;
    near_by(p.at(40, 50), [v, v, v, 255.0], 1.5);
    near(p.at(2, 2), [255.0; 4]);
    // in the box: an ellipse, 0.5 of the width and of the height
    let p = draw(&format!(
        "<radialGradient id=\"g\">{stops}</radialGradient>\
         <rect x=\"10\" y=\"40\" width=\"80\" height=\"20\" fill=\"url(#g)\"/>"
    ));
    let t = ((70.5f32 - 50.0) / 40.0).hypot(0.5 / 10.0) * 255.0;
    near(p.at(70, 50), [t, t, t, 255.0]);
    // moved and turned by its transform
    let p = draw(&format!(
        "<radialGradient id=\"g\" gradientUnits=\"userSpaceOnUse\" cx=\"0\" cy=\"0\" r=\"1\" \
         gradientTransform=\"translate(50 50) scale(40 20)\">{stops}</radialGradient>\
         <rect width=\"100\" height=\"100\" fill=\"url(#g)\"/>"
    ));
    let t = ((60.5f32 - 50.0) / 40.0).hypot((55.5 - 50.0) / 20.0) * 255.0;
    near(p.at(60, 55), [t, t, t, 255.0]);
}

#[test]
fn a_group_fades_as_one() {
    let two = "<rect x=\"10\" y=\"10\" width=\"40\" height=\"40\" fill=\"#f00\"/>\
               <rect x=\"30\" y=\"30\" width=\"40\" height=\"40\" fill=\"#00f\"/>";
    let p = draw(&format!("<g opacity=\"0.5\">{two}</g>"));
    near(p.at(20, 20), [127.5, 0.0, 0.0, 127.5]);
    near(p.at(40, 40), [0.0, 0.0, 127.5, 127.5]);
    // apart, the lower one shines through
    let p = draw(&two.replace("fill=", "fill-opacity=\"0.5\" fill="));
    near(p.at(40, 40), [63.75, 0.0, 127.5, 191.25]);
    // a shape with a fill and a stroke is also one
    let p = draw(
        "<rect x=\"20\" y=\"20\" width=\"40\" height=\"40\" fill=\"#f00\" stroke=\"#00f\" \
         stroke-width=\"8\" opacity=\"0.5\"/>",
    );
    near(p.at(22, 40), [0.0, 0.0, 127.5, 127.5]);
}

#[test]
fn clips_cut() {
    let p = draw(
        "<clipPath id=\"c\"><circle cx=\"50\" cy=\"50\" r=\"20\"/>\
         <rect x=\"0\" y=\"0\" width=\"10.5\" height=\"10\" fill=\"none\"/></clipPath>\
         <g transform=\"translate(10 0)\" clip-path=\"url(#c)\"><rect width=\"90\" height=\"100\" fill=\"#fff\"/></g>",
    );
    let want = std::f64::consts::PI * 400.0 + 105.0;
    assert!((sum(&p, 3) - want).abs() < 2.0, "{}", sum(&p, 3));
    near(p.at(60, 50), [255.0; 4]);
    near(p.at(38, 50), [0.0; 4]);
    near(p.at(20, 5), [127.5; 4]);
}

#[test]
fn use_repeats_in_the_style_of_the_place() {
    let p = draw(
        "<defs><g id=\"it\"><rect width=\"10\" height=\"10\"/>\
         <rect x=\"10\" width=\"10\" height=\"10\" fill=\"#00f\"/></g></defs>\
         <use href=\"#it\" x=\"20\" y=\"30\" fill=\"#f00\"/>\
         <use href=\"#it\" transform=\"translate(60 60) scale(2)\" fill=\"#0f0\" opacity=\"0.5\"/>",
    );
    near(p.at(25, 35), [255.0, 0.0, 0.0, 255.0]);
    near(p.at(35, 35), [0.0, 0.0, 255.0, 255.0]);
    near(p.at(62, 78), [0.0, 127.5, 0.0, 127.5]);
    near(p.at(82, 78), [0.0, 0.0, 127.5, 127.5]);
    near(p.at(5, 5), [0.0; 4]);
}

const BLUR: &str = "<filter id=\"b\" filterUnits=\"userSpaceOnUse\" x=\"-50\" y=\"-50\" width=\"200\" height=\"200\">\
                    <feGaussianBlur stdDeviation=\"4\"/></filter>";

#[test]
fn a_blurred_edge_follows_the_error_function_at_any_scale() {
    for k in [1u32, 3] {
        let p = draw_at(
            &format!(
                "{BLUR}<rect x=\"-40\" y=\"-40\" width=\"90\" height=\"180\" filter=\"url(#b)\"/>"
            ),
            k,
        );
        for x in [38u32, 45, 49, 50, 53, 60] {
            let at = f64::from(x) + 0.5 / f64::from(k);
            let want = below((50.0 - at) / 4.0) * 255.0;
            let got = f64::from(p.at(x * k, 50 * k)[3]);
            assert!((got - want).abs() < 1.6, "{k} at {x}: {got} not {want}");
        }
        // a corner is the product of two edges
        let p = draw_at(
            &format!("{BLUR}<rect x=\"30\" y=\"30\" width=\"60\" height=\"60\" filter=\"url(#b)\" fill=\"#fff\"/>"),
            k,
        );
        let half = 0.5 / f64::from(k);
        let want = below((2.0 + half) / 4.0) * below((half - 3.0) / 4.0) * 255.0;
        let got = f64::from(p.at(32 * k, 27 * k)[0]);
        assert!((got - want).abs() < 1.6, "{k}: {got} not {want}");
    }
}

#[test]
fn a_blur_ends_at_its_region_and_mixes_light_unless_told() {
    // the region of a box 40 wide, 10 % more on each side: 26 to 74
    let p = draw(
        "<filter id=\"b\"><feGaussianBlur stdDeviation=\"8\"/></filter>\
         <rect x=\"30\" y=\"30\" width=\"40\" height=\"40\" filter=\"url(#b)\"/>",
    );
    assert_eq!(p.at(25, 50)[3], 0);
    assert_eq!(p.at(74, 50)[3], 0);
    let want = (below((26.5 - 30.0) / 8.0) - below((26.5 - 70.0) / 8.0)) * 255.0;
    assert!(
        (f64::from(p.at(26, 50)[3]) - want).abs() < 2.0,
        "{:?} {want}",
        p.at(26, 50)
    );
    let both = "<g filter=\"url(#b)\"><rect x=\"-90\" y=\"-90\" width=\"140\" height=\"280\" fill=\"#f00\"/>\
                <rect x=\"50\" y=\"-90\" width=\"140\" height=\"280\" fill=\"#0f0\"/></g>";
    let mid = |p: &Picture| {
        let (a, b) = (p.at(49, 50), p.at(50, 50));
        [0, 1].map(|i| (f32::from(a[i]) + f32::from(b[i])) / 2.0)
    };
    // half the light is 188 of 255
    let p = draw(&format!("{BLUR}{both}"));
    assert!(
        mid(&p).iter().all(|v| (v - 187.5).abs() < 1.6),
        "{:?}",
        mid(&p)
    );
    let srgb = BLUR.replace("<filter ", "<filter color-interpolation-filters=\"sRGB\" ");
    let p = draw(&format!("{srgb}{both}"));
    assert!(
        mid(&p).iter().all(|v| (v - 127.5).abs() < 1.6),
        "{:?}",
        mid(&p)
    );
    // the blur first, then the clip, then the opacity
    let p = draw(&format!(
        "{BLUR}<clipPath id=\"c\"><rect x=\"0\" y=\"0\" width=\"50\" height=\"100\"/></clipPath>\
         <rect x=\"-40\" y=\"-40\" width=\"90\" height=\"180\" filter=\"url(#b)\" clip-path=\"url(#c)\" opacity=\"0.5\"/>"
    ));
    let want = below(0.5 / 4.0) * 127.5;
    assert!((f64::from(p.at(49, 50)[3]) - want).abs() < 1.6);
    assert_eq!(p.at(50, 50)[3], 0);
}

#[test]
fn patterns_repeat_from_their_corner() {
    let p = draw(
        "<pattern id=\"p\" patternUnits=\"userSpaceOnUse\" x=\"3\" y=\"5\" width=\"10\" height=\"20\">\
         <rect width=\"4\" height=\"20\" fill=\"#fff\"/><circle cx=\"10\" cy=\"10\" r=\"2\" fill=\"#f00\"/></pattern>\
         <rect x=\"20\" y=\"20\" width=\"60\" height=\"60\" fill=\"url(#p)\"/>",
    );
    // stripes from 3 + 10 n, 4 wide; the disc is cut in half by the tile's right edge
    near(p.at(23, 30), [255.0; 4]);
    near(p.at(26, 30), [255.0; 4]);
    near(p.at(27, 30), [0.0; 4]);
    near(p.at(32, 34), [255.0, 0.0, 0.0, 255.0]);
    near(p.at(33, 34), [255.0; 4]);
    near(p.at(32, 30), [0.0; 4]);
    near(p.at(13, 30), [0.0; 4]);
    // half a stripe at x = 23.5, no seams between tiles that fill
    let p = draw(
        "<pattern id=\"p\" patternUnits=\"userSpaceOnUse\" width=\"3.7\" height=\"4.3\" \
         patternTransform=\"rotate(33) scale(1.1)\"><rect width=\"3.7\" height=\"4.3\" fill=\"#369\"/></pattern>\
         <rect x=\"20\" y=\"20\" width=\"60\" height=\"60\" fill=\"url(#p)\" opacity=\"0.5\"/>",
    );
    for y in 20..80 {
        for x in 20..80 {
            near(p.at(x, y), [25.5, 51.0, 76.5, 127.5]);
        }
    }
    // turned by a quarter, the stripes lie
    let p = draw(
        "<pattern id=\"p\" patternUnits=\"userSpaceOnUse\" width=\"10\" height=\"10\" \
         patternTransform=\"rotate(90)\"><rect width=\"4\" height=\"10\" fill=\"#fff\"/></pattern>\
         <rect width=\"100\" height=\"100\" fill=\"url(#p)\"/>",
    );
    near(p.at(57, 42), [255.0; 4]);
    near(p.at(57, 46), [0.0; 4]);
    // each tile has the gradient anew
    let p = draw(
        "<linearGradient id=\"g\"><stop offset=\"0\" stop-color=\"#000\"/><stop offset=\"1\" stop-color=\"#fff\"/>\
         </linearGradient><pattern id=\"p\" patternUnits=\"userSpaceOnUse\" width=\"20\" height=\"20\">\
         <rect width=\"20\" height=\"20\" fill=\"url(#g)\"/></pattern>\
         <rect width=\"100\" height=\"100\" fill=\"url(#p)\"/>",
    );
    for x in [5, 25, 85] {
        let v = 5.5 / 20.0 * 255.0;
        near(p.at(x, 50), [v, v, v, 255.0]);
    }
}

#[test]
fn what_it_cannot_draw_is_an_error_that_names_it() {
    for (bad, name) in [
        ("<text x=\"1\">a</text>", "text"),
        ("<mask id=\"m\"/>", "<mask"),
        ("<image/>", "<image"),
        ("<rect style=\"fill:#fff\"/>", "style"),
        ("<g class=\"a\"/>", "class"),
        ("<rect fill=\"red\"/>", "red"),
        ("<rect width=\"1px\"/>", "1px"),
        ("<path d=\"M0 0 B 1 1\"/>", "'B'"),
        ("<g transform=\"perspective(2)\"/>", "perspective"),
        ("<circle r=\"1\" fill=\"url(#nothing)\"/>", "nothing"),
        ("<use href=\"#a\"/>", "#a"),
        ("<g id=\"a\"><use href=\"#a\"/></g>", "itself"),
        ("<g id=\"a\"/><g id=\"a\"/>", "taken"),
        ("<g filter=\"url(#f)\"/>", "names no filter"),
        ("<filter id=\"f\"><feTurbulence/></filter>", "feTurbulence"),
        (
            "<filter id=\"f\"><feGaussianBlur/><feGaussianBlur/></filter>",
            "one feGaussianBlur",
        ),
        (
            "<pattern id=\"p\" width=\"1\" height=\"1\"/>",
            "patternUnits",
        ),
        ("<linearGradient id=\"g\"/>", "no stops"),
        ("<linearGradient spreadMethod=\"repeat\"/>", "spreadMethod"),
        ("<rect stroke-miterlimit=\"2\"/>", "stroke-miterlimit"),
    ] {
        let svg = format!("<svg viewBox=\"0 0 9 9\">\n{bad}</svg>");
        let e = Document::parse(&svg).expect_err(bad);
        assert!(e.contains(name), "{bad}: {e}");
    }
    let e =
        Document::parse("<svg viewBox=\"0 0 9 9\">\n\n<g id=\"x\" foo=\"1\"/></svg>").unwrap_err();
    assert_eq!(
        e,
        "svg line 3: <g id=\"x\">: the attribute foo=\"1\" is not supported"
    );
}
