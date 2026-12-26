//! Monitor-Helligkeit (externe Monitore über DDC/CI) und Audio-Ausgang umschalten.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use windows_sys::core::{BOOL, GUID};
use windows_sys::Win32::Devices::Display::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};

use crate::settings::{prune_regions, Act, P, CX, C_FAINT, C_FG, C_MUTED};
use crate::text::Weight;
use crate::tools::T;
use crate::util::trim_nul;
use crate::{bg, shell, tool_state};

struct Mon {
    name: String,
    min: u32,
    max: u32,
    cur: u32,
    ok: bool,
}

#[derive(Default)]
struct State {
    mons: Vec<Mon>,
    loading: bool,
    loaded: bool,
    audio: Vec<(String, String, bool)>,
    /// Geräte (Endpunkt-IDs), die beim Tastenkürzel übersprungen werden
    skip: Vec<String>,
    skip_loaded: bool,
}

tool_state!(State);

// ---------------------------------------------------------------- Helligkeit (dxva2.dll, DDC/CI)

#[repr(C)]
struct PhysicalMonitor {
    handle: HANDLE,
    desc: [u16; 128],
}

type GetNum = unsafe extern "system" fn(HMONITOR, *mut u32) -> BOOL;
type GetPhys = unsafe extern "system" fn(HMONITOR, u32, *mut PhysicalMonitor) -> BOOL;
type GetBright = unsafe extern "system" fn(HANDLE, *mut u32, *mut u32, *mut u32) -> BOOL;
type SetBright = unsafe extern "system" fn(HANDLE, u32) -> BOOL;
type DestroyPhys = unsafe extern "system" fn(u32, *const PhysicalMonitor) -> BOOL;

struct Dxva {
    num: GetNum,
    phys: GetPhys,
    get: GetBright,
    set: SetBright,
    destroy: DestroyPhys,
}

fn dxva() -> Option<Dxva> {
    let f = |n: &std::ffi::CStr| shell::sys32("dxva2.dll", n);
    unsafe {
        Some(Dxva {
            num: std::mem::transmute::<usize, GetNum>(f(c"GetNumberOfPhysicalMonitorsFromHMONITOR")?),
            phys: std::mem::transmute::<usize, GetPhys>(f(c"GetPhysicalMonitorsFromHMONITOR")?),
            get: std::mem::transmute::<usize, GetBright>(f(c"GetMonitorBrightness")?),
            set: std::mem::transmute::<usize, SetBright>(f(c"SetMonitorBrightness")?),
            destroy: std::mem::transmute::<usize, DestroyPhys>(f(c"DestroyPhysicalMonitors")?),
        })
    }
}

/// GDI-Gerätename („\\.\DISPLAY1“) → Modellname des Monitors („DELL U2720Q“).
fn friendly_names() -> Vec<(String, String)> {
    let mut out = Vec::new();
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != 0 || np > 64 || nm > 128 {
            return out;
        }
        let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![zeroed(); np as usize];
        let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![zeroed(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), null_mut()) != 0 {
            return out;
        }
        for p in paths.iter().take(np as usize) {
            let mut src: DISPLAYCONFIG_SOURCE_DEVICE_NAME = zeroed();
            src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            src.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            src.header.adapterId = p.sourceInfo.adapterId;
            src.header.id = p.sourceInfo.id;
            let mut tgt: DISPLAYCONFIG_TARGET_DEVICE_NAME = zeroed();
            tgt.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
            tgt.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
            tgt.header.adapterId = p.targetInfo.adapterId;
            tgt.header.id = p.targetInfo.id;
            if DisplayConfigGetDeviceInfo(&mut src.header) == 0 && DisplayConfigGetDeviceInfo(&mut tgt.header) == 0 {
                let g = String::from_utf16_lossy(trim_nul(&src.viewGdiDeviceName));
                let f = String::from_utf16_lossy(trim_nul(&tgt.monitorFriendlyDeviceName));
                if !f.is_empty() {
                    out.push((g, f));
                }
            }
        }
    }
    out
}

