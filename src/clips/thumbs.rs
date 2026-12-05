//! Vorschaubilder für die Galerie auf der Seite „Spiel-Clips“.
//!
//! * Erzeugt werden sie von einem kurzlebigen eigenen Prozess `bitcubby.exe --clip-thumbs`
//!   (normale Benutzerrechte, im Job-Objekt von BitCubby, nach 2 Minuten wird er beendet).
//!   Er liest mit Media Foundation von Windows je Clip ein Bild aus der Mitte und schreibt es
//!   klein nach `%APPDATA%\BitCubby\thumbs`. Stürzt dabei ein Video-Treiber ab, trifft es nur
//!   diesen Prozess – nie Bereiche, Desktop oder Aufnahme.
//! * BitCubby selbst lädt nur diese eigenen Dateien: ein einfaches Rohformat (kein Bild-Decoder),
//!   streng geprüft (Kennung, Größe, passt zu Größe und Datum des Clips).
//! * Es werden keine Vorschau-Erweiterungen des Explorers benutzt (die würden fremden Code laden).
//! * Expertenmodus, nur auf Knopfdruck: `bitcubby.exe --clip-repair` prüft alle Clips (`mp4fix`).
//!   Passen die Kodier-Daten nicht zu den Bildern (Clip schwarz bzw. grün), wird eine reparierte Kopie geschrieben, geprüft, und erst dann
//!   landet das Original im Papierkorb.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::config::Config;

pub const ARG: &str = "--clip-thumbs";
/// Kennung der Vorschaubild-Dateien
const MAGIC: &[u8; 4] = b"BCT2";
const HEADER: usize = 28;
pub const MAX_W: u32 = 384;
pub const MAX_H: u32 = 216;
/// so viele Clips (die neuesten) bekommen ein Vorschaubild
pub const MAX_THUMBS: usize = 120;
/// so viele Clips werden höchstens aufgelistet
pub const MAX_CLIPS: usize = 2000;

pub struct Clip {
    pub path: PathBuf,
    pub name: String,
    pub len: u64,
    /// Änderungszeit in 100 ns seit 1601 (wie FILETIME)
    pub mtime: u64,
}

pub struct Thumb {
    pub img: Option<crate::gfx::Image>,
    pub dur_ms: u32,
}

fn filetime(t: SystemTime) -> u64 {
    const EPOCH_1601: u64 = 11_644_473_600 * 10_000_000;
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64 / 100 + EPOCH_1601)
}

/// Clip-Ordner und eine Ebene Unterordner (je Spiel), neueste zuerst.
/// Verknüpfungen/Junctions werden nicht verfolgt.
pub fn scan(cfg: &Config) -> Vec<Clip> {
    let mut dirs: Vec<PathBuf> = cfg.target().into_iter().collect();
    if let Some(rd) = dirs.first().and_then(|d| std::fs::read_dir(d).ok()) {
        let subs: Vec<PathBuf> = rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).take(300).map(|e| e.path()).collect();
        dirs.extend(subs);
    }
    let mut list = Vec::new();
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(d) else { continue };
        for e in rd.flatten().take(5000) {
            let p = e.path();
            if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("mp4")) {
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            if !m.is_file() {
                continue;
            }
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            list.push(Clip { mtime: filetime(m.modified().unwrap_or(UNIX_EPOCH)), name, path: p, len: m.len() });
        }
    }
    list.sort_by_key(|c| std::cmp::Reverse(c.mtime));
    list.truncate(MAX_CLIPS);
    list
}

/// „Fortnite 2026-12-04 21-15-03.mp4“ → „Fortnite“; „… (geschnitten).mp4“ behält den Zusatz
pub fn title(file_name: &str) -> String {
    let stem = file_name.strip_suffix(".mp4").or_else(|| file_name.strip_suffix(".MP4")).unwrap_or(file_name);
    let b = stem.as_bytes();
    // Zeitstempel suchen: " dddd-dd-dd dd-dd-dd"
    let stamp = |i: usize| -> bool {
        let pat = b" dddd-dd-dd dd-dd-dd";
        i + pat.len() <= b.len() && pat.iter().enumerate().all(|(k, &c)| if c == b'd' { b[i + k].is_ascii_digit() } else { b[i + k] == c })
    };
    if let Some(g) = foreign(stem) {
        return g;
    }
    if let Some(i) = (0..b.len()).find(|&i| stamp(i)) {
        let rest = stem[i + 20..].trim();
        let head = stem[..i].trim();
        return if rest.is_empty() { head.to_string() } else { format!("{head} {rest}") };
    }
    stem.to_string()
}

