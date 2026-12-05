//! Ein Bereich: ein randloses, per Pixel transparentes Fenster auf Desktop-Ebene.
//! Zeigt entweder einsortierte Desktop-Symbole oder den Inhalt eines Ordners.

use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::rc::Rc;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::config::{self, FenceCfg, Kind};
use crate::gfx::{Canvas, Image, Mask};
use crate::look::{self, Frame, ItemVis, Layout, Metrics};
use crate::shell::{self, Menu};
use crate::style::{palette, Behavior, Style, TitleMode};
use crate::text::{self, Spec, Weight};
use crate::util::*;
use crate::with_app;

pub const CLASS: &str = "Bitwedel.BitCubby.Fence";
const TIMER_RESCAN: usize = 1;
const TIMER_HOVER: usize = 2;
const TIMER_AUTOROLL: usize = 3;
/// Neu zeichnen (gebündelt, damit mehrere Änderungen nur einmal zeichnen).
pub const WM_RENDER: u32 = WM_APP + 10;
const RESCAN_DELAY_MS: u32 = 350;
const AUTOROLL_DELAY_MS: u32 = 650;
/// Höchstens so viele Einträge anzeigen (schützt vor Riesenordnern).
const MAX_ITEMS: usize = 500;
/// Höchstens so viele Namen überhaupt einlesen.
const MAX_SCAN: usize = 20_000;

pub struct Item {
    /// Anzeigename, nullterminiert
    pub name: Vec<u16>,
    /// Vollständiger Pfad, nullterminiert.
    pub path: Vec<u16>,
    /// Datei trägt das "Mark of the Web" (aus dem Internet heruntergeladen).
    pub from_web: bool,
    /// Dateiname enthält Unicode-Steuerzeichen, die Endungen verschleiern können.
    pub suspicious: bool,
    pub is_more: bool,
    icon: Option<Rc<Image>>,
    label: Option<Rc<Mask>>,
    label_shadow: Option<Mask>,
    loaded: bool,
}

pub struct Fence {
    pub cfg: FenceCfg,
    pub hwnd: HWND,
    pub watch: Option<crate::watch::Watch>,
    /// Wirksame Darstellung (eigene oder allgemeine)
    pub style: Style,
    pub beh: Behavior,
    /// Bei Desktop-Bereichen: der Desktop-Ordner des Benutzers (wird überwacht).
    desktop_dir: String,
    /// Maustaste über einem Symbol gedrückt: (Index, x, y) – Start für Drag & Drop.
    press: Option<(usize, i32, i32)>,
    dragging: bool,
    items: Vec<Item>,
    total: usize,
    error: Option<&'static str>,
    title: String,
    scroll: i32,
    hover: Option<usize>,
    selected: Option<usize>,
    /// Maus ist über dem Bereich
    inside: bool,
    /// Automatisch eingerollt (Maus hat den Bereich verlassen)
    auto_rolled: bool,
    /// Wofür die zwischengespeicherten Symbole/Beschriftungen gelten
    cache_key: (u32, i32, bool),
    render_pending: bool,
    last_size: (i32, i32),
}

fn dpi_of(hwnd: HWND) -> u32 {
    let d = unsafe { GetDpiForWindow(hwnd) };
    if d == 0 { 96 } else { d }
}

pub fn register_class(hinst: HINSTANCE) {
    let class = wide(CLASS);
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassExW(&wc);
    }
}

