//! Einstellungsfenster: selbst gezeichnet, im Stil von BitCubby.
//! Jedes Programm zeigt nur seine eigenen Seiten (`gehoert_hierher`).

use std::cell::RefCell;
use std::sync::Mutex;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::config::Kind;
use crate::gfx::{Canvas, RectF, RectI, Rgba};
use crate::look::{self, Frame, ItemVis};
use crate::produkt::{CLIPS, DESK, TOOLS, ZENTRALE};
use crate::style::*;
use crate::text::{self, Spec, Weight};
use crate::util::{lparam_xy, wide};
use crate::{autostart, locks, shell, with_app};

const CLASS: &str = "Bitwedel.BitCubby.Settings";
/// Mindest- und Startgröße des Fensters (logische Pixel); es lässt sich größer ziehen.
const MIN_W: f32 = 920.0;
const MIN_H: f32 = 640.0;
/// Zuletzt benutzte Größe (logisch, 0 = Startgröße) – nur für diese Sitzung
static LAST_SIZE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const SIDEBAR: f32 = 212.0;
pub(crate) const CX: f32 = SIDEBAR + 34.0;

pub(crate) const C_BG: Rgba = Rgba::hex(0x1A1A1E, 255);
const C_SIDE: Rgba = Rgba::hex(0x141417, 255);
pub(crate) const C_CARD: Rgba = Rgba::hex(0x232328, 255);
pub(crate) const C_FG: Rgba = Rgba::hex(0xF1EFEA, 255);
pub(crate) const C_MUTED: Rgba = Rgba::hex(0xF1EFEA, 140);
pub(crate) const C_FAINT: Rgba = Rgba::hex(0xF1EFEA, 80);
pub(crate) const C_LINE: Rgba = Rgba::new(255, 255, 255, 16);
pub(crate) const C_DANGER: Rgba = Rgba::hex(0xE0907A, 255);
pub(crate) const C_OK: Rgba = Rgba::hex(0x8CC5A1, 255);
pub(crate) const C_WARN: Rgba = Rgba::hex(0xE0B36A, 255);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Module,
    Look,
    Behavior,
    Areas,
    Display,
    Locks,
    Disk,
    Startup,
    Hardware,
    Clips,
    Library,
    Security,
    About,
}

/// Seitenleiste: Texte (Deutsch, Englisch)
const PAGES: [(Page, &str, &str); 13] = [
    (Page::Module, "Module", "Modules"),
    (Page::Library, "Meine Clips", "My clips"),
    (Page::Clips, "Clip-Einstellungen", "Clip settings"),
    (Page::Areas, "Bereiche", "Areas"),
    (Page::Look, "Aussehen", "Appearance"),
    (Page::Behavior, "Verhalten", "Behavior"),
    (Page::Display, "Monitor & Ton", "Display & sound"),
    (Page::Locks, "Gesperrte Dateien", "Locked files"),
    (Page::Disk, "Speicherplatz", "Disk usage"),
    (Page::Startup, "Autostart", "Startup apps"),
    (Page::Hardware, "Hardware", "Hardware"),
    (Page::Security, "Sicherheit", "Security"),
    (Page::About, "Über", "About"),
];

/// Gehört die Seite zu diesem Programm?
fn gehoert_hierher(p: Page) -> bool {
    match p {
        Page::Module | Page::Security => ZENTRALE,
        Page::Library | Page::Clips => CLIPS,
        Page::Areas | Page::Look | Page::Behavior => DESK,
        Page::Display | Page::Locks | Page::Disk | Page::Startup | Page::Hardware => TOOLS,
        Page::About => true,
    }
}

fn page_title(page: Page) -> &'static str {
    PAGES.iter().find(|x| x.0 == page).map_or("", |x| tr!(x.1, x.2))
}


/// Ergebnisse der Hintergrund-Aufgaben (Sperren suchen).
enum Bg {
    Locks(u64, Result<locks::Report, String>),
}

static INBOX: Mutex<Vec<Bg>> = Mutex::new(Vec::new());
const WM_BG: u32 = WM_APP + 40;
const TIMER_BUSY: usize = 7;

/// Startet `f` in einem eigenen Thread; das Ergebnis landet über WM_BG im Fenster.
fn spawn_bg(hwnd: HWND, f: impl FnOnce() -> Bg + Send + 'static) {
    let h = hwnd as usize;
    std::thread::spawn(move || {
        let r = f();
        if let Ok(mut q) = INBOX.lock() {
            q.push(r);
        }
        unsafe { PostMessageW(h as HWND, WM_BG, 0, 0) };
    });
}

/// Daten der Seite „Gesperrte Dateien“.
#[derive(Default)]
struct Tools {
    locks_path: Option<String>,
    locks_busy: bool,
    locks_gen: u64,
    locks: Option<Result<locks::Report, String>>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Act {
    Tool(crate::tools::T),
    Modul(usize, crate::modul::MAct),
    Nav(Page),
    Lang(u8),
    Close,
    Minimize,
    Maximize,
    ScopeOne(bool),
    Theme(Theme),
    Opacity,
    Radius,
    Blur,
    Shadow,
    Title(TitleMode),
    Align(Align),
    Icon(IconSize),
    Accent(u32),
    ResetPreset,
    RemoveOverride,
    Lock,
    Snap,
    Autoroll,
    Autostart,
    CtxMenu,
    MarkWeb,
    MarkSpoof,
    OpenCfgDir,
    NewArea,
    NewFolderArea,
    AreaLook(HWND),
    AreaRename(HWND),
    AreaRemove(HWND),
    Quit,
    LocksMenu,
    AreasOn,
    LocksPick,
    LocksRecheck,
    LocksEnd(u32),
    LocksShow(u32),
    LocksResmon,
}

impl Act {
    fn is_slider(self) -> bool {
        match self {
            Act::Tool(t) => crate::tools::is_slider(t),
            _ => matches!(self, Act::Opacity | Act::Radius),
        }
    }
}

struct AreaInfo {
    hwnd: HWND,
    title: String,
    count: usize,
    folder: Option<String>,
    custom: bool,
}

/// Schnappschuss der Daten, die das Fenster anzeigt.
struct Model {
    global: Style,
    beh: Behavior,
    /// Bereich, für den "Nur dieser Bereich" angeboten wird
    target: Option<(HWND, String, Option<Style>)>,
    areas: Vec<AreaInfo>,
    autostart: bool,
    ctxmenu: bool,
    locks_menu: bool,
    /// Beispielsymbole für die Vorschau: (Pfad, Beschriftung)
    samples: Vec<(Vec<u16>, String)>,
}

struct State {
    hwnd: HWND,
    page: Page,
    target: Option<HWND>,
    scope_one: bool,
    model: Option<Model>,
    regions: Vec<(RectI, Act)>,
    hot: Option<Act>,
    press: Option<Act>,
    /// Slider, der gerade gezogen wird, mit seiner Spur
    drag: Option<(Act, RectI)>,
    scroll: i32,
    scroll_max: i32,
    tools: Tools,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|c| match c.try_borrow_mut() {
        Ok(mut g) => g.as_mut().map(f),
        Err(_) => None,
    })
}

/// Fenster öffnen bzw. nach vorne holen. `target` = Bereich, aus dem es geöffnet wurde.
pub fn open(page: Page, target: Option<HWND>) {
    let existing = with_state(|s| {
        s.page = page;
        if target.is_some() {
            s.target = target;
            s.scope_one = true;
        } else if page == Page::Look {
            s.scope_one = false;
        }
        s.scroll = 0;
        s.hwnd
    });
    if let Some(h) = existing {
        refresh();
        unsafe {
            ShowWindow(h, SW_RESTORE);
            SetForegroundWindow(h);
        }
        page_opened(page);
        return;
    }
    let hwnd = create_window();
    if hwnd.is_null() {
        return;
    }
    STATE.with(|c| {
        *c.borrow_mut() = Some(State {
            hwnd,
            page,
            target,
            scope_one: target.is_some(),
            model: None,
            regions: Vec::new(),
            hot: None,
            press: None,
            drag: None,
            scroll: 0,
            scroll_max: 0,
            tools: Tools::default(),
        })
    });
    refresh();
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
    page_opened(page);
}

/// „Gesperrte Dateien“ öffnen und – mit Pfad – sofort suchen.
pub fn open_locks(path: Option<String>) {
    open(Page::Locks, None);
    if let Some(p) = path {
        start_locks(Some(p));
    }
}

fn start_locks(path: Option<String>) {
    let Some((hwnd, path, gen)) = with_state(|s| {
        if let Some(p) = path {
            s.tools.locks_path = Some(p);
        }
        let p = s.tools.locks_path.clone()?;
        s.tools.locks_gen += 1;
        s.tools.locks_busy = true;
        s.tools.locks = None;
        s.scroll = 0;
        Some((s.hwnd, p, s.tools.locks_gen))
    })
    .flatten() else {
        return;
    };
    unsafe { InvalidateRect(hwnd, null(), 0) };
    spawn_bg(hwnd, move || Bg::Locks(gen, locks::find(&path)));
}

/// Beim Aufrufen einer Seite
fn page_opened(page: Page) {
    crate::tools::opened(page);
}

fn take_inbox() {
    let items: Vec<Bg> = INBOX.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default();
    with_state(|s| {
        for b in items {
            match b {
                Bg::Locks(gen, r) if gen == s.tools.locks_gen => {
                    s.tools.locks_busy = false;
                    s.tools.locks = Some(r);
                }
                Bg::Locks(..) => {}
            }
        }
        unsafe { InvalidateRect(s.hwnd, null(), 0) };
    });
}

/// Daten neu einlesen und neu zeichnen (nach Änderungen von außen).
/// Nur neu zeichnen (z. B. nach einer Hintergrund-Aufgabe).
/// Ist das Fenster offen und zeigt diese Seite?
pub fn is_open_on(page: Page) -> bool {
    with_state(|s| s.page == page).unwrap_or(false)
}

pub fn invalidate() {
    if let Some(h) = with_state(|s| s.hwnd) {
        unsafe { InvalidateRect(h, null(), 0) };
    }
}

