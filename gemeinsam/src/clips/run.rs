//! Der Aufnahme-Prozess `bitcubby.exe --clips`: unsichtbares Fenster, Tastenkürzel, Spiel
//! beobachten, Clips speichern. Kein Tray-Symbol – BitCubby zeigt alles an.

use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcessId};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::config::{self, Config};
use super::recorder::Recorder;
use super::{detect, ring, save, Status};
use crate::util::wide;

const WM_SAVED: u32 = WM_APP + 2;
const TIMER_WATCH: usize = 1;
const TIMER_KEYS: usize = 2;
const HOTKEY_ID: i32 = 1;
/// Abfrage des Kürzels, solange ein Vollbild-Fenster vorne ist (ms)
const KEY_POLL_MS: u32 = 20;
/// zwei Auslöser innerhalb dieser Zeit zählen als einer (Kürzel + Abfrage)
const DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(800);

struct App {
    cfg: Config,
    rec: Option<Recorder>,
    /// Fenster, bei dem die Aufnahme fehlschlug (nicht in einer Schleife neu versuchen)
    failed: Option<isize>,
    saving: bool,
    own_pid: u32,
    key_ok: bool,
    key_paused: bool,
    /// schon gemeldete Hinweise der laufenden Aufnahme
    shown: usize,
    status: Status,
    /// zuletzt gesendet (nur bei Änderung erneut senden)
    sent: String,
    /// Sekunden ohne BitCubby
    orphan: u32,
    /// Monitor des Spiels beim Speichern (für die Einblendung)
    save_monitor: isize,
    /// (EXE-Pfad, lesbarer Name) des aktuellen Spiels
    names: Option<(String, String)>,
    /// Kürzel-Abfrage läuft / Kürzel war beim letzten Blick gedrückt
    polling: bool,
    key_down: bool,
    last_trigger: Option<std::time::Instant>,
    /// zuletzt protokolliertes Spiel (nur Wechsel protokollieren)
    logged_game: Option<String>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Ergebnis des Speicher-Threads: Ok((Sekunden, Dateiname, Spiel)) oder Err((kurz, ausführlich))
type SaveResult = Result<(u32, String, String), (String, String)>;
static SAVE_RESULT: Mutex<Option<SaveResult>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// Einstieg für `bitcubby.exe --clips`. Liefert den Exit-Code.
pub fn main(tray_class: &'static str) -> u32 {
    if crate::security::is_elevated() {
        return super::EXIT_NO_RETRY; // nie mit Adminrechten aufnehmen
    }
    unsafe {
        let name = wide(super::MUTEX);
        let m = CreateMutexW(None, true, PCWSTR(name.as_ptr()));
        if m.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
            return 4; // läuft noch (z. B. kurz nach einem Update): BitCubby versucht es gleich wieder
        }
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = wide(super::CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let Ok(hwnd) = CreateWindowExW(WINDOW_EX_STYLE(0), PCWSTR(class.as_ptr()), PCWSTR(class.as_ptr()), WS_POPUP, 0, 0, 0, 0, None, None, Some(hinst), None) else {
            return 1;
        };
        TRAY.with(|t| *t.borrow_mut() = tray_class);
        let app = App {
            cfg: config::load(),
            rec: None,
            failed: None,
            saving: false,
            own_pid: GetCurrentProcessId(),
            key_ok: true,
            key_paused: false,
            shown: 0,
            status: Status::default(),
            sent: String::new(),
            orphan: 0,
            save_monitor: 0,
            names: None,
            polling: false,
            key_down: false,
            last_trigger: None,
            logged_game: None,
        };
        super::log::log(&format!("Aufnahme-Prozess gestartet (BitCubby {})", crate::VERSION));
        APP.with(|a| *a.borrow_mut() = Some(app));
        if super::sys::mf_startup().is_err() {
            notify(hwnd, false, tr!("Media Foundation fehlt (z. B. Windows „N“-Edition ohne Media Feature Pack) – Spiel-Clips sind nicht möglich.", "Media Foundation is missing (e.g. Windows “N” edition without the Media Feature Pack) – game clips are not possible."));
            return super::EXIT_NO_RETRY;
        }
        apply_hotkey(hwnd);
        SetTimer(Some(hwnd), TIMER_WATCH, 1000, None);
        send_status(hwnd, true);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        with(|a| a.rec = None);
        super::sys::mf_shutdown();
    }
    0
}

thread_local! {
    static TRAY: RefCell<&'static str> = const { RefCell::new("") };
}

// ---------------------------------------------------------------- an BitCubby melden

/// Tray-Fenster von BitCubby – nur, wenn es aus derselben EXE läuft
fn tray_window() -> Option<HWND> {
    let class = wide(TRAY.with(|t| *t.borrow()));
    unsafe {
        let tray = FindWindowW(PCWSTR(class.as_ptr()), PCWSTR::null()).ok()?;
        let mut pid = 0u32;
        GetWindowThreadProcessId(tray, Some(&mut pid));
        let (a, b) = (crate::hardware::exe_path_of(pid)?, crate::hardware::own_exe()?);
        a.eq_ignore_ascii_case(&b).then_some(tray)
    }
}

fn send_status(hwnd: HWND, force: bool) {
    let Some(wire) = with(|a| {
        a.status.key_ok = a.key_ok || a.key_paused || a.cfg.key == 0;
        // lesbarer Spielname, einmal je Spiel ermittelt
        if let Some(r) = &a.rec {
            let exe = r.ring.lock().map(|g| g.game.clone()).unwrap_or_default();
            if a.names.as_ref().is_none_or(|(e, _)| *e != exe) {
                let n = super::names::game_name(&exe, &window_title(r.hwnd), super::names::product_name);
                a.names = Some((exe, n));
            }
        }
        a.status.game = a.rec.as_ref().and(a.names.as_ref()).map(|(_, n)| n.clone());
        a.status.mb = a.rec.as_ref().map_or(0, |r| r.buffered_mb() as u32);
        a.status.secs = a.rec.as_ref().and_then(|r| r.ring.lock().ok().map(|g| g.buffered_secs())).unwrap_or(0);
        let w = a.status.wire();
        (force || w != a.sent).then(|| {
            a.sent = w.clone();
            w
        })
    })
    .flatten() else {
        return;
    };
    let Some(tray) = tray_window() else { return };
    let cds = COPYDATASTRUCT { dwData: super::COPY_STATUS, cbData: wire.len() as u32, lpData: wire.as_ptr() as *mut _ };
    unsafe {
        SendMessageTimeoutW(tray, WM_COPYDATA, WPARAM(hwnd.0 as usize), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 2000, None);
    }
}

/// Meldung an BitCubby (erscheint auf der Seite; als Einblendung nur außerhalb des Spiels)
fn notify(hwnd: HWND, ok: bool, text: &str) {
    with(|a| {
        a.status.seq = a.status.seq.wrapping_add(1);
        a.status.msg = Some((ok, text.to_string()));
    });
    send_status(hwnd, true);
}

fn apply_hotkey(hwnd: HWND) {
    let Some((k, paused)) = with(|a| (a.cfg.key, a.key_paused)) else { return };
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
        let ok = paused || k == 0 || RegisterHotKey(Some(hwnd), HOTKEY_ID, HOT_KEY_MODIFIERS((k >> 16) | MOD_NOREPEAT.0), k & 0xFFFF).is_ok();
        let changed = with(|a| std::mem::replace(&mut a.key_ok, ok) != ok).unwrap_or(false);
        if !paused && (changed || !ok) {
            super::log::log(&format!(
                "Tastenkürzel {}: {}",
                crate::keys::label(k),
                if k == 0 { "keins" } else if ok { "angemeldet" } else { "von einem anderen Programm belegt – im Spiel wird es trotzdem abgefragt" }
            ));
        }
    }
}