/// Ruft `f` für jeden physischen Monitor auf (Index, Handle, Name).
fn for_each_monitor(d: &Dxva, mut f: impl FnMut(usize, HANDLE, String)) {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        (*(lp as *mut Vec<HMONITOR>)).push(m);
        1
    }
    let mut hm: Vec<HMONITOR> = Vec::new();
    unsafe { EnumDisplayMonitors(null_mut(), null(), Some(cb), &mut hm as *mut _ as LPARAM) };
    let names = friendly_names();
    let mut idx = 0;
    for (k, m) in hm.into_iter().enumerate().take(16) {
        unsafe {
            let mut mi: MONITORINFOEXW = zeroed();
            mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            GetMonitorInfoW(m, &mut mi as *mut _ as *mut MONITORINFO);
            let gdi = String::from_utf16_lossy(trim_nul(&mi.szDevice));
            let model = names.iter().find(|(g, _)| *g == gdi).map(|(_, f)| f.clone());
            let mut n = 0u32;
            if (d.num)(m, &mut n) == 0 || n == 0 || n > 4 {
                continue;
            }
            let mut phys: Vec<PhysicalMonitor> = (0..n).map(|_| zeroed()).collect();
            if (d.phys)(m, n, phys.as_mut_ptr()) == 0 {
                continue;
            }
            for p in &phys {
                let desc = String::from_utf16_lossy(trim_nul(&p.desc));
                let name = format!("Monitor {} – {}", k + 1, model.clone().unwrap_or(desc));
                f(idx, p.handle, name);
                idx += 1;
            }
            (d.destroy)(n, phys.as_ptr());
        }
    }
}

pub fn refresh() {
    if with(|s| std::mem::replace(&mut s.loading, true)).unwrap_or(true) {
        return;
    }
    refresh_audio();
    bg::run(|| {
        let mut mons = Vec::new();
        if let Some(d) = dxva() {
            for_each_monitor(&d, |_, h, name| {
                let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
                let ok = unsafe { (d.get)(h, &mut min, &mut cur, &mut max) } != 0 && max > min;
                mons.push(Mon { name, min, max, cur, ok });
            });
        }
        Box::new(move || {
            with(|s| {
                s.mons = mons;
                s.loading = false;
                s.loaded = true;
            });
        })
    });
}

static PENDING: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());
static SETTING: AtomicBool = AtomicBool::new(false);

/// Schieberegler: sofort anzeigen, im Hintergrund setzen (DDC/CI ist langsam).
pub fn set_brightness(i: usize, frac: f32, _done: bool) {
    let Some(Some(v)) = with(|s| {
        let m = s.mons.get_mut(i).filter(|m| m.ok)?;
        m.cur = m.min + ((m.max - m.min) as f32 * frac).round() as u32;
        Some(m.cur)
    }) else {
        return;
    };
    if let Ok(mut p) = PENDING.lock() {
        p.retain(|(k, _)| *k != i);
        p.push((i, v));
    }
    if SETTING.swap(true, Ordering::AcqRel) {
        return; // läuft schon, nimmt den neuen Wert mit
    }
    std::thread::spawn(|| loop {
        let work: Vec<(usize, u32)> = PENDING.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default();
        if work.is_empty() {
            SETTING.store(false, Ordering::Release);
            let again = PENDING.lock().map(|p| !p.is_empty()).unwrap_or(false);
            if again && !SETTING.swap(true, Ordering::AcqRel) {
                continue;
            }
            return;
        }
        if let Some(d) = dxva() {
            for_each_monitor(&d, |idx, h, _| {
                if let Some((_, v)) = work.iter().find(|(k, _)| *k == idx) {
                    unsafe { (d.set)(h, *v) };
                }
            });
        }
    });
}

// ---------------------------------------------------------------- Audio (Core Audio, COM)

