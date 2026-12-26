//! Hardware auslesen: Gerät, Prozessor, Arbeitsspeicher, Grafik, Laufwerke mit Gesundheit,
//! Bildschirm, Akku, Windows. Nur lesen – kein Netz, keine Treiber, keine Dienste.
//!
//! Quellen: die SMBIOS-Tabelle der Firmware, Geräteschnittstellen von Windows (SetupAPI,
//! Abfragen an Laufwerke und Akkus) und die Registry – alles ohne Adminrechte.
//! Nur die Gesundheitswerte mancher Laufwerke gibt Windows erst mit Adminrechten heraus.
//! Dafür startet BitCubby auf Wunsch (UAC-Abfrage) sich selbst mit `--disk-health`:
//! Dieser Modus öffnet die Laufwerke nur lesend, schickt reine Zahlen per WM_COPYDATA an
//! das laufende BitCubby (nach Prüfung, dass es wirklich dieselbe EXE ist) und endet sofort.
//! Seriennummern bleiben verborgen, bis man sie ausdrücklich einblendet.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::core::GUID;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    DICS_FLAG_GLOBAL, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, DIREG_DEV, DIREG_DRV, SP_DEVICE_INTERFACE_DATA, SP_DEVINFO_DATA,
};
use windows_sys::Win32::Foundation::{CloseHandle, GlobalFree, ERROR_SUCCESS, GENERIC_READ, HANDLE, HWND, INVALID_HANDLE_VALUE, SYSTEMTIME};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData, COPYDATASTRUCT};
use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Registry::{RegCloseKey, RegGetValueW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_NOEXPAND, RRF_RT_ANY};
use windows_sys::Win32::System::SystemInformation::{
    GetFirmwareType, GetLocalTime, GetLogicalProcessorInformationEx, GetPhysicallyInstalledSystemMemory, GetSystemFirmwareTable, FIRMWARE_TYPE,
};
use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::UI::Controls::Dialogs::{
    OFN_DONTADDTORECENT, OFN_EXPLORER, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetWindowThreadProcessId, SendMessageTimeoutW, MB_ICONWARNING, MB_OK, SMTO_ABORTIFHUNG, SW_HIDE, WM_COPYDATA,
};

use crate::settings::{buttons_right, prune_regions, Act, P, CX, C_DANGER, C_FG, C_MUTED, C_OK, C_WARN};
use crate::text::Weight;
use crate::tools::T;
use crate::util::{trim_nul, wide};
use crate::{bg, shell, tool_state};

/// Befehlszeile für den erhöhten Lesemodus (nur Plattengesundheit).
pub const ARG_HEALTH: &str = "--disk-health";
/// Kennung für WM_COPYDATA: Gesundheitswerte aus dem erhöhten Lesemodus
pub const COPY_HEALTH: usize = 0x4243_4448; // "BCDH"
/// Höchstgröße dieser Nachricht
pub const MAX_WIRE: usize = 8 * 1024;
const MAX_DRIVES: u32 = 32;

// ---------------------------------------------------------------- Datenmodell

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone {
    Normal,
    Ok,
    Warn,
    Bad,
    Muted,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub label: String,
    pub value: String,
    pub tone: Tone,
    /// Seriennummern u. Ä.: nur auf Wunsch anzeigen und exportieren
    pub secret: bool,
    pub act: Option<T>,
}

fn row(label: &str, value: impl Into<String>) -> Row {
    Row { label: label.into(), value: value.into(), tone: Tone::Normal, secret: false, act: None }
}

fn row_t(label: &str, value: impl Into<String>, tone: Tone) -> Row {
    Row { tone, ..row(label, value) }
}

fn secret(label: &str, value: impl Into<String>) -> Row {
    Row { secret: true, ..row(label, value) }
}

#[derive(Clone, Debug)]
pub struct Section {
    pub title: String,
    pub rows: Vec<Row>,
}

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Health {
    pub critical: bool,
    pub predict_fail: bool,
    pub life_left: Option<u8>,
    pub hours: Option<u64>,
    pub cycles: Option<u64>,
    pub temp_c: Option<u32>,
    pub written: Option<u128>,
    pub media_errors: Option<u64>,
    pub realloc: Option<u64>,
    pub pending: Option<u64>,
    pub uncorrect: Option<u64>,
    pub spare_low: bool,
}

#[derive(Clone)]
struct Drive {
    idx: u32,
    model: String,
    serial: String,
    size: u64,
    bus: u32,
    ssd: Option<bool>,
    health: Option<Health>,
    /// erhöhter Lesemodus lief bereits für dieses Laufwerk
    tried_admin: bool,
}

#[derive(Clone, Default)]
struct Info {
    summary: String,
    file_name: String,
    pre: Vec<Section>,
    drives: Vec<Drive>,
    post: Vec<Section>,
}

#[derive(Default)]
struct State {
    info: Option<Info>,
    busy: bool,
    loaded: bool,
    secret: bool,
    waiting_admin: bool,
}

tool_state!(State);

// ---------------------------------------------------------------- Zahlen und Texte

fn int(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(if crate::i18n::en() { ',' } else { '.' });
        }
        out.push(c);
    }
    out
}

fn dec1(v: f64) -> String {
    let s = format!("{v:.1}");
    let s = s.strip_suffix(".0").map(str::to_string).unwrap_or(s);
    if crate::i18n::en() { s } else { s.replace('.', ",") }
}

/// Laufwerksgröße wie auf dem Karton (dezimal): „512 GB“, „2 TB“
fn disk_size(b: u64) -> String {
    let gb = b as f64 / 1e9;
    if gb >= 1000.0 {
        format!("{} TB", dec1(gb / 1000.0))
    } else {
        format!("{} GB", gb.round() as u64)
    }
}

fn data_amount(b: u128) -> String {
    let gb = b as f64 / 1e9;
    if gb >= 1000.0 {
        format!("{} TB", dec1(gb / 1000.0))
    } else {
        format!("{} GB", dec1(gb))
    }
}

/// Arbeitsspeicher (binär, wie üblich angegeben): „16 GB“
fn ram_size(mb: u64) -> String {
    if mb >= 1024 {
        format!("{} GB", dec1(mb as f64 / 1024.0))
    } else {
        format!("{mb} MB")
    }
}

/// Platzhalter der Hersteller („To Be Filled By O.E.M.“ usw.) erkennen
fn junk(s: &str) -> bool {
    let l = s.trim().to_ascii_lowercase();
    const J: [&str; 24] = [
        "to be filled by o.e.m.",
        "to be filled by oem",
        "default string",
        "system product name",
        "system manufacturer",
        "system version",
        "system serial number",
        "not specified",
        "not applicable",
        "not available",
        "none",
        "unknown",
        "o.e.m.",
        "oem",
        "0123456789",
        "123456789",
        "base board product name",
        "base board serial number",
        "type1productconfigid",
        "sku",
        "invalid",
        "n/a",
        "chassis manufacture",
        "undefined",
    ];
    l.is_empty() || J.contains(&l.as_str()) || l.chars().all(|c| matches!(c, '0' | ' ' | '.' | '-' | 'x' | 'f' | '?'))
}

fn clean(s: &str) -> Option<String> {
    let t: String = s.chars().filter(|c| !c.is_control()).collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    (!junk(&t)).then_some(t)
}

/// „Intel(R) Core(TM) i5-1135G7 CPU @ 2.40GHz“ → „Intel Core i5-1135G7“
fn tidy(s: &str) -> String {
    let mut t = s.replace("(R)", "").replace("(r)", "").replace("(TM)", "").replace("(tm)", "").replace("®", "").replace("™", "");
    if let Some(i) = t.find(" @ ") {
        t.truncate(i);
    }
    let words: Vec<&str> = t.split_whitespace().filter(|w| *w != "CPU" && *w != "Processor").collect();
    let mut out = words.join(" ");
    for suffix in [" with Radeon Graphics", " w/ Radeon Graphics", " with Radeon Vega Mobile Gfx", " with Radeon Vega Graphics"] {
        if let Some(x) = out.strip_suffix(suffix) {
            out = x.to_string();
        }
    }
    out
}

fn maker(s: &str) -> String {
    let l = s.to_ascii_lowercase();
    let map: [(&str, &str); 16] = [
        ("lenovo", "Lenovo"),
        ("hewlett", "HP"),
        ("hp", "HP"),
        ("dell", "Dell"),
        ("asustek", "ASUS"),
        ("asus", "ASUS"),
        ("micro-star", "MSI"),
        ("acer", "Acer"),
        ("gigabyte", "Gigabyte"),
        ("microsoft", "Microsoft"),
        ("fujitsu", "Fujitsu"),
        ("medion", "Medion"),
        ("samsung", "Samsung"),
        ("toshiba", "Toshiba"),
        ("dynabook", "Dynabook"),
        ("apple", "Apple"),
    ];
    for (k, v) in map {
        if l == k || l.starts_with(&format!("{k} ")) || l.starts_with(&format!("{k},")) || l.starts_with(&format!("{k}-")) || (k.len() > 4 && l.starts_with(k)) {
            return v.to_string();
        }
    }
    s.to_string()
}

fn html_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(c),
        }
    }
    o
}

// ---------------------------------------------------------------- Registry

fn reg_get(root: HKEY, sub: Option<&str>, name: &str) -> Option<(u32, Vec<u8>)> {
    let subw = sub.map(wide);
    let namew = wide(name);
    let sp = subw.as_ref().map_or(null(), |s| s.as_ptr());
    let mut ty = 0u32;
    let mut buf = vec![0u8; 4096];
    let mut len = buf.len() as u32;
    let rc = unsafe { RegGetValueW(root, sp, namew.as_ptr(), RRF_RT_ANY | RRF_NOEXPAND, &mut ty, buf.as_mut_ptr().cast(), &mut len) };
    if rc != ERROR_SUCCESS {
        return None;
    }
    buf.truncate((len as usize).min(4096));
    Some((ty, buf))
}

fn utf16_bytes(b: &[u8]) -> String {
    let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(trim_nul(&w))
}

fn reg_str(root: HKEY, sub: Option<&str>, name: &str) -> Option<String> {
    let (ty, b) = reg_get(root, sub, name)?;
    // REG_SZ = 1, REG_EXPAND_SZ = 2
    if ty != 1 && ty != 2 {
        return None;
    }
    clean(&utf16_bytes(&b))
}

fn reg_num(root: HKEY, sub: Option<&str>, name: &str) -> Option<u64> {
    let (_, b) = reg_get(root, sub, name)?;
    match b.len() {
        4 => Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64),
        8 => Some(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])),
        _ => None,
    }
}

// ---------------------------------------------------------------- SMBIOS

struct Sm<'a> {
    ty: u8,
    f: &'a [u8],
    strs: Vec<String>,
}