pub fn refresh() {
    let Some((hwnd, target)) = with_state(|s| (s.hwnd, s.target)) else { return };
    let model = snapshot(target);
    with_state(|s| {
        // Bereich gelöscht? Dann nur noch "Alle Bereiche"
        if model.as_ref().is_some_and(|m| m.target.is_none()) {
            s.target = None;
            s.scope_one = false;
        }
        s.model = model;
    });
    unsafe { InvalidateRect(hwnd, null(), 0) };
}

fn snapshot(target: Option<HWND>) -> Option<Model> {
    let mut m = with_app(|a| {
        let areas = a
            .fences
            .iter()
            .map(|f| AreaInfo {
                hwnd: f.hwnd,
                title: f.title().to_string(),
                count: f.count(),
                folder: match &f.cfg.kind {
                    Kind::Folder(p) => Some(p.clone()),
                    Kind::Desktop(_) => None,
                },
                custom: f.cfg.style.is_some(),
            })
            .collect();
        let tf = target.and_then(|t| a.fences.iter().find(|f| f.hwnd == t));
        let samples_from = tf.or_else(|| a.fences.iter().find(|f| f.count() >= 3)).map(|f| f.sample_paths(6)).unwrap_or_default();
        Model {
            global: a.settings.style,
            beh: a.settings.behavior,
            target: tf.map(|f| (f.hwnd, f.title().to_string(), f.cfg.style)),
            areas,
            autostart: false,
            ctxmenu: false,
            locks_menu: false,
            samples: samples_from
                .into_iter()
                .map(|p| {
                    let s = String::from_utf16_lossy(crate::util::trim_nul(&p));
                    let name = s.rsplit('\\').next().unwrap_or("").to_string();
                    let name = name.strip_suffix(".lnk").or(name.strip_suffix(".url")).map(str::to_string).unwrap_or(name);
                    (p, name)
                })
                .collect(),
        }
    })?;
    m.autostart = autostart::is_enabled();
    m.ctxmenu = autostart::menu_enabled();
    m.locks_menu = autostart::locks_menu_enabled();
    if m.samples.len() < 3 {
        m.samples.clear();
        for (id, name) in [
            (&FOLDERID_Documents, tr!("Dokumente", "Documents")),
            (&FOLDERID_Downloads, "Downloads"),
            (&FOLDERID_Pictures, tr!("Bilder", "Pictures")),
            (&FOLDERID_Music, tr!("Musik", "Music")),
            (&FOLDERID_Videos, "Videos"),
            (&FOLDERID_Desktop, "Desktop"),
        ] {
            if let Some(p) = shell::known_folder(id) {
                m.samples.push((wide(&p), name.to_string()));
            }
        }
    }
    Some(m)
}

fn fenstertitel() -> String {
    trf!("{} – Einstellungen", "{} – Settings", crate::APP_NAME)
}

fn create_window() -> HWND {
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
        // Auf dem Bildschirm mit der Maus zentrieren
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(mon, &mut mi);
        let s = GetDpiForSystem() as f32 / 96.0;
        let (lw, lh) = last_size();
        let (w, h) = ((lw * s) as i32, (lh * s) as i32);
        let wa = mi.rcWork;
        let x = wa.left + ((wa.right - wa.left) - w) / 2;
        let y = wa.top + ((wa.bottom - wa.top) - h) / 2;
        let title = wide(&fenstertitel());
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_THICKFRAME,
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
            return hwnd;
        }
        // DPI des Zielmonitors kann von der System-DPI abweichen
        let ds = GetDpiForWindow(hwnd) as f32 / 96.0;
        if (ds - s).abs() > 0.01 {
            let (w, h) = ((lw * ds) as i32, (lh * ds) as i32);
            SetWindowPos(hwnd, null_mut(), wa.left + ((wa.right - wa.left) - w) / 2, wa.top + ((wa.bottom - wa.top) - h) / 2, w, h, SWP_NOZORDER);
        }
        shell::dwm_set(hwnd, shell::DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
        shell::dwm_set(hwnd, shell::DWMWA_WINDOW_CORNER_PREFERENCE, 2);
        shell::dwm_extend_frame(hwnd, 1);
        SetTimer(hwnd, TIMER_BUSY, 400, None);
        SetWindowPos(hwnd, null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
        hwnd
    }
}

// ---------------------------------------------------------------- Zeichnen

pub(crate) struct P {
    pub c: Canvas,
    pub s: f32,
    pub regions: Vec<(RectI, Act)>,
    pub hot: Option<Act>,
    pub accent: Rgba,
    /// Fenstergröße in logischen Pixeln
    pub w: f32,
    pub h: f32,
}

#[allow(dead_code)]
impl P {
    pub(crate) fn r(&self, x: f32, y: f32, w: f32, h: f32) -> RectI {
        let s = self.s;
        RectI::new((x * s).round() as i32, (y * s).round() as i32, (w * s).round() as i32, (h * s).round() as i32)
    }
    pub(crate) fn rf(&self, x: f32, y: f32, w: f32, h: f32) -> RectF {
        let s = self.s;
        RectF { x: x * s, y: y * s, w: w * s, h: h * s }
    }
    pub(crate) fn hot(&self, a: Act) -> bool {
        self.hot == Some(a)
    }
    pub(crate) fn region(&mut self, r: RectI, a: Act) {
        self.regions.push((r, a));
    }
    /// Text mit linker oberer Ecke bei (x, y) in logischen Pixeln; liefert die Breite (logisch).
    pub(crate) fn text(&mut self, t: &str, x: f32, y: f32, px: f32, w: Weight, col: Rgba, max_w: f32) -> f32 {
        let s = self.s;
        let Some(m) = text::render_str(t, Spec::line((px * s).round() as i32, w, (max_w * s) as i32)) else { return 0.0 };
        self.c.draw_mask(&m, (x * s).round() as i32, (y * s).round() as i32, col);
        m.w as f32 / s
    }
    /// Vertikal um `cy` zentrierter Text.
    pub(crate) fn text_c(&mut self, t: &str, x: f32, cy: f32, px: f32, w: Weight, col: Rgba, max_w: f32) -> f32 {
        let s = self.s;
        let Some(m) = text::render_str(t, Spec::line((px * s).round() as i32, w, (max_w * s) as i32)) else { return 0.0 };
        self.c.draw_mask(&m, (x * s).round() as i32, (cy * s).round() as i32 - m.h / 2, col);
        m.w as f32 / s
    }
    pub(crate) fn text_w(&self, t: &str, px: f32, w: Weight) -> f32 {
        text::render_str(t, Spec::line((px * self.s).round() as i32, w, (2000.0 * self.s) as i32)).map_or(0.0, |m| m.w as f32 / self.s)
    }
    /// Mehrzeiliger Text; liefert die Höhe (logisch).
    pub(crate) fn para(&mut self, t: &str, x: f32, y: f32, px: f32, col: Rgba, max_w: f32, lines: i32) -> f32 {
        let s = self.s;
        let spec = Spec { px: (px * s).round() as i32, weight: Weight::Normal, max_w: (max_w * s) as i32, lines, center: false };
        let Some(m) = text::render_str(t, spec) else { return 0.0 };
        self.c.draw_mask(&m, (x * s).round() as i32, (y * s).round() as i32, col);
        m.h as f32 / s
    }

    pub(crate) fn toggle(&mut self, x: f32, cy: f32, on: bool, enabled: bool, a: Act) {
        let (w, h) = (38.0, 22.0);
        let rf = self.rf(x, cy - h / 2.0, w, h);
        let hot = self.hot(a) && enabled;
        let mut track = if on { self.accent } else { Rgba::new(255, 255, 255, if hot { 52 } else { 36 }) };
        if !enabled {
            track = track.with_a(track.a / 3);
        }
        self.c.fill_rrect(rf, rf.h / 2.0, track);
        let kr = 8.0 * self.s;
        let kx = if on { rf.x + rf.w - rf.h / 2.0 } else { rf.x + rf.h / 2.0 };
        let knob = if on { Rgba::hex(0x1A1A1E, 255) } else { C_FG };
        self.c.fill_circle(kx, rf.y + rf.h / 2.0, kr, if enabled { knob } else { knob.with_a(90) });
        if enabled {
            let r = self.r(x - 4.0, cy - 15.0, w + 8.0, 30.0);
            self.region(r, a);
        }
    }

    pub(crate) fn seg(&mut self, x: f32, y: f32, w: f32, h: f32, opts: &[(&str, Act)], sel: usize) {
        let rf = self.rf(x, y, w, h);
        self.c.fill_rrect(rf, 8.0 * self.s, C_CARD);
        let n = opts.len() as f32;
        let sw = (w - 6.0) / n;
        for (i, (label, a)) in opts.iter().enumerate() {
            let sx = x + 3.0 + sw * i as f32;
            let r = self.rf(sx, y + 3.0, sw, h - 6.0);
            if i == sel {
                self.c.fill_rrect(r, 6.0 * self.s, Rgba::new(255, 255, 255, 30));
            } else if self.hot(*a) {
                self.c.fill_rrect(r, 6.0 * self.s, Rgba::new(255, 255, 255, 12));
            }
            let tw = self.text_w(label, 12.5, Weight::Normal);
            let col = if i == sel { C_FG } else { C_MUTED };
            self.text_c(label, sx + (sw - tw) / 2.0, y + h / 2.0, 12.5, if i == sel { Weight::Semi } else { Weight::Normal }, col, sw);
            let rr = self.r(sx, y, sw, h);
            self.region(rr, *a);
        }
    }

    pub(crate) fn slider(&mut self, x: f32, cy: f32, w: f32, frac: f32, enabled: bool, a: Act) {
        let s = self.s;
        let frac = frac.clamp(0.0, 1.0);
        let track = self.rf(x, cy - 2.0, w, 4.0);
        self.c.fill_rrect(track, 2.0 * s, Rgba::new(255, 255, 255, 30));
        let col = if enabled { self.accent } else { self.accent.with_a(70) };
        self.c.fill_rrect(RectF { w: track.w * frac, ..track }, 2.0 * s, col);
        let kx = track.x + track.w * frac;
        let hot = self.hot(a) && enabled;
        if hot {
            self.c.fill_circle(kx, cy * s, 13.0 * s, self.accent.with_a(40));
        }
        self.c.fill_circle(kx, cy * s, 8.5 * s, Rgba::new(0, 0, 0, 60));
        self.c.fill_circle(kx, cy * s, 7.5 * s, if enabled { C_FG } else { C_FAINT });
        if enabled {
            let r = self.r(x - 8.0, cy - 13.0, w + 16.0, 26.0);
            self.region(r, a);
        }
    }