/// Fertiges Bild (vormultipliziertes BGRA) per Pixel-Alpha auf das Fenster bringen.
pub fn present(hwnd: HWND, c: &Canvas, x: i32, y: i32) {
    unsafe {
        let screen = GetDC(null_mut());
        let mem = CreateCompatibleDC(screen);
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = c.w;
        bmi.bmiHeader.biHeight = -c.h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        let mut bits: *mut core::ffi::c_void = null_mut();
        let bmp = CreateDIBSection(mem, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if !bmp.is_null() && !bits.is_null() {
            std::ptr::copy_nonoverlapping(c.px.as_ptr(), bits as *mut u32, c.px.len());
            let old = SelectObject(mem, bmp);
            let pos = POINT { x, y };
            let size = SIZE { cx: c.w, cy: c.h };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            UpdateLayeredWindow(hwnd, screen, &pos, &size, mem, &src, 0, &blend, ULW_ALPHA);
            SelectObject(mem, old);
            DeleteObject(bmp);
        }
        DeleteDC(mem);
        ReleaseDC(null_mut(), screen);
    }
}

impl Fence {
    pub fn create(hinst: HINSTANCE, cfg: FenceCfg, desktop_dir: &str, style: Style, beh: Behavior) -> Option<Fence> {
        let class = wide(CLASS);
        let name = wide(crate::APP_NAME);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
                class.as_ptr(),
                name.as_ptr(),
                WS_POPUP,
                cfg.x,
                cfg.y,
                cfg.w,
                cfg.h,
                null_mut(),
                null_mut(),
                hinst,
                null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        if matches!(cfg.kind, Kind::Desktop(_)) {
            // Symbole vom Desktop hineinziehen erlauben
            unsafe { DragAcceptFiles(hwnd, 1) };
        }
        let mut f = Fence {
            style: cfg.style.unwrap_or(style),
            cfg,
            hwnd,
            watch: None,
            beh,
            desktop_dir: desktop_dir.to_string(),
            press: None,
            dragging: false,
            items: Vec::new(),
            total: 0,
            error: None,
            title: String::new(),
            scroll: 0,
            hover: None,
            selected: None,
            inside: false,
            auto_rolled: false,
            cache_key: (0, 0, false),
            render_pending: false,
            last_size: (0, 0),
        };
        f.update_title();
        f.rescan_only();
        f.ensure_on_screen();
        f.apply_geometry();
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetWindowPos(hwnd, HWND_BOTTOM, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        Some(f)
    }

    pub fn is_desktop(&self) -> bool {
        matches!(self.cfg.kind, Kind::Desktop(_))
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn count(&self) -> usize {
        self.total
    }

    /// Ein paar Pfade (nullterminiert) für die Vorschau in den Einstellungen.
    pub fn sample_paths(&self, n: usize) -> Vec<Vec<u16>> {
        self.items.iter().filter(|i| !i.is_more).take(n).map(|i| i.path.clone()).collect()
    }

    pub fn update_title(&mut self) {
        self.title = if !self.cfg.name.is_empty() {
            self.cfg.name.clone()
        } else {
            match &self.cfg.kind {
                Kind::Folder(folder) => {
                    let n = folder.trim_end_matches('\\').rsplit('\\').next().unwrap_or(folder);
                    if n.is_empty() || n.ends_with(':') { folder.clone() } else { n.to_string() }
                }
                Kind::Desktop(_) => tr!("Bereich", "Area").to_string(),
            }
        };
        request_render_soon(self);
    }

    pub fn set_name(&mut self, name: String) {
        self.cfg.name = name;
        self.update_title();
    }

    pub fn set_folder(&mut self, folder: String) {
        self.cfg.kind = Kind::Folder(folder);
        self.close_watch();
        self.update_title();
        self.rescan();
    }

    /// Neue Darstellung/neues Verhalten übernehmen.
    pub fn set_look(&mut self, global: Style, beh: Behavior) {
        self.style = self.cfg.style.unwrap_or(global);
        self.beh = beh;
        if !beh.autoroll {
            self.auto_rolled = false;
        }
        self.apply_geometry();
    }

    /// Pfade der Desktop-Symbole (leer bei Ordner-Bereichen).
    pub fn desktop_items(&self) -> &[String] {
        match &self.cfg.kind {
            Kind::Desktop(v) => v,
            Kind::Folder(_) => &[],
        }
    }

    pub fn desktop_items_mut(&mut self) -> Option<&mut Vec<String>> {
        match &mut self.cfg.kind {
            Kind::Desktop(v) => Some(v),
            Kind::Folder(_) => None,
        }
    }

    fn close_watch(&mut self) {
        self.watch = None;
    }

    fn start_watch(&mut self) {
        if self.watch.is_some() || self.error.is_some() {
            return;
        }
        let dir = match &self.cfg.kind {
            Kind::Folder(f) => f.clone(),
            Kind::Desktop(_) if !self.desktop_dir.is_empty() => self.desktop_dir.clone(),
            Kind::Desktop(_) => return,
        };
        self.watch = crate::watch::Watch::new(&dir);
    }

    /// Wird von der Hauptschleife aufgerufen, wenn sich im Ordner etwas ändert.
    /// Mehrere Änderungen kurz hintereinander werden zu einem Neueinlesen gebündelt.
    pub fn on_change(&mut self) {
        if !self.watch.as_mut().is_some_and(|w| w.rearm()) {
            self.close_watch(); // Ordner weg o. Ä. – beim Neueinlesen sieht man es
        }
        unsafe { SetTimer(self.hwnd, TIMER_RESCAN, RESCAN_DELAY_MS, None) };
    }

    fn rescan_only(&mut self) -> bool {
        let mut changed = false;
        let result = match &mut self.cfg.kind {
            Kind::Folder(folder) => scan(folder),
            Kind::Desktop(list) => {
                let before = list.len();
                let items = scan_list(list);
                changed = list.len() != before;
                let n = items.len();
                Ok((items, n))
            }
        };
        match result {
            Ok((items, total)) => {
                self.items = items;
                self.total = total;
                self.error = None;
            }
            Err(e) => {
                self.items.clear();
                self.total = 0;
                self.error = Some(e);
                self.close_watch();
            }
        }
        self.hover = None;
        self.selected = None;
        self.start_watch();
        changed
    }

    /// Liest den Inhalt neu ein. Liefert `true`, wenn sich die gespeicherte
    /// Konfiguration geändert hat (z. B. gelöschte Desktop-Symbole entfernt).
    pub fn rescan(&mut self) -> bool {
        let changed = self.rescan_only();
        self.clamp_scroll();
        request_render_soon(self);
        changed
    }

    // ------------------------------------------------------------ Geometrie

    fn metrics(&self) -> Metrics {
        look::metrics(&self.style, dpi_of(self.hwnd))
    }

    pub fn rolled(&self) -> bool {
        self.cfg.rolled || self.auto_rolled
    }

    fn show_header(&self) -> bool {
        self.rolled() || self.style.title != TitleMode::Never
    }

    fn window_rect(&self) -> RECT {
        let mut rc: RECT = unsafe { zeroed() };
        unsafe { GetWindowRect(self.hwnd, &mut rc) };
        rc
    }

    /// Sollposition des Fensters (sichtbarer Körper + Schattenrand).
    fn target_rect(&self) -> RECT {
        let m = self.metrics();
        let h = if self.rolled() { m.header } else { self.cfg.h };
        RECT {
            left: self.cfg.x - m.margin,
            top: self.cfg.y - m.margin,
            right: self.cfg.x + self.cfg.w + m.margin,
            bottom: self.cfg.y + h + m.margin,
        }
    }

    fn layout_for(&self, m: &Metrics, w: i32, h: i32) -> Layout {
        look::layout(m, w, h, self.items.len(), self.show_header())
    }

    fn layout(&self) -> (Metrics, Layout) {
        let m = self.metrics();
        let rc = self.window_rect();
        let l = self.layout_for(&m, rc.right - rc.left, rc.bottom - rc.top);
        (m, l)
    }

    /// Fenster an `cfg` (und den Schattenrand der Darstellung) anpassen und zeichnen.
    pub fn apply_geometry(&mut self) {
        let rc = self.target_rect();
        self.clamp_scroll();
        self.render_at(rc);
    }

    /// Body-Rechteck in Bildschirmkoordinaten.
    pub fn body_rect(&self) -> RECT {
        let m = self.metrics();
        let rc = self.window_rect();
        RECT { left: rc.left + m.margin, top: rc.top + m.margin, right: rc.right - m.margin, bottom: rc.bottom - m.margin }
    }

    pub fn margin(&self) -> i32 {
        self.metrics().margin
    }

    /// Liegt der Bereich außerhalb aller Bildschirme (z. B. Monitor abgesteckt), holen wir ihn zurück.
    pub fn ensure_on_screen(&mut self) {
        unsafe {
            let rc = RECT { left: self.cfg.x, top: self.cfg.y, right: self.cfg.x + self.cfg.w, bottom: self.cfg.y + 40 };
            if !MonitorFromRect(&rc, MONITOR_DEFAULTTONULL).is_null() {
                return;
            }
            let mut work: RECT = zeroed();
            SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut RECT as _, 0);
            self.cfg.x = work.left + 40;
            self.cfg.y = work.top + 40;
        }
    }

    pub fn store_rect(&mut self) {
        let b = self.body_rect();
        self.cfg.x = b.left;
        self.cfg.y = b.top;
        self.cfg.w = b.right - b.left;
        if !self.rolled() {
            self.cfg.h = b.bottom - b.top;
        }
    }

    pub fn toggle_roll(&mut self) {
        self.store_rect();
        self.cfg.rolled = !self.cfg.rolled;
        self.auto_rolled = false;
        self.apply_geometry();
    }

    fn clamp_scroll(&mut self) {
        let m = self.metrics();
        let rc = self.target_rect();
        let l = self.layout_for(&m, rc.right - rc.left, rc.bottom - rc.top);
        self.scroll = self.scroll.clamp(0, l.max_scroll());
    }

    /// Symbol unter einem Punkt (Fensterkoordinaten).
    fn hit(&self, x: i32, y: i32) -> Option<usize> {
        if self.rolled() {
            return None;
        }
        let (_, l) = self.layout();
        l.hit(x, y, self.scroll, self.items.len())
    }

    fn in_header(&self, x: i32, y: i32) -> bool {
        let (_, l) = self.layout();
        l.header.is_some_and(|h| h.contains(x, y))
    }

    fn hit_nc(&self, lp: LPARAM) -> LRESULT {
        let (sx, sy) = lparam_xy(lp);
        let rc = self.window_rect();
        let (x, y) = (sx - rc.left, sy - rc.top);
        let (m, l) = self.layout();
        let grip = (5.0 * m.s).round() as i32;
        let b = l.body;
        if !b.inset(-grip.min(m.margin)).contains(x, y) {
            return HTNOWHERE as LRESULT;
        }
        let lock = self.beh.lock;
        if !lock {
            let rolled = self.rolled();
            let (lft, rgt) = (x < b.x + grip, x >= b.right() - grip);
            let top = !rolled && y < b.y + grip / 2;
            let btm = !rolled && y >= b.bottom() - grip;
            let r = match (top, btm, lft, rgt) {
                (true, _, true, _) => HTTOPLEFT,
                (true, _, _, true) => HTTOPRIGHT,
                (_, true, true, _) => HTBOTTOMLEFT,
                (_, true, _, true) => HTBOTTOMRIGHT,
                (true, ..) => HTTOP,
                (_, true, ..) => HTBOTTOM,
                (_, _, true, _) => HTLEFT,
                (_, _, _, true) => HTRIGHT,
                _ => HTCLIENT,
            };
            if r != HTCLIENT {
                return r as LRESULT;
            }
        }
        if lock || l.hit(x, y, self.scroll, self.items.len()).is_some() && !self.rolled() {
            return HTCLIENT as LRESULT;
        }
        // Titelleiste und freie Fläche: zum Verschieben
        HTCAPTION as LRESULT
    }

    // ------------------------------------------------------------ Zeichnen

    pub fn render(&mut self) {
        let rc = self.window_rect();
        self.render_at(rc);
    }

    fn render_at(&mut self, rc: RECT) {
        self.render_pending = false;
        let dpi = dpi_of(self.hwnd);
        let m = look::metrics(&self.style, dpi);
        let (w, h) = ((rc.right - rc.left).max(1), (rc.bottom - rc.top).max(1));
        let rolled = self.rolled();
        let l = self.layout_for(&m, w, h);
        let pal = palette(self.style.theme);
        let shadows = pal.label_shadow > 0;
        let blur_r = (2.0 * m.s).round().max(1.0) as i32;

        // Zwischenspeicher passend zu DPI/Symbolgröße/Stil
        let key = (dpi, m.icon, shadows);
        if key != self.cache_key {
            self.cache_key = key;
            for it in &mut self.items {
                it.loaded = false;
            }
        }

        // nur sichtbare Symbole laden
        if !rolled && !self.items.is_empty() {
            let first = (self.scroll / l.cell_h).max(0) as usize * l.cols as usize;
            let last = (((self.scroll + l.grid.h) / l.cell_h + 2) as usize * l.cols as usize).min(self.items.len());
            let spec = Spec { px: m.label_px, weight: Weight::Normal, max_w: m.label_w, lines: 2, center: true };
            for it in &mut self.items[first.min(last)..last] {
                if !it.loaded {
                    it.loaded = true;
                    it.icon = crate::icons::get(&it.path, m.icon);
                    it.label = text::render(&it.name, spec);
                    it.label_shadow = if shadows { it.label.as_ref().map(|lb| lb.blurred(blur_r)) } else { None };
                }
            }
        }

        let header_visible = rolled || self.style.title == TitleMode::Always || (self.style.title == TitleMode::Hover && self.inside);
        let count = text::render_str(&self.total.to_string(), Spec::line(m.label_px, Weight::Normal, 200));
        let count_w = count.as_ref().map_or(0, |c| c.w);
        let title_max = l.body.w - (2.0 * 14.0 * m.s) as i32 - count_w - (24.0 * m.s) as i32;
        let title = if header_visible { text::render_str(&self.title, Spec::line(m.title_px, Weight::Semi, title_max)) } else { None };
        let title_shadow = if shadows { title.as_ref().map(|t| t.blurred(blur_r)) } else { None };
        let msg = match (self.error, self.items.is_empty()) {
            (Some(e), _) => Some(e),
            (None, true) if self.is_desktop() => Some(tr!("Symbole vom Desktop hierher ziehen", "Drag icons from the desktop here")),
            (None, true) => Some(tr!("Ordner ist leer", "Folder is empty")),
            _ => None,
        };
        let message =
            msg.and_then(|t| text::render_str(t, Spec { px: m.label_px, weight: Weight::Normal, max_w: l.grid.w, lines: 2, center: true }));

        let vis: Vec<ItemVis> = self
            .items
            .iter()
            .map(|it| ItemVis {
                icon: it.icon.as_deref(),
                label: it.label.as_deref(),
                label_shadow: it.label_shadow.as_ref(),
                web: it.from_web,
                spoof: it.suspicious,
                more: it.is_more,
            })
            .collect();
        let frame = Frame {
            style: &self.style,
            m: &m,
            l: &l,
            title: title.as_deref(),
            title_shadow: title_shadow.as_ref(),
            count: if header_visible { count.as_deref() } else { None },
            message: message.as_deref(),
            items: &vis,
            hover: self.hover,
            selected: self.selected,
            inside: self.inside,
            scroll: self.scroll,
            rolled,
            header_visible,
            mark_web: self.beh.mark_web,
            mark_spoof: self.beh.mark_spoof,
        };
        let mut c = Canvas::new(w, h);
        let (ox, oy) = (rc.left, rc.top);
        look::draw(&mut c, &frame, &|x, y| crate::wallpaper::sample(ox + x, oy + y));
        self.last_size = (w, h);
        present(self.hwnd, &c, rc.left, rc.top);
    }

    // ------------------------------------------------------------ Maus

    fn cursor_inside(&self) -> bool {
        unsafe {
            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            let b = self.body_rect();
            let grip = (5.0 * self.metrics().s) as i32;
            let inb = pt.x >= b.left - grip && pt.x < b.right + grip && pt.y >= b.top - grip && pt.y < b.bottom + grip;
            if !inb {
                return false;
            }
            let w = WindowFromPoint(pt);
            !w.is_null() && GetAncestor(w, GA_ROOT) == self.hwnd
        }
    }

    /// Maus ist (wieder) über dem Bereich.
    fn on_enter(&mut self) {
        unsafe {
            KillTimer(self.hwnd, TIMER_AUTOROLL);
            SetTimer(self.hwnd, TIMER_HOVER, 100, None);
        }
        if !self.inside {
            self.inside = true;
            if self.auto_rolled {
                self.auto_rolled = false;
                self.apply_geometry();
            } else {
                request_render_soon(self);
            }
        }
    }

    fn on_hover_tick(&mut self) {
        if self.dragging || self.cursor_inside() {
            return;
        }
        unsafe { KillTimer(self.hwnd, TIMER_HOVER) };
        self.inside = false;
        self.hover = None;
        request_render_soon(self);
        if self.beh.autoroll && !self.cfg.rolled {
            unsafe { SetTimer(self.hwnd, TIMER_AUTOROLL, AUTOROLL_DELAY_MS, None) };
        }
    }

    fn on_autoroll(&mut self) {
        unsafe { KillTimer(self.hwnd, TIMER_AUTOROLL) };
        if !self.inside && self.beh.autoroll && !self.cfg.rolled && !self.auto_rolled {
            self.store_rect();
            self.auto_rolled = true;
            self.apply_geometry();
        }
    }
}

/// Innerhalb von `with_app` darf nicht direkt per Nachricht gezeichnet werden –
/// dann Flag setzen und Nachricht posten.
fn request_render_soon(f: &mut Fence) {
    if !std::mem::replace(&mut f.render_pending, true) {
        unsafe { PostMessageW(f.hwnd, WM_RENDER, 0, 0) };
    }
}

impl Drop for Fence {
    fn drop(&mut self) {
        self.close_watch();
        unsafe { DestroyWindow(self.hwnd) };
    }
}

// ---------------------------------------------------------------- Einrasten

/// Rechtecke, an denen ein Bereich einrastet: andere Bereiche und Arbeitsflächen.
fn snap_rects(hwnd: HWND) -> (Vec<RECT>, Vec<RECT>) {
    let others = with_app(|a| a.fences.iter().filter(|f| f.hwnd != hwnd && unsafe { IsWindowVisible(f.hwnd) } != 0).map(|f| f.body_rect()).collect())
        .unwrap_or_default();
    (others, crate::work_areas())
}

fn near(a0: i32, a1: i32, b0: i32, b1: i32, d: i32) -> bool {
    a0 < b1 + d && b0 < a1 + d
}

/// Bestes Einrasten für eine Kante: (neuer Wert, Abstand).
fn best(v: i32, cands: impl Iterator<Item = i32>, thr: i32) -> Option<i32> {
    cands.filter(|c| (c - v).abs() <= thr).min_by_key(|c| (c - v).abs())
}

fn snap_move(hwnd: HWND, r: &mut RECT, margin: i32, s: f32) {
    let gap = (10.0 * s).round() as i32;
    let thr = (14.0 * s).round() as i32;
    let (others, works) = snap_rects(hwnd);
    let b = RECT { left: r.left + margin, top: r.top + margin, right: r.right - margin, bottom: r.bottom - margin };
    let (w, h) = (b.right - b.left, b.bottom - b.top);
    let xs = others
        .iter()
        .filter(|o| near(b.top, b.bottom, o.top, o.bottom, gap + thr))
        .flat_map(|o| [o.left - gap - w, o.right + gap, o.left, o.right - w])
        .chain(works.iter().flat_map(|wa| [wa.left + gap, wa.right - gap - w]));
    let ys = others
        .iter()
        .filter(|o| near(b.left, b.right, o.left, o.right, gap + thr))
        .flat_map(|o| [o.top - gap - h, o.bottom + gap, o.top, o.bottom - h])
        .chain(works.iter().flat_map(|wa| [wa.top + gap, wa.bottom - gap - h]));
    let xs: Vec<i32> = xs.collect();
    let ys: Vec<i32> = ys.collect();
    if let Some(nx) = best(b.left, xs.into_iter(), thr) {
        r.left = nx - margin;
        r.right = r.left + w + 2 * margin;
    }
    if let Some(ny) = best(b.top, ys.into_iter(), thr) {
        r.top = ny - margin;
        r.bottom = r.top + h + 2 * margin;
    }
}

fn snap_size(hwnd: HWND, edge: u32, r: &mut RECT, margin: i32, s: f32) {
    let gap = (10.0 * s).round() as i32;
    let thr = (14.0 * s).round() as i32;
    let (others, works) = snap_rects(hwnd);
    let b = RECT { left: r.left + margin, top: r.top + margin, right: r.right - margin, bottom: r.bottom - margin };
    let vert: Vec<&RECT> = others.iter().filter(|o| near(b.top, b.bottom, o.top, o.bottom, gap + thr)).collect();
    let horiz: Vec<&RECT> = others.iter().filter(|o| near(b.left, b.right, o.left, o.right, gap + thr)).collect();
    let (left, right, top, bottom) = match edge {
        WMSZ_LEFT => (true, false, false, false),
        WMSZ_RIGHT => (false, true, false, false),
        WMSZ_TOP => (false, false, true, false),
        WMSZ_BOTTOM => (false, false, false, true),
        WMSZ_TOPLEFT => (true, false, true, false),
        WMSZ_TOPRIGHT => (false, true, true, false),
        WMSZ_BOTTOMLEFT => (true, false, false, true),
        WMSZ_BOTTOMRIGHT => (false, true, false, true),
        _ => return,
    };
    if right {
        let c = vert.iter().flat_map(|o| [o.left - gap, o.right]).chain(works.iter().map(|w| w.right - gap));
        if let Some(v) = best(b.right, c, thr) {
            r.right = v + margin;
        }
    }
    if left {
        let c = vert.iter().flat_map(|o| [o.right + gap, o.left]).chain(works.iter().map(|w| w.left + gap));
        if let Some(v) = best(b.left, c, thr) {
            r.left = v - margin;
        }
    }
    if bottom {
        let c = horiz.iter().flat_map(|o| [o.top - gap, o.bottom]).chain(works.iter().map(|w| w.bottom - gap));
        if let Some(v) = best(b.bottom, c, thr) {
            r.bottom = v + margin;
        }
    }
    if top {
        let c = horiz.iter().flat_map(|o| [o.bottom + gap, o.top]).chain(works.iter().map(|w| w.top + gap));
        if let Some(v) = best(b.top, c, thr) {
            r.top = v - margin;
        }
    }
}

// ---------------------------------------------------------------- Ordner einlesen

/// Unicode-Zeichen, mit denen sich Dateiendungen optisch fälschen lassen
/// ("rechnung\u{202E}fdp.exe" sieht aus wie "rechnungexe.pdf").
fn is_spoof_char(c: u16) -> bool {
    matches!(c, 0x200E | 0x200F | 0x061C | 0x202A..=0x202E | 0x2066..=0x2069)
}

fn ends_with_ci(name: &[u16], ext: &str) -> bool {
    let e: Vec<u16> = ext.encode_utf16().collect();
    name.len() > e.len()
        && name[name.len() - e.len()..]
            .iter()
            .zip(&e)
            .all(|(a, b)| (*a as u8 as char).eq_ignore_ascii_case(&(*b as u8 as char)) && *a < 128)
}

/// Anzeigename: Verknüpfungsendungen weg (wie auf dem Desktop), alle anderen
/// Endungen bleiben sichtbar. Steuerzeichen werden sichtbar ersetzt.
fn display_name(name: &[u16], is_dir: bool) -> (Vec<u16>, bool) {
    let mut n = name;
    if !is_dir {
        for ext in [".lnk", ".url"] {
            if ends_with_ci(n, ext) {
                n = &n[..n.len() - ext.len()];
                break;
            }
        }
    }
    let suspicious = n.iter().any(|&c| is_spoof_char(c));
    let mut out: Vec<u16> = n.iter().map(|&c| if is_spoof_char(c) { 0xFFFD } else { c }).collect();
    out.push(0);
    (out, suspicious)
}

fn new_item(name: Vec<u16>, path: Vec<u16>, from_web: bool, suspicious: bool, is_more: bool) -> Item {
    Item { name, path, from_web, suspicious, is_more, icon: None, label: None, label_shadow: None, loaded: false }
}

fn scan(folder: &str) -> Result<(Vec<Item>, usize), &'static str> {
    if !config::folder_allowed(folder) {
        return Err(tr!("Dieser Pfad ist nicht erlaubt", "This path is not allowed"));
    }
    let attrs = unsafe { GetFileAttributesW(wide(folder).as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES || attrs & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(tr!("Ordner nicht gefunden", "Folder not found"));
    }
    let base: Vec<u16> = folder.trim_end_matches('\\').encode_utf16().collect();
    let mut pattern = base.clone();
    pattern.extend("\\*".encode_utf16());
    pattern.push(0);

    let mut raw: Vec<(Vec<u16>, bool)> = Vec::new();
    unsafe {
        let mut data: WIN32_FIND_DATAW = zeroed();
        let h = FindFirstFileExW(
            pattern.as_ptr(),
            FindExInfoBasic,
            &mut data as *mut _ as _,
            FindExSearchNameMatch,
            null(),
            FIND_FIRST_EX_LARGE_FETCH,
        );
        if h == INVALID_HANDLE_VALUE {
            return if GetLastError() == ERROR_FILE_NOT_FOUND { Ok((Vec::new(), 0)) } else { Err(tr!("Kein Zugriff auf den Ordner", "No access to the folder")) };
        }
        loop {
            let name = trim_nul(&data.cFileName);
            let dots = name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16];
            // Versteckte und Systemdateien (z. B. desktop.ini) wie im Explorer ausblenden
            if !dots && data.dwFileAttributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) == 0 {
                let mut n = name.to_vec();
                n.push(0);
                raw.push((n, data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0));
                if raw.len() >= MAX_SCAN {
                    break;
                }
            }
            if FindNextFileW(h, &mut data) == 0 {
                break;
            }
        }
        FindClose(h);
    }
    // Ordner zuerst, dann "natürlich" sortiert wie im Explorer (Datei2 vor Datei10)
    raw.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| unsafe { StrCmpLogicalW(a.0.as_ptr(), b.0.as_ptr()) }.cmp(&0)));

    let total = raw.len();
    let mut items = Vec::with_capacity(total.min(MAX_ITEMS + 1));
    for (name, is_dir) in raw.into_iter().take(MAX_ITEMS) {
        let mut path = base.clone();
        path.push(b'\\' as u16);
        path.extend_from_slice(&name); // enthält schon die 0
        items.push(make_item(path, is_dir));
    }
    if total > MAX_ITEMS {
        let mut path = base.clone();
        path.push(0);
        items.push(new_item(wide(&trf!("+{} weitere – Ordner öffnen", "+{} more – open folder", total - MAX_ITEMS)), path, false, false, true));
    }
    Ok((items, total))
}

