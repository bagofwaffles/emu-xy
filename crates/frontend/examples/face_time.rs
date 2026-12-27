//! Time the face at several sizes: the first draw at a size (the drawing rasterised, every
//! part's look rendered) and a warm one (copies), with one LED lit:
//! `cargo run --release -p frontend --example face_time`.

use frontend::face::{self, Canvas, FaceState};
use frontend::platform::LEDS;

fn main() {
    for k in [0.9f32, 1.0, 2.0, 3.0] {
        let (w, h) = face::size_at(k);
        let mut buf = vec![0u32; (w * h) as usize];
        let mut leds = [0u16; LEDS];
        leds[0x38] = 0xff;
        let pressed = [false; LEDS];
        let f = FaceState {
            model: images::Model::OpXy,
            leds: &leds,
            blink_on: true,
            pressed: &pressed,
            volume: 0x7fff,
            legend: None,
            selected: None,
        };
        let mut draw = || {
            face::draw(
                &mut Canvas {
                    buf: &mut buf,
                    w,
                    h,
                },
                0,
                0,
                k,
                &f,
            )
        };
        let t = std::time::Instant::now();
        draw();
        let cold = t.elapsed();
        let t = std::time::Instant::now();
        for _ in 0..20 {
            draw();
        }
        println!(
            "k {k} ({w} x {h}): first {:.1} ms, then {:.2} ms",
            cold.as_secs_f64() * 1e3,
            t.elapsed().as_secs_f64() * 1e3 / 20.0
        );
    }
}