    pub(crate) fn button(&mut self, x: f32, y: f32, label: &str, kind: u8, a: Act) -> f32 {
        let tw = self.text_w(label, 12.5, Weight::Semi);
        let w = tw + 28.0;
        let h = 32.0;
        let rf = self.rf(x, y, w, h);
        let hot = self.hot(a);
        let (bg, fg) = match kind {
            1 => (if hot { self.accent } else { self.accent.with_a(225) }, Rgba::hex(0x17171A, 255)),
            2 => (Rgba::new(224, 144, 122, if hot { 40 } else { 22 }), C_DANGER),
            _ => (Rgba::new(255, 255, 255, if hot { 34 } else { 20 }), C_FG),
        };
        self.c.fill_rrect(rf, 8.0 * self.s, bg);
        self.text_c(label, x + 14.0, y + h / 2.0, 12.5, Weight::Semi, fg, tw + 2.0);
        let r = self.r(x, y, w, h);
        self.region(r, a);
        w
    }

    pub(crate) fn card(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let r = self.rf(x, y, w, h);
        self.c.fill_rrect(r, 10.0 * self.s, C_CARD);
    }

    pub(crate) fn line(&mut self, x: f32, y: f32, w: f32) {
        let r = self.r(x, y, w, 1.0);
        self.c.fill_rect(RectI { h: (self.s.round() as i32).max(1), ..r }, C_LINE);
    }
}

/// Dünner Rechteckrahmen (für das Maximieren-Symbol)
fn frame(c: &mut Canvas, r: RectI, t: i32) {
    c.fill_rect(RectI { h: t, ..r }, C_FG);
    c.fill_rect(RectI { y: r.y + r.h - t, h: t, ..r }, C_FG);
    c.fill_rect(RectI { w: t, ..r }, C_FG);
    c.fill_rect(RectI { x: r.x + r.w - t, w: t, ..r }, C_FG);
}

fn last_size() -> (f32, f32) {
    let v = LAST_SIZE.load(std::sync::atomic::Ordering::Relaxed);
    let (w, h) = ((v >> 32) as u32 as f32, v as u32 as f32);
    if w >= MIN_W && h >= MIN_H {
        (w, h)
    } else {
        (MIN_W, MIN_H)
    }
}

fn remember_size(hwnd: HWND) {
    unsafe {
        if IsZoomed(hwnd) != 0 || IsIconic(hwnd) != 0 {
            return;
        }
        let mut r: RECT = zeroed();
        GetWindowRect(hwnd, &mut r);
        let s = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
        let (w, h) = (((r.right - r.left) as f32 / s) as u64, ((r.bottom - r.top) as f32 / s) as u64);
        LAST_SIZE.store((w.min(16000) << 32) | h.min(16000), std::sync::atomic::Ordering::Relaxed);
    }
}

fn paint(hwnd: HWND) {
    let mut rc: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(hwnd, &mut rc) };
    let (w, h) = (rc.right.max(1), rc.bottom.max(1));
    let s = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0;
    let Some((page, scope_one, hot, scroll, model, tools)) = STATE.with(|c| {
        c.borrow_mut().as_mut().map(|st| (st.page, st.scope_one, st.hot, st.scroll, st.model.take(), std::mem::take(&mut st.tools)))
    }) else {
        return;
    };
    let Some(model) = model.or_else(|| snapshot(None)) else { return };
    let shown = effective(&model, scope_one);
    let mut p = P { c: Canvas::new(w, h), s, regions: Vec::new(), hot, accent: Rgba::hex(model.global.accent, 255), w: w as f32 / s, h: h as f32 / s };
    p.c.clear(C_BG);

    // Seitenleiste
    let side = p.r(0.0, 0.0, SIDEBAR, p.h);
    p.c.fill_rect(RectI { h, ..side }, C_SIDE);
    draw_logo(&mut p.c, 22.0 * s, 24.0 * s, 28.0 * s);
    p.text_c(crate::APP_NAME, 60.0, 38.0, 16.0, Weight::Semi, C_FG, 140.0);
    let mut y = 80.0;
    let rh = 31.0;
    for (pg, de, en) in PAGES.into_iter().filter(|x| gehoert_hierher(x.0)) {
        let label = tr!(de, en);
        if pg == Page::About {
            y += 12.0;
        }
        let a = Act::Nav(pg);
        let r = p.rf(12.0, y, SIDEBAR - 24.0, rh - 2.0);
        if pg == page {
            p.c.fill_rrect(r, 7.0 * s, Rgba::new(255, 255, 255, 18));
            let bar = p.rf(12.0, y + 7.5, 3.0, 14.0);
            p.c.fill_rrect(bar, 1.5 * s, p.accent);
        } else if p.hot(a) {
            p.c.fill_rrect(r, 7.0 * s, Rgba::new(255, 255, 255, 9));
        }
        p.text_c(label, 30.0, y + (rh - 2.0) / 2.0, 13.0, if pg == page { Weight::Semi } else { Weight::Normal }, if pg == page { C_FG } else { C_MUTED }, 160.0);
        let rr = p.r(12.0, y, SIDEBAR - 24.0, rh - 2.0);
        p.region(rr, a);
        y += rh;
    }

    // Fensterknöpfe
    let wl = w as f32 / s;
    let close = p.r(wl - 46.0, 0.0, 46.0, 34.0);
    if p.hot(Act::Close) {
        p.c.fill_rect(close, Rgba::hex(0xC42B1C, 255));
    }
    p.text_c("×", wl - 46.0 + 16.0, 16.0, 18.0, Weight::Normal, C_FG, 30.0);
    p.region(close, Act::Close);
    let max = p.r(wl - 92.0, 0.0, 46.0, 34.0);
    if p.hot(Act::Maximize) {
        p.c.fill_rect(max, Rgba::new(255, 255, 255, 20));
    }
    let zoomed = unsafe { IsZoomed(hwnd) } != 0;
    let t = s.round().max(1.0) as i32;
    if zoomed {
        // zwei versetzte Rahmen = „Wiederherstellen“
        let a = p.r(wl - 92.0 + 20.0, 11.0, 8.0, 8.0);
        let b = p.r(wl - 92.0 + 18.0, 13.0, 8.0, 8.0);
        p.c.fill_rect(RectI { h: t, ..a }, C_FG);
        p.c.fill_rect(RectI { x: a.x + a.w - t, w: t, ..a }, C_FG);
        frame(&mut p.c, b, t);
    } else {
        let r = p.r(wl - 92.0 + 18.0, 12.0, 10.0, 10.0);
        frame(&mut p.c, r, t);
    }
    p.region(max, Act::Maximize);
    let min = p.r(wl - 138.0, 0.0, 46.0, 34.0);
    if p.hot(Act::Minimize) {
        p.c.fill_rect(min, Rgba::new(255, 255, 255, 20));
    }
    let dash = p.r(wl - 138.0 + 18.0, 17.0, 10.0, 1.0);
    p.c.fill_rect(RectI { h: s.round().max(1.0) as i32, ..dash }, C_FG);
    p.region(min, Act::Minimize);

    let title = page_title(page);
    p.text_c(title, CX, 40.0, 22.0, Weight::Semi, C_FG, 400.0);

    let scroll_max = match page {
        Page::Module => {
            let y = crate::modul::page(&mut p);
            allgemein(&mut p, &model, y + 8.0);
            0
        }
        Page::Look => {
            page_look(&mut p, &model, scope_one, &shown);
            0
        }
        Page::Behavior => {
            page_behavior(&mut p, &model);
            0
        }
        Page::Areas => page_areas(&mut p, &model, scroll),
        Page::Locks => page_locks(&mut p, &model, &tools, scroll),
        Page::Display | Page::Disk | Page::Startup | Page::Hardware | Page::Clips | Page::Library => {
            crate::tools::page(page, &mut p, scroll)
        }
        Page::Security => {
            page_security(&mut p);
            0
        }
        Page::About => {
            page_about(&mut p, &model);
            0
        }
    };

    // Ausgeben
    unsafe {
        let mut ps: PAINTSTRUCT = zeroed();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        SetDIBitsToDevice(dc, 0, 0, w as u32, h as u32, 0, 0, 0, h as u32, p.c.px.as_ptr().cast(), &bmi, DIB_RGB_COLORS);
        EndPaint(hwnd, &ps);
    }
    let regions = p.regions;
    with_state(|st| {
        st.regions = regions;
        st.model = Some(model);
        st.scroll_max = scroll_max;
        st.tools = tools;
        st.scroll = st.scroll.min(scroll_max);
    });
}

/// Bitwedel-Logo („b“ mit Bit-Quadrat), wie favicon.svg der Website (Raster 64).
fn draw_logo(c: &mut Canvas, x: f32, y: f32, size: f32) {
    let k = size / 64.0;
    let bg = Rgba::hex(0x0F1011, 255);
    let fg = Rgba::hex(0xECEBE8, 255);
    c.fill_rrect(RectF { x, y, w: size, h: size }, 14.0 * k, bg);
    // Innere Grafik: translate(8 8) scale(.75)
    let g = |x0: f32, y0: f32, x1: f32, y1: f32| RectF { x: x + (8.0 + 0.75 * x0) * k, y: y + (8.0 + 0.75 * y0) * k, w: 0.75 * (x1 - x0) * k, h: 0.75 * (y1 - y0) * k };
    let r = |v: f32| 0.75 * v * k;
    c.fill_rrect(g(6.0, 3.0, 17.0, 40.0), r(3.5), fg); // Schaft
    c.fill_rrect(g(6.0, 22.0, 58.0, 60.0), r(14.0), fg); // Bauch
    c.fill_rrect(g(6.0, 22.0, 24.0, 40.0), 0.0, fg); // Ecke zwischen Schaft und Bauch
    c.fill_rrect(g(17.0, 33.0, 47.0, 49.0), r(6.0), bg); // Loch
    c.fill_rrect(g(45.0, 3.0, 62.0, 19.0), r(3.5), Rgba::hex(0xC4B08A, 255)); // Bit
}

