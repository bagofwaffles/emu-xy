//! Interrupt lines of the core event controller (CEC).

/// One of the sixteen CEC levels (PRM, Events and Interrupts, "Core Event Controller"). Level 0
/// has the highest priority. Levels 0–6 have fixed sources; 7–15 are the general-purpose
/// `IVG7`–`IVG15`, which on the BF70x the system event controller (SEC) drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ivg(u8);

impl Ivg {
    /// Emulation.
    pub const EMU: Ivg = Ivg(0);
    /// Reset.
    pub const RST: Ivg = Ivg(1);
    /// Non-maskable interrupt.
    pub const NMI: Ivg = Ivg(2);
    /// Exception.
    pub const EVX: Ivg = Ivg(3);
    /// Hardware error.
    pub const IVHW: Ivg = Ivg(5);
    /// Core timer.
    pub const IVTMR: Ivg = Ivg(6);
    /// The level the SEC delivers system interrupts on, as the bootloader and the OS configure it
    /// (the reference boot emulator: "a raised source ... latches IVG11").
    pub const SEC: Ivg = Ivg(11);

    /// A level by number; `None` above 15.
    pub const fn new(level: u8) -> Option<Ivg> {
        if level < 16 {
            Some(Ivg(level))
        } else {
            None
        }
    }

    /// General-purpose level `IVG<n>`, 7 ≤ n ≤ 15.
    pub const fn general(n: u8) -> Ivg {
        assert!(n >= 7 && n <= 15, "IVG levels are 7..=15");
        Ivg(n)
    }

    /// The level number, 0–15.
    pub const fn level(self) -> u8 {
        self.0
    }

    /// The bit this level occupies in `ILAT`, `IMASK` and `IPEND`.
    pub const fn bit(self) -> u16 {
        1 << self.0
    }

    /// Whether `IMASK` can mask this level. The PRM (Events and Interrupts, IMASK) fixes levels
    /// 0–4 as always enabled; the reference models the same with `IMASK | 0x1f`.
    pub const fn maskable(self) -> bool {
        self.0 >= 5
    }
}

impl std::fmt::Display for Ivg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "IVG{}", self.0)
    }
}
