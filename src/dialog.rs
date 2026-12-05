//! Kleines Eingabefenster für Bereichsnamen.

use std::cell::Cell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::config::{clean_name, MAX_NAME_CHARS};
use crate::util::{trim_nul, wide};

const CLASS: &str = "Bitwedel.BitCubby.NameDialog";
const ID_OK: usize = 1;
const ID_CANCEL: usize = 2;
const EM_SETLIMITTEXT: u32 = 0x00C5;
const EM_SETSEL: u32 = 0x00B1;

thread_local! {
    /// 0 = offen, 1 = OK, 2 = Abbrechen
    static RESULT: Cell<u8> = const { Cell::new(0) };
    /// Pinsel: Hintergrund, Eingabefeld
    static BRUSHES: Cell<(HBRUSH, HBRUSH)> = const { Cell::new((null_mut(), null_mut())) };
}

// Farben im GDI-Format 0x00BBGGRR
const BG: u32 = 0x001E_1A1A;
const FIELD: u32 = 0x0030_2A2A;
const FG: u32 = 0x00EA_EFF1;
const MUTED: u32 = 0x00A0_A4A8;
const ACCENT: u32 = 0x008A_B0C4;
const BTN: u32 = 0x0036_3232;
const ODS_SELECTED: u32 = 1;
const BS_OWNERDRAW: u32 = 0xB;

/// Wie DRAWITEMSTRUCT (steht in windows-sys nur im Controls-Modul).
#[repr(C)]
#[allow(non_snake_case, clippy::upper_case_acronyms)]
struct DRAWITEMSTRUCT {
    CtlType: u32,
    CtlID: u32,
    itemID: u32,
    itemAction: u32,
    itemState: u32,
    hwndItem: HWND,
    hDC: HDC,
    rcItem: RECT,
    itemData: usize,
}

