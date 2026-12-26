//! Modulverwaltung der Zentrale: laden, prüfen, starten, aktualisieren, entfernen.
//!
//! * Welche Module es in welcher Version gibt, steht in der signierten Update-Datei (`update.rs`).
//!   Sie nennt zu jedem Modul Größe und SHA-256.
//! * Ein Modul liegt unter `%LOCALAPPDATA%\BitCubby\Module\<id>\`: die EXE und daneben `modul.txt`,
//!   eine Kopie der signierten Datei, aus der es stammt.
//! * Vor JEDEM Start wird die Signatur dieser Kopie und dann die EXE dagegen geprüft. Eine
//!   ausgetauschte oder beschädigte Datei wird nicht gestartet, sondern neu geladen.
//! * Jedes Modul ist ein eigener Prozess. Stürzt eines ab, merken die anderen nichts davon.

use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::ptr::null;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, PostMessageW, MB_ICONWARNING, MB_OK};

use crate::produkt::{self, Art};
use crate::settings::{buttons_right, Act, C_DANGER, C_FG, C_MUTED, C_OK, CX, P};
use crate::text::Weight;
use crate::update::{self, Eintrag};
use crate::util::wide;
use crate::{autostart, bg, shell, tool_state};

/// Wie mit dem Modul gesprochen wird
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sprache {
    /// eigenes Modul, `WM_MODUL`
    Eigen(Art),
    /// BitSmooth: eigenes Programm unter der GPL. Nur über die Befehlszeile, kein gemeinsamer Code.
    Smooth,
}

pub struct Def {
    /// Name in der Update-Datei und Ordnername
    pub id: &'static str,
    pub name: &'static str,
    pub exe: &'static str,
    /// Repository, dessen Releases die EXE enthalten
    pub repo: &'static str,
    klasse: &'static str,
    sprache: Sprache,
    de: &'static str,
    en: &'static str,
}

pub const MODULE: [Def; 4] = [
    Def {
        id: "clips",
        name: "BitClips",
        exe: "bitclips.exe",
        repo: "joop0810/BitCubby",
        klasse: produkt::klasse(Art::Clips),
        sprache: Sprache::Eigen(Art::Clips),
        de: "Speichert im Spiel auf Tastendruck die letzten Sekunden als Video.",
        en: "Saves the last seconds of your game as a video at the press of a key.",
    },
    Def {
        id: "smooth",
        name: "BitSmooth",
        exe: "bitsmooth.exe",
        repo: "joop0810/BitSmooth",
        klasse: "BitSmoothShellHost",
        sprache: Sprache::Smooth,
        de: "Schwebende Glasleiste statt Taskleiste und Startmenü. Für Windows 11.",
        en: "A floating glass bar instead of the taskbar and Start menu. For Windows 11.",
    },
    Def {
        id: "desk",
        name: "BitDesk",
        exe: "bitdesk.exe",
        repo: "joop0810/BitCubby",
        klasse: produkt::klasse(Art::Desk),
        sprache: Sprache::Eigen(Art::Desk),
        de: "Ordnet Desktop-Symbole in Bereichen, zeigt Ordner live.",
        en: "Sorts desktop icons into areas, shows folders live.",
    },
    Def {
        id: "tools",
        name: "BitTools",
        exe: "bittools.exe",
        repo: "joop0810/BitCubby",
        klasse: produkt::klasse(Art::Tools),
        sprache: Sprache::Eigen(Art::Tools),
        de: "Monitor, Ton, gesperrte Dateien, Speicherplatz, Hardware.",
        en: "Display, sound, locked files, disk usage, hardware.",
    },
];

const NOCHMAL: Duration = Duration::from_secs(600);
const MAX_NEUSTARTS: usize = 3;
const ENDE_WARTEN: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Modul {
    /// geprüfte, vorhandene Version
    version: Option<String>,
    /// soll laufen
    an: bool,
    kind: Option<Child>,
    /// im Modul selbst beendet: bis zum nächsten Start der Zentrale in Ruhe lassen
    beendet: bool,
    arbeit: bool,
    fehler: Option<String>,
    neustarts: Vec<Instant>,
    /// beim letzten Blick lief es (nur damit die Seite „Module“ sich von selbst auffrischt)
    lief: bool,
    /// frühester nächster Versuch, ein fehlendes Modul zu laden
    versuch: Option<Instant>,
}