/// Namen anderer Aufnahme-Programme mit Zeitstempel als Ziffernfolge, z. B. Medal:
/// „MedalTVValorant20260423133236120“ → „Valorant“, „MedalTVLeagueofLegends…-trim-1781…“ →
/// „League of Legends (trim)“
fn foreign(stem: &str) -> Option<String> {
    let b = stem.as_bytes();
    let digits = |i: usize| b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    let start = (1..b.len()).find(|&i| !b[i - 1].is_ascii_digit() && digits(i) >= 14)?;
    let n = digits(start);
    // Medal: Zeitstempel hat 17 Ziffern; davor stehende gehören zum Namen („CounterStrike2“)
    let ts = if n > 17 { start + n - 17 } else { start };
    let head = stem[..ts].trim_end_matches([' ', '_', '-']);
    let head = head.strip_prefix("MedalTV").unwrap_or(head).trim();
    if head.is_empty() || !head.chars().any(|c| c.is_alphabetic()) {
        return None;
    }
    let mut rest = &stem[start + n..];
    let mut trim = false;
    if let Some(r) = rest.strip_prefix("-trim-") {
        trim = true;
        rest = r.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let mut g = if head.contains(' ') { head.to_string() } else { spaced(head) };
    if trim {
        g.push_str(" (trim)");
    }
    let rest = rest.trim();
    if !rest.is_empty() {
        g.push(' ');
        g.push_str(rest);
    }
    Some(g)
}

/// „LeagueofLegends“ → „League of Legends“, „CounterStrike2“ → „Counter Strike 2“
fn spaced(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::new();
    for i in 0..c.len() {
        if i > 0 {
            let (p, x) = (c[i - 1], c[i]);
            let next_up = c.get(i + 2).is_some_and(|n| n.is_uppercase());
            let of = p.is_lowercase() && x == 'o' && c.get(i + 1) == Some(&'f') && next_up;
            if (p.is_lowercase() && x.is_uppercase()) || (p.is_alphabetic() && x.is_ascii_digit()) || of {
                out.push(' ');
            }
        }
        out.push(c[i]);
    }
    out
}

/// Vergleichsschlüssel für Spielnamen: „Counter-Strike 2“ = „Counter Strike 2“ = „CounterStrike2“
pub fn game_key(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn dir() -> Option<PathBuf> {
    Some(crate::config::path()?.with_file_name("thumbs"))
}

/// Dateiname aus dem Pfad (FNV-1a, Groß/Klein egal)
fn key(p: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for c in p.to_string_lossy().to_lowercase().bytes() {
        h ^= c as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}.bct")
}

fn is_key(n: &str) -> bool {
    n.len() == 20 && n.ends_with(".bct") && n[..16].bytes().all(|b| b.is_ascii_hexdigit())
}

fn encode(c: &Clip, w: u32, h: u32, dur_ms: u32, rgb: &[u32]) -> Vec<u8> {
    let mut v = Vec::with_capacity(HEADER + rgb.len() * 3);
    v.extend_from_slice(MAGIC);
    v.extend_from_slice(&(w as u16).to_le_bytes());
    v.extend_from_slice(&(h as u16).to_le_bytes());
    v.extend_from_slice(&dur_ms.to_le_bytes());
    v.extend_from_slice(&c.len.to_le_bytes());
    v.extend_from_slice(&c.mtime.to_le_bytes());
    for p in rgb {
        v.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
    }
    v
}

/// Streng prüfen; `None` = fehlt oder gehört nicht (mehr) zu diesem Clip
fn decode(c: &Clip, b: &[u8]) -> Option<Thumb> {
    if b.len() < HEADER || &b[..4] != MAGIC {
        return None;
    }
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]) as u32;
    let u64_at = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap_or([0; 8]));
    let (w, h) = (u16_at(4), u16_at(6));
    let dur_ms = u32::from_le_bytes([b[8], b[9], b[10], b[11]]);
    if w > MAX_W || h > MAX_H || (w == 0) != (h == 0) || b.len() != HEADER + (w * h * 3) as usize {
        return None;
    }
    if u64_at(12) != c.len || u64_at(20) != c.mtime {
        return None;
    }
    let img = (w > 0).then(|| crate::gfx::Image {
        w: w as i32,
        h: h as i32,
        px: b[HEADER..].chunks_exact(3).map(|p| 0xFF00_0000 | (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32).collect(),
    });
    Some(Thumb { img, dur_ms })
}

