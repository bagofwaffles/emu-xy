//! A minimal TOML reader for the board file: `[tables]`, `key = "string"`,
//! `key = 123`, `key = true`, comments. Nothing else is needed yet, and no dependency is
//! wanted for it. Dotted keys, arrays and inline tables are refused with an error that names
//! the line.

use std::collections::BTreeMap;

/// A value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Str(String),
    Int(i64),
    Bool(bool),
}

/// The document: `table.key` → value (top-level keys under `""`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Toml {
    values: BTreeMap<(String, String), Value>,
}

impl Toml {
    /// Parse a document.
    pub fn parse(text: &str) -> Result<Toml, String> {
        let mut t = Toml::default();
        let mut table = String::new();
        for (no, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(rest) = line.strip_prefix('[') {
                let name = rest
                    .strip_suffix(']')
                    .ok_or_else(|| format!("line {}: unterminated table header", no + 1))?;
                table = name.trim().to_string();
                continue;
            }
            let (k, v) = line
                .split_once('=')
                .ok_or_else(|| format!("line {}: expected `key = value`", no + 1))?;
            let key = k.trim();
            if key.is_empty() || key.contains('.') || key.contains('"') {
                return Err(format!("line {}: unsupported key `{key}`", no + 1));
            }
            let value = Toml::value(v.trim()).map_err(|e| format!("line {}: {e}", no + 1))?;
            t.values.insert((table.clone(), key.to_string()), value);
        }
        Ok(t)
    }

    fn value(v: &str) -> Result<Value, String> {
        if let Some(rest) = v.strip_prefix('"') {
            let mut out = String::new();
            let mut chars = rest.chars();
            loop {
                match chars.next() {
                    None => return Err("unterminated string".into()),
                    Some('"') => break,
                    Some('\\') => match chars.next() {
                        Some('n') => out.push('\n'),
                        Some('t') => out.push('\t'),
                        Some('"') => out.push('"'),
                        Some('\\') => out.push('\\'),
                        _ => return Err("unsupported escape".into()),
                    },
                    Some(c) => out.push(c),
                }
            }
            let rest: String = chars.collect();
            if !rest.trim().is_empty() && !rest.trim().starts_with('#') {
                return Err("trailing data after the string".into());
            }
            return Ok(Value::Str(out));
        }
        let v = match v.split_once('#') {
            Some((a, _)) => a.trim(),
            None => v,
        };
        match v {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => {
                let s = v.replace('_', "");
                if let Some(h) = s.strip_prefix("0x") {
                    i64::from_str_radix(h, 16).map(Value::Int)
                } else {
                    s.parse::<i64>().map(Value::Int)
                }
                .map_err(|_| format!("unsupported value `{v}`"))
            }
        }
    }

    /// A string at `table.key`.
    pub fn str(&self, table: &str, key: &str) -> Option<&str> {
        match self.values.get(&(table.to_string(), key.to_string())) {
            Some(Value::Str(s)) => Some(s),
            _ => None,
        }
    }

    /// An integer at `table.key`.
    pub fn int(&self, table: &str, key: &str) -> Option<i64> {
        match self.values.get(&(table.to_string(), key.to_string())) {
            Some(Value::Int(i)) => Some(*i),
            _ => None,
        }
    }

    /// The keys of `table`, sorted (for a reader that refuses keys it does not know).
    pub fn keys(&self, table: &str) -> Vec<&str> {
        self.values
            .keys()
            .filter(|(t, _)| t == table)
            .map(|(_, k)| k.as_str())
            .collect()
    }

    /// A boolean at `table.key`.
    pub fn bool(&self, table: &str, key: &str) -> Option<bool> {
        match self.values.get(&(table.to_string(), key.to_string())) {
            Some(Value::Bool(b)) => Some(*b),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tables_strings_ints_and_bools() {
        let t = Toml::parse(
            "# board\nname = \"x\"\n[images]\nregions = \"/a/b.tsv\" # c\n[core]\nimpl = \"cpu-bf\"\ncclk_hz = 400_000_000\njit = true\nmask = 0x1f\n",
        )
        .unwrap();
        assert_eq!(t.str("", "name"), Some("x"));
        assert_eq!(t.str("images", "regions"), Some("/a/b.tsv"));
        assert_eq!(t.str("core", "impl"), Some("cpu-bf"));
        assert_eq!(t.int("core", "cclk_hz"), Some(400_000_000));
        assert_eq!(t.bool("core", "jit"), Some(true));
        assert_eq!(t.int("core", "mask"), Some(0x1f));
        assert_eq!(t.str("core", "missing"), None);
        assert!(Toml::parse("a.b = 1").is_err());
        assert!(Toml::parse("a = [1]").is_err());
        assert!(Toml::parse("[x\n").is_err());
    }
}
