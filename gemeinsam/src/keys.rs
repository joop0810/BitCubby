//! Globale Tastenkürzel: „Audio-Ausgang wechseln“ (Monitor & Ton) und „Clip speichern“ (Spiel-Clips).
//! Registriert über `RegisterHotKey`: kein Tastatur-Hook, BitCubby sieht keine anderen Tastendrücke.
//! Das Clip-Kürzel registriert der Aufnahme-Prozess selbst; hier wird es nur aufgenommen.

use std::cell::{Cell, RefCell};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyNameTextW, GetKeyState, MapVirtualKeyW, RegisterHotKey, UnregisterHotKey, MAPVK_VK_TO_VSC, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
    MOD_WIN, VK_BACK, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::Foundation::HWND;

use crate::settings::{Act, P, C_FG, C_MUTED, C_WARN};
use crate::text::Weight;
use crate::tools::T;
use crate::with_app;

/// Standard: Win+Alt+A. Gespeichert als (Modifizierer << 16) | virtueller Tastencode; 0 = kein Kürzel.
pub const DEFAULT: u32 = pack(MOD_WIN | MOD_ALT, 0x41);
const NONE: u8 = 0;
const AUDIO: u8 = 1;
const CLIP: u8 = 2;
const ID: i32 = 3;

const fn pack(mods: u32, vk: u32) -> u32 {
    (mods << 16) | vk
}

fn mods(k: u32) -> u32 {
    k >> 16
}

fn vk(k: u32) -> u32 {
    k & 0xFFFF
}

fn is_modifier(vk: u32) -> bool {
    matches!(vk as u16, VK_SHIFT | VK_CONTROL | VK_MENU | VK_LWIN | VK_RWIN) || (0xA0..=0xA5).contains(&vk)
}

/// Gültig: 0 (aus) oder Strg/Alt/Win (+ optional Shift) mit einer normalen Taste.
pub fn valid(k: u32) -> bool {
    if k == 0 {
        return true;
    }
    let m = mods(k);
    let v = vk(k);
    m & !(MOD_ALT | MOD_CONTROL | MOD_SHIFT | MOD_WIN) == 0 && m & (MOD_ALT | MOD_CONTROL | MOD_WIN) != 0 && (0x08..=0xFE).contains(&v) && !is_modifier(v)
}

/// Lesbarer Name, z. B. „Strg+Alt+A“.
pub fn label(k: u32) -> String {
    if k == 0 {
        return "–".into();
    }
    let m = mods(k);
    let mut s = String::new();
    for (bit, name) in [(MOD_CONTROL, tr!("Strg", "Ctrl")), (MOD_ALT, "Alt"), (MOD_SHIFT, "Shift"), (MOD_WIN, "Win")] {
        if m & bit != 0 {
            s.push_str(name);
            s.push('+');
        }
    }
    s.push_str(&key_name(vk(k)));
    s
}

fn key_name(v: u32) -> String {
    match v {
        0x30..=0x39 | 0x41..=0x5A => char::from(v as u8).to_string(),
        0x70..=0x87 => format!("F{}", v - 0x6F),
        0x60..=0x69 => format!("Num {}", v - 0x60),
        0x20 => tr!("Leertaste", "Space").into(),
        0x0D => "Enter".into(),
        0x09 => "Tab".into(),
        0x25 => "←".into(),
        0x26 => "↑".into(),
        0x27 => "→".into(),
        0x28 => "↓".into(),
        0x21 => tr!("Bild↑", "PgUp").into(),
        0x22 => tr!("Bild↓", "PgDn").into(),
        0x23 => tr!("Ende", "End").into(),
        0x24 => tr!("Pos1", "Home").into(),
        0x2D => tr!("Einfg", "Ins").into(),
        0x2E => tr!("Entf", "Del").into(),
        0x08 => tr!("Rücktaste", "Backspace").into(),
        _ => unsafe {
            // Name laut Tastaturlayout (z. B. „Ü“, „#“)
            let sc = MapVirtualKeyW(v, MAPVK_VK_TO_VSC);
            let mut buf = [0u16; 32];
            let n = if sc != 0 { GetKeyNameTextW((sc << 16) as i32, buf.as_mut_ptr(), buf.len() as i32) } else { 0 };
            if n > 0 {
                String::from_utf16_lossy(&buf[..n as usize])
            } else {
                trf!("Taste {v:#04X}", "Key {v:#04X}")
            }
        },
    }
}