/// Vorschaubild eines Clips von der Platte (nur die eigene Datei)
pub fn load(c: &Clip) -> Option<Thumb> {
    let f = dir()?.join(key(&c.path));
    let m = std::fs::symlink_metadata(&f).ok()?;
    if !m.is_file() || m.len() > (HEADER as u64 + (MAX_W * MAX_H * 3) as u64) {
        return None;
    }
    decode(c, &std::fs::read(&f).ok()?)
}

// ---------------------------------------------------------------- Hilfsprozess

/// `bitcubby.exe --clip-thumbs`: fehlende Vorschaubilder erzeugen, verwaiste löschen, Ende.
#[cfg(windows)]
pub fn main() -> u32 {
    if crate::security::is_elevated() {
        return 1;
    }
    let Some(d) = dir() else { return 1 };
    if std::fs::create_dir_all(&d).is_err() {
        return 1;
    }
    unsafe {
        windows_sys::Win32::System::Com::CoInitializeEx(std::ptr::null(), windows_sys::Win32::System::Com::COINIT_MULTITHREADED as u32);
    }
    if super::sys::mf_startup().is_err() {
        return 1;
    }
    let clips = scan(&super::config::load());
    let mut keep = BTreeSet::new();
    let (mut made, mut failed, mut first_err) = (0usize, 0usize, String::new());
    for c in clips.iter().take(MAX_THUMBS) {
        let k = key(&c.path);
        keep.insert(k.clone());
        if load(c).is_some() {
            continue;
        }
        // Bei Fehlern nichts speichern: beim nächsten Öffnen der Seite wird es erneut versucht
        let data = match make(&c.path) {
            Ok((w, h, dur, px)) => {
                made += 1;
                encode(c, w, h, (dur / 10_000).clamp(0, u32::MAX as i64) as u32, &px)
            }
            Err((step, e)) => {
                failed += 1;
                if first_err.is_empty() {
                    first_err = format!("{}: {step} – {} (0x{:08X})", c.name, e.message().trim(), e.code().0 as u32);
                }
                continue;
            }
        };
        let tmp = d.join(format!("{k}.tmp"));
        if std::fs::write(&tmp, &data).is_ok() && std::fs::rename(&tmp, d.join(&k)).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    // Aufräumen: nur eigene Dateien (Name genau wie oben), Unterordner und Fremdes bleiben unberührt
    if let Ok(rd) = std::fs::read_dir(&d) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let own = is_key(&n) || (n.len() == 24 && n.ends_with(".bct.tmp") && is_key(&n[..20]));
            if own && !keep.contains(&n) && e.file_type().is_ok_and(|t| t.is_file()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    if made + failed > 0 {
        let mut m = format!("Vorschaubilder: {made} erstellt");
        if failed > 0 {
            m.push_str(&format!(", {failed} nicht möglich (z. B. {first_err})"));
        }
        super::log::log(&m);
    }
    super::sys::mf_shutdown();
    0
}

pub const REPAIR_ARG: &str = "--clip-repair";
/// Rückgabewert von `--clip-repair`: `REPAIRED_BASE + n` = fertig, n Clips repariert
pub const REPAIRED_BASE: u32 = 0x4000;

/// `bitcubby.exe --clip-repair`: alle Clips prüfen und kaputte reparieren, Ende.
/// Nur auf Knopfdruck im Expertenmodus; ohne Media Foundation, nur eigener MP4-Leser.
#[cfg(windows)]
pub fn main_repair() -> u32 {
    if crate::security::is_elevated() {
        return 1;
    }
    let clips = scan(&super::config::load());
    let mut repaired = 0u32;
    for c in &clips {
        repaired += repair(c).is_some() as u32;
    }
    super::log::log(&format!("Clip-Prüfung: {} Clips geprüft, {repaired} repariert", clips.len()));
    REPAIRED_BASE + repaired.min(MAX_CLIPS as u32)
}

/// Liegt der Pfad auf einem festen lokalen Laufwerk (dort gibt es einen Papierkorb)?
#[cfg(windows)]
fn fixed_drive(p: &Path) -> bool {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(pre)) = p.components().next() else { return false };
    let letter = match pre.kind() {
        Prefix::Disk(l) | Prefix::VerbatimDisk(l) => l,
        _ => return false,
    };
    let root = crate::util::wide(&format!("{}:\\", letter as char));
    // 3 = DRIVE_FIXED
    unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) == 3 }
}

