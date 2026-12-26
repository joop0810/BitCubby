//! Einstellungen der Spiel-Clips: %APPDATA%\BitCubby\clips.cfg – einfache Textdatei, beim Lesen
//! streng geprüft. Wird von BitCubby geschrieben und vom Aufnahme-Prozess nur gelesen.

use std::path::PathBuf;

pub const LENGTHS: [u32; 5] = [15, 30, 60, 120, 180];
pub const HEIGHTS: [u32; 4] = [0, 1440, 1080, 720];
const MAX_FILE: u64 = 16 * 1024;
/// Geräte-IDs von Windows sind kurz (z. B. „{0.0.1.00000000}.{GUID}“)
const MAX_DEV: usize = 200;

/// Strg+F12: (Modifizierer << 16) | virtueller Tastencode
pub const DEFAULT_KEY: u32 = (0x0002 << 16) | 0x7B;
/// alter Standard Alt+F12; wird beim ersten Lesen auf Strg+F12 umgestellt
const OLD_DEFAULT_KEY: u32 = (0x0001 << 16) | 0x7B;
/// Stand der Datei (ab 2: Standardkürzel Strg+F12)
const VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// Spiel-Clips eingeschaltet (Aufnahme-Prozess läuft)
    pub enabled: bool,
    /// Clip-Länge in Sekunden (10–180)
    pub seconds: u32,
    /// höchste Bildhöhe, 0 = Original
    pub max_h: u32,
    pub fps: u32,
    /// 0 = Normal, 1 = Hoch
    pub quality: u8,
    pub game_audio: bool,
    pub mic: bool,
    /// Mikrofon-Geräte-ID, leer = Windows-Standard
    pub mic_dev: String,
    /// 0 = kein Tastenkürzel
    pub key: u32,
    /// eigener Speicherordner (nur lokale Pfade), leer = „Videos\BitClips“
    pub folder: String,
    /// Einblendung im Spiel beim Speichern
    pub overlay: bool,
    /// Ecke der Einblendung: 0 = oben rechts, 1 = oben links, 2 = unten rechts, 3 = unten links
    pub corner: u8,
    /// Ton beim Speichern: 0 = aus, 1 = dezent, 2 = Windows-Standard
    pub sound: u8,
    /// je Spiel ein Unterordner („BitClips\Fortnite\…“)
    pub subfolders: bool,
    /// Geschnittene Clips: 0 = als neue Datei speichern, 1 = Original überschreiben
    pub cut_mode: u8,
    /// Ordner für geschnittene Clips (nur lokale Pfade), leer = „<Clip-Ordner>\Geschnitten“
    pub cut_folder: String,
    /// beim Start schon gefragt, ob Spiel-Clips eingeschaltet werden sollen
    pub asked: bool,
    /// Expertenmodus: zusätzliche Werkzeuge in „Meine Clips“ (z. B. Clips reparieren)
    pub expert: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            enabled: false,
            seconds: 60,
            max_h: 1080,
            fps: 60,
            quality: 0,
            game_audio: true,
            mic: false,
            mic_dev: String::new(),
            key: DEFAULT_KEY,
            folder: String::new(),
            overlay: true,
            corner: 0,
            sound: 1,
            subfolders: true,
            cut_mode: 0,
            cut_folder: String::new(),
            asked: false,
            expert: false,
        }
    }
}

pub fn dev_valid(s: &str) -> bool {
    s.len() <= MAX_DEV && s.chars().all(|c| c.is_ascii_alphanumeric() || "{}.-_#&\\".contains(c))
}

impl Config {
    pub fn parse(text: &str) -> Config {
        let mut c = Config::default();
        let mut version = 1;
        for line in text.lines().take(100) {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            let n: Option<u32> = v.parse().ok();
            let b = match v {
                "1" | "true" => Some(true),
                "0" | "false" => Some(false),
                _ => None,
            };
            match k {
                "v" => version = n.unwrap_or(1),
                "enabled" => c.enabled = b.unwrap_or(c.enabled),
                "overlay" => c.overlay = b.unwrap_or(c.overlay),
                "subfolders" => c.subfolders = b.unwrap_or(c.subfolders),
                "asked" => c.asked = b.unwrap_or(c.asked),
                "expert" => c.expert = b.unwrap_or(c.expert),
                "cut_mode" => {
                    if let Some(n) = n.filter(|n| *n <= 1) {
                        c.cut_mode = n as u8;
                    }
                }
                "cut_folder" if v.is_empty() || crate::config::folder_allowed(v) => c.cut_folder = v.to_string(),
                "corner" => {
                    if let Some(n) = n.filter(|n| *n <= 3) {
                        c.corner = n as u8;
                    }
                }
                "sound" => {
                    if let Some(n) = n.filter(|n| *n <= 2) {
                        c.sound = n as u8;
                    }
                }
                "seconds" => {
                    if let Some(n) = n.filter(|n| (10..=180).contains(n)) {
                        c.seconds = n;
                    }
                }
                "max_h" => {
                    if let Some(n) = n.filter(|n| HEIGHTS.contains(n)) {
                        c.max_h = n;
                    }
                }
                "fps" => {
                    if let Some(n) = n.filter(|n| *n == 30 || *n == 60) {
                        c.fps = n;
                    }
                }
                "quality" => {
                    if let Some(n) = n.filter(|n| *n <= 1) {
                        c.quality = n as u8;
                    }
                }
                "game_audio" => c.game_audio = b.unwrap_or(c.game_audio),
                "mic" => c.mic = b.unwrap_or(c.mic),
                "mic_dev" => {
                    if dev_valid(v) {
                        c.mic_dev = v.to_string();
                    }
                }
                "key" => {
                    if let Some(n) = n.filter(|&n| key_valid(n)) {
                        c.key = n;
                    }
                }
                "folder" if v.is_empty() || crate::config::folder_allowed(v) => c.folder = v.to_string(),
                _ => {}
            }
        }
        if version < VERSION && c.key == OLD_DEFAULT_KEY {
            c.key = DEFAULT_KEY;
        }
        c
    }

