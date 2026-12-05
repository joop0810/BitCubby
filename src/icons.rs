//! Große, scharfe Datei-Symbole mit echtem Alphakanal.
//! Quelle ist die Symbolliste der Shell (256 px bzw. 48 px), herunterskaliert.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, DefaultHasher};

/// Fester Hasher: keine Zufallszahlen-Bibliothek nötig (Schlüssel sind eigene Daten).
type Map<K, V> = HashMap<K, V, BuildHasherDefault<DefaultHasher>>;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::rc::Rc;

use windows_sys::core::GUID;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::gfx::Image;

const IID_IIMAGELIST: GUID = GUID::from_u128(0x46EB5926_582E_4017_9FDF_E8998DAA0950);
const SHIL_EXTRALARGE: i32 = 2;
const SHIL_JUMBO: i32 = 4;
const ILD_TRANSPARENT: u32 = 1;
const CACHE_MAX: usize = 3000;

thread_local! {
    static CACHE: RefCell<Map<(Vec<u16>, i32), Option<Rc<Image>>>> = RefCell::new(Map::default());
}

/// Symbol für einen Pfad (nullterminiert) in `px` × `px`.
pub fn get(path: &[u16], px: i32) -> Option<Rc<Image>> {
    let key: Vec<u16> = path.iter().map(|&c| if (b'A' as u16..=b'Z' as u16).contains(&c) { c + 32 } else { c }).collect();
    if let Some(hit) = CACHE.with(|c| c.borrow().get(&(key.clone(), px)).cloned()) {
        return hit;
    }
    let img = load(path, px).map(Rc::new);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= CACHE_MAX {
            c.clear();
        }
        c.insert((key, px), img.clone());
    });
    img
}

/// Nach Änderungen (z. B. neues Symbol einer Datei) alles neu laden.
pub fn clear() {
    CACHE.with(|c| c.borrow_mut().clear());
}

fn load(path: &[u16], px: i32) -> Option<Image> {
    let index = unsafe {
        let mut sfi: SHFILEINFOW = zeroed();
        if SHGetFileInfoW(path.as_ptr(), 0, &mut sfi, size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX) == 0 {
            return None;
        }
        sfi.iIcon
    };
    // Große Variante; ist das Motiv darin winzig (alte Programme ohne 256-px-Symbol),
    // lieber die 48-px-Variante hochwertig verkleinern bzw. verwenden.
    if px > 48 {
        if let Some(big) = from_list(SHIL_JUMBO, index, 256) {
            match big.opaque_bounds() {
                Some(b) if b.w.max(b.h) > 64 => return Some(big.resized(px, px)),
                _ => {}
            }
        }
    }
    let size = if px > 32 { 48 } else { 32 };
    let list = if px > 32 { SHIL_EXTRALARGE } else { 0 /* SHIL_LARGE */ };
    let img = from_list(list, index, size).or_else(|| from_list(SHIL_JUMBO, index, 256))?;
    Some(if img.w == px { img } else { img.resized(px, px) })
}

/// IImageList::GetIcon über die vtable (Index 10).
fn from_list(list: i32, index: i32, size: i32) -> Option<Image> {
    unsafe {
        let mut il: *mut c_void = null_mut();
        if SHGetImageList(list, &IID_IIMAGELIST, &mut il) < 0 || il.is_null() {
            return None;
        }
        let vtbl = *(il as *const *const usize);
        type GetIcon = unsafe extern "system" fn(*mut c_void, i32, u32, *mut HICON) -> i32;
        type Release = unsafe extern "system" fn(*mut c_void) -> u32;
        let get_icon: GetIcon = std::mem::transmute(*vtbl.add(10));
        let release: Release = std::mem::transmute(*vtbl.add(2));
        let mut icon: HICON = null_mut();
        let hr = get_icon(il, index, ILD_TRANSPARENT, &mut icon);
        release(il);
        if hr < 0 || icon.is_null() {
            return None;
        }
        let img = rasterize(icon, size);
        DestroyIcon(icon);
        img
    }
}

/// Zeichnet das Symbol einmal auf Schwarz und einmal auf Weiß. Aus der
/// Differenz ergibt sich die Deckung, das Bild auf Schwarz ist schon vormultipliziert.
fn rasterize(icon: HICON, size: i32) -> Option<Image> {
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = size;
        bmi.bmiHeader.biHeight = -size;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        let n = (size * size) as usize;
        let mut out = [Vec::new(), Vec::new()];
        for (k, bg) in [0u32, 0x00FF_FFFF].into_iter().enumerate() {
            let mut bits: *mut c_void = null_mut();
            let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bmp);
            let px = std::slice::from_raw_parts_mut(bits as *mut u32, n);
            px.fill(bg);
            DrawIconEx(dc, 0, 0, icon, size, size, 0, null_mut(), DI_NORMAL);
            GdiFlush();
            out[k] = px.to_vec();
            SelectObject(dc, old);
            DeleteObject(bmp);
        }
        DeleteDC(dc);
        let ch = |p: u32, s: u32| ((p >> s) & 0xff) as i32;
        let px: Vec<u32> = out[0]
            .iter()
            .zip(&out[1])
            .map(|(&b, &w)| {
                let diff = ((ch(w, 0) - ch(b, 0)) + (ch(w, 8) - ch(b, 8)) + (ch(w, 16) - ch(b, 16))) / 3;
                let a = (255 - diff).clamp(0, 255);
                let c = |s: u32| ch(b, s).min(a) as u32;
                c(0) | c(8) << 8 | c(16) << 16 | (a as u32) << 24
            })
            .collect();
        Some(Image { w: size, h: size, px })
    }
}