/// Datei in den Papierkorb legen. Ginge sie stattdessen endgültig verloren, fragt Windows nach.
#[cfg(windows)]
fn to_recycle_bin(p: &Path) -> bool {
    use windows_sys::Win32::UI::Shell::*;
    let mut from: Vec<u16> = p.as_os_str().to_string_lossy().encode_utf16().collect();
    from.extend_from_slice(&[0, 0]);
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING) as u16;
    let r = unsafe { SHFileOperationW(&mut op) };
    r == 0 && op.fAnyOperationsAborted == 0 && !p.exists()
}

/// Clip prüfen und bei defekten Kodier-Daten reparieren. Some = repariert (mit neuer Größe).
#[cfg(windows)]
fn repair(c: &Clip) -> Option<Clip> {
    use std::os::windows::fs::FileTimesExt;
    let p = c.path.to_string_lossy().into_owned();
    if !super::editor::path_ok(&p) || !fixed_drive(&c.path) {
        return None;
    }
    let part = c.path.with_extension("mp4.reparatur");
    let res = super::mp4fix::repair_to(&c.path, &part);
    let (from, to) = match res {
        Ok(Some(o)) => o,
        Ok(None) => return None,
        Err(e) => {
            // nur melden, was nach einem Fehler aussieht – fremde Formate sind normal
            if !matches!(e, "nicht prüfbar" | "kein passendes H.264-Video" | "fragmentierte MP4" | "kein Inhaltsverzeichnis" | "keine Bilddaten") {
                super::log::log(&format!("Clip-Prüfung {}: {e}", c.name));
            }
            return None;
        }
    };
    let fail = |why: &str| {
        let _ = std::fs::remove_file(&part);
        super::log::log(&format!("Reparatur von {} abgebrochen: {why} – Original unverändert", c.name));
        None
    };
    // Datum wie beim Original, damit die Galerie-Reihenfolge bleibt
    let Ok(meta) = std::fs::metadata(&c.path) else { return fail("Original nicht lesbar") };
    let mut times = std::fs::FileTimes::new();
    if let Ok(t) = meta.modified() {
        times = times.set_modified(t);
    }
    if let Ok(t) = meta.created() {
        times = times.set_created(t);
    }
    match std::fs::OpenOptions::new().write(true).open(&part) {
        Ok(f) => {
            let _ = f.set_times(times);
        }
        Err(_) => return fail("Kopie nicht beschreibbar"),
    }
    if !to_recycle_bin(&c.path) {
        return fail("Original konnte nicht in den Papierkorb (in Benutzung?)");
    }
    if std::fs::rename(&part, &c.path).is_err() {
        super::log::log(&format!("Reparierter Clip liegt als {} vor (Umbenennen fehlgeschlagen); Original im Papierkorb", part.display()));
        return None;
    }
    super::log::log(&format!(
        "Clip repariert: {} (Kodier-Daten berichtigt, Reihenfolge Typ {} → {}); Original im Papierkorb",
        c.name, from.poc_type, to.poc_type
    ));
    let m = std::fs::metadata(&c.path).ok()?;
    Some(Clip { path: c.path.clone(), name: c.name.clone(), len: m.len(), mtime: filetime(m.modified().unwrap_or(UNIX_EPOCH)) })
}