#[derive(Default)]
struct State {
    m: [Modul; MODULE.len()],
}

tool_state!(State);

// ---------------------------------------------------------------- Dateien

fn ordner(d: &Def) -> Option<PathBuf> {
    let base = shell::known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData)?;
    Some(PathBuf::from(base).join("BitCubby").join("Module").join(d.id))
}

fn liste() -> Option<PathBuf> {
    Some(crate::config::path()?.with_file_name("module.cfg"))
}

/// „clips=1“ je Zeile. Unbekanntes wird ignoriert.
fn liste_lesen(text: &str) -> [Option<bool>; MODULE.len()] {
    let mut out = [None; MODULE.len()];
    for l in text.lines().take(50) {
        let Some((k, v)) = l.trim().split_once('=') else { continue };
        if let Some(i) = MODULE.iter().position(|d| d.id == k) {
            out[i] = Some(v == "1");
        }
    }
    out
}

fn liste_speichern() {
    let Some(p) = liste() else { return };
    let text = with(|s| {
        // nur, was gewollt oder vorhanden ist
        MODULE.iter().zip(&s.m).filter(|(_, m)| m.an || m.version.is_some()).map(|(d, m)| format!("{}={}\n", d.id, m.an as u8)).collect::<String>()
    });
    let Some(text) = text else { return };
    let tmp = p.with_extension("cfg.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, p);
    }
}

/// Vorhandene EXE gegen ihre signierte Beschreibung prüfen. Die Datei bleibt dabei für alle
/// anderen schreibgeschützt offen, damit sie zwischen Prüfung und Start niemand austauscht.
fn geprueft(d: &Def) -> Result<(std::fs::File, PathBuf, Eintrag), String> {
    let kaputt = || tr!("Die Dateien des Moduls fehlen oder wurden verändert.", "The module's files are missing or were changed.").to_string();
    let dir = ordner(d).ok_or_else(kaputt)?;
    let zettel = dir.join("modul.txt");
    if !std::fs::metadata(&zettel).is_ok_and(|m| m.is_file() && m.len() <= update::MAX_MANIFEST) {
        return Err(kaputt());
    }
    let e = update::lesen(&std::fs::read(&zettel).map_err(|_| kaputt())?)?.modul(d.id).ok_or_else(kaputt)?;
    let exe = dir.join(d.exe);
    let mut f = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&exe).map_err(|_| kaputt())?;
    if f.metadata().map_or(0, |m| m.len()) != e.size {
        return Err(kaputt());
    }
    let mut data = Vec::with_capacity(e.size as usize);
    std::io::Read::read_to_end(&mut f, &mut data).map_err(|_| kaputt())?;
    if !e.passt(&data) {
        return Err(kaputt());
    }
    Ok((f, exe, e))
}

