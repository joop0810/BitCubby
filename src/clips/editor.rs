//! Schnitt-Editor: `bitcubby.exe --clip-edit <Pfad>` – eigener Prozess mit eigenem Fenster.
//! Vorschau mit Ton, Zeitleiste mit Vorschaubildern, Anfang/Ende bildgenau, Speichern als
//! neue Datei (Ordner wählbar) oder über das Original.

use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RIGHT, VK_SHIFT, VK_SPACE};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::config::{self, Config};
use super::cut::{self, Progress};
use super::media::{fmt_time, Frame};
use super::player::{Cmd, Info, Player};
use super::ring::SEC;
use crate::gfx::{Canvas, RectF, RectI, Rgba};
use crate::settings::{buttons_right, Act, P, C_BG, C_CARD, C_DANGER, C_FG, C_MUTED, C_OK, C_WARN};
use crate::text::Weight;
use crate::tools::T;
use crate::util::{lparam_xy, wide};

const CLASS: &str = "Bitwedel.BitCubby.ClipEditor";
const TIMER: usize = 1;
const THUMBS: usize = 24;
const MIN_W: f32 = 900.0;
const MIN_H: f32 = 660.0;
/// kürzester Ausschnitt
const MIN_LEN: i64 = SEC / 2;
const MAX_FILE: u64 = 16 << 30;

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Start,
    End,
    Head,
}

struct Export {
    progress: Arc<Progress>,
    thread: std::thread::JoinHandle<windows::core::Result<()>>,
    part: PathBuf,
    out: PathBuf,
    overwrite: bool,
}

struct Ed {
    path: PathBuf,
    info: Info,
    player: Option<Player>,
    thumbs: Arc<Mutex<Vec<Option<Arc<Frame>>>>>,
    thumbs_stop: Arc<AtomicBool>,
    thumbs_thread: Option<std::thread::JoinHandle<()>>,
    a: i64,
    b: i64,
    pos: i64,
    frame: Option<Arc<Frame>>,
    playing: bool,
    cfg: Config,
    regions: Vec<(RectI, Act)>,
    hot: Option<Act>,
    press: Option<Act>,
    drag: Option<Drag>,
    /// Zeitleiste in Pixeln (vom letzten Zeichnen)
    tl: RectI,
    export: Option<Export>,
    msg: Option<(bool, String)>,
    /// zuletzt gespeicherte Datei („Im Explorer zeigen“)
    result: Option<PathBuf>,
}

