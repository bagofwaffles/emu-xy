//! A 3 × 5 pixel font for the status line and the fake's test pattern (drawn into pixels, no text library needed).
//! Upper case only; lower case is folded; unknown characters draw as a box.

/// Glyph width and height, pixels at scale 1.
pub const GLYPH_W: u32 = 3;
/// Glyph height.
pub const GLYPH_H: u32 = 5;
/// Horizontal advance per character, pixels at scale 1.
pub const ADVANCE: u32 = 4;

/// Rows top to bottom, three bits per row, the left pixel the high bit.
fn glyph(c: char) -> u16 {
    const fn g(r: [u16; 5]) -> u16 {
        (r[0] << 12) | (r[1] << 9) | (r[2] << 6) | (r[3] << 3) | r[4]
    }
    match c.to_ascii_uppercase() {
        ' ' => 0,
        '0' => g([7, 5, 5, 5, 7]),
        '1' => g([2, 6, 2, 2, 7]),
        '2' => g([7, 1, 7, 4, 7]),
        '3' => g([7, 1, 7, 1, 7]),
        '4' => g([5, 5, 7, 1, 1]),
        '5' => g([7, 4, 7, 1, 7]),
        '6' => g([7, 4, 7, 5, 7]),
        '7' => g([7, 1, 1, 1, 1]),
        '8' => g([7, 5, 7, 5, 7]),
        '9' => g([7, 5, 7, 1, 7]),
        'A' => g([2, 5, 7, 5, 5]),
        'B' => g([6, 5, 6, 5, 6]),
        'C' => g([3, 4, 4, 4, 3]),
        'D' => g([6, 5, 5, 5, 6]),
        'E' => g([7, 4, 6, 4, 7]),
        'F' => g([7, 4, 6, 4, 4]),
        'G' => g([3, 4, 5, 5, 3]),
        'H' => g([5, 5, 7, 5, 5]),
        'I' => g([7, 2, 2, 2, 7]),
        'J' => g([1, 1, 1, 5, 2]),
        'K' => g([5, 5, 6, 5, 5]),
        'L' => g([4, 4, 4, 4, 7]),
        'M' => g([5, 7, 7, 5, 5]),
        'N' => g([6, 5, 5, 5, 5]),
        'O' => g([2, 5, 5, 5, 2]),
        'P' => g([6, 5, 6, 4, 4]),
        'Q' => g([2, 5, 5, 6, 3]),
        'R' => g([6, 5, 6, 5, 5]),
        'S' => g([3, 4, 2, 1, 6]),
        'T' => g([7, 2, 2, 2, 2]),
        'U' => g([5, 5, 5, 5, 7]),
        'V' => g([5, 5, 5, 5, 2]),
        'W' => g([5, 5, 7, 7, 5]),
        'X' => g([5, 5, 2, 5, 5]),
        'Y' => g([5, 5, 2, 2, 2]),
        'Z' => g([7, 1, 2, 4, 7]),
        '.' => g([0, 0, 0, 0, 2]),
        ',' => g([0, 0, 0, 2, 4]),
        ':' => g([0, 2, 0, 2, 0]),
        '%' => g([5, 1, 2, 4, 5]),
        '/' => g([1, 1, 2, 4, 4]),
        '-' => g([0, 0, 7, 0, 0]),
        '+' => g([0, 2, 7, 2, 0]),
        '=' => g([0, 7, 0, 7, 0]),
        '(' => g([1, 2, 2, 2, 1]),
        ')' => g([4, 2, 2, 2, 4]),
        '[' => g([3, 2, 2, 2, 3]),
        ']' => g([6, 2, 2, 2, 6]),
        '_' => g([0, 0, 0, 0, 7]),
        '<' => g([1, 2, 4, 2, 1]),
        '#' => g([5, 7, 5, 7, 5]),
        '>' => g([4, 2, 1, 2, 4]),
        ';' => g([0, 2, 0, 2, 4]),
        '\'' => g([2, 2, 0, 0, 0]),
        '`' => g([4, 2, 0, 0, 0]),
        '\\' => g([4, 4, 2, 1, 1]),
        '!' => g([2, 2, 2, 0, 2]),
        '?' => g([6, 1, 2, 0, 2]),
        '*' => g([0, 5, 2, 5, 0]),
        '|' => g([2, 2, 2, 2, 2]),
        '^' => g([2, 5, 0, 0, 0]),
        _ => g([7, 5, 5, 5, 7]) ^ g([0, 2, 2, 2, 0]),
    }
}

/// Call `put(x, y)` for every lit pixel of `text` drawn at scale `scale` from (0, 0).
pub fn for_each_pixel(text: &str, scale: u32, mut put: impl FnMut(u32, u32)) {
    let s = scale.max(1);
    for (i, c) in text.chars().enumerate() {
        let bits = glyph(c);
        let ox = i as u32 * ADVANCE * s;
        for row in 0..GLYPH_H {
            for col in 0..GLYPH_W {
                let bit = 14 - (row * 3 + col);
                if bits >> bit & 1 == 1 {
                    for dy in 0..s {
                        for dx in 0..s {
                            put(ox + col * s + dx, row * s + dy);
                        }
                    }
                }
            }
        }
    }
}

/// Width of `text` in pixels at `scale`.
pub fn text_width(text: &str, scale: u32) -> u32 {
    text.chars().count() as u32 * ADVANCE * scale.max(1)
}

/// Draw `text` into a 0RGB buffer `buf` of width `w`, clipped.
pub fn draw(buf: &mut [u32], w: u32, x: u32, y: u32, scale: u32, text: &str, color: u32) {
    let h = buf.len() as u32 / w.max(1);
    for_each_pixel(text, scale, |px, py| {
        let (xx, yy) = (x + px, y + py);
        if xx < w && yy < h {
            buf[(yy * w + xx) as usize] = color;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_is_drawn_with_its_foot() {
        let mut px = Vec::new();
        for_each_pixel("1", 1, |x, y| px.push((x, y)));
        // 010 / 110 / 010 / 010 / 111: 8 pixels, the foot is the full bottom row.
        assert_eq!(px.len(), 8);
        assert!(px.contains(&(0, 4)) && px.contains(&(1, 4)) && px.contains(&(2, 4)));
        assert!(px.contains(&(0, 1)) && !px.contains(&(0, 0)));
    }

    #[test]
    fn scale_and_advance() {
        let mut n1 = 0;
        for_each_pixel("8", 1, |_, _| n1 += 1);
        let mut n2 = 0;
        let mut maxx = 0;
        for_each_pixel("88", 2, |x, _| {
            n2 += 1;
            maxx = maxx.max(x);
        });
        assert_eq!(n2, 2 * 4 * n1);
        assert_eq!(maxx, ADVANCE * 2 + GLYPH_W * 2 - 1);
        assert_eq!(text_width("abc", 2), 24);
    }

    #[test]
    fn draw_clips() {
        let mut buf = vec![0u32; 4 * 4];
        draw(&mut buf, 4, 2, 2, 1, "8", 7);
        assert_eq!(buf[(2 * 4 + 2) as usize], 7);
        // Only the glyph's top-left 2x2 (rows `11`, `10` of the 8) fits.
        assert_eq!(buf.iter().filter(|&&p| p == 7).count(), 3);
    }
}