    pub fn text(&self) -> String {
        format!(
            "# BitCubby – Spiel-Clips\nv={VERSION}\nenabled={}\nseconds={}\nmax_h={}\nfps={}\nquality={}\ngame_audio={}\nmic={}\nmic_dev={}\nkey={}\nfolder={}\noverlay={}\ncorner={}\nsound={}\nsubfolders={}\ncut_mode={}\ncut_folder={}\nasked={}\nexpert={}\n",
            self.enabled as u8,
            self.seconds,
            self.max_h,
            self.fps,
            self.quality,
            self.game_audio as u8,
            self.mic as u8,
            self.mic_dev,
            self.key,
            self.folder,
            self.overlay as u8,
            self.corner,
            self.sound,
            self.subfolders as u8,
            self.cut_mode,
            self.cut_folder,
            self.asked as u8,
            self.expert as u8
        )
    }

    /// Ändert sich etwas an der laufenden Aufnahme (dann neu starten)?
    pub fn needs_restart(&self, o: &Config) -> bool {
        self.max_h != o.max_h || self.fps != o.fps || self.quality != o.quality || self.game_audio != o.game_audio || self.mic != o.mic || self.mic_dev != o.mic_dev
    }

    /// Bitrate für die Ausgabegröße
    pub fn bitrate(&self, w: u32, h: u32) -> u32 {
        let bpp = if self.quality == 1 { 0.15 } else { 0.09 };
        let b = w as f64 * h as f64 * self.fps as f64 * bpp;
        b.clamp(3e6, 60e6) as u32
    }

    /// Zielordner: eigener Ordner oder „Videos\BitClips“
    pub fn target(&self) -> Option<PathBuf> {
        if !self.folder.is_empty() && crate::config::folder_allowed(&self.folder) {
            return Some(PathBuf::from(&self.folder));
        }
        crate::clips::save::clips_folder()
    }

    /// Zielordner für geschnittene Clips
    pub fn cut_target(&self) -> Option<PathBuf> {
        if !self.cut_folder.is_empty() && crate::config::folder_allowed(&self.cut_folder) {
            return Some(PathBuf::from(&self.cut_folder));
        }
        Some(self.target()?.join("Geschnitten"))
    }
}

/// 0 (kein Kürzel) oder Strg/Alt/Win (+ Shift) mit einer normalen Taste
pub fn key_valid(k: u32) -> bool {
    let m = k >> 16;
    let v = k & 0xFFFF;
    k == 0 || (m & !0xF == 0 && m & 0xB != 0 && (0x08..=0xFE).contains(&v) && !matches!(v, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5))
}

fn file() -> Option<PathBuf> {
    Some(crate::config::path()?.with_file_name("clips.cfg"))
}

fn read(p: &std::path::Path) -> Option<Config> {
    match std::fs::metadata(p) {
        Ok(m) if m.is_file() && m.len() <= MAX_FILE => Some(Config::parse(&std::fs::read_to_string(p).ok()?)),
        _ => None,
    }
}

pub fn load() -> Config {
    if let Some(c) = file().as_deref().and_then(read) {
        return c;
    }
    // Einstellungen des eigenständigen BitClips übernehmen (dort lief es immer, also „an“)
    if let Some(app) = std::env::var_os("APPDATA").map(PathBuf::from).filter(|p| p.is_absolute()) {
        if let Some(mut c) = read(&app.join("BitClips").join("bitclips.cfg")) {
            c.enabled = true;
            return c;
        }
    }
    Config::default()
}

/// Atomar schreiben (Temp-Datei + Umbenennen)
pub fn save(c: &Config) {
    let Some(p) = file() else { return };
    let tmp = p.with_extension("cfg.tmp");
    if std::fs::write(&tmp, c.text()).is_ok() {
        let _ = std::fs::rename(&tmp, p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_checks() {
        let c = Config {
            enabled: true,
            seconds: 180,
            max_h: 0,
            fps: 30,
            quality: 1,
            game_audio: false,
            mic: true,
            mic_dev: "{0.0.1.00000000}.{1234abcd-0000-0000-0000-000000000000}".into(),
            key: DEFAULT_KEY,
            folder: r"D:\Clips".into(),
            overlay: false,
            corner: 3,
            sound: 2,
            subfolders: false,
            cut_mode: 1,
            cut_folder: r"E:\Schnitt".into(),
            asked: true,
            expert: true,
        };
        assert_eq!(Config::parse(&c.text()), c);
        let bad = Config::parse("seconds=999\nmax_h=123\nfps=144\nquality=7\nmic=vielleicht\nkey=65\nfolder=\\\\server\\x\nmic_dev=a b\n");
        assert_eq!(bad, Config::default());
        assert!(key_valid(DEFAULT_KEY));
        // alter Standard Alt+F12 wird umgestellt, ein bewusst gewähltes Kürzel nicht
        assert_eq!(Config::parse("key=65659\n").key, DEFAULT_KEY);
        assert_eq!(Config::parse("v=2\nkey=65659\n").key, OLD_DEFAULT_KEY);
        assert_eq!(Config::parse("key=131137\n").key, 131137);
        assert!(key_valid(0));
        assert!(!key_valid(0x7B)); // ohne Modifizierer
        assert_eq!(Config::default().bitrate(1920, 1080), 11_197_440);
        assert_eq!(Config::default().bitrate(320, 240), 3_000_000);
    }
}