unsafe fn fill_round(dc: HDC, rc: &RECT, r: i32, color: u32) {
    let rgn = CreateRoundRectRgn(rc.left, rc.top, rc.right + 1, rc.bottom + 1, r, r);
    let br = CreateSolidBrush(color);
    FillRgn(dc, rgn, br);
    DeleteObject(br);
    DeleteObject(rgn);
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            match wp & 0xffff {
                ID_OK => RESULT.with(|r| r.set(1)),
                ID_CANCEL => RESULT.with(|r| r.set(2)),
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            RESULT.with(|r| r.set(2));
            0
        }
        WM_CTLCOLORSTATIC => {
            let dc = wp as HDC;
            SetTextColor(dc, MUTED);
            SetBkColor(dc, BG);
            BRUSHES.with(|b| b.get().0) as LRESULT
        }
        WM_CTLCOLOREDIT => {
            let dc = wp as HDC;
            SetTextColor(dc, FG);
            SetBkColor(dc, FIELD);
            BRUSHES.with(|b| b.get().1) as LRESULT
        }
        WM_PAINT => {
            // abgerundeter Rahmen um das Eingabefeld
            let mut ps: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let edit = GetDlgItem(hwnd, 10);
            if !edit.is_null() {
                let mut rc: RECT = zeroed();
                GetWindowRect(edit, &mut rc);
                let mut pts = [POINT { x: rc.left, y: rc.top }, POINT { x: rc.right, y: rc.bottom }];
                ScreenToClient(hwnd, &mut pts[0]);
                ScreenToClient(hwnd, &mut pts[1]);
                let pad = (pts[1].y - pts[0].y) / 3;
                let r = RECT { left: pts[0].x - pad, top: pts[0].y - pad, right: pts[1].x + pad, bottom: pts[1].y + pad };
                fill_round(dc, &r, pad * 2, FIELD);
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_DRAWITEM => {
            let di = &*(lp as *const DRAWITEMSTRUCT);
            let ok = di.CtlID as usize == ID_OK;
            let pressed = di.itemState & ODS_SELECTED != 0;
            let fill = BRUSHES.with(|b| b.get().0);
            FillRect(di.hDC, &di.rcItem, fill);
            let color = match (ok, pressed) {
                (true, false) => ACCENT,
                (true, true) => 0x0070_94A8,
                (false, false) => BTN,
                (false, true) => 0x0044_4040,
            };
            let h = di.rcItem.bottom - di.rcItem.top;
            fill_round(di.hDC, &di.rcItem, h / 2, color);
            let mut text = [0u16; 32];
            let n = GetWindowTextW(di.hwndItem, text.as_mut_ptr(), text.len() as i32);
            SetBkMode(di.hDC, TRANSPARENT as i32);
            SetTextColor(di.hDC, if ok { 0x001A_1717 } else { FG });
            let mut rc = di.rcItem;
            DrawTextW(di.hDC, text.as_ptr(), n, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            1
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Fragt einen Namen ab. `None` bei Abbruch oder leerem Namen.
pub fn ask_name(title: &str, initial: &str) -> Option<String> {
    ask_text(title, tr!("Name des Bereichs", "Area name"), initial, MAX_NAME_CHARS).map(|s| clean_name(&s)).filter(|s| !s.is_empty())
}

/// Fragt einen kurzen Text ab (ohne Steuerzeichen, höchstens `max` Zeichen).
/// `None` bei Abbruch; leerer Text ist erlaubt.
pub fn ask_text(title: &str, label: &str, initial: &str, max: usize) -> Option<String> {
    unsafe {
        let hinst = GetModuleHandleW(null());
        let class = wide(CLASS);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc_),
            hInstance: hinst,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: BRUSHES.with(|b| {
                let (mut bg, _) = b.get();
                if bg.is_null() {
                    bg = CreateSolidBrush(BG);
                    b.set((bg, CreateSolidBrush(FIELD)));
                }
                bg
            }),
            hIcon: LoadIconW(hinst, 1 as _),
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassExW(&wc); // mehrfaches Registrieren schlägt harmlos fehl

        let dpi = GetDpiForSystem() as i32;
        let px = |v: i32| v * dpi / 96;
        let (cw, ch) = (px(360), px(132));
        let style = WS_CAPTION | WS_SYSMENU | WS_POPUP;
        let mut rc = RECT { left: 0, top: 0, right: cw, bottom: ch };
        AdjustWindowRectEx(&mut rc, style, 0, WS_EX_DLGMODALFRAME);
        let (ww, wh) = (rc.right - rc.left, rc.bottom - rc.top);

        // Beim Mauszeiger, aber vollständig auf dem Bildschirm
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(mon, &mut mi);
        let w = mi.rcWork;
        let x = (pt.x - ww / 2).clamp(w.left, (w.right - ww).max(w.left));
        let y = (pt.y - wh / 3).clamp(w.top, (w.bottom - wh).max(w.top));

        let t = wide(title);
        let dlg = CreateWindowExW(WS_EX_DLGMODALFRAME | WS_EX_TOPMOST, class.as_ptr(), t.as_ptr(), style, x, y, ww, wh, null_mut(), null_mut(), hinst, null());
        if dlg.is_null() {
            return None;
        }
        crate::shell::dwm_set(dlg, crate::shell::DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
        crate::shell::dwm_set(dlg, crate::shell::DWMWA_WINDOW_CORNER_PREFERENCE, 2);
        let face = wide("Segoe UI");
        let font = CreateFontW(-(9 * dpi / 72), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
        let child = |cls: &str, text: &str, style: u32, ex: u32, id: usize, x: i32, y: i32, w: i32, h: i32| {
            let c = CreateWindowExW(ex, wide(cls).as_ptr(), wide(text).as_ptr(), WS_CHILD | WS_VISIBLE | style, x, y, w, h, dlg, id as _, hinst, null());
            SendMessageW(c, WM_SETFONT, font as usize, 1);
            c
        };
        let m = px(18);
        child("STATIC", label, 0, 0, 0, m, px(14), cw - 2 * m, px(18));
        let edit = child("EDIT", initial, WS_TABSTOP | ES_AUTOHSCROLL as u32, 0, 10, m + px(4), px(44), cw - 2 * m - px(8), px(20));
        let (bw, bh) = (px(96), px(30));
        child("BUTTON", "OK", WS_TABSTOP | BS_OWNERDRAW, 0, ID_OK, cw - m - 2 * bw - px(8), ch - px(14) - bh, bw, bh);
        child("BUTTON", tr!("Abbrechen", "Cancel"), WS_TABSTOP | BS_OWNERDRAW, 0, ID_CANCEL, cw - m - bw, ch - px(14) - bh, bw, bh);
        SendMessageW(edit, EM_SETLIMITTEXT, max, 0);
        SendMessageW(edit, EM_SETSEL, 0, -1);

        ShowWindow(dlg, SW_SHOW);
        SetForegroundWindow(dlg);
        SetFocus(edit);

        RESULT.with(|r| r.set(0));
        let mut msg: MSG = zeroed();
        while RESULT.with(|r| r.get()) == 0 {
            let r = GetMessageW(&mut msg, null_mut(), 0, 0);
            if r == 0 {
                PostQuitMessage(msg.wParam as i32); // Beenden-Wunsch an die Hauptschleife weiterreichen
                RESULT.with(|r| r.set(2));
                break;
            }
            if r == -1 {
                RESULT.with(|r| r.set(2));
                break;
            }
            if IsDialogMessageW(dlg, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let mut buf = vec![0u16; max + 2];
        GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32);
        DestroyWindow(dlg);
        DeleteObject(font);
        if RESULT.with(|r| r.get()) != 1 {
            return None;
        }
        let text: String = String::from_utf16_lossy(trim_nul(&buf)).chars().filter(|c| !c.is_control()).take(max).collect();
        Some(text)
    }
}