impl Sm<'_> {
    fn b(&self, o: usize) -> Option<u8> {
        self.f.get(o).copied()
    }
    fn w(&self, o: usize) -> Option<u16> {
        Some(u16::from_le_bytes([*self.f.get(o)?, *self.f.get(o + 1)?]))
    }
    fn d(&self, o: usize) -> Option<u32> {
        Some(u32::from_le_bytes([*self.f.get(o)?, *self.f.get(o + 1)?, *self.f.get(o + 2)?, *self.f.get(o + 3)?]))
    }
    fn q(&self, o: usize) -> Option<u64> {
        Some(self.d(o)? as u64 | (self.d(o + 4)? as u64) << 32)
    }
    fn s(&self, o: usize) -> Option<String> {
        let i = self.b(o)? as usize;
        if i == 0 {
            return None;
        }
        self.strs.get(i - 1).and_then(|s| clean(s))
    }
}

fn firmware_table(provider: &[u8; 4], id: u32) -> Vec<u8> {
    let sig = u32::from_be_bytes(*provider);
    unsafe {
        let n = GetSystemFirmwareTable(sig, id, null_mut(), 0);
        if n == 0 || n > 1 << 20 {
            return Vec::new();
        }
        let mut buf = vec![0u8; n as usize];
        if GetSystemFirmwareTable(sig, id, buf.as_mut_ptr().cast(), n) != n {
            return Vec::new();
        }
        buf
    }
}

/// Rohdaten von GetSystemFirmwareTable('RSMB') in Strukturen zerlegen (mit Grenzprüfung).
fn parse_smbios(raw: &[u8]) -> Vec<Sm<'_>> {
    let mut out = Vec::new();
    if raw.len() < 8 {
        return out;
    }
    let len = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize;
    let data = &raw[8..raw.len().min(8usize.saturating_add(len))];
    let mut p = 0usize;
    while p + 4 <= data.len() && out.len() < 2000 {
        let ty = data[p];
        let l = data[p + 1] as usize;
        if l < 4 || p + l > data.len() {
            break;
        }
        let f = &data[p..p + l];
        let mut q = p + l;
        let mut strs = Vec::new();
        if data.get(q) == Some(&0) {
            q += 2;
        } else {
            loop {
                let start = q;
                while q < data.len() && data[q] != 0 {
                    q += 1;
                }
                if q >= data.len() {
                    return out;
                }
                strs.push(String::from_utf8_lossy(&data[start..q]).into_owned());
                q += 1;
                if data.get(q) == Some(&0) {
                    q += 1;
                    break;
                }
                if q >= data.len() {
                    return out;
                }
            }
        }
        out.push(Sm { ty, f, strs });
        if ty == 127 {
            break;
        }
        p = q;
    }
    out
}

/// (Bauform, mobil)
fn chassis(t: u8) -> Option<(&'static str, bool)> {
    Some(match t & 0x7F {
        3 | 4 | 6 | 7 => (tr!("Desktop-PC", "Desktop PC"), false),
        5 => (tr!("Kompakt-PC", "Compact PC"), false),
        8 | 9 | 10 | 14 => ("Notebook", true),
        13 => (tr!("All-in-One-PC", "All-in-one PC"), false),
        15 | 16 => (tr!("Mini-PC", "Mini PC"), false),
        17 | 23 | 28 | 29 => ("Server", false),
        24 => (tr!("Desktop-PC", "Desktop PC"), false),
        30 => ("Tablet", true),
        31 => ("Convertible (2-in-1)", true),
        32 => (tr!("Tablet mit Tastatur (2-in-1)", "Tablet with keyboard (2-in-1)"), true),
        34 | 36 => (tr!("Embedded-PC", "Embedded PC"), false),
        35 => (tr!("Mini-PC", "Mini PC"), false),
        _ => return None,
    })
}

fn mem_type(t: u8) -> Option<&'static str> {
    Some(match t {
        0x12 => "DDR",
        0x13 => "DDR2",
        0x18 => "DDR3",
        0x1A => "DDR4",
        0x1B => "LPDDR",
        0x1C => "LPDDR2",
        0x1D => "LPDDR3",
        0x1E => "LPDDR4",
        0x22 => "DDR5",
        0x23 => "LPDDR5",
        _ => return None,
    })
}

fn jedec(s: &str) -> String {
    let u = s.trim().to_ascii_uppercase();
    let n = match u.as_str() {
        "80CE" | "CE00" | "00CE" | "CE" => "Samsung",
        "80AD" | "AD00" | "00AD" | "AD" => "SK hynix",
        "802C" | "2C00" | "002C" | "2C" => "Micron",
        "859B" | "9B85" => "Crucial",
        "0198" | "9801" => "Kingston",
        "04CD" | "CD04" => "G.Skill",
        "029E" | "9E02" => "Corsair",
        "04EF" | "EF04" => "Team Group",
        "8551" => "Qimonda",
        "80C2" => "Nanya",
        _ => return s.to_string(),
    };
    n.to_string()
}

// ---------------------------------------------------------------- Prozessor

fn cpuid_brand() -> Option<String> {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::__cpuid;
        #[allow(unused_unsafe)]
        let max = unsafe { __cpuid(0x8000_0000) }.eax;
        if max < 0x8000_0004 {
            return None;
        }
        let mut b = Vec::with_capacity(48);
        for leaf in 0x8000_0002u32..=0x8000_0004 {
            #[allow(unused_unsafe)]
            let r = unsafe { __cpuid(leaf) };
            for v in [r.eax, r.ebx, r.ecx, r.edx] {
                b.extend_from_slice(&v.to_le_bytes());
            }
        }
        let s = String::from_utf8_lossy(&b).trim_matches(char::from(0)).trim().to_string();
        clean(&s)
    }
    #[cfg(not(target_arch = "x86_64"))]
    None
}

/// (Kerne, Threads, Performance-Kerne, Effizienz-Kerne)
fn cores() -> Option<(u32, u32, u32, u32)> {
    unsafe {
        let mut len = 0u32;
        GetLogicalProcessorInformationEx(0, null_mut(), &mut len);
        if len == 0 || len > 1 << 20 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        if GetLogicalProcessorInformationEx(0, buf.as_mut_ptr().cast(), &mut len) == 0 {
            return None;
        }
        buf.truncate(len as usize);
        Some(parse_cores(&buf))
    }
}

fn parse_cores(buf: &[u8]) -> (u32, u32, u32, u32) {
    let rd32 = |o: usize| buf.get(o..o + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (mut cores, mut threads) = (0u32, 0u32);
    let mut classes = Vec::new();
    let mut off = 0usize;
    while off + 8 <= buf.len() {
        let rel = rd32(off);
        let size = rd32(off + 4) as usize;
        if size < 8 || off + size > buf.len() {
            break;
        }
        if rel == 0 && size >= 32 {
            cores += 1;
            classes.push(buf[off + 9]);
            let gc = u16::from_le_bytes([buf[off + 30], buf[off + 31]]) as usize;
            for g in 0..gc.min(64) {
                let m = off + 32 + g * 16;
                if let Some(b) = buf.get(m..m + 8) {
                    threads += u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]).count_ones();
                }
            }
        }
        off += size;
    }
    let top = classes.iter().copied().max().unwrap_or(0);
    let (p, e) = if top > 0 {
        let p = classes.iter().filter(|&&c| c == top).count() as u32;
        (p, cores - p)
    } else {
        (0, 0)
    };
    (cores, threads, p, e)
}

// ---------------------------------------------------------------- SetupAPI

type GetClassDevs = unsafe extern "system" fn(*const GUID, *const u16, HWND, u32) -> isize;
type EnumInfo = unsafe extern "system" fn(isize, u32, *mut SP_DEVINFO_DATA) -> i32;
type OpenDevRegKey = unsafe extern "system" fn(isize, *const SP_DEVINFO_DATA, u32, u32, u32, u32) -> HKEY;
type EnumIfaces = unsafe extern "system" fn(isize, *const SP_DEVINFO_DATA, *const GUID, u32, *mut SP_DEVICE_INTERFACE_DATA) -> i32;
type IfaceDetail = unsafe extern "system" fn(isize, *const SP_DEVICE_INTERFACE_DATA, *mut u8, u32, *mut u32, *mut SP_DEVINFO_DATA) -> i32;
type Destroy = unsafe extern "system" fn(isize) -> i32;

struct Setup {
    get_devs: GetClassDevs,
    enum_info: EnumInfo,
    open_key: OpenDevRegKey,
    enum_ifaces: EnumIfaces,
    detail: IfaceDetail,
    destroy: Destroy,
}

impl Setup {
    fn load() -> Option<Setup> {
        let l = "setupapi.dll";
        let a = shell::sys32(l, c"SetupDiGetClassDevsW")?;
        let b = shell::sys32(l, c"SetupDiEnumDeviceInfo")?;
        let c = shell::sys32(l, c"SetupDiOpenDevRegKey")?;
        let d = shell::sys32(l, c"SetupDiEnumDeviceInterfaces")?;
        let e = shell::sys32(l, c"SetupDiGetDeviceInterfaceDetailW")?;
        let f = shell::sys32(l, c"SetupDiDestroyDeviceInfoList")?;
        unsafe {
            Some(Setup {
                get_devs: std::mem::transmute::<usize, GetClassDevs>(a),
                enum_info: std::mem::transmute::<usize, EnumInfo>(b),
                open_key: std::mem::transmute::<usize, OpenDevRegKey>(c),
                enum_ifaces: std::mem::transmute::<usize, EnumIfaces>(d),
                detail: std::mem::transmute::<usize, IfaceDetail>(e),
                destroy: std::mem::transmute::<usize, Destroy>(f),
            })
        }
    }

    /// Für jedes vorhandene Gerät einer Klasse: Registry-Schlüssel (Gerät oder Treiber) öffnen.
    fn each_key(&self, class: &GUID, kind: u32, mut f: impl FnMut(HKEY)) {
        unsafe {
            let set = (self.get_devs)(class, null(), null_mut(), DIGCF_PRESENT);
            if set == -1 {
                return;
            }
            for i in 0..64 {
                let mut dev: SP_DEVINFO_DATA = zeroed();
                dev.cbSize = size_of::<SP_DEVINFO_DATA>() as u32;
                if (self.enum_info)(set, i, &mut dev) == 0 {
                    break;
                }
                let hk = (self.open_key)(set, &dev, DICS_FLAG_GLOBAL, 0, kind, KEY_READ);
                if hk.is_null() || std::ptr::eq(hk, INVALID_HANDLE_VALUE) {
                    continue;
                }
                f(hk);
                RegCloseKey(hk);
            }
            (self.destroy)(set);
        }
    }