// ---------------------------------------------------------------- Spiel beobachten

fn watch(hwnd: HWND) {
    // Ohne BitCubby nicht weiterlaufen (das Job-Objekt beendet uns ohnehin)
    let alive = tray_window().is_some();
    let quit = with(|a| {
        a.orphan = if alive { 0 } else { a.orphan + 1 };
        a.orphan >= 5
    });
    if quit == Some(true) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return;
    }
    let Some(own) = with(|a| a.own_pid) else { return };
    let game = detect::foreground_game(own);
    let mut notice: Option<String> = None;
    with(|a| {
        // Bild-Aufnahme unterbrochen (Bildschirmmodus, Vollbild-Wechsel, Sperrbildschirm, Treiber)?
        // Dann nur sie neu starten – der Puffer mit allem davor bleibt erhalten.
        if let Some(r) = &mut a.rec {
            if !r.alive() {
                let mode_change = r.ctl.restart.load(Ordering::Relaxed);
                let monitor = game.as_ref().filter(|g| g.pid == r.pid).map_or(r.monitor, |g| g.monitor);
                let secs = r.buffered_secs();
                if r.restart_video(monitor, !mode_change) {
                    let why = if mode_change { "Bildschirm neu verbunden" } else { "Bild-Aufnahme nach Fehler neu gestartet" };
                    super::log::log(&format!("{why}, Puffer behalten ({secs} s)"));
                    if !mode_change {
                        a.shown = 0;
                    }
                } else {
                    a.failed = Some(r.hwnd);
                    notice = r.errors().first().cloned();
                    super::log::log("Bild-Aufnahme scheitert wiederholt – aufgegeben");
                    a.rec = None;
                }
            }
        }
        match (&game, &mut a.rec) {
            // dasselbe Spiel (gleicher Prozess) – auch wenn es ein neues Fenster hat
            (Some(g), Some(r)) if r.pid == g.pid => {
                if r.hwnd != g.hwnd {
                    r.hwnd = g.hwnd;
                    super::log::log("Spiel hat ein neues Fenster – Aufnahme und Puffer laufen weiter");
                }
                if r.monitor != g.monitor {
                    // auf anderen Monitor gezogen: Bild-Aufnahme dort neu verbinden, Puffer bleibt
                    r.move_to(g.monitor);
                    super::log::log("Spiel auf anderem Monitor – Bild-Aufnahme neu verbunden, Puffer behalten");
                }
                r.set_active(true);
            }
            (Some(g), _) if a.failed == Some(g.hwnd) => {}
            (Some(g), _) => {
                if a.rec.take().is_some() {
                    super::log::log("Anderes Spiel – neuer Puffer");
                }
                a.failed = None;
                a.shown = 0;
                a.rec = Some(Recorder::start(g.hwnd, g.pid, g.monitor, &g.exe, a.cfg.clone()));
            }
            (None, Some(r)) => {
                // Alt+Tab oder Fensterwechsel des Spiels: Puffer behalten, Desktop nicht aufnehmen.
                // Erst wenn das Spiel wirklich beendet ist, wird der Puffer frei.
                if detect::window_exists(r.hwnd) || pid_alive(r.pid) {
                    r.set_active(false);
                } else {
                    super::log::log("Spiel beendet – Puffer freigegeben");
                    a.rec = None;
                }
            }
            (None, None) => {}
        }
        a.status.in_game = game.is_some();
        let name = game.as_ref().map(|g| detect::exe_name(&g.exe));
        if name != a.logged_game {
            match &name {
                Some(n) => super::log::log(&format!("Spiel erkannt: {n}")),
                None => super::log::log("Kein Spiel mehr im Vordergrund"),
            }
            a.logged_game = name;
        }
        // Hinweise einer laufenden Aufnahme (z. B. Mikrofon nicht verfügbar) einmal melden
        if let Some(r) = &a.rec {
            let errs = r.errors();
            if errs.len() > a.shown {
                notice = errs.last().cloned();
                a.shown = errs.len();
            }
        }
    });
    // Kürzel zusätzlich abfragen, solange ein Vollbild-Fenster vorne ist: manche Spiele
    // blockieren angemeldete Tastenkürzel, solange sie im Vordergrund sind
    let want = game.is_some() || detect::fullscreen_foreground(own);
    if with(|a| std::mem::replace(&mut a.polling, want) != want).unwrap_or(false) {
        unsafe {
            if want {
                SetTimer(Some(hwnd), TIMER_KEYS, KEY_POLL_MS, None);
            } else {
                let _ = KillTimer(Some(hwnd), TIMER_KEYS);
                with(|a| a.key_down = false);
            }
        }
    }
    if let Some(e) = notice {
        super::log::log(&format!("Aufnahme nicht möglich: {e}"));
        notify(hwnd, false, &trf!("Aufnahme nicht möglich: {e}", "Recording not possible: {e}"));
    } else {
        send_status(hwnd, false);
    }
}