fn make_item(path: Vec<u16>, is_dir: bool) -> Item {
    let p = trim_nul(&path);
    let name_start = p.iter().rposition(|&c| c == b'\\' as u16).map_or(0, |i| i + 1);
    let (display, suspicious) = display_name(&p[name_start..], is_dir);
    let web = !is_dir && has_mark_of_web(&path);
    new_item(display, path, web, suspicious, false)
}

/// Desktop-Bereich: Symbole in gespeicherter Reihenfolge. Nicht mehr
/// vorhandene Dateien werden aus der Liste entfernt.
fn scan_list(list: &mut Vec<String>) -> Vec<Item> {
    let mut items = Vec::with_capacity(list.len());
    list.retain(|p| {
        let w = wide(p);
        let attrs = unsafe { GetFileAttributesW(w.as_ptr()) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            return false;
        }
        items.push(make_item(w, attrs & FILE_ATTRIBUTE_DIRECTORY != 0));
        true
    });
    items
}

/// Prüft, ob der Datenstrom "Zone.Identifier" existiert (Download-Markierung von Windows).
fn has_mark_of_web(path: &[u16]) -> bool {
    let mut p = trim_nul(path).to_vec();
    p.extend(":Zone.Identifier".encode_utf16());
    p.push(0);
    unsafe { GetFileAttributesW(p.as_ptr()) != INVALID_FILE_ATTRIBUTES }
}