    /// Gerätepfade aller vorhandenen Schnittstellen einer Art
    fn paths(&self, iface: &GUID) -> Vec<Vec<u16>> {
        let mut out = Vec::new();
        unsafe {
            let set = (self.get_devs)(iface, null(), null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
            if set == -1 {
                return out;
            }
            for i in 0..16 {
                let mut d: SP_DEVICE_INTERFACE_DATA = zeroed();
                d.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
                if (self.enum_ifaces)(set, null(), iface, i, &mut d) == 0 {
                    break;
                }
                // SP_DEVICE_INTERFACE_DETAIL_DATA_W: cbSize (8 unter 64 Bit), dann der Pfad
                let mut buf = vec![0u8; 2048];
                buf[..4].copy_from_slice(&(if size_of::<usize>() == 8 { 8u32 } else { 6 }).to_le_bytes());
                let mut need = 0u32;
                if (self.detail)(set, &d, buf.as_mut_ptr(), buf.len() as u32, &mut need, null_mut()) == 0 {
                    continue;
                }
                let w: Vec<u16> = buf[4..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                let mut p = trim_nul(&w).to_vec();
                p.push(0);
                out.push(p);
            }
            (self.destroy)(set);
        }
        out
    }
}

const GUID_DISPLAY: GUID = GUID::from_u128(0x4d36e968_e325_11ce_bfc1_08002be10318);
const GUID_MONITOR: GUID = GUID::from_u128(0x4d36e96e_e325_11ce_bfc1_08002be10318);
const GUID_BATTERY: GUID = GUID::from_u128(0x72631e54_78a4_11d0_bcf7_00aa00b7b32a);

// ---------------------------------------------------------------- Geräte-Abfragen

struct Dev(HANDLE);

impl Drop for Dev {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

impl Dev {
    fn open(path: &[u16], access: u32) -> Option<Dev> {
        let h = unsafe { CreateFileW(path.as_ptr(), access, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut()) };
        (h != INVALID_HANDLE_VALUE && !h.is_null()).then_some(Dev(h))
    }
    fn disk(i: u32, access: u32) -> Option<Dev> {
        Dev::open(&wide(&format!(r"\\.\PhysicalDrive{i}")), access)
    }
    /// Abfrage, bei der Ein- und Ausgabe im selben Puffer liegen dürfen
    fn ioctl(&self, code: u32, inp: &[u8], out: &mut [u8]) -> Option<usize> {
        let mut n = 0u32;
        let ok = unsafe {
            DeviceIoControl(self.0, code, inp.as_ptr().cast(), inp.len() as u32, out.as_mut_ptr().cast(), out.len() as u32, &mut n, null_mut())
        };
        (ok != 0).then_some((n as usize).min(out.len()))
    }
    fn ioctl_inplace(&self, code: u32, buf: &mut [u8]) -> Option<usize> {
        let mut n = 0u32;
        let p = buf.as_mut_ptr();
        let ok = unsafe { DeviceIoControl(self.0, code, p as *const c_void, buf.len() as u32, p.cast(), buf.len() as u32, &mut n, null_mut()) };
        (ok != 0).then_some((n as usize).min(buf.len()))
    }
}

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
const IOCTL_STORAGE_PREDICT_FAILURE: u32 = 0x002D_1100;
const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
const IOCTL_BATTERY_QUERY_TAG: u32 = 0x0029_4040;
const IOCTL_BATTERY_QUERY_INFORMATION: u32 = 0x0029_4044;

const BUS_ATA: u32 = 3;
const BUS_SATA: u32 = 0x0B;
const BUS_NVME: u32 = 0x11;

fn rd32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map_or(0, |x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}

fn rd64(b: &[u8], o: usize) -> u64 {
    rd32(b, o) as u64 | (rd32(b, o + 4) as u64) << 32
}

fn rd128(b: &[u8], o: usize) -> u128 {
    rd64(b, o) as u128 | (rd64(b, o + 8) as u128) << 64
}

fn cstr_at(b: &[u8], off: u32) -> String {
    let o = off as usize;
    if o == 0 || o >= b.len() {
        return String::new();
    }
    let end = b[o..].iter().position(|&c| c == 0).map_or(b.len(), |p| o + p);
    let s = String::from_utf8_lossy(&b[o..end]);
    clean(&s).unwrap_or_default().trim_end_matches('.').to_string()
}

/// (Modell, Seriennummer, Bus, wechselbar)
fn disk_descriptor(d: &Dev) -> Option<(String, String, u32, bool)> {
    let q = [0u8; 12]; // StorageDeviceProperty, PropertyStandardQuery
    let mut out = vec![0u8; 1024];
    let n = d.ioctl(IOCTL_STORAGE_QUERY_PROPERTY, &q, &mut out)?;
    let b = &out[..n];
    if b.len() < 36 {
        return None;
    }
    let vendor = cstr_at(b, rd32(b, 12));
    let product = cstr_at(b, rd32(b, 16));
    let serial = cstr_at(b, rd32(b, 24));
    let bus = rd32(b, 28);
    let removable = b[10] != 0;
    let model = if vendor.is_empty() || product.to_lowercase().starts_with(&vendor.to_lowercase()) { product } else { format!("{vendor} {product}") };
    Some((model, serial, bus, removable))
}

fn disk_ssd(d: &Dev) -> Option<bool> {
    let mut q = [0u8; 12];
    q[0] = 7; // StorageDeviceSeekPenaltyProperty
    let mut out = [0u8; 12];
    let n = d.ioctl(IOCTL_STORAGE_QUERY_PROPERTY, &q, &mut out)?;
    (n >= 9).then(|| out[8] == 0)
}

fn disk_bytes(d: &Dev) -> Option<u64> {
    let mut out = [0u8; 64];
    let n = d.ioctl(IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], &mut out)?;
    (n >= 32).then(|| rd64(&out, 24))
}

/// NVMe-Gesundheitsprotokoll (Log-Seite 2) über die Speicher-Abfrage von Windows
fn nvme_health(d: &Dev) -> Option<Health> {
    const HDR: usize = 8; // PropertyId + QueryType
    const SPEC: usize = 40; // STORAGE_PROTOCOL_SPECIFIC_DATA
    let mut buf = vec![0u8; HDR + SPEC + 512];
    let put = |b: &mut [u8], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    put(&mut buf, 0, 50); // StorageDeviceProtocolSpecificProperty
    put(&mut buf, 4, 0); // PropertyStandardQuery
    put(&mut buf, 8, 3); // ProtocolTypeNvme
    put(&mut buf, 12, 2); // NVMeDataTypeLogPage
    put(&mut buf, 16, 2); // NVME_LOG_PAGE_HEALTH_INFO
    put(&mut buf, 20, 0);
    put(&mut buf, 24, SPEC as u32); // ProtocolDataOffset
    put(&mut buf, 28, 512); // ProtocolDataLength
    let n = d.ioctl_inplace(IOCTL_STORAGE_QUERY_PROPERTY, &mut buf)?;
    let b = &buf[..n];
    // Antwort: Version, Size, dann STORAGE_PROTOCOL_SPECIFIC_DATA
    let off = rd32(b, 8 + 16) as usize;
    let len = rd32(b, 8 + 20) as usize;
    let start = 8usize.checked_add(off)?;
    if len < 512 || start.checked_add(512)? > b.len() {
        return None;
    }
    Some(parse_nvme(&b[start..start + 512]))
}

fn parse_nvme(l: &[u8]) -> Health {
    let k = u16::from_le_bytes([l[1], l[2]]) as u32;
    let used = l[5];
    Health {
        critical: l[0] & 0x1F != 0,
        spare_low: l[4] > 0 && l[3] < l[4],
        life_left: Some(100 - used.min(100)),
        temp_c: (k > 273 && k < 273 + 150).then(|| k - 273),
        written: Some(rd128(l, 48).saturating_mul(512_000)),
        cycles: Some(rd64(l, 112)),
        hours: Some(rd64(l, 128)),
        media_errors: Some(rd64(l, 160)),
        ..Health::default()
    }
}

/// SATA/ATA: SMART-Werte über die Ausfall-Vorhersage von Windows
fn ata_health(d: &Dev) -> Option<Health> {
    let mut out = vec![0u8; 4 + 512];
    let n = d.ioctl(IOCTL_STORAGE_PREDICT_FAILURE, &[], &mut out)?;
    if n < 4 + 362 {
        return None;
    }
    let h = parse_smart(rd32(&out, 0) != 0, &out[4..n]);
    // ohne jede Angabe: nichts Verwertbares geliefert
    (h.hours.is_some() || h.realloc.is_some() || h.life_left.is_some()).then_some(h)
}

fn parse_smart(predict_fail: bool, v: &[u8]) -> Health {
    let mut h = Health { predict_fail, ..Health::default() };
    let mut life: Option<u8> = None;
    for i in 0..30 {
        let o = 2 + i * 12;
        let Some(a) = v.get(o..o + 12) else { break };
        let id = a[0];
        if id == 0 {
            continue;
        }
        let cur = a[3];
        let raw = u64::from_le_bytes([a[5], a[6], a[7], a[8], a[9], a[10], 0, 0]);
        let raw32 = raw & 0xFFFF_FFFF;
        match id {
            5 => h.realloc = Some(raw32),
            9 => h.hours = Some(raw32),
            12 => h.cycles = Some(raw32),
            194 => {
                let t = a[5] as u32;
                if t > 0 && t < 100 {
                    h.temp_c = Some(t);
                }
            }
            190 if h.temp_c.is_none() => {
                let t = a[5] as u32;
                if t > 0 && t < 100 {
                    h.temp_c = Some(t);
                }
            }
            197 => h.pending = Some(raw32),
            198 => h.uncorrect = Some(raw32),
            // Restlebensdauer laut Hersteller (normierter Wert 0–100)
            231 | 233 | 177 | 202 | 169 if cur <= 100 && cur > 0 => {
                life = Some(life.map_or(cur, |l| l.min(cur)));
            }
            _ => {}
        }
    }
    h.life_left = life;
    h
}

fn read_health(d: &Dev, bus: u32) -> Option<Health> {
    match bus {
        BUS_NVME => nvme_health(d),
        BUS_SATA | BUS_ATA => ata_health(d),
        _ => nvme_health(d).or_else(|| ata_health(d)),
    }
}

/// Nur eingebaute Laufwerke (keine USB-Sticks, SD-Karten, virtuellen Platten)
fn internal_bus(bus: u32) -> bool {
    matches!(bus, 1 | 3 | 8 | 0x0A | 0x0B | 0x11 | 0x12)
}

fn drives() -> Vec<Drive> {
    let mut out = Vec::new();
    for i in 0..MAX_DRIVES {
        let Some(d) = Dev::disk(i, 0) else { continue };
        let Some((model, serial, bus, removable)) = disk_descriptor(&d) else { continue };
        if removable || !internal_bus(bus) {
            continue;
        }
        let size = disk_bytes(&d).unwrap_or(0);
        let ssd = if bus == BUS_NVME { Some(true) } else { disk_ssd(&d) };
        let health = read_health(&d, bus);
        out.push(Drive { idx: i, model, serial, size, bus, ssd, health, tried_admin: false });
    }
    out
}

fn drive_kind(d: &Drive) -> String {
    let media = match d.ssd {
        Some(true) => "SSD",
        Some(false) => tr!("Festplatte (HDD)", "Hard disk (HDD)"),
        None => tr!("Laufwerk", "Drive"),
    };
    match d.bus {
        BUS_NVME => "NVMe-SSD (M.2/PCIe)".into(),
        BUS_SATA | BUS_ATA => format!("SATA-{media}"),
        8 => format!("{media} (RAID)"),
        _ => media.into(),
    }
}

/// Gesamturteil (Ton, Text)
fn verdict(h: &Health) -> (Tone, String) {
    let mut bad = Vec::new();
    let mut warn = Vec::new();
    if h.critical {
        bad.push(tr!("Laufwerk meldet kritischen Zustand", "Drive reports a critical state").to_string());
    }
    if h.predict_fail {
        bad.push(tr!("SMART sagt einen Ausfall voraus", "SMART predicts a failure").to_string());
    }
    if h.spare_low {
        bad.push(tr!("Reserve-Speicher aufgebraucht", "Spare capacity used up").to_string());
    }
    if let Some(n) = h.media_errors.filter(|&n| n > 0) {
        warn.push(trf!("{} Medienfehler", "{} media errors", int(n)));
    }
    if let Some(n) = h.pending.filter(|&n| n > 0) {
        bad.push(trf!("{} schwebende Sektoren", "{} pending sectors", int(n)));
    }
    if let Some(n) = h.uncorrect.filter(|&n| n > 0) {
        bad.push(trf!("{} nicht korrigierbare Sektoren", "{} uncorrectable sectors", int(n)));
    }
    if let Some(n) = h.realloc.filter(|&n| n > 0) {
        warn.push(trf!("{} ersetzte Sektoren", "{} reallocated sectors", int(n)));
    }
    match h.life_left {
        Some(l) if l < 10 => bad.push(tr!("Lebensdauer fast erreicht", "Lifespan almost reached").into()),
        Some(l) if l < 30 => warn.push(tr!("Lebensdauer zu großen Teilen verbraucht", "Lifespan largely used up").into()),
        _ => {}
    }
    if !bad.is_empty() {
        bad.extend(warn);
        (Tone::Bad, trf!("Kritisch – {}", "Critical – {}", bad.join(", ")))
    } else if !warn.is_empty() {
        (Tone::Warn, trf!("Auffällig – {}", "Warning – {}", warn.join(", ")))
    } else {
        (Tone::Ok, tr!("Gut", "Good").into())
    }
}

fn health_rows(h: &Health, ssd: bool) -> Vec<Row> {
    let mut r = Vec::new();
    let (tone, text) = verdict(h);
    r.push(row_t(tr!("Gesundheit", "Health"), text, tone));
    if let Some(l) = h.life_left {
        let t = if l < 10 {
            Tone::Bad
        } else if l < 30 {
            Tone::Warn
        } else {
            Tone::Ok
        };
        r.push(row_t(if ssd { tr!("Restlebensdauer", "Remaining life") } else { tr!("Zustand laut Laufwerk", "Condition reported by drive") }, format!("{l} %"), t));
    }
    if let Some(n) = h.hours {
        r.push(row(tr!("Betriebsstunden", "Power-on hours"), trf!("{} Stunden", "{} hours", int(n))));
    }
    if let Some(n) = h.cycles {
        r.push(row(tr!("Einschaltvorgänge", "Power cycles"), int(n)));
    }
    if let Some(b) = h.written.filter(|&b| b > 0) {
        r.push(row(tr!("Insgesamt geschrieben", "Total written"), data_amount(b)));
    }
    if let Some(t) = h.temp_c {
        r.push(row_t(tr!("Temperatur", "Temperature"), format!("{t} °C"), if t >= 70 { Tone::Warn } else { Tone::Normal }));
    }
    r
}

fn drive_section(d: &Drive, n: usize) -> Section {
    let mut rows = vec![row(tr!("Modell", "Model"), if d.model.is_empty() { tr!("Unbekannt", "Unknown").to_string() } else { d.model.clone() })];
    if d.size > 0 {
        rows.push(row(tr!("Kapazität", "Capacity"), disk_size(d.size)));
    }
    rows.push(row(tr!("Art", "Type"), drive_kind(d)));
    if !d.serial.is_empty() {
        rows.push(secret(tr!("Seriennummer", "Serial number"), d.serial.clone()));
    }
    match &d.health {
        Some(h) => rows.extend(health_rows(h, d.ssd != Some(false))),
        None if d.tried_admin => rows.push(row_t(tr!("Gesundheit", "Health"), tr!("Dieses Laufwerk gibt keine Gesundheitswerte heraus", "This drive does not report health data"), Tone::Muted)),
        None => rows.push(Row { act: Some(T::HwAdmin), ..row_t(tr!("Gesundheit", "Health"), tr!("Nur mit Adminrechten lesbar", "Readable with admin rights only"), Tone::Muted) }),
    }
    Section { title: trf!("Laufwerk {n}", "Drive {n}"), rows }
}

// ---------------------------------------------------------------- Bildschirm (EDID)

#[derive(Debug, PartialEq)]
struct Edid {
    name: Option<String>,
    mfg: String,
    w_mm: u32,
    h_mm: u32,
    res: Option<(u32, u32, u32)>,
}

fn parse_edid(e: &[u8]) -> Option<Edid> {
    if e.len() < 128 || e[..8] != [0, 255, 255, 255, 255, 255, 255, 0] {
        return None;
    }
    if e[..128].iter().fold(0u8, |a, b| a.wrapping_add(*b)) != 0 {
        return None;
    }
    let m = u16::from_be_bytes([e[8], e[9]]);
    let ch = |s: u16| char::from(b'@' + (s & 31) as u8);
    let mfg: String = [ch(m >> 10), ch(m >> 5), ch(m)].iter().collect();
    let (mut w, mut h) = (e[21] as u32 * 10, e[22] as u32 * 10);
    let mut name = None;
    let mut res = None;
    for k in 0..4 {
        let d = &e[54 + 18 * k..72 + 18 * k];
        let clk = u16::from_le_bytes([d[0], d[1]]) as u64;
        if clk != 0 {
            if res.is_none() {
                let hact = d[2] as u64 | ((d[4] as u64 >> 4) << 8);
                let hbl = d[3] as u64 | ((d[4] as u64 & 0xF) << 8);
                let vact = d[5] as u64 | ((d[7] as u64 >> 4) << 8);
                let vbl = d[6] as u64 | ((d[7] as u64 & 0xF) << 8);
                let total = (hact + hbl) * (vact + vbl);
                let hz = (clk * 10_000 + total / 2).checked_div(total).unwrap_or(0);
                let wmm = d[12] as u32 | ((d[14] as u32 >> 4) << 8);
                let hmm = d[13] as u32 | ((d[14] as u32 & 0xF) << 8);
                if wmm > 0 && hmm > 0 {
                    w = wmm;
                    h = hmm;
                }
                res = Some((hact as u32, vact as u32, hz as u32));
            }
        } else if d[3] == 0xFC {
            let t: String = d[5..18].iter().take_while(|&&c| c != b'\n').map(|&c| char::from(c)).collect();
            name = clean(&t);
        }
    }
    Some(Edid { name, mfg, w_mm: w, h_mm: h, res })
}

fn monitor_text(e: &Edid) -> String {
    let mut parts = vec![e.name.clone().unwrap_or_else(|| trf!("Bildschirm ({})", "Display ({})", e.mfg))];
    if e.w_mm > 0 && e.h_mm > 0 {
        let d = ((e.w_mm as f64).powi(2) + (e.h_mm as f64).powi(2)).sqrt() / 25.4;
        parts.push(format!("{}″", dec1(d)));
    }
    if let Some((x, y, hz)) = e.res {
        parts.push(format!("{x} × {y}"));
        if hz > 0 {
            parts.push(format!("{hz} Hz"));
        }
    }
    parts.join(" · ")
}

// ---------------------------------------------------------------- Akku

fn batteries(setup: &Setup) -> Vec<Section> {
    let mut out = Vec::new();
    for path in setup.paths(&GUID_BATTERY) {
        let Some(d) = Dev::open(&path, GENERIC_READ) else { continue };
        let mut tag = [0u8; 4];
        let wait = 0u32.to_le_bytes();
        if d.ioctl(IOCTL_BATTERY_QUERY_TAG, &wait, &mut tag).is_none() {
            continue;
        }
        let tag = u32::from_le_bytes(tag);
        if tag == 0 {
            continue;
        }
        let q = |level: u32| {
            let mut b = [0u8; 12];
            b[..4].copy_from_slice(&tag.to_le_bytes());
            b[4..8].copy_from_slice(&level.to_le_bytes());
            b
        };
        let wstr = |level: u32| {
            let mut o = vec![0u8; 512];
            d.ioctl(IOCTL_BATTERY_QUERY_INFORMATION, &q(level), &mut o).and_then(|n| clean(&utf16_bytes(&o[..n])))
        };
        let mut info = [0u8; 32];
        let Some(n) = d.ioctl(IOCTL_BATTERY_QUERY_INFORMATION, &q(0), &mut info) else { continue };
        if n < 32 {
            continue;
        }
        let caps = rd32(&info, 0);
        let design = rd32(&info, 12);
        let full = rd32(&info, 16);
        let cycles = rd32(&info, 28);
        let chem: String = info[8..12].iter().filter(|c| c.is_ascii_alphanumeric()).map(|&c| char::from(c)).collect();
        let mut rows = Vec::new();
        let name = [wstr(6), wstr(4)].into_iter().flatten().collect::<Vec<_>>().join(" ");
        if !name.is_empty() {
            rows.push(row(tr!("Akku", "Battery"), name));
        }
        let relative = caps & 0x4000_0000 != 0;
        if !relative && design > 0 && full > 0 && design != u32::MAX && full != u32::MAX {
            let pct = (full as f64 / design as f64 * 100.0).round().min(100.0) as u32;
            let tone = if pct >= 80 {
                Tone::Ok
            } else if pct >= 60 {
                Tone::Warn
            } else {
                Tone::Bad
            };
            rows.push(row_t(tr!("Zustand", "Condition"), trf!("{pct} % der ursprünglichen Kapazität", "{pct} % of original capacity"), tone));
            rows.push(row(tr!("Kapazität", "Capacity"), trf!("{} Wh (neu: {} Wh)", "{} Wh (new: {} Wh)", dec1(full as f64 / 1000.0), dec1(design as f64 / 1000.0))));
        }
        if cycles > 0 && cycles < 100_000 {
            rows.push(row(tr!("Ladezyklen", "Charge cycles"), int(cycles as u64)));
        }
        if !chem.is_empty() {
            let c = match chem.to_ascii_uppercase().as_str() {
                "LION" | "LI-I" | "LIP" | "LIPO" => tr!("Lithium-Ionen", "Lithium-ion").to_string(),
                "NIMH" => tr!("Nickel-Metallhydrid", "Nickel-metal hydride").to_string(),
                _ => chem,
            };
            rows.push(row(tr!("Technik", "Chemistry"), c));
        }
        let mut date = [0u8; 4];
        if d.ioctl(IOCTL_BATTERY_QUERY_INFORMATION, &q(5), &mut date).is_some_and(|n| n >= 4) {
            let (day, mon, year) = (date[0], date[1], u16::from_le_bytes([date[2], date[3]]));
            if (1..=12).contains(&mon) && (1990..2100).contains(&year) {
                rows.push(row(tr!("Hergestellt", "Manufactured"), if (1..=31).contains(&day) { format!("{day:02}.{mon:02}.{year}") } else { format!("{mon:02}/{year}") }));
            }
        }
        if let Some(s) = wstr(8) {
            rows.push(secret(tr!("Seriennummer", "Serial number"), s));
        }
        if !rows.is_empty() {
            out.push(Section { title: if out.is_empty() { tr!("Akku", "Battery").into() } else { trf!("Akku {}", "Battery {}", out.len() + 1) }, rows });
        }
    }
    out
}

// ---------------------------------------------------------------- Windows

fn windows_section() -> (Section, String) {
    const CV: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let hk = HKEY_LOCAL_MACHINE;
    let build: u64 = reg_str(hk, Some(CV), "CurrentBuildNumber").and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut product = reg_str(hk, Some(CV), "ProductName").unwrap_or_else(|| "Windows".into());
    if build >= 22000 {
        product = product.replace("Windows 10", "Windows 11");
    }
    let mut rows = vec![row("System", product.clone())];
    let disp = reg_str(hk, Some(CV), "DisplayVersion").or_else(|| reg_str(hk, Some(CV), "ReleaseId"));
    let ubr = reg_num(hk, Some(CV), "UBR");
    let b = match ubr {
        Some(u) => format!("Build {build}.{u}"),
        None => format!("Build {build}"),
    };
    rows.push(row("Version", disp.map_or(b.clone(), |d| format!("{d} ({b})"))));
    match activated() {
        Some(true) => rows.push(row_t(tr!("Aktivierung", "Activation"), tr!("Aktiviert", "Activated"), Tone::Ok)),
        Some(false) => rows.push(row_t(tr!("Aktivierung", "Activation"), tr!("Nicht aktiviert", "Not activated"), Tone::Warn)),
        None => {}
    }
    let msdm = firmware_table(b"ACPI", u32::from_le_bytes(*b"MSDM"));
    rows.push(if msdm.len() > 36 {
        row_t(tr!("Lizenz in der Firmware", "License in firmware"), tr!("Ja – Windows-Schlüssel ist im Gerät hinterlegt", "Yes – Windows key is stored in the device"), Tone::Ok)
    } else {
        row(tr!("Lizenz in der Firmware", "License in firmware"), tr!("Nein (Lizenz an Konto/Hardware gebunden oder separat)", "No (license tied to account/hardware or separate)"))
    });
    (Section { title: "Windows".into(), rows }, product)
}

fn activated() -> Option<bool> {
    type IsGenuine = unsafe extern "system" fn(*const GUID, *mut u32, *mut c_void) -> i32;
    let f = shell::sys32("slwga.dll", c"SLIsGenuineLocal")?;
    let f: IsGenuine = unsafe { std::mem::transmute::<usize, IsGenuine>(f) };
    let app = GUID::from_u128(0x55c92734_d682_4d71_983e_d6ec3f16059f);
    let mut state = u32::MAX;
    let hr = unsafe { f(&app, &mut state, null_mut()) };
    (hr >= 0).then_some(state == 0)
}

fn security_section() -> Section {
    let mut rows = Vec::new();
    let mut ft: FIRMWARE_TYPE = 0;
    if unsafe { GetFirmwareType(&mut ft) } != 0 {
        rows.push(match ft {
            2 => row_t("Firmware", "UEFI", Tone::Ok),
            1 => row_t("Firmware", "BIOS (Legacy)", Tone::Warn),
            _ => row("Firmware", tr!("Unbekannt", "Unknown")),
        });
    }
    if let Some(v) = reg_num(HKEY_LOCAL_MACHINE, Some(r"SYSTEM\CurrentControlSet\Control\SecureBoot\State"), "UEFISecureBootEnabled") {
        rows.push(if v != 0 { row_t("Secure Boot", tr!("An", "On"), Tone::Ok) } else { row_t("Secure Boot", tr!("Aus", "Off"), Tone::Warn) });
    }
    rows.push(match tpm_version() {
        Some(2) => row_t("TPM", "2.0", Tone::Ok),
        Some(1) => row_t("TPM", "1.2", Tone::Warn),
        _ => row_t("TPM", tr!("Nicht gefunden oder abgeschaltet", "Not found or disabled"), Tone::Warn),
    });
    Section { title: tr!("Sicherheit", "Security").into(), rows }
}

fn tpm_version() -> Option<u32> {
    type GetInfo = unsafe extern "system" fn(u32, *mut c_void) -> u32;
    let f = shell::sys32("tbs.dll", c"Tbsi_GetDeviceInfo")?;
    let f: GetInfo = unsafe { std::mem::transmute::<usize, GetInfo>(f) };
    let mut info = [0u32; 4];
    let rc = unsafe { f(16, info.as_mut_ptr().cast()) };
    (rc == 0).then_some(info[1])
}

// ---------------------------------------------------------------- Zusammentragen

fn collect() -> Info {
    let raw = firmware_table(b"RSMB", 0);
    let sm = parse_smbios(&raw);
    let first = |t: u8| sm.iter().find(|s| s.ty == t);

    // Gerät
    let mut dev = Vec::new();
    let sys = first(1);
    let vendor = sys.and_then(|s| s.s(4)).map(|v| maker(&v));
    let product = sys.and_then(|s| s.s(5));
    let version = sys.and_then(|s| s.s(6));
    let lenovo = vendor.as_deref() == Some("Lenovo");
    let model = match (&product, &version) {
        (_, Some(v)) if lenovo && v.len() > 3 => Some(v.clone()),
        (Some(p), _) => Some(p.clone()),
        _ => None,
    };
    let kind = first(3).and_then(|s| s.b(5)).and_then(chassis).map(|(k, _)| k);
    if let Some(v) = &vendor {
        dev.push(row(tr!("Hersteller", "Manufacturer"), v.clone()));
    }
    if let Some(m) = &model {
        dev.push(row(tr!("Modell", "Model"), m.clone()));
    }
    if lenovo {
        if let Some(p) = &product {
            dev.push(row(tr!("Typ-Nummer", "Type number"), p.clone()));
        }
    }
    if let Some(sku) = sys.and_then(|s| s.s(0x19)) {
        if Some(&sku) != model.as_ref() && Some(&sku) != product.as_ref() {
            dev.push(row(tr!("Artikelnummer", "Part number"), sku));
        }
    }
    if let Some(k) = kind {
        dev.push(row(tr!("Bauform", "Form factor"), k));
    }
    if let Some(b) = first(2) {
        let s = [b.s(4).map(|m| maker(&m)), b.s(5)].into_iter().flatten().collect::<Vec<_>>().join(" ");
        if !s.is_empty() {
            dev.push(row("Mainboard", s));
        }
    }
    if let Some(b) = first(0) {
        let mut s = [b.s(4).map(|v| maker(&v)), b.s(5)].into_iter().flatten().collect::<Vec<_>>().join(" ");
        if let Some(d) = b.s(8) {
            s.push_str(&format!(" ({d})"));
        }
        if !s.trim().is_empty() {
            dev.push(row("BIOS", s.trim().to_string()));
        }
    }
    if let Some(sn) = sys.and_then(|s| s.s(7)).or_else(|| first(3).and_then(|s| s.s(7))) {
        dev.push(secret(tr!("Seriennummer", "Serial number"), sn));
    }

    // Prozessor
    let mut cpu = Vec::new();
    const CPU_KEY: &str = r"HARDWARE\DESCRIPTION\System\CentralProcessor\0";
    let cpu_name = cpuid_brand()
        .or_else(|| reg_str(HKEY_LOCAL_MACHINE, Some(CPU_KEY), "ProcessorNameString"))
        .or_else(|| first(4).and_then(|s| s.s(0x10)))
        .map(|n| tidy(&n));
    if let Some(n) = &cpu_name {
        cpu.push(row(tr!("Modell", "Model"), n.clone()));
    }
    if let Some((c, t, p, e)) = cores() {
        let mut s = if p > 0 && e > 0 { trf!("{c} Kerne ({p} Performance + {e} Effizienz)", "{c} cores ({p} performance + {e} efficiency)") } else { trf!("{c} Kerne", "{c} cores") };
        if t > 0 && t != c {
            s.push_str(&format!(", {t} Threads"));
        }
        cpu.push(row(tr!("Kerne", "Cores"), s));
    }
    if let Some(mhz) = reg_num(HKEY_LOCAL_MACHINE, Some(CPU_KEY), "~MHz").filter(|&m| m > 100 && m < 10_000) {
        cpu.push(row(tr!("Basistakt", "Base clock"), format!("{} GHz", dec1(mhz as f64 / 1000.0))));
    }

    // Arbeitsspeicher
    let mut ram = Vec::new();
    struct Module {
        loc: String,
        mb: u64,
        ty: Option<&'static str>,
        speed: u32,
        ff: u8,
        vendor: Option<String>,
        part: Option<String>,
    }
    let mut modules = Vec::new();
    let mut slots = 0u32;
    for m in sm.iter().filter(|s| s.ty == 17) {
        slots += 1;
        let size = m.w(0x0C).unwrap_or(0);
        let mb = match size {
            0 | 0xFFFF => 0,
            0x7FFF => m.d(0x1C).unwrap_or(0) as u64 & 0x7FFF_FFFF,
            s if s & 0x8000 != 0 => (s & 0x7FFF) as u64 / 1024,
            s => s as u64,
        };
        if mb == 0 {
            continue;
        }
        let speed = m.w(0x20).filter(|&v| v != 0 && v != 0xFFFF).or_else(|| m.w(0x15).filter(|&v| v != 0 && v != 0xFFFF)).unwrap_or(0) as u32;
        let loc = [m.s(0x11), m.s(0x10)].into_iter().flatten().collect::<Vec<_>>().join(" / ");
        modules.push(Module {
            loc,
            mb,
            ty: m.b(0x12).and_then(mem_type),
            speed,
            ff: m.b(0x0E).unwrap_or(0),
            vendor: m.s(0x17).map(|v| jedec(&v)),
            part: m.s(0x1A),
        });
    }
    let mut kb = 0u64;
    unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) };
    let sum: u64 = modules.iter().map(|m| m.mb).sum();
    let total_mb = if sum > 0 { sum } else { kb / 1024 };
    let ty = modules.iter().find_map(|m| m.ty);
    let speed = modules.iter().map(|m| m.speed).max().unwrap_or(0);
    let ram_short = if total_mb > 0 { format!("{} {}", ram_size(total_mb), ty.unwrap_or("")).trim().to_string() } else { String::new() };
    if total_mb > 0 {
        ram.push(row(tr!("Installiert", "Installed"), ram_size(total_mb)));
    }
    if let Some(t) = ty {
        ram.push(row(tr!("Typ", "Type"), if speed > 0 { format!("{t}-{speed}") } else { t.to_string() }));
    }
    let soldered = !modules.is_empty() && modules.iter().all(|m| m.ff == 0x0B || m.ty.is_some_and(|t| t.starts_with("LP")));
    if soldered {
        ram.push(row(tr!("Bauform", "Form factor"), tr!("Fest verlötet (nicht aufrüstbar)", "Soldered (not upgradeable)")));
    } else if !modules.is_empty() {
        let ff = match modules[0].ff {
            0x09 => "DIMM",
            0x0D => "SO-DIMM",
            _ => "",
        };
        if !ff.is_empty() {
            ram.push(row(tr!("Bauform", "Form factor"), ff));
        }
        if slots > 0 {
            let used = modules.len() as u32;
            let free = slots.saturating_sub(used);
            let t = trf!("{used} von {slots} belegt{}", "{used} of {slots} used{}", if free > 0 { trf!(" ({free} frei)", " ({free} free)") } else { String::new() });
            ram.push(row(tr!("Steckplätze", "Slots"), t));
        }
    }
    if let Some(a) = sm.iter().find(|s| s.ty == 16 && s.b(0x06) == Some(3)) {
        let max_kb = match a.d(0x07) {
            Some(0x8000_0000) => a.q(0x0F).map(|b| b / 1024),
            Some(k) => Some(k as u64),
            None => None,
        };
        if let Some(k) = max_kb.filter(|&k| k >= 1024 * 1024 && !soldered) {
            ram.push(row(tr!("Max. laut Mainboard", "Max. per mainboard"), ram_size(k / 1024)));
        }
    }
    for m in &modules {
        let mut s = ram_size(m.mb);
        for x in [m.vendor.clone(), m.part.clone()].into_iter().flatten() {
            s.push_str(" · ");
            s.push_str(&x);
        }
        let label = if m.loc.is_empty() { tr!("Modul", "Module").to_string() } else { m.loc.clone() };
        ram.push(row(&label, s));
    }