/// Laden, prüfen, einsetzen. Läuft das Modul, wird es vorher beendet. Blockiert – nicht im UI-Thread.
fn einrichten(d: &Def, fortschritt: &dyn Fn(u64, u64)) -> Result<String, String> {
    let kat = update::eigener_katalog()?;
    let e = kat.modul(d.id).ok_or_else(|| trf!("{} gibt es für diese Version von BitCubby noch nicht.", "{} is not available for this version of BitCubby yet.", d.name))?;
    let data = update::laden(&format!("https://github.com/{}/releases/download/v{}/{}", d.repo, e.version, d.exe), update::MAX_EXE, fortschritt)?;
    if !e.passt(&data) {
        return Err(tr!("Die geladene Datei passt nicht zur signierten Beschreibung – NICHT installiert.", "The downloaded file doesn't match the signed description – NOT installed.").into());
    }
    let dir = ordner(d).ok_or(tr!("Der Ordner für Module fehlt.", "The folder for modules is missing."))?;
    std::fs::create_dir_all(&dir).map_err(|e| trf!("Der Ordner für Module ließ sich nicht anlegen ({e}).", "The folder for modules could not be created ({e})."))?;
    let (exe, neu, alt) = (dir.join(d.exe), dir.join("neu.tmp"), dir.join("alt.tmp"));
    std::fs::write(&neu, &data).map_err(|e| trf!("Schreiben fehlgeschlagen ({e}).", "Writing failed ({e})."))?;
    if std::fs::read(&neu).ok().as_deref() != Some(&data[..]) {
        let _ = std::fs::remove_file(&neu);
        return Err(tr!("Neue Datei wurde beim Speichern verändert (Virenscanner?).", "New file was changed while saving (virus scanner?).").into());
    }
    if !beenden(d, true) {
        let _ = std::fs::remove_file(&neu);
        return Err(trf!("{} ließ sich nicht beenden.", "{} could not be closed.", d.name));
    }
    let _ = std::fs::remove_file(&alt);
    // eine EXE, die noch irgendwo läuft, lässt sich umbenennen, aber nicht überschreiben
    let gab = exe.exists();
    if gab {
        std::fs::rename(&exe, &alt).map_err(|e| trf!("Alte Version ließ sich nicht sichern ({e}).", "Could not back up the old version ({e})."))?;
    }
    let fertig = std::fs::rename(&neu, &exe).and_then(|_| {
        let tmp = dir.join("modul.tmp");
        std::fs::write(&tmp, &kat.roh)?;
        std::fs::rename(&tmp, dir.join("modul.txt"))
    });
    if let Err(e) = fertig {
        if gab {
            let _ = std::fs::remove_file(&exe);
            let _ = std::fs::rename(&alt, &exe);
        }
        return Err(trf!("Schreiben fehlgeschlagen ({e}).", "Writing failed ({e})."));
    }
    let _ = std::fs::remove_file(&alt);
    Ok(e.version.clone())
}

// ---------------------------------------------------------------- Prozesse

fn fenster(d: &Def) -> Option<HWND> {
    let h = unsafe { FindWindowW(wide(d.klasse).as_ptr(), null()) };
    (!h.is_null()).then_some(h)
}

/// Läuft dort die EXE aus unserem Modulordner? Wer sich eine eigene Kopie gestartet hat, behält sie.
fn gehoert_uns(d: &Def, h: HWND) -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, &mut pid) };
    let (Some(a), Some(o)) = (crate::hardware::exe_path_of(pid), ordner(d)) else { return false };
    a.eq_ignore_ascii_case(&o.join(d.exe).to_string_lossy())
}

fn sende(d: &Def, k: usize) -> bool {
    let Some(h) = fenster(d) else { return false };
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(h, &mut pid);
        // Sein Fenster darf nach vorne kommen
        AllowSetForegroundWindow(pid);
        PostMessageW(h, produkt::WM_MODUL, k, 0) != 0
    }
}

fn starten(d: &Def) -> Result<Child, String> {
    let (datei, exe, _) = geprueft(d)?;
    let mut c = Command::new(&exe);
    c.env(produkt::GASTGEBER, std::process::id().to_string());
    if let Some(dir) = exe.parent() {
        c.current_dir(dir);
    }
    let kind = c.spawn().map_err(|e| trf!("{} ließ sich nicht starten ({e}).", "{} could not be started ({e}).", d.name));
    drop(datei);
    kind
}

