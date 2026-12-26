//! Kleines Protokoll der Spiel-Clips (`%APPDATA%\BitCubby\clips.log`) zur Fehlersuche:
//! Start, Tastenkürzel, erkannte Spiele, Speichern. Keine Tastatureingaben außer „Kürzel
//! gedrückt“, keine Inhalte. Wird auf etwa 128 KB begrenzt.

use std::io::Write;

const MAX: u64 = 256 * 1024;
const KEEP: usize = 128 * 1024;

pub fn path() -> Option<std::path::PathBuf> {
    Some(crate::config::path()?.with_file_name("clips.log"))
}

pub fn log(msg: &str) {
    let Some(p) = path() else { return };
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > MAX) {
        if let Ok(old) = std::fs::read(&p) {
            let from = old.len().saturating_sub(KEEP);
            // an einer Zeilengrenze abschneiden
            let cut = old[from..].iter().position(|b| *b == b'\n').map_or(old.len(), |i| from + i + 1);
            let _ = std::fs::write(&p, &old[cut..]);
        }
    }
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let line: String = msg.chars().filter(|c| !c.is_control()).take(400).collect();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{:04}-{:02}-{:02} {:02}:{:02}:{:02}  {line}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    }
}