    // Grafik, Bildschirme, Akku
    let setup = Setup::load();
    let mut gfx = Vec::new();
    let mut gpu_short = None;
    let mut screens = Vec::new();
    let mut bats = Vec::new();
    if let Some(su) = &setup {
        let mut seen = Vec::new();
        su.each_key(&GUID_DISPLAY, DIREG_DRV, |hk| {
            let Some(name) = reg_str(hk, None, "DriverDesc") else { return };
            let l = name.to_lowercase();
            if l.contains("basic display") || l.contains("basic render") || l.contains("remote display") || l.contains("indirect") || l.contains("virtual") || l.contains("parsec") || l.contains("citrix") {
                return;
            }
            let mem = reg_num(hk, None, "HardwareInformation.qwMemorySize").or_else(|| reg_num(hk, None, "HardwareInformation.MemorySize")).unwrap_or(0);
            let name = tidy(&name);
            let dedicated = mem >= 1 << 30;
            let txt = if dedicated { format!("{name} · {} GB", dec1(mem as f64 / (1u64 << 30) as f64)) } else { trf!("{name} · integriert", "{name} · integrated") };
            if seen.contains(&txt) {
                return;
            }
            seen.push(txt.clone());
            if dedicated && gpu_short.is_none() {
                gpu_short = Some(name.clone());
            }
            let label = if gfx.is_empty() { tr!("Grafik", "Graphics").to_string() } else { trf!("Grafik {}", "Graphics {}", gfx.len() + 1) };
            gfx.push(row(&label, txt));
        });
        let mut i = 0;
        su.each_key(&GUID_MONITOR, DIREG_DEV, |hk| {
            let Some((_, b)) = reg_get(hk, None, "EDID") else { return };
            let Some(e) = parse_edid(&b) else { return };
            i += 1;
            screens.push(row(&trf!("Bildschirm {i}", "Display {i}"), monitor_text(&e)));
        });
        bats = batteries(su);
    }

