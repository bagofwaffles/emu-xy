//! Which unit is emulated.

/// A unit the emulator models. The OP-XY and the OP-1 Field have the same chip; the OP-XY has two
/// of them, joined by an SPI bridge, and the OP-1 Field one, which does the work of both. The TX-6
/// is another machine, with a chip of its own family and a second processor for Bluetooth.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Model {
    /// The OP-XY.
    #[default]
    OpXy,
    /// The OP-1 Field.
    Op1Field,
    /// The TX-6.
    Tx6,
}

impl Model {
    /// Every model.
    pub const ALL: [Model; 3] = [Model::OpXy, Model::Op1Field, Model::Tx6];

    /// Its name in a board file and on the command line.
    pub fn name(self) -> &'static str {
        match self {
            Model::OpXy => "op-xy",
            Model::Op1Field => "op-1-field",
            Model::Tx6 => "tx-6",
        }
    }

    /// Its name for people.
    pub fn title(self) -> &'static str {
        match self {
            Model::OpXy => "OP-XY",
            Model::Op1Field => "OP-1 Field",
            Model::Tx6 => "TX-6",
        }
    }

    /// The model `os` (an `os.ldr`) is for: `OP-XY` stands in each version of the OP-XY's OS many
    /// times and in none of the others'; the OP-1 Field's names itself `OP-1` and the TX-6's
    /// `TX-6` alone. `None`: none of the names.
    pub fn of_os(os: &[u8]) -> Option<Model> {
        let has = |name: &[u8]| os.windows(name.len()).any(|w| w == name);
        if has(b"OP-XY") {
            Some(Model::OpXy)
        } else if has(b"OP-1") {
            Some(Model::Op1Field)
        } else if has(b"TX-6") {
            Some(Model::Tx6)
        } else {
            None
        }
    }

    /// The model of this [`Model::name`].
    pub fn parse(s: &str) -> Result<Model, String> {
        Model::ALL
            .into_iter()
            .find(|m| m.name() == s)
            .ok_or_else(|| format!("unknown device `{s}` (known: op-xy, op-1-field, tx-6)"))
    }

    /// Whether it runs on the OS board (`board::os`); the TX-6 is a machine of its own.
    pub fn on_the_board(self) -> bool {
        self != Model::Tx6
    }

    /// How many Blackfin cores it has.
    pub fn cores(self) -> usize {
        match self {
            Model::OpXy => 2,
            Model::Op1Field | Model::Tx6 => 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_parse_back_and_others_are_refused() {
        for m in Model::ALL {
            assert_eq!(Model::parse(m.name()), Ok(m));
        }
        assert!(Model::parse("op-1").unwrap_err().contains("op-1-field"));
    }

    #[test]
    fn an_os_says_which_unit_it_is_for() {
        assert_eq!(Model::of_os(b"\0OP-1 patch\0OP-XY\0"), Some(Model::OpXy));
        assert_eq!(Model::of_os(b"op-xy\0OP-1 Midi\0"), Some(Model::Op1Field));
        assert_eq!(Model::of_os(b"OP-1\0TX-6\0OP-XY"), Some(Model::OpXy));
        assert_eq!(Model::of_os(b"\0TX-6\0"), Some(Model::Tx6));
        assert_eq!(Model::of_os(b"os"), None);
    }
}
