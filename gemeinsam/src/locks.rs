//! „Wer sperrt das?“ – findet Programme, die eine Datei oder einen Ordner offen halten.
//!
//! Drei Quellen, alle nur lesend und ohne Adminrechte:
//! 1. Offene Datei-Handles aller Prozesse des eigenen Benutzers (wie Process Explorer):
//!    findet auch Ordner, die z. B. als Arbeitsordner einer Konsole offen sind.
//! 2. Programme und DLLs, die aus dem Ordner heraus laufen.
//! 3. Der Windows-„Restart Manager“ (liefert gut lesbare Programmnamen und Dienste).
//!
//! Prozesse mit Adminrechten oder vom System sind ohne Adminrechte nicht einsehbar;
//! ihre Anzahl wird gemeldet.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::time::Duration;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::ProcessStatus::*;
use windows_sys::Win32::System::RestartManager::*;
use windows_sys::Win32::System::Threading::*;

use crate::util::{trim_nul, wide};

pub struct Locker {
    pub pid: u32,
    /// Startzeit des Prozesses: schützt davor, eine inzwischen neu vergebene PID zu beenden.
    pub start: u64,
    pub name: String,
    pub exe: Option<String>,
    pub why: Vec<String>,
    pub more: usize,
    pub can_end: bool,
    pub is_self: bool,
    pub is_explorer: bool,
    pub service: bool,
}

pub struct Report {
    pub lockers: Vec<Locker>,
    /// Prozesse, die ohne Adminrechte nicht geprüft werden konnten
    pub hidden: usize,
}

const MAX_WHY: usize = 3;
const MAX_RM_FILES: usize = 2000;

fn lower(s: &str) -> String {
    s.to_lowercase()
}

/// `\\?\C:\x` → `C:\x`; Netzwerk- und Gerätepfade → None.
fn dos_path(p: &str) -> Option<String> {
    let p = p.strip_prefix(r"\\?\").unwrap_or(p);
    let b = p.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\').then(|| p.to_string())
}

/// Normalisiert den Pfad über das Dateisystem (Groß-/Kleinschreibung, kurze 8.3-Namen,
/// Verknüpfungen). Geöffnet wird ohne Zugriffsrechte und mit voller Freigabe.
fn canonical(path: &str) -> Option<(String, bool)> {
    unsafe {
        let p = wide(path);
        let h = CreateFileW(
            p.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        );
        if h == INVALID_HANDLE_VALUE {
            let attr = GetFileAttributesW(p.as_ptr());
            if attr == INVALID_FILE_ATTRIBUTES {
                return None;
            }
            return Some((path.trim_end_matches('\\').to_string(), attr & FILE_ATTRIBUTE_DIRECTORY != 0));
        }
        let name = final_path(h);
        let mut info: BY_HANDLE_FILE_INFORMATION = zeroed();
        let dir = GetFileInformationByHandle(h, &mut info) != 0 && info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        CloseHandle(h);
        Some((name.and_then(|n| dos_path(&n)).unwrap_or_else(|| path.to_string()).trim_end_matches('\\').to_string(), dir))
    }
}

fn final_path(h: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, 0) } as usize;
    (n > 0 && n < buf.len()).then(|| String::from_utf16_lossy(&buf[..n]))
}

struct Target {
    path: String,
    low: String,
    dir: bool,
}

impl Target {
    /// Liegt `p` (klein geschrieben) in bzw. ist das Ziel? Liefert den Anzeigenamen.
    fn rel(&self, p_low: &str, p: &str) -> Option<String> {
        if p_low == self.low {
            return Some(p.rsplit('\\').next().unwrap_or(p).to_string());
        }
        if self.dir && p_low.len() > self.low.len() && p_low.starts_with(&self.low) && p_low.as_bytes()[self.low.len()] == b'\\' {
            return Some(p[self.low.len() + 1..].to_string());
        }
        None
    }
}

// ---------------------------------------------------------------- Prozesse

struct Proc {
    h: HANDLE,
}

impl Proc {
    fn open(pid: u32, access: u32) -> Option<Proc> {
        let h = unsafe { OpenProcess(access, 0, pid) };
        (!h.is_null()).then_some(Proc { h })
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.h) };
    }
}

