//! BitCubby-Seite „Spiel-Clips“: Einstellungen, Zustand der Aufnahme, letzte Clips.
//! Startet und beendet den Aufnahme-Prozess `bitcubby.exe --clips`.

use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, WAIT_OBJECT_0};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, ResumeThread, TerminateProcess, WaitForSingleObject, BELOW_NORMAL_PRIORITY_CLASS, CREATE_SUSPENDED, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow, PostMessageW, MF_CHECKED, MF_STRING, WM_CLOSE};

use super::config::{self, Config, HEIGHTS, LENGTHS};
use super::Status;
use crate::settings::{buttons_right, prune_regions, Act, P, CX, C_DANGER, C_FAINT, C_FG, C_MUTED, C_OK, C_WARN};
use crate::gfx::{Image, RectI};
use crate::text::Weight;
use crate::tools::{fmt_size, T};
use crate::util::wide;

/// so oft hintereinander neu starten, danach aufgeben (bis zum nächsten Einschalten)
const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(600);
/// Clips je „Mehr anzeigen“
const GALLERY_STEP: usize = 24;
const THUMBS_TIMEOUT: Duration = Duration::from_secs(120);
/// Clip-Prüfung: liest je Clip nur wenig, eine Reparatur kopiert aber die ganze Datei
const REPAIR_TIMEOUT: Duration = Duration::from_secs(30 * 60);

struct Child {
    process: HANDLE,
    pid: u32,
}

#[derive(Default)]
struct State {
    cfg: Option<Config>,
    child: Option<Child>,
    job: HANDLE,
    /// Fenster des Aufnahme-Prozesses (aus seiner ersten Meldung)
    hwnd: HWND,
    status: Status,
    restarts: Vec<Instant>,
    /// Aufnahme konnte nicht (mehr) gestartet werden
    problem: Option<String>,
    mics: Vec<(String, String, bool)>,
    clips: Vec<super::thumbs::Clip>,
    /// so viele Clips sind in der Galerie aufgeklappt
    shown: usize,
    /// Spiele mit Clips (Name, Anzahl), häufigste zuerst
    games: Vec<(String, usize)>,
    /// Filter der Galerie (Schlüssel des Spielnamens, siehe `thumbs::game_key`)
    filter: Option<String>,
    /// alle Spiele als Filter zeigen (sonst nur die häufigsten)
    all_games: bool,
    /// geladene Vorschaubilder (mit Größe und Datum des Clips)
    thumbs: std::collections::BTreeMap<PathBuf, (u64, u64, super::thumbs::Thumb)>,
    /// schon einmal vom Hilfsprozess angefordert
    tried: std::collections::BTreeSet<PathBuf>,
    /// laufender Hilfsprozess für Vorschaubilder
    helper: Option<(HANDLE, Instant)>,
    /// der laufende Hilfsprozess prüft und repariert Clips (Expertenmodus)
    repairing: bool,
}

crate::tool_state!(State);

fn cfg() -> Config {
    with(|s| s.cfg.get_or_insert_with(config::load).clone()).unwrap_or_default()
}

/// Beim Start von BitCubby: Aufnahme starten, falls eingeschaltet
pub fn init() {
    if cfg().enabled {
        start();
    }
}

fn job() -> HANDLE {
    with(|s| {
        if s.job.is_null() {
            unsafe {
                let j = CreateJobObjectW(null(), null());
                if !j.is_null() {
                    // Endet BitCubby (auch durch Absturz), endet die Aufnahme mit
                    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
                    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                    SetInformationJobObject(j, JobObjectExtendedLimitInformation, &info as *const _ as *const _, size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32);
                    s.job = j;
                }
            }
        }
        s.job
    })
    .unwrap_or(null_mut())
}

fn start() {
    if with(|s| s.child.is_some()).unwrap_or(true) {
        return;
    }
    let Some(exe) = crate::hardware::own_exe() else { return };
    let job = job();
    unsafe {
        let app = wide(&exe);
        // mit Anführungszeichen (gegen die „Unquoted Path“-Lücke)
        let mut cmd = wide(&format!("\"{exe}\" {}", super::ARG));
        let mut si: STARTUPINFOW = zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = zeroed();
        if CreateProcessW(app.as_ptr(), cmd.as_mut_ptr(), null(), null(), 0, CREATE_SUSPENDED, null(), null(), &si, &mut pi) == 0 {
            with(|s| s.problem = Some(tr!("Aufnahme-Prozess konnte nicht gestartet werden.", "The recording process could not be started.").into()));
            return;
        }
        if job.is_null() || AssignProcessToJobObject(job, pi.hProcess) == 0 {
            // ohne Job-Objekt nicht laufen lassen (könnte BitCubby überleben)
            TerminateProcess(pi.hProcess, 1);
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            with(|s| s.problem = Some(tr!("Aufnahme-Prozess konnte nicht abgesichert werden.", "The recording process could not be secured.").into()));
            return;
        }
        ResumeThread(pi.hThread);
        CloseHandle(pi.hThread);
        with(|s| {
            s.child = Some(Child { process: pi.hProcess, pid: pi.dwProcessId });
            s.hwnd = null_mut();
            s.status = Status::default();
            s.problem = None;
        });
    }
}