    let drives = drives();
    let (win, win_name) = windows_section();

    // Kurzfassung (Anzeigen-Titel)
    let mut parts = Vec::new();
    let dev_name = [vendor.clone(), model.clone()].into_iter().flatten().collect::<Vec<_>>().join(" ");
    if !dev_name.is_empty() {
        parts.push(dev_name.clone());
    }
    if let Some(c) = &cpu_name {
        parts.push(c.clone());
    }
    if !ram_short.is_empty() {
        parts.push(format!("{ram_short} RAM"));
    }
    let ds: Vec<String> = drives
        .iter()
        .filter(|d| d.size > 0)
        .map(|d| format!("{} {}", disk_size(d.size), if d.ssd == Some(false) { "HDD" } else { "SSD" }))
        .collect();
    if !ds.is_empty() {
        parts.push(ds.join(" + "));
    }
    if let Some(g) = gpu_short {
        parts.push(g);
    }
    parts.push(win_name);
    let summary = parts.join(" · ");

    let mut pre = vec![Section { title: tr!("Kurzfassung", "Summary").into(), rows: vec![row("", summary.clone())] }];
    for (t, rows) in [(tr!("Gerät", "Device"), dev), (tr!("Prozessor", "Processor"), cpu), (tr!("Arbeitsspeicher", "Memory"), ram), (tr!("Grafik", "Graphics"), gfx)] {
        if !rows.is_empty() {
            pre.push(Section { title: t.into(), rows });
        }
    }
    let mut post = Vec::new();
    if !screens.is_empty() {
        post.push(Section { title: tr!("Bildschirm", "Display").into(), rows: screens });
    }
    post.extend(bats);
    post.push(win);
    post.push(security_section());

