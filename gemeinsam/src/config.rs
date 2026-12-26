//! Einstellungen: eine kleine Textdatei in %APPDATA%\BitCubby\bitcubby.cfg.
//! Streng geprüft beim Lesen, atomar geschrieben.

use std::path::Path;

use crate::style::{Behavior, Style};
#[cfg(windows)]
use std::path::PathBuf;

/// Alle Bit-Programme teilen sich `%APPDATA%\BitCubby`, jedes mit eigenen Dateien.
#[cfg(windows)]
const ORDNER: &str = "BitCubby";

pub const MAX_FENCES: usize = 32;
/// Höchstzahl Desktop-Symbole je Bereich.
pub const MAX_DESKTOP_ITEMS: usize = 500;
pub const MAX_NAME_CHARS: usize = 64;
pub const MAX_PATH_CHARS: usize = 1024;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const COORD_LIMIT: i32 = 100_000;

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// Sortierte Desktop-Symbole (vollständige Pfade, in Anzeigereihenfolge).
    Desktop(Vec<String>),
    /// Zeigt den Inhalt eines Ordners live an.
    Folder(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct FenceCfg {
    pub kind: Kind,
    /// Leer = bei Ordner-Bereichen den Ordnernamen anzeigen.
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub rolled: bool,
    /// Eigene Darstellung; `None` = die allgemeine Einstellung gilt.
    pub style: Option<Style>,
}

/// Allgemeine Einstellungen (für alle Bereiche).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Settings {
    pub style: Style,
    pub behavior: Behavior,
}

/// Einstellungen des Vorgängers „Deskbit“ übernehmen (einmalig, nur wenn BitCubby noch keine hat).
/// Kopiert nur – der alte Ordner bleibt unverändert liegen.
#[cfg(windows)]
pub fn migrate_from_deskbit() -> bool {
    let Some(appdata) = crate::shell::known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_RoamingAppData) else { return false };
    let old = PathBuf::from(&appdata).join("Deskbit");
    let new = PathBuf::from(&appdata).join(ORDNER);
    let (old_cfg, new_cfg) = (old.join("deskbit.cfg"), new.join("bitcubby.cfg"));
    let small = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE_BYTES);
    if new_cfg.exists() || !small(&old_cfg) || std::fs::create_dir_all(&new).is_err() {
        return false;
    }
    let ok = std::fs::copy(&old_cfg, &new_cfg).is_ok();
    if ok && small(&old.join("audio.cfg")) {
        let _ = std::fs::copy(old.join("audio.cfg"), new.join("audio.cfg"));
    }
    ok
}

#[cfg(windows)]
pub fn path() -> Option<PathBuf> {
    let dir = PathBuf::from(crate::shell::known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_RoamingAppData)?)
        .join(ORDNER);
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join(crate::produkt::CFG))
}

/// Erster Start eines Moduls: die Einstellungen aus der Zeit übernehmen, als alles noch ein
/// Programm war. Kopiert nur. Liefert `true`, wenn das Modul noch keine eigenen hatte.
#[cfg(windows)]
pub fn uebernehmen() -> bool {
    let Some(p) = path().filter(|p| !p.exists()) else { return false };
    let alt = p.with_file_name("bitcubby.cfg");
    if alt != p && std::fs::symlink_metadata(&alt).is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE_BYTES) {
        let _ = std::fs::copy(alt, p);
    }
    true
}

/// Erlaubt nur lokale Laufwerkspfade wie `C:\Ordner`.
/// Abgelehnt: UNC-Pfade (`\\server\...`, könnten Anmeldedaten ans Netz senden),
/// Gerätepfade (`\\?\`, `\\.\`), alternative Datenströme (`C:\a:b`), Steuerzeichen.
pub fn folder_allowed(p: &str) -> bool {
    let b = p.as_bytes();
    p.chars().count() <= MAX_PATH_CHARS
        && b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && b[2] == b'\\'
        && !p[2..].contains(':')
        && !p.contains("\\\\")
        && !p.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
}