fn effective(m: &Model, scope_one: bool) -> Style {
    match (&m.target, scope_one) {
        (Some((_, _, Some(st))), true) => *st,
        _ => m.global,
    }
}

fn page_look(p: &mut P, m: &Model, scope_one: bool, st: &Style) {
    let x = CX;
    let cw = 340.0;
    let mut y = 76.0;
    if let Some((_, name, _)) = &m.target {
        let one = trf!("Nur „{name}“", "Only “{name}”");
        p.seg(x, y, cw, 34.0, &[(tr!("Alle Bereiche", "All areas"), Act::ScopeOne(false)), (&one, Act::ScopeOne(true))], scope_one as usize);
        y += 48.0;
    } else {
        p.para(tr!("Gilt für alle Bereiche. Einzelne Bereiche lassen sich über deren Titelleiste → „Darstellung …“ anpassen.", "Applies to all areas. Individual areas can be adjusted via their title bar → “Appearance …”."), x, y, 12.0, C_MUTED, cw, 2);
        y += 48.0;
    }

    // Stil-Karten
    p.text(tr!("Stil", "Style"), x, y, 12.0, Weight::Semi, C_MUTED, 200.0);
    y += 22.0;
    let themes = [(Theme::Glass, tr!("Glas", "Glass")), (Theme::Dark, tr!("Dunkel", "Dark")), (Theme::Light, tr!("Hell", "Light")), (Theme::Minimal, "Minimal")];
    let kw = (cw - 3.0 * 8.0) / 4.0;
    for (i, (t, label)) in themes.iter().enumerate() {
        let kx = x + i as f32 * (kw + 8.0);
        let a = Act::Theme(*t);
        let sel = st.theme == *t;
        let card = p.rf(kx, y, kw, 74.0);
        p.c.fill_rrect(card, 10.0 * p.s, if p.hot(a) && !sel { Rgba::hex(0x2B2B31, 255) } else { C_CARD });
        // kleines Motiv: Verlauf mit einem Bereich darauf
        let sw = p.rf(kx + 8.0, y + 8.0, kw - 16.0, 36.0);
        let acc = p.accent;
        p.c.paint_rrect(sw, 6.0 * p.s, |px, py| {
            let fx = (px as f32 - sw.x) / sw.w;
            let fy = (py as f32 - sw.y) / sw.h;
            let r = 70.0 + 90.0 * fx;
            let g = 80.0 + 40.0 * fy;
            let b = 120.0 + 50.0 * (1.0 - fx);
            [r, g, b, 255.0]
        });
        let mini = RectF { x: sw.x + 7.0 * p.s, y: sw.y + 6.0 * p.s, w: sw.w - 14.0 * p.s, h: sw.h - 12.0 * p.s };
        let pal = palette(*t);
        match t {
            Theme::Minimal => p.c.stroke_rrect(mini, 4.0 * p.s, p.s.max(1.0), Rgba::new(255, 255, 255, 120)),
            _ => {
                let a = match t {
                    Theme::Glass => 150,
                    Theme::Dark => 240,
                    _ => 220,
                };
                p.c.fill_rrect(mini, 4.0 * p.s, Rgba::new(pal.tint[0], pal.tint[1], pal.tint[2], a));
                p.c.stroke_rrect(mini, 4.0 * p.s, p.s.max(1.0), pal.border);
            }
        }
        for k in 0..3 {
            let d = 5.0 * p.s;
            p.c.fill_rrect(
                RectF { x: mini.x + 6.0 * p.s + k as f32 * (d + 5.0 * p.s), y: mini.y + mini.h / 2.0 - d / 2.0, w: d, h: d },
                1.5 * p.s,
                if k == 0 { acc } else { pal.fg.with_a(160) },
            );
        }
        let tw = p.text_w(label, 12.0, Weight::Normal);
        p.text_c(label, kx + (kw - tw) / 2.0, y + 60.0, 12.0, if sel { Weight::Semi } else { Weight::Normal }, if sel { C_FG } else { C_MUTED }, kw);
        if sel {
            p.c.stroke_rrect(card, 10.0 * p.s, 1.5 * p.s, acc);
        }
        let r = p.r(kx, y, kw, 74.0);
        p.region(r, a);
    }
    y += 92.0;

    let minimal = st.theme == Theme::Minimal;
    // Deckkraft
    p.text_c(tr!("Deckkraft", "Opacity"), x, y + 8.0, 13.0, Weight::Normal, if minimal { C_FAINT } else { C_FG }, 200.0);
    let v = format!("{} %", st.opacity);
    let vw = p.text_w(&v, 12.5, Weight::Normal);
    p.text_c(&v, x + cw - vw, y + 8.0, 12.5, Weight::Normal, C_MUTED, 80.0);
    p.slider(x, y + 30.0, cw, st.opacity as f32 / 100.0, !minimal, Act::Opacity);
    y += 50.0;
    p.text_c(tr!("Eckenradius", "Corner radius"), x, y + 8.0, 13.0, Weight::Normal, C_FG, 200.0);
    let v = format!("{} px", st.radius);
    let vw = p.text_w(&v, 12.5, Weight::Normal);
    p.text_c(&v, x + cw - vw, y + 8.0, 12.5, Weight::Normal, C_MUTED, 80.0);
    p.slider(x, y + 30.0, cw, st.radius as f32 / 24.0, true, Act::Radius);
    y += 56.0;

    p.text_c(tr!("Hintergrund weichzeichnen", "Blur background"), x, y, 13.0, Weight::Normal, if minimal { C_FAINT } else { C_FG }, 260.0);
    p.toggle(x + cw - 38.0, y, st.blur, !minimal, Act::Blur);
    y += 34.0;
    p.text_c(tr!("Schatten", "Shadow"), x, y, 13.0, Weight::Normal, if minimal { C_FAINT } else { C_FG }, 260.0);
    p.toggle(x + cw - 38.0, y, st.shadow, !minimal, Act::Shadow);
    y += 30.0;

    let sw = 210.0;
    let row = |p: &mut P, y: f32, label: &str| {
        p.text_c(label, x, y + 15.0, 13.0, Weight::Normal, C_FG, cw - sw - 8.0);
    };
    row(p, y, tr!("Titel", "Title"));
    let sel = match st.title {
        TitleMode::Always => 0,
        TitleMode::Hover => 1,
        TitleMode::Never => 2,
    };
    p.seg(x + cw - sw, y, sw, 30.0, &[(tr!("Immer", "Always"), Act::Title(TitleMode::Always)), (tr!("Bei Maus", "On hover"), Act::Title(TitleMode::Hover)), (tr!("Nie", "Never"), Act::Title(TitleMode::Never))], sel);
    y += 38.0;
    row(p, y, tr!("Titel ausrichten", "Title alignment"));
    p.seg(x + cw - sw, y, sw, 30.0, &[(tr!("Links", "Left"), Act::Align(Align::Left)), (tr!("Mitte", "Center"), Act::Align(Align::Center))], (st.align == Align::Center) as usize);
    y += 38.0;
    row(p, y, tr!("Symbolgröße", "Icon size"));
    let sel = match st.icon {
        IconSize::S => 0,
        IconSize::M => 1,
        IconSize::L => 2,
    };
    p.seg(x + cw - sw, y, sw, 30.0, &[(tr!("Klein", "Small"), Act::Icon(IconSize::S)), (tr!("Mittel", "Medium"), Act::Icon(IconSize::M)), (tr!("Groß", "Large"), Act::Icon(IconSize::L))], sel);
    y += 44.0;
    row(p, y - 4.0, tr!("Akzentfarbe", "Accent color"));
    for (i, (col, _)) in ACCENTS.iter().enumerate() {
        let cx = x + cw - 12.0 - (ACCENTS.len() - 1 - i) as f32 * 30.0;
        let a = Act::Accent(*col);
        let sel = st.accent == *col;
        if sel {
            p.c.fill_circle(cx * p.s, (y + 11.0) * p.s, 13.0 * p.s, Rgba::hex(*col, 255));
            p.c.fill_circle(cx * p.s, (y + 11.0) * p.s, 11.0 * p.s, C_BG);
        } else if p.hot(a) {
            p.c.fill_circle(cx * p.s, (y + 11.0) * p.s, 13.0 * p.s, Rgba::new(255, 255, 255, 30));
        }
        p.c.fill_circle(cx * p.s, (y + 11.0) * p.s, 9.0 * p.s, Rgba::hex(*col, 255));
        let r = p.r(cx - 14.0, y - 3.0, 28.0, 28.0);
        p.region(r, a);
    }

    // Vorschau
    let px0 = CX + cw + 30.0;
    let pw = p.w - 30.0 - px0;
    let ph = 318.0;
    preview(p, m, st, px0, 76.0, pw, ph);
    p.text(tr!("Vorschau auf deinem Hintergrundbild", "Preview on your wallpaper"), px0, 76.0 + ph + 10.0, 11.5, Weight::Normal, C_FAINT, pw);
    let by = 76.0 + ph + 38.0;
    p.button(px0, by, tr!("Vorlage wiederherstellen", "Restore defaults"), 0, Act::ResetPreset);
    let custom = m.target.as_ref().is_some_and(|t| t.2.is_some());
    if scope_one && custom {
        p.button(px0, by + 40.0, tr!("Wie alle Bereiche darstellen", "Use the look of all areas"), 0, Act::RemoveOverride);
    }
}