const CLSID_ENUMERATOR: GUID = GUID::from_u128(0xBCDE0395_E52F_467C_8E3D_C4579291692E);
const IID_ENUMERATOR: GUID = GUID::from_u128(0xA95664D2_9614_4F35_A746_DE8DB63617E6);
const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
const IID_POLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);

#[repr(C)]
struct PropKey {
    fmtid: GUID,
    pid: u32,
}
const PKEY_FRIENDLY_NAME: PropKey = PropKey { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };

struct Com(*mut c_void);

impl Com {
    fn create(clsid: &GUID, iid: &GUID) -> Option<Com> {
        let mut p: *mut c_void = null_mut();
        let hr = unsafe { CoCreateInstance(clsid, null_mut(), CLSCTX_ALL, iid, &mut p) };
        (hr >= 0 && !p.is_null()).then_some(Com(p))
    }
    fn f(&self, i: usize) -> usize {
        unsafe { *(*(self.0 as *const *const usize)).add(i) }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe {
            let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(self.f(2));
            release(self.0);
        }
    }
}

unsafe fn take_wstr(p: *mut u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while *p.add(n) != 0 && n < 4096 {
        n += 1;
    }
    let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
    CoTaskMemFree(p as *const c_void);
    s
}

/// (Name, Geräte-ID, Standard?) aller aktiven Wiedergabegeräte.
fn list_audio() -> Vec<(String, String, bool)> {
    list_endpoints(0)
}

/// (Name, Geräte-ID, Standard?) aller aktiven Mikrofone/Aufnahmegeräte.
pub fn list_capture() -> Vec<(String, String, bool)> {
    list_endpoints(1)
}

/// flow: 0 = eRender, 1 = eCapture
fn list_endpoints(flow: i32) -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    let Some(en) = Com::create(&CLSID_ENUMERATOR, &IID_ENUMERATOR) else { return out };
    unsafe {
        type Enum = unsafe extern "system" fn(*mut c_void, i32, u32, *mut *mut c_void) -> i32;
        type Default_ = unsafe extern "system" fn(*mut c_void, i32, i32, *mut *mut c_void) -> i32;
        type Count = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;
        type Item = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
        type OpenStore = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
        type GetId = unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32;
        type GetValue = unsafe extern "system" fn(*mut c_void, *const PropKey, *mut [u64; 3]) -> i32;

        let id_of = |dev: &Com| {
            let mut p: *mut u16 = null_mut();
            let f: GetId = std::mem::transmute(dev.f(5));
            if f(dev.0, &mut p) >= 0 {
                take_wstr(p)
            } else {
                String::new()
            }
        };
        let mut def: *mut c_void = null_mut();
        let default_id = {
            let f: Default_ = std::mem::transmute(en.f(4));
            if f(en.0, flow, 0, &mut def) >= 0 && !def.is_null() {
                id_of(&Com(def))
            } else {
                String::new()
            }
        };
        let mut coll: *mut c_void = null_mut();
        let f: Enum = std::mem::transmute(en.f(3));
        if f(en.0, flow, 1 /* ACTIVE */, &mut coll) < 0 || coll.is_null() {
            return out;
        }
        let coll = Com(coll);
        let mut n = 0u32;
        let count: Count = std::mem::transmute(coll.f(3));
        count(coll.0, &mut n);
        for i in 0..n.min(32) {
            let mut d: *mut c_void = null_mut();
            let item: Item = std::mem::transmute(coll.f(4));
            if item(coll.0, i, &mut d) < 0 || d.is_null() {
                continue;
            }
            let dev = Com(d);
            let id = id_of(&dev);
            let mut st: *mut c_void = null_mut();
            let open: OpenStore = std::mem::transmute(dev.f(4));
            let mut name = String::new();
            if open(dev.0, 0, &mut st) >= 0 && !st.is_null() {
                let store = Com(st);
                let mut pv = [0u64; 3];
                let get: GetValue = std::mem::transmute(store.f(5));
                if get(store.0, &PKEY_FRIENDLY_NAME, &mut pv) >= 0 {
                    if pv[0] as u16 == 31 {
                        name = take_wstr(pv[1] as *mut u16); // VT_LPWSTR
                    } else if pv[0] as u16 != 0 {
                        windows_sys::Win32::System::Com::StructuredStorage::PropVariantClear(pv.as_mut_ptr().cast());
                    }
                }
            }
            if !id.is_empty() {
                let def = id == default_id;
                out.push((if name.is_empty() { tr!("Audiogerät", "Audio device").into() } else { name }, id, def));
            }
        }
    }
    out
}

