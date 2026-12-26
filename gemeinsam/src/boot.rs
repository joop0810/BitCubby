//! Autostart-Übersicht: alles, was bei der Anmeldung startet, mit Signatur-Prüfung.
//!
//! Quellen: Run-Schlüssel (Benutzer und alle Benutzer, 64/32 Bit), RunOnce, Autostart-Ordner.
//! Abschalten geht – wie im Task-Manager – über „StartupApproved“, nur für eigene Einträge
//! (Benutzer). Einträge für alle Benutzer bräuchten Adminrechte und werden nur angezeigt.
//! Die Signaturprüfung nutzt nur den lokalen Zwischenspeicher (keine Internetabfrage).

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::WinTrust::*;
use windows_sys::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::Shell::{FOLDERID_CommonStartup, FOLDERID_Startup};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK};

use crate::settings::{buttons_right, prune_regions, Act, P, CX, C_DANGER, C_FAINT, C_FG, C_MUTED, C_OK, C_WARN};
use crate::text::Weight;
use crate::tools::T;
use crate::util::{trim_nul, wide};
use crate::{bg, shell, tool_state};

#[derive(Clone, Copy, PartialEq)]
enum Src {
    UserRun,
    UserRunOnce,
    AllRun,
    AllRun32,
    AllRunOnce,
    UserFolder,
    AllFolder,
}