thread_local! {
    static ED: RefCell<Option<Ed>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Ed) -> R) -> Option<R> {
    ED.with(|e| e.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// Nur lokale MP4-Dateien
pub fn path_ok(p: &str) -> bool {
    crate::config::folder_allowed(p)
        && p.to_lowercase().ends_with(".mp4")
        && std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0 && m.len() <= MAX_FILE)
}

/// Einstieg für `bitcubby.exe --clip-edit <Pfad>`
pub fn main(arg: Option<std::ffi::OsString>) -> u32 {
    if crate::security::is_elevated() {
        return 1;
    }
    let Some(path) = arg.and_then(|a| a.into_string().ok()).filter(|p| path_ok(p)) else {
        crate::shell::message(null_mut(), tr!("Diese Datei kann nicht geschnitten werden (nur MP4-Dateien auf lokalen Laufwerken).", "This file cannot be trimmed (only MP4 files on local drives)."), MB_ICONWARNING | MB_OK);
        return 1;
    };
    unsafe {
        windows_sys::Win32::System::Com::CoInitializeEx(null(), windows_sys::Win32::System::Com::COINIT_APARTMENTTHREADED as u32);
    }
    if super::sys::mf_startup().is_err() {
        crate::shell::message(null_mut(), tr!("Media Foundation fehlt – Clips können nicht geschnitten werden.", "Media Foundation is missing – clips cannot be trimmed."), MB_ICONWARNING | MB_OK);
        return 1;
    }
    let hwnd = create_window(&path);
    if hwnd.is_null() {
        return 1;
    }
    let ed = Ed {
        path: PathBuf::from(&path),
        info: Info::default(),
        player: None,
        thumbs: Arc::new(Mutex::new(Vec::new())),
        thumbs_stop: Arc::new(AtomicBool::new(false)),
        thumbs_thread: None,
        a: 0,
        b: 0,
        pos: 0,
        frame: None,
        playing: false,
        cfg: config::load(),
        regions: Vec::new(),
        hot: None,
        press: None,
        drag: None,
        tl: RectI::new(0, 0, 0, 0),
        export: None,
        msg: None,
        result: None,
    };
    ED.with(|e| *e.borrow_mut() = Some(ed));
    if let Err(e) = load() {
        crate::shell::message(hwnd, &e, MB_ICONWARNING | MB_OK);
        unsafe { DestroyWindow(hwnd) };
    } else {
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
            SetTimer(hwnd, TIMER, 15, None);
        }
    }
    unsafe {
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    ED.with(|e| {
        if let Some(ed) = e.borrow_mut().take() {
            ed.thumbs_stop.store(true, Ordering::Relaxed);
            drop(ed);
        }
    });
    super::sys::mf_shutdown();
    0
}

/// Datei (neu) laden: Wiedergabe und Vorschaubilder
fn load() -> Result<(), String> {
    let Some((path, old)) = with(|e| {
        e.thumbs_stop.store(true, Ordering::Relaxed);
        (e.path.clone(), e.player.take())
    }) else {
        return Err("intern".into());
    };
    drop(old);
    let p = path.to_string_lossy().into_owned();
    let (player, info) = Player::open(&p, 1600, 900)?;
    player.send(Cmd::Show(0));
    let thumbs = Arc::new(Mutex::new(vec![None; THUMBS]));
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let (t, s, p) = (thumbs.clone(), stop.clone(), p.clone());
        std::thread::spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            let _ = super::media::thumbnails(&p, THUMBS, 90, &t, &s);
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        })
    };
    with(|e| {
        e.player = Some(player);
        e.info = info;
        e.a = 0;
        e.b = info.duration.max(1);
        e.pos = 0;
        e.frame = None;
        e.playing = false;
        e.thumbs = thumbs;
        e.thumbs_stop = stop;
        e.thumbs_thread = Some(thread);
    });
    Ok(())
}

fn create_window(path: &str) -> HWND {
    unsafe {
        let hinst = GetModuleHandleW(null());
        let class = wide(CLASS);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hIcon: LoadImageW(hinst, 1 as _, IMAGE_ICON, GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON), 0) as HICON,
            hIconSm: LoadImageW(hinst, 1 as _, IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), 0) as HICON,
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassExW(&wc);
        let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let title = wide(&trf!("Clip schneiden – {name}", "Trim clip – {name}"));
        let s = windows_sys::Win32::UI::HiDpi::GetDpiForSystem() as f32 / 96.0;
        let (w, h) = ((1120.0 * s) as i32, (760.0 * s) as i32);
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            w,
            h,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if !hwnd.is_null() {
            crate::shell::dwm_set(hwnd, crate::shell::DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
        }
        hwnd
    }
}

fn frame_len(info: &Info) -> i64 {
    (SEC as f64 / info.fps.max(1.0)) as i64
}

/// Auf das Bildraster runden
fn snap(info: &Info, t: i64) -> i64 {
    let f = frame_len(info).max(1);
    ((t + f / 2) / f * f).clamp(0, info.duration.max(0))
}

// ---------------------------------------------------------------- Zeichnen

/// Bild in ein Rechteck einpassen (nächster Nachbar)
fn blit(c: &mut Canvas, f: &Frame, dst: RectI, cover: bool) {
    if f.w <= 0 || f.h <= 0 || dst.w <= 0 || dst.h <= 0 {
        return;
    }
    let (fw, fh) = (f.w as f32, f.h as f32);
    let k = if cover { (dst.w as f32 / fw).max(dst.h as f32 / fh) } else { (dst.w as f32 / fw).min(dst.h as f32 / fh) };
    let (w, h) = ((fw * k) as i32, (fh * k) as i32);
    let (x0, y0) = (dst.x + (dst.w - w) / 2, dst.y + (dst.h - h) / 2);
    let area = RectI::new(x0, y0, w, h).intersect(&dst).intersect(&RectI::new(0, 0, c.w, c.h));
    for y in area.y..area.bottom() {
        let sy = (((y - y0) as f32 / k) as i32).clamp(0, f.h - 1) as usize;
        let row = &f.px[sy * f.w as usize..(sy + 1) * f.w as usize];
        let out = &mut c.px[(y * c.w) as usize..((y + 1) * c.w) as usize];
        for x in area.x..area.right() {
            let sx = (((x - x0) as f32 / k) as i32).clamp(0, f.w - 1) as usize;
            out[x as usize] = row[sx];
        }
    }
}