/// Beenden und warten. `true`, wenn es danach nicht mehr läuft. Blockiert.
fn beenden(d: &Def, update: bool) -> bool {
    if fenster(d).is_none() {
        return true;
    }
    match d.sprache {
        Sprache::Eigen(_) => {
            sende(d, if update { produkt::K_ENDE_UPDATE } else { produkt::K_ENDE });
        }
        Sprache::Smooth => {
            // gibt die Windows-Taskleiste zurück und kommt erst danach wieder
            let Ok((_datei, exe, _)) = geprueft(d) else { return false };
            let _ = Command::new(exe).arg("--quit").spawn();
        }
    }
    let t = Instant::now();
    while t.elapsed() < ENDE_WARTEN {
        if fenster(d).is_none() {
            // Das Fenster ist weg; der Prozess braucht noch einen Moment, um zu speichern
            std::thread::sleep(Duration::from_millis(300));
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

// ---------------------------------------------------------------- Ablauf in der Zentrale

/// Beim Start. `alt`: Es gab schon Einstellungen aus der Zeit vor den Modulen.
pub fn init(alt: bool) {
    let text = liste().filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() <= 4096)).and_then(|p| std::fs::read_to_string(p).ok());
    let neu = text.is_none();
    let mut gewollt = liste_lesen(text.as_deref().unwrap_or(""));
    if neu && alt {
        // Wer von einer Version ohne Module kommt, behält, was er benutzt hat
        gewollt = bisher_benutzt(crate::clips::config::load().enabled, crate::hat_bereiche());
    }
    with(|s| {
        for ((d, m), g) in MODULE.iter().zip(s.m.iter_mut()).zip(gewollt) {
            m.version = geprueft(d).ok().map(|(_, _, e)| e.version.clone());
            m.an = g.unwrap_or(false);
        }
    });
    if neu {
        liste_speichern();
        if alt {
            crate::toast::show(tr!("BitCubby besteht jetzt aus Modulen – deine werden geladen", "BitCubby now consists of modules – yours are being downloaded"));
        }
    }
    for i in 0..MODULE.len() {
        anwerfen(i);
    }
    nachziehen();
}

fn bisher_benutzt(clips: bool, bereiche: bool) -> [Option<bool>; MODULE.len()] {
    std::array::from_fn(|i| match MODULE[i].id {
        "clips" => clips.then_some(true),
        "desk" => bereiche.then_some(true),
        "tools" => Some(true),
        _ => None,
    })
}

/// Starten, wenn es laufen soll, da ist und noch nicht läuft.
fn anwerfen(i: usize) {
    let d = &MODULE[i];
    let bereit = with(|s| {
        let m = &s.m[i];
        m.an && m.version.is_some() && m.kind.is_none() && !m.arbeit && !m.beendet
    });
    if bereit != Some(true) || fenster(d).is_some() {
        return;
    }
    match starten(d) {
        Ok(kind) => {
            with(|s| {
                s.m[i].kind = Some(kind);
                s.m[i].fehler = None;
            });
        }
        Err(e) => {
            with(|s| {
                // Nicht heil: wie „fehlt“ behandeln, dann wird es neu geladen
                s.m[i].version = None;
                s.m[i].fehler = Some(e);
            });
            notfall(d);
        }
    }
}

/// BitDesk fehlt, obwohl Symbole einsortiert sind: Sie dürfen nicht verschwunden bleiben.
fn notfall(d: &Def) {
    if d.id == "desk" && fenster(d).is_none() {
        crate::symbole_zeigen();
    }
}

/// Installierte Module auf den Stand bringen, der zu dieser Zentrale gehört (nach einem Update).
fn nachziehen() {
    let da: Vec<(usize, String)> = with(|s| s.m.iter().enumerate().filter_map(|(i, m)| Some((i, m.version.clone()?))).collect()).unwrap_or_default();
    if da.is_empty() || !da.iter().any(|(i, v)| MODULE[*i].repo == "joop0810/BitCubby" && update::neuer(crate::VERSION, v)) {
        return;
    }
    bg::run(|| {
        let kat = update::eigener_katalog();
        Box::new(move || {
            for i in kat.map(|k| veraltet(&k)).unwrap_or_default() {
                holen(i);
            }
        })
    });
}

/// Vorhandene Module, für die der Katalog eine höhere Version nennt
pub fn veraltet(kat: &update::Katalog) -> Vec<usize> {
    with(|s| {
        (0..MODULE.len())
            .filter(|&i| {
                let (Some(v), Some(e)) = (&s.m[i].version, kat.modul(MODULE[i].id)) else { return false };
                update::neuer(&e.version, v)
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Laden oder aktualisieren (im Hintergrund), danach starten, falls es laufen soll.
pub fn holen(i: usize) {
    if with(|s| std::mem::replace(&mut s.m[i].arbeit, true)) != Some(false) {
        return;
    }
    with(|s| s.m[i].fehler = None);
    crate::settings::invalidate();
    bg::run(move || {
        let r = einrichten(&MODULE[i], &|_, _| {});
        Box::new(move || {
            let ok = r.is_ok();
            let zu = fenster(&MODULE[i]).is_none();
            with(|s| {
                let m = &mut s.m[i];
                if zu {
                    // Den alten Prozess haben wir selbst beendet, das war niemand im Modul
                    m.kind = None;
                }
                m.arbeit = false;
                m.beendet = false;
                match r {
                    Ok(v) => (m.version, m.versuch) = (Some(v), None),
                    Err(e) => (m.fehler, m.versuch) = (Some(e), Some(Instant::now() + NOCHMAL)),
                }
            });
            liste_speichern();
            anwerfen(i);
            if !ok {
                notfall(&MODULE[i]);
            }
            crate::settings::invalidate();
        })
    });
}

/// Alle paar Sekunden: abgestürzte neu starten, fehlende laden
pub fn tick() {
    for i in 0..MODULE.len() {
        let laeuft = fenster(&MODULE[i]).is_some();
        if with(|s| std::mem::replace(&mut s.m[i].lief, laeuft)) == Some(!laeuft) {
            crate::settings::invalidate();
        }
        let aus = with(|s| {
            let m = &mut s.m[i];
            let code = m.kind.as_mut()?.try_wait().ok().flatten()?;
            m.kind = None;
            Some(code.success())
        })
        .flatten();
        match aus {
            // Im Modul auf „Beenden“ geklickt. BitSmooth startet sich beim Update selbst neu.
            Some(true) => {
                with(|s| s.m[i].beendet = !s.m[i].arbeit);
                crate::settings::invalidate();
            }
            Some(false) => {
                let aufgeben = with(|s| {
                    let m = &mut s.m[i];
                    let jetzt = Instant::now();
                    m.neustarts.retain(|t| jetzt.duration_since(*t) < NOCHMAL);
                    m.neustarts.push(jetzt);
                    m.neustarts.len() > MAX_NEUSTARTS
                });
                if aufgeben == Some(true) {
                    with(|s| {
                        s.m[i].beendet = true;
                        s.m[i].fehler = Some(tr!("Mehrfach abgestürzt. Zum erneuten Versuch aus- und wieder einschalten.", "Crashed several times. Turn it off and on again to retry.").into());
                    });
                    notfall(&MODULE[i]);
                }
                crate::settings::invalidate();
                // Neu starten erst beim nächsten Mal: BitSmooth hat dafür einen eigenen Wächter
                continue;
            }
            None => {}
        }
        let fehlt = with(|s| {
            let m = &s.m[i];
            m.an && m.version.is_none() && !m.arbeit && m.versuch.is_none_or(|t| Instant::now() >= t)
        });
        if fehlt == Some(true) {
            holen(i);
        } else {
            anwerfen(i);
        }
    }
}

/// Beim Beenden der Zentrale. Blockiert, bis alle Module zu sind (höchstens einige Sekunden).
pub fn ende(update: bool) {
    let t: Vec<_> = MODULE
        .iter()
        .filter(|d| fenster(d).is_some_and(|h| gehoert_uns(d, h)))
        // Beim Update läuft BitSmooth einfach weiter, die neue Zentrale findet es wieder
        .filter(|d| !(update && d.sprache == Sprache::Smooth))
        .map(|d| std::thread::spawn(move || beenden(d, update)))
        .collect();
    for h in t {
        let _ = h.join();
    }
}

pub fn sprache_geaendert() {
    for d in MODULE.iter().filter(|d| matches!(d.sprache, Sprache::Eigen(_))) {
        sende(d, produkt::K_SPRACHE);
    }
}

// ---------------------------------------------------------------- Bedienung

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MAct {
    Laden,
    Oeffnen,
    Schalter,
    Entfernen,
}

pub fn act(hwnd: HWND, i: usize, a: MAct) {
    let Some(d) = MODULE.get(i) else { return };
    if with(|s| s.m[i].arbeit) != Some(false) {
        return;
    }
    match a {
        MAct::Laden => {
            with(|s| s.m[i].an = true);
            holen(i);
        }
        MAct::Oeffnen => oeffnen(i),
        MAct::Schalter => {
            let an = with(|s| {
                let m = &mut s.m[i];
                // Läuft es gerade nicht, obwohl es soll, heißt der Klick: wieder starten
                m.an = !(m.an && !m.beendet);
                (m.beendet, m.fehler) = (false, None);
                m.neustarts.clear();
                m.an
            });
            liste_speichern();
            if an == Some(true) {
                anwerfen(i);
            } else {
                im_hintergrund(i, false);
            }
        }
        MAct::Entfernen => {
            let q = trf!("{} entfernen?\n\nDeine Einstellungen und Dateien bleiben erhalten. Du kannst es jederzeit wieder laden.", "Remove {}?\n\nYour settings and files are kept. You can download it again at any time.", d.name);
            if shell::confirm(hwnd, &q) {
                with(|s| s.m[i].an = false);
                im_hintergrund(i, true);
            }
        }
    }
    crate::settings::invalidate();
}

/// Beenden und auf Wunsch löschen
fn im_hintergrund(i: usize, loeschen: bool) {
    with(|s| s.m[i].arbeit = true);
    bg::run(move || {
        let d = &MODULE[i];
        let zu = beenden(d, false);
        let weg = zu && loeschen && {
            match d.id {
                "desk" => drop(autostart::set_menu(false)),
                "tools" => drop(autostart::set_locks_menu(false)),
                _ => {}
            }
            ordner(d).is_some_and(|o| !o.exists() || std::fs::remove_dir_all(o).is_ok())
        };
        Box::new(move || {
            with(|s| {
                let m = &mut s.m[i];
                m.arbeit = false;
                m.kind = None;
                if weg {
                    m.version = None;
                }
                if !zu || loeschen && !weg {
                    m.fehler = Some(tr!("Hat nicht geklappt – das Modul läuft vermutlich noch.", "That did not work – the module is probably still running.").into());
                }
            });
            liste_speichern();
        })
    });
}

fn oeffnen(i: usize) {
    let d = &MODULE[i];
    with(|s| s.m[i].beendet = false);
    if fenster(d).is_none() {
        with(|s| s.m[i].an = true);
        liste_speichern();
        anwerfen(i);
        return;
    }
    match d.sprache {
        Sprache::Eigen(_) => {
            sende(d, produkt::K_OEFFNEN);
        }
        // Ein zweiter Start zeigt die Einstellungen der laufenden Instanz
        Sprache::Smooth => {
            if let Err(e) = starten(d) {
                shell::message(std::ptr::null_mut(), &e, MB_ICONWARNING | MB_OK);
            }
        }
    }
}

// ---------------------------------------------------------------- Tray-Menü

/// Kennungen im Menü: BASIS + Modul · 20 + Eintrag
const BASIS: usize = 1000;

/// Untermenü je vorhandenem Modul
pub fn menue(menu: &shell::Menu) {
    let da = with(|s| s.m.iter().map(|m| m.version.is_some()).collect::<Vec<_>>()).unwrap_or_default();
    for (i, d) in MODULE.iter().enumerate().filter(|(i, _)| da.get(*i) == Some(&true)) {
        let sub = shell::Menu::new();
        let id = |k: usize| BASIS + i * 20 + k;
        if fenster(d).is_none() {
            sub.item(id(0), tr!("Starten", "Start"));
            menu.sub(d.name, sub, true);
            continue;
        }
        for (k, (t, _)) in eintraege(d).iter().enumerate() {
            sub.item(id(k + 1), t);
        }
        if d.sprache == Sprache::Eigen(Art::Tools) {
            crate::audio_menue(&sub);
        }
        sub.item(id(0), tr!("Einstellungen …", "Settings …"));
        menu.sub(d.name, sub, true);
    }
}

fn eintraege(d: &Def) -> Vec<(&'static str, usize)> {
    match d.sprache {
        Sprache::Eigen(Art::Clips) => vec![
            (tr!("Clip speichern", "Save clip"), produkt::K_CLIP_SPEICHERN),
            (tr!("Meine Clips …", "My clips …"), produkt::K_CLIP_GALERIE),
            (tr!("Clip-Ordner öffnen", "Open clips folder"), produkt::K_CLIP_ORDNER),
        ],
        Sprache::Eigen(Art::Desk) => vec![
            (tr!("Neuer Bereich …", "New area …"), produkt::K_BEREICH_NEU),
            (tr!("Neuer Ordner-Bereich …", "New folder area …"), produkt::K_BEREICH_ORDNER),
            (tr!("Bereiche ein-/ausblenden", "Show or hide areas"), produkt::K_BEREICHE_ZEIGEN),
        ],
        Sprache::Eigen(Art::Tools) => produkt::TOOL_PAGES.iter().enumerate().map(|(n, (_, de, en))| (tr!(*de, *en), produkt::K_SEITE + n)).collect(),
        _ => Vec::new(),
    }
}

/// Auswahl aus dem Tray-Menü; `false`, wenn sie keinem Modul gehört
pub fn menue_wahl(n: usize) -> bool {
    let Some(n) = n.checked_sub(BASIS) else { return false };
    let (i, k) = (n / 20, n % 20);
    let Some(d) = MODULE.get(i) else { return false };
    if k == 0 {
        oeffnen(i);
    } else if let Some((_, kommando)) = eintraege(d).get(k - 1) {
        sende(d, *kommando);
    }
    true
}

// ---------------------------------------------------------------- Seite „Module“

pub fn page(p: &mut P) -> f32 {
    let x = CX;
    let w = p.w - 34.0 - x;
    let mut y = 76.0;
    p.para(
        tr!("Lade nur, was du brauchst. Jedes Modul ist ein eigenes Programm, BitCubby startet es und hält es aktuell.", "Download only what you need. Every module is a program of its own; BitCubby starts it and keeps it up to date."),
        x,
        y,
        12.0,
        C_MUTED,
        w,
        2,
    );
    y += 40.0;
    let h = 76.0;
    ST.with(|c| {
        let Ok(s) = c.try_borrow() else { return };
        for (i, (d, m)) in MODULE.iter().zip(&s.m).enumerate() {
            p.card(x, y, w, h);
            let a = |k: MAct| Act::Modul(i, k);
            let laeuft = m.version.is_some() && fenster(d).is_some();
            let mut links = x + w - 18.0;
            if m.arbeit {
                let t = tr!("Einen Moment …", "One moment …");
                let tw = p.text_w(t, 12.0, Weight::Normal);
                p.text_c(t, links - tw, y + h / 2.0, 12.0, Weight::Normal, C_MUTED, tw + 2.0);
                links -= tw + 12.0;
            } else if m.version.is_none() {
                links = buttons_right(p, links, y + 22.0, &[(tr!("Laden", "Download"), 1, a(MAct::Laden))]);
            } else {
                p.toggle(links - 38.0, y + h / 2.0, m.an && !m.beendet, true, a(MAct::Schalter));
                links = buttons_right(p, links - 52.0, y + 22.0, &[(tr!("Öffnen", "Open"), 0, a(MAct::Oeffnen)), (tr!("Entfernen", "Remove"), 2, a(MAct::Entfernen))]);
            }
            let tw = links - x - 26.0;
            let nw = p.text_c(d.name, x + 18.0, y + 20.0, 14.0, Weight::Semi, C_FG, tw);
            if let Some(v) = &m.version {
                p.text_c(v, x + 26.0 + nw, y + 21.0, 11.5, Weight::Normal, C_MUTED, 80.0);
            }
            p.text_c(tr!(d.de, d.en), x + 18.0, y + 39.0, 11.5, Weight::Normal, C_MUTED, tw);
            let (t, col) = match (&m.fehler, &m.version) {
                (Some(e), _) => (e.as_str(), C_DANGER),
                (_, None) => (tr!("Nicht geladen", "Not downloaded"), C_MUTED),
                _ if laeuft => (tr!("Läuft", "Running"), C_OK),
                _ if m.an && !m.beendet => (tr!("Startet …", "Starting …"), C_MUTED),
                _ => (tr!("Aus", "Off"), C_MUTED),
            };
            p.text_c(t, x + 18.0, y + 58.0, 11.5, Weight::Normal, col, tw);
            y += h + 10.0;
        }
    });
    y
}

// ---------------------------------------------------------------- Selbsttest (für den GitHub-Ablauf)

/// `bitcubby.exe --selbsttest <Protokoll>`: jedes Modul der eigenen Version wirklich laden, prüfen,
/// starten, beenden und entfernen. Liefert den Exit-Code.
pub fn selbsttest(protokoll: Option<String>) -> i32 {
    let mut log = String::new();
    let mut fehler = 0;
    if liste().is_none_or(|p| p.exists()) || MODULE.iter().any(|d| ordner(d).is_none_or(|o| o.exists())) {
        // Löscht am Ende die geladenen Module – das darf nie eine benutzte Installation treffen
        return 100;
    }
    for d in &MODULE {
        let r = (|| -> Result<String, String> {
            let v = einrichten(d, &|_, _| {})?;
            let mut kind = starten(d)?;
            let t = Instant::now();
            while fenster(d).is_none() {
                if let Ok(Some(c)) = kind.try_wait() {
                    return Err(format!("endet sofort: {c}"));
                }
                if t.elapsed() > Duration::from_secs(30) {
                    return Err("kein Fenster nach 30 s".into());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            // Es soll nicht nur starten, sondern auch bleiben
            std::thread::sleep(Duration::from_secs(4));
            if fenster(d).is_none() {
                return Err("nach 4 s wieder weg".into());
            }
            if !beenden(d, false) {
                return Err("lässt sich nicht beenden".into());
            }
            if let Ok(Some(c)) = kind.try_wait() {
                if !c.success() {
                    return Err(format!("endet mit {c}"));
                }
            }
            // Eine veränderte EXE darf nicht starten
            let exe = ordner(d).ok_or("Ordner")?.join(d.exe);
            let mut b = std::fs::read(&exe).map_err(|e| e.to_string())?;
            let n = b.len();
            b[n - 1] ^= 1;
            let mut versuch = 0;
            while let Err(e) = std::fs::write(&exe, &b) {
                versuch += 1;
                if versuch > 50 {
                    return Err(format!("EXE bleibt gesperrt: {e}"));
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            if geprueft(d).is_ok() {
                return Err("veränderte EXE wird nicht erkannt".into());
            }
            Ok(v)
        })();
        match r {
            Ok(v) => log.push_str(&format!("ok      {} {v}\n", d.name)),
            Err(e) => {
                fehler += 1;
                log.push_str(&format!("FEHLER  {}: {e}\n", d.name));
            }
        }
        if let Some(o) = ordner(d) {
            let _ = std::fs::remove_dir_all(o);
        }
    }
    if let Some(p) = protokoll {
        let _ = std::fs::write(p, &log);
    }
    fehler
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liste() {
        let l = liste_lesen("clips=1\n desk=0\nquatsch\nfremd=1\ntools=ja\n");
        let von = |id: &str| l[MODULE.iter().position(|d| d.id == id).unwrap()];
        assert_eq!((von("clips"), von("desk"), von("tools"), von("smooth")), (Some(true), Some(false), Some(false), None));
        assert!(liste_lesen("").iter().all(Option::is_none));
    }

    #[test]
    fn wer_umsteigt_behaelt_was_er_hatte() {
        let g = |c, b| MODULE.iter().zip(bisher_benutzt(c, b)).filter(|(_, x)| *x == Some(true)).map(|(d, _)| d.id).collect::<Vec<_>>();
        assert_eq!(g(true, true), ["clips", "desk", "tools"]);
        assert_eq!(g(false, false), ["tools"]);
    }

    #[test]
    fn namen_sind_eindeutig() {
        for (i, a) in MODULE.iter().enumerate() {
            assert!(a.exe.ends_with(".exe") && a.id.bytes().all(|b| b.is_ascii_lowercase()));
            // Nur eigene Repositories, sonst könnte ein Tippfehler fremde Programme laden
            assert!(a.repo.starts_with("joop0810/"));
            for b in &MODULE[i + 1..] {
                assert!(a.id != b.id && a.exe != b.exe && a.klasse != b.klasse);
            }
            // Platz für die Einträge im Menü
            assert!(eintraege(a).len() < 20);
        }
    }
}