// ---------------------------------------------------------------- Fensterprozedur

fn with_fence<R>(hwnd: HWND, f: impl FnOnce(&mut Fence) -> R) -> Option<R> {
    with_app(|a| a.fences.iter_mut().find(|x| x.hwnd == hwnd).map(f)).flatten()
}

fn toggle_roll_and_save(hwnd: HWND) {
    with_app(|a| {
        if let Some(f) = a.fences.iter_mut().find(|f| f.hwnd == hwnd) {
            f.toggle_roll();
        }
        a.save();
    });
}

struct ItemInfo {
    path: Vec<u16>,
    is_more: bool,
    from_web: bool,
    suspicious: bool,
    desktop: bool,
}

fn path_string(path: &[u16]) -> String {
    String::from_utf16_lossy(trim_nul(path))
}

fn screen_to_window(hwnd: HWND, lp: LPARAM) -> (i32, i32) {
    let (sx, sy) = lparam_xy(lp);
    let mut rc: RECT = unsafe { zeroed() };
    unsafe { GetWindowRect(hwnd, &mut rc) };
    (sx - rc.left, sy - rc.top)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => return 1,
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_PAINT => {
            // Inhalt kommt per UpdateLayeredWindow; nur bestätigen
            let mut ps: PAINTSTRUCT = zeroed();
            BeginPaint(hwnd, &mut ps);
            EndPaint(hwnd, &ps);
            return 0;
        }
        WM_RENDER => {
            with_fence(hwnd, |f| f.render());
            return 0;
        }
        WM_NCHITTEST => {
            if let Some(r) = with_fence(hwnd, |f| f.hit_nc(lp)) {
                return r;
            }
        }
        WM_WINDOWPOSCHANGING => {
            // Immer ganz unten bleiben (direkt über dem Desktop) – außer beim "Desktop anzeigen".
            let pos = &mut *(lp as *mut WINDOWPOS);
            if pos.flags & SWP_NOZORDER == 0 && with_app(|a| a.raised) == Some(false) {
                pos.hwndInsertAfter = HWND_BOTTOM;
            }
        }
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lp as *mut MINMAXINFO);
            if let Some((m, rolled)) = with_fence(hwnd, |f| (f.metrics(), f.rolled())) {
                let extra = 2 * m.margin;
                mmi.ptMinTrackSize.x = m.cell_w + 2 * m.pad + extra;
                mmi.ptMinTrackSize.y = if rolled { m.header + extra } else { m.header + m.cell_h / 2 + extra };
                if rolled {
                    mmi.ptMaxTrackSize.y = m.header + extra;
                }
            }
            return 0;
        }
        WM_MOVING => {
            let r = &mut *(lp as *mut RECT);
            if let Some((true, margin, s)) = with_fence(hwnd, |f| (f.beh.snap, f.metrics().margin, f.metrics().s)) {
                snap_move(hwnd, r, margin, s);
            }
            return 1;
        }
        WM_SIZING => {
            let r = &mut *(lp as *mut RECT);
            if let Some((true, margin, s)) = with_fence(hwnd, |f| (f.beh.snap, f.metrics().margin, f.metrics().s)) {
                snap_size(hwnd, wp as u32, r, margin, s);
            }
            return 1;
        }
        WM_SIZE => {
            let size = ((lp & 0xffff) as i32, ((lp >> 16) & 0xffff) as i32);
            with_fence(hwnd, |f| {
                if size != f.last_size {
                    f.clamp_scroll();
                    f.render();
                }
            });
            return 0;
        }
        WM_EXITSIZEMOVE => {
            with_app(|a| {
                if let Some(f) = a.fences.iter_mut().find(|f| f.hwnd == hwnd) {
                    f.store_rect();
                }
                a.save();
            });
            return 0;
        }
        WM_DPICHANGED => {
            let r = *(lp as *const RECT);
            let new_dpi = (wp & 0xffff) as i32;
            with_fence(hwnd, |f| {
                let old = look::metrics(&f.style, dpi_of(hwnd)).s;
                let scale = new_dpi as f32 / 96.0 / old;
                f.cfg.w = (f.cfg.w as f32 * scale).round() as i32;
                f.cfg.h = (f.cfg.h as f32 * scale).round() as i32;
                // DPI gilt erst nach dem Verschieben: Fenster setzen, dann neu berechnen
                SetWindowPos(hwnd, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                let m = f.metrics();
                f.cfg.x = r.left + m.margin;
                f.cfg.y = r.top + m.margin;
                f.apply_geometry();
            });
            return 0;
        }
        WM_TIMER => {
            match wp {
                TIMER_RESCAN => {
                    KillTimer(hwnd, TIMER_RESCAN);
                    with_app(|a| {
                        let changed = a.fences.iter_mut().find(|f| f.hwnd == hwnd).is_some_and(|f| f.rescan());
                        if changed {
                            a.save();
                        }
                    });
                }
                TIMER_HOVER => {
                    with_fence(hwnd, |f| f.on_hover_tick());
                }
                TIMER_AUTOROLL => {
                    with_fence(hwnd, |f| f.on_autoroll());
                }
                _ => {}
            }
            return 0;
        }
        WM_DROPFILES => {
            // Symbole aus dem Explorer/vom Desktop wurden hineingezogen
            let hdrop = wp as HDROP;
            let n = DragQueryFileW(hdrop, u32::MAX, null_mut(), 0).min(config::MAX_DESKTOP_ITEMS as u32);
            let mut paths = Vec::new();
            for i in 0..n {
                let mut buf = vec![0u16; config::MAX_PATH_CHARS + 1];
                let len = DragQueryFileW(hdrop, i, buf.as_mut_ptr(), buf.len() as u32) as usize;
                if len > 0 && len < buf.len() {
                    paths.push(String::from_utf16_lossy(&buf[..len]));
                }
            }
            DragFinish(hdrop);
            crate::drop_files(hwnd, paths);
            return 0;
        }
        WM_NCMOUSEMOVE => {
            with_fence(hwnd, |f| {
                f.on_enter();
                if f.hover.take().is_some() {
                    request_render_soon(f);
                }
            });
        }
        WM_MOUSEMOVE => {
            let (x, y) = lparam_xy(lp);
            let dragging = with_fence(hwnd, |f| {
                f.on_enter();
                if let Some((_, px, py)) = f.press {
                    if !f.dragging
                        && ((x - px).abs() > GetSystemMetrics(SM_CXDRAG) || (y - py).abs() > GetSystemMetrics(SM_CYDRAG))
                    {
                        f.dragging = true;
                    }
                }
                let h = if f.dragging { f.hover } else { f.hit(x, y) };
                if h != f.hover {
                    f.hover = h;
                    request_render_soon(f);
                }
                f.dragging
            });
            if dragging == Some(true) {
                let ok = crate::drag_target(hwnd).is_some();
                SetCursor(LoadCursorW(null_mut(), if ok { IDC_HAND } else { IDC_NO }));
            }
            return 0;
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) & 0xffff) as u16 as i16 as i32;
            with_fence(hwnd, |f| {
                let (m, l) = f.layout();
                let old = f.scroll;
                f.scroll = (f.scroll - delta * m.cell_h / 2 / 120).clamp(0, l.max_scroll());
                if f.scroll != old {
                    request_render_soon(f);
                }
            });
            return 0;
        }
        WM_LBUTTONDOWN => {
            let (x, y) = lparam_xy(lp);
            let capture = with_fence(hwnd, |f| {
                f.selected = f.hit(x, y);
                request_render_soon(f);
                // Nur Symbole aus Desktop-Bereichen lassen sich herausziehen
                f.press = f.selected.filter(|_| f.is_desktop()).map(|i| (i, x, y));
                f.dragging = false;
                f.press.is_some()
            });
            if capture == Some(true) {
                SetCapture(hwnd);
            }
            return 0;
        }
        WM_LBUTTONUP => {
            let drag = with_fence(hwnd, |f| {
                // Index absichern: die Liste kann sich zwischendurch geändert haben
                let d = if f.dragging { f.press.and_then(|(i, ..)| f.items.get(i)).map(|it| path_string(&it.path)) } else { None };
                f.press = None;
                f.dragging = false;
                d
            })
            .flatten();
            ReleaseCapture();
            if let Some(path) = drag {
                if let Some(target) = crate::drag_target(hwnd) {
                    crate::move_item(hwnd, &path, target);
                }
            }
            return 0;
        }
        WM_CAPTURECHANGED => {
            with_fence(hwnd, |f| {
                f.press = None;
                f.dragging = false;
            });
            return 0;
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = lparam_xy(lp);
            // Erst Pfad kopieren, dann außerhalb des App-Zustands öffnen
            let target = with_fence(hwnd, |f| {
                if f.in_header(x, y) {
                    return Err(());
                }
                Ok(f.hit(x, y).and_then(|i| f.items.get(i)).map(|it| (it.path.clone(), it.suspicious)))
            });
            match target {
                Some(Ok(Some((path, suspicious)))) => open_checked(&path, suspicious),
                Some(Err(())) => toggle_roll_and_save(hwnd),
                _ => {}
            }
            return 0;
        }
        WM_RBUTTONUP => {
            let (x, y) = lparam_xy(lp);
            let info = with_fence(hwnd, |f| {
                let i = f.hit(x, y)?;
                f.selected = Some(i);
                request_render_soon(f);
                let it = f.items.get(i)?;
                Some(ItemInfo {
                    path: it.path.clone(),
                    is_more: it.is_more,
                    from_web: it.from_web,
                    suspicious: it.suspicious,
                    desktop: f.is_desktop(),
                })
            })
            .flatten();
            match info {
                Some(info) => item_menu(hwnd, info),
                None => header_menu(hwnd),
            }
            return 0;
        }
        WM_NCLBUTTONDBLCLK if wp == HTCAPTION as usize => {
            let (x, y) = screen_to_window(hwnd, lp);
            if with_fence(hwnd, |f| f.in_header(x, y)) == Some(true) {
                toggle_roll_and_save(hwnd);
            }
            return 0;
        }
        WM_NCRBUTTONUP if wp == HTCAPTION as usize => {
            header_menu(hwnd);
            return 0;
        }
        WM_NCRBUTTONDOWN | WM_NCLBUTTONDOWN if wp == HTNOWHERE as usize => return 0,
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