fn paint(hwnd: HWND) {
    let mut rc: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(hwnd, &mut rc) };
    let (pw, ph) = (rc.right.max(1), rc.bottom.max(1));
    let s = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0;
    let Some(hot) = with(|e| e.hot) else { return };
    let mut p = P { c: Canvas::new(pw, ph), s, regions: Vec::new(), hot, accent: Rgba::hex(0xC4B08A, 255), w: pw as f32 / s, h: ph as f32 / s };
    p.c.clear(C_BG);
    let mut tl = RectI::new(0, 0, 0, 0);
    with(|e| {
        let (w, h) = (p.w, p.h);
        let pad = 24.0;
        let cw = w - 2.0 * pad;
        // Kopf
        let name = e.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        p.text_c(&name, pad, 26.0, 15.0, Weight::Semi, C_FG, cw);
        let sub = format!("{}×{} · {:.0} fps · {}{}", e.info.w, e.info.h, e.info.fps, fmt_time(e.info.duration), if e.info.audio { "" } else { tr!(" · ohne Ton", " · no audio") });
        p.text_c(&sub, pad, 47.0, 11.5, Weight::Normal, C_MUTED, cw);

        // Vorschau
        let prev_h = (h - 64.0 - 312.0).max(120.0);
        let pr = p.r(pad, 64.0, cw, prev_h);
        p.c.fill_rect(pr, Rgba::hex(0x000000, 255));
        if let Some(f) = &e.frame {
            blit(&mut p.c, f, pr, false);
        }

        // Steuerung
        let y0 = 64.0 + prev_h + 14.0;
        let play = if e.playing { tr!("❚❚  Pause", "❚❚  Pause") } else { tr!("▶  Abspielen", "▶  Play") };
        let bw = p.button(pad, y0, play, 1, Act::Tool(T::EdPlay));
        let t = format!("{}  /  {}", fmt_time(e.pos), fmt_time(e.info.duration));
        p.text_c(&t, pad + bw + 16.0, y0 + 16.0, 13.0, Weight::Semi, C_FG, 260.0);
        buttons_right(p_mut(&mut p), pad + cw, y0, &[(tr!("Ende hier  (O)", "Set end  (O)"), 0, Act::Tool(T::EdSetEnd)), (tr!("Anfang hier  (I)", "Set start  (I)"), 0, Act::Tool(T::EdSetStart))]);

        // Zeitleiste
        let y1 = y0 + 48.0;
        tl = p.r(pad, y1, cw, 64.0);
        p.c.fill_rect(tl, C_CARD);
        if let Ok(th) = e.thumbs.lock() {
            let n = th.len().max(1) as i32;
            for (i, f) in th.iter().enumerate() {
                let x0 = tl.x + tl.w * i as i32 / n;
                let x1 = tl.x + tl.w * (i as i32 + 1) / n;
                if let Some(f) = f {
                    blit(&mut p.c, f, RectI::new(x0, tl.y, x1 - x0, tl.h), true);
                }
            }
        }
        let dur = e.info.duration.max(1) as f32;
        let xt = |t: i64| tl.x as f32 + tl.w as f32 * (t as f32 / dur);
        let (xa, xb) = (xt(e.a), xt(e.b));
        let dim = Rgba::new(0, 0, 0, 170);
        p.c.fill_rect(RectI::new(tl.x, tl.y, (xa - tl.x as f32) as i32, tl.h), dim);
        p.c.fill_rect(RectI::new(xb as i32, tl.y, tl.right() - xb as i32, tl.h), dim);
        let acc = p.accent;
        let lw = (2.0 * s).max(1.0);
        p.c.fill_rrect(RectF { x: xa, y: tl.y as f32, w: xb - xa, h: lw }, 0.0, acc);
        p.c.fill_rrect(RectF { x: xa, y: tl.bottom() as f32 - lw, w: xb - xa, h: lw }, 0.0, acc);
        for (x, left) in [(xa, true), (xb, false)] {
            let hw = 9.0 * s;
            let r = RectF { x: if left { x - hw } else { x }, y: tl.y as f32 - 4.0 * s, w: hw, h: tl.h as f32 + 8.0 * s };
            p.c.fill_rrect(r, 3.0 * s, acc);
            let gx = r.x + hw / 2.0 - s;
            p.c.fill_rrect(RectF { x: gx, y: r.y + r.h / 2.0 - 8.0 * s, w: 2.0 * s, h: 16.0 * s }, s, Rgba::hex(0x17171A, 200));
        }
        let xp = xt(e.pos);
        p.c.fill_rrect(RectF { x: xp - s, y: tl.y as f32 - 8.0 * s, w: 2.0 * s, h: tl.h as f32 + 16.0 * s }, s, C_FG);
        p.c.fill_circle(xp, tl.y as f32 - 8.0 * s, 5.0 * s, C_FG);

        let y2 = y1 + 64.0 + 16.0;
        let sel = trf!("Auswahl  {} – {}   ·   Länge {}", "Selection  {} – {}   ·   Length {}", fmt_time(e.a), fmt_time(e.b), fmt_time(e.b - e.a));
        p.text_c(&sel, pad, y2 + 8.0, 12.5, Weight::Semi, C_FG, cw * 0.55);
        let hint = tr!("Leertaste = Abspielen · ←/→ = Bild für Bild (Umschalt: 1 s) · I/O = Anfang/Ende", "Space = play · ←/→ = frame by frame (Shift: 1 s) · I/O = start/end");
        let hw = p.text_w(hint, 11.5, Weight::Normal);
        p.text_c(hint, pad + cw - hw, y2 + 8.0, 11.5, Weight::Normal, C_MUTED, cw * 0.45);

        // Speichern
        let y3 = y2 + 30.0;
        p.card(pad, y3, cw, 96.0);
        let exporting = e.export.is_some();
        let mode = e.cfg.cut_mode as usize;
        p.seg(pad + 16.0, y3 + 14.0, 360.0, 32.0, &[(tr!("Als neue Datei", "As a new file"), Act::Tool(T::EdMode(0))), (tr!("Original überschreiben", "Overwrite original"), Act::Tool(T::EdMode(1)))], mode);
        if let Some(x) = &e.export {
            let pm = x.progress.permille.load(Ordering::Relaxed) as f32 / 1000.0;
            let bx = buttons_right(p_mut(&mut p), pad + cw - 16.0, y3 + 14.0, &[(tr!("Abbrechen", "Cancel"), 2, Act::Tool(T::EdCancel))]);
            let (px0, pw0) = (pad + 400.0, bx - pad - 400.0 - 16.0);
            let r = p.rf(px0, y3 + 26.0, pw0, 8.0);
            p.c.fill_rrect(r, 4.0 * s, Rgba::new(255, 255, 255, 30));
            p.c.fill_rrect(RectF { w: r.w * pm, ..r }, 4.0 * s, acc);
            let how = if x.progress.lossless.load(Ordering::Relaxed) { tr!("verlustfrei", "lossless") } else { tr!("wird neu kodiert", "re-encoding") };
            p.text_c(&trf!("Speichern … {:.0} % ({how})", "Saving … {:.0} % ({how})", pm * 100.0), px0, y3 + 44.0, 11.5, Weight::Normal, C_MUTED, pw0);
        } else {
            buttons_right(p_mut(&mut p), pad + cw - 16.0, y3 + 14.0, &[(tr!("Speichern", "Save"), 1, Act::Tool(T::EdSave))]);
        }
        if mode == 0 {
            let folder = e.cfg.cut_target().map(|d| d.display().to_string()).unwrap_or_default();
            let mut items: Vec<(&str, u8, Act)> = vec![(tr!("Ordner ändern …", "Change folder …"), 0, Act::Tool(T::EdFolder))];
            if !e.cfg.cut_folder.is_empty() {
                items.insert(0, (tr!("Standard", "Default"), 0, Act::Tool(T::EdFolderReset)));
            }
            let bx = if exporting { pad + cw - 16.0 } else { buttons_right(p_mut(&mut p), pad + cw - 16.0, y3 + 56.0, &items) };
            p.text_c(&trf!("Ordner: {folder}", "Folder: {folder}"), pad + 18.0, y3 + 72.0, 12.0, Weight::Normal, C_MUTED, bx - pad - 30.0);
        } else {
            p.text_c(tr!("Das Original wird durch den Ausschnitt ersetzt – das lässt sich nicht rückgängig machen.", "The original will be replaced by the selection – this cannot be undone."), pad + 18.0, y3 + 72.0, 12.0, Weight::Normal, C_WARN, cw - 36.0);
        }
        let y4 = y3 + 96.0 + 10.0;
        if let Some((ok, m)) = &e.msg {
            let mw = p.text_c(m, pad + 4.0, y4 + 10.0, 12.0, Weight::Normal, if *ok { C_OK } else { C_DANGER }, cw - 200.0);
            if *ok && e.result.is_some() {
                p.button(pad + 4.0 + mw + 14.0, y4 - 6.0, tr!("Im Explorer zeigen", "Show in Explorer"), 0, Act::Tool(T::EdShow));
            }
        }
        e.regions = std::mem::take(&mut p.regions);
        e.tl = tl;
    });
    unsafe {
        let mut ps: PAINTSTRUCT = zeroed();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = pw;
        bmi.bmiHeader.biHeight = -ph;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        SetDIBitsToDevice(dc, 0, 0, pw as u32, ph as u32, 0, 0, 0, ph as u32, p.c.px.as_ptr().cast(), &bmi, DIB_RGB_COLORS);
        EndPaint(hwnd, &ps);
    }
}