/// Bereichsnamen: keine Steuerzeichen, begrenzte Länge.
pub fn clean_name(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).take(MAX_NAME_CHARS).collect();
    s.trim().to_string()
}

/// `None` = Datei existiert nicht (erster Start).
pub fn load(path: &Path) -> Option<(Settings, Vec<FenceCfg>)> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_FILE_BYTES {
        return Some((Settings::default(), Vec::new()));
    }
    Some(parse(&std::fs::read_to_string(path).unwrap_or_default()))
}

#[derive(Default)]
struct Builder {
    ty: String,
    name: String,
    folder: String,
    items: Vec<String>,
    x: Option<i32>,
    y: Option<i32>,
    w: Option<i32>,
    h: Option<i32>,
    rolled: bool,
    style: Option<Style>,
}

impl Builder {
    fn build(self) -> Option<FenceCfg> {
        let kind = match self.ty.as_str() {
            "folder" if folder_allowed(&self.folder) => Kind::Folder(self.folder),
            "desktop" => {
                let mut items: Vec<String> = Vec::new();
                for i in self.items {
                    if folder_allowed(&i) && !items.iter().any(|x| x.eq_ignore_ascii_case(&i)) {
                        items.push(i);
                    }
                }
                items.truncate(MAX_DESKTOP_ITEMS);
                Kind::Desktop(items)
            }
            _ => return None,
        };
        Some(FenceCfg {
            kind,
            name: clean_name(&self.name),
            x: self.x.unwrap_or(100),
            y: self.y.unwrap_or(100),
            w: self.w.unwrap_or(360).clamp(100, 10_000),
            h: self.h.unwrap_or(260).clamp(60, 10_000),
            rolled: self.rolled,
            style: self.style,
        })
    }
}

pub fn parse(text: &str) -> (Settings, Vec<FenceCfg>) {
    let mut out: Vec<FenceCfg> = Vec::new();
    let mut cur: Option<Builder> = None;
    let mut settings = Settings::default();
    let mut in_global = false;
    let finish = |b: Option<Builder>, out: &mut Vec<FenceCfg>| {
        if let Some(c) = b.and_then(Builder::build) {
            if out.len() < MAX_FENCES {
                out.push(c);
            }
        }
    };
    for line in text.lines().take(MAX_FENCES * (MAX_DESKTOP_ITEMS + 20)) {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[fence]" {
            finish(cur.take(), &mut out);
            cur = Some(Builder::default());
            in_global = false;
            continue;
        }
        if line == "[global]" {
            finish(cur.take(), &mut out);
            in_global = true;
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        if in_global {
            if !settings.style.set_kv(k, v) {
                settings.behavior.set_kv(k, v);
            }
            continue;
        }
        let Some(c) = cur.as_mut() else { continue };
        if let Some(sk) = k.strip_prefix("s.") {
            // eigene Darstellung: ausgehend von der allgemeinen
            c.style.get_or_insert(settings.style).set_kv(sk, v);
            continue;
        }
        let num = || v.parse::<i32>().ok().map(|n| n.clamp(-COORD_LIMIT, COORD_LIMIT));
        match k {
            "type" => c.ty = v.to_string(),
            "name" => c.name = v.to_string(),
            "folder" => c.folder = v.to_string(),
            "item" if c.items.len() < MAX_DESKTOP_ITEMS * 2 => c.items.push(v.to_string()),
            "x" => c.x = num(),
            "y" => c.y = num(),
            "w" => c.w = num(),
            "h" => c.h = num(),
            "rolled" => c.rolled = v == "1",
            _ => {} // unbekannte Schlüssel ignorieren (vorwärtskompatibel)
        }
    }
    finish(cur, &mut out);
    (settings, out)
}