fn start_time(pid: u32) -> u64 {
    let Some(p) = Proc::open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else { return 0 };
    unsafe {
        let (mut c, mut e, mut k, mut u): (FILETIME, FILETIME, FILETIME, FILETIME) = zeroed();
        if GetProcessTimes(p.h, &mut c, &mut e, &mut k, &mut u) == 0 {
            return 0;
        }
        (c.dwHighDateTime as u64) << 32 | c.dwLowDateTime as u64
    }
}

fn image_path(pid: u32) -> Option<String> {
    let p = Proc::open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut buf = vec![0u16; 1024];
    let mut n = buf.len() as u32;
    unsafe { (QueryFullProcessImageNameW(p.h, 0, buf.as_mut_ptr(), &mut n) != 0).then(|| String::from_utf16_lossy(&buf[..n as usize])) }
}

fn all_pids() -> Vec<u32> {
    let mut v = vec![0u32; 4096];
    loop {
        let mut needed = 0u32;
        if unsafe { K32EnumProcesses(v.as_mut_ptr(), (v.len() * 4) as u32, &mut needed) } == 0 {
            return Vec::new();
        }
        let n = needed as usize / 4;
        if n < v.len() || v.len() >= 1 << 20 {
            v.truncate(n);
            return v;
        }
        v.resize(v.len() * 2, 0);
    }
}

/// Module (EXE und DLLs) eines Prozesses.
fn modules(pid: u32) -> Option<Vec<String>> {
    let p = Proc::open(pid, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ)?;
    let mut mods: Vec<HMODULE> = vec![null_mut(); 1024];
    unsafe {
        let mut needed = 0u32;
        let cb = (mods.len() * size_of::<HMODULE>()) as u32;
        if K32EnumProcessModulesEx(p.h, mods.as_mut_ptr(), cb, &mut needed, LIST_MODULES_ALL) == 0 {
            return None;
        }
        mods.truncate((needed as usize / size_of::<HMODULE>()).min(mods.len()));
        let mut out = Vec::with_capacity(mods.len());
        let mut buf = vec![0u16; 1024];
        for m in mods {
            let n = K32GetModuleFileNameExW(p.h, m, buf.as_mut_ptr(), buf.len() as u32) as usize;
            if n > 0 {
                out.push(String::from_utf16_lossy(&buf[..n]));
            }
        }
        Some(out)
    }
}

// ---------------------------------------------------------------- offene Handles

#[repr(C)]
#[derive(Clone, Copy)]
struct HandleEntry {
    object: usize,
    pid: usize,
    handle: usize,
    access: u32,
    backtrace: u16,
    type_index: u16,
    attrs: u32,
    reserved: u32,
}

const SYSTEM_EXTENDED_HANDLE_INFORMATION: u32 = 64;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;

/// Alle Handles im System (nur Zahlen, keine Inhalte).
fn handle_table() -> Option<Vec<HandleEntry>> {
    type Nqsi = unsafe extern "system" fn(u32, *mut c_void, u32, *mut u32) -> i32;
    let f: Nqsi = unsafe { std::mem::transmute(crate::shell::sys32("ntdll.dll", c"NtQuerySystemInformation")?) };
    let mut buf: Vec<u64> = vec![0; 1 << 19]; // 4 MB
    loop {
        let mut len = 0u32;
        let st = unsafe { f(SYSTEM_EXTENDED_HANDLE_INFORMATION, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut len) };
        if st == STATUS_INFO_LENGTH_MISMATCH {
            let want = (len as usize / 8 + 1).max(buf.len() * 2);
            if want > 1 << 26 {
                return None; // > 512 MB: lieber aufgeben
            }
            buf = vec![0; want];
            continue;
        }
        if st < 0 {
            return None;
        }
        let count = buf[0] as usize;
        let avail = (buf.len() * 8 - 16) / size_of::<HandleEntry>();
        let first = unsafe { (buf.as_ptr() as *const u8).add(16) as *const HandleEntry };
        return Some((0..count.min(avail)).map(|i| unsafe { *first.add(i) }).collect());
    }
}