/// Ein Bild aus der Mitte des Clips: (Breite, Höhe, Dauer in 100 ns, Pixel).
/// Skaliert Windows nicht selbst auf Vorschaugröße, wird hier verkleinert.
#[cfg(windows)]
fn make(path: &Path) -> Result<(u32, u32, i64, Vec<u32>), (&'static str, windows::core::Error)> {
    use super::media;
    let fail = |step: &'static str| (step, windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
    let p = path.to_string_lossy().into_owned();
    if !super::editor::path_ok(&p) {
        return Err(fail("Pfad nicht erlaubt"));
    }
    // jeder Schritt mit Namen, damit das Protokoll sagt, wo es hakt
    fn at(step: &'static str) -> impl Fn(windows::core::Error) -> (&'static str, windows::core::Error) {
        move |e| (step, e)
    }
    let r = media::open(&p, true).map_err(at("Öffnen"))?;
    let v = media::streams(&r).video.ok_or_else(|| fail("kein Bild-Stream"))?;
    unsafe {
        r.SetStreamSelection(media::ANY_STREAM, false).ok();
        r.SetStreamSelection(v, true).map_err(at("Stream wählen"))?;
    }
    let (sw, sh, _) = media::video_format(&r, v);
    // RGB direkt vom Reader; fehlt dafür der Umwandler (manche Systeme, Wine), NV12 selbst umrechnen
    let (mut w, mut h, nv12) = match media::set_rgb(&r, v, sw, sh, MAX_W, MAX_H) {
        Ok((w, h)) => (w, h, false),
        Err(_) => {
            let (w, h) = media::set_nv12(&r, v).map_err(at("Bildausgabe"))?;
            (w, h, true)
        }
    };
    let dur = media::duration(&r);
    // Mitte; klappt das Springen nicht, eben vom Anfang
    if dur > 0 && media::seek(&r, dur / 2).is_err() {
        let _ = media::seek(&r, 0);
    }
    for _ in 0..600 {
        let rd = media::read(&r, v).map_err(at("Lesen"))?;
        if rd.changed {
            (w, h) = media::current_size(&r, v).map_err(at("Bildgröße"))?;
        }
        if let Some(s) = rd.sample {
            if w == 0 || h == 0 || w > 8192 || h > 8192 {
                return Err(fail("ungültige Bildgröße"));
            }
            let f = if nv12 {
                let show = if sh > 0 && sh <= h { sh } else { h };
                media::nv12_to_frame(&s, w, h, show).map_err(at("Bild umrechnen"))?
            } else {
                media::to_frame(&s, w, h).map_err(at("Bild kopieren"))?
            };
            let (w, h) = (f.w as u32, f.h as u32);
            if w <= MAX_W && h <= MAX_H {
                return Ok((w, h, dur, f.px));
            }
            let k = (MAX_W as f64 / w as f64).min(MAX_H as f64 / h as f64);
            let (nw, nh) = (((w as f64 * k) as u32).max(1), ((h as f64 * k) as u32).max(1));
            let img = crate::gfx::Image { w: f.w, h: f.h, px: f.px }.resized(nw as i32, nh as i32);
            return Ok((nw, nh, dur, img.px));
        }
        if rd.end {
            break;
        }
    }
    Err(fail("kein Bild gefunden"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(title("Fortnite 2026-12-04 21-15-03.mp4"), "Fortnite");
        assert_eq!(title("League of Legends 2026-12-04 21-15-03 (geschnitten).mp4"), "League of Legends (geschnitten)");
        assert_eq!(title("Mein Clip.mp4"), "Mein Clip");
        assert_eq!(title("MedalTVValorant20260423133236120.mp4"), "Valorant");
        assert_eq!(title("MedalTVLeagueofLegends20260417133625307.mp4"), "League of Legends");
        assert_eq!(title("MedalTVCounterStrike220260330200131439.mp4"), "Counter Strike 2");
        assert_eq!(title("MedalTVRocketLeague20260516204620245-trim-1778961034647.mp4"), "Rocket League (trim)");
        assert_eq!(title("MedalTVValorant20260423133236120 (geschnitten).mp4"), "Valorant (geschnitten)");
        assert_eq!(game_key("Counter-Strike 2"), game_key("Counter Strike 2"));
    }

    #[test]
    fn roundtrip() {
        let c = Clip { path: PathBuf::from(r"C:\x\a.mp4"), name: "a.mp4".into(), len: 1234, mtime: 99 };
        let px = vec![0xFF11_2233u32; 6];
        let b = encode(&c, 3, 2, 60_000, &px);
        let t = decode(&c, &b).unwrap();
        assert_eq!(t.dur_ms, 60_000);
        assert_eq!(t.img.unwrap().px, px);
        // anderer Clip-Stand → ungültig
        let c2 = Clip { mtime: 100, ..c };
        assert!(decode(&c2, &b).is_none());
        // falsche Länge
        assert!(decode(&c2, &b[..b.len() - 1]).is_none());
        assert!(is_key(&key(Path::new(r"C:\x\a.mp4"))));
        assert_eq!(key(Path::new(r"C:\X\A.mp4")), key(Path::new(r"c:\x\a.mp4")));
    }
}
