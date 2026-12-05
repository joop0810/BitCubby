//! Text als Graustufen-Maske: GDI zeichnet weiß auf schwarz (ohne ClearType),
//! der Grünkanal ist die Deckung. Ergebnisse werden zwischengespeichert.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, DefaultHasher};

/// Fester Hasher: keine Zufallszahlen-Bibliothek nötig (Schlüssel sind eigene Daten).
type Map<K, V> = HashMap<K, V, BuildHasherDefault<DefaultHasher>>;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::rc::Rc;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;

use crate::gfx::Mask;
use crate::util::wide;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Weight {
    Normal = 400,
    Semi = 600,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Spec {
    /// Schriftgröße in Pixeln (Zeichenhöhe)
    pub px: i32,
    pub weight: Weight,
    /// Höchstbreite, darüber wird gekürzt ("…")
    pub max_w: i32,
    /// 1 = eine Zeile, sonst Zeilenumbruch bis zu so vielen Zeilen
    pub lines: i32,
    pub center: bool,
}

impl Spec {
    pub const fn line(px: i32, weight: Weight, max_w: i32) -> Spec {
        Spec { px, weight, max_w, lines: 1, center: false }
    }
}

struct State {
    dc: HDC,
    fonts: Map<(i32, Weight), HFONT>,
    cache: Map<(Vec<u16>, Spec), Rc<Mask>>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

const CACHE_MAX: usize = 1500;

fn font(st: &mut State, px: i32, weight: Weight) -> HFONT {
    *st.fonts.entry((px, weight)).or_insert_with(|| {
        let face = wide("Segoe UI");
        unsafe {
            CreateFontW(
                -px.max(6),
                0,
                0,
                0,
                weight as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_TT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                ANTIALIASED_QUALITY as u32,
                (DEFAULT_PITCH | FF_DONTCARE) as u32,
                face.as_ptr(),
            )
        }
    })
}

/// Text (ohne abschließende 0) als Maske. Leerer Text ergibt `None`.
pub fn render(text: &[u16], spec: Spec) -> Option<Rc<Mask>> {
    let text: &[u16] = &text[..text.iter().position(|&c| c == 0).unwrap_or(text.len())];
    if text.is_empty() || spec.max_w <= 0 {
        return None;
    }
    STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let st = guard.get_or_insert_with(|| State {
            dc: unsafe { CreateCompatibleDC(null_mut()) },
            fonts: Map::default(),
            cache: Map::default(),
        });
        let key = (text.to_vec(), spec);
        if let Some(m) = st.cache.get(&key) {
            return Some(m.clone());
        }
        let m = Rc::new(draw(st, text, spec)?);
        if st.cache.len() >= CACHE_MAX {
            st.cache.clear();
        }
        st.cache.insert(key, m.clone());
        Some(m)
    })
}

pub fn render_str(text: &str, spec: Spec) -> Option<Rc<Mask>> {
    let w: Vec<u16> = text.encode_utf16().collect();
    render(&w, spec)
}

fn draw(st: &mut State, text: &[u16], spec: Spec) -> Option<Mask> {
    let f = font(st, spec.px, spec.weight);
    let dc = st.dc;
    let mut flags = DT_NOPREFIX | DT_END_ELLIPSIS;
    flags |= if spec.lines <= 1 { DT_SINGLELINE } else { DT_WORDBREAK | DT_EDITCONTROL };
    if spec.center {
        flags |= DT_CENTER;
    }
    unsafe {
        let old = SelectObject(dc, f);
        let mut tm: TEXTMETRICW = zeroed();
        GetTextMetricsW(dc, &mut tm);
        let line_h = tm.tmHeight.max(1);
        let max_h = line_h * spec.lines.max(1);
        let mut calc = RECT { left: 0, top: 0, right: spec.max_w, bottom: max_h };
        DrawTextW(dc, text.as_ptr(), text.len() as i32, &mut calc, flags | DT_CALCRECT);
        let w = if spec.center || spec.lines > 1 { spec.max_w } else { (calc.right - calc.left).clamp(1, spec.max_w) };
        let h = (calc.bottom - calc.top).clamp(1, max_h);

        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        let mut bits: *mut core::ffi::c_void = null_mut();
        let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bmp.is_null() || bits.is_null() {
            SelectObject(dc, old);
            return None;
        }
        let old_bmp = SelectObject(dc, bmp);
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
        px.fill(0);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00FF_FFFF);
        let mut rc = RECT { left: 0, top: 0, right: w, bottom: h };
        DrawTextW(dc, text.as_ptr(), text.len() as i32, &mut rc, flags);
        GdiFlush();
        let a: Vec<u8> = px.iter().map(|p| ((p >> 8) & 0xff) as u8).collect();
        SelectObject(dc, old_bmp);
        SelectObject(dc, old);
        DeleteObject(bmp);
        Some(Mask { w, h, a })
    }
}
