//! Welches Programm ist das? Aus demselben Kern entstehen die Zentrale (BitCubby) und ihre
//! Module (BitClips, BitDesk, BitTools) – jedes als eigene EXE mit eigenem Prozess.
//!
//! Zentrale und Module sprechen über eine einzige Fensternachricht (`WM_MODUL`) miteinander.
//! Sie trägt nur eine Zahl, keine Daten: Mehr als einen Menüpunkt auslösen kann niemand damit.

use crate::settings::Page;

#[cfg(any(all(feature = "clips", feature = "desk"), all(feature = "clips", feature = "tools"), all(feature = "desk", feature = "tools")))]
compile_error!("Immer nur ein Programm bauen: cargo build -p zentrale (oder modul-clips, modul-desk, modul-tools)");

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Art {
    Zentrale,
    Clips,
    Desk,
    Tools,
}

pub const ART: Art = if cfg!(feature = "clips") {
    Art::Clips
} else if cfg!(feature = "desk") {
    Art::Desk
} else if cfg!(feature = "tools") {
    Art::Tools
} else {
    Art::Zentrale
};
pub const ZENTRALE: bool = matches!(ART, Art::Zentrale);
pub const CLIPS: bool = matches!(ART, Art::Clips);
pub const DESK: bool = matches!(ART, Art::Desk);
pub const TOOLS: bool = matches!(ART, Art::Tools);

pub const NAME: &str = match ART {
    Art::Zentrale => "BitCubby",
    Art::Clips => "BitClips",
    Art::Desk => "BitDesk",
    Art::Tools => "BitTools",
};
/// Fensterklasse des unsichtbaren Hauptfensters. Daran erkennt die Zentrale ihre Module.
/// („Bitwedel.BitClips.Tray“ gehört dem alten, eigenständigen BitClips.)
pub const KLASSE: &str = klasse(ART);
pub const fn klasse(a: Art) -> &'static str {
    match a {
        Art::Zentrale => "Bitwedel.BitCubby.Tray",
        Art::Clips => "Bitwedel.BitCubby.Modul.Clips",
        Art::Desk => "Bitwedel.BitCubby.Modul.Desk",
        Art::Tools => "Bitwedel.BitCubby.Modul.Tools",
    }
}
pub const MUTEX: &str = match ART {
    Art::Zentrale => "Local\\Bitwedel.BitCubby.Instance",
    Art::Clips => "Local\\Bitwedel.BitCubby.Modul.Clips",
    Art::Desk => "Local\\Bitwedel.BitCubby.Modul.Desk",
    Art::Tools => "Local\\Bitwedel.BitCubby.Modul.Tools",
};
/// Eigene Einstellungsdatei je Programm: Zwei Prozesse, die dieselbe Datei schreiben,
/// würden sich gegenseitig überschreiben.
pub const CFG: &str = match ART {
    Art::Zentrale => "bitcubby.cfg",
    Art::Clips => "clips-fenster.cfg",
    Art::Desk => "desk.cfg",
    Art::Tools => "tools.cfg",
};
/// Seite, mit der sich das Fenster öffnet
pub const STARTSEITE: Page = match ART {
    Art::Zentrale => Page::Module,
    Art::Clips => Page::Clips,
    Art::Desk => Page::Areas,
    Art::Tools => Page::Display,
};

// ---------------------------------------------------------------- Zentrale ↔ Module

/// WM_APP + 30, wParam = eines der Kommandos unten
pub const WM_MODUL: u32 = 0x8000 + 30;
pub const K_OEFFNEN: usize = 1;
pub const K_ENDE: usize = 2;
/// Beenden für ein Update: Einsortierte Desktop-Symbole bleiben versteckt, gleich geht es weiter.
pub const K_ENDE_UPDATE: usize = 3;
/// Die Sprache wurde in der Zentrale geändert.
pub const K_SPRACHE: usize = 4;
pub const K_CLIP_SPEICHERN: usize = 10;
pub const K_CLIP_GALERIE: usize = 11;
pub const K_CLIP_ORDNER: usize = 12;
pub const K_BEREICH_NEU: usize = 20;
pub const K_BEREICH_ORDNER: usize = 21;
pub const K_BEREICHE_ZEIGEN: usize = 22;
/// K_SEITE + n: n-te Seite aus `TOOL_PAGES`
pub const K_SEITE: usize = 30;

/// Umgebungsvariable, mit der die Zentrale ihre Module startet: ihre Prozess-ID.
pub const GASTGEBER: &str = "BITCUBBY_MODULE";
/// `modul.exe --beenden`: der laufenden Instanz Bescheid geben und auf ihr Ende warten.
pub const ARG_ENDE: &str = "--beenden";

/// Seiten der Werkzeuge: (Seite, Deutsch, Englisch)
pub const TOOL_PAGES: [(Page, &str, &str); 5] = [
    (Page::Display, "Monitor-Helligkeit und Ton …", "Monitor brightness and sound …"),
    (Page::Locks, "Wer sperrt eine Datei? …", "Who is locking a file? …"),
    (Page::Disk, "Speicherplatz …", "Disk usage …"),
    (Page::Startup, "Autostart …", "Startup apps …"),
    (Page::Hardware, "Hardware auslesen …", "Hardware overview …"),
];
