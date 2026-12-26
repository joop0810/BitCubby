//! Kleine Hilfsfunktionen für UTF-16-Strings und Koordinaten.

/// UTF-8 -> nullterminiertes UTF-16.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Liest einen (ggf. nullterminierten) UTF-16-Puffer bis zur ersten 0.
pub fn trim_nul(buf: &[u16]) -> &[u16] {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    &buf[..n]
}

pub fn lparam_xy(lp: isize) -> (i32, i32) {
    ((lp & 0xffff) as u16 as i16 as i32, ((lp >> 16) & 0xffff) as u16 as i16 as i32)
}