fn p_mut(p: &mut P) -> &mut P {
    p
}

// ---------------------------------------------------------------- Bedienung

fn send(c: Cmd) {
    with(|e| {
        if let Some(pl) = &e.player {
            pl.send(c);
        }
    });
}

fn show(t: i64) {
    with(|e| e.pos = t);
    send(Cmd::Show(t));
}

fn toggle_play() {
    let Some((playing, a, b, pos, half)) = with(|e| (e.playing, e.a, e.b, e.pos, frame_len(&e.info) / 2)) else { return };
    if playing {
        send(Cmd::Pause);
        with(|e| e.playing = false);
    } else {
        let from = if pos < a || pos >= b - half { a } else { pos };
        send(Cmd::Play(from, b));
        with(|e| {
            e.playing = true;
            e.pos = from;
        });
    }
}

fn step(frames: i64) {
    let Some((pos, info)) = with(|e| (e.pos, e.info)) else { return };
    if with(|e| e.playing).unwrap_or(false) {
        send(Cmd::Pause);
        with(|e| e.playing = false);
    }
    let t = snap(&info, pos + frames * frame_len(&info));
    show(t);
}

fn set_start(t: i64) {
    with(|e| {
        let t = snap(&e.info, t);
        e.a = t.min(e.b - MIN_LEN).max(0);
    });
}