/// Läuft der Prozess noch? (Bei Anti-Cheat-Schutz ohne Zugriff: `false`, dann zählt das Fenster.)
fn pid_alive(pid: u32) -> bool {
    use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { return false };
        let alive = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        let _ = CloseHandle(h);
        alive
    }
}

fn reload(hwnd: HWND) {
    crate::i18n::init();
    let new = config::load();
    with(|a| {
        let old = std::mem::replace(&mut a.cfg, new.clone());
        if new.needs_restart(&old) {
            a.rec = None; // startet beim nächsten Blick aufs Spiel mit den neuen Einstellungen
            a.failed = None;
        } else if let Some(r) = &a.rec {
            r.set_length(new.seconds);
        }
    });
    apply_hotkey(hwnd);
    send_status(hwnd, true);
}

// ---------------------------------------------------------------- Kürzel abfragen

fn down(vk: u16) -> bool {
    let s = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk as i32) };
    s < 0
}

/// Ist genau diese Kombination gedrückt (wie bei RegisterHotKey: keine weiteren Zusatztasten)?
fn combo_down(k: u32) -> bool {
    let (mods, vk) = (k >> 16, (k & 0xFFFF) as u16);
    if vk == 0 || !down(vk) {
        return false;
    }
    let alt = down(0x12);
    let ctrl = down(0x11);
    let shift = down(0x10);
    let win = down(0x5B) || down(0x5C);
    alt == (mods & 1 != 0) && ctrl == (mods & 2 != 0) && shift == (mods & 4 != 0) && win == (mods & 8 != 0)
}