/// Zeichnet einen Beispielbereich über das (verkleinerte) Hintergrundbild.
fn preview(p: &mut P, m: &Model, st: &Style, x: f32, y: f32, w: f32, h: f32) {
    let s = p.s;
    let (cw, ch) = ((w * s) as i32, (h * s) as i32);
    let mut c = Canvas::new(cw, ch);
    // Hintergrund "cover"-skaliert
    let aspect = crate::wallpaper::with_primary(|b| (b.rc.right - b.rc.left) as f32 / (b.rc.bottom - b.rc.top).max(1) as f32);
    let map = move |px: i32, py: i32| -> (f32, f32) {
        let a = aspect.unwrap_or(16.0 / 9.0);
        let ca = cw as f32 / ch as f32;
        let (sx, sy) = if a > ca { (ca / a, 1.0) } else { (1.0, a / ca) };
        let rx = 0.5 + ((px as f32 + 0.5) / cw as f32 - 0.5) * sx;
        let ry = 0.5 + ((py as f32 + 0.5) / ch as f32 - 0.5) * sy;
        (rx, ry)
    };
    let full = RectF { x: 0.0, y: 0.0, w: cw as f32, h: ch as f32 };
    c.paint_rrect(full, 10.0 * s, |px, py| {
        let (rx, ry) = map(px, py);
        let [r, g, b] = crate::wallpaper::with_primary(|bd| bd.at_rel(rx, ry, false)).unwrap_or([40.0 + 60.0 * rx, 60.0 + 40.0 * ry, 90.0 + 50.0 * (1.0 - rx)]);
        [r, g, b, 255.0]
    });

    let dpi = (96.0 * s).round() as u32;
    let mt = look::metrics(st, dpi);
    let inset = (26.0 * s) as i32;
    let n = m.samples.len().min(6);
    let mut l = look::layout(&mt, cw - 2 * inset + 2 * mt.margin, ch - 2 * inset + 2 * mt.margin, n, st.title != TitleMode::Never);
    let (dx, dy) = (inset - mt.margin, inset - mt.margin);
    l.body.x += dx;
    l.body.y += dy;
    l.grid.x += dx;
    l.grid.y += dy;
    if let Some(hd) = l.header.as_mut() {
        hd.x += dx;
        hd.y += dy;
    }
    let pal = palette(st.theme);
    let shadows = pal.label_shadow > 0;
    let br = (2.0 * s).round().max(1.0) as i32;
    let spec = Spec { px: mt.label_px, weight: Weight::Normal, max_w: mt.label_w, lines: 2, center: true };
    let icons: Vec<_> = m.samples.iter().take(n).map(|(path, _)| crate::icons::get(path, mt.icon)).collect();
    let labels: Vec<_> = m.samples.iter().take(n).map(|(_, name)| text::render_str(name, spec)).collect();
    let lshadows: Vec<_> = labels.iter().map(|lb| if shadows { lb.as_ref().map(|x| x.blurred(br)) } else { None }).collect();
    let items: Vec<ItemVis> = (0..n)
        .map(|i| ItemVis {
            icon: icons[i].as_deref(),
            label: labels[i].as_deref(),
            label_shadow: lshadows[i].as_ref(),
            web: false,
            spoof: false,
            more: false,
        })
        .collect();
    let name = m.target.as_ref().map_or(tr!("Programme", "Programs"), |t| t.1.as_str()).to_string();
    let title = text::render_str(&name, Spec::line(mt.title_px, Weight::Semi, l.body.w - (90.0 * s) as i32));
    let tshadow = if shadows { title.as_ref().map(|t| t.blurred(br)) } else { None };
    let count = text::render_str(&n.to_string(), Spec::line(mt.label_px, Weight::Normal, 100));
    let frame = Frame {
        style: st,
        m: &mt,
        l: &l,
        title: title.as_deref(),
        title_shadow: tshadow.as_ref(),
        count: count.as_deref(),
        message: None,
        items: &items,
        hover: None,
        selected: None,
        inside: st.theme == Theme::Minimal,
        scroll: 0,
        rolled: false,
        header_visible: st.title != TitleMode::Never,
        mark_web: false,
        mark_spoof: false,
    };
    look::draw(&mut c, &frame, &|px, py| {
        let (rx, ry) = map(px, py);
        crate::wallpaper::with_primary(|bd| bd.at_rel(rx, ry, true))
    });
    p.c.put(&c, (x * s).round() as i32, (y * s).round() as i32);
    // Ecken der Vorschau abrunden: Hintergrundfarbe in die Ecken
    let r = p.rf(x, y, w, h);
    let rad = 10.0 * s;
    for (ox, oy) in [(0.0, 0.0), (r.w - rad, 0.0), (0.0, r.h - rad), (r.w - rad, r.h - rad)] {
        let x0 = (r.x + ox) as i32;
        let y0 = (r.y + oy) as i32;
        for yy in y0..y0 + rad.ceil() as i32 + 1 {
            for xx in x0..x0 + rad.ceil() as i32 + 1 {
                let d = crate::gfx::sdf_rrect(xx as f32 + 0.5, yy as f32 + 0.5, &r, rad);
                if d > -0.5 && xx >= 0 && yy >= 0 && xx < p.c.w && yy < p.c.h {
                    let cov = (d + 0.5).clamp(0.0, 1.0);
                    let i = (yy * p.c.w + xx) as usize;
                    let [pr, pg, pb, _] = crate::gfx::unpack(p.c.px[i]);
                    let mix = |a: f32, b: u8| (a * (1.0 - cov) + b as f32 * cov).round() as u32;
                    p.c.px[i] = mix(pb, C_BG.b) | mix(pg, C_BG.g) << 8 | mix(pr, C_BG.r) << 16 | 0xff << 24;
                }
            }
        }
    }
}

fn toggle_rows(p: &mut P, y0: f32, rows: &[(&str, &str, bool, Act)]) -> f32 {
    let x = CX;
    let w = p.w - 34.0 - x;
    let rh = 62.0;
    p.card(x, y0, w, rh * rows.len() as f32);
    for (i, (title, sub, on, a)) in rows.iter().enumerate() {
        let y = y0 + i as f32 * rh;
        if i > 0 {
            p.line(x + 16.0, y, w - 32.0);
        }
        p.text_c(title, x + 18.0, y + 23.0, 13.5, Weight::Normal, C_FG, w - 100.0);
        p.text_c(sub, x + 18.0, y + 42.0, 11.5, Weight::Normal, C_MUTED, w - 100.0);
        p.toggle(x + w - 18.0 - 38.0, y + rh / 2.0, *on, true, *a);
    }
    y0 + rh * rows.len() as f32
}

fn page_behavior(p: &mut P, m: &Model) {
    let b = &m.beh;
    let y = toggle_rows(
        p,
        80.0,
        &[
            (tr!("Position und Größe sperren", "Lock position and size"), tr!("Bereiche lassen sich nicht versehentlich verschieben oder in der Größe ändern.", "Areas can't be moved or resized by accident."), b.lock, Act::Lock),
            (tr!("Einrasten", "Snap"), tr!("Beim Verschieben an anderen Bereichen und am Bildschirmrand ausrichten.", "Align to other areas and the screen edge while moving."), b.snap, Act::Snap),
            (tr!("Automatisch einrollen", "Roll up automatically"), tr!("Bereiche rollen sich auf die Titelleiste ein, wenn die Maus sie verlässt.", "Areas roll up to their title bar when the mouse leaves."), b.autoroll, Act::Autoroll),
        ],
    );
    toggle_rows(
        p,
        y + 18.0,
        &[
            (tr!("Im Rechtsklickmenü des Desktops", "In the desktop right-click menu"), tr!("„Neuer BitCubby-Bereich“ im Kontextmenü (Windows 11: Shift + Rechtsklick).", "“New BitCubby area” in the context menu (Windows 11: Shift + right-click)."), m.ctxmenu, Act::CtxMenu),
            (tr!("Downloads markieren", "Mark downloads"), tr!("Oranger Punkt an Dateien, die aus dem Internet stammen (Windows-Markierung).", "Orange dot on files that came from the internet (Windows mark)."), b.mark_web, Act::MarkWeb),
            (
                tr!("Verdächtige Dateinamen markieren", "Mark suspicious file names"),
                tr!("Roter Punkt bei versteckten Steuerzeichen, mit denen sich z. B. eine .exe als PDF tarnt.", "Red dot for hidden control characters, e.g. an .exe disguised as a PDF."),
                b.mark_spoof,
                Act::MarkSpoof,
            ),
        ],
    );
}

/// Unter den Modulen: was für BitCubby selbst gilt
fn allgemein(p: &mut P, m: &Model, y: f32) {
    toggle_rows(
        p,
        y,
        &[(
            tr!("Mit Windows starten", "Start with Windows"),
            tr!("BitCubby startet bei der Anmeldung und mit ihm die eingeschalteten Module.", "BitCubby starts when you sign in, and with it the modules that are switched on."),
            m.autostart,
            Act::Autostart,
        )],
    );
}

fn page_areas(p: &mut P, m: &Model, scroll: i32) -> i32 {
    let x = CX;
    let w = p.w - 34.0 - x;
    // Hauptschalter
    p.card(x, 76.0, w, 64.0);
    p.text_c(tr!("Desktop-Bereiche verwenden", "Use desktop areas"), x + 18.0, 76.0 + 22.0, 13.5, Weight::Semi, C_FG, w - 100.0);
    let sub = if m.beh.areas {
        tr!("An. Ausschalten blendet alle Bereiche aus, die Symbole liegen dann wieder auf dem Desktop – nichts geht verloren.", "On. Turning it off hides all areas and puts their icons back on the desktop – nothing is lost.")
    } else {
        tr!("Aus. Desktop-Symbole in Bereichen ordnen oder Ordner live auf dem Desktop zeigen.", "Off. Sort desktop icons into areas or show a folder live on the desktop.")
    };
    p.text_c(sub, x + 18.0, 76.0 + 43.0, 11.5, Weight::Normal, C_MUTED, w - 100.0);
    p.toggle(x + w - 62.0, 76.0 + 32.0, m.beh.areas, true, Act::AreasOn);
    if !m.beh.areas {
        return 0;
    }
    let mut bx = x;
    bx += p.button(bx, 152.0, tr!("+  Neuer Bereich", "+  New area"), 1, Act::NewArea) + 8.0;
    p.button(bx, 152.0, tr!("+  Ordner-Bereich", "+  Folder area"), 0, Act::NewFolderArea);
    let top = 200.0;
    let rh = 62.0;
    let view_h = p.h - 30.0 - top;
    if m.areas.is_empty() {
        p.card(x, top, w, 80.0);
        p.text_c(tr!("Noch keine Bereiche. Lege oben einen an.", "No areas yet. Create one above."), x + 18.0, top + 40.0, 13.0, Weight::Normal, C_MUTED, w - 36.0);
        return 0;
    }
    let total = rh * m.areas.len() as f32;
    let max = ((total - view_h) * p.s).max(0.0) as i32;
    let scroll = scroll.min(max);
    let clip = p.r(x - 2.0, top, w + 4.0, view_h);
    p.c.set_clip(Some(clip));
    let y0 = top - scroll as f32 / p.s;
    p.card(x, y0, w, total);
    let regions_before = p.regions.len();
    for (i, a) in m.areas.iter().enumerate() {
        let y = y0 + i as f32 * rh;
        if y + rh < top || y > top + view_h {
            continue;
        }
        if i > 0 {
            p.line(x + 16.0, y, w - 32.0);
        }
        let sq = p.rf(x + 18.0, y + rh / 2.0 - 4.0, 8.0, 8.0);
        p.c.fill_rrect(sq, 2.0 * p.s, p.accent);
        p.text_c(&a.title, x + 38.0, y + 23.0, 13.5, Weight::Semi, C_FG, w - 360.0);
        let sub = match &a.folder {
            Some(f) => trf!("Ordner · {f}", "Folder · {f}"),
            None => trf!("{} Symbol{} vom Desktop", "{} desktop icon{}", a.count, if a.count == 1 { "" } else { tr!("e", "s") }),
        };
        let sub = if a.custom { trf!("{sub} · eigene Darstellung", "{sub} · custom look") } else { sub };
        p.text_c(&sub, x + 38.0, y + 42.0, 11.5, Weight::Normal, C_MUTED, w - 360.0);
        let mut bx = x + w - 16.0;
        for (label, kind, act) in [(tr!("Entfernen", "Remove"), 2u8, Act::AreaRemove(a.hwnd)), (tr!("Umbenennen", "Rename"), 0, Act::AreaRename(a.hwnd)), (tr!("Darstellung", "Appearance"), 0, Act::AreaLook(a.hwnd))] {
            let bw = p.text_w(label, 12.5, Weight::Semi) + 28.0;
            bx -= bw;
            p.button(bx, y + (rh - 32.0) / 2.0, label, kind, act);
            bx -= 8.0;
        }
    }
    p.c.set_clip(None);
    // Klickflächen außerhalb des sichtbaren Bereichs verwerfen
    let mut i = regions_before;
    while i < p.regions.len() {
        let r = p.regions[i].0.intersect(&clip);
        if r.w <= 0 || r.h <= 0 {
            p.regions.remove(i);
        } else {
            p.regions[i].0 = r;
            i += 1;
        }
    }
    max
}

