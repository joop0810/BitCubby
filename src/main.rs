//! BitCubby – schlanke Desktop-Bereiche für Windows.
//! Keine Netzwerkzugriffe, keine Telemetrie, keine Adminrechte.

#![windows_subsystem = "windows"]
#![allow(clippy::too_many_arguments, clippy::wrong_self_convention, clippy::type_complexity, clippy::needless_range_loop)]

#[macro_use]
mod i18n;
mod autostart;
mod bg;
mod boot;
mod clips;
mod config;
mod dialog;
mod diskuse;
mod display;
mod fence;
mod gfx;
mod hardware;
mod keys;
mod icons;
mod locks;
mod look;
mod security;
mod settings;
mod shell;
mod style;
mod text;
mod toast;
mod tools;
mod update;
mod util;
mod wallpaper;
mod watch;

use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentProcessId, INFINITE};
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::config::{FenceCfg, Kind, Settings};
use crate::fence::Fence;
use crate::shell::Menu;
use crate::util::*;

pub const APP_NAME: &str = "BitCubby";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const TRAY_CLASS: &str = "Bitwedel.BitCubby.Tray";
const WM_TRAY: u32 = WM_APP + 1;
/// Ein zweiter Start von bitcubby.exe schickt diese Nachricht: "Menü zeigen".
const WM_SHOW_MENU: u32 = WM_APP + 2;
/// … bzw. diese (Desktop-Rechtsklick → "Neuer BitCubby-Bereich").
const WM_NEW_AREA: u32 = WM_APP + 3;
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;
const TIMER_TRAY_RETRY: usize = 1;
/// Aufnahme-Prozess der Spiel-Clips überwachen
const TIMER_CLIPS: usize = 2;
static TRAY_TRIES: AtomicU32 = AtomicU32::new(0);
static WELCOME_PENDING: AtomicBool = AtomicBool::new(false);
/// Nur beim bewussten "Beenden" alle Symbole auf den Desktop zurückgeben –
/// nicht beim Abmelden/Herunterfahren (beim nächsten Start würden sie sonst flackern).
static RELEASE_ON_EXIT: AtomicBool = AtomicBool::new(false);
static MSG_TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

pub struct App {
    hinst: HINSTANCE,
    pub tray: HWND,
    pub fences: Vec<Fence>,
    hidden: bool,
    /// true, solange "Desktop anzeigen" aktiv ist und die Bereiche obenauf liegen.
    pub raised: bool,
    pub settings: Settings,
    cfg_path: Option<PathBuf>,
    /// Desktop des Benutzers und öffentlicher Desktop (kleingeschrieben, ohne "\" am Ende).
    desktop_dirs: Vec<String>,
    user_desktop: String,
    /// Gespeicherte Bereiche, solange die Desktop-Bereiche ausgeschaltet sind
    parked: Vec<FenceCfg>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Zugriff auf den App-Zustand. Liefert `None`, wenn er gerade schon in Benutzung ist
/// (Windows ruft Fensterprozeduren verschachtelt auf) – dann wird einfach nichts getan.
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => guard.as_mut().map(f),
        Err(_) => None,
    })
}

/// Liegt die Datei direkt auf dem Desktop (nicht in einem Unterordner)?
fn on_desktop(dirs: &[String], path: &str) -> bool {
    match path.rsplit_once('\\') {
        Some((parent, name)) => !name.is_empty() && dirs.iter().any(|d| *d == parent.to_lowercase()),
        None => false,
    }
}

/// Setzt oder entfernt das Attribut "versteckt" – die EINZIGE Änderung,
/// die BitCubby an Dateien vornimmt, und nur bei Dateien direkt auf dem Desktop.
fn set_file_hidden(dirs: &[String], path: &str, hide: bool) -> bool {
    if !config::folder_allowed(path) || !on_desktop(dirs, path) {
        return false;
    }
    let w = wide(path);
    unsafe {
        let attrs = GetFileAttributesW(w.as_ptr());
        if attrs == INVALID_FILE_ATTRIBUTES {
            return false;
        }
        if (attrs & FILE_ATTRIBUTE_HIDDEN != 0) == hide {
            return true;
        }
        // Nur setzbare Attribute weitergeben (inkl. OneDrive "immer behalten"/"nur online")
        const SETTABLE: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x100 | 0x1000 | 0x2000 | 0x8_0000 | 0x10_0000;
        let mut new = attrs & SETTABLE;
        if hide {
            new |= FILE_ATTRIBUTE_HIDDEN;
        } else {
            new &= !FILE_ATTRIBUTE_HIDDEN;
        }
        if new == 0 {
            new = FILE_ATTRIBUTE_NORMAL;
        }
        let ok = SetFileAttributesW(w.as_ptr(), new) != 0;
        if ok {
            SHChangeNotify(SHCNE_ATTRIBUTES as _, SHCNF_PATHW, w.as_ptr().cast(), null());
        }
        ok
    }
}

impl App {
    pub fn save(&self) {
        if let Some(p) = &self.cfg_path {
            let cfgs: Vec<FenceCfg> = self.fences.iter().map(|f| f.cfg.clone()).chain(self.parked.iter().cloned()).collect();
            config::save(p, &self.settings, &cfgs);
        }
    }

    pub fn cfg_dir(&self) -> Option<String> {
        self.cfg_path.as_ref()?.parent()?.to_str().map(str::to_string)
    }

