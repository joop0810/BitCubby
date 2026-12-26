//! Darstellung und Verhalten: Werte, Vorlagen, Farben. Plattformunabhängig.

use crate::gfx::Rgba;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Theme {
    Glass,
    Dark,
    Light,
    Minimal,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TitleMode {
    Always,
    Hover,
    Never,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Align {
    Left,
    Center,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconSize {
    S,
    M,
    L,
}

pub const ACCENTS: [(u32, &str); 5] =
    [(0xC4B08A, "Messing"), (0x7FA7D9, "Blau"), (0x8CC5A1, "Salbei"), (0xE0907A, "Koralle"), (0xB9A6E0, "Lavendel")];

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Style {
    pub theme: Theme,
    /// Deckkraft des Hintergrunds in Prozent (0–100)
    pub opacity: u8,
    /// Eckenradius in logischen Pixeln (0–24)
    pub radius: u8,
    pub blur: bool,
    pub shadow: bool,
    pub title: TitleMode,
    pub align: Align,
    pub icon: IconSize,
    /// 0xRRGGBB
    pub accent: u32,
}

impl Style {
    pub fn preset(t: Theme) -> Style {
        let base = Style {
            theme: t,
            opacity: 42,
            radius: 14,
            blur: true,
            shadow: true,
            title: TitleMode::Always,
            align: Align::Left,
            icon: IconSize::M,
            accent: 0xC4B08A,
        };
        match t {
            Theme::Glass => base,
            Theme::Dark => Style { opacity: 90, radius: 10, blur: false, ..base },
            Theme::Light => Style { opacity: 70, radius: 18, ..base },
            Theme::Minimal => Style { opacity: 0, blur: false, shadow: false, title: TitleMode::Never, ..base },
        }
    }

    /// Vorlage wechseln; Akzentfarbe, Symbolgröße und Ausrichtung bleiben.
    pub fn apply_preset(&mut self, t: Theme) {
        let (accent, icon, align) = (self.accent, self.icon, self.align);
        *self = Style { accent, icon, align, ..Style::preset(t) };
    }

    pub fn to_kv(&self, prefix: &str) -> String {
        let theme = match self.theme {
            Theme::Glass => "glass",
            Theme::Dark => "dark",
            Theme::Light => "light",
            Theme::Minimal => "minimal",
        };
        let title = match self.title {
            TitleMode::Always => "always",
            TitleMode::Hover => "hover",
            TitleMode::Never => "never",
        };
        let align = match self.align {
            Align::Left => "left",
            Align::Center => "center",
        };
        let icon = match self.icon {
            IconSize::S => "s",
            IconSize::M => "m",
            IconSize::L => "l",
        };
        format!(
            "{p}theme={theme}\n{p}opacity={}\n{p}radius={}\n{p}blur={}\n{p}shadow={}\n{p}title={title}\n{p}align={align}\n{p}icon={icon}\n{p}accent={:06X}\n",
            self.opacity,
            self.radius,
            self.blur as u8,
            self.shadow as u8,
            self.accent,
            p = prefix
        )
    }

    /// Setzt einen Wert aus der Konfigurationsdatei. Ungültiges wird ignoriert.
    pub fn set_kv(&mut self, key: &str, v: &str) -> bool {
        match key {
            "theme" => match v {
                "glass" => self.theme = Theme::Glass,
                "dark" => self.theme = Theme::Dark,
                "light" => self.theme = Theme::Light,
                "minimal" => self.theme = Theme::Minimal,
                _ => return false,
            },
            "opacity" => self.opacity = v.parse::<u8>().map_or(self.opacity, |n| n.min(100)),
            "radius" => self.radius = v.parse::<u8>().map_or(self.radius, |n| n.min(24)),
            "blur" => self.blur = v == "1",
            "shadow" => self.shadow = v == "1",
            "title" => match v {
                "always" => self.title = TitleMode::Always,
                "hover" => self.title = TitleMode::Hover,
                "never" => self.title = TitleMode::Never,
                _ => return false,
            },
            "align" => self.align = if v == "center" { Align::Center } else { Align::Left },
            "icon" => match v {
                "s" => self.icon = IconSize::S,
                "m" => self.icon = IconSize::M,
                "l" => self.icon = IconSize::L,
                _ => return false,
            },
            "accent" => match u32::from_str_radix(v, 16) {
                Ok(n) if n <= 0xFFFFFF => self.accent = n,
                _ => return false,
            },
            _ => return false,
        }
        true
    }
}

impl Default for Style {
    /// Standard beim ersten Start: Minimal (ohne Hintergrund, ohne Titel).
    fn default() -> Self {
        Style::preset(Theme::Minimal)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Behavior {
    /// Position und Größe sperren
    pub lock: bool,
    /// An anderen Bereichen und am Bildschirmrand einrasten
    pub snap: bool,
    /// Automatisch einrollen, wenn die Maus den Bereich verlässt
    pub autoroll: bool,
    /// Downloads aus dem Internet markieren
    pub mark_web: bool,
    /// Verdächtige Dateinamen markieren
    pub mark_spoof: bool,
    /// „Wer sperrt das?“ im Shift-Rechtsklickmenü des Explorers
    pub locks_menu: bool,
    /// Tastenkürzel „Audio-Ausgang wechseln“, 0 = keins
    pub key_audio: u32,
    /// Beim Start einmal nach Updates sehen (Standard: aus)
    pub update_check: bool,
    /// Auch Testversionen anbieten (Standard: aus)
    pub update_test: bool,
    /// Hauptschalter Desktop-Bereiche. Fehlt der Eintrag (ältere Version), bleiben sie an;
    /// bei einer neuen Installation setzt BitCubby ihn auf aus.
    pub areas: bool,
}

impl Default for Behavior {
    fn default() -> Self {
        Behavior { lock: false, snap: true, autoroll: false, mark_web: true, mark_spoof: true, locks_menu: true, key_audio: crate::keys::DEFAULT, update_check: false, update_test: false, areas: true }
    }
}

impl Behavior {
    pub fn to_kv(&self) -> String {
        format!(
            "lock={}\nsnap={}\nautoroll={}\nmark_web={}\nmark_spoof={}\nlocks_menu={}\nkey_audio={}\nupdate_check={}\nupdate_test={}\nareas={}\n",
            self.lock as u8,
            self.snap as u8,
            self.autoroll as u8,
            self.mark_web as u8,
            self.mark_spoof as u8,
            self.locks_menu as u8,
            self.key_audio,
            self.update_check as u8,
            self.update_test as u8,
            self.areas as u8
        )
    }
    pub fn set_kv(&mut self, key: &str, v: &str) -> bool {
        let b = v == "1";
        match key {
            "lock" => self.lock = b,
            "snap" => self.snap = b,
            "autoroll" => self.autoroll = b,
            "mark_web" => self.mark_web = b,
            "mark_spoof" => self.mark_spoof = b,
            "locks_menu" => self.locks_menu = b,
            "update_check" => self.update_check = b,
            "update_test" => self.update_test = b,
            "areas" => self.areas = b,
            "key_audio" => {
                // streng prüfen: nur Zahl, nur gültige Kombination
                let Some(k) = v.parse::<u32>().ok().filter(|&k| crate::keys::valid(k)) else { return false };
                self.key_audio = k;
            }
            _ => return false,
        }
        true
    }
}

pub struct Palette {
    pub tint: [u8; 3],
    pub fg: Rgba,
    pub muted: Rgba,
    pub border: Rgba,
    pub divider: Rgba,
    pub hover: Rgba,
    pub shadow: u8,
    /// Deckkraft des Schattens hinter Beschriftungen (für Lesbarkeit)
    pub label_shadow: u8,
}

pub fn palette(t: Theme) -> Palette {
    match t {
        Theme::Glass => Palette {
            tint: [22, 22, 28],
            fg: Rgba::new(244, 242, 238, 255),
            muted: Rgba::new(244, 242, 238, 158),
            border: Rgba::new(255, 255, 255, 40),
            divider: Rgba::new(255, 255, 255, 20),
            hover: Rgba::new(255, 255, 255, 26),
            shadow: 120,
            label_shadow: 110,
        },
        Theme::Dark => Palette {
            tint: [16, 16, 19],
            fg: Rgba::new(241, 239, 234, 255),
            muted: Rgba::new(241, 239, 234, 140),
            border: Rgba::new(255, 255, 255, 20),
            divider: Rgba::new(255, 255, 255, 16),
            hover: Rgba::new(255, 255, 255, 18),
            shadow: 150,
            label_shadow: 0,
        },
        Theme::Light => Palette {
            tint: [250, 249, 246],
            fg: Rgba::new(26, 26, 30, 255),
            muted: Rgba::new(26, 26, 30, 140),
            border: Rgba::new(255, 255, 255, 190),
            divider: Rgba::new(26, 26, 30, 20),
            hover: Rgba::new(26, 26, 30, 18),
            shadow: 100,
            label_shadow: 0,
        },
        Theme::Minimal => Palette {
            tint: [0, 0, 0],
            fg: Rgba::new(255, 255, 255, 255),
            muted: Rgba::new(255, 255, 255, 190),
            border: Rgba::new(255, 255, 255, 72),
            divider: Rgba::new(0, 0, 0, 0),
            hover: Rgba::new(255, 255, 255, 36),
            shadow: 0,
            label_shadow: 215,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kv_roundtrip() {
        let mut s = Style::preset(Theme::Light);
        s.accent = 0x7FA7D9;
        s.icon = IconSize::L;
        let mut t = Style::default();
        for line in s.to_kv("s.").lines() {
            let (k, v) = line.split_once('=').unwrap();
            assert!(t.set_kv(k.strip_prefix("s.").unwrap(), v));
        }
        assert_eq!(s, t);
        assert!(!t.set_kv("accent", "1000000"));
        assert!(t.set_kv("opacity", "250"));
        assert_eq!(t.opacity, 100);
    }
}