/// Fragt Dateinamen von Handles in einem eigenen Thread ab: Bei Handles mit
/// hängender synchroner Ein-/Ausgabe (z. B. Pipes) würde die Abfrage ewig warten.
struct Namer {
    tx: mpsc::Sender<usize>,
    rx: mpsc::Receiver<Option<String>>,
}

impl Namer {
    fn new() -> Option<Namer> {
        let (tx, wrx) = mpsc::channel::<usize>();
        let (wtx, rx) = mpsc::channel::<Option<String>>();
        std::thread::Builder::new()
            .stack_size(64 * 1024)
            .spawn(move || {
                for h in wrx {
                    let h = h as HANDLE;
                    let name = unsafe { (GetFileType(h) == FILE_TYPE_DISK).then(|| final_path(h)).flatten() };
                    unsafe { CloseHandle(h) };
                    if wtx.send(name).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Namer { tx, rx })
    }
}

/// (pid, Pfad) aller offenen Dateien unter dem Ziel; zusätzlich die Zahl nicht prüfbarer Prozesse.
fn open_handles(t: &Target, out: &mut Vec<(u32, String)>) -> usize {
    let me = unsafe { GetCurrentProcessId() };
    // Typnummer für „Datei“ ermitteln: eigene Datei öffnen und in der Tabelle suchen
    let Ok(exe) = std::env::current_exe() else { return 0 };
    let probe = unsafe {
        CreateFileW(
            wide(&exe.to_string_lossy()).as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if probe == INVALID_HANDLE_VALUE {
        return 0;
    }
    let table = handle_table();
    unsafe { CloseHandle(probe) };
    let Some(table) = table else { return 0 };
    let Some(file_type) = table.iter().find(|e| e.pid == me as usize && e.handle == probe as usize).map(|e| e.type_index) else {
        return 0;
    };

    let mut procs: BTreeMap<usize, Option<Proc>> = BTreeMap::new();
    let mut hidden = 0;
    let Some(mut namer) = Namer::new() else { return 0 };
    let mut stuck = 0;
    let cur = unsafe { GetCurrentProcess() };
    for e in table.iter().filter(|e| e.type_index == file_type && e.pid > 4 && e.pid != me as usize) {
        let p = procs.entry(e.pid).or_insert_with(|| {
            let p = Proc::open(e.pid as u32, PROCESS_DUP_HANDLE);
            if p.is_none() {
                hidden += 1;
            }
            p
        });
        let Some(p) = p else { continue };
        let mut dup: HANDLE = null_mut();
        if unsafe { DuplicateHandle(p.h, e.handle as HANDLE, cur, &mut dup, 0, 0, DUPLICATE_SAME_ACCESS) } == 0 {
            continue;
        }
        if namer.tx.send(dup as usize).is_err() {
            unsafe { CloseHandle(dup) };
            break;
        }
        match namer.rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Some(name)) => {
                if let Some(d) = dos_path(&name) {
                    if t.rel(&lower(&d), &d).is_some() {
                        out.push((e.pid as u32, d));
                    }
                }
            }
            Ok(None) => {}
            Err(_) => {
                // Hängt: Thread zurücklassen (er endet, sobald die Ein-/Ausgabe fertig ist)
                stuck += 1;
                if stuck > 4 {
                    break;
                }
                match Namer::new() {
                    Some(n) => namer = n,
                    None => break,
                }
            }
        }
    }
    hidden
}

// ---------------------------------------------------------------- Restart Manager

type RmStart = unsafe extern "system" fn(*mut u32, u32, *mut u16) -> u32;
type RmRegister = unsafe extern "system" fn(u32, u32, *const *const u16, u32, *const RM_UNIQUE_PROCESS, u32, *const *const u16) -> u32;
type RmList = unsafe extern "system" fn(u32, *mut u32, *mut u32, *mut RM_PROCESS_INFO, *mut u32) -> u32;
type RmEnd = unsafe extern "system" fn(u32) -> u32;

fn collect_files(dir: &str, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if out.len() >= MAX_RM_FILES {
            return;
        }
        let Ok(ft) = e.file_type() else { continue };
        let p = e.path().to_string_lossy().into_owned();
        if ft.is_dir() && !ft.is_symlink() {
            collect_files(&p, out);
        } else if ft.is_file() {
            out.push(p);
        }
    }
}

fn restart_manager(t: &Target) -> Vec<RM_PROCESS_INFO> {
    let lib = "rstrtmgr.dll";
    let (Some(start), Some(reg), Some(list), Some(end)) = (
        crate::shell::sys32(lib, c"RmStartSession"),
        crate::shell::sys32(lib, c"RmRegisterResources"),
        crate::shell::sys32(lib, c"RmGetList"),
        crate::shell::sys32(lib, c"RmEndSession"),
    ) else {
        return Vec::new();
    };
    let (start, reg, list, end): (RmStart, RmRegister, RmList, RmEnd) = unsafe {
        (std::mem::transmute::<usize, RmStart>(start), std::mem::transmute::<usize, RmRegister>(reg), std::mem::transmute::<usize, RmList>(list), std::mem::transmute::<usize, RmEnd>(end))
    };
    let mut files = Vec::new();
    if t.dir {
        collect_files(&t.path, &mut files);
    } else {
        files.push(t.path.clone());
    }
    if files.is_empty() {
        return Vec::new();
    }
    let wides: Vec<Vec<u16>> = files.iter().map(|f| wide(f)).collect();
    let ptrs: Vec<*const u16> = wides.iter().map(|w| w.as_ptr()).collect();
    unsafe {
        let mut session = 0u32;
        let mut key = [0u16; 64];
        if start(&mut session, 0, key.as_mut_ptr()) != 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        if reg(session, ptrs.len() as u32, ptrs.as_ptr(), 0, null(), 0, null()) == 0 {
            let mut n = 16u32;
            for _ in 0..4 {
                let mut needed = 0u32;
                let mut got = n;
                let mut reasons = 0u32;
                let mut infos: Vec<RM_PROCESS_INFO> = vec![zeroed(); n as usize];
                let rc = list(session, &mut needed, &mut got, infos.as_mut_ptr(), &mut reasons);
                if rc == 0 {
                    infos.truncate(got as usize);
                    out = infos;
                    break;
                }
                if rc != ERROR_MORE_DATA {
                    break;
                }
                n = needed + 4;
            }
        }
        end(session);
        out
    }
}

// ---------------------------------------------------------------- Suche

/// Sucht alle Programme, die `path` (Datei oder Ordner) offen halten. Dauert ggf. einige Sekunden:
/// im Hintergrund aufrufen.
pub fn find(path: &str) -> Result<Report, String> {
    if !crate::config::folder_allowed(path) {
        return Err(tr!("Nur Dateien und Ordner auf lokalen Laufwerken (z. B. C:\\…) können geprüft werden.", "Only files and folders on local drives (e.g. C:\\…) can be checked.").into());
    }
    let Some((path, dir)) = canonical(path) else {
        return Err(tr!("Die Datei bzw. der Ordner wurde nicht gefunden.", "The file or folder was not found.").into());
    };
    if path.len() <= 3 {
        return Err(tr!("Bitte eine Datei oder einen Ordner wählen, nicht ein ganzes Laufwerk.", "Please choose a file or folder, not a whole drive.").into());
    }
    let t = Target { low: lower(&path), path, dir };
    let me = unsafe { GetCurrentProcessId() };
    let mut found: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    let mut add = |pid: u32, why: String| {
        let v = found.entry(pid).or_default();
        if !v.contains(&why) {
            v.push(why);
        }
    };

    // 1. offene Dateien
    let mut opened = Vec::new();
    let hidden = open_handles(&t, &mut opened);
    for (pid, p) in opened {
        if let Some(rel) = t.rel(&lower(&p), &p) {
            add(pid, trf!("hat „{rel}“ geöffnet", "has “{rel}” open"));
        }
    }
    // 2. laufende Programme und geladene DLLs
    for pid in all_pids().into_iter().filter(|&p| p > 4) {
        match modules(pid) {
            Some(mods) => {
                for (i, m) in mods.iter().enumerate() {
                    if let Some(rel) = t.rel(&lower(m), m) {
                        add(pid, if i == 0 { trf!("läuft aus „{rel}“", "runs from “{rel}”") } else { trf!("hat „{rel}“ geladen", "has loaded “{rel}”") });
                    }
                }
            }
            None => {
                if let Some(exe) = image_path(pid) {
                    if let Some(rel) = t.rel(&lower(&exe), &exe) {
                        add(pid, trf!("läuft aus „{rel}“", "runs from “{rel}”"));
                    }
                }
            }
        }
    }
    // 3. Restart Manager (Namen, Dienste)
    let mut rm_names: BTreeMap<u32, (String, bool, bool)> = BTreeMap::new();
    for info in restart_manager(&t) {
        let pid = info.Process.dwProcessId;
        let name = String::from_utf16_lossy(trim_nul(&info.strAppName));
        let svc = String::from_utf16_lossy(trim_nul(&info.strServiceShortName));
        let service = info.ApplicationType == RmService;
        let explorer = info.ApplicationType == RmExplorer;
        let shown = if service && !svc.is_empty() { trf!("{name} (Dienst {svc})", "{name} (service {svc})") } else { name };
        rm_names.insert(pid, (shown, service, explorer));
        found.entry(pid).or_insert_with(|| vec![tr!("verwendet eine Datei darin", "uses a file inside").into()]);
    }

    let mut lockers: Vec<Locker> = found
        .into_iter()
        .map(|(pid, mut why)| {
            let exe = image_path(pid);
            let file = exe.as_deref().map(|e| e.rsplit('\\').next().unwrap_or(e).to_string());
            let (rm_name, service, rm_explorer) = rm_names.remove(&pid).unwrap_or_default();
            let is_explorer = rm_explorer || file.as_deref().is_some_and(|f| f.eq_ignore_ascii_case("explorer.exe"));
            let name = if !rm_name.is_empty() {
                rm_name
            } else {
                file.clone().unwrap_or_else(|| trf!("Prozess {pid}", "Process {pid}"))
            };
            let more = why.len().saturating_sub(MAX_WHY);
            why.truncate(MAX_WHY);
            let can_end = pid == me || Proc::open(pid, PROCESS_TERMINATE).is_some();
            Locker { pid, start: start_time(pid), name, exe, why, more, can_end, is_self: pid == me, is_explorer, service }
        })
        .collect();
    lockers.sort_by_key(|l| (l.is_explorer, l.name.to_lowercase()));
    Ok(Report { lockers, hidden })
}

/// Beendet den Prozess – nur, wenn es noch derselbe ist (gleiche Startzeit).
pub fn terminate(pid: u32, start: u64) -> Result<(), String> {
    let p = Proc::open(pid, PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE)
        .ok_or(tr!("Kein Zugriff – das Programm läuft mit Administrator- oder Systemrechten.", "No access – the program runs with administrator or system rights."))?;
    if start != 0 && start_time(pid) != start {
        return Err(tr!("Das Programm wurde inzwischen beendet.", "The program has already exited.").into());
    }
    unsafe {
        if TerminateProcess(p.h, 1) == 0 {
            return Err(trf!("Beenden fehlgeschlagen (Fehler {}).", "Closing failed (error {}).", GetLastError()));
        }
        WaitForSingleObject(p.h, 3000);
    }
    Ok(())
}

/// Explorer beenden und – falls Windows ihn nicht selbst neu startet – wieder starten.
pub fn restart_explorer(pid: u32, start: u64) -> Result<(), String> {
    terminate(pid, start)?;
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(2500));
        let tray = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW(wide("Shell_TrayWnd").as_ptr(), null()) };
        if tray.is_null() {
            start_explorer();
        }
    });
    Ok(())
}

fn start_explorer() {
    unsafe {
        let mut dir = [0u16; 260];
        let n = windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW(dir.as_mut_ptr(), dir.len() as u32) as usize;
        if n == 0 || n >= dir.len() {
            return;
        }
        let exe = format!("{}\\explorer.exe", String::from_utf16_lossy(&dir[..n]));
        let app = wide(&exe);
        let mut cmd = wide(&format!("\"{exe}\""));
        let mut si: STARTUPINFOW = zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = zeroed();
        if CreateProcessW(app.as_ptr(), cmd.as_mut_ptr(), null(), null(), 0, 0, null(), null(), &si, &mut pi) != 0 {
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
        }
    }
}