/// Klickflächen außerhalb des sichtbaren Ausschnitts verwerfen bzw. beschneiden.
pub(crate) fn prune_regions(p: &mut P, from: usize, clip: RectI) {
    let mut i = from;
    while i < p.regions.len() {
        let r = p.regions[i].0.intersect(&clip);
        if r.w <= 0 || r.h <= 0 {
            p.regions.remove(i);
        } else {
            p.regions[i].0 = r;
            i += 1;
        }
    }
}

/// Knöpfe von rechts nach links; liefert die linke Kante.
pub(crate) fn buttons_right(p: &mut P, right: f32, y: f32, items: &[(&str, u8, Act)]) -> f32 {
    let mut bx = right;
    for (label, kind, act) in items {
        let bw = p.text_w(label, 12.5, Weight::Semi) + 28.0;
        bx -= bw;
        p.button(bx, y, label, *kind, *act);
        bx -= 8.0;
    }
    bx
}

fn locker(s: &State, pid: u32) -> Option<&locks::Locker> {
    match &s.tools.locks {
        Some(Ok(r)) => r.lockers.iter().find(|l| l.pid == pid),
        _ => None,
    }
}

fn end_locker(hwnd: HWND, pid: u32) {
    let Some((name, start, explorer, is_self)) =
        with_state(|s| locker(s, pid).map(|l| (l.name.clone(), l.start, l.is_explorer, l.is_self))).flatten()
    else {
        return;
    };
    if is_self {
        crate::quit();
        return;
    }
    let q = if explorer {
        tr!(
            "Den Windows-Explorer neu starten?\n\nTaskleiste und Explorer-Fenster verschwinden kurz und kommen dann wieder. \
             Geöffnete Explorer-Fenster werden geschlossen.",
            "Restart Windows Explorer?\n\nThe taskbar and Explorer windows disappear briefly and then come back. \
             Open Explorer windows will be closed."
        )
        .to_string()
    } else {
        trf!("„{name}“ (Prozess {pid}) beenden?\n\nNicht gespeicherte Daten in diesem Programm gehen verloren.", "Close “{name}” (process {pid})?\n\nUnsaved data in this program will be lost.")
    };
    if !shell::confirm(hwnd, &q) {
        return;
    }
    let r = if explorer { locks::restart_explorer(pid, start) } else { locks::terminate(pid, start) };
    if let Err(e) = r {
        shell::message(hwnd, &e, MB_ICONWARNING | MB_OK);
    }
    start_locks(None);
}

fn page_locks(p: &mut P, m: &Model, t: &Tools, scroll: i32) -> i32 {
    let x = CX;
    let w = p.w - 34.0 - x;
    let has_path = t.locks_path.is_some();
    let mut bx = x;
    bx += p.button(bx, 76.0, tr!("Datei oder Ordner wählen …", "Choose file or folder …"), if has_path { 0 } else { 1 }, Act::LocksPick) + 8.0;
    if has_path && !t.locks_busy {
        p.button(bx, 76.0, tr!("Erneut prüfen", "Check again"), 0, Act::LocksRecheck);
    }
    let Some(path) = &t.locks_path else {
        p.card(x, 124.0, w, 132.0);
        p.para(
            tr!(
                "Lässt sich eine Datei oder ein Ordner nicht löschen, weil „ein Prozess“ ihn verwendet? \
                 BitTools zeigt, welches Programm ihn offen hält – und kann es nach Rückfrage beenden.",
                "Can't delete a file or folder because “another process” is using it? \
                 BitTools shows which program keeps it open – and can close it after asking you."
            ),
            x + 20.0,
            142.0,
            12.5,
            C_FG,
            w - 40.0,
            3,
        );
        p.text(tr!("Schneller: im Explorer Shift + Rechtsklick → „Wer sperrt das? (BitCubby)“", "Faster: in Explorer, Shift + right-click → “Who is locking this? (BitCubby)”"), x + 20.0, 212.0, 12.0, Weight::Normal, C_MUTED, w - 40.0);
        toggle_rows(
            p,
            274.0,
            &[(
                tr!("„Wer sperrt das?“ im Explorer", "“Who is locking this?” in Explorer"),
                tr!("Shift + Rechtsklick auf eine Datei oder einen Ordner zeigt, welches Programm sie blockiert.", "Shift + right-click a file or folder to see which program is blocking it."),
                m.locks_menu,
                Act::LocksMenu,
            )],
        );
        return 0;
    };
    p.card(x, 124.0, w, 50.0);
    p.text_c(path, x + 18.0, 149.0, 12.5, Weight::Semi, C_FG, w - 36.0);

    let mut y = 190.0;
    let report = match &t.locks {
        _ if t.locks_busy => {
            p.text_c(tr!("Suche läuft … (kann einige Sekunden dauern)", "Searching … (may take a few seconds)"), x, y + 10.0, 13.0, Weight::Normal, C_MUTED, w);
            return 0;
        }
        None => return 0,
        Some(Err(e)) => {
            p.para(e, x, y, 13.0, C_DANGER, w, 2);
            return 0;
        }
        Some(Ok(r)) => r,
    };
    if report.lockers.is_empty() {
        p.text_c(tr!("Kein Programm hält das offen.", "No program is keeping this open."), x, y + 10.0, 14.0, Weight::Semi, C_FG, w);
        y += 34.0;
        let hidden = if report.hidden > 0 {
            trf!(" {} Prozesse mit Administrator- oder Systemrechten konnten nicht geprüft werden.", " {} processes with administrator or system rights could not be checked.", report.hidden)
        } else {
            String::new()
        };
        let txt = trf!(
            "Lässt es sich trotzdem nicht löschen, steckt meist ein Programm mit Adminrechten, ein Dienst oder der Virenscanner dahinter.{hidden} \
             Der Ressourcenmonitor von Windows sieht auch diese: Reiter „CPU“ → „Zugeordnete Handles“ → Namen eingeben.",
            "If it still can't be deleted, it's usually a program with admin rights, a service or the virus scanner.{hidden} \
             Windows Resource Monitor can see those too: “CPU” tab → “Associated Handles” → enter the name."
        );
        let h = p.para(&txt, x, y, 12.5, C_MUTED, w, 4);
        y += h + 16.0;
        p.button(x, y, tr!("Ressourcenmonitor öffnen", "Open Resource Monitor"), 0, Act::LocksResmon);
        return 0;
    }
    let n = report.lockers.len();
    let head = if crate::i18n::en() { format!("{n} program{} {} this open", if n == 1 { "" } else { "s" }, if n == 1 { "keeps" } else { "keep" }) } else { format!("{n} Programm{} {} das offen", if n == 1 { "" } else { "e" }, if n == 1 { "hält" } else { "halten" }) };
    p.text_c(&head, x, y + 10.0, 14.0, Weight::Semi, C_FG, w);
    if report.hidden > 0 {
        let note = trf!("{} Prozesse mit Adminrechten nicht geprüft", "{} admin processes not checked", report.hidden);
        let nw = p.text_w(&note, 11.5, Weight::Normal);
        p.text_c(&note, x + w - nw, y + 10.0, 11.5, Weight::Normal, C_FAINT, w / 2.0);
    }
    let top = y + 30.0;
    let rh = 64.0;
    let view_h = p.h - 24.0 - top;
    let total = rh * n as f32;
    let max = ((total - view_h) * p.s).max(0.0) as i32;
    let clip = p.r(x - 2.0, top, w + 4.0, view_h);
    p.c.set_clip(Some(clip));
    let y0 = top - scroll.min(max) as f32 / p.s;
    p.card(x, y0, w, total);
    let before = p.regions.len();
    for (i, l) in report.lockers.iter().enumerate() {
        let y = y0 + i as f32 * rh;
        if y + rh < top || y > top + view_h {
            continue;
        }
        if i > 0 {
            p.line(x + 16.0, y, w - 32.0);
        }
        let mut btns: Vec<(&str, u8, Act)> = Vec::new();
        if l.is_self {
            btns.push((tr!("BitTools beenden", "Quit BitTools"), 2, Act::LocksEnd(l.pid)));
        } else if l.is_explorer && l.can_end {
            btns.push((tr!("Explorer neu starten", "Restart Explorer"), 2, Act::LocksEnd(l.pid)));
        } else if l.can_end {
            btns.push((tr!("Beenden", "Close"), 2, Act::LocksEnd(l.pid)));
        }
        if l.exe.is_some() {
            btns.push((tr!("Zeigen", "Show"), 0, Act::LocksShow(l.pid)));
        }
        let left = buttons_right(p, x + w - 16.0, y + (rh - 32.0) / 2.0, &btns);
        let tw = left - x - 30.0;
        let title = if l.is_self { trf!("{} – BitTools selbst", "{} – BitTools itself", l.name) } else { l.name.clone() };
        p.text_c(&title, x + 18.0, y + 23.0, 13.5, Weight::Semi, C_FG, tw);
        let mut sub = trf!("Prozess {} · {}", "Process {} · {}", l.pid, l.why.join(", "));
        if l.more > 0 {
            sub.push_str(&trf!(" und {} weitere", " and {} more", l.more));
        }
        if !l.can_end {
            sub.push_str(if l.service { tr!(" · Dienst, nur mit Adminrechten zu beenden", " · service, can only be closed with admin rights") } else { tr!(" · nur mit Adminrechten zu beenden", " · can only be closed with admin rights") });
        }
        p.text_c(&sub, x + 18.0, y + 43.0, 11.5, Weight::Normal, C_MUTED, tw);
    }
    p.c.set_clip(None);
    prune_regions(p, before, clip);
    max
}