    let file_name = if dev_name.is_empty() { "Hardware".to_string() } else { format!("Hardware {dev_name}") };
    Info { summary, file_name, pre, drives, post }
}

fn sections(info: &Info, show_secret: bool) -> Vec<Section> {
    let mut all = info.pre.clone();
    for (n, d) in info.drives.iter().enumerate() {
        all.push(drive_section(d, n + 1));
    }
    all.extend(info.post.iter().cloned());
    for s in &mut all {
        s.rows.retain(|r| show_secret || !r.secret);
    }
    all
}

// ---------------------------------------------------------------- erhöhter Lesemodus

/// Gesundheitswerte als einfache Zeilen „d=0;hours=123;…“ (nur Zahlen).
fn to_wire(list: &[(u32, Option<Health>)]) -> String {
    let mut s = String::new();
    for (i, h) in list {
        s.push_str(&format!("d={i}"));
        if let Some(h) = h {
            let mut kv = |k: &str, v: Option<u128>| {
                if let Some(v) = v {
                    s.push_str(&format!(";{k}={v}"));
                }
            };
            kv("crit", Some(h.critical as u128));
            kv("pf", Some(h.predict_fail as u128));
            kv("spare", Some(h.spare_low as u128));
            kv("life", h.life_left.map(u128::from));
            kv("hours", h.hours.map(u128::from));
            kv("cyc", h.cycles.map(u128::from));
            kv("temp", h.temp_c.map(u128::from));
            kv("wr", h.written);
            kv("merr", h.media_errors.map(u128::from));
            kv("rel", h.realloc.map(u128::from));
            kv("pend", h.pending.map(u128::from));
            kv("unc", h.uncorrect.map(u128::from));
        }
        s.push('\n');
    }
    s.push_str("end\n");
    s
}

fn from_wire(s: &str) -> Option<Vec<(u32, Option<Health>)>> {
    let mut out = Vec::new();
    let mut ended = false;
    for line in s.lines().take(MAX_DRIVES as usize + 1) {
        if line == "end" {
            ended = true;
            break;
        }
        let mut idx = None;
        let mut h = Health::default();
        let mut any = false;
        for kv in line.split(';').take(20) {
            let (k, v) = kv.split_once('=')?;
            if v.is_empty() || v.len() > 39 || !v.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let n: u128 = v.parse().ok()?;
            let u64v = u64::try_from(n).ok();
            match k {
                "d" => idx = u32::try_from(n).ok().filter(|&i| i < MAX_DRIVES),
                "crit" => h.critical = n != 0,
                "pf" => h.predict_fail = n != 0,
                "spare" => h.spare_low = n != 0,
                "life" => h.life_left = u8::try_from(n).ok().filter(|&l| l <= 100),
                "hours" => h.hours = u64v,
                "cyc" => h.cycles = u64v,
                "temp" => h.temp_c = u32::try_from(n).ok().filter(|&t| t < 200),
                "wr" => h.written = Some(n),
                "merr" => h.media_errors = u64v,
                "rel" => h.realloc = u64v,
                "pend" => h.pending = u64v,
                "unc" => h.uncorrect = u64v,
                _ => return None,
            }
            if k != "d" {
                any = true;
            }
        }
        out.push((idx?, any.then_some(h)));
    }
    ended.then_some(out)
}

