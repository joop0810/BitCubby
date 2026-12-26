//! Kurze Einblendung unten am Bildschirm (z. B. „Audio: Kopfhörer“). Nimmt keinen Fokus.

use std::cell::Cell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::gfx::{Canvas, Rgba};
use crate::text::{self, Spec, Weight};
use crate::util::wide;

const CLASS: &str = "Bitwedel.BitCubby.Toast";

thread_local! {
    static HWND_: Cell<HWND> = const { Cell::new(null_mut()) };
    static CANVAS: std::cell::RefCell<Option<Canvas>> = const { std::cell::RefCell::new(None) };
}

pub fn show(msg: &str) {
    unsafe {
        let old = HWND_.with(|h| h.get());
        if !old.is_null() {
            DestroyWindow(old);
        }
        let hinst = GetModuleHandleW(null());
        let class = wide(CLASS);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc_),
            hInstance: hinst,
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassExW(&wc);
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        windows_sys::Win32::UI::HiDpi::GetDpiForMonitor(mon, 0, &mut dx, &mut dy);
        let s = dx.max(96) as f32 / 96.0;
        let Some(m) = text::render_str(msg, Spec::line((14.0 * s) as i32, Weight::Semi, (600.0 * s) as i32)) else { return };
        let (padx, h) = ((22.0 * s) as i32, (46.0 * s) as i32);
        let w = m.w + 2 * padx;
        let mut c = Canvas::new(w, h);
        c.clear(Rgba::hex(0x232328, 255));
        c.draw_mask(&m, padx, (h - m.h) / 2, Rgba::hex(0xF1EFEA, 255));
        CANVAS.with(|cv| *cv.borrow_mut() = Some(c));
        let wa = mi.rcWork;
        let x = wa.left + ((wa.right - wa.left) - w) / 2;
        let y = wa.bottom - h - (60.0 * s) as i32;
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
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
        crate::shell::dwm_set(hwnd, crate::shell::DWMWA_WINDOW_CORNER_PREFERENCE, 2);
        HWND_.with(|hh| hh.set(hwnd));
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(hwnd, 1, 1600, None);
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
        WM_TIMER => {
            DestroyWindow(hwnd);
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