fn poll_key(hwnd: HWND) {
    let Some((k, paused, was)) = with(|a| (a.cfg.key, a.key_paused, a.key_down)) else { return };
    if paused || k == 0 {
        return;
    }
    let now = combo_down(k);
    with(|a| a.key_down = now);
    if now && !was {
        trigger(hwnd, "Abfrage");
    }
}

/// Kürzel gedrückt (angemeldetes Kürzel oder Abfrage) – doppelte Auslöser zählen einmal
fn trigger(hwnd: HWND, source: &str) {
    let fire = with(|a| {
        let t = std::time::Instant::now();
        let dup = a.last_trigger.is_some_and(|l| t.duration_since(l) < DEBOUNCE);
        if !dup {
            a.last_trigger = Some(t);
        }
        !dup
    })
    .unwrap_or(false);
    if fire {
        super::log::log(&format!("Kürzel gedrückt ({source})"));
        save_clip(hwnd);
    }
}

// ---------------------------------------------------------------- Speichern

fn stamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// Rückmeldung im Spiel: Einblendung (falls eingeschaltet) und Ton
fn feedback(monitor: isize, n: super::overlay::Notice) {
    let Some((overlay, corner, sound)) = with(|a| (a.cfg.overlay, a.cfg.corner, a.cfg.sound)) else { return };
    let ok = !matches!(n, super::overlay::Notice::Error(_));
    let done = !matches!(n, super::overlay::Notice::Saving(_));
    if overlay {
        super::overlay::show(monitor, corner, n);
    }
    if done {
        super::sound::play(sound, ok);
    }
}