fn refresh_audio() {
    ensure_skip_loaded();
    let list = list_audio();
    with(|s| s.audio = list);
}

/// Für das Tray-Menü: (Name, Standard?)
pub fn audio_devices() -> Vec<(String, bool)> {
    refresh_audio();
    with(|s| s.audio.iter().map(|(n, _, d)| (n.clone(), *d)).collect()).unwrap_or_default()
}

pub fn set_audio(i: usize) {
    let Some(Some((name, id))) = with(|s| s.audio.get(i).map(|(n, id, _)| (n.clone(), id.clone()))) else { return };
    let Some(pc) = Com::create(&CLSID_POLICY_CONFIG, &IID_POLICY_CONFIG) else {
        crate::toast::show(tr!("Audio-Ausgang konnte nicht umgeschaltet werden", "Could not switch the audio output"));
        return;
    };
    let wid = crate::util::wide(&id);
    let ok = unsafe {
        type SetDef = unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32;
        let f: SetDef = std::mem::transmute(pc.f(13));
        // Rollen: Konsole, Multimedia, Kommunikation
        (0..3).all(|role| f(pc.0, wid.as_ptr(), role) >= 0)
    };
    crate::toast::show(&if ok { format!("Audio: {name}") } else { tr!("Audio-Ausgang konnte nicht umgeschaltet werden", "Could not switch the audio output").into() });
    refresh_audio();
    crate::settings::invalidate();
}

// ---------------------------------------------------------------- Auswahl fürs Tastenkürzel
// Gespeichert in %APPDATA%\BitCubby\audio.cfg: je Zeile eine Endpunkt-ID, die übersprungen wird.
// So sind neue Geräte automatisch dabei, bis man sie abhakt.

const MAX_SKIP: usize = 64;

fn skip_path() -> Option<std::path::PathBuf> {
    crate::config::path().map(|p| p.with_file_name("audio.cfg"))
}

/// Endpunkt-IDs sehen aus wie „{0.0.0.00000000}.{GUID}“ – alles andere wird verworfen.
fn id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_hexdigit() || matches!(b, b'{' | b'}' | b'.' | b'-'))
}

fn ensure_skip_loaded() {
    if with(|s| s.skip_loaded).unwrap_or(true) {
        return;
    }
    let list: Vec<String> = skip_path()
        .and_then(|p| std::fs::metadata(&p).ok().filter(|m| m.len() < 16 * 1024).and_then(|_| std::fs::read_to_string(p).ok()))
        .map(|t| t.lines().map(|l| l.trim().to_string()).filter(|l| id_ok(l)).take(MAX_SKIP).collect())
        .unwrap_or_default();
    with(|s| {
        s.skip = list;
        s.skip_loaded = true;
    });
}