    /// Allgemeine Darstellung ändern (Bereiche mit eigener Darstellung behalten ihre).
    pub fn set_global_style(&mut self, st: style::Style) {
        self.settings.style = st;
        let b = self.settings.behavior;
        for f in &mut self.fences {
            f.set_look(st, b);
        }
    }

    pub fn set_behavior(&mut self, b: style::Behavior) {
        self.settings.behavior = b;
        let st = self.settings.style;
        for f in &mut self.fences {
            f.set_look(st, b);
        }
        self.save();
    }

    fn rerender_all(&mut self) {
        for f in &mut self.fences {
            f.render();
        }
    }

    fn add_fence(&mut self, cfg: FenceCfg) -> bool {
        if self.fences.len() >= config::MAX_FENCES {
            return false;
        }
        let Some(f) = Fence::create(self.hinst, cfg, &self.user_desktop, self.settings.style, self.settings.behavior) else {
            return false;
        };
        if self.hidden {
            unsafe { ShowWindow(f.hwnd, SW_HIDE) };
        }
        self.fences.push(f);
        true
    }

    fn fence_mut(&mut self, hwnd: HWND) -> Option<&mut Fence> {
        self.fences.iter_mut().find(|f| f.hwnd == hwnd)
    }

    fn all_desktop_items(&self) -> Vec<String> {
        self.fences.iter().flat_map(|f| f.desktop_items().iter().cloned()).collect()
    }

    /// Ordnet Desktop-Symbole einem Bereich zu (aus anderen Bereichen entfernt).
    fn assign(&mut self, target: HWND, paths: &[String]) {
        for f in &mut self.fences {
            if let Some(v) = f.desktop_items_mut() {
                v.retain(|x| !paths.iter().any(|p| p.eq_ignore_ascii_case(x)));
            }
        }
        if let Some(v) = self.fence_mut(target).and_then(|f| f.desktop_items_mut()) {
            for p in paths {
                if v.len() < config::MAX_DESKTOP_ITEMS {
                    v.push(p.clone());
                }
            }
        }
        for f in self.fences.iter_mut().filter(|f| f.is_desktop()) {
            f.rescan();
        }
        self.save();
    }

    fn room_in(&self, hwnd: HWND) -> usize {
        self.fences
            .iter()
            .find(|f| f.hwnd == hwnd && f.is_desktop())
            .map_or(0, |f| config::MAX_DESKTOP_ITEMS.saturating_sub(f.desktop_items().len()))
    }

    fn set_hidden(&mut self, hidden: bool) {
        self.hidden = hidden;
        for f in &self.fences {
            unsafe { ShowWindow(f.hwnd, if hidden { SW_HIDE } else { SW_SHOWNOACTIVATE }) };
        }
    }