fn set_end(t: i64) {
    with(|e| {
        let t = snap(&e.info, t);
        e.b = t.max(e.a + MIN_LEN).min(e.info.duration);
    });
}

fn time_at(x: i32) -> i64 {
    with(|e| {
        let f = ((x - e.tl.x) as f64 / e.tl.w.max(1) as f64).clamp(0.0, 1.0);
        snap(&e.info, (f * e.info.duration as f64) as i64)
    })
    .unwrap_or(0)
}

fn drag_to(d: Drag, x: i32) {
    let t = time_at(x);
    match d {
        Drag::Start => {
            set_start(t);
            let a = with(|e| e.a).unwrap_or(0);
            show(a);
        }
        Drag::End => {
            set_end(t);
            let (b, f) = with(|e| (e.b, frame_len(&e.info))).unwrap_or((0, 0));
            show((b - f).max(0));
        }
        Drag::Head => show(t),
    }
}

fn save_cfg(f: impl FnOnce(&mut Config)) {
    // frisch laden, damit Änderungen aus BitCubby nicht verloren gehen
    let mut c = config::load();
    f(&mut c);
    config::save(&c);
    with(|e| e.cfg = c);
}

fn start_export(hwnd: HWND) {
    let Some((src, a, b, cfg, busy)) = with(|e| (e.path.clone(), e.a, e.b, e.cfg.clone(), e.export.is_some())) else { return };
    if busy {
        return;
    }
    let overwrite = cfg.cut_mode == 1;
    let (part, out) = if overwrite {
        if !crate::shell::confirm(hwnd, tr!("Das Original wirklich durch den Ausschnitt ersetzen?\n\nDas lässt sich nicht rückgängig machen.", "Really replace the original with the selection?\n\nThis cannot be undone.")) {
            return;
        }
        (src.with_extension("mp4.part"), src.clone())
    } else {
        let Some(dir) = cfg.cut_target() else { return };
        if std::fs::create_dir_all(&dir).is_err() {
            with(|e| e.msg = Some((false, trf!("Ordner „{}“ konnte nicht angelegt werden.", "Could not create folder “{}”.", dir.display()))));
            return;
        }
        let out = cut::target_name(&src, &dir);
        (out.with_extension("mp4.part"), out)
    };
    if with(|e| e.playing).unwrap_or(false) {
        send(Cmd::Pause);
    }
    let progress = Arc::new(Progress::new());
    let (pr, s, pp) = (progress.clone(), src.to_string_lossy().into_owned(), part.clone());
    let thread = std::thread::spawn(move || cut::run(&s, &pp, a, b, &pr));
    with(|e| {
        e.playing = false;
        e.msg = None;
        e.result = None;
        e.export = Some(Export { progress, thread, part, out, overwrite });
    });
}