pub(crate) fn exe_path_of(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

pub(crate) fn own_exe() -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetModuleFileNameW(null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    (n > 0 && n < buf.len()).then(|| String::from_utf16_lossy(&buf[..n]))
}

/// Läuft als `bitcubby.exe --disk-health` mit Adminrechten: nur lesen, Ergebnis schicken, Ende.
pub fn elevated_main(tray_class: &str) {
    if !crate::security::is_elevated() {
        return;
    }
    let mut list = Vec::new();
    for i in 0..MAX_DRIVES {
        let Some(d) = Dev::disk(i, GENERIC_READ) else { continue };
        let Some((_, _, bus, removable)) = disk_descriptor(&d) else { continue };
        if removable || !internal_bus(bus) {
            continue;
        }
        list.push((i, read_health(&d, bus)));
    }
    let wire = to_wire(&list);
    unsafe {
        let tray = FindWindowW(wide(tray_class).as_ptr(), null());
        if tray.is_null() {
            return;
        }
        // Nur an das BitCubby schicken, das aus derselben EXE läuft
        let mut pid = 0;
        GetWindowThreadProcessId(tray, &mut pid);
        let (Some(a), Some(b)) = (exe_path_of(pid), own_exe()) else { return };
        if !a.eq_ignore_ascii_case(&b) {
            return;
        }
        let cds = COPYDATASTRUCT { dwData: COPY_HEALTH, cbData: wire.len() as u32, lpData: wire.as_ptr() as *mut c_void };
        SendMessageTimeoutW(tray, WM_COPYDATA, 0, &cds as *const _ as isize, SMTO_ABORTIFHUNG, 5000, null_mut());
    }
}

/// WM_COPYDATA im Tray-Fenster (UI-Thread)
pub fn on_health(bytes: &[u8]) {
    if bytes.len() > MAX_WIRE {
        return;
    }
    let Ok(s) = std::str::from_utf8(bytes) else { return };
    let Some(list) = from_wire(s) else { return };
    with(|st| {
        st.waiting_admin = false;
        if let Some(info) = &mut st.info {
            for d in &mut info.drives {
                d.tried_admin = true;
                if let Some((_, h)) = list.iter().find(|(i, _)| *i == d.idx) {
                    if d.health.is_none() {
                        d.health = h.clone();
                    }
                }
            }
        }
    });
    crate::settings::invalidate();
}

fn run_elevated(hwnd: HWND) {
    let Some(exe) = own_exe() else { return };
    let (verb, file, args) = (wide("runas"), wide(&exe), wide(ARG_HEALTH));
    let ok = unsafe {
        let mut sei: SHELLEXECUTEINFOW = zeroed();
        sei.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.fMask = SEE_MASK_NOASYNC;
        sei.hwnd = hwnd;
        sei.lpVerb = verb.as_ptr();
        sei.lpFile = file.as_ptr();
        sei.lpParameters = args.as_ptr();
        sei.nShow = SW_HIDE;
        ShellExecuteExW(&mut sei) != 0
    };
    if ok {
        with(|s| s.waiting_admin = true);
    }
}

// ---------------------------------------------------------------- Export

fn today() -> String {
    let mut t: SYSTEMTIME = unsafe { zeroed() };
    unsafe { GetLocalTime(&mut t) };
    if crate::i18n::en() {
        format!("{}-{:02}-{:02} at {:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute)
    } else {
        format!("{:02}.{:02}.{} um {:02}:{:02} Uhr", t.wDay, t.wMonth, t.wYear, t.wHour, t.wMinute)
    }
}

fn to_text(info: &Info, secs: &[Section]) -> String {
    let mut s = trf!("{}\nAusgelesen am {} mit BitCubby\n", "{}\nRead on {} with BitCubby\n", info.summary, today());
    for sec in secs.iter().skip(1) {
        s.push_str(&format!("\n{}\n", sec.title.to_uppercase()));
        let w = sec.rows.iter().map(|r| r.label.chars().count()).max().unwrap_or(0);
        for r in &sec.rows {
            let pad = w - r.label.chars().count();
            s.push_str(&format!("  {}:{} {}\n", r.label, " ".repeat(pad), r.value));
        }
    }
    s
}

fn to_html(info: &Info, secs: &[Section]) -> String {
    let mut h = String::from(
        "<!DOCTYPE html>\n<html lang=\"{LANG}\"><head><meta charset=\"utf-8\">\n\
<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>",
    );
    h.push_str(&html_escape(&info.file_name));
    h.push_str(
        "</title>\n<style>\n\
:root{--bg:#f4f4f6;--card:#fff;--fg:#1c1c21;--mut:#6b6b76;--line:#ececf0;--ok:#1f8a4c;--warn:#b7791f;--bad:#c0392b;--acc:#3b6fd8}\n\
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--fg);font:14px/1.45 'Segoe UI',system-ui,sans-serif}\n\
.wrap{max-width:980px;margin:0 auto;padding:40px 28px 56px}\n\
header{background:linear-gradient(135deg,#23232b,#33334a);color:#fff;border-radius:18px;padding:30px 32px;margin-bottom:26px}\n\
header .k{font-size:12px;letter-spacing:.12em;text-transform:uppercase;opacity:.65;margin-bottom:8px}\n\
header h1{font-size:23px;font-weight:600;margin:0 0 10px;line-height:1.3}\n\
header .d{font-size:12.5px;opacity:.7}\n\
.grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(440px,1fr));gap:18px;align-items:start}\n\
section{background:var(--card);border-radius:14px;padding:18px 22px 10px;box-shadow:0 1px 2px rgba(0,0,0,.05);break-inside:avoid}\n\
h2{font-size:12px;letter-spacing:.1em;text-transform:uppercase;color:var(--acc);margin:0 0 8px;font-weight:600}\n\
table{width:100%;border-collapse:collapse}td{padding:7px 0;border-top:1px solid var(--line);vertical-align:top}\n\
tr:first-child td{border-top:0}td.l{color:var(--mut);width:40%;padding-right:14px}\n\
.p{display:inline-block;padding:1px 10px;border-radius:99px;font-weight:600;font-size:13px}\n\
.t{font-weight:600}.ok{color:var(--ok)}.warn{color:var(--warn)}.bad{color:var(--bad)}.mut{color:var(--mut)}\n\
.p.ok{background:#e6f4ec}.p.warn{background:#fbf1de}.p.bad{background:#fbe5e2}\n\
footer{margin-top:26px;color:var(--mut);font-size:12px;text-align:center}\n\
@media print{body{background:#fff}.wrap{padding:0}header{background:#fff;color:#000;border:1px solid #ccc}section{box-shadow:none;border:1px solid #ddd}}\n\
@media (max-width:560px){.grid{grid-template-columns:1fr}}\n\
</style></head><body><div class=\"wrap\">\n<header><div class=\"k\">Hardware-Übersicht</div><h1>",
    );
    h.push_str(&html_escape(&info.summary));
    h.push_str(tr!("</h1><div class=\"d\">Ausgelesen am ", "</h1><div class=\"d\">Read on "));
    h.push_str(&html_escape(&today()));
    h.push_str("</div></header>\n<div class=\"grid\">\n");
    for sec in secs.iter().skip(1) {
        h.push_str("<section><h2>");
        h.push_str(&html_escape(&sec.title));
        h.push_str("</h2><table>\n");
        for r in &sec.rows {
            let v = html_escape(&r.value);
            // kurze Werte als farbige Marke, lange als farbiger Text
            let pill = if r.value.chars().count() <= 26 { "p " } else { "t " };
            let cell = match r.tone {
                Tone::Ok => format!("<span class=\"{pill}ok\">{v}</span>"),
                Tone::Warn => format!("<span class=\"{pill}warn\">{v}</span>"),
                Tone::Bad => format!("<span class=\"{pill}bad\">{v}</span>"),
                Tone::Muted => format!("<span class=\"mut\">{v}</span>"),
                Tone::Normal => v,
            };
            h.push_str(&format!("<tr><td class=\"l\">{}</td><td>{cell}</td></tr>\n", html_escape(&r.label)));
        }
        h.push_str("</table></section>\n");
    }
    h.push_str(tr!(
        "</div>\n<footer>Erstellt mit BitCubby · alle Angaben direkt von diesem Gerät gelesen, ohne Internet</footer>\n</div></body></html>\n",
        "</div>\n<footer>Created with BitCubby · all data read directly from this device, without internet</footer>\n</div></body></html>\n"
    ));
    h.replacen("{LANG}", tr!("de", "en"), 1)
}

fn copy_text(hwnd: HWND, text: &str) -> bool {
    let w: Vec<u16> = text.replace('\n', "\r\n").encode_utf16().chain(Some(0)).collect();
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return false;
        }
        EmptyClipboard();
        let mut ok = false;
        let mem = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
        if !mem.is_null() {
            let p = GlobalLock(mem) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                GlobalUnlock(mem);
                ok = !SetClipboardData(13, mem as HANDLE).is_null(); // CF_UNICODETEXT
            }
            if !ok {
                GlobalFree(mem);
            }
        }
        CloseClipboard();
        ok
    }
}

fn safe_file_name(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_alphanumeric() || " -_.()".contains(c) { c } else { '-' }).take(80).collect();
    let t = t.trim().trim_matches('.').to_string();
    if t.is_empty() {
        "Hardware".into()
    } else {
        t
    }
}

fn save_dialog(hwnd: HWND, name: &str) -> Option<String> {
    type GetSave = unsafe extern "system" fn(*mut OPENFILENAMEW) -> i32;
    let f = shell::sys32("comdlg32.dll", c"GetSaveFileNameW")?;
    let f: GetSave = unsafe { std::mem::transmute::<usize, GetSave>(f) };
    let mut file = vec![0u16; crate::config::MAX_PATH_CHARS + 1];
    let init: Vec<u16> = format!("{}.html", safe_file_name(name)).encode_utf16().collect();
    file[..init.len().min(200)].copy_from_slice(&init[..init.len().min(200)]);
    let filter: Vec<u16> = tr!("HTML-Datei (*.html)\0*.html\0\0", "HTML file (*.html)\0*.html\0\0").encode_utf16().collect();
    let ext = wide("html");
    let title = wide(tr!("Hardware-Übersicht speichern", "Save hardware overview"));
    let ok = unsafe {
        let mut o: OPENFILENAMEW = zeroed();
        o.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        o.hwndOwner = hwnd;
        o.lpstrFilter = filter.as_ptr();
        o.lpstrFile = file.as_mut_ptr();
        o.nMaxFile = file.len() as u32;
        o.lpstrDefExt = ext.as_ptr();
        o.lpstrTitle = title.as_ptr();
        o.Flags = OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER | OFN_HIDEREADONLY | OFN_DONTADDTORECENT;
        f(&mut o) != 0
    };
    ok.then(|| String::from_utf16_lossy(trim_nul(&file)))
}

// ---------------------------------------------------------------- Seite

fn refresh() {
    if with(|s| std::mem::replace(&mut s.busy, true)).unwrap_or(true) {
        return;
    }
    bg::run(|| {
        let info = collect();
        Box::new(move || {
            with(|s| {
                let mut info = info;
                // bereits mit Adminrechten gelesene Werte behalten
                if let Some(old) = &s.info {
                    for d in &mut info.drives {
                        if let Some(o) = old.drives.iter().find(|o| o.idx == d.idx && o.model == d.model && o.tried_admin) {
                            d.tried_admin = true;
                            if d.health.is_none() {
                                d.health = o.health.clone();
                            }
                        }
                    }
                }
                s.info = Some(info);
                s.busy = false;
                s.loaded = true;
            });
        })
    });
}

pub fn opened() {
    if !with(|s| s.loaded).unwrap_or(true) {
        refresh();
    }
}

pub fn busy() -> bool {
    with(|s| s.busy).unwrap_or(false)
}

pub fn act(hwnd: HWND, t: T) {
    match t {
        T::HwRefresh => refresh(),
        T::HwSecret => {
            with(|s| s.secret = !s.secret);
        }
        T::HwAdmin => run_elevated(hwnd),
        T::HwCopy | T::HwSave => {
            let Some(Some((info, secs))) = with(|s| s.info.as_ref().map(|i| (i.clone(), sections(i, s.secret)))) else { return };
            if t == T::HwCopy {
                if copy_text(hwnd, &to_text(&info, &secs)) {
                    crate::toast::show(tr!("Hardware-Übersicht kopiert", "Hardware overview copied"));
                }
            } else if let Some(path) = save_dialog(hwnd, &info.file_name) {
                match std::fs::write(&path, to_html(&info, &secs)) {
                    Ok(()) => shell::open(&wide(&path)),
                    Err(_) => {
                        shell::message(hwnd, tr!("Die Datei konnte nicht gespeichert werden.", "The file could not be saved."), MB_ICONWARNING | MB_OK);
                    }
                }
            }
        }
        _ => {}
    }
    crate::settings::invalidate();
}

fn tone_color(t: Tone) -> crate::gfx::Rgba {
    match t {
        Tone::Normal => C_FG,
        Tone::Ok => C_OK,
        Tone::Warn => C_WARN,
        Tone::Bad => C_DANGER,
        Tone::Muted => C_MUTED,
    }
}

const ROW_H: f32 = 30.0;
const ACT_ROW_H: f32 = 40.0;

fn row_h(r: &Row) -> f32 {
    if r.act.is_some() {
        ACT_ROW_H
    } else {
        ROW_H
    }
}

