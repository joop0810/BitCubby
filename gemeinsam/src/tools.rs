//! Verteiler für die Werkzeug-Seiten im Einstellungsfenster.
//! Jedes Werkzeug hat sein eigenes Modul mit Zustand, Seite und Aktionen.

use windows_sys::Win32::Foundation::HWND;

use crate::settings::{Page, P};

/// Aktionen der Werkzeug-Seiten (Klickflächen).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum T {
    // Monitor & Ton
    Bright(usize),
    BrightRefresh,
    Audio(usize),
    AudioCycle(usize),
    KeyEdit,
    KeyReset,
    // Speicherplatz
    DiskDrive(usize),
    DiskPick,
    DiskOpen(u32),
    DiskCollapse,
    DiskShow(u32),
    DiskFile(usize),
    // Autostart
    BootToggle(usize),
    BootShow(usize),
    BootRefresh,
    // Hardware
    HwRefresh,
    HwCopy,
    HwSave,
    HwSecret,
    HwAdmin,
    // Spiel-Clips
    ClipOn,
    ClipSave,
    ClipKeyEdit,
    ClipKeyReset,
    ClipLen(usize),
    ClipRes(usize),
    ClipFps(u32),
    ClipQual(u8),
    ClipGame,
    ClipMic,
    ClipMicDev,
    ClipOverlay,
    ClipSub,
    ClipExpert,
    ClipRepair,
    ClipCorner(u8),
    ClipSound(u8),
    ClipPreview,
    ClipFolderPick,
    ClipFolderOpen,
    ClipFolderReset,
    ClipPlay(usize),
    ClipShow(usize),
    ClipCut(usize),
    ClipMore,
    ClipFilter(usize),
    ClipCutMode(u8),
    ClipCutFolder,
    ClipCutFolderReset,
    ClipLog,
    // Schnitt-Editor (eigener Prozess)
    EdPlay,
    EdSetStart,
    EdSetEnd,
    EdMode(u8),
    EdFolder,
    EdFolderReset,
    EdSave,
    EdCancel,
    EdShow,
    // Updates (Seite „Über“)
    UpdCheck,
    UpdInstall,
    UpdAuto,
    UpdTest,
}

pub fn is_slider(t: T) -> bool {
    matches!(t, T::Bright(_))
}

pub fn slider(t: T, frac: f32, done: bool) {
    if let T::Bright(i) = t {
        crate::display::set_brightness(i, frac, done);
    }
}

/// Seite wurde aufgerufen: ggf. Daten im Hintergrund einlesen.
pub fn opened(page: Page) {
    crate::keys::cancel();
    match page {
        Page::Display => crate::display::refresh(),
        Page::Disk => crate::diskuse::opened(),
        Page::Startup => crate::boot::opened(),
        Page::Hardware => crate::hardware::opened(),
        Page::Clips | Page::Library => crate::clips::ui::opened(),
        _ => {}
    }
}

/// Läuft gerade eine Hintergrund-Aufgabe (Fortschritt neu zeichnen)?
pub fn busy() -> bool {
    crate::diskuse::busy() || crate::update::busy() || crate::hardware::busy()
}

pub fn page(page: Page, p: &mut P, scroll: i32) -> i32 {
    match page {
        Page::Display => crate::display::page(p, scroll),
        Page::Disk => crate::diskuse::page(p, scroll),
        Page::Startup => crate::boot::page(p, scroll),
        Page::Hardware => crate::hardware::page(p, scroll),
        Page::Clips => crate::clips::ui::page(p, scroll),
        Page::Library => crate::clips::ui::library(p, scroll),
        _ => 0,
    }
}

pub fn act(hwnd: HWND, t: T) {
    match t {
        T::KeyEdit | T::KeyReset | T::ClipKeyEdit | T::ClipKeyReset => crate::keys::act(hwnd, t),
        T::Bright(_) | T::BrightRefresh | T::Audio(_) | T::AudioCycle(_) => crate::display::act(hwnd, t),
        T::DiskDrive(_) | T::DiskPick | T::DiskOpen(_) | T::DiskCollapse | T::DiskShow(_) | T::DiskFile(_) => crate::diskuse::act(hwnd, t),
        T::BootToggle(_) | T::BootShow(_) | T::BootRefresh => crate::boot::act(hwnd, t),
        T::HwRefresh | T::HwCopy | T::HwSave | T::HwSecret | T::HwAdmin => crate::hardware::act(hwnd, t),
        T::UpdCheck | T::UpdInstall | T::UpdAuto | T::UpdTest => crate::update::act(hwnd, t),
        T::ClipOn
        | T::ClipSave
        | T::ClipLen(_)
        | T::ClipRes(_)
        | T::ClipFps(_)
        | T::ClipQual(_)
        | T::ClipGame
        | T::ClipMic
        | T::ClipMicDev
        | T::ClipOverlay
        | T::ClipSub
        | T::ClipExpert
        | T::ClipRepair
        | T::ClipCorner(_)
        | T::ClipSound(_)
        | T::ClipPreview
        | T::ClipFolderPick
        | T::ClipFolderOpen
        | T::ClipFolderReset
        | T::ClipPlay(_)
        | T::ClipShow(_)
        | T::ClipCut(_)
        | T::ClipMore
        | T::ClipFilter(_)
        | T::ClipCutMode(_)
        | T::ClipCutFolder
        | T::ClipCutFolderReset
        | T::ClipLog => crate::clips::ui::act(hwnd, t),
        // nur im Editor-Fenster
        T::EdPlay | T::EdSetStart | T::EdSetEnd | T::EdMode(_) | T::EdFolder | T::EdFolderReset | T::EdSave | T::EdCancel | T::EdShow => {}
    }
}

// ---------------------------------------------------------------- kleine Hilfen

/// Größe lesbar: „1,4 GB“
pub fn fmt_size(b: u64) -> String {
    const U: [&str; 5] = ["Byte", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} Byte")
    } else if v >= 100.0 {
        format!("{v:.0} {}", U[i])
    } else {
        format!("{v:.1} {}", U[i]).replace('.', ",")
    }
}

/// Zustand eines Werkzeugs im UI-Thread.
#[macro_export]
macro_rules! tool_state {
    ($ty:ty) => {
        thread_local! {
            static ST: std::cell::RefCell<$ty> = std::cell::RefCell::new(<$ty>::default());
        }
        #[allow(dead_code)]
        fn with<R>(f: impl FnOnce(&mut $ty) -> R) -> Option<R> {
            ST.with(|c| c.try_borrow_mut().ok().map(|mut g| f(&mut g)))
        }
    };
}