/// Timer: fertigen Export abschließen
fn check_export() {
    let done = with(|e| e.export.as_ref().is_some_and(|x| x.thread.is_finished())).unwrap_or(false);
    if !done {
        return;
    }
    let Some(x) = with(|e| e.export.take()).flatten() else { return };
    let res = x.thread.join().unwrap_or_else(|_| Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, "Absturz")));
    if let Err(err) = res {
        let _ = std::fs::remove_file(&x.part);
        let cancelled = x.progress.cancel.load(Ordering::Relaxed);
        with(|e| e.msg = Some((false, if cancelled { tr!("Abgebrochen.", "Cancelled.").into() } else { trf!("Speichern fehlgeschlagen: {err}", "Saving failed: {err}") })));
        return;
    }
    if x.overwrite {
        // Original freigeben (Wiedergabe und Vorschaubilder schließen), dann ersetzen und neu laden
        let (player, thumbs) = with(|e| {
            e.thumbs_stop.store(true, Ordering::Relaxed);
            (e.player.take(), e.thumbs_thread.take())
        })
        .unwrap_or((None, None));
        drop(player);
        if let Some(t) = thumbs {
            let _ = t.join();
        }
        if std::fs::rename(&x.part, &x.out).is_err() {
            let _ = std::fs::remove_file(&x.part);
            with(|e| e.msg = Some((false, tr!("Das Original konnte nicht ersetzt werden (Datei in Benutzung?).", "The original could not be replaced (file in use?).").into())));
        } else {
            with(|e| {
                e.msg = Some((true, tr!("Original durch den Ausschnitt ersetzt.", "Original replaced with the selection.").into()));
                e.result = Some(x.out.clone());
            });
        }
        if let Err(m) = load() {
            with(|e| e.msg = Some((false, m)));
        }
        return;
    }
    if std::fs::rename(&x.part, &x.out).is_err() {
        let _ = std::fs::remove_file(&x.part);
        with(|e| e.msg = Some((false, tr!("Die Datei konnte nicht gespeichert werden.", "The file could not be saved.").into())));
        return;
    }
    let name = x.out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    with(|e| {
        e.msg = Some((true, trf!("Gespeichert: {name}", "Saved: {name}")));
        e.result = Some(x.out.clone());
    });
}