pub fn page(p: &mut P, scroll: i32) -> i32 {
    let x = CX;
    let w = p.w - 34.0 - x;
    let has = with(|s| s.info.is_some()).unwrap_or(false);
    let mut btns: Vec<(&str, u8, Act)> = Vec::new();
    if has {
        btns.push((tr!("Als HTML speichern", "Save as HTML"), 1, Act::Tool(T::HwSave)));
        btns.push((tr!("Text kopieren", "Copy text"), 0, Act::Tool(T::HwCopy)));
    }
    btns.push((tr!("Aktualisieren", "Refresh"), 0, Act::Tool(T::HwRefresh)));
    let left = buttons_right(p, x + w, 70.0, &btns);
    p.text_c(tr!("Nur lesen, nur auf diesem PC – ideal für Verkauf oder Inventar.", "Read-only, on this PC only – ideal for selling or inventory."), x, 86.0, 12.0, Weight::Normal, C_MUTED, left - x - 12.0);
    let top = 112.0;
    let view_h = p.h - 24.0 - top;
    ST.with(|c| {
        let Ok(s) = c.try_borrow() else { return 0 };
        let Some(info) = &s.info else {
            p.text_c(if s.busy { tr!("Wird ausgelesen …", "Reading …") } else { tr!("Noch nichts ausgelesen.", "Nothing read yet.") }, x, top + 14.0, 12.5, Weight::Normal, C_MUTED, w);
            return 0;
        };
        let secs = sections(info, s.secret);
        let head = 48.0;
        let total: f32 = head + secs.iter().map(|sec| 30.0 + sec.rows.iter().map(row_h).sum::<f32>() + 8.0 + 10.0).sum::<f32>();
        let max = ((total - view_h) * p.s).max(0.0) as i32;
        let clip = p.r(x - 2.0, top, w + 4.0, view_h);
        p.c.set_clip(Some(clip));
        let before = p.regions.len();
        let mut y = top - scroll.min(max) as f32 / p.s;

        // Seriennummern ein/aus
        p.card(x, y, w, 40.0);
        p.text_c(tr!("Seriennummern anzeigen (auch im Export)", "Show serial numbers (also in export)"), x + 18.0, y + 20.0, 13.0, Weight::Normal, C_FG, w - 100.0);
        p.toggle(x + w - 56.0, y + 20.0, s.secret, true, Act::Tool(T::HwSecret));
        y += head;

        for (si, sec) in secs.iter().enumerate() {
            p.text_c(&sec.title, x + 4.0, y + 15.0, 12.0, Weight::Semi, C_MUTED, w);
            y += 30.0;
            let ch: f32 = sec.rows.iter().map(row_h).sum::<f32>() + 8.0;
            p.card(x, y, w, ch);
            let mut ry = y + 4.0;
            for (i, r) in sec.rows.iter().enumerate() {
                let rh = row_h(r);
                if i > 0 {
                    p.line(x + 16.0, ry, w - 32.0);
                }
                let cy = ry + rh / 2.0;
                if r.label.is_empty() {
                    let wt = if si == 0 { Weight::Semi } else { Weight::Normal };
                    p.text_c(&r.value, x + 18.0, cy, 14.0, wt, tone_color(r.tone), w - 36.0);
                } else {
                    let lw = 190.0;
                    p.text_c(&r.label, x + 18.0, cy, 12.5, Weight::Normal, C_MUTED, lw - 12.0);
                    let mut vw = w - lw - 36.0;
                    if let Some(a) = r.act {
                        let (txt, kind) = if s.waiting_admin { (tr!("Wird gelesen …", "Reading …"), 0) } else { (tr!("Mit Adminrechten lesen", "Read with admin rights"), 1) };
                        let bw = p.text_w(txt, 12.5, Weight::Semi) + 28.0;
                        p.button(x + w - 14.0 - bw, cy - 16.0, txt, kind, Act::Tool(a));
                        vw -= bw + 10.0;
                    }
                    let wt = if r.tone == Tone::Normal || r.tone == Tone::Muted { Weight::Normal } else { Weight::Semi };
                    p.text_c(&r.value, x + 18.0 + lw, cy, 12.5, wt, tone_color(r.tone), vw);
                }
                ry += rh;
            }
            y += ch + 10.0;
        }
        p.c.set_clip(None);
        prune_regions(p, before, clip);
        max
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(int(1234567), "1.234.567");
        assert_eq!(int(12), "12");
        assert_eq!(disk_size(512_110_190_592), "512 GB");
        assert_eq!(disk_size(1_000_204_886_016), "1 TB");
        assert_eq!(disk_size(2_000_398_934_016), "2 TB");
        assert_eq!(ram_size(16384), "16 GB");
        assert_eq!(ram_size(12288), "12 GB");
        assert_eq!(data_amount(35_200_000_000_000), "35,2 TB");
    }

    #[test]
    fn tidy_names() {
        assert_eq!(tidy("11th Gen Intel(R) Core(TM) i5-1135G7 @ 2.40GHz"), "11th Gen Intel Core i5-1135G7");
        assert_eq!(tidy("AMD Ryzen 7 5800U with Radeon Graphics         "), "AMD Ryzen 7 5800U");
        assert_eq!(maker("LENOVO"), "Lenovo");
        assert_eq!(maker("ASUSTeK COMPUTER INC."), "ASUS");
        assert_eq!(maker("Micro-Star International Co., Ltd."), "MSI");
        assert_eq!(maker("Hewlett-Packard"), "HP");
        assert_eq!(maker("HP"), "HP");
        assert_eq!(maker("Hyrican"), "Hyrican");
        assert!(junk("To Be Filled By O.E.M."));
        assert!(junk("00000000"));
        assert!(!junk("PF2ABCDE"));
    }

    #[test]
    fn smbios() {
        // Kopf (8 Byte), Typ 1 mit Strings, Typ 17 ohne Strings, Ende
        let mut t = vec![0u8, 3, 4, 0, 0, 0, 0, 0];
        let mut d = vec![1u8, 8, 0, 0, 1, 2, 0, 3];
        d.extend_from_slice(b"LENOVO\0\x32\x30W0\0ThinkPad T14\0\0");
        d.extend_from_slice(&[17, 6, 1, 0, 0, 0, 0, 0]);
        d.extend_from_slice(&[127, 4, 2, 0, 0, 0]);
        let n = d.len() as u32;
        t[4..8].copy_from_slice(&n.to_le_bytes());
        t.extend_from_slice(&d);
        let sm = parse_smbios(&t);
        assert_eq!(sm.len(), 3);
        assert_eq!(sm[0].s(4).as_deref(), Some("LENOVO"));
        assert_eq!(sm[0].s(5).as_deref(), Some("20W0"));
        assert_eq!(sm[0].s(6), None);
        assert_eq!(sm[0].s(7).as_deref(), Some("ThinkPad T14"));
        assert_eq!(sm[1].ty, 17);
        assert_eq!(sm[2].ty, 127);
        // abgeschnittene Daten dürfen nicht abstürzen
        for cut in 0..t.len() {
            let _ = parse_smbios(&t[..cut]);
        }
    }

    #[test]
    fn edid() {
        let mut e = vec![0u8; 128];
        e[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
        e[8] = 0x06; // "AUO"
        e[9] = 0xAF;
        // 1920x1080@60: Takt 148,5 MHz, H-Austastung 280, V-Austastung 45, 344x194 mm
        let d = &mut e[54..72];
        d[0..2].copy_from_slice(&14850u16.to_le_bytes());
        d[2] = (1920 & 0xFF) as u8;
        d[3] = (280 & 0xFF) as u8;
        d[4] = (((1920 >> 8) << 4) | (280 >> 8)) as u8;
        d[5] = (1080 & 0xFF) as u8;
        d[6] = 45;
        d[7] = ((1080 >> 8) << 4) as u8;
        d[12] = (344 & 0xFF) as u8;
        d[13] = (194 & 0xFF) as u8;
        d[14] = (((344 >> 8) << 4) | (194 >> 8)) as u8;
        let n = &mut e[72..90];
        n[3] = 0xFC;
        n[5..18].copy_from_slice(b"LG ULTRAGEAR\n");
        let sum = e[..127].iter().fold(0u8, |a, b| a.wrapping_add(*b));
        e[127] = 0u8.wrapping_sub(sum);
        let x = parse_edid(&e).unwrap();
        assert_eq!(x.mfg, "AUO");
        assert_eq!(x.res, Some((1920, 1080, 60)));
        assert_eq!(x.name.as_deref(), Some("LG ULTRAGEAR"));
        assert_eq!(monitor_text(&x), "LG ULTRAGEAR · 15,5″ · 1920 × 1080 · 60 Hz");
        e[127] ^= 1;
        assert!(parse_edid(&e).is_none());
    }

    #[test]
    fn nvme_and_smart() {
        let mut l = vec![0u8; 512];
        l[1..3].copy_from_slice(&(273u16 + 38).to_le_bytes());
        l[3] = 100;
        l[4] = 10;
        l[5] = 3;
        l[48..56].copy_from_slice(&68_750_000u64.to_le_bytes());
        l[112..120].copy_from_slice(&1500u64.to_le_bytes());
        l[128..136].copy_from_slice(&4321u64.to_le_bytes());
        let h = parse_nvme(&l);
        assert_eq!(h.life_left, Some(97));
        assert_eq!(h.temp_c, Some(38));
        assert_eq!(h.hours, Some(4321));
        assert_eq!(h.written, Some(35_200_000_000_000));
        assert_eq!(verdict(&h).0, Tone::Ok);

        let mut v = vec![0u8; 512];
        let mut put = |slot: usize, id: u8, cur: u8, raw: u32| {
            let o = 2 + slot * 12;
            v[o] = id;
            v[o + 3] = cur;
            v[o + 5..o + 9].copy_from_slice(&raw.to_le_bytes());
        };
        put(0, 5, 100, 8);
        put(1, 9, 100, 20000);
        put(2, 194, 100, 41);
        put(3, 231, 87, 0);
        let h = parse_smart(false, &v);
        assert_eq!(h.realloc, Some(8));
        assert_eq!(h.hours, Some(20000));
        assert_eq!(h.temp_c, Some(41));
        assert_eq!(h.life_left, Some(87));
        assert_eq!(verdict(&h).0, Tone::Warn);
    }

    #[test]
    fn wire() {
        let h = Health { hours: Some(12), life_left: Some(90), written: Some(u128::from(u64::MAX) * 3), ..Health::default() };
        let w = to_wire(&[(0, Some(h.clone())), (3, None)]);
        let back = from_wire(&w).unwrap();
        assert_eq!(back, vec![(0, Some(h)), (3, None)]);
        assert!(from_wire("d=0;hours=1\n").is_none()); // ohne Ende
        assert!(from_wire("d=0;rm=1\nend\n").is_none());
        assert!(from_wire("d=0;hours=-1\nend\n").is_none());
        assert!(from_wire("d=99\nend\n").is_none());
    }

    #[test]
    fn cores_parse() {
        // zwei Kerne: P-Kern (Klasse 1, 2 Threads), E-Kern (Klasse 0, 1 Thread)
        let mut b = Vec::new();
        for (class, mask) in [(1u8, 0b11u64), (0, 0b100)] {
            let mut e = vec![0u8; 48];
            e[4..8].copy_from_slice(&48u32.to_le_bytes());
            e[9] = class;
            e[30] = 1;
            e[32..40].copy_from_slice(&mask.to_le_bytes());
            b.extend(e);
        }
        assert_eq!(parse_cores(&b), (2, 3, 1, 1));
    }
}
