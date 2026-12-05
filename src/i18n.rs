//! Sprache der Oberfläche: Deutsch oder Englisch. Standard: Windows-Anzeigesprache
//! (Deutsch → Deutsch, sonst Englisch). Wahl in `%APPDATA%\BitCubby\lang.cfg`
//! („auto“, „de“ oder „en“), gelesen von allen BitCubby-Prozessen beim Start.
//!
//! Texte stehen direkt im Code als Paar: `tr!("Deutsch", "English")`,
//! mit Platzhaltern: `trf!("{n} Clips", "{n} clips")`.

use std::sync::atomic::{AtomicU8, Ordering};

pub const AUTO: u8 = 0;
pub const DE: u8 = 1;
pub const EN: u8 = 2;

/// gewählte Einstellung (AUTO/DE/EN)
static PREF: AtomicU8 = AtomicU8::new(AUTO);
/// wirksame Sprache (DE/EN)
static LANG: AtomicU8 = AtomicU8::new(DE);

#[macro_export]
macro_rules! tr {
    ($de:expr, $en:expr $(,)?) => {
        if $crate::i18n::en() {
            $en
        } else {
            $de
        }
    };
}

#[macro_export]
macro_rules! trf {
    ($de:literal, $en:literal $(, $a:expr)* $(,)?) => {
        if $crate::i18n::en() {
            format!($en $(, $a)*)
        } else {
            format!($de $(, $a)*)
        }
    };
}

pub fn en() -> bool {
    LANG.load(Ordering::Relaxed) == EN
}

pub fn pref() -> u8 {
    PREF.load(Ordering::Relaxed)
}

fn system_german() -> bool {
    #[cfg(windows)]
    {
        let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        id & 0x3FF == 0x07 // LANG_GERMAN
    }
    #[cfg(not(windows))]
    {
        true
    }
}

fn apply(p: u8) {
    let p = if p > EN { AUTO } else { p };
    PREF.store(p, Ordering::Relaxed);
    let l = match p {
        DE => DE,
        EN => EN,
        _ if system_german() => DE,
        _ => EN,
    };
    LANG.store(l, Ordering::Relaxed);
}

#[cfg(windows)]
fn file() -> Option<std::path::PathBuf> {
    Some(crate::config::path()?.with_file_name("lang.cfg"))
}

pub fn parse(s: &str) -> u8 {
    match s.trim() {
        "de" => DE,
        "en" => EN,
        _ => AUTO,
    }
}

/// Beim Start jedes BitCubby-Prozesses
#[cfg(windows)]
pub fn init() {
    let p = file()
        .filter(|f| std::fs::metadata(f).is_ok_and(|m| m.len() <= 64))
        .and_then(|f| std::fs::read_to_string(f).ok())
        .map_or(AUTO, |s| parse(&s));
    apply(p);
}

/// Neue Wahl speichern und sofort anwenden
#[cfg(windows)]
pub fn set(p: u8) {
    apply(p);
    if let Some(f) = file() {
        let _ = std::fs::write(f, ["auto", "de", "en"][pref() as usize]);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parse() {
        assert_eq!(super::parse("en\n"), super::EN);
        assert_eq!(super::parse("de"), super::DE);
        assert_eq!(super::parse("xx"), super::AUTO);
    }
}