fn perform(hwnd: HWND, a: Act) {
    let Act::Tool(t) = a else { return };
    match t {
        T::EdPlay => toggle_play(),
        T::EdSetStart => {
            let p = with(|e| e.pos).unwrap_or(0);
            set_start(p);
        }
        T::EdSetEnd => {
            let p = with(|e| e.pos).unwrap_or(0);
            set_end(p);
        }
        T::EdMode(m) => save_cfg(|c| c.cut_mode = m.min(1)),
        T::EdFolder => {
            if let Some(f) = crate::shell::browse_folder(hwnd, tr!("Ordner für geschnittene Clips wählen", "Choose a folder for trimmed clips")) {
                if crate::config::folder_allowed(&f) {
                    save_cfg(|c| c.cut_folder = f);
                } else {
                    crate::shell::message(hwnd, tr!("Bitte einen Ordner auf einem lokalen Laufwerk wählen (keine Netzwerkpfade).", "Please choose a folder on a local drive (no network paths)."), MB_ICONWARNING | MB_OK);
                }
            }
        }
        T::EdFolderReset => save_cfg(|c| c.cut_folder.clear()),
        T::EdSave => start_export(hwnd),
        T::EdCancel => {
            with(|e| {
                if let Some(x) = &e.export {
                    x.progress.cancel.store(true, Ordering::Relaxed);
                }
            });
        }
        T::EdShow => {
            if let Some(p) = with(|e| e.result.clone()).flatten().filter(|p| p.is_file()) {
                crate::shell::show_in_explorer(&wide(&p.to_string_lossy()));
            }
        }
        _ => {}
    }
    unsafe { InvalidateRect(hwnd, null(), 0) };
}

fn region_at(x: i32, y: i32) -> Option<Act> {
    with(|e| e.regions.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, a)| *a)).flatten()
}