pub fn serialize(settings: &Settings, fences: &[FenceCfg]) -> String {
    let mut s = String::from("# BitCubby – Einstellungen (wird automatisch geschrieben)\nversion=3\n\n[global]\n");
    s.push_str(&settings.style.to_kv(""));
    s.push_str(&settings.behavior.to_kv());
    for f in fences.iter().take(MAX_FENCES) {
        let name = clean_name(&f.name);
        match &f.kind {
            Kind::Folder(folder) if folder_allowed(folder) => {
                s.push_str(&format!("\n[fence]\ntype=folder\nfolder={folder}\n"));
            }
            Kind::Desktop(items) => {
                s.push_str("\n[fence]\ntype=desktop\n");
                for i in items.iter().filter(|i| folder_allowed(i)).take(MAX_DESKTOP_ITEMS) {
                    s.push_str(&format!("item={i}\n"));
                }
            }
            _ => continue,
        }
        s.push_str(&format!("name={name}\nx={}\ny={}\nw={}\nh={}\nrolled={}\n", f.x, f.y, f.w, f.h, f.rolled as u8));
        if let Some(st) = &f.style {
            s.push_str(&st.to_kv("s."));
        }
    }
    s
}

/// Atomar schreiben: erst Temp-Datei, dann umbenennen. Ein Absturz mitten im
/// Schreiben hinterlässt nie eine halbe Konfiguration.
pub fn save(path: &Path, settings: &Settings, fences: &[FenceCfg]) -> bool {
    let tmp = path.with_extension("cfg.tmp");
    std::fs::write(&tmp, serialize(settings, fences)).is_ok() && std::fs::rename(&tmp, path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(items: &[&str]) -> FenceCfg {
        FenceCfg {
            kind: Kind::Desktop(items.iter().map(|s| s.to_string()).collect()),
            name: "Programme".into(),
            x: -5,
            y: 7,
            w: 300,
            h: 200,
            rolled: true,
            style: None,
        }
    }

    #[test]
    fn roundtrip() {
        let f = vec![
            FenceCfg {
                kind: Kind::Folder(r"C:\Users\a\Downloads".into()),
                name: String::new(),
                x: 1,
                y: 2,
                w: 300,
                h: 200,
                rolled: false,
                style: Some(Style::preset(crate::style::Theme::Light)),
            },
            d(&[r"C:\Users\a\Desktop\Firefox.lnk", r"C:\Users\Public\Desktop\Steam.lnk"]),
        ];
        let mut g = Settings::default();
        g.style.apply_preset(crate::style::Theme::Glass);
        g.behavior.lock = true;
        let (g2, f2) = parse(&serialize(&g, &f));
        assert_eq!(f2, f);
        assert_eq!(g2, g);
    }

    #[test]
    fn rejects_dangerous_paths() {
        for p in [r"\\server\share", r"\\?\C:\x", r"\\.\PhysicalDrive0", r"C:\a:stream", "C:\\a\nb", "relativ", r"C:\a\\b", ""] {
            assert!(!folder_allowed(p), "{p}");
        }
        assert!(folder_allowed(r"D:\Projekte\Kunden (2026)"));
        assert!(folder_allowed(r"C:\"));
    }

    #[test]
    fn filters_items_and_names() {
        let t = "[fence]\ntype=desktop\nname=Na\u{7}me\nitem=C:\\a.lnk\nitem=c:\\A.lnk\nitem=\\\\srv\\x.lnk\n[fence]\ntype=boese\n[fence]\ntype=folder\nfolder=\\\\srv\\share\n";
        let v = parse(t).1;
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].name, "Name");
        assert_eq!(v[0].kind, Kind::Desktop(vec!["C:\\a.lnk".into()]));
    }

    #[test]
    fn clamps_and_limits() {
        let mut t = String::new();
        for _ in 0..100 {
            t.push_str("[fence]\ntype=desktop\nw=999999999\nx=abc\n");
        }
        let v = parse(&t).1;
        assert_eq!(v.len(), MAX_FENCES);
        assert_eq!(v[0].w, 10_000);
        assert_eq!(v[0].x, 100);
        assert_eq!(clean_name(&"x".repeat(200)).len(), MAX_NAME_CHARS);
    }
}