thread_local! {
    static FAILED: Cell<bool> = const { Cell::new(false) };
    /// Welches Kürzel wird gerade neu aufgenommen? (NONE, AUDIO, CLIP)
    static CAPTURE: Cell<u8> = const { Cell::new(NONE) };
    /// Hinweis unter der Zeile (für welches Kürzel, Text)
    static HINT: RefCell<Option<(u8, String)>> = const { RefCell::new(None) };
}

fn current() -> Option<(HWND, u32)> {
    with_app(|a| (a.tray, a.settings.behavior.key_audio))
}

/// Kürzel gemäß Einstellung (de)registrieren. Während der Aufnahme ist es aus,
/// damit der Tastendruck im Einstellungsfenster ankommt.
pub fn apply() {
    let Some((tray, k)) = current() else { return };
    let capturing = CAPTURE.with(|c| c.get()) == AUDIO;
    unsafe {
        // ältere Versionen nutzten auch die Kennungen 1 und 2
        for id in 1..=ID {
            UnregisterHotKey(tray, id);
        }
        let failed = !capturing && k != 0 && valid(k) && RegisterHotKey(tray, ID, mods(k) | MOD_NOREPEAT, vk(k)) == 0;
        FAILED.with(|f| f.set(failed));
    }
}

/// WM_HOTKEY
pub fn on_hotkey(id: usize) {
    if id == ID as usize {
        crate::display::next_audio();
    }
}

// ---------------------------------------------------------------- Aufnahme

pub fn capturing() -> bool {
    CAPTURE.with(|c| c.get()) != NONE
}

fn target() -> u8 {
    CAPTURE.with(|c| c.get())
}

/// Aufnahme starten/beenden und das betroffene Kürzel solange frei geben
fn set_capture(t: u8) {
    let old = CAPTURE.with(|c| c.replace(t));
    if old == CLIP || t == CLIP {
        crate::clips::ui::pause_key(t == CLIP);
    }
    apply();
}

/// Aufnahme abbrechen (Seitenwechsel, Fenster geschlossen, Esc).
pub fn cancel() {
    if capturing() {
        set_capture(NONE);
        crate::settings::invalidate();
    }
}

fn store(t: u8, k: u32) {
    if t == CLIP {
        crate::clips::ui::set_key(k);
        return;
    }
    with_app(|a| {
        let mut b = a.settings.behavior;
        b.key_audio = k;
        a.set_behavior(b);
    });
}

fn set_hint(h: Option<(u8, String)>) {
    HINT.with(|x| *x.borrow_mut() = h);
}

/// Das Audio-Kürzel gehört BitTools, einem anderen Prozess: aus dessen Datei lesen
fn audio_kuerzel() -> Option<u32> {
    let p = crate::config::path()?.with_file_name("tools.cfg");
    Some(crate::config::load(&p)?.0.behavior.key_audio)
}

/// Belegt das andere eigene Kürzel schon diese Kombination?
fn clash(t: u8, k: u32) -> bool {
    k != 0 && if t == CLIP { audio_kuerzel() == Some(k) } else { crate::clips::ui::key() == k }
}

/// Tastendruck im Einstellungsfenster während der Aufnahme. Liefert true = verarbeitet.
pub fn on_key(v: u32) -> bool {
    if !capturing() {
        return false;
    }
    if is_modifier(v) {
        return true; // auf die eigentliche Taste warten
    }
    let down = |k: u16| unsafe { GetKeyState(k as i32) } < 0;
    let mut m = 0;
    if down(VK_CONTROL) {
        m |= MOD_CONTROL;
    }
    if down(VK_MENU) {
        m |= MOD_ALT;
    }
    if down(VK_SHIFT) {
        m |= MOD_SHIFT;
    }
    if down(VK_LWIN) || down(VK_RWIN) {
        m |= MOD_WIN;
    }
    let t = target();
    if m == 0 && v == VK_ESCAPE as u32 {
        set_hint(None);
        cancel();
        return true;
    }
    let k = if m == 0 && (v == VK_BACK as u32 || v == VK_DELETE as u32) { 0 } else { pack(m, v) };
    if !valid(k) {
        set_hint(Some((t, tr!("Bitte zusammen mit Strg, Alt oder Win drücken.", "Please press together with Ctrl, Alt or Win.").into())));
        crate::settings::invalidate();
        return true;
    }
    if clash(t, k) {
        set_hint(Some((t, trf!("{} ist schon für das andere Kürzel vergeben.", "{} is already used by the other hotkey.", label(k)))));
        crate::settings::invalidate();
        return true;
    }
    store(t, k);
    set_capture(NONE);
    let taken = t == AUDIO && FAILED.with(|f| f.get());
    set_hint(taken.then(|| (t, trf!("{} ist schon von Windows oder einem anderen Programm belegt – bitte ein anderes wählen.", "{} is already used by Windows or another program – please choose another one.", label(k)))));
    crate::settings::invalidate();
    true
}