    fn set_raised(&mut self, raised: bool) {
        if raised == self.raised {
            return;
        }
        self.raised = raised;
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        for f in &self.fences {
            unsafe {
                if raised {
                    SetWindowPos(f.hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
                } else {
                    SetWindowPos(f.hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
                    SetWindowPos(f.hwnd, HWND_BOTTOM, 0, 0, 0, 0, flags);
                }
            }
        }
    }

    fn on_display_change(&mut self) {
        for f in &mut self.fences {
            f.ensure_on_screen();
            f.apply_geometry();
        }
    }
}

/// Kennung für WM_COPYDATA: Pfad für „Wer sperrt das?“
const COPY_LOCKS: usize = 0x4B4C_4244; // "DBLK"
/// Pfad aus der Befehlszeile bzw. von einer zweiten Instanz, wird nach dem Start geöffnet.
const WM_OPEN_LOCKS: u32 = WM_APP + 4;
const WM_CLIPS_ASK: u32 = WM_APP + 21;
thread_local! {
    static PENDING_LOCKS: RefCell<Option<(usize, String)>> = const { RefCell::new(None) };
}

/// `--locks <Pfad>` aus der Befehlszeile (Explorer: Shift + Rechtsklick → „Wer sperrt das?“).
fn locks_arg() -> Option<(usize, String)> {
    let mut args = std::env::args_os().skip(1);
    let a = args.next()?;
    if a != autostart::ARG_LOCKS {
        return None;
    }
    let kind = COPY_LOCKS;
    let p = args.next()?.into_string().ok()?;
    config::folder_allowed(&p).then_some((kind, p))
}

fn main() {
    let want_new = std::env::args_os().nth(1).is_some_and(|a| a == autostart::ARG_NEW);
    let want_locks = locks_arg();
    security::harden();
    i18n::init();
    // Erhöhter Lesemodus für die Plattengesundheit (vom Benutzer per UAC bestätigt): nur lesen, dann Ende
    if std::env::args_os().nth(1).is_some_and(|a| a == hardware::ARG_HEALTH) {
        hardware::elevated_main(TRAY_CLASS);
        return;
    }
    // Aufnahme-Prozess der Spiel-Clips (von BitCubby gestartet)
    if std::env::args_os().nth(1).is_some_and(|a| a == clips::ARG) {
        std::process::exit(clips::run::main(TRAY_CLASS) as i32);
    }
    // Schnitt-Editor für einen Clip (eigenes Fenster)
    if std::env::args_os().nth(1).is_some_and(|a| a == clips::EDIT_ARG) {
        std::process::exit(clips::editor::main(std::env::args_os().nth(2)) as i32);
    }
    // Vorschaubilder für die Clip-Galerie erzeugen (kurzlebig, von BitCubby gestartet)
    if std::env::args_os().nth(1).is_some_and(|a| a == clips::thumbs::ARG) {
        std::process::exit(clips::thumbs::main() as i32);
    }
    // Expertenmodus: Clips prüfen und reparieren (nur auf Knopfdruck, von BitCubby gestartet)
    if std::env::args_os().nth(1).is_some_and(|a| a == clips::thumbs::REPAIR_ARG) {
        std::process::exit(clips::thumbs::main_repair() as i32);
    }
    // Nach einem Update: warten, bis die alte Version beendet ist
    update::wait_for_old();
    if security::is_elevated() {
        shell::message(
            null_mut(),
            tr!(
                "BitCubby wurde mit Administratorrechten gestartet.\n\nAus Sicherheitsgründen läuft BitCubby nur mit normalen Benutzerrechten, \
                 sonst würden alle daraus geöffneten Programme ebenfalls als Administrator starten.",
                "BitCubby was started with administrator rights.\n\nFor security reasons BitCubby only runs with normal user rights; \
                 otherwise every program opened from it would also run as administrator."
            ),
            MB_ICONWARNING | MB_OK,
        );
        return;
    }
    unsafe {
        // Nur eine Instanz pro Benutzersitzung
        let mutex = CreateMutexW(null(), 1, wide("Local\\Bitwedel.BitCubby.Instance").as_ptr());
        if mutex.is_null() || GetLastError() == ERROR_ALREADY_EXISTS {
            // Läuft schon: der laufenden Instanz Bescheid geben.
            let other = FindWindowW(wide(TRAY_CLASS).as_ptr(), null());
            if !other.is_null() {
                let mut pid = 0;
                GetWindowThreadProcessId(other, &mut pid);
                AllowSetForegroundWindow(pid);
                if let Some((kind, path)) = &want_locks {
                    let data: Vec<u16> = path.encode_utf16().collect();
                    let cds = windows_sys::Win32::System::DataExchange::COPYDATASTRUCT {
                        dwData: *kind,
                        cbData: (data.len() * 2) as u32,
                        lpData: data.as_ptr() as *mut _,
                    };
                    SendMessageTimeoutW(other, WM_COPYDATA, 0, &cds as *const _ as LPARAM, SMTO_ABORTIFHUNG, 5000, null_mut());
                } else {
                    PostMessageW(other, if want_new { WM_NEW_AREA } else { WM_SHOW_MENU }, 0, 0);
                }
            }
            return;
        }
        // Der Vorgänger „Deskbit“ darf nicht gleichzeitig laufen (beide würden dieselben Symbole verwalten)
        if !FindWindowW(wide("Bitwedel.Deskbit.Tray").as_ptr(), null()).is_null() {
            shell::message(
                null_mut(),
                tr!(
                    "Deskbit läuft noch – BitCubby ist sein Nachfolger.\n\nBitte Deskbit beenden (Tray-Symbol → Rechtsklick → Beenden) \
                     und BitCubby dann erneut starten. Bereiche und Einstellungen werden automatisch übernommen.",
                    "Deskbit is still running – BitCubby is its successor.\n\nPlease quit Deskbit (tray icon → right-click → Quit) \
                     and start BitCubby again. Areas and settings are taken over automatically."
                ),
                MB_ICONINFORMATION | MB_OK,
            );
            return;
        }
        let migrated = config::migrate_from_deskbit();
        CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
        let hinst = GetModuleHandleW(null());
        fence::register_class(hinst);
        let tray = create_tray_window(hinst);
        if tray.is_null() {
            return;
        }

        let user_desktop = shell::known_folder(&FOLDERID_Desktop).unwrap_or_default();
        let desktop_dirs: Vec<String> = [Some(user_desktop.clone()), shell::known_folder(&FOLDERID_PublicDesktop)]
            .into_iter()
            .flatten()
            .filter(|d| !d.is_empty())
            .map(|d| d.trim_end_matches('\\').to_lowercase())
            .collect();

        let cfg_path = config::path();
        let loaded = cfg_path.as_deref().and_then(config::load);
        let first_run = loaded.is_none() && cfg_path.is_some();
        let (settings, loaded) = match loaded {
            Some((s, f)) => (s, Some(f)),
            None => (Settings::default(), None),
        };
        wallpaper::reload();
        APP.with(|c| {
            *c.borrow_mut() = Some(App {
                hinst,
                tray,
                fences: Vec::new(),
                hidden: false,
                raised: false,
                settings,
                cfg_path,
                desktop_dirs,
                user_desktop,
                parked: Vec::new(),
            })
        });
        with_app(|a| {
            if first_run {
                a.settings.behavior.areas = false;
            }
            if a.settings.behavior.areas {
                for cfg in loaded.unwrap_or_default() {
                    a.add_fence(cfg);
                }
                // Einsortierte Symbole wieder vom Desktop ausblenden (nach "Beenden" waren sie sichtbar)
                for p in a.all_desktop_items() {
                    set_file_hidden(&a.desktop_dirs, &p, true);
                }
            } else {
                // ausgeschaltet: Bereiche nur aufbewahren, alle Symbole bleiben normal auf dem Desktop
                a.parked = loaded.unwrap_or_default();
                for p in a.parked.iter().flat_map(cfg_items) {
                    set_file_hidden(&a.desktop_dirs, &p, false);
                }
            }
        });
        if first_run {
            // Desktop-Bereiche sind ab Werk aus: kein Bereich, kein Eintrag im Desktop-Rechtsklickmenü.
            // Einschalten unter Einstellungen → Bereiche.
            with_app(|a| a.save());
            autostart::set(true);
            autostart::remove_legacy();
        }
        if !first_run {
            autostart::repair();
        }
        if !areas_enabled() && autostart::menu_enabled() {
            autostart::set_menu(false);
        }
        // „Wer sperrt das?“-Menüeintrag an die Einstellung angleichen (auch nach Verschieben der EXE)
        let locks_menu = with_app(|a| a.settings.behavior.locks_menu).unwrap_or(false);
        if autostart::locks_menu_enabled() != locks_menu {
            autostart::set_locks_menu(locks_menu);
        }
        WELCOME_PENDING.store(first_run, Ordering::Relaxed);
        bg::init(tray);
        autostart::migrate_from_deskbit();
        keys::apply();
        clips::ui::init();
        SetTimer(tray, TIMER_CLIPS, 3000, None);
        update::startup();
        tray_add(tray);
        PostMessageW(tray, WM_CLIPS_ASK, 0, 0);
        if migrated {
            toast::show(tr!("Bereiche und Einstellungen von Deskbit übernommen", "Areas and settings taken over from Deskbit"));
        }

        let hook = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            null_mut(),
            Some(on_foreground),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );

        if let Some(p) = want_locks {
            PENDING_LOCKS.with(|c| *c.borrow_mut() = Some(p));
            PostMessageW(tray, WM_OPEN_LOCKS, 0, 0);
        } else if want_new {
            PostMessageW(tray, WM_NEW_AREA, 0, 0);
        }

        run_loop();
        clips::ui::quit();

        if !hook.is_null() {
            UnhookWinEvent(hook);
        }
        tray_delete(tray);
        with_app(|a| {
            a.save();
            if RELEASE_ON_EXIT.load(Ordering::Relaxed) {
                for p in a.all_desktop_items() {
                    set_file_hidden(&a.desktop_dirs, &p, false);
                }
            }
        });
        let app = APP.with(|c| c.borrow_mut().take());
        drop(app);
        DestroyWindow(tray);
        CoUninitialize();
        CloseHandle(mutex);
    }
}

/// Nachrichtenschleife, die zusätzlich auf Ordneränderungen wartet.
fn run_loop() {
    unsafe {
        let mut msg: MSG = zeroed();
        loop {
            let handles: Vec<HANDLE> =
                with_app(|a| a.fences.iter().filter_map(|f| f.watch.as_ref().map(|w| w.event)).take(60).collect()).unwrap_or_default();
            let r = MsgWaitForMultipleObjectsEx(handles.len() as u32, handles.as_ptr(), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            let i = r.wrapping_sub(WAIT_OBJECT_0) as usize;
            if i < handles.len() {
                let h = handles[i];
                with_app(|a| {
                    if let Some(f) = a.fences.iter_mut().find(|f| f.watch.as_ref().is_some_and(|w| w.event == h)) {
                        f.on_change();
                    }
                });
            }
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_QUIT {
                    return;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

/// Neuer Bereich an der Mausposition, vollständig auf dem Bildschirm.
fn default_cfg(kind: Kind) -> FenceCfg {
    let s = unsafe { GetDpiForSystem() } as i32;
    let px = |v: i32| v * s / 96;
    let (w, h) = (px(380), px(280));
    let mut pt = POINT { x: 0, y: 0 };
    let work: RECT;
    unsafe {
        GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi: windows_sys::Win32::Graphics::Gdi::MONITORINFO = zeroed();
        mi.cbSize = size_of::<windows_sys::Win32::Graphics::Gdi::MONITORINFO>() as u32;
        windows_sys::Win32::Graphics::Gdi::GetMonitorInfoW(mon, &mut mi);
        work = mi.rcWork;
    }
    let x = (pt.x - w / 2).clamp(work.left, (work.right - w).max(work.left));
    let y = (pt.y - px(14)).clamp(work.top, (work.bottom - h).max(work.top));
    FenceCfg { kind, name: String::new(), x, y, w, h, rolled: false, style: None }
}

use windows_sys::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};

pub fn pick_folder(owner: HWND) -> Option<String> {
    let folder = shell::browse_folder(owner, tr!("Welchen Ordner soll der Bereich anzeigen?", "Which folder should the area show?"))?;
    if !config::folder_allowed(&folder) {
        shell::message(
            owner,
            tr!(
                "Dieser Ordner kann nicht verwendet werden.\n\nErlaubt sind nur Ordner auf lokalen Laufwerken (z. B. C:\\…), \
                 keine Netzwerkpfade (\\\\server\\…).",
                "This folder cannot be used.\n\nOnly folders on local drives are allowed (e.g. C:\\…), \
                 no network paths (\\\\server\\…)."
            ),
            MB_ICONWARNING | MB_OK,
        );
        return None;
    }
    Some(folder)
}

fn add_and_report(cfg: FenceCfg) {
    let owner = with_app(|a| a.tray).unwrap_or(null_mut());
    let ok = with_app(|a| {
        let ok = a.add_fence(cfg);
        a.save();
        ok
    });
    if ok == Some(false) {
        shell::message(owner, &trf!("Es sind höchstens {} Bereiche möglich.", "At most {} areas are possible.", config::MAX_FENCES), MB_ICONINFORMATION | MB_OK);
    }
    settings::refresh();
}

pub fn rename_fence(hwnd: HWND, current: &str) {
    if let Some(new) = dialog::ask_name(tr!("Bereich umbenennen", "Rename area"), current) {
        with_app(|a| {
            if let Some(f) = a.fences.iter_mut().find(|f| f.hwnd == hwnd) {
                f.set_name(new);
            }
            a.save();
        });
        settings::refresh();
    }
}

pub fn confirm_remove_fence(hwnd: HWND) {
    let Some((owner, folder)) = with_app(|a| (a.tray, a.fences.iter().any(|f| f.hwnd == hwnd && !f.is_desktop()))) else { return };
    let text = if folder {
        tr!("Diesen Bereich entfernen?\n\nDer Ordner und alle Dateien darin bleiben unverändert.", "Remove this area?\n\nThe folder and all files in it stay unchanged.")
    } else {
        tr!("Diesen Bereich entfernen?\n\nDie Symbole darin erscheinen wieder auf dem Desktop.", "Remove this area?\n\nIts icons will appear on the desktop again.")
    };
    if shell::confirm(owner, text) {
        remove_fence(hwnd);
        settings::refresh();
    }
}

/// Für ein Update beenden: einsortierte Symbole bleiben versteckt, die neue Version übernimmt sie.
pub fn quit_for_update() {
    unsafe { PostQuitMessage(0) };
}

/// Bewusst beenden: einsortierte Symbole erscheinen wieder auf dem Desktop.
pub fn quit() {
    RELEASE_ON_EXIT.store(true, Ordering::Relaxed);
    unsafe { PostQuitMessage(0) };
}

/// Arbeitsflächen aller Bildschirme (ohne Taskleiste).
pub fn work_areas() -> Vec<RECT> {
    use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
    unsafe extern "system" fn cb(mon: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> windows_sys::core::BOOL {
        let v = &mut *(data as *mut Vec<RECT>);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) != 0 && v.len() < 16 {
            v.push(mi.rcWork);
        }
        1
    }
    let mut v: Vec<RECT> = Vec::new();
    unsafe { EnumDisplayMonitors(null_mut(), null(), Some(cb), &mut v as *mut _ as LPARAM) };
    v
}

fn cfg_items(c: &FenceCfg) -> Vec<String> {
    match &c.kind {
        Kind::Desktop(v) => v.clone(),
        _ => Vec::new(),
    }
}

pub fn areas_enabled() -> bool {
    with_app(|a| a.settings.behavior.areas).unwrap_or(false)
}

/// Hauptschalter Desktop-Bereiche. Aus: alle Bereiche verschwinden, ihre Symbole liegen wieder
/// normal auf dem Desktop, der Eintrag im Desktop-Rechtsklickmenü wird entfernt. An: alles kommt
/// so zurück, wie es war (die Bereiche bleiben dazwischen gespeichert).
pub fn set_areas_enabled(on: bool) {
    let changed = with_app(|a| {
        if a.settings.behavior.areas == on {
            return false;
        }
        a.settings.behavior.areas = on;
        if on {
            for cfg in std::mem::take(&mut a.parked) {
                a.add_fence(cfg);
            }
            for p in a.all_desktop_items() {
                set_file_hidden(&a.desktop_dirs, &p, true);
            }
        } else {
            let items = a.all_desktop_items();
            a.parked = a.fences.iter().map(|f| f.cfg.clone()).collect();
            a.fences.clear();
            for p in items {
                set_file_hidden(&a.desktop_dirs, &p, false);
            }
        }
        a.save();
        true
    })
    .unwrap_or(false);
    if changed {
        autostart::set_menu(on);
        settings::refresh();
    }
}

/// Neuer Bereich für Desktop-Symbole (Name wird abgefragt).
pub fn new_desktop_fence() {
    set_areas_enabled(true);
    let cfg = default_cfg(Kind::Desktop(Vec::new())); // Position jetzt merken (Mauszeiger)
    let Some(name) = dialog::ask_name(tr!("Neuer Bereich", "New area"), tr!("Neuer Bereich", "New area")) else { return };
    add_and_report(FenceCfg { name, ..cfg });
}

/// Neuer Bereich, der einen Ordner anzeigt.
pub fn new_folder_fence() {
    set_areas_enabled(true);
    let cfg = default_cfg(Kind::Desktop(Vec::new()));
    let Some(owner) = with_app(|a| a.tray) else { return };
    let Some(folder) = pick_folder(owner) else { return };
    add_and_report(FenceCfg { kind: Kind::Folder(folder), ..cfg });
}

/// Bereich entfernen; seine Desktop-Symbole erscheinen wieder auf dem Desktop.
pub fn remove_fence(hwnd: HWND) {
    with_app(|a| {
        let Some(i) = a.fences.iter().position(|f| f.hwnd == hwnd) else { return };
        let items = a.fences[i].desktop_items().to_vec();
        a.fences.remove(i);
        a.save();
        for p in items {
            set_file_hidden(&a.desktop_dirs, &p, false);
        }
    });
}

/// Dateien wurden aus dem Explorer/vom Desktop auf einen Bereich gezogen.
pub fn drop_files(target: HWND, paths: Vec<String>) {
    let Some((owner, dirs, room)) = with_app(|a| (a.tray, a.desktop_dirs.clone(), a.room_in(target))) else { return };
    if !with_app(|a| a.fences.iter().any(|f| f.hwnd == target && f.is_desktop())).unwrap_or(false) {
        return;
    }
    let (mut ok, rejected): (Vec<String>, Vec<String>) =
        paths.into_iter().partition(|p| config::folder_allowed(p) && on_desktop(&dirs, p));
    if ok.is_empty() {
        if !rejected.is_empty() {
            shell::message(
                owner,
                tr!(
                    "In diesen Bereich können nur Symbole gezogen werden, die direkt auf dem Desktop liegen.\n\n\
                     Für Dateien aus anderen Ordnern gibt es Ordner-Bereiche (Rechtsklick auf die Titelleiste → „Neuer Ordner-Bereich“).",
                    "Only icons that are directly on the desktop can be dragged into this area.\n\n\
                     For files from other folders there are folder areas (right-click the title bar → “New folder area”)."
                ),
                MB_ICONINFORMATION | MB_OK,
            );
        }
        return;
    }
    if ok.len() > room {
        ok.truncate(room);
        shell::message(owner, &trf!("Ein Bereich fasst höchstens {} Symbole.", "An area holds at most {} icons.", config::MAX_DESKTOP_ITEMS), MB_ICONINFORMATION | MB_OK);
    }
    let (mut accepted, failed): (Vec<String>, Vec<String>) = ok.into_iter().partition(|p| set_file_hidden(&dirs, p, true));
    if !failed.is_empty()
        && shell::confirm(
            owner,
            &trf!(
                "{} Symbol(e) gehören allen Benutzern dieses PCs (öffentlicher Desktop) und können ohne \
                 Administratorrechte nicht vom Desktop ausgeblendet werden.\n\n\
                 Trotzdem in den Bereich aufnehmen? Sie bleiben dann zusätzlich auf dem Desktop sichtbar.",
                "{} icon(s) belong to all users of this PC (public desktop) and cannot be hidden from the desktop \
                 without administrator rights.\n\n\
                 Add them to the area anyway? They will then also stay visible on the desktop.",
                failed.len()
            ),
        )
    {
        accepted.extend(failed);
    }
    if !accepted.is_empty() {
        with_app(|a| a.assign(target, &accepted));
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum DragTarget {
    Fence(HWND),
    Desktop,
}

/// Wohin würde ein aus `source` gezogenes Symbol gerade fallen?
pub fn drag_target(source: HWND) -> Option<DragTarget> {
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let w = WindowFromPoint(pt);
        if w.is_null() {
            return None;
        }
        let root = GetAncestor(w, GA_ROOT);
        if root == source {
            return None;
        }
        if let Some(desk) = with_app(|a| a.fences.iter().find(|f| f.hwnd == root).map(|f| f.is_desktop())) {
            return match desk {
                Some(true) => Some(DragTarget::Fence(root)),
                Some(false) => None,
                None => is_desktop_class(root).then_some(DragTarget::Desktop),
            };
        }
        None
    }
}

/// Symbol in einen anderen Bereich verschieben oder zurück auf den Desktop legen.
pub fn move_item(source: HWND, path: &str, target: DragTarget) {
    with_app(|a| {
        match target {
            DragTarget::Desktop => {
                set_file_hidden(&a.desktop_dirs, path, false);
                if let Some(f) = a.fence_mut(source) {
                    if let Some(v) = f.desktop_items_mut() {
                        v.retain(|x| !x.eq_ignore_ascii_case(path));
                    }
                    f.rescan();
                }
                a.save();
            }
            DragTarget::Fence(t) if t != source && a.room_in(t) > 0 => a.assign(t, &[path.to_string()]),
            _ => {}
        }
    });
}

fn is_desktop_class(hwnd: HWND) -> bool {
    let mut cls = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, cls.as_mut_ptr(), cls.len() as i32) } as usize;
    let name = String::from_utf16_lossy(&cls[..n]);
    name == "Progman" || name == "WorkerW"
}

// ---------------------------------------------------------------- "Desktop anzeigen" (Win+D)

/// Ist das Fenster der Desktop (das Fenster mit den Desktop-Symbolen)?
fn is_desktop(hwnd: HWND) -> bool {
    is_desktop_class(hwnd)
        && !unsafe { FindWindowExW(hwnd, null_mut(), wide("SHELLDLL_DefView").as_ptr(), null()) }.is_null()
}

/// Liegt über dem Desktop noch ein normales, sichtbares Programmfenster?
/// Falls nicht (z. B. nach Win+D), dürfen die Bereiche nach oben – sie verdecken dann nichts.
fn desktop_unobstructed(desktop: HWND) -> bool {
    let me = unsafe { GetCurrentProcessId() };
    let mut w = unsafe { GetWindow(desktop, GW_HWNDPREV) };
    while !w.is_null() {
        unsafe {
            let ex = GetWindowLongW(w, GWL_EXSTYLE) as u32;
            let mut pid = 0;
            GetWindowThreadProcessId(w, &mut pid);
            let mut rc: RECT = zeroed();
            GetWindowRect(w, &mut rc);
            let relevant = IsWindowVisible(w) != 0
                && IsIconic(w) == 0
                && ex & (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) == 0
                && pid != me
                && rc.right > rc.left
                && rc.bottom > rc.top
                && !shell::is_cloaked(w);
            if relevant {
                return false;
            }
            w = GetWindow(w, GW_HWNDPREV);
        }
    }
    true
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
    let raise = !hwnd.is_null() && is_desktop(hwnd) && desktop_unobstructed(hwnd);
    with_app(|a| a.set_raised(raise));
}

// ---------------------------------------------------------------- Tray

fn create_tray_window(hinst: HINSTANCE) -> HWND {
    let class = wide(TRAY_CLASS);
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(tray_proc),
            hInstance: hinst,
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassExW(&wc);
        MSG_TASKBAR_CREATED.store(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()), Ordering::Relaxed);
        // Unsichtbares Fenster (kein Nachrichtenfenster, damit es "TaskbarCreated" empfängt)
        CreateWindowExW(WS_EX_TOOLWINDOW, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 0, 0, null_mut(), null_mut(), hinst, null())
    }
}

fn copy_into(dst: &mut [u16], s: &str) {
    for (d, c) in dst.iter_mut().zip(s.encode_utf16().chain(std::iter::repeat(0))) {
        *d = c;
    }
    if let Some(last) = dst.last_mut() {
        *last = 0;
    }
}

fn tray_data(tray: HWND) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = tray;
    nid.uID = 1;
    nid
}

/// Tray-Symbol anlegen. Klappt das nicht (z. B. Taskleiste beim Hochfahren
/// noch nicht bereit), wird es eine Minute lang alle 2 Sekunden erneut versucht.
fn tray_add(tray: HWND) {
    unsafe {
        let mut nid = tray_data(tray);
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = LoadImageW(
            GetModuleHandleW(null()),
            1 as _,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR,
        ) as HICON;
        if nid.hIcon.is_null() {
            nid.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
        }
        copy_into(&mut nid.szTip, APP_NAME);
        let mut ok = Shell_NotifyIconW(NIM_ADD, &nid) != 0;
        if !ok {
            ok = Shell_NotifyIconW(NIM_MODIFY, &nid) != 0; // existiert evtl. schon
        }
        if !ok {
            if TRAY_TRIES.fetch_add(1, Ordering::Relaxed) < 30 {
                SetTimer(tray, TIMER_TRAY_RETRY, 2000, None);
            }
            return;
        }
        KillTimer(tray, TIMER_TRAY_RETRY);
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        Shell_NotifyIconW(NIM_SETVERSION, &nid);

        // Begrüßung getrennt anzeigen: wenn sie scheitert, bleibt das Symbol trotzdem.
        if WELCOME_PENDING.swap(false, Ordering::Relaxed) {
            let mut info = tray_data(tray);
            info.uFlags = NIF_INFO;
            info.dwInfoFlags = NIIF_INFO;
            copy_into(&mut info.szInfoTitle, tr!("BitCubby läuft im Hintergrund", "BitCubby is running in the background"));
            copy_into(
                &mut info.szInfo,
                tr!(
                    "Klick auf dieses Symbol öffnet die Clip-Einstellungen. Im Spiel speichert Strg+F12 die letzten Sekunden als Clip.",
                    "Click this icon to open the clip settings. In a game, Ctrl+F12 saves the last seconds as a clip."
                ),
            );
            Shell_NotifyIconW(NIM_MODIFY, &info);
        }
    }
}

fn tray_delete(tray: HWND) {
    let nid = tray_data(tray);
    unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
}

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            match (lp & 0xffff) as u32 {
                WM_CONTEXTMENU => tray_menu(hwnd),
                NIN_SELECT | NIN_KEYSELECT => settings::open(settings::Page::Clips, None),
                _ => {}
            }
            0
        }
        WM_TIMER if wp == TIMER_CLIPS => {
            clips::ui::tick();
            0
        }
        WM_TIMER if wp == TIMER_TRAY_RETRY => {
            KillTimer(hwnd, TIMER_TRAY_RETRY);
            tray_add(hwnd);
            0
        }
        WM_SHOW_MENU => {
            tray_menu(hwnd);
            0
        }
        WM_NEW_AREA => {
            new_desktop_fence();
            0
        }
        WM_COPYDATA => {
            // Von einer zweiten Instanz: nur einen gültigen lokalen Pfad annehmen
            let cds = &*(lp as *const windows_sys::Win32::System::DataExchange::COPYDATASTRUCT);
            let n = cds.cbData as usize;
            if cds.dwData == clips::COPY_STATUS {
                // Vom Aufnahme-Prozess: nur vom eigenen Kind angenommen (prüft clips::ui)
                if !cds.lpData.is_null() && n > 0 && n <= clips::MAX_WIRE {
                    clips::ui::on_status(wp as HWND, std::slice::from_raw_parts(cds.lpData as *const u8, n));
                }
                return 1;
            }
            if cds.dwData == hardware::COPY_HEALTH {
                // Vom erhöhten Lesemodus: nur Zahlen, streng geprüft
                if !cds.lpData.is_null() && n > 0 && n <= hardware::MAX_WIRE {
                    hardware::on_health(std::slice::from_raw_parts(cds.lpData as *const u8, n));
                }
                return 1;
            }
            if cds.dwData != COPY_LOCKS || !n.is_multiple_of(2) || n == 0 || n > config::MAX_PATH_CHARS * 2 || cds.lpData.is_null() {
                return 0;
            }
            let w = std::slice::from_raw_parts(cds.lpData as *const u16, n / 2);
            let Ok(path) = String::from_utf16(trim_nul(w)) else { return 0 };
            if !config::folder_allowed(&path) {
                return 0;
            }
            PENDING_LOCKS.with(|c| *c.borrow_mut() = Some((cds.dwData, path)));
            PostMessageW(hwnd, WM_OPEN_LOCKS, 0, 0);
            1
        }
        WM_CLIPS_ASK => {
            clips::ui::ask_once(hwnd);
            0
        }
        WM_OPEN_LOCKS => {
            if let Some((_, p)) = PENDING_LOCKS.with(|c| c.borrow_mut().take()) {
                settings::open_locks(Some(p));
            }
            0
        }
        bg::WM_BG => {
            bg::drain();
            0
        }
        WM_HOTKEY => {
            keys::on_hotkey(wp);
            0
        }
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            if wp != 0 {
                with_app(|a| a.save()); // Abmelden/Herunterfahren: speichern, Symbole bleiben einsortiert
            }
            0
        }
        WM_DISPLAYCHANGE => {
            wallpaper::reload();
            with_app(|a| a.on_display_change());
            settings::refresh();
            0
        }
        WM_SETTINGCHANGE => {
            if wp == SPI_SETDESKWALLPAPER as usize {
                // neues Hintergrundbild: Glas-Effekt neu berechnen
                wallpaper::reload();
                icons::clear();
                with_app(|a| a.rerender_all());
                settings::refresh();
            } else if wp == SPI_SETWORKAREA as usize {
                with_app(|a| a.on_display_change());
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ if msg != 0 && msg == MSG_TASKBAR_CREATED.load(Ordering::Relaxed) => {
            // Explorer wurde neu gestartet: Tray-Symbol wiederherstellen
            TRAY_TRIES.store(0, Ordering::Relaxed);
            tray_add(hwnd);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Extras im Tray-Menü: (Seite, Deutsch, Englisch)
const TOOL_PAGES: [(settings::Page, &str, &str); 5] = [
    (settings::Page::Display, "Monitor-Helligkeit und Ton …", "Monitor brightness and sound …"),
    (settings::Page::Locks, "Wer sperrt eine Datei? …", "Who is locking a file? …"),
    (settings::Page::Disk, "Speicherplatz …", "Disk usage …"),
    (settings::Page::Startup, "Autostart …", "Startup apps …"),
    (settings::Page::Hardware, "Hardware auslesen …", "Hardware overview …"),
];

fn tray_menu(hwnd: HWND) {
    let hidden = with_app(|a| a.hidden).unwrap_or(false);
    let menu = Menu::new();
    menu.flags(8, tr!("Einstellungen …", "Settings …"), MF_STRING | MF_DEFAULT);
    menu.sep();
    // Spiel-Clips zuerst
    match clips::ui::running() {
        Some(k) => {
            let save = tr!("Clip speichern", "Save clip");
            let t = if k == 0 { save.to_string() } else { format!("{save}\t{}", keys::label(k)) };
            menu.item(7, &t);
        }
        None if !clips::ui::enabled() => menu.item(9, tr!("Spiel-Clips einschalten", "Turn on game clips")),
        None => {}
    }
    menu.item(11, tr!("Meine Clips …", "My clips …"));
    menu.item(10, tr!("Clip-Ordner öffnen", "Open clips folder"));
    menu.sep();
    let areas = shell::Menu::new();
    let on = areas_enabled();
    areas.flags(12, tr!("Desktop-Bereiche verwenden", "Use desktop areas"), MF_STRING | if on { MF_CHECKED } else { 0 });
    areas.sep();
    areas.item(1, tr!("Neuer Bereich …", "New area …"));
    areas.item(6, tr!("Neuer Ordner-Bereich …", "New folder area …"));
    if on {
        areas.item(2, if hidden { tr!("Bereiche einblenden", "Show areas") } else { tr!("Bereiche ausblenden", "Hide areas") });
    }
    menu.sub(tr!("Desktop-Bereiche", "Desktop areas"), areas, true);
    let audio = shell::Menu::new();
    let devices = display::audio_devices();
    for (i, (name, default)) in devices.iter().enumerate() {
        audio.flags(100 + i, name, MF_STRING | if *default { MF_CHECKED } else { 0 });
    }
    menu.sub(tr!("Audio-Ausgabe", "Audio output"), audio, !devices.is_empty());
    let tools = shell::Menu::new();
    for (i, (_, de, en)) in TOOL_PAGES.iter().enumerate() {
        tools.item(300 + i, tr!(de, en));
    }
    menu.sub("Extras", tools, true);
    menu.sep();
    menu.item(4, tr!("Über BitCubby", "About BitCubby"));
    menu.item(5, tr!("Beenden", "Quit"));
    match menu.show(hwnd) {
        8 => settings::open(settings::Page::Clips, None),
        9 if !clips::ui::enabled() => {
            clips::ui::act(hwnd, tools::T::ClipOn);
            settings::open(settings::Page::Clips, None);
        }
        10 => clips::ui::act(hwnd, tools::T::ClipFolderOpen),
        11 => settings::open(settings::Page::Library, None),
        12 => set_areas_enabled(!areas_enabled()),
        1 => new_desktop_fence(),
        6 => new_folder_fence(),
        2 => {
            with_app(|a| a.set_hidden(!hidden));
        }
        4 => settings::open(settings::Page::About, None),
        7 => clips::ui::save_now(),
        n @ 100..=199 => display::set_audio(n - 100),
        n @ 300..=399 => {
            if let Some((pg, _, _)) = TOOL_PAGES.get(n - 300) {
                settings::open(*pg, None);
            }
        }
        5 => quit(),
        _ => {}
    }
}