fn stop() {
    let Some((child, hwnd)) = with(|s| (s.child.take(), std::mem::replace(&mut s.hwnd, null_mut()))) else { return };
    let Some(c) = child else { return };
    unsafe {
        if !hwnd.is_null() && IsWindow(hwnd) != 0 {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
        if WaitForSingleObject(c.process, 2000) != WAIT_OBJECT_0 {
            TerminateProcess(c.process, 1);
        }
        CloseHandle(c.process);
    }
    with(|s| s.status = Status::default());
}

/// Beim Beenden von BitCubby
pub fn quit() {
    stop();
    if let Some((h, _)) = with(|s| s.helper.take()).flatten() {
        unsafe {
            TerminateProcess(h, 1);
            CloseHandle(h);
        }
    }
}

/// Alle paar Sekunden (Tray-Timer): abgestürzte Aufnahme neu starten
pub fn tick() {
    poll_thumbs();
    let exited = with(|s| {
        let c = s.child.as_ref()?;
        let mut code = 0u32;
        unsafe {
            if WaitForSingleObject(c.process, 0) != WAIT_OBJECT_0 {
                return None;
            }
            GetExitCodeProcess(c.process, &mut code);
            CloseHandle(c.process);
        }
        s.child = None;
        s.hwnd = null_mut();
        Some(code)
    })
    .flatten();
    let Some(code) = exited else { return };
    if !cfg().enabled {
        return;
    }
    let retry = with(|s| {
        if code == super::EXIT_NO_RETRY {
            if s.problem.is_none() {
                s.problem = s.status.msg.as_ref().map(|m| m.1.clone()).or(Some(tr!("Die Aufnahme wurde beendet.", "Recording has stopped.").into()));
            }
            return false;
        }
        let now = Instant::now();
        s.restarts.retain(|t| now.duration_since(*t) < RESTART_WINDOW);
        if s.restarts.len() >= MAX_RESTARTS {
            s.problem = Some(tr!("Die Aufnahme ist mehrfach abgestürzt (Grafik- oder Tontreiber?). Zum erneuten Versuch aus- und wieder einschalten.", "Recording crashed several times (graphics or audio driver?). Turn it off and on again to retry.").into());
            return false;
        }
        s.restarts.push(now);
        true
    })
    .unwrap_or(false);
    if retry {
        start();
    }
    crate::settings::invalidate();
}

/// WM_COPYDATA vom Aufnahme-Prozess – nur vom eigenen Kind angenommen
pub fn on_status(sender: HWND, bytes: &[u8]) {
    if bytes.len() > super::MAX_WIRE {
        return;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(sender, &mut pid) };
    if pid == 0 || with(|s| s.child.as_ref().map(|c| c.pid)).flatten() != Some(pid) {
        return;
    }
    let Ok(text) = std::str::from_utf8(bytes) else { return };
    let Some(st) = Status::parse(text) else { return };
    let new_msg = with(|s| {
        s.hwnd = sender;
        let fresh = st.seq != s.status.seq && st.msg.is_some();
        s.status = st.clone();
        fresh
    })
    .unwrap_or(false);
    if new_msg {
        if let Some((ok, m)) = &st.msg {
            if *ok {
                refresh_recent(false);
            }
            // Über einem Spiel nichts einblenden; mit eigener Einblendung des Aufnahme-Prozesses auch sonst nicht
            if !st.in_game && !cfg().overlay && !crate::settings::is_open_on(crate::settings::Page::Clips) && !crate::settings::is_open_on(crate::settings::Page::Library) {
                crate::toast::show(m);
            }
        }
    }
    crate::settings::invalidate();
}

/// Tray-Menü: läuft die Aufnahme?
/// Einmal fragen, ob Spiel-Clips eingeschaltet werden sollen (neue Nutzer und alle, die es noch
/// nicht eingeschaltet haben)
pub fn ask_once(hwnd: HWND) {
    let c = cfg();
    if c.enabled || c.asked {
        return;
    }
    set(|c| c.asked = true);
    let key = crate::keys::label(c.key);
    let secs = c.seconds;
    let text = trf!(
        "Willkommen bei BitClips!\n\nSpiel-Clips einschalten?\n\nSolange ein Spiel im Vollbild läuft, hält BitClips die letzten {secs} Sekunden bereit. Mit {key} speicherst du sie als Video – kein Konto, keine Cloud, alles bleibt auf deinem PC.\n\nDas lässt sich jederzeit unter Einstellungen → Spiel-Clips ändern.",
        "Welcome to BitClips!\n\nTurn on game clips?\n\nWhile a game is running fullscreen, BitClips keeps the last {secs} seconds ready. Press {key} to save them as a video – no account, no cloud, everything stays on your PC.\n\nYou can change this anytime under Settings → Game clips."
    );
    let yes = crate::shell::message(hwnd, &text, windows_sys::Win32::UI::WindowsAndMessaging::MB_YESNO | windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONQUESTION)
        == windows_sys::Win32::UI::WindowsAndMessaging::IDYES;
    if yes {
        set(|c| c.enabled = true);
        crate::settings::open(crate::settings::Page::Clips, None);
    }
}

/// Sprache geändert: der Aufnahme-Prozess liest sie mit den Einstellungen neu
pub fn lang_changed() {
    post(super::WM_CLIP_RELOAD, 0);
}

pub fn enabled() -> bool {
    cfg().enabled
}

pub fn running() -> Option<u32> {
    let c = cfg();
    (c.enabled && with(|s| s.child.is_some()).unwrap_or(false)).then_some(c.key)
}

/// Clip jetzt speichern (Tray-Menü, Seite)
pub fn save_now() {
    let hwnd = with(|s| s.hwnd).unwrap_or(null_mut());
    if !hwnd.is_null() {
        unsafe { PostMessageW(hwnd, super::WM_CLIP_SAVE, 0, 0) };
    }
}

fn post(msg: u32, wp: usize) {
    let hwnd = with(|s| s.hwnd).unwrap_or(null_mut());
    if !hwnd.is_null() {
        unsafe { PostMessageW(hwnd, msg, wp, 0) };
    }
}

fn set(f: impl FnOnce(&mut Config)) {
    let old = cfg();
    // frisch von der Platte: der Schnitt-Editor schreibt dieselbe Datei
    let mut c = config::load();
    f(&mut c);
    if c == old {
        return;
    }
    config::save(&c);
    with(|s| s.cfg = Some(c.clone()));
    if c.enabled != old.enabled {
        if c.enabled {
            with(|s| s.restarts.clear());
            start();
        } else {
            stop();
            with(|s| s.problem = None);
        }
    } else {
        post(super::WM_CLIP_RELOAD, 0);
    }
    if c.folder != old.folder {
        refresh_recent(false);
    }
}

// ---------------------------------------------------------------- Tastenkürzel (für keys.rs)

pub fn key() -> u32 {
    cfg().key
}

pub fn set_key(k: u32) {
    set(|c| c.key = k);
}

/// Während BitCubby ein neues Kürzel aufnimmt, das alte frei geben
pub fn pause_key(on: bool) {
    post(super::WM_CLIP_PAUSE_KEY, on as usize);
}

/// Konnte der Aufnahme-Prozess das Kürzel registrieren?
pub fn key_taken() -> bool {
    with(|s| s.child.is_some() && !s.hwnd.is_null() && !s.status.key_ok).unwrap_or(false)
}

// ---------------------------------------------------------------- Seite

fn refresh_recent(start: bool) {
    let list = super::thumbs::scan(&cfg());
    // nach Schlüssel zusammenfassen („Counter-Strike 2“ = „CounterStrike2“ von Medal);
    // angezeigt wird die Schreibweise mit den meisten Leer-/Satzzeichen
    let mut count: std::collections::BTreeMap<String, (String, usize)> = std::collections::BTreeMap::new();
    for c in &list {
        let g = game_of(&c.name);
        let e = count.entry(super::thumbs::game_key(&g)).or_insert_with(|| (g.clone(), 0));
        let punct = |s: &str| s.chars().filter(|c| !c.is_alphanumeric()).count();
        if punct(&g) > punct(&e.0) {
            e.0 = g;
        }
        e.1 += 1;
    }
    let mut games: Vec<(String, usize)> = count.into_values().collect();
    games.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    with(|s| {
        s.clips = list;
        if s.filter.as_ref().is_some_and(|f| !games.iter().any(|g| super::thumbs::game_key(&g.0) == *f)) {
            s.filter = None;
        }
        s.games = games;
        s.shown = s.shown.max(GALLERY_STEP);
    });
    load_thumbs(start);
}

/// Vorschaubilder der sichtbaren Clips laden; fehlen welche, den Hilfsprozess starten
/// (nur während die Seite offen ist – nicht nebenbei beim Spielen)
fn load_thumbs(start: bool) {
    // veraltete Einträge (Clip geändert oder weg) zuerst verwerfen, damit sie neu geladen werden
    with(|s| {
        let live: std::collections::BTreeMap<&PathBuf, (u64, u64)> = s.clips.iter().map(|c| (&c.path, (c.len, c.mtime))).collect();
        s.thumbs.retain(|p, (l, m, _)| live.get(p) == Some(&(*l, *m)));
    });
    let todo: Vec<(PathBuf, u64, u64, String)> = with(|s| {
        visible(s).into_iter().take(s.shown).map(|i| &s.clips[i]).filter(|c| !s.thumbs.contains_key(&c.path)).map(|c| (c.path.clone(), c.len, c.mtime, c.name.clone())).collect()
    })
    .unwrap_or_default();
    let mut missing = false;
    for (path, len, mtime, name) in todo {
        let c = super::thumbs::Clip { path: path.clone(), name, len, mtime };
        match super::thumbs::load(&c) {
            Some(t) => {
                // verkleinerte Fassung eines früheren Bildes (z. B. vor einer Reparatur) verwerfen
                SCALED.with(|m| m.borrow_mut().remove(&path));
                with(|s| s.thumbs.insert(path, (len, mtime, t)));
            }
            None => missing |= with(|s| s.tried.insert(path)).unwrap_or(false),
        }
    }
    if missing && (start || crate::settings::is_open_on(crate::settings::Page::Library)) {
        start_thumbs();
    }
}

fn start_thumbs() {
    start_helper(super::thumbs::ARG, false);
}

/// Expertenmodus: alle Clips prüfen und kaputte reparieren (nur auf Knopfdruck)
fn start_repair() {
    if with(|s| s.helper.is_some()).unwrap_or(true) {
        crate::toast::show(tr!("Bitte kurz warten – Vorschaubilder werden gerade erstellt", "Please wait a moment – thumbnails are being made"));
        return;
    }
    start_helper(super::thumbs::REPAIR_ARG, true);
    crate::settings::invalidate();
}

fn start_helper(arg: &str, repairing: bool) {
    if with(|s| s.helper.is_some()).unwrap_or(true) {
        return;
    }
    let Some(exe) = crate::hardware::own_exe() else { return };
    let job = job();
    unsafe {
        let app = wide(&exe);
        let mut cmd = wide(&format!("\"{exe}\" {arg}"));
        let mut si: STARTUPINFOW = zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = zeroed();
        if CreateProcessW(app.as_ptr(), cmd.as_mut_ptr(), null(), null(), 0, CREATE_SUSPENDED | BELOW_NORMAL_PRIORITY_CLASS, null(), null(), &si, &mut pi) == 0 {
            super::log::log("Vorschaubilder: Hilfsprozess konnte nicht gestartet werden");
            return;
        }
        if job.is_null() || AssignProcessToJobObject(job, pi.hProcess) == 0 {
            TerminateProcess(pi.hProcess, 1);
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            super::log::log("Vorschaubilder: Hilfsprozess konnte nicht abgesichert werden (Job-Objekt)");
            return;
        }
        ResumeThread(pi.hThread);
        CloseHandle(pi.hThread);
        with(|s| {
            s.helper = Some((pi.hProcess, Instant::now()));
            s.repairing = repairing;
        });
    }
}

/// Hilfsprozess fertig (oder zu lange)? Dann Bilder neu laden.
fn poll_thumbs() {
    let done = with(|s| {
        let (h, t0) = s.helper?;
        let mut code = 1u32;
        unsafe {
            if WaitForSingleObject(h, 0) != WAIT_OBJECT_0 {
                if t0.elapsed() < if s.repairing { REPAIR_TIMEOUT } else { THUMBS_TIMEOUT } {
                    return None;
                }
                TerminateProcess(h, 1);
                super::log::log(if s.repairing { "Clip-Prüfung: nach 30 Minuten beendet" } else { "Vorschaubilder: Hilfsprozess nach 2 Minuten beendet" });
            } else {
                GetExitCodeProcess(h, &mut code);
            }
            CloseHandle(h);
        }
        s.helper = None;
        let repairing = std::mem::take(&mut s.repairing);
        // nach diesem Lauf noch Fehlendes nicht endlos neu versuchen
        Some((repairing, code))
    })
    .flatten();
    match done {
        Some((true, code)) => {
            let base = super::thumbs::REPAIRED_BASE;
            let msg = match code.checked_sub(base) {
                Some(0) => tr!("Alle Clips sind in Ordnung", "All clips are fine").to_string(),
                Some(1) => tr!("1 Clip repariert – er lässt sich jetzt abspielen", "1 clip repaired – it plays now").to_string(),
                Some(n) if n <= super::thumbs::MAX_CLIPS as u32 => trf!("{n} Clips repariert – sie lassen sich jetzt abspielen", "{n} clips repaired – they play now"),
                _ => tr!("Prüfung abgebrochen – Einzelheiten im Protokoll", "Check stopped – details in the log").to_string(),
            };
            crate::toast::show(&msg);
            // reparierte Clips haben eine neue Größe: Liste neu einlesen, Vorschaubilder neu
            with(|s| s.tried.clear());
            refresh_recent(false);
            crate::settings::invalidate();
        }
        Some((false, _)) => {
            load_thumbs(false);
            crate::settings::invalidate();
        }
        None => {}
    }
}

pub fn opened() {
    // Fehlgeschlagenes bei jedem Öffnen der Seite erneut versuchen
    with(|s| s.tried.clear());
    let fresh = config::load();
    with(|s| s.cfg = Some(fresh));
    let mics = crate::display::list_capture();
    with(|s| s.mics = mics);
    refresh_recent(true);
}

/// Läuft das alte, eigenständige BitClips noch?
fn standalone_running() -> bool {
    let class = wide("Bitwedel.BitClips.Tray");
    unsafe { !windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW(class.as_ptr(), null()).is_null() }
}

fn folder_label(c: &Config) -> String {
    c.target().map(|p| p.display().to_string()).unwrap_or_else(|| "–".into())
}

fn mic_label(s: &State, c: &Config) -> String {
    if c.mic_dev.is_empty() {
        return tr!("Windows-Standard", "Windows default").into();
    }
    s.mics.iter().find(|m| m.1 == c.mic_dev).map_or_else(|| tr!("Gerät nicht verbunden (Standard wird genutzt)", "Device not connected (using default)").into(), |m| m.0.clone())
}

/// Zeile mit Beschriftung links und Umschalter rechts
fn seg_row(p: &mut P, x: f32, y: f32, w: f32, label: &str, opts: &[(&str, Act)], sel: usize) {
    p.text_c(label, x + 18.0, y + 25.0, 13.0, Weight::Normal, C_FG, 200.0);
    let need: f32 = opts.iter().map(|(t, _)| p.text_w(t, 12.5, Weight::Normal) + 26.0).sum();
    let sw = need.max(64.0 * opts.len() as f32).min(w - 150.0);
    p.seg(x + w - 18.0 - sw, y + 9.0, sw, 32.0, opts, sel);
}

fn toggle_row(p: &mut P, x: f32, y: f32, w: f32, label: &str, sub: &str, on: bool, a: Act) {
    p.text_c(label, x + 18.0, y + 20.0, 13.0, Weight::Normal, C_FG, w - 100.0);
    p.text_c(sub, x + 18.0, y + 38.0, 11.5, Weight::Normal, C_MUTED, w - 100.0);
    p.toggle(x + w - 62.0, y + 29.0, on, true, a);
}

pub fn page(p: &mut P, scroll: i32) -> i32 {
    let x = CX;
    let w = p.w - 34.0 - x;
    let top = 76.0;
    let view_h = p.h - 24.0 - top;
    let clip = p.r(x - 2.0, top, w + 4.0, view_h);
    p.c.set_clip(Some(clip));
    let before = p.regions.len();
    let y0 = top - scroll as f32 / p.s;
    let mut y = y0;
    let c = cfg();
    ST.with(|cell| {
        let Ok(s) = cell.try_borrow() else { return };

        // Ein/Aus und Zustand
        p.card(x, y, w, 76.0);
        p.text_c(tr!("Spiel-Clips aufnehmen", "Record game clips"), x + 18.0, y + 26.0, 14.0, Weight::Semi, C_FG, w - 260.0);
        let (st, col) = if !c.enabled {
            (tr!("Aus – es läuft keine Aufnahme.", "Off – nothing is being recorded.").to_string(), C_MUTED)
        } else if let Some(pr) = &s.problem {
            (pr.clone(), C_DANGER)
        } else if s.child.is_none() || s.hwnd.is_null() {
            (tr!("Startet …", "Starting …").to_string(), C_MUTED)
        } else if let Some(g) = &s.status.game {
            (trf!("● Nimmt auf: {g} · {} s im Puffer · {} MB Arbeitsspeicher", "● Recording: {g} · {} s buffered · {} MB memory", s.status.secs, s.status.mb), C_OK)
        } else {
            (tr!("Bereit – wartet auf ein Spiel im Vollbild.", "Ready – waiting for a fullscreen game.").to_string(), C_MUTED)
        };
        p.text_c(&st, x + 18.0, y + 50.0, 11.5, Weight::Normal, col, w - 120.0);
        p.toggle(x + w - 62.0, y + 38.0, c.enabled, true, Act::Tool(T::ClipOn));
        if c.enabled && s.status.game.is_some() {
            buttons_right(p, x + w - 84.0, y + 22.0, &[(tr!("Clip jetzt speichern", "Save clip now"), 1, Act::Tool(T::ClipSave))]);
        }
        y += 84.0;
        if standalone_running() {
            p.para(
                tr!(
                    "Das alte, eigenständige BitClips läuft noch und belegt das Tastenkürzel. Dieses hier ist sein Nachfolger – bitte das alte beenden \
                     (Tray-Symbol → Beenden) und aus dem Autostart nehmen. Die Einstellungen wurden übernommen.",
                    "The old standalone BitClips is still running and holds the hotkey. This one is its successor – please quit the old one \
                     (tray icon → Quit) and remove it from startup. Your settings were carried over."
                ),
                x + 4.0,
                y + 2.0,
                11.5,
                C_WARN,
                w - 8.0,
                2,
            );
            y += 40.0;
        }
        if let Some((ok, m)) = &s.status.msg {
            p.text_c(m, x + 4.0, y + 8.0, 11.5, Weight::Normal, if *ok { C_OK } else { C_WARN }, w - 8.0);
            y += 24.0;
        }
        y += 8.0;
        drop(s);
        y += crate::keys::clip_row(p, x, y, w);
        let Ok(s) = cell.try_borrow() else { return };

        // Verweis auf die Galerie
        y += 10.0;
        p.card(x, y, w, 52.0);
        let n = s.clips.len();
        let t = if n == 0 { tr!("Noch keine Clips gespeichert.", "No clips saved yet.").to_string() } else { trf!("{n} Clips gespeichert", "{n} clips saved") };
        p.text_c(&t, x + 18.0, y + 26.0, 13.0, Weight::Normal, C_FG, w - 260.0);
        buttons_right(p, x + w - 14.0, y + 10.0, &[(tr!("Meine Clips ansehen", "View my clips"), 1, Act::Nav(crate::settings::Page::Library))]);
        y += 52.0;

        // Aufnahme
        y += 18.0;
        p.text_c(tr!("Aufnahme", "Recording"), x, y + 12.0, 14.0, Weight::Semi, C_FG, w);
        y += 32.0;
        let rh = 50.0;
        p.card(x, y, w, rh * 4.0);
        let lens: Vec<String> = LENGTHS.iter().map(|l| if *l < 60 { format!("{l} s") } else { format!("{} min", l / 60) }).collect();
        let opts: Vec<(&str, Act)> = lens.iter().enumerate().map(|(i, l)| (l.as_str(), Act::Tool(T::ClipLen(i)))).collect();
        seg_row(p, x, y, w, tr!("Länge", "Length"), &opts, LENGTHS.iter().position(|l| *l == c.seconds).unwrap_or(usize::MAX));
        p.line(x + 16.0, y + rh, w - 32.0);
        let hs: Vec<String> = HEIGHTS.iter().map(|h| if *h == 0 { tr!("Original", "Native").into() } else { format!("{h}p") }).collect();
        let opts: Vec<(&str, Act)> = hs.iter().enumerate().map(|(i, l)| (l.as_str(), Act::Tool(T::ClipRes(i)))).collect();
        seg_row(p, x, y + rh, w, tr!("Auflösung", "Resolution"), &opts, HEIGHTS.iter().position(|h| *h == c.max_h).unwrap_or(usize::MAX));
        p.line(x + 16.0, y + 2.0 * rh, w - 32.0);
        seg_row(p, x, y + 2.0 * rh, w, tr!("Bildrate", "Frame rate"), &[("30 fps", Act::Tool(T::ClipFps(30))), ("60 fps", Act::Tool(T::ClipFps(60)))], (c.fps == 60) as usize);
        p.line(x + 16.0, y + 3.0 * rh, w - 32.0);
        seg_row(p, x, y + 3.0 * rh, w, tr!("Qualität", "Quality"), &[(tr!("Normal", "Normal"), Act::Tool(T::ClipQual(0))), (tr!("Hoch", "High"), Act::Tool(T::ClipQual(1)))], c.quality as usize);
        y += rh * 4.0 + 8.0;
        p.para(
            tr!(
                "Nur das Spiel wird aufgenommen (sein Bildschirm, solange es im Vordergrund ist). Die letzten Sekunden liegen fertig kodiert im \
                 Arbeitsspeicher und kommen erst beim Speichern auf die Platte. Kodiert wird mit der Grafikkarte – das Spiel merkt davon praktisch nichts.",
                "Only the game is recorded (its screen, while it is in the foreground). The last seconds sit encoded in memory \
                 and only reach the disk when you save. Encoding runs on the graphics card – the game barely notices."
            ),
            x + 4.0,
            y,
            11.5,
            C_FAINT,
            w - 8.0,
            3,
        );
        y += 52.0;

        // Ton
        p.text_c(tr!("Ton", "Audio"), x, y + 12.0, 14.0, Weight::Semi, C_FG, w);
        y += 32.0;
        let th = 58.0;
        p.card(x, y, w, th * 2.0 + if c.mic { rh } else { 0.0 });
        toggle_row(p, x, y, w, tr!("Spielsound", "Game audio"), tr!("Nur der Ton des Spiels – kein Discord, keine Musik nebenbei", "Only the game's own sound – no Discord, no background music"), c.game_audio, Act::Tool(T::ClipGame));
        p.line(x + 16.0, y + th, w - 32.0);
        toggle_row(p, x, y + th, w, tr!("Mikrofon", "Microphone"), tr!("Deine Stimme mit aufnehmen", "Record your voice too"), c.mic, Act::Tool(T::ClipMic));
        y += th * 2.0;
        if c.mic {
            p.line(x + 16.0, y, w - 32.0);
            p.text_c(tr!("Mikrofon-Gerät", "Microphone device"), x + 18.0, y + 25.0, 13.0, Weight::Normal, C_FG, 200.0);
            let label = format!("{}  ▾", mic_label(&s, &c));
            buttons_right(p, x + w - 18.0, y + 9.0, &[(&label, 0, Act::Tool(T::ClipMicDev))]);
            y += rh;
        }
        y += 26.0;

        // Einblendung & Ton
        p.text_c(tr!("Rückmeldung beim Speichern", "Feedback when saving"), x, y + 12.0, 14.0, Weight::Semi, C_FG, w);
        buttons_right(p, x + w, y - 2.0, &[(tr!("Vorschau", "Preview"), 0, Act::Tool(T::ClipPreview))]);
        y += 32.0;
        let n = if c.overlay { 3.0 } else { 2.0 };
        p.card(x, y, w, th + rh * (n - 1.0));
        toggle_row(p, x, y, w, tr!("Einblendung im Spiel", "In-game notification"), tr!("Kurzes Kärtchen mit Länge und Spiel – erscheint nicht im Clip", "Small card with length and game – never appears in the clip"), c.overlay, Act::Tool(T::ClipOverlay));
        let mut ry = y + th;
        if c.overlay {
            p.line(x + 16.0, ry, w - 32.0);
            let opts = [
                (tr!("Oben rechts", "Top right"), Act::Tool(T::ClipCorner(0))),
                (tr!("Oben links", "Top left"), Act::Tool(T::ClipCorner(1))),
                (tr!("Unten rechts", "Bottom right"), Act::Tool(T::ClipCorner(2))),
                (tr!("Unten links", "Bottom left"), Act::Tool(T::ClipCorner(3))),
            ];
            seg_row(p, x, ry, w, tr!("Position", "Position"), &opts, c.corner as usize);
            ry += rh;
        }
        p.line(x + 16.0, ry, w - 32.0);
        let opts = [(tr!("Dezent", "Subtle"), Act::Tool(T::ClipSound(1))), ("Windows", Act::Tool(T::ClipSound(2))), (tr!("Aus", "Off"), Act::Tool(T::ClipSound(0)))];
        let sel = match c.sound {
            1 => 0,
            2 => 1,
            _ => 2,
        };
        seg_row(p, x, ry, w, tr!("Ton", "Sound"), &opts, sel);
        y = ry + rh + 26.0;

        // Speicherort
        p.text_c(tr!("Speicherort", "Save location"), x, y + 12.0, 14.0, Weight::Semi, C_FG, w);
        y += 32.0;
        p.card(x, y, w, 62.0 + th);
        let custom = !c.folder.is_empty();
        let mut items: Vec<(&str, u8, Act)> = Vec::new();
        if custom {
            items.push((tr!("Standard", "Default"), 0, Act::Tool(T::ClipFolderReset)));
        }
        items.push((tr!("Öffnen", "Open"), 0, Act::Tool(T::ClipFolderOpen)));
        items.push((tr!("Ändern …", "Change …"), 1, Act::Tool(T::ClipFolderPick)));
        let bx = buttons_right(p, x + w - 18.0, y + 15.0, &items);
        p.text_c(&folder_label(&c), x + 18.0, y + 23.0, 13.0, Weight::Normal, C_FG, bx - x - 30.0);
        p.text_c(if custom { tr!("Eigener Ordner", "Custom folder") } else { tr!("Standard: Videos\\BitClips", "Default: Videos\\BitClips") }, x + 18.0, y + 42.0, 11.5, Weight::Normal, C_MUTED, bx - x - 30.0);
        p.line(x + 16.0, y + 62.0, w - 32.0);
        toggle_row(p, x, y + 62.0, w, tr!("Je Spiel ein Unterordner", "One subfolder per game"), tr!("z. B. BitClips\\Fortnite\\Fortnite 2026-12-04 21-15-03.mp4", "e.g. BitClips\\Fortnite\\Fortnite 2026-12-04 21-15-03.mp4"), c.subfolders, Act::Tool(T::ClipSub));
        y += 88.0 + th;

        // Schneiden
        p.text_c(tr!("Schneiden", "Trimming"), x, y + 12.0, 14.0, Weight::Semi, C_FG, w);
        y += 32.0;
        p.card(x, y, w, 124.0);
        p.text_c(tr!("Geschnittene Clips", "Trimmed clips"), x + 18.0, y + 24.0, 13.0, Weight::Normal, C_FG, w * 0.4);
        let sx = x + w - 18.0 - 340.0;
        p.seg(sx, y + 10.0, 340.0, 30.0, &[(tr!("Als neue Datei", "As a new file"), Act::Tool(T::ClipCutMode(0))), (tr!("Original überschreiben", "Overwrite original"), Act::Tool(T::ClipCutMode(1)))], c.cut_mode.min(1) as usize);
        p.line(x + 16.0, y + 52.0, w - 32.0);
        let mut items: Vec<(&str, u8, Act)> = Vec::new();
        if !c.cut_folder.is_empty() {
            items.push((tr!("Standard", "Default"), 0, Act::Tool(T::ClipCutFolderReset)));
        }
        items.push((tr!("Ändern …", "Change …"), 0, Act::Tool(T::ClipCutFolder)));
        let bx = buttons_right(p, x + w - 18.0, y + 64.0, &items);
        let cut_dir = c.cut_target().map(|d| d.display().to_string()).unwrap_or_else(|| "–".into());
        p.text_c(&trf!("Ordner für neue Dateien: {cut_dir}", "Folder for new files: {cut_dir}"), x + 18.0, y + 80.0, 12.5, Weight::Normal, C_FG, bx - x - 30.0);
        let note = if c.cut_mode == 1 { tr!("Beim Speichern wird das Original ersetzt (mit Rückfrage).", "Saving replaces the original (you will be asked first).") } else { tr!("Das Original bleibt unverändert.", "The original stays unchanged.") };
        p.text_c(note, x + 18.0, y + 101.0, 11.5, Weight::Normal, C_MUTED, bx - x - 30.0);
        y += 124.0 + 24.0;

        // Experten
        p.text_c(tr!("Experten", "Advanced"), x, y + 12.0, 14.0, Weight::Semi, C_FG, w);
        y += 32.0;
        p.card(x, y, w, th);
        toggle_row(
            p,
            x,
            y,
            w,
            tr!("Expertenmodus", "Expert mode"),
            tr!("Zeigt in „Meine Clips“ den Knopf „Clips prüfen und reparieren“ – falls ein Clip schwarz oder grün bleibt", "Shows “Check and repair clips” in “My clips” – in case a clip stays black or green"),
            c.expert,
            Act::Tool(T::ClipExpert),
        );
        y += th + 24.0;

    });
    p.c.set_clip(None);
    prune_regions(p, before, clip);
    (((y - y0) - view_h) * p.s).max(0.0) as i32
}

thread_local! {
    /// auf Kachelgröße skalierte Vorschaubilder (Pfad → Breite, Höhe, Bild)
    static SCALED: std::cell::RefCell<std::collections::BTreeMap<PathBuf, (i32, i32, std::rc::Rc<Image>)>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

fn scaled(path: &PathBuf, img: &Image, w: i32, h: i32) -> std::rc::Rc<Image> {
    SCALED.with(|m| {
        let mut m = m.borrow_mut();
        if let Some((sw, sh, i)) = m.get(path) {
            if *sw == w && *sh == h {
                return i.clone();
            }
        }
        if m.len() > 200 {
            m.clear();
        }
        // füllend skalieren (Ränder abschneiden), Seitenverhältnis bleibt
        let k = (w as f32 / img.w.max(1) as f32).max(h as f32 / img.h.max(1) as f32);
        let i = std::rc::Rc::new(img.resized((img.w as f32 * k).ceil() as i32, (img.h as f32 * k).ceil() as i32));
        m.insert(path.clone(), (w, h, i.clone()));
        i
    })
}

/// „Heute, 21:15“, „Gestern, 19:02“, „02.12., 18:40“, „02.12.2025“
fn when(mtime: u64) -> String {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime};
    unsafe {
        let ft = FILETIME { dwLowDateTime: mtime as u32, dwHighDateTime: (mtime >> 32) as u32 };
        let (mut utc, mut t, mut now): (SYSTEMTIME, SYSTEMTIME, SYSTEMTIME) = (zeroed(), zeroed(), zeroed());
        if FileTimeToSystemTime(&ft, &mut utc) == 0 || SystemTimeToTzSpecificLocalTime(null(), &utc, &mut t) == 0 {
            return String::new();
        }
        GetLocalTime(&mut now);
        let day = |st: &SYSTEMTIME| -> i64 {
            let d = SYSTEMTIME { wHour: 0, wMinute: 0, wSecond: 0, wMilliseconds: 0, ..*st };
            let mut f: FILETIME = zeroed();
            SystemTimeToFileTime(&d, &mut f);
            ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as i64 / 864_000_000_000
        };
        let hm = format!("{:02}:{:02}", t.wHour, t.wMinute);
        let en = crate::i18n::en();
        const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        let mon = MON[(t.wMonth.clamp(1, 12) - 1) as usize];
        match day(&now) - day(&t) {
            0 => format!("{}, {hm}", tr!("Heute", "Today")),
            1 => format!("{}, {hm}", tr!("Gestern", "Yesterday")),
            _ if t.wYear == now.wYear => {
                if en {
                    format!("{mon} {}, {hm}", t.wDay)
                } else {
                    format!("{:02}.{:02}., {hm}", t.wDay, t.wMonth)
                }
            }
            _ if en => format!("{mon} {}, {}", t.wDay, t.wYear),
            _ => format!("{:02}.{:02}.{}", t.wDay, t.wMonth, t.wYear),
        }
    }
}

/// Galerie der Clips; liefert die Höhe (logisch)
/// Spiel eines Clips (für den Filter): Name ohne Datum und ohne Zusatz wie „(geschnitten)“
fn game_of(file_name: &str) -> String {
    let t = super::thumbs::title(file_name);
    match t.rfind(" (") {
        Some(i) if t.ends_with(')') && i > 0 => t[..i].to_string(),
        _ => t,
    }
}

/// so viele Spiele stehen als Filter da, bevor „+ n weitere“ kommt
const MAX_CHIPS: usize = 8;
const CHIPS_MORE: usize = usize::MAX;

/// Indizes der Clips, die der Filter zeigt
fn visible(s: &State) -> Vec<usize> {
    s.clips.iter().enumerate().filter(|(_, c)| s.filter.as_ref().is_none_or(|f| super::thumbs::game_key(&game_of(&c.name)) == *f)).map(|(i, _)| i).collect()
}

/// Seite „Meine Clips“: Zustand der Aufnahme, Filter nach Spiel, Galerie
pub fn library(p: &mut P, scroll: i32) -> i32 {
    let x = CX;
    let w = p.w - 34.0 - x;
    let top = 76.0;
    let view_h = p.h - 24.0 - top;
    let clip = p.r(x - 2.0, top, w + 4.0, view_h);
    p.c.set_clip(Some(clip));
    let before = p.regions.len();
    let y0 = top - scroll as f32 / p.s;
    let mut y = y0;
    let c = cfg();
    ST.with(|cell| {
        let Ok(s) = cell.try_borrow() else { return };
        // schmale Zeile: läuft die Aufnahme?
        p.card(x, y, w, 52.0);
        let (st, col) = status_line(&s, &c);
        p.text_c(&st, x + 18.0, y + 26.0, 12.5, Weight::Normal, col, w - 360.0);
        let mut items: Vec<(&str, u8, Act)> = vec![(tr!("Einstellungen", "Settings"), 0, Act::Nav(crate::settings::Page::Clips))];
        if c.enabled && s.status.game.is_some() {
            items.push((tr!("Clip jetzt speichern", "Save clip now"), 1, Act::Tool(T::ClipSave)));
        } else if !c.enabled {
            items.push((tr!("Einschalten", "Turn on"), 1, Act::Tool(T::ClipOn)));
        }
        buttons_right(p, x + w - 14.0, y + 10.0, &items);
        y += 52.0 + 22.0;
        y += gallery(p, &s, x, y, w, clip);
    });
    p.c.set_clip(None);
    prune_regions(p, before, clip);
    (((y - y0) - view_h) * p.s).max(0.0) as i32
}

fn status_line(s: &State, c: &Config) -> (String, crate::gfx::Rgba) {
    if !c.enabled {
        (tr!("Aus – es läuft keine Aufnahme.", "Off – nothing is being recorded.").to_string(), C_MUTED)
    } else if let Some(pr) = &s.problem {
        (pr.clone(), C_DANGER)
    } else if s.child.is_none() || s.hwnd.is_null() {
        (tr!("Startet …", "Starting …").to_string(), C_MUTED)
    } else if let Some(g) = &s.status.game {
        (trf!("● Nimmt auf: {g} · {} s im Puffer", "● Recording: {g} · {} s buffered", s.status.secs), C_OK)
    } else {
        let key = crate::keys::label(c.key);
        (trf!("Bereit – {key} speichert im Spiel einen Clip.", "Ready – {key} saves a clip in game."), C_MUTED)
    }
}

fn gallery(p: &mut P, s: &State, x: f32, y0: f32, w: f32, clip: RectI) -> f32 {
    let mut y = y0;
    let vis = visible(s);
    let head = if s.clips.is_empty() { tr!("Meine Clips", "My clips").to_string() } else { trf!("Meine Clips ({})", "My clips ({})", vis.len()) };
    p.text_c(&head, x, y + 12.0, 14.0, Weight::Semi, C_FG, w - 460.0);
    let mut items: Vec<(&str, u8, Act)> = Vec::new();
    // Expertenmodus: Clips prüfen und reparieren (nur auf Knopfdruck)
    if s.cfg.as_ref().is_some_and(|c| c.expert) {
        items.push((if s.repairing { tr!("Prüfe Clips …", "Checking clips …") } else { tr!("Clips prüfen und reparieren", "Check and repair clips") }, 0, Act::Tool(T::ClipRepair)));
    }
    items.push((tr!("Protokoll", "Log"), 0, Act::Tool(T::ClipLog)));
    items.push((tr!("Ordner öffnen", "Open folder"), 0, Act::Tool(T::ClipFolderOpen)));
    buttons_right(p, x + w, y - 4.0, &items);
    y += 34.0;
    // Filter nach Spiel (nur wenn es mehr als ein Spiel gibt)
    if s.games.len() > 1 {
        let sel = s.filter.as_ref().and_then(|f| s.games.iter().position(|g| super::thumbs::game_key(&g.0) == *f)).map_or(0, |i| i + 1);
        let mut chips: Vec<(String, usize)> = vec![(tr!("Alle", "All").to_string(), 0)];
        // nur die häufigsten Spiele, der Rest hinter „+ n weitere“ (der gewählte Filter bleibt sichtbar)
        let few = !s.all_games && s.games.len() > MAX_CHIPS + 1;
        chips.extend(s.games.iter().enumerate().filter(|(i, _)| !few || *i < MAX_CHIPS || *i + 1 == sel).map(|(i, (g, n))| (format!("{g}  {n}"), i + 1)));
        if few {
            let more = s.games.len() - chips.len() + 1;
            chips.push((trf!("+ {more} weitere", "+ {more} more"), CHIPS_MORE));
        } else if s.games.len() > MAX_CHIPS + 1 {
            chips.push((tr!("Weniger", "Less").to_string(), CHIPS_MORE));
        }
        let mut cx = x;
        for (label, idx) in chips {
            let bw = p.text_w(&label, 12.5, Weight::Semi) + 28.0;
            if cx + bw > x + w && cx > x {
                cx = x;
                y += 40.0;
            }
            p.button(cx, y, &label, if idx == sel { 1 } else { 0 }, Act::Tool(T::ClipFilter(idx)));
            cx += bw + 8.0;
        }
        y += 48.0;
    }
    if s.clips.is_empty() {
        p.card(x, y, w, 64.0);
        let key = crate::keys::label(cfg().key);
        p.text_c(&trf!("Noch keine Clips. Starte ein Spiel und drücke {key}.", "No clips yet. Start a game and press {key}."), x + 18.0, y + 32.0, 12.5, Weight::Normal, C_MUTED, w - 36.0);
        return y + 64.0 + 8.0 - y0;
    }
    let gap = 14.0;
    let cols = (((w + gap) / (220.0 + gap)).floor() as usize).clamp(2, 4);
    let tw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
    let ih = (tw * 9.0 / 16.0).round();
    let th = ih + 50.0;
    let n = s.shown.min(vis.len());
    for (k, &i) in vis.iter().take(n).enumerate() {
        let c = &s.clips[i];
        let tx = x + (k % cols) as f32 * (tw + gap);
        let ty = y + (k / cols) as f32 * (th + gap);
        // außerhalb des sichtbaren Bereichs: nichts zeichnen
        let tr_ = p.r(tx, ty, tw, th);
        if tr_.bottom() < clip.y || tr_.y > clip.bottom() {
            continue;
        }
        let a = Act::Tool(T::ClipPlay(i));
        let hot = p.hot(a) || p.hot(Act::Tool(T::ClipShow(i))) || p.hot(Act::Tool(T::ClipCut(i)));
        if hot {
            let r = p.rf(tx - 6.0, ty - 6.0, tw + 12.0, th + 6.0);
            p.c.fill_rrect(r, 12.0 * p.s, crate::gfx::Rgba::new(255, 255, 255, 12));
        }
        p.region(tr_, a);
        let ir = p.rf(tx, ty, tw, ih);
        let rad = 10.0 * p.s;
        let thumb = s.thumbs.get(&c.path).map(|(_, _, t)| t);
        match thumb.and_then(|t| t.img.as_ref()) {
            Some(img) => {
                let (iw, ihp) = (ir.w.round() as i32, ir.h.round() as i32);
                let sc = scaled(&c.path, img, iw, ihp);
                let ox = ir.x.round() as i32 - (sc.w - iw) / 2;
                let oy = ir.y.round() as i32 - (sc.h - ihp) / 2;
                p.c.paint_rrect(ir, rad, |px, py| {
                    let (sx, sy) = ((px - ox).clamp(0, sc.w - 1), (py - oy).clamp(0, sc.h - 1));
                    let [r, g, b, _] = crate::gfx::unpack(sc.px[(sy * sc.w + sx) as usize]);
                    [r, g, b, 255.0]
                });
            }
            None => {
                p.c.fill_rrect(ir, rad, crate::gfx::Rgba::hex(0x1A1A1F, 255));
                let busy = thumb.is_none() && s.helper.is_some();
                let t = if busy { "…" } else { "▶" };
                let tw2 = p.text_w(t, 20.0, Weight::Semi);
                p.text_c(t, tx + (tw - tw2) / 2.0, ty + ih / 2.0, 20.0, Weight::Semi, C_FAINT, 40.0);
            }
        }
        if hot {
            p.c.fill_rrect(ir, rad, crate::gfx::Rgba::new(0, 0, 0, 70));
            let (cx, cy) = (ir.x + ir.w / 2.0, ir.y + ir.h / 2.0);
            p.c.fill_circle(cx, cy, 22.0 * p.s, crate::gfx::Rgba::new(0, 0, 0, 150));
            let t = "▶";
            let tw2 = p.text_w(t, 18.0, Weight::Semi);
            p.text_c(t, tx + (tw - tw2) / 2.0 + 2.0, ty + ih / 2.0, 18.0, Weight::Semi, C_FG, 40.0);
        }
        // Länge unten rechts im Bild
        if let Some(d) = thumb.map(|t| t.dur_ms).filter(|d| *d > 0) {
            let secs = (d + 500) / 1000;
            let txt = format!("{}:{:02}", secs / 60, secs % 60);
            let bw = p.text_w(&txt, 11.0, Weight::Semi) + 12.0;
            let br = p.rf(tx + tw - bw - 8.0, ty + ih - 28.0, bw, 20.0);
            p.c.fill_rrect(br, 6.0 * p.s, crate::gfx::Rgba::new(0, 0, 0, 170));
            p.text_c(&txt, tx + tw - bw - 2.0, ty + ih - 18.0, 11.0, Weight::Semi, C_FG, bw);
        }
        // Knöpfe beim Drüberfahren
        if hot {
            buttons_right(p, tx + tw - 8.0, ty + 8.0, &[(tr!("Zeigen", "Show"), 0, Act::Tool(T::ClipShow(i))), (tr!("Schneiden", "Trim"), 1, Act::Tool(T::ClipCut(i)))]);
        }
        let title = super::thumbs::title(&c.name);
        p.text_c(&title, tx + 2.0, ty + ih + 17.0, 13.0, Weight::Semi, C_FG, tw - 4.0);
        let sub = format!("{} · {}", when(c.mtime), fmt_size(c.len));
        p.text_c(&sub, tx + 2.0, ty + ih + 37.0, 11.5, Weight::Normal, C_MUTED, tw - 4.0);
    }
    let rows = n.div_ceil(cols);
    y += rows as f32 * (th + gap);
    if n < vis.len() {
        let label = trf!("Mehr anzeigen ({} weitere)", "Show more ({} more)", vis.len() - n);
        let bw = p.text_w(&label, 12.5, Weight::Semi) + 28.0;
        p.button(x + (w - bw) / 2.0, y, &label, 0, Act::Tool(T::ClipMore));
        y += 44.0;
    }
    y + 4.0 - y0
}

fn pick_mic(hwnd: HWND) {
    let mics = with(|s| s.mics.clone()).unwrap_or_default();
    let cur = cfg().mic_dev;
    let m = crate::shell::Menu::new();
    m.flags(1, tr!("Windows-Standard", "Windows default"), MF_STRING | if cur.is_empty() { MF_CHECKED } else { 0 });
    if !mics.is_empty() {
        m.sep();
    }
    for (i, (name, id, def)) in mics.iter().enumerate() {
        let t = if *def { trf!("{name}  (Standard)", "{name}  (default)") } else { name.clone() };
        m.flags(10 + i, &t, MF_STRING | if *id == cur { MF_CHECKED } else { 0 });
    }
    match m.show(hwnd) {
        1 => set(|c| c.mic_dev.clear()),
        n @ 10.. => {
            if let Some((_, id, _)) = mics.get(n - 10) {
                if config::dev_valid(id) {
                    let id = id.clone();
                    set(|c| c.mic_dev = id);
                }
            }
        }
        _ => {}
    }
}

/// Schnitt-Editor als eigenen Prozess öffnen (eigenes Fenster, läuft unabhängig weiter)
fn open_editor(path: &std::path::Path) {
    let p = path.to_string_lossy().into_owned();
    if !super::editor::path_ok(&p) || p.contains('"') {
        crate::toast::show(tr!("Dieser Clip kann nicht geschnitten werden", "This clip cannot be trimmed"));
        return;
    }
    let Some(exe) = crate::hardware::own_exe() else { return };
    unsafe {
        let app = wide(&exe);
        let mut cmd = wide(&format!("\"{exe}\" {} \"{p}\"", super::EDIT_ARG));
        let mut si: STARTUPINFOW = zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = zeroed();
        if CreateProcessW(app.as_ptr(), cmd.as_mut_ptr(), null(), null(), 0, 0, null(), null(), &si, &mut pi) != 0 {
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
        } else {
            crate::toast::show(tr!("Schnitt-Editor konnte nicht gestartet werden", "The trim editor could not be started"));
        }
    }
}

fn recent_path(i: usize) -> Option<PathBuf> {
    with(|s| s.clips.get(i).map(|c| c.path.clone())).flatten().filter(|p| p.is_file())
}

pub fn act(hwnd: HWND, t: T) {
    match t {
        T::ClipOn => set(|c| c.enabled = !c.enabled),
        T::ClipSave => save_now(),
        T::ClipLen(i) => set(|c| c.seconds = LENGTHS[i.min(LENGTHS.len() - 1)]),
        T::ClipRes(i) => set(|c| c.max_h = HEIGHTS[i.min(HEIGHTS.len() - 1)]),
        T::ClipFps(f) => set(|c| c.fps = if f == 30 { 30 } else { 60 }),
        T::ClipQual(q) => set(|c| c.quality = q.min(1)),
        T::ClipGame => set(|c| c.game_audio = !c.game_audio),
        T::ClipMic => set(|c| c.mic = !c.mic),
        T::ClipMicDev => pick_mic(hwnd),
        T::ClipOverlay => set(|c| c.overlay = !c.overlay),
        T::ClipSub => set(|c| c.subfolders = !c.subfolders),
        T::ClipExpert => set(|c| c.expert = !c.expert),
        T::ClipRepair => start_repair(),
        T::ClipCorner(k) => set(|c| c.corner = k.min(3)),
        T::ClipSound(k) => set(|c| c.sound = k.min(2)),
        T::ClipPreview => {
            if with(|s| s.hwnd.is_null()).unwrap_or(true) {
                crate::toast::show(tr!("Vorschau geht nur, wenn Spiel-Clips eingeschaltet sind", "Preview only works while game clips are on"));
            } else {
                post(super::WM_CLIP_PREVIEW, 0);
            }
        }
        T::ClipFolderPick => {
            if let Some(f) = crate::shell::browse_folder(hwnd, tr!("Ordner für Spiel-Clips wählen", "Choose a folder for game clips")) {
                if crate::config::folder_allowed(&f) {
                    set(|c| c.folder = f);
                } else {
                    crate::shell::message(
                        hwnd,
                        tr!("Bitte einen Ordner auf einem lokalen Laufwerk wählen (z. B. D:\\Clips).\n\nNetzwerkpfade sind aus Sicherheitsgründen nicht erlaubt.", "Please choose a folder on a local drive (e.g. D:\\Clips).\n\nNetwork paths are not allowed for security reasons."),
                        windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONWARNING,
                    );
                }
            }
        }
        T::ClipFolderReset => set(|c| c.folder.clear()),
        T::ClipFolderOpen => {
            if let Some(d) = cfg().target() {
                let _ = std::fs::create_dir_all(&d);
                crate::shell::open(&wide(&d.to_string_lossy()));
            }
        }
        T::ClipPlay(i) => {
            if let Some(p) = recent_path(i) {
                crate::shell::open(&wide(&p.to_string_lossy()));
            }
        }
        T::ClipCut(i) => {
            if let Some(p) = recent_path(i) {
                open_editor(&p);
            }
        }
        T::ClipMore => {
            with(|s| s.shown += GALLERY_STEP);
            load_thumbs(true);
        }
        T::ClipFilter(CHIPS_MORE) => {
            with(|s| s.all_games = !s.all_games);
        }
        T::ClipFilter(i) => {
            with(|s| {
                s.filter = if i == 0 { None } else { s.games.get(i - 1).map(|g| super::thumbs::game_key(&g.0)) };
                s.shown = GALLERY_STEP;
            });
            load_thumbs(true);
        }
        T::ClipLog => match super::log::path().filter(|p| p.is_file()) {
            Some(p) => crate::shell::open(&wide(&p.to_string_lossy())),
            None => crate::toast::show(tr!("Noch kein Protokoll vorhanden", "No log yet")),
        },
        T::ClipCutMode(m) => set(|c| c.cut_mode = m.min(1)),
        T::ClipCutFolderReset => set(|c| c.cut_folder.clear()),
        T::ClipCutFolder => {
            if let Some(f) = crate::shell::browse_folder(hwnd, tr!("Ordner für geschnittene Clips wählen", "Choose a folder for trimmed clips")) {
                if crate::config::folder_allowed(&f) {
                    set(|c| c.cut_folder = f);
                } else {
                    crate::shell::message(
                        hwnd,
                        tr!("Bitte einen Ordner auf einem lokalen Laufwerk wählen.\n\nNetzwerkpfade sind aus Sicherheitsgründen nicht erlaubt.", "Please choose a folder on a local drive.\n\nNetwork paths are not allowed for security reasons."),
                        windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONWARNING,
                    );
                }
            }
        }
        T::ClipShow(i) => {
            if let Some(p) = recent_path(i) {
                crate::shell::show_in_explorer(&wide(&p.to_string_lossy()));
            }
        }
        _ => {}
    }
    crate::settings::invalidate();
}