fn open_checked(path: &[u16], suspicious: bool) {
    let owner = with_app(|a| a.tray).unwrap_or(null_mut());
    if !suspicious
        || shell::confirm(
            owner,
            tr!("Der Dateiname enthält versteckte Steuerzeichen, mit denen sich z. B. eine .exe als PDF tarnen kann.\n\nTrotzdem öffnen?", "The file name contains hidden control characters that can e.g. disguise an .exe as a PDF.\n\nOpen anyway?"),
        )
    {
        shell::open(path);
    }
}

fn item_menu(hwnd: HWND, info: ItemInfo) {
    let owner = with_app(|a| a.tray).unwrap_or(null_mut());
    let menu = Menu::new();
    if info.suspicious {
        menu.flags(0, tr!("⚠ Verdächtiger Dateiname (versteckte Steuerzeichen)", "⚠ Suspicious file name (hidden control characters)"), MF_STRING | MF_GRAYED);
        menu.sep();
    } else if info.from_web {
        menu.flags(0, tr!("Aus dem Internet heruntergeladen", "Downloaded from the internet"), MF_STRING | MF_GRAYED);
        menu.sep();
    }
    menu.flags(1, tr!("Öffnen", "Open"), MF_STRING | MF_DEFAULT);
    if info.desktop {
        menu.item(4, tr!("Zurück auf den Desktop", "Back to the desktop"));
    } else if !info.is_more {
        menu.item(2, tr!("Im Explorer anzeigen", "Show in Explorer"));
    }
    if !info.is_more {
        menu.item(5, tr!("Wer sperrt das? …", "Who is locking this? …"));
        menu.item(3, tr!("Eigenschaften", "Properties"));
    }
    match menu.show(owner) {
        5 => crate::settings::open_locks(Some(path_string(&info.path))),
        1 => open_checked(&info.path, info.suspicious),
        2 => shell::show_in_explorer(&info.path),
        3 => shell::properties(&info.path),
        4 => crate::move_item(hwnd, &path_string(&info.path), crate::DragTarget::Desktop),
        _ => {}
    }
}

