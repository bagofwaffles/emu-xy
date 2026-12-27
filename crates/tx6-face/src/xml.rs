//! The XML a drawing is written in: elements, attributes and comments, nothing else.

/// An element with its attributes and the elements in it.
#[derive(Debug)]
pub struct Element {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Element>,
    /// Where it starts, in bytes.
    pub at: usize,
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// The line of byte `at`, counted from 1.
pub fn line_of(src: &str, at: usize) -> usize {
    src.as_bytes()[..at.min(src.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

/// The root element of `src`.
pub fn parse(src: &str) -> Result<Element, String> {
    let mut x = Xml { s: src, i: 0 };
    x.skip_misc()?;
    let root = x.element()?;
    x.skip_misc()?;
    if x.i < src.len() {
        return x.err("content after the root element");
    }
    Ok(root)
}

struct Xml<'a> {
    s: &'a str,
    i: usize,
}

fn unescape(t: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = t;
    while let Some(k) = rest.find('&') {
        out.push_str(&rest[..k]);
        let end = rest[k..]
            .find(';')
            .ok_or_else(|| format!("unterminated entity in {t:?}"))?;
        let ent = &rest[k + 1..k + end];
        out.push(match ent {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            e if e.starts_with("#x") => u32::from_str_radix(&e[2..], 16)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(|| format!("bad entity &{e};"))?,
            e if e.starts_with('#') => e[1..]
                .parse::<u32>()
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(|| format!("bad entity &{e};"))?,
            e => return Err(format!("unknown entity &{e};")),
        });
        rest = &rest[k + end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

impl Xml<'_> {
    fn err<T>(&self, what: &str) -> Result<T, String> {
        let line = line_of(self.s, self.i);
        Err(format!("line {line}: {what}"))
    }

    fn rest(&self) -> &str {
        &self.s[self.i..]
    }

    fn skip_ws(&mut self) {
        while self.rest().starts_with(|c: char| c.is_ascii_whitespace()) {
            self.i += 1;
        }
    }

    /// Skip the prolog, comments and whitespace before the next tag.
    fn skip_misc(&mut self) -> Result<(), String> {
        loop {
            self.skip_ws();
            if self.rest().starts_with("<?") {
                match self.rest().find("?>") {
                    Some(k) => self.i += k + 2,
                    None => return self.err("unterminated <?"),
                }
            } else if self.rest().starts_with("<!--") {
                match self.rest().find("-->") {
                    Some(k) => self.i += k + 3,
                    None => return self.err("unterminated comment"),
                }
            } else {
                return Ok(());
            }
        }
    }

    fn name(&mut self) -> Result<String, String> {
        let n = self
            .rest()
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.')))
            .unwrap_or(self.rest().len());
        if n == 0 {
            return self.err("expected a name");
        }
        let s = self.rest()[..n].to_string();
        self.i += n;
        Ok(s)
    }

    fn element(&mut self) -> Result<Element, String> {
        if !self.rest().starts_with('<') {
            return self.err("expected <");
        }
        let at = self.i;
        self.i += 1;
        let name = self.name()?;
        let mut attrs = Vec::new();
        loop {
            self.skip_ws();
            if self.rest().starts_with("/>") {
                self.i += 2;
                return Ok(Element {
                    name,
                    attrs,
                    children: Vec::new(),
                    at,
                });
            }
            if self.rest().starts_with('>') {
                self.i += 1;
                break;
            }
            let k = self.name()?;
            self.skip_ws();
            if !self.rest().starts_with('=') {
                return self.err(&format!("attribute {k} without a value"));
            }
            self.i += 1;
            self.skip_ws();
            let q = match self.rest().chars().next() {
                Some(q @ ('"' | '\'')) => q,
                _ => return self.err("expected a quoted value"),
            };
            self.i += 1;
            let end = match self.rest().find(q) {
                Some(e) => e,
                None => return self.err("unterminated value"),
            };
            let v = unescape(&self.rest()[..end])?;
            self.i += end + 1;
            attrs.push((k, v));
        }
        let mut children = Vec::new();
        loop {
            if self.rest().starts_with("</") {
                self.i += 2;
                let n = self.name()?;
                if n != name {
                    return self.err(&format!("</{n}> closes <{name}>"));
                }
                self.skip_ws();
                if !self.rest().starts_with('>') {
                    return self.err("expected >");
                }
                self.i += 1;
                return Ok(Element {
                    name,
                    attrs,
                    children,
                    at,
                });
            }
            if self.rest().starts_with("<!--") {
                self.skip_misc()?;
                continue;
            }
            if self.rest().starts_with('<') {
                children.push(self.element()?);
                continue;
            }
            let end = match self.rest().find('<') {
                Some(e) => e,
                None => return self.err(&format!("unterminated <{name}>")),
            };
            let t = unescape(&self.rest()[..end])?;
            self.i += end;
            if !t.trim().is_empty() && name != "title" && name != "desc" {
                return self.err(&format!("text in <{name}>"));
            }
        }
    }
}