/// Fenstertitel (für Sonderfälle wie Minecraft Java)
fn window_title(hwnd: isize) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(HWND(hwnd as *mut _), &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

fn fail(hwnd: HWND, monitor: isize, short: &str, long: &str) {
    super::log::log(&format!("Kein Clip: {long}"));
    feedback(monitor, super::overlay::Notice::Error(short.to_string()));
    notify(hwnd, false, long);
}

fn preview() {
    let mon = super::overlay::monitor_of(0);
    let secs = with(|a| a.cfg.seconds).unwrap_or(60);
    feedback(mon, super::overlay::Notice::Saved(secs, tr!("Vorschau", "Preview").into()));
}

fn save_clip(hwnd: HWND) {
    let monitor = super::overlay::monitor_of(with(|a| a.rec.as_ref().map_or(0, |r| r.hwnd)).unwrap_or(0));
    let r = with(|a| {
        if a.saving {
            return Err(None);
        }
        let Some(rec) = &a.rec else {
            return Err(Some((tr!("Kein Spiel im Vollbild erkannt", "No fullscreen game detected"), tr!("Kein Spiel erkannt – Clips werden aufgenommen, solange ein Spiel im Vollbild läuft.", "No game detected – clips are recorded while a game is running fullscreen."))));
        };
        let Some(clip) = rec.snapshot() else {
            return Err(Some((tr!("Noch nichts aufgenommen", "Nothing recorded yet"), tr!("Es ist noch nichts aufgenommen – gleich noch einmal versuchen.", "Nothing has been recorded yet – try again in a moment."))));
        };
        let Some(dir) = a.cfg.target() else {
            return Err(Some((tr!("Kein Speicherordner", "No save folder"), tr!("Kein Speicherordner gefunden.", "No save folder found."))));
        };
        a.saving = true;
        Ok((clip, dir, rec.hwnd, a.cfg.subfolders))
    });
    let (clip, dir, game_hwnd, subfolders) = match r {
        Some(Ok(c)) => c,
        Some(Err(Some((short, long)))) => {
            fail(hwnd, monitor, short, long);
            return;
        }
        _ => return,
    };
    let secs = ((clip.video.last().map_or(0, |p| p.t + p.dur) - clip.video[0].t) / ring::SEC).max(0) as u32;
    feedback(monitor, super::overlay::Notice::Saving(secs));
    with(|a| a.save_monitor = monitor);
    // „Fortnite“ statt „FortniteClient-Win64-Shipping“; je Spiel ein Unterordner
    let title = super::names::game_name(&clip.game, &window_title(game_hwnd), super::names::product_name);
    let dir = if subfolders { dir.join(&title) } else { dir };
    let name = save::file_name(&title, &stamp());
    let target = hwnd.0 as isize;
    std::thread::spawn(move || {
        let res = (|| {
            std::fs::create_dir_all(&dir).map_err(|_| (tr!("Ordner nicht beschreibbar", "Folder not writable").to_string(), trf!("Ordner „{}“ konnte nicht angelegt werden.", "Could not create folder “{}”.", dir.display())))?;
            let mut path = dir.join(&name);
            let mut n = 2;
            while path.exists() && n < 100 {
                path = dir.join(name.replace(".mp4", &format!(" ({n}).mp4")));
                n += 1;
            }
            save::write(&clip, &path).map_err(|e| (tr!("Speichern fehlgeschlagen", "Saving failed").to_string(), trf!("Speichern fehlgeschlagen: {e}", "Saving failed: {e}")))?;
            Ok((secs, path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(), title))
        })();
        if let Ok(mut r) = SAVE_RESULT.lock() {
            *r = Some(res);
        }
        unsafe {
            let _ = PostMessageW(Some(HWND(target as *mut _)), WM_SAVED, WPARAM(0), LPARAM(0));
        }
    });
}

fn saved(hwnd: HWND) {
    let monitor = with(|a| {
        a.saving = false;
        a.save_monitor
    })
    .unwrap_or(0);
    let res = SAVE_RESULT.lock().ok().and_then(|mut r| r.take());
    match res {
        Some(Ok((secs, file, game))) => {
            super::log::log(&format!("Clip gespeichert: {file} ({secs} s)"));
            feedback(monitor, super::overlay::Notice::Saved(secs, game));
            notify(hwnd, true, &trf!("Clip gespeichert: {file} ({})", "Clip saved: {file} ({})", super::overlay::duration(secs)));
        }
        Some(Err((short, long))) => fail(hwnd, monitor, &short, &long),
        None => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp.0 == TIMER_WATCH => {
            watch(hwnd);
            LRESULT(0)
        }
        WM_HOTKEY if wp.0 as i32 == HOTKEY_ID => {
            trigger(hwnd, "Tastenkürzel");
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_KEYS => {
            poll_key(hwnd);
            LRESULT(0)
        }
        super::WM_CLIP_SAVE => {
            save_clip(hwnd);
            LRESULT(0)
        }
        super::WM_CLIP_PREVIEW => {
            preview();
            LRESULT(0)
        }
        super::WM_CLIP_RELOAD => {
            reload(hwnd);
            LRESULT(0)
        }
        super::WM_CLIP_PAUSE_KEY => {
            with(|a| a.key_paused = wp.0 != 0);
            apply_hotkey(hwnd);
            send_status(hwnd, false);
            LRESULT(0)
        }
        WM_SAVED => {
            saved(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