fn header_menu(hwnd: HWND) {
    let Some((owner, rolled, folder, name, lock)) = with_app(|a| {
        let lock = a.settings.behavior.lock;
        a.fences.iter().find(|f| f.hwnd == hwnd).map(|f| {
            let folder = match &f.cfg.kind {
                Kind::Folder(p) => Some(p.clone()),
                Kind::Desktop(_) => None,
            };
            (a.tray, f.cfg.rolled, folder, f.title.clone(), lock)
        })
    })
    .flatten() else {
        return;
    };
    let menu = Menu::new();
    menu.item(1, if rolled { tr!("Ausrollen", "Unroll") } else { tr!("Einrollen", "Roll up") });
    menu.item(6, tr!("Umbenennen …", "Rename …"));
    menu.item(8, tr!("Darstellung …", "Appearance …"));
    if folder.is_some() {
        menu.sep();
        menu.item(2, tr!("Ordner öffnen", "Open folder"));
        menu.item(3, tr!("Anderen Ordner wählen …", "Choose another folder …"));
    }
    menu.sep();
    menu.item(4, tr!("Neuer Bereich …", "New area …"));
    menu.item(7, tr!("Neuer Ordner-Bereich …", "New folder area …"));
    menu.flags(10, tr!("Position und Größe sperren", "Lock position and size"), MF_STRING | if lock { MF_CHECKED } else { MF_UNCHECKED });
    menu.item(9, tr!("Einstellungen …", "Settings …"));
    menu.sep();
    menu.item(5, tr!("Diesen Bereich entfernen", "Remove this area"));
    match menu.show(owner) {
        1 => toggle_roll_and_save(hwnd),
        2 => {
            if let Some(folder) = folder {
                shell::open(&wide(&folder));
            }
        }
        3 => {
            if let Some(new) = crate::pick_folder(owner) {
                with_app(|a| {
                    if let Some(f) = a.fences.iter_mut().find(|f| f.hwnd == hwnd) {
                        f.set_folder(new);
                    }
                    a.save();
                });
            }
        }
        4 => crate::new_desktop_fence(),
        7 => crate::new_folder_fence(),
        6 => crate::rename_fence(hwnd, &name),
        8 => crate::settings::open(crate::settings::Page::Look, Some(hwnd)),
        9 => crate::settings::open(crate::settings::Page::Look, None),
        10 => {
            with_app(|a| {
                let mut b = a.settings.behavior;
                b.lock = !b.lock;
                a.set_behavior(b);
            });
            crate::settings::refresh();
        }
        5 => crate::confirm_remove_fence(hwnd),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn spoof_detection() {
        let n: Vec<u16> = "rechnung\u{202E}fdp.exe".encode_utf16().collect();
        let (d, s) = display_name(&n, false);
        assert!(s);
        assert!(d.contains(&0xFFFD));
        let n: Vec<u16> = "Firefox.lnk".encode_utf16().collect();
        assert_eq!(String::from_utf16_lossy(trim_nul(&display_name(&n, false).0)), "Firefox");
    }
}
