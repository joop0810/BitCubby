//! Weichgezeichnetes Hintergrundbild je Bildschirm – Grundlage für den Glas-Effekt.
//! Das Bild wird mit GDI+ aus System32 gelesen (nur lesen, kein Netz).

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::zeroed;
use std::ptr::{null, null_mut};

use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::gfx::blur_rgb;
use crate::util::{trim_nul, wide};

/// Raster: 1 Zelle = SCALE × SCALE Bildschirmpixel.
const SCALE: i32 = 8;
const MAX_FILE: u64 = 80 * 1024 * 1024;
const MAX_DIM: u32 = 16_384;

pub struct Backdrop {
    /// Bildschirmrechteck
    pub rc: RECT,
    pub w: usize,
    pub h: usize,
    /// weichgezeichnet (für Glas)
    pub blurred: Vec<[f32; 3]>,
    /// unscharf verkleinert (für die Vorschau in den Einstellungen)
    pub sharp: Vec<[f32; 3]>,
}

impl Backdrop {
    fn get(v: &[[f32; 3]], w: usize, h: usize, fx: f32, fy: f32) -> [f32; 3] {
        let fx = fx.clamp(0.0, (w - 1) as f32);
        let fy = fy.clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (fx as usize, fy as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let mut o = [0f32; 3];
        for (k, o) in o.iter_mut().enumerate() {
            let a = v[y0 * w + x0][k] * (1.0 - tx) + v[y0 * w + x1][k] * tx;
            let b = v[y1 * w + x0][k] * (1.0 - tx) + v[y1 * w + x1][k] * tx;
            *o = a * (1.0 - ty) + b * ty;
        }
        o
    }
    /// Farbe an relativer Position (0..1) im unscharfen bzw. weichgezeichneten Bild.
    pub fn at_rel(&self, rx: f32, ry: f32, blurred: bool) -> [f32; 3] {
        let v = if blurred { &self.blurred } else { &self.sharp };
        Self::get(v, self.w, self.h, rx * self.w as f32 - 0.5, ry * self.h as f32 - 0.5)
    }
}

thread_local! {
    static BACKDROPS: RefCell<Vec<Backdrop>> = const { RefCell::new(Vec::new()) };
}

/// Weichgezeichnete Hintergrundfarbe an einem Bildschirmpunkt.
pub fn sample(x: i32, y: i32) -> Option<[f32; 3]> {
    BACKDROPS.with(|b| {
        let b = b.borrow();
        let d = b.iter().find(|d| x >= d.rc.left && x < d.rc.right && y >= d.rc.top && y < d.rc.bottom)?;
        let fx = (x - d.rc.left) as f32 / SCALE as f32 - 0.5;
        let fy = (y - d.rc.top) as f32 / SCALE as f32 - 0.5;
        Some(Backdrop::get(&d.blurred, d.w, d.h, fx, fy))
    })
}

/// Hauptbildschirm (für die Vorschau).
pub fn with_primary<R>(f: impl FnOnce(&Backdrop) -> R) -> Option<R> {
    BACKDROPS.with(|b| {
        let b = b.borrow();
        let d = b.iter().find(|d| d.rc.left == 0 && d.rc.top == 0).or(b.first())?;
        Some(f(d))
    })
}

struct Picture {
    w: usize,
    h: usize,
    /// RGB, 0..255
    px: Vec<[f32; 3]>,
}

/// Hintergrundbild neu einlesen und für alle Bildschirme aufbereiten.
pub fn reload() {
    let monitors = monitors();
    let pic = load_picture();
    let bg = unsafe { GetSysColor(COLOR_DESKTOP) };
    let solid = [(bg & 0xff) as f32, ((bg >> 8) & 0xff) as f32, ((bg >> 16) & 0xff) as f32];
    let (style, tile) = wallpaper_style();
    let virt = unsafe {
        RECT {
            left: GetSystemMetrics(SM_XVIRTUALSCREEN),
            top: GetSystemMetrics(SM_YVIRTUALSCREEN),
            right: GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    };
    let mut out = Vec::new();
    for rc in monitors {
        let mw = (rc.right - rc.left).max(1);
        let mh = (rc.bottom - rc.top).max(1);
        let (w, h) = (((mw + SCALE - 1) / SCALE) as usize, ((mh + SCALE - 1) / SCALE) as usize);
        let mut grid = vec![solid; w * h];
        if let Some(p) = &pic {
            // Wo liegt das Bild (in Bildschirmpixeln relativ zum Monitor)?
            let (area_x, area_y, area_w, area_h) = if style == 22 {
                (virt.left - rc.left, virt.top - rc.top, virt.right - virt.left, virt.bottom - virt.top)
            } else {
                (0, 0, mw, mh)
            };
            let (pw, ph) = (p.w as f32, p.h as f32);
            let (aw, ah) = (area_w as f32, area_h as f32);
            let (dw, dh) = match (style, tile) {
                (_, true) | (0, _) => (pw, ph),
                (2, _) => (aw, ah),
                (6, _) => {
                    let s = (aw / pw).min(ah / ph);
                    (pw * s, ph * s)
                }
                _ => {
                    let s = (aw / pw).max(ah / ph);
                    (pw * s, ph * s)
                }
            };
            let ox = area_x as f32 + (aw - dw) / 2.0;
            let oy = area_y as f32 + (ah - dh) / 2.0;
            for gy in 0..h {
                for gx in 0..w {
                    let sx = (gx as f32 + 0.5) * SCALE as f32;
                    let sy = (gy as f32 + 0.5) * SCALE as f32;
                    let mut u = (sx - if tile { 0.0 } else { ox }) / dw * pw;
                    let mut v = (sy - if tile { 0.0 } else { oy }) / dh * ph;
                    if tile {
                        u = u.rem_euclid(pw);
                        v = v.rem_euclid(ph);
                    }
                    if u >= 0.0 && v >= 0.0 && u < pw && v < ph {
                        // kleiner Mittelwert über die Fläche einer Zelle
                        let r = (SCALE as f32 / dw * pw * 0.5).max(0.5);
                        grid[gy * w + gx] = avg(p, u, v, r);
                    }
                }
            }
        }
        let sharp = grid.clone();
        // Weichzeichnen (≈ 40 px) und leicht sättigen – wirkt wie Milchglas
        blur_rgb(&mut grid, w, h, 3, 3);
        for c in grid.iter_mut() {
            let l = 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
            for v in c.iter_mut() {
                *v = (l + (*v - l) * 1.25).clamp(0.0, 255.0);
            }
        }
        out.push(Backdrop { rc, w, h, blurred: grid, sharp });
    }
    BACKDROPS.with(|b| *b.borrow_mut() = out);
}

fn avg(p: &Picture, u: f32, v: f32, r: f32) -> [f32; 3] {
    let x0 = ((u - r) as isize).max(0) as usize;
    let x1 = ((u + r) as usize).min(p.w - 1);
    let y0 = ((v - r) as isize).max(0) as usize;
    let y1 = ((v + r) as usize).min(p.h - 1);
    // höchstens 4×4 Stichproben, das reicht nach dem Weichzeichnen völlig
    let sx = ((x1 - x0) / 4).max(1);
    let sy = ((y1 - y0) / 4).max(1);
    let mut acc = [0f32; 3];
    let mut n = 0f32;
    let mut y = y0;
    while y <= y1 {
        let mut x = x0;
        while x <= x1 {
            let c = p.px[y * p.w + x];
            acc[0] += c[0];
            acc[1] += c[1];
            acc[2] += c[2];
            n += 1.0;
            x += sx;
        }
        y += sy;
    }
    acc.map(|v| v / n.max(1.0))
}

fn monitors() -> Vec<RECT> {
    unsafe extern "system" fn cb(_: HMONITOR, _: HDC, rc: *mut RECT, data: LPARAM) -> BOOL {
        let v = &mut *(data as *mut Vec<RECT>);
        if v.len() < 16 {
            v.push(*rc);
        }
        1
    }
    let mut v: Vec<RECT> = Vec::new();
    unsafe { EnumDisplayMonitors(null_mut(), null(), Some(cb), &mut v as *mut _ as LPARAM) };
    v
}

/// WallpaperStyle aus der Registry: 0 zentriert, 2 gestreckt, 6 einpassen, 10 füllen, 22 strecken über alle.
fn wallpaper_style() -> (u32, bool) {
    let read = |name: &str| {
        crate::autostart::read_sz("Control Panel\\Desktop", Some(name)).and_then(|s| s.trim().parse::<u32>().ok())
    };
    (read("WallpaperStyle").unwrap_or(10), read("TileWallpaper") == Some(1))
}

fn wallpaper_path() -> Option<Vec<u16>> {
    let mut buf = [0u16; 1024];
    let ok = unsafe { SystemParametersInfoW(SPI_GETDESKWALLPAPER, buf.len() as u32, buf.as_mut_ptr().cast(), 0) };
    let p = trim_nul(&buf);
    if ok == 0 || p.is_empty() {
        return None;
    }
    let s = String::from_utf16_lossy(p);
    // nur lokale Dateien (Netzpfade könnten Anmeldedaten preisgeben)
    if !crate::config::folder_allowed(&s) {
        return None;
    }
    let len = std::fs::metadata(&s).ok()?.len();
    if len == 0 || len > MAX_FILE {
        return None;
    }
    Some(wide(&s))
}

#[repr(C)]
struct StartupInput {
    version: u32,
    callback: *const c_void,
    suppress_thread: BOOL,
    suppress_codecs: BOOL,
}

#[repr(C)]
struct BitmapData {
    width: u32,
    height: u32,
    stride: i32,
    format: i32,
    scan0: *mut c_void,
    reserved: usize,
}

#[repr(C)]
struct GpRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

fn load_picture() -> Option<Picture> {
    let path = wallpaper_path()?;
    unsafe {
        let lib = LoadLibraryExW(wide("gdiplus.dll").as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if lib.is_null() {
            return None;
        }
        let pic = (|| {
            macro_rules! f {
                ($name:literal, $ty:ty) => {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(GetProcAddress(lib, concat!($name, "\0").as_ptr())?)
                };
            }
            let startup = f!("GdiplusStartup", unsafe extern "system" fn(*mut usize, *const StartupInput, *mut c_void) -> i32);
            let shutdown = f!("GdiplusShutdown", unsafe extern "system" fn(usize));
            let from_file = f!("GdipCreateBitmapFromFile", unsafe extern "system" fn(*const u16, *mut *mut c_void) -> i32);
            let width = f!("GdipGetImageWidth", unsafe extern "system" fn(*mut c_void, *mut u32) -> i32);
            let height = f!("GdipGetImageHeight", unsafe extern "system" fn(*mut c_void, *mut u32) -> i32);
            let lock = f!("GdipBitmapLockBits", unsafe extern "system" fn(*mut c_void, *const GpRect, u32, i32, *mut BitmapData) -> i32);
            let unlock = f!("GdipBitmapUnlockBits", unsafe extern "system" fn(*mut c_void, *mut BitmapData) -> i32);
            let dispose = f!("GdipDisposeImage", unsafe extern "system" fn(*mut c_void) -> i32);

            let mut token = 0usize;
            let input = StartupInput { version: 1, callback: null(), suppress_thread: 0, suppress_codecs: 0 };
            if startup(&mut token, &input, null_mut()) != 0 {
                return None;
            }
            let mut bmp: *mut c_void = null_mut();
            let mut result = None;
            if from_file(path.as_ptr(), &mut bmp) == 0 && !bmp.is_null() {
                let (mut w, mut h) = (0u32, 0u32);
                width(bmp, &mut w);
                height(bmp, &mut h);
                if w > 0 && h > 0 && w <= MAX_DIM && h <= MAX_DIM {
                    let rect = GpRect { x: 0, y: 0, w: w as i32, h: h as i32 };
                    let mut data: BitmapData = zeroed();
                    // ImageLockModeRead, PixelFormat32bppARGB
                    if lock(bmp, &rect, 1, 0x0026_200A, &mut data) == 0 && !data.scan0.is_null() {
                        // auf höchstens ~1024 px Breite verkleinert übernehmen
                        let step = (w as usize).div_ceil(1024).max(1);
                        let (pw, ph) = ((w as usize).div_ceil(step), (h as usize).div_ceil(step));
                        let mut px = Vec::with_capacity(pw * ph);
                        for y in 0..ph {
                            let row = (data.scan0 as *const u8).offset((y * step) as isize * data.stride as isize) as *const u32;
                            for x in 0..pw {
                                let p = *row.add(x * step);
                                px.push([((p >> 16) & 0xff) as f32, ((p >> 8) & 0xff) as f32, (p & 0xff) as f32]);
                            }
                        }
                        unlock(bmp, &mut data);
                        result = Some(Picture { w: pw, h: ph, px });
                    }
                }
                dispose(bmp);
            }
            shutdown(token);
            result
        })();
        FreeLibrary(lib);
        pic
    }
}
