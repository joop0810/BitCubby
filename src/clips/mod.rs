//! Spiel-Clips (früher das eigenständige „BitClips“).
//!
//! Aufbau: Die eigentliche Aufnahme läuft als zweiter Prozess `bitcubby.exe --clips`
//! (gleiche EXE, normale Benutzerrechte, in einem Job-Objekt: endet BitCubby, endet sie mit).
//! Stürzt dort ein Grafik- oder Tontreiber ab, bleiben Bereiche und Desktop unberührt.
//!
//! * BitCubby (`ui`): Einstellungen, Seite „Spiel-Clips“, startet/stoppt den Prozess.
//! * Aufnahme-Prozess (`run`): erkennt Spiele, hält die letzten Sekunden im Arbeitsspeicher,
//!   speichert auf Tastendruck. Meldet seinen Zustand per WM_COPYDATA – nur an ein BitCubby,
//!   das aus derselben EXE läuft; BitCubby nimmt die Meldung nur vom eigenen Kind-Prozess an.

pub mod audio;
pub mod config;
pub mod cut;
pub mod detect;
pub mod editor;
pub mod h264fix;
pub mod log;
pub mod mp4fix;
pub mod media;
pub mod names;
pub mod overlay;
pub mod player;
pub mod recorder;
pub mod ring;
pub mod run;
pub mod save;
pub mod sound;
pub mod sys;
pub mod thumbs;
pub mod ui;
pub mod video;

/// Befehlszeile des Aufnahme-Prozesses
pub const ARG: &str = "--clips";
/// Befehlszeile des Schnitt-Editors: `--clip-edit <Pfad>`
pub const EDIT_ARG: &str = "--clip-edit";
pub const CLASS: &str = "Bitwedel.BitCubby.Clips";
pub const MUTEX: &str = "Local\\Bitwedel.BitCubby.Clips";

/// Nachrichten BitCubby → Aufnahme (WM_APP + …)
pub const WM_CLIP_SAVE: u32 = 0x8000 + 40;
pub const WM_CLIP_RELOAD: u32 = 0x8000 + 41;
/// wParam 1 = Tastenkürzel vorübergehend frei geben (BitCubby nimmt gerade ein neues auf)
pub const WM_CLIP_PAUSE_KEY: u32 = 0x8000 + 42;

/// Einblendung und Ton zur Probe zeigen (Knopf „Vorschau“)
pub const WM_CLIP_PREVIEW: u32 = 0x8000 + 43;

/// Kennung für WM_COPYDATA: Zustand der Aufnahme („BCCP“)
pub const COPY_STATUS: usize = 0x4243_4350;
pub const MAX_WIRE: usize = 4096;
/// Exit-Code: nicht neu starten (z. B. Media Foundation fehlt)
pub const EXIT_NO_RETRY: u32 = 3;

/// Zustand, den der Aufnahme-Prozess meldet
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// Spiel (EXE-Name), das gerade aufgenommen wird
    pub game: Option<String>,
    /// Spiel ist im Vordergrund (dann keine Einblendungen)
    pub in_game: bool,
    /// MB im Arbeitsspeicher
    pub mb: u32,
    /// Sekunden im Puffer
    pub secs: u32,
    pub key_ok: bool,
    /// zählt bei jeder neuen Meldung hoch
    pub seq: u32,
    /// letzte Meldung: (erfolgreich?, Text)
    pub msg: Option<(bool, String)>,
}

fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(300).collect()
}

impl Status {
    pub fn wire(&self) -> String {
        let mut s = format!("key={}\ningame={}\nmb={}\nsecs={}\nseq={}\n", self.key_ok as u8, self.in_game as u8, self.mb, self.secs, self.seq);
        if let Some(g) = &self.game {
            s.push_str(&format!("game={}\n", clean(g)));
        }
        if let Some((ok, m)) = &self.msg {
            s.push_str(&format!("ok={}\nmsg={}\n", *ok as u8, clean(m)));
        }
        s
    }

    /// Streng lesen: unbekannte Schlüssel und zu lange Werte werden ignoriert
    pub fn parse(s: &str) -> Option<Status> {
        if s.len() > MAX_WIRE {
            return None;
        }
        let mut st = Status::default();
        let mut ok = None;
        let mut msg = None;
        for line in s.lines().take(20) {
            let (k, v) = line.split_once('=')?;
            let n = || v.parse::<u32>().ok();
            match k {
                "key" => st.key_ok = v == "1",
                "ingame" => st.in_game = v == "1",
                "mb" => st.mb = n()?.min(100_000),
                "secs" => st.secs = n()?.min(100_000),
                "seq" => st.seq = n()?,
                "game" if !v.is_empty() => st.game = Some(clean(v)),
                "ok" => ok = Some(v == "1"),
                "msg" => msg = Some(clean(v)),
                _ => {}
            }
        }
        if let (Some(o), Some(m)) = (ok, msg) {
            st.msg = Some((o, m));
        }
        Some(st)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire() {
        let s = Status { game: Some("game.exe".into()), in_game: true, mb: 412, secs: 60, key_ok: true, seq: 7, msg: Some((true, "Clip gespeichert:\nx.mp4".into())) };
        let back = Status::parse(&s.wire()).unwrap();
        assert_eq!(back.msg.as_ref().unwrap().1, "Clip gespeichert:x.mp4");
        assert_eq!(back.game, s.game);
        assert_eq!((back.mb, back.secs, back.seq, back.key_ok, back.in_game), (412, 60, 7, true, true));
        assert!(Status::parse("mb=abc").is_none());
        assert!(Status::parse(&"x".repeat(5000)).is_none());
    }
}
