//! The TX-6 as a picture: its drawing (`art/`), rendered at any size, with the knobs,
//! faders, buttons, lights and the display as they are at the moment.
//!
//! ```no_run
//! use tx6_face::{Face, Finish, Look};
//!
//! let mut face = Face::new(Finish::Silver);
//! let look = Look::default();
//! let picture = face.render(1200, &look); // later only what has changed is drawn anew
//! println!("{} x {}", picture.width, picture.height);
//! let control = face.hit(1307.0, 1014.0); // in the drawing's units: see Face::point
//! ```

#![forbid(unsafe_code)]

pub mod document;
pub mod face;
pub mod geom;
pub mod light;
pub mod path;
pub mod picture;
pub mod png;
pub mod raster;
pub mod scene;
pub mod surface;
mod xml;

pub use face::{Control, Face, Look};
pub use picture::Picture;

/// The two finishes of the unit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Finish {
    #[default]
    Silver,
    Black,
}

impl Finish {
    pub const ALL: [Finish; 2] = [Finish::Silver, Finish::Black];

    pub fn name(self) -> &'static str {
        match self {
            Finish::Silver => "silver",
            Finish::Black => "black",
        }
    }

    /// Its drawing.
    pub fn svg(self) -> &'static str {
        match self {
            Finish::Silver => include_str!("../art/tx-6-flat-silver.svg"),
            Finish::Black => include_str!("../art/tx-6-flat-black.svg"),
        }
    }
}