/// Griff oder Zeitleiste unter dem Mauszeiger?
fn timeline_hit(x: i32, y: i32, s: f32) -> Option<Drag> {
    with(|e| {
        let tl = e.tl;
        let m = (10.0 * s) as i32;
        if tl.w <= 0 || y < tl.y - m || y > tl.bottom() + m || x < tl.x - m || x > tl.right() + m {
            return None;
        }
        let dur = e.info.duration.max(1) as f32;
        let xt = |t: i64| tl.x as f32 + tl.w as f32 * (t as f32 / dur);
        let grip = 10.0 * s;
        let (da, db) = ((x as f32 - xt(e.a)).abs(), (x as f32 - xt(e.b)).abs());
        if da <= grip && da <= db {
            Some(Drag::Start)
        } else if db <= grip {
            Some(Drag::End)
        } else {
            Some(Drag::Head)
        }
    })
    .flatten()
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let s = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
    match msg {
        WM_PAINT => {
            paint(hwnd);
            return 0;
        }
        WM_ERASEBKGND => return 1,
        WM_SIZE => {
            InvalidateRect(hwnd, null(), 0);
            return 0;
        }
        WM_GETMINMAXINFO => {
            let mm = &mut *(lp as *mut MINMAXINFO);
            mm.ptMinTrackSize = POINT { x: (MIN_W * s) as i32, y: (MIN_H * s) as i32 };
            return 0;
        }
        WM_DPICHANGED => {
            let r = &*(lp as *const RECT);
            SetWindowPos(hwnd, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            return 0;
        }
        WM_TIMER if wp == TIMER => {
            check_export();
            let dirty = with(|e| {
                let mut d = e.export.is_some();
                if let Some(pl) = &e.player {
                    if let Ok(mut sh) = pl.shared.lock() {
                        if sh.dirty || sh.playing {
                            if let Some(f) = &sh.frame {
                                e.frame = Some(f.clone());
                            }
                            if e.drag.is_none() {
                                e.pos = sh.pos;
                            }
                            e.playing = sh.playing;
                            if let Some(err) = sh.error.take() {
                                e.msg = Some((false, err));
                            }
                            sh.dirty = false;
                            d = true;
                        }
                    }
                }
                d
            })
            .unwrap_or(false);
            // Vorschaubilder kommen nach und nach: gelegentlich neu zeichnen
            static TICK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if dirty || TICK.fetch_add(1, Ordering::Relaxed).is_multiple_of(20) {
                InvalidateRect(hwnd, null(), 0);
            }
            return 0;
        }
        WM_MOUSEMOVE => {
            let (x, y) = lparam_xy(lp);
            if let Some(d) = with(|e| e.drag).flatten() {
                drag_to(d, x);
                InvalidateRect(hwnd, null(), 0);
                return 0;
            }
            let hit = region_at(x, y);
            if with(|e| std::mem::replace(&mut e.hot, hit) != hit).unwrap_or(false) {
                InvalidateRect(hwnd, null(), 0);
            }
            return 0;
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let (x, y) = lparam_xy(lp);
            if let Some(a) = region_at(x, y) {
                with(|e| e.press = Some(a));
                return 0;
            }
            if let Some(d) = timeline_hit(x, y, s) {
                if with(|e| e.playing).unwrap_or(false) {
                    send(Cmd::Pause);
                    with(|e| e.playing = false);
                }
                with(|e| e.drag = Some(d));
                SetCapture(hwnd);
                drag_to(d, x);
                InvalidateRect(hwnd, null(), 0);
            }
            return 0;
        }
        WM_LBUTTONUP => {
            let (x, y) = lparam_xy(lp);
            if with(|e| e.drag.take()).flatten().is_some() {
                ReleaseCapture();
                InvalidateRect(hwnd, null(), 0);
                return 0;
            }
            let press = with(|e| e.press.take()).flatten();
            if let (Some(a), true) = (press, press == region_at(x, y)) {
                perform(hwnd, a);
            }
            return 0;
        }
        WM_SETCURSOR if (lp & 0xFFFF) as u32 == HTCLIENT => {
            let mut pt: POINT = zeroed();
            GetCursorPos(&mut pt);
            ScreenToClient(hwnd, &mut pt);
            let grip = with(|e| e.drag).flatten().or_else(|| if region_at(pt.x, pt.y).is_none() { timeline_hit(pt.x, pt.y, s) } else { None });
            if matches!(grip, Some(Drag::Start | Drag::End)) {
                SetCursor(LoadCursorW(null_mut(), IDC_SIZEWE));
                return 1;
            }
        }
        WM_CAPTURECHANGED => {
            with(|e| e.drag = None);
            return 0;
        }
        WM_KEYDOWN => {
            let shift = GetKeyState(VK_SHIFT as i32) < 0;
            let fps = with(|e| e.info.fps).unwrap_or(30.0).round() as i64;
            match wp as u16 {
                VK_SPACE => toggle_play(),
                VK_LEFT => step(if shift { -fps } else { -1 }),
                VK_RIGHT => step(if shift { fps } else { 1 }),
                VK_HOME => {
                    let a = with(|e| e.a).unwrap_or(0);
                    show(a);
                }
                VK_END => {
                    let (b, f) = with(|e| (e.b, frame_len(&e.info))).unwrap_or((0, 0));
                    show((b - f).max(0));
                }
                0x49 /* I */ => perform(hwnd, Act::Tool(T::EdSetStart)),
                0x4F /* O */ => perform(hwnd, Act::Tool(T::EdSetEnd)),
                VK_ESCAPE => {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
                _ => return DefWindowProcW(hwnd, msg, wp, lp),
            }
            InvalidateRect(hwnd, null(), 0);
            return 0;
        }
        WM_CLOSE => {
            let busy = with(|e| e.export.is_some()).unwrap_or(false);
            if busy {
                if !crate::shell::confirm(hwnd, tr!("Der Ausschnitt wird gerade gespeichert. Abbrechen und schließen?", "The selection is being saved. Cancel and close?")) {
                    return 0;
                }
                let x = with(|e| e.export.take()).flatten();
                if let Some(x) = x {
                    x.progress.cancel.store(true, Ordering::Relaxed);
                    let _ = x.thread.join();
                    let _ = std::fs::remove_file(&x.part);
                }
            }
            DestroyWindow(hwnd);
            return 0;
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