fn save_skip(list: &[String]) {
    let Some(p) = skip_path() else { return };
    let mut t = String::from("# BitCubby – Audio-Geräte, die das Tastenkürzel überspringt\n");
    for id in list.iter().filter(|i| id_ok(i)).take(MAX_SKIP) {
        t.push_str(id);
        t.push('\n');
    }
    let tmp = p.with_extension("cfg.tmp");
    if std::fs::write(&tmp, t).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

fn toggle_cycle(i: usize) {
    ensure_skip_loaded();
    let list = with(|s| {
        let id = s.audio.get(i)?.1.clone();
        if !id_ok(&id) {
            return None;
        }
        if let Some(k) = s.skip.iter().position(|x| *x == id) {
            s.skip.remove(k);
        } else if s.skip.len() < MAX_SKIP {
            s.skip.push(id);
        }
        Some(s.skip.clone())
    })
    .flatten();
    if let Some(l) = list {
        save_skip(&l);
    }
}

/// Tastenkürzel: zum nächsten angehakten Wiedergabegerät.
pub fn next_audio() {
    refresh_audio();
    ensure_skip_loaded();
    let next = with(|s| {
        let n = s.audio.len();
        let cur = s.audio.iter().position(|a| a.2);
        let start = cur.unwrap_or(n.saturating_sub(1));
        (1..=n).map(|k| (start + k) % n).find(|&j| Some(j) != cur && !s.skip.contains(&s.audio[j].1))
    })
    .flatten();
    match next {
        Some(i) => set_audio(i),
        None => crate::toast::show(tr!("Kein weiteres Gerät angehakt – siehe Monitor & Ton", "No other device ticked – see Display & sound")),
    }
}

// ---------------------------------------------------------------- Seite

pub fn act(_hwnd: HWND, t: T) {
    match t {
        T::BrightRefresh => {
            with(|s| s.loaded = false);
            refresh();
        }
        T::Audio(i) => set_audio(i),
        T::AudioCycle(i) => toggle_cycle(i),
        _ => {}
    }
    crate::settings::invalidate();
}

pub fn page(p: &mut P, scroll: i32) -> i32 {
    let x = CX;
    let w = p.w - 34.0 - x;
    let top = 76.0;
    let view_h = p.h - 24.0 - top;
    let clip = p.r(x - 2.0, top, w + 4.0, view_h);
    p.c.set_clip(Some(clip));
    let before = p.regions.len();
    let y0 = top - scroll as f32 / p.s;
    let mut y = y0;
    ST.with(|c| {
        let Ok(s) = c.try_borrow() else { return };
        p.text_c(tr!("Helligkeit", "Brightness"), x, y + 12.0, 14.0, Weight::Semi, C_FG, w);
        crate::settings::buttons_right(p, x + w, y - 2.0, &[(tr!("Neu einlesen", "Refresh"), 0, Act::Tool(T::BrightRefresh))]);
        y += 34.0;
        if s.loading && s.mons.is_empty() {
            p.text_c(tr!("Monitore werden abgefragt …", "Querying monitors …"), x, y + 8.0, 12.5, Weight::Normal, C_MUTED, w);
            y += 30.0;
        } else if s.mons.is_empty() {
            p.text_c(tr!("Keine Monitore gefunden.", "No monitors found."), x, y + 8.0, 12.5, Weight::Normal, C_MUTED, w);
            y += 30.0;
        } else {
            let rh = 70.0;
            p.card(x, y, w, rh * s.mons.len() as f32);
            for (i, m) in s.mons.iter().enumerate() {
                let ry = y + i as f32 * rh;
                if i > 0 {
                    p.line(x + 16.0, ry, w - 32.0);
                }
                p.text_c(&m.name, x + 18.0, ry + 22.0, 13.0, Weight::Semi, C_FG, w - 120.0);
                if m.ok {
                    let pct = ((m.cur - m.min) as f32 / (m.max - m.min) as f32 * 100.0).round();
                    let v = format!("{pct} %");
                    let vw = p.text_w(&v, 12.5, Weight::Normal);
                    p.text_c(&v, x + w - 18.0 - vw, ry + 22.0, 12.5, Weight::Normal, C_MUTED, 80.0);
                    p.slider(x + 18.0, ry + 48.0, w - 36.0, pct / 100.0, true, Act::Tool(T::Bright(i)));
                } else {
                    p.text_c(
                        tr!("Nicht steuerbar: Laptop-Bildschirm (dann Win+A) oder DDC/CI im Monitor-Menü ausgeschaltet.", "Not controllable: laptop screen (use Win+A) or DDC/CI turned off in the monitor menu."),
                        x + 18.0,
                        ry + 46.0,
                        11.5,
                        Weight::Normal,
                        C_MUTED,
                        w - 36.0,
                    );
                }
            }
            y += rh * s.mons.len() as f32;
        }
        y += 30.0;
        p.text_c(tr!("Audio-Ausgabe", "Audio output"), x, y + 12.0, 14.0, Weight::Semi, C_FG, w);
        if !s.audio.is_empty() {
            let t = tr!("Beim Kürzel dabei", "Include in hotkey");
            let tw = p.text_w(t, 11.5, Weight::Normal);
            p.text_c(t, x + w - 8.0 - tw, y + 14.0, 11.5, Weight::Normal, C_MUTED, 160.0);
        }
        y += 34.0;
        if s.audio.is_empty() {
            p.text_c(tr!("Keine Wiedergabegeräte gefunden.", "No playback devices found."), x, y + 8.0, 12.5, Weight::Normal, C_MUTED, w);
            y += 30.0;
        } else {
            let rh = 46.0;
            p.card(x, y, w, rh * s.audio.len() as f32);
            for (i, (name, _, def)) in s.audio.iter().enumerate() {
                let ry = y + i as f32 * rh;
                if i > 0 {
                    p.line(x + 16.0, ry, w - 32.0);
                }
                let a = Act::Tool(T::Audio(i));
                let r = p.rf(x + 4.0, ry + 3.0, w - 8.0, rh - 6.0);
                if p.hot(a) && !def {
                    p.c.fill_rrect(r, 8.0 * p.s, windows_rgba_hover());
                }
                let cx = (x + 26.0) * p.s;
                let cy = (ry + rh / 2.0) * p.s;
                let acc = p.accent;
                p.c.fill_circle(cx, cy, 8.0 * p.s, if *def { acc } else { crate::gfx::Rgba::new(255, 255, 255, 40) });
                if *def {
                    p.c.fill_circle(cx, cy, 3.5 * p.s, crate::settings::C_BG);
                }
                p.text_c(name, x + 46.0, ry + rh / 2.0, 13.0, if *def { Weight::Semi } else { Weight::Normal }, C_FG, w - 220.0);
                if *def {
                    let t = tr!("Standard", "Default");
                    let tw = p.text_w(t, 11.5, Weight::Normal);
                    p.text_c(t, x + w - 74.0 - tw, ry + rh / 2.0, 11.5, Weight::Normal, C_MUTED, 100.0);
                }
                let rr = p.r(x, ry, w, rh);
                p.region(rr, a);
                // Haken: gehört das Gerät zum Durchschalten per Tastenkürzel?
                let on = !s.skip.contains(&s.audio[i].1);
                let ca = Act::Tool(T::AudioCycle(i));
                let bx = x + w - 40.0;
                let br = p.rf(bx, ry + rh / 2.0 - 10.0, 20.0, 20.0);
                if on {
                    p.c.fill_rrect(br, 5.0 * p.s, acc);
                    p.text_c("✓", bx + 4.0, ry + rh / 2.0, 13.0, Weight::Semi, crate::settings::C_BG, 16.0);
                } else {
                    let col = if p.hot(ca) { crate::gfx::Rgba::new(255, 255, 255, 140) } else { crate::gfx::Rgba::new(255, 255, 255, 80) };
                    p.c.stroke_rrect(br, 5.0 * p.s, 1.5 * p.s, col);
                }
                let hit = p.r(bx - 12.0, ry, 52.0, rh);
                p.region(hit, ca);
            }
            y += rh * s.audio.len() as f32;
        }
        y += 12.0;
        y += crate::keys::audio_row(p, x, y, w);
        p.text_c(tr!("Auch im Tray-Menü → Audio-Ausgabe.", "Also in the tray menu → Audio output."), x, y + 6.0, 11.5, Weight::Normal, C_FAINT, w);
        y += 30.0;
    });
    p.c.set_clip(None);
    prune_regions(p, before, clip);
    (((y - y0) - view_h) * p.s).max(0.0) as i32
}

fn windows_rgba_hover() -> crate::gfx::Rgba {
    crate::gfx::Rgba::new(255, 255, 255, 10)
}