pub fn act(_hwnd: HWND, t: T) {
    match t {
        T::KeyEdit | T::ClipKeyEdit => {
            let want = if t == T::KeyEdit { AUDIO } else { CLIP };
            set_hint(None);
            set_capture(if target() == want { NONE } else { want });
        }
        T::KeyReset | T::ClipKeyReset => {
            let (which, def) = if t == T::KeyReset { (AUDIO, DEFAULT) } else { (CLIP, crate::clips::config::DEFAULT_KEY) };
            set_capture(NONE);
            set_hint(None);
            if clash(which, def) {
                set_hint(Some((which, trf!("{} ist schon für das andere Kürzel vergeben.", "{} is already used by the other hotkey.", label(def)))));
            } else {
                store(which, def);
                apply();
            }
        }
        _ => {}
    }
    crate::settings::invalidate();
}

/// Zeile „Tastenkürzel“ auf der Seite „Monitor & Ton“. Liefert die verbrauchte Höhe.
pub fn audio_row(p: &mut P, x: f32, y: f32, w: f32) -> f32 {
    let k = current().map_or(DEFAULT, |c| c.1);
    let taken = FAILED.with(|f| f.get());
    row(p, x, y, w, AUDIO, tr!("Tastenkürzel: zum nächsten Gerät", "Hotkey: next device"), k, DEFAULT, taken)
}

/// Zeile „Tastenkürzel“ auf der Seite „Spiel-Clips“. Liefert die verbrauchte Höhe.
pub fn clip_row(p: &mut P, x: f32, y: f32, w: f32) -> f32 {
    let k = crate::clips::ui::key();
    let taken = crate::clips::ui::key_taken();
    row(p, x, y, w, CLIP, tr!("Tastenkürzel: Clip speichern", "Hotkey: save clip"), k, crate::clips::config::DEFAULT_KEY, taken)
}

#[allow(clippy::too_many_arguments)]
fn row(p: &mut P, x: f32, y: f32, w: f32, which: u8, title: &str, k: u32, default: u32, taken: bool) -> f32 {
    let cap = target() == which;
    let (edit, reset) = if which == CLIP { (T::ClipKeyEdit, T::ClipKeyReset) } else { (T::KeyEdit, T::KeyReset) };
    p.card(x, y, w, 62.0);
    p.text_c(title, x + 18.0, y + 23.0, 13.5, Weight::Normal, C_FG, w - 300.0);
    let sub = if cap { tr!("Jetzt Tasten drücken · Esc = abbrechen · Entf = kein Kürzel", "Press keys now · Esc = cancel · Del = no hotkey") } else { tr!("Klicken und eine eigene Kombination mit Strg, Alt oder Win drücken", "Click and press your own combination with Ctrl, Alt or Win") };
    p.text_c(sub, x + 18.0, y + 42.0, 11.5, Weight::Normal, C_MUTED, w - 300.0);
    let txt = if cap {
        tr!("Tasten drücken …", "Press keys …").to_string()
    } else if k == 0 {
        tr!("Kein Kürzel  ✎", "No hotkey  ✎").to_string()
    } else {
        format!("{}  ✎", label(k))
    };
    let bw = p.text_w(&txt, 12.5, Weight::Semi) + 28.0;
    p.button(x + w - 18.0 - bw, y + 15.0, &txt, if cap { 1 } else { 0 }, Act::Tool(edit));
    if k != default && !cap {
        let rw = p.text_w(tr!("Standard", "Default"), 12.5, Weight::Semi) + 28.0;
        p.button(x + w - 26.0 - bw - rw, y + 15.0, tr!("Standard", "Default"), 0, Act::Tool(reset));
    }
    let mut h = 70.0;
    let hint = HINT
        .with(|h| h.borrow().clone())
        .filter(|(t, _)| *t == which)
        .map(|(_, s)| s)
        .or_else(|| (taken && !cap && k != 0).then(|| trf!("{} ist von einem anderen Programm belegt.", "{} is used by another program.", label(k))));
    if let Some(t) = hint {
        p.text_c(&t, x, y + h + 6.0, 11.5, Weight::Normal, C_WARN, w);
        h += 22.0;
    }
    h
}