fn page_security(p: &mut P) {
    let x = CX;
    let w = p.w - 34.0 - x;
    let y = 80.0;
    let lines = [
        tr!("Internet nur für Updates und Module, nur zu GitHub. Keine Telemetrie, kein Konto.", "Internet only for updates and modules, only to GitHub. No telemetry, no account."),
        tr!("Jedes Update und jedes Modul muss zur signierten Beschreibung passen, sonst wird es abgelehnt.", "Every update and every module must match the signed description, otherwise it is rejected."),
        tr!("Module werden vor jedem Start geprüft. Eine veränderte Datei startet nicht.", "Modules are checked before every start. A changed file does not start."),
        tr!("Jedes Modul läuft für sich. Stürzt eines ab, laufen die anderen weiter.", "Every module runs on its own. If one crashes, the others keep running."),
        tr!("Keine Administratorrechte – mit Adminrechten gestartet, beendet sich BitCubby sofort.", "No administrator rights – if started as admin, BitCubby exits immediately."),
        tr!("Keine Erweiterung im Explorer, keine Dienste, keine Treiber.", "No Explorer extension, no services, no drivers."),
    ];
    let ch = 24.0 + lines.len() as f32 * 30.0 + 56.0;
    p.card(x, y, w, ch);
    let mut ly = y + 18.0;
    for l in lines {
        let d = p.rf(x + 20.0, ly + 7.0, 6.0, 6.0);
        p.c.fill_rrect(d, 3.0 * p.s, Rgba::hex(0x8CC5A1, 255));
        p.para(l, x + 36.0, ly, 12.5, C_FG, w - 56.0, 1);
        ly += 30.0;
    }
    p.text_c(tr!("Einstellungen liegen als Textdatei in %APPDATA%\\BitCubby.", "Settings are stored as text files in %APPDATA%\\BitCubby."), x + 20.0, ly + 22.0, 12.0, Weight::Normal, C_MUTED, w - 200.0);
    let bw = p.text_w(tr!("Ordner öffnen", "Open folder"), 12.5, Weight::Semi) + 28.0;
    p.button(x + w - 20.0 - bw, ly + 6.0, tr!("Ordner öffnen", "Open folder"), 0, Act::OpenCfgDir);
}

fn page_about(p: &mut P, _m: &Model) {
    let x = CX;
    let s = p.s;
    let w = p.w - 34.0 - x;
    draw_logo(&mut p.c, x * s, 84.0 * s, 64.0 * s);
    p.text_c(crate::APP_NAME, x + 84.0, 104.0, 26.0, Weight::Semi, C_FG, 300.0);
    p.text_c(&trf!("Version {}", "Version {}", crate::VERSION), x + 84.0, 132.0, 12.5, Weight::Normal, C_MUTED, 500.0);
    let text = if ZENTRALE {
        tr!(
            "BitCubby ist die Zentrale: Es lädt die Module, die du brauchst, startet sie mit Windows und hält sie aktuell. Kein Konto, keine Cloud, keine Werbung.",
            "BitCubby is the hub: it downloads the modules you need, starts them with Windows and keeps them up to date. No account, no cloud, no ads."
        )
    } else {
        tr!("Ein Modul von BitCubby. Updates und Sprache stellst du dort ein.", "A module of BitCubby. Updates and language are set there.")
    };
    p.card(x, 176.0, w, 72.0);
    p.para(text, x + 20.0, 194.0, 12.5, C_FG, w - 40.0, 2);
    let mut y = 266.0;
    if ZENTRALE {
        p.text_c(tr!("Sprache", "Language"), x + 2.0, y + 16.0, 14.0, Weight::Semi, C_FG, 200.0);
        let langs = [(tr!("Automatisch", "Automatic"), Act::Lang(crate::i18n::AUTO)), ("Deutsch", Act::Lang(crate::i18n::DE)), ("English", Act::Lang(crate::i18n::EN))];
        p.seg(x + w - 330.0, y, 330.0, 32.0, &langs, crate::i18n::pref() as usize);
        y += 48.0;
        y += crate::update::card(p, x, y, w) + 18.0;
    }
    p.text("© Bitwedel", x, y, 12.0, Weight::Normal, C_FAINT, 200.0);
    p.button(x, y + 30.0, &trf!("{} beenden", "Quit {}", crate::APP_NAME), 2, Act::Quit);
}

// ---------------------------------------------------------------- Aktionen

/// Darstellung ändern – für alle oder nur den gewählten Bereich.
fn edit_style(f: impl FnOnce(&mut Style), save: bool) {
    let Some((scope_one, target)) = with_state(|s| (s.scope_one, s.target)) else { return };
    with_app(|a| {
        match target.filter(|_| scope_one) {
            Some(t) => {
                let global = a.settings.style;
                let beh = a.settings.behavior;
                if let Some(fe) = a.fences.iter_mut().find(|x| x.hwnd == t) {
                    let mut st = fe.cfg.style.unwrap_or(global);
                    f(&mut st);
                    fe.cfg.style = Some(st);
                    fe.set_look(global, beh);
                }
            }
            None => {
                let mut st = a.settings.style;
                f(&mut st);
                a.set_global_style(st);
            }
        }
        if save {
            a.save();
        }
    });
    refresh();
}

fn edit_behavior(f: impl FnOnce(&mut Behavior)) {
    with_app(|a| {
        let mut b = a.settings.behavior;
        f(&mut b);
        a.set_behavior(b);
        a.save();
    });
    refresh();
}

fn slider_value(a: Act, track: RectI, x: i32) {
    let frac = ((x - track.x) as f32 / track.w.max(1) as f32).clamp(0.0, 1.0);
    match a {
        Act::Tool(t) => {
            crate::tools::slider(t, frac, false);
            invalidate();
        }
        Act::Opacity => edit_style(|s| s.opacity = (frac * 100.0).round() as u8, false),
        Act::Radius => edit_style(|s| s.radius = (frac * 24.0).round() as u8, false),
        _ => {}
    }
}

fn perform(hwnd: HWND, a: Act) {
    match a {
        Act::Nav(p) => {
            with_state(|s| {
                s.page = p;
                s.scroll = 0;
            });
            page_opened(p);
        }
        Act::Close => unsafe {
            DestroyWindow(hwnd);
            return;
        },
        Act::Minimize => unsafe {
            ShowWindow(hwnd, SW_MINIMIZE);
        },
        Act::Maximize => unsafe {
            ShowWindow(hwnd, if IsZoomed(hwnd) != 0 { SW_RESTORE } else { SW_MAXIMIZE });
        },
        Act::ScopeOne(v) => {
            with_state(|s| s.scope_one = v && s.target.is_some());
        }
        Act::Theme(t) => edit_style(|s| s.apply_preset(t), true),
        Act::Blur => edit_style(|s| s.blur = !s.blur, true),
        Act::Shadow => edit_style(|s| s.shadow = !s.shadow, true),
        Act::Title(t) => edit_style(|s| s.title = t, true),
        Act::Align(v) => edit_style(|s| s.align = v, true),
        Act::Icon(v) => edit_style(|s| s.icon = v, true),
        Act::Accent(c) => edit_style(|s| s.accent = c, true),
        Act::ResetPreset => edit_style(|s| s.apply_preset(s.theme), true),
        Act::RemoveOverride => {
            if let Some(t) = with_state(|s| s.target).flatten() {
                with_app(|a| {
                    let (g, b) = (a.settings.style, a.settings.behavior);
                    if let Some(f) = a.fences.iter_mut().find(|f| f.hwnd == t) {
                        f.cfg.style = None;
                        f.set_look(g, b);
                    }
                    a.save();
                });
                with_state(|s| s.scope_one = false);
            }
        }
        Act::Lock => edit_behavior(|b| b.lock = !b.lock),
        Act::Snap => edit_behavior(|b| b.snap = !b.snap),
        Act::Autoroll => edit_behavior(|b| b.autoroll = !b.autoroll),
        Act::MarkWeb => edit_behavior(|b| b.mark_web = !b.mark_web),
        Act::MarkSpoof => edit_behavior(|b| b.mark_spoof = !b.mark_spoof),
        Act::Autostart => {
            if !autostart::set(!autostart::is_enabled()) {
                shell::message(hwnd, tr!("Der Autostart konnte nicht geändert werden.", "Autostart could not be changed."), MB_ICONWARNING | MB_OK);
            }
        }
        Act::CtxMenu => {
            if !autostart::set_menu(!autostart::menu_enabled()) {
                shell::message(hwnd, tr!("Der Menüeintrag konnte nicht geändert werden.", "The menu entry could not be changed."), MB_ICONWARNING | MB_OK);
            }
        }
        Act::OpenCfgDir => {
            if let Some(dir) = with_app(|a| a.cfg_dir()).flatten() {
                shell::open(&wide(&dir));
            }
        }
        Act::AreasOn => crate::set_areas_enabled(!crate::areas_enabled()),
        Act::NewArea => crate::new_desktop_fence(),
        Act::NewFolderArea => crate::new_folder_fence(),
        Act::AreaLook(h) => {
            with_state(|s| {
                s.page = Page::Look;
                s.target = Some(h);
                s.scope_one = true;
            });
        }
        Act::AreaRename(h) => {
            let name = with_app(|a| a.fences.iter().find(|f| f.hwnd == h).map(|f| f.title().to_string())).flatten();
            if let Some(n) = name {
                crate::rename_fence(h, &n);
            }
        }
        Act::AreaRemove(h) => crate::confirm_remove_fence(h),
        Act::Quit => crate::quit(),
        Act::Lang(l) => {
            crate::i18n::set(l);
            crate::modul::sprache_geaendert();
            sprache(hwnd);
        }
        Act::Modul(i, a) => crate::modul::act(hwnd, i, a),
        Act::LocksMenu => {
            let on = !autostart::locks_menu_enabled();
            if !autostart::set_locks_menu(on) {
                shell::message(hwnd, tr!("Der Menüeintrag konnte nicht geändert werden.", "The menu entry could not be changed."), MB_ICONWARNING | MB_OK);
            }
            edit_behavior(|b| b.locks_menu = on);
        }
        Act::LocksPick => {
            if let Some(p) = shell::browse_any(hwnd, tr!("Datei oder Ordner wählen, der sich nicht löschen lässt:", "Choose the file or folder that can't be deleted:")) {
                if crate::config::folder_allowed(&p) {
                    start_locks(Some(p));
                } else {
                    shell::message(hwnd, tr!("Nur Dateien und Ordner auf lokalen Laufwerken können geprüft werden.", "Only files and folders on local drives can be checked."), MB_ICONWARNING | MB_OK);
                }
            }
        }
        Act::LocksRecheck => start_locks(None),
        Act::LocksEnd(pid) => end_locker(hwnd, pid),
        Act::LocksShow(pid) => {
            let exe = with_state(|s| locker(s, pid).and_then(|l| l.exe.clone())).flatten();
            if let Some(e) = exe {
                shell::show_in_explorer(&wide(&e));
            }
        }
        Act::LocksResmon => {
            let mut dir = [0u16; 260];
            let n = unsafe { windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(dir.as_mut_ptr(), dir.len() as u32) } as usize;
            if n > 0 && n < dir.len() {
                let exe = format!("{}\\resmon.exe", String::from_utf16_lossy(&dir[..n]));
                shell::open(&wide(&exe));
            }
        }
        Act::Tool(t) => crate::tools::act(hwnd, t),
        Act::Opacity | Act::Radius => {}
    }
    refresh();
}

