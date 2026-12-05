//! Einblendung im Spiel: kleines Kärtchen in einer Ecke des Spiel-Monitors
//! („Clip wird gespeichert …“ → „✓ Clip gespeichert · 1:00 · Spiel“).
//!
//! * Nimmt keinen Fokus, lässt Klicks durch, erscheint nicht in der Taskleiste.
//! * Wird per `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` aus jeder Bildschirmaufnahme
//!   ausgenommen – also auch aus den eigenen Clips. Kann Windows das nicht (vor Windows 10 2004),
//!   wird gar nichts eingeblendet (dann bleibt nur der Ton).
//! * Kein Hook, nichts wird ins Spiel geladen.

use std::cell::{Cell, RefCell};
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::gfx::{Canvas, RectF, Rgba};
use crate::text::{self, Spec, Weight};
use crate::util::wide;

const CLASS: &str = "Bitwedel.BitCubby.ClipNotice";
const TIMER_HIDE: usize = 1;
const TIMER_FADE: usize = 2;
const ALPHA: u8 = 242;

pub enum Notice {
    /// gerade beim Speichern (Länge in Sekunden)
    Saving(u32),
    /// gespeichert (Länge, Spiel)
    Saved(u32, String),
    Error(String),
}

thread_local! {
    static HWND_: Cell<HWND> = const { Cell::new(null_mut()) };
    static CANVAS: RefCell<Option<Canvas>> = const { RefCell::new(None) };
    static ALPHA_NOW: Cell<u8> = const { Cell::new(ALPHA) };
}

/// „1:00“, „0:45“, „2:30“
pub fn duration(secs: u32) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Monitor zum Fenster (z. B. dem Spiel); ohne Fenster der des Vordergrundfensters
pub fn monitor_of(hwnd: isize) -> isize {
    unsafe {
        let h = if hwnd != 0 { hwnd as HWND } else { GetForegroundWindow() };
        MonitorFromWindow(h, MONITOR_DEFAULTTOPRIMARY) as isize
    }
}

