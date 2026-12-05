//! Hintergrund-Aufgaben: Arbeit in einem eigenen Thread, Ergebnis zurück im UI-Thread.
//!
//! Der Thread liefert eine Abschluss-Funktion; diese läuft im UI-Thread (über eine
//! Nachricht an das Tray-Fenster) und darf dort die Zustände der Werkzeuge ändern.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub type Done = Box<dyn FnOnce() + Send>;

pub const WM_BG: u32 = WM_APP + 9;
static TRAY: AtomicUsize = AtomicUsize::new(0);
static INBOX: Mutex<Vec<Done>> = Mutex::new(Vec::new());

pub fn init(tray: HWND) {
    TRAY.store(tray as usize, Ordering::Relaxed);
}

/// `work` läuft im Hintergrund und liefert, was danach im UI-Thread geschehen soll.
pub fn run(work: impl FnOnce() -> Done + Send + 'static) {
    std::thread::spawn(move || {
        let done = work();
        post(done);
    });
}

/// Abschluss-Funktion in den UI-Thread schicken (auch aus laufenden Hintergrund-Threads).
pub fn post(done: Done) {
    if let Ok(mut q) = INBOX.lock() {
        q.push(done);
    }
    unsafe { PostMessageW(TRAY.load(Ordering::Relaxed) as HWND, WM_BG, 0, 0) };
}

/// Im UI-Thread aufrufen (bei WM_BG).
pub fn drain() {
    let items: Vec<Done> = INBOX.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default();
    for f in items {
        f();
    }
    crate::settings::invalidate();
}