/// Die Sprache hat gewechselt: Fenstertitel, Explorer-Einträge und Aufnahme-Prozess nachziehen.
pub fn sprache(hwnd: HWND) {
    if CLIPS {
        crate::clips::ui::lang_changed();
    }
    if DESK && autostart::menu_enabled() {
        autostart::set_menu(true);
    }
    if TOOLS && autostart::locks_menu_enabled() {
        autostart::set_locks_menu(true);
    }
    let h = if hwnd.is_null() { with_state(|s| s.hwnd).unwrap_or(null_mut()) } else { hwnd };
    if !h.is_null() {
        unsafe { SetWindowTextW(h, wide(&fenstertitel()).as_ptr()) };
        refresh();
    }
}

fn region_at(x: i32, y: i32) -> Option<Act> {
    with_state(|s| s.regions.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, a)| *a)).flatten()
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCCALCSIZE if wp != 0 => {
            // ganze Fläche selbst zeichnen; maximiert ragt das Fenster um den Rahmen über den
            // Bildschirm hinaus – den Teil abziehen, sonst fehlen Ränder
            if IsZoomed(hwnd) != 0 {
                let p = &mut *(lp as *mut NCCALCSIZE_PARAMS);
                let dpi = GetDpiForWindow(hwnd);
                let fx = windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXFRAME, dpi) + windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                let fy = windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CYFRAME, dpi) + windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                let r = &mut p.rgrc[0];
                r.left += fx;
                r.right -= fx;
                r.top += fy;
                r.bottom -= fy;
            }
            return 0;
        }
        WM_GETMINMAXINFO => {
            let s = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            let mm = &mut *(lp as *mut MINMAXINFO);
            mm.ptMinTrackSize = POINT { x: (MIN_W * s) as i32, y: (MIN_H * s) as i32 };
            return 0;
        }
        WM_SIZE => {
            remember_size(hwnd);
            InvalidateRect(hwnd, null(), 0);
            return 0;
        }
        WM_NCACTIVATE => return DefWindowProcW(hwnd, msg, wp, -1),
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            paint(hwnd);
            return 0;
        }
        WM_NCHITTEST => {
            let (sx, sy) = lparam_xy(lp);
            let mut pt = POINT { x: sx, y: sy };
            ScreenToClient(hwnd, &mut pt);
            let s = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            // Ränder zum Größeziehen (das Fenster zeichnet keinen eigenen Rahmen)
            if IsZoomed(hwnd) == 0 {
                let mut rc: RECT = zeroed();
                GetClientRect(hwnd, &mut rc);
                let e = (6.0 * s) as i32;
                let (l, r, t, b) = (pt.x < e, pt.x >= rc.right - e, pt.y < e, pt.y >= rc.bottom - e);
                let hit = match (l, r, t, b) {
                    (true, _, true, _) => HTTOPLEFT,
                    (_, true, true, _) => HTTOPRIGHT,
                    (true, _, _, true) => HTBOTTOMLEFT,
                    (_, true, _, true) => HTBOTTOMRIGHT,
                    (true, ..) => HTLEFT,
                    (_, true, ..) => HTRIGHT,
                    (_, _, true, _) => HTTOP,
                    (.., true) => HTBOTTOM,
                    _ => 0,
                };
                if hit != 0 {
                    return hit as LRESULT;
                }
            }
            if region_at(pt.x, pt.y).is_none() && (pt.y as f32) < 64.0 * s {
                return HTCAPTION as LRESULT;
            }
            return HTCLIENT as LRESULT;
        }
        WM_MOUSEMOVE => {
            let (x, y) = lparam_xy(lp);
            if let Some(Some((a, track))) = with_state(|s| s.drag) {
                slider_value(a, track, x);
                return 0;
            }
            let hit = region_at(x, y);
            let changed = with_state(|s| std::mem::replace(&mut s.hot, hit) != hit).unwrap_or(false);
            if changed {
                InvalidateRect(hwnd, null(), 0);
            }
            let mut tme = windows_sys::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT {
                cbSize: size_of::<windows_sys::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT>() as u32,
                dwFlags: windows_sys::Win32::UI::Input::KeyboardAndMouse::TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            windows_sys::Win32::UI::Input::KeyboardAndMouse::TrackMouseEvent(&mut tme);
            return 0;
        }
        0x02A3 /* WM_MOUSELEAVE */ => {
            if with_state(|s| s.hot.take().is_some()) == Some(true) {
                InvalidateRect(hwnd, null(), 0);
            }
            return 0;
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let (x, y) = lparam_xy(lp);
            let hit = region_at(x, y);
            with_state(|s| s.press = hit);
            if let Some(a) = hit.filter(|a| a.is_slider()) {
                let track = with_state(|s| s.regions.iter().find(|(_, b)| *b == a).map(|(r, _)| *r)).flatten();
                if let Some(t) = track {
                    // Spur ohne den seitlichen Greifrand
                    let pad = (8.0 * GetDpiForWindow(hwnd).max(96) as f32 / 96.0) as i32;
                    let t = RectI::new(t.x + pad, t.y, t.w - 2 * pad, t.h);
                    with_state(|s| s.drag = Some((a, t)));
                    SetCapture(hwnd);
                    slider_value(a, t, x);
                }
            }
            return 0;
        }
        WM_LBUTTONUP => {
            let (x, y) = lparam_xy(lp);
            let drag = with_state(|s| s.drag.take()).flatten();
            if let Some((a, track)) = drag {
                ReleaseCapture();
                if let Act::Tool(t) = a {
                    let frac = ((x - track.x) as f32 / track.w.max(1) as f32).clamp(0.0, 1.0);
                    crate::tools::slider(t, frac, true);
                }
                with_app(|a| a.save());
                return 0;
            }
            let press = with_state(|s| s.press.take()).flatten();
            let hit = region_at(x, y);
            if let (Some(a), true) = (press, press == hit) {
                perform(hwnd, a);
            }
            return 0;
        }
        WM_CAPTURECHANGED => {
            if with_state(|s| s.drag.take()).flatten().is_some() {
                with_app(|a| a.save());
            }
            return 0;
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) & 0xffff) as u16 as i16 as i32;
            let s = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            let changed = with_state(|st| {
                let old = st.scroll;
                st.scroll = (st.scroll - (delta as f32 * 0.6 * s) as i32).clamp(0, st.scroll_max);
                st.scroll != old
            });
            if changed == Some(true) {
                InvalidateRect(hwnd, null(), 0);
            }
            return 0;
        }
        // Aufnahme eines Tastenkürzels: Tasten (auch Alt-Kombinationen) hier abfangen
        WM_KEYDOWN | WM_SYSKEYDOWN if crate::keys::capturing() => {
            crate::keys::on_key(wp as u32);
            return 0;
        }
        WM_SYSKEYUP | WM_SYSCHAR if crate::keys::capturing() || wp == windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_MENU as usize => return 0,
        WM_ACTIVATE if wp & 0xFFFF == 0 => {
            crate::keys::cancel();
        }
        WM_KEYDOWN if wp == VK_ESCAPE as usize => {
            DestroyWindow(hwnd);
            return 0;
        }
        WM_DPICHANGED => {
            let r = &*(lp as *const RECT);
            SetWindowPos(hwnd, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            InvalidateRect(hwnd, null(), 0);
            return 0;
        }
        WM_BG => {
            take_inbox();
            return 0;
        }
        WM_TIMER if wp == TIMER_BUSY => {
            if crate::tools::busy() {
                InvalidateRect(hwnd, null(), 0);
            }
            return 0;
        }
        WM_DESTROY => {
            crate::keys::cancel();
            STATE.with(|c| c.borrow_mut().take());
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