impl Src {
    fn label(self) -> &'static str {
        match self {
            Src::UserRun => tr!("Benutzer", "User"),
            Src::UserRunOnce => tr!("Benutzer, einmalig", "User, once"),
            Src::AllRun | Src::AllRun32 => tr!("Alle Benutzer", "All users"),
            Src::AllRunOnce => tr!("Alle Benutzer, einmalig", "All users, once"),
            Src::UserFolder => tr!("Autostart-Ordner", "Startup folder"),
            Src::AllFolder => tr!("Autostart-Ordner (alle)", "Startup folder (all)"),
        }
    }
    /// Ohne Adminrechte abschaltbar?
    fn toggleable(self) -> bool {
        matches!(self, Src::UserRun | Src::UserFolder)
    }
    /// (Wurzel, Schlüssel) der Freigabe-Liste, die auch der Task-Manager nutzt
    fn approved(self) -> Option<(HKEY, &'static str)> {
        Some(match self {
            Src::UserRun => (HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"),
            Src::AllRun => (HKEY_LOCAL_MACHINE, r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"),
            Src::AllRun32 => (HKEY_LOCAL_MACHINE, r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run32"),
            Src::UserFolder => (HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder"),
            Src::AllFolder => (HKEY_LOCAL_MACHINE, r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder"),
            _ => return None,
        })
    }
}

#[derive(Clone, PartialEq)]
enum Sign {
    Signed(String),
    Windows,
    Unsigned,
    Missing,
}

#[derive(Clone)]
struct Entry {
    name: String,
    /// Wertname bzw. Dateiname (Schlüssel in StartupApproved)
    key: String,
    cmd: String,
    exe: Option<String>,
    src: Src,
    enabled: bool,
    sign: Sign,
    suspicious: bool,
}

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    busy: bool,
    loaded: bool,
}

tool_state!(State);

// ---------------------------------------------------------------- Registry

fn open_key(root: HKEY, path: &str, access: u32) -> Option<HKEY> {
    let mut hk: HKEY = null_mut();
    let p = wide(path);
    (unsafe { RegOpenKeyExW(root, p.as_ptr(), 0, access, &mut hk) } == ERROR_SUCCESS).then_some(hk)
}

/// Alle Werte eines Schlüssels: (Name, Typ, Daten)
fn values(root: HKEY, path: &str, wow: u32) -> Vec<(String, u32, Vec<u8>)> {
    let Some(hk) = open_key(root, path, KEY_READ | wow) else { return Vec::new() };
    let mut out = Vec::new();
    unsafe {
        for i in 0..500 {
            let mut name = [0u16; 512];
            let mut nlen = name.len() as u32;
            let mut ty = 0u32;
            let mut data = vec![0u8; 8192];
            let mut dlen = data.len() as u32;
            let rc = RegEnumValueW(hk, i, name.as_mut_ptr(), &mut nlen, null(), &mut ty, data.as_mut_ptr(), &mut dlen);
            if rc == ERROR_NO_MORE_ITEMS {
                break;
            }
            if rc != ERROR_SUCCESS {
                continue;
            }
            data.truncate(dlen as usize);
            out.push((String::from_utf16_lossy(&name[..nlen as usize]), ty, data));
        }
        RegCloseKey(hk);
    }
    out
}

fn sz(data: &[u8]) -> String {
    let w: Vec<u16> = data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(trim_nul(&w))
}

fn expand(s: &str) -> String {
    let src = wide(s);
    let mut buf = vec![0u16; 2048];
    let n = unsafe { windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW(src.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n > buf.len() {
        return s.to_string();
    }
    String::from_utf16_lossy(trim_nul(&buf))
}

fn windir() -> String {
    expand("%SystemRoot%").to_lowercase()
}

/// Programmpfad aus einer Befehlszeile.
fn exe_from_cmd(cmd: &str) -> Option<String> {
    let c = expand(cmd.trim());
    let path = if let Some(rest) = c.strip_prefix('"') {
        rest.split('"').next()?.to_string()
    } else {
        // ohne Anführungszeichen: kürzester Anfang, der eine vorhandene Datei ist
        let mut found = None;
        let mut acc = String::new();
        for (i, tok) in c.split(' ').enumerate() {
            if i > 0 {
                acc.push(' ');
            }
            acc.push_str(tok);
            if std::path::Path::new(&acc).is_file() {
                found = Some(acc.clone());
                break;
            }
        }
        found.unwrap_or_else(|| c.split(' ').next().unwrap_or("").to_string())
    };
    if path.is_empty() {
        return None;
    }
    if !path.contains('\\') {
        // z. B. „rundll32.exe …“
        let p = format!("{}\\System32\\{}", expand("%SystemRoot%"), path);
        return Some(if p.to_lowercase().ends_with(".exe") { p } else { format!("{p}.exe") });
    }
    Some(path)
}

fn approved(src: Src, name: &str) -> bool {
    let Some((root, key)) = src.approved() else { return true };
    values(root, key, 0)
        .into_iter()
        .find(|(n, _, _)| n.eq_ignore_ascii_case(name))
        .is_none_or(|(_, _, d)| d.first().is_none_or(|b| b & 1 == 0))
}

fn set_approved(src: Src, name: &str, on: bool) -> bool {
    let Some((root, key)) = src.approved() else { return false };
    if root != HKEY_CURRENT_USER {
        return false;
    }
    let mut data = [0u8; 12];
    data[0] = if on { 2 } else { 3 };
    if !on {
        let mut ft: FILETIME = unsafe { zeroed() };
        unsafe { windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime(&mut ft) };
        data[4..8].copy_from_slice(&ft.dwLowDateTime.to_le_bytes());
        data[8..12].copy_from_slice(&ft.dwHighDateTime.to_le_bytes());
    }
    unsafe {
        let mut hk: HKEY = null_mut();
        let k = wide(key);
        if RegCreateKeyExW(HKEY_CURRENT_USER, k.as_ptr(), 0, null(), 0, KEY_SET_VALUE, null(), &mut hk, null_mut()) != ERROR_SUCCESS {
            return false;
        }
        let n = wide(name);
        let rc = RegSetValueExW(hk, n.as_ptr(), 0, REG_BINARY, data.as_ptr(), data.len() as u32);
        RegCloseKey(hk);
        rc == ERROR_SUCCESS
    }
}

// ---------------------------------------------------------------- Verknüpfungen (.lnk)

const CLSID_SHELL_LINK: GUID = GUID::from_u128(0x00021401_0000_0000_C000_000000000046);
const IID_ISHELL_LINK_W: GUID = GUID::from_u128(0x000214F9_0000_0000_C000_000000000046);
const IID_IPERSIST_FILE: GUID = GUID::from_u128(0x0000010B_0000_0000_C000_000000000046);

unsafe fn vt(p: *mut c_void, i: usize) -> usize {
    *(*(p as *const *const usize)).add(i)
}

unsafe fn release(p: *mut c_void) {
    let f: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(vt(p, 2));
    f(p);
}

/// Ziel und Argumente einer Verknüpfung.
fn resolve_lnk(path: &str) -> Option<(String, String)> {
    unsafe {
        let mut sl: *mut c_void = null_mut();
        if CoCreateInstance(&CLSID_SHELL_LINK, null_mut(), CLSCTX_INPROC_SERVER, &IID_ISHELL_LINK_W, &mut sl) < 0 || sl.is_null() {
            return None;
        }
        let qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32 = std::mem::transmute(vt(sl, 0));
        let mut pf: *mut c_void = null_mut();
        let mut out = None;
        if qi(sl, &IID_IPERSIST_FILE, &mut pf) >= 0 && !pf.is_null() {
            let load: unsafe extern "system" fn(*mut c_void, *const u16, u32) -> i32 = std::mem::transmute(vt(pf, 5));
            let p = wide(path);
            if load(pf, p.as_ptr(), 0) >= 0 {
                let get_path: unsafe extern "system" fn(*mut c_void, *mut u16, i32, *mut c_void, u32) -> i32 = std::mem::transmute(vt(sl, 3));
                let get_args: unsafe extern "system" fn(*mut c_void, *mut u16, i32) -> i32 = std::mem::transmute(vt(sl, 10));
                let mut target = vec![0u16; 1024];
                let mut args = vec![0u16; 2048];
                // SLGP_RAWPATH = 4: Umgebungsvariablen nicht auflösen (das machen wir selbst)
                if get_path(sl, target.as_mut_ptr(), target.len() as i32, null_mut(), 4) >= 0 {
                    get_args(sl, args.as_mut_ptr(), args.len() as i32);
                    out = Some((expand(&String::from_utf16_lossy(trim_nul(&target))), String::from_utf16_lossy(trim_nul(&args))));
                }
            }
            release(pf);
        }
        release(sl);
        out
    }
}

// ---------------------------------------------------------------- Signatur

type VerifyTrust = unsafe extern "system" fn(HWND, *mut GUID, *mut c_void) -> i32;
type QueryObject = unsafe extern "system" fn(u32, *const c_void, u32, u32, u32, *mut u32, *mut u32, *mut u32, *mut *mut c_void, *mut *mut c_void, *mut *const c_void) -> i32;
type MsgGetParam = unsafe extern "system" fn(*mut c_void, u32, u32, *mut c_void, *mut u32) -> i32;
type FindCert = unsafe extern "system" fn(*mut c_void, u32, u32, u32, *const c_void, *const c_void) -> *const c_void;
type GetName = unsafe extern "system" fn(*const c_void, u32, u32, *const c_void, *mut u16, u32) -> u32;
type FreeCert = unsafe extern "system" fn(*const c_void) -> i32;
type CloseStore = unsafe extern "system" fn(*mut c_void, u32) -> i32;
type MsgClose = unsafe extern "system" fn(*mut c_void) -> i32;

const WINTRUST_ACTION_GENERIC_VERIFY_V2: GUID = GUID::from_u128(0x00AAC56B_CD44_11D0_8CC2_00C04FC295EE);

/// Gültige eingebettete Signatur? Ohne Internetabfrage (nur zwischengespeicherte Sperrlisten).
fn verify(path: &str) -> bool {
    let Some(f) = shell::sys32("wintrust.dll", c"WinVerifyTrust") else { return false };
    let f: VerifyTrust = unsafe { std::mem::transmute::<usize, VerifyTrust>(f) };
    let p = wide(path);
    unsafe {
        let mut fi: WINTRUST_FILE_INFO = zeroed();
        fi.cbStruct = size_of::<WINTRUST_FILE_INFO>() as u32;
        fi.pcwszFilePath = p.as_ptr();
        let mut wd: WINTRUST_DATA = zeroed();
        wd.cbStruct = size_of::<WINTRUST_DATA>() as u32;
        wd.dwUIChoice = WTD_UI_NONE;
        wd.fdwRevocationChecks = WTD_REVOKE_NONE;
        wd.dwUnionChoice = WTD_CHOICE_FILE;
        wd.Anonymous.pFile = &mut fi;
        wd.dwStateAction = WTD_STATEACTION_VERIFY;
        wd.dwProvFlags = WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE;
        let mut g = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let rc = f(null_mut(), &mut g, &mut wd as *mut _ as *mut c_void);
        wd.dwStateAction = WTD_STATEACTION_CLOSE;
        f(null_mut(), &mut g, &mut wd as *mut _ as *mut c_void);
        rc == 0
    }
}

/// Name des Unterzeichners (z. B. „Microsoft Corporation“).
fn signer(path: &str) -> Option<String> {
    let l = "crypt32.dll";
    unsafe {
        let query: QueryObject = std::mem::transmute(shell::sys32(l, c"CryptQueryObject")?);
        let param: MsgGetParam = std::mem::transmute(shell::sys32(l, c"CryptMsgGetParam")?);
        let find: FindCert = std::mem::transmute(shell::sys32(l, c"CertFindCertificateInStore")?);
        let name: GetName = std::mem::transmute(shell::sys32(l, c"CertGetNameStringW")?);
        let free: FreeCert = std::mem::transmute(shell::sys32(l, c"CertFreeCertificateContext")?);
        let close: CloseStore = std::mem::transmute(shell::sys32(l, c"CertCloseStore")?);
        let mclose: MsgClose = std::mem::transmute(shell::sys32(l, c"CryptMsgClose")?);
        let p = wide(path);
        let (mut enc, mut ct, mut ft) = (0u32, 0u32, 0u32);
        let mut store: *mut c_void = null_mut();
        let mut msg: *mut c_void = null_mut();
        // CERT_QUERY_OBJECT_FILE, CONTENT_FLAG_PKCS7_SIGNED_EMBED, FORMAT_FLAG_BINARY
        if query(1, p.as_ptr().cast(), 0x400, 2, 0, &mut enc, &mut ct, &mut ft, &mut store, &mut msg, null_mut()) == 0 {
            return None;
        }
        let mut out = None;
        let mut n = 0u32;
        // CMSG_SIGNER_CERT_INFO_PARAM = 7
        if param(msg, 7, 0, null_mut(), &mut n) != 0 && n > 0 && n < 1 << 20 {
            let mut buf = vec![0u64; (n as usize).div_ceil(8)];
            if param(msg, 7, 0, buf.as_mut_ptr().cast(), &mut n) != 0 {
                // X509_ASN_ENCODING | PKCS_7_ASN_ENCODING, CERT_FIND_SUBJECT_CERT
                let cert = find(store, 0x0001_0001, 0, 0x000B_0000, buf.as_ptr().cast(), null());
                if !cert.is_null() {
                    let mut nb = [0u16; 256];
                    let len = name(cert, 4 /* SIMPLE_DISPLAY */, 0, null(), nb.as_mut_ptr(), nb.len() as u32);
                    if len > 1 {
                        out = Some(String::from_utf16_lossy(trim_nul(&nb)));
                    }
                    free(cert);
                }
            }
        }
        close(store, 0);
        mclose(msg);
        out
    }
}

fn check(exe: &Option<String>, cmd: &str) -> (Sign, bool) {
    let Some(exe) = exe else { return (Sign::Missing, true) };
    if !std::path::Path::new(exe).is_file() {
        return (Sign::Missing, true);
    }
    let low = exe.to_lowercase();
    let sign = if verify(exe) {
        Sign::Signed(signer(exe).unwrap_or_else(|| tr!("signiert", "signed").into()))
    } else if low.starts_with(&windir()) {
        Sign::Windows // Windows-Dateien sind meist per Katalog signiert
    } else {
        Sign::Unsigned
    };
    let lc = cmd.to_lowercase();
    let risky_place = |s: &str| s.contains("\\appdata\\") || s.contains("\\temp\\") || s.contains("\\programdata\\") || s.contains("\\users\\public\\");
    let host = low.rsplit('\\').next().unwrap_or("");
    let script_host = matches!(host, "rundll32.exe" | "wscript.exe" | "cscript.exe" | "mshta.exe" | "powershell.exe" | "pwsh.exe" | "cmd.exe" | "regsvr32.exe");
    let suspicious = (sign == Sign::Unsigned && risky_place(&low)) || (script_host && (risky_place(&lc) || lc.contains("http")));
    (sign, suspicious)
}

fn collect() -> Vec<Entry> {
    let mut out = Vec::new();
    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const RUNONCE: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
    const RUN32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
    let keys: [(HKEY, &str, u32, Src); 5] = [
        (HKEY_CURRENT_USER, RUN, 0, Src::UserRun),
        (HKEY_CURRENT_USER, RUNONCE, 0, Src::UserRunOnce),
        (HKEY_LOCAL_MACHINE, RUN, KEY_WOW64_64KEY, Src::AllRun),
        (HKEY_LOCAL_MACHINE, RUN32, 0, Src::AllRun32),
        (HKEY_LOCAL_MACHINE, RUNONCE, KEY_WOW64_64KEY, Src::AllRunOnce),
    ];
    for (root, key, wow, src) in keys {
        for (name, ty, data) in values(root, key, wow) {
            if ty != REG_SZ && ty != REG_EXPAND_SZ {
                continue;
            }
            let cmd = sz(&data);
            let exe = exe_from_cmd(&cmd);
            let (sign, suspicious) = check(&exe, &cmd);
            let enabled = approved(src, &name);
            out.push(Entry { key: name.clone(), name: if name.is_empty() { tr!("(ohne Namen)", "(no name)").into() } else { name }, cmd, exe, src, enabled, sign, suspicious });
        }
    }
    unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
    for (id, src) in [(&FOLDERID_Startup, Src::UserFolder), (&FOLDERID_CommonStartup, Src::AllFolder)] {
        let Some(dir) = shell::known_folder(id) else { continue };
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten().take(200) {
            let file = e.file_name().to_string_lossy().into_owned();
            if file.eq_ignore_ascii_case("desktop.ini") || !e.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let full = e.path().to_string_lossy().into_owned();
            let (exe, cmd) = if file.to_lowercase().ends_with(".lnk") {
                match resolve_lnk(&full) {
                    Some((t, a)) if !t.is_empty() => (Some(t.clone()), format!("{t} {a}").trim().to_string()),
                    _ => (None, full.clone()),
                }
            } else {
                (Some(full.clone()), full.clone())
            };
            let (sign, suspicious) = check(&exe, &cmd);
            let enabled = approved(src, &file);
            let name = file.strip_suffix(".lnk").unwrap_or(&file).to_string();
            out.push(Entry { name, key: file, cmd, exe, src, enabled, sign, suspicious });
        }
    }
    unsafe { CoUninitialize() };
    out.sort_by_key(|e| (!e.suspicious, e.name.to_lowercase()));
    out
}

fn refresh() {
    if with(|s| std::mem::replace(&mut s.busy, true)).unwrap_or(true) {
        return;
    }
    bg::run(|| {
        let list = collect();
        Box::new(move || {
            with(|s| {
                s.entries = list;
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

pub fn act(hwnd: HWND, t: T) {
    match t {
        T::BootRefresh => refresh(),
        T::BootToggle(i) => {
            let Some(Some(e)) = with(|s| s.entries.get(i).cloned()) else { return };
            if !e.src.toggleable() {
                return;
            }
            let on = !e.enabled;
            if set_approved(e.src, &e.key, on) {
                with(|s| {
                    if let Some(x) = s.entries.get_mut(i) {
                        x.enabled = on;
                    }
                });
            } else {
                shell::message(hwnd, tr!("Der Eintrag konnte nicht geändert werden.", "The entry could not be changed."), MB_ICONWARNING | MB_OK);
            }
        }
        T::BootShow(i) => {
            if let Some(Some(exe)) = with(|s| s.entries.get(i).and_then(|e| e.exe.clone())) {
                if std::path::Path::new(&exe).exists() {
                    shell::show_in_explorer(&wide(&exe));
                }
            }
        }
        _ => {}
    }
    crate::settings::invalidate();
}

pub fn page(p: &mut P, scroll: i32) -> i32 {
    let x = CX;
    let w = p.w - 34.0 - x;
    buttons_right(p, x + w, 70.0, &[(tr!("Aktualisieren", "Refresh"), 0, Act::Tool(T::BootRefresh))]);
    p.text_c(tr!("Programme, die mit Windows starten. Abschalten wirkt wie im Task-Manager.", "Programs that start with Windows. Turning one off works like in Task Manager."), x, 86.0, 12.0, Weight::Normal, C_MUTED, w - 150.0);
    let top = 112.0;
    let view_h = p.h - 24.0 - top;
    ST.with(|c| {
        let Ok(s) = c.try_borrow() else { return 0 };
        if s.busy && s.entries.is_empty() {
            p.text_c(tr!("Wird geprüft …", "Checking …"), x, top + 14.0, 12.5, Weight::Normal, C_MUTED, w);
            return 0;
        }
        if s.entries.is_empty() {
            p.text_c(tr!("Keine Autostart-Einträge gefunden.", "No startup entries found."), x, top + 14.0, 12.5, Weight::Normal, C_MUTED, w);
            return 0;
        }
        let rh = 60.0;
        let total = rh * s.entries.len() as f32;
        let max = ((total - view_h) * p.s).max(0.0) as i32;
        let clip = p.r(x - 2.0, top, w + 4.0, view_h);
        p.c.set_clip(Some(clip));
        let before = p.regions.len();
        let y0 = top - scroll.min(max) as f32 / p.s;
        p.card(x, y0, w, total);
        for (i, e) in s.entries.iter().enumerate() {
            let ry = y0 + i as f32 * rh;
            if i > 0 {
                p.line(x + 16.0, ry, w - 32.0);
            }
            if ry + rh < top || ry > top + view_h {
                continue;
            }
            let (dot, status) = match (&e.sign, e.suspicious) {
                (_, true) => (C_DANGER, tr!("Verdächtig", "Suspicious").to_string()),
                (Sign::Signed(n), _) => (C_OK, n.clone()),
                (Sign::Windows, _) => (C_FAINT, "Windows".to_string()),
                (Sign::Unsigned, _) => (C_WARN, tr!("Nicht signiert", "Not signed").to_string()),
                (Sign::Missing, _) => (C_DANGER, tr!("Datei fehlt", "File missing").to_string()),
            };
            let d = p.rf(x + 16.0, ry + 17.0, 8.0, 8.0);
            p.c.fill_rrect(d, 4.0 * p.s, dot);
            let mut btns: Vec<(&str, u8, Act)> = Vec::new();
            if e.exe.is_some() {
                btns.push((tr!("Zeigen", "Show"), 0, Act::Tool(T::BootShow(i))));
            }
            let mut left = buttons_right(p, x + w - 76.0, ry + 14.0, &btns);
            if e.src.toggleable() {
                p.toggle(x + w - 56.0, ry + rh / 2.0, e.enabled, true, Act::Tool(T::BootToggle(i)));
            } else {
                left = left.min(x + w - 76.0);
                let t = if e.enabled { tr!("an", "on") } else { tr!("aus", "off") };
                let tw = p.text_w(t, 11.5, Weight::Normal);
                p.text_c(t, x + w - 37.0 - tw / 2.0, ry + rh / 2.0, 11.5, Weight::Normal, C_FAINT, 40.0);
            }
            let col = if e.enabled { C_FG } else { C_MUTED };
            p.text_c(&e.name, x + 34.0, ry + 20.0, 13.0, Weight::Semi, col, left - x - 44.0);
            let sub = format!("{status} · {} · {}", e.src.label(), e.exe.as_deref().unwrap_or(&e.cmd));
            p.text_c(&sub, x + 34.0, ry + 40.0, 11.0, Weight::Normal, if e.suspicious { C_DANGER } else { C_MUTED }, left - x - 44.0);
        }
        p.c.set_clip(None);
        prune_regions(p, before, clip);
        max
    })
}