/// Einblenden. `corner`: 0 = oben rechts, 1 = oben links, 2 = unten rechts, 3 = unten links.
pub fn show(monitor: isize, corner: u8, n: Notice) {
    hide();
    let (title, sub, icon, glyph, keep) = match &n {
        Notice::Saving(s) => (tr!("Clip wird gespeichert …", "Saving clip …").to_string(), duration(*s), Rgba::hex(0xC4B08A, 255), "…", 12_000),
        Notice::Saved(s, g) => {
            let sub = if g.is_empty() { duration(*s) } else { format!("{} · {g}", duration(*s)) };
            (tr!("Clip gespeichert", "Clip saved").to_string(), sub, Rgba::hex(0x3BA55C, 255), "✓", 2_600)
        }
        Notice::Error(e) => (tr!("Kein Clip gespeichert", "No clip saved").to_string(), e.clone(), Rgba::hex(0xE5484D, 255), "!", 4_000),
    };
    unsafe {
        let mon = monitor as HMONITOR;
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        windows_sys::Win32::UI::HiDpi::GetDpiForMonitor(mon, 0, &mut dx, &mut dy);
        let s = dx.max(96) as f32 / 96.0;
        let px = |v: f32| (v * s) as i32;

        let t = text::render_str(&title, Spec::line(px(14.0), Weight::Semi, px(420.0)));
        let st = text::render_str(&sub, Spec::line(px(12.0), Weight::Normal, px(420.0)));
        let tw = t.as_ref().map_or(0, |m| m.w).max(st.as_ref().map_or(0, |m| m.w));
        let (w, h) = ((px(62.0) + tw + px(22.0)).max(px(250.0)), px(62.0));
        let mut c = Canvas::new(w, h);
        c.clear(Rgba::hex(0x1C1C21, 255));
        c.stroke_rrect(RectF { x: 0.5, y: 0.5, w: w as f32 - 1.0, h: h as f32 - 1.0 }, 10.0 * s, s, Rgba::new(255, 255, 255, 28));
        let (cx, cy) = (31.0 * s, h as f32 / 2.0);
        c.fill_circle(cx, cy, 15.0 * s, icon);
        if let Some(g) = text::render_str(glyph, Spec::line(px(15.0), Weight::Semi, px(30.0))) {
            c.draw_mask(&g, cx as i32 - g.w / 2, cy as i32 - g.h / 2, Rgba::hex(0x111114, 255));
        }
        if let Some(m) = &t {
            c.draw_mask(m, px(58.0), px(12.0), Rgba::hex(0xF1EFEA, 255));
        }
        if let Some(m) = &st {
            c.draw_mask(m, px(58.0), px(33.0), Rgba::hex(0xA9A7A1, 255));
        }
        CANVAS.with(|cv| *cv.borrow_mut() = Some(c));

        // Ecke des ganzen Monitors (Spiele im Vollbild verdecken die Taskleiste)
        let r = mi.rcMonitor;
        let m = px(24.0);
        let x = if corner % 2 == 1 { r.left + m } else { r.right - w - m };
        let y = if corner >= 2 { r.bottom - h - m - px(40.0) } else { r.top + m };

        let hinst = GetModuleHandleW(null());
        let class = wide(CLASS);
        let wc = WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(proc_), hInstance: hinst, lpszClassName: class.as_ptr(), ..zeroed() };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED,
            class.as_ptr(),
            null(),
            WS_POPUP,
            x,
            y,
            w,
            h,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            return;
        }
        // Nicht in Aufnahmen (auch nicht in den eigenen Clips) – sonst lieber gar nicht zeigen
        if SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) == 0 {
            DestroyWindow(hwnd);
            return;
        }
        SetLayeredWindowAttributes(hwnd, 0, ALPHA, LWA_ALPHA);
        ALPHA_NOW.with(|a| a.set(ALPHA));
        crate::shell::dwm_set(hwnd, crate::shell::DWMWA_WINDOW_CORNER_PREFERENCE, 2);
        HWND_.with(|hh| hh.set(hwnd));
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(hwnd, TIMER_HIDE, keep, None);
    }
}

pub fn hide() {
    let old = HWND_.with(|h| h.replace(null_mut()));
    if !old.is_null() {
        unsafe { DestroyWindow(old) };
    }
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            CANVAS.with(|cv| {
                if let Some(c) = cv.borrow().as_ref() {
                    let mut bmi: BITMAPINFO = zeroed();
                    bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                    bmi.bmiHeader.biWidth = c.w;
                    bmi.bmiHeader.biHeight = -c.h;
                    bmi.bmiHeader.biPlanes = 1;
                    bmi.bmiHeader.biBitCount = 32;
                    SetDIBitsToDevice(dc, 0, 0, c.w as u32, c.h as u32, 0, 0, 0, c.h as u32, c.px.as_ptr().cast(), &bmi, DIB_RGB_COLORS);
                }
            });
            EndPaint(hwnd, &ps);
            0
        }
        WM_ERASEBKGND => 1,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_TIMER if wp == TIMER_HIDE => {
            KillTimer(hwnd, TIMER_HIDE);
            SetTimer(hwnd, TIMER_FADE, 25, None);
            0
        }
        WM_TIMER if wp == TIMER_FADE => {
            let a = ALPHA_NOW.with(|a| {
                let v = a.get().saturating_sub(24);
                a.set(v);
                v
            });
            if a == 0 {
                DestroyWindow(hwnd);
            } else {
                SetLayeredWindowAttributes(hwnd, 0, a, LWA_ALPHA);
            }
            0
        }
        WM_DESTROY => {
            HWND_.with(|h| {
                if h.get() == hwnd {
                    h.set(null_mut());
                }
            });
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn durations() {
        assert_eq!(super::duration(60), "1:00");
        assert_eq!(super::duration(45), "0:45");
        assert_eq!(super::duration(150), "2:30");
    }
}
