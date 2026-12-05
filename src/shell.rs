//! Dünne Hüllen um Shell-Funktionen: Öffnen, Ordnerauswahl, Meldungen.

use std::ffi::{c_void, OsString};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStringExt;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::util::{trim_nul, wide};

/// Öffnet eine Datei/einen Ordner wie ein Doppelklick im Explorer.
/// Windows' Zonenprüfung (Warnung bei Dateien aus dem Internet) bleibt aktiv,
/// da wir SEE_MASK_NOZONECHECKS bewusst NICHT setzen.
pub fn open(path: &[u16]) {
    exec(path, None, 0);
}

pub fn properties(path: &[u16]) {
    let verb = wide("properties");
    exec(path, Some(&verb), SEE_MASK_INVOKEIDLIST);
}

fn exec(path: &[u16], verb: Option<&[u16]>, mask: u32) {
    debug_assert_eq!(path.last(), Some(&0));
    unsafe {
        let mut sei: SHELLEXECUTEINFOW = zeroed();
        sei.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.fMask = mask | SEE_MASK_FLAG_LOG_USAGE;
        sei.lpVerb = verb.map_or(null(), |v| v.as_ptr());
        sei.lpFile = path.as_ptr();
        sei.nShow = SW_SHOWNORMAL;
        ShellExecuteExW(&mut sei);
    }
}

pub fn show_in_explorer(path: &[u16]) {
    unsafe {
        let pidl = ILCreateFromPathW(path.as_ptr());
        if !pidl.is_null() {
            SHOpenFolderAndSelectItems(pidl, 0, null(), 0);
            ILFree(pidl);
        }
    }
}

pub fn browse_folder(owner: HWND, title: &str) -> Option<String> {
    browse(owner, title, false)
}

/// Auswahl einer Datei oder eines Ordners.
pub fn browse_any(owner: HWND, title: &str) -> Option<String> {
    browse(owner, title, true)
}

fn browse(owner: HWND, title: &str, files: bool) -> Option<String> {
    let title = wide(title);
    let mut name = vec![0u16; 260];
    unsafe {
        let mut bi: BROWSEINFOW = zeroed();
        bi.hwndOwner = owner;
        bi.pszDisplayName = name.as_mut_ptr();
        bi.lpszTitle = title.as_ptr();
        bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | if files { BIF_BROWSEINCLUDEFILES } else { 0 };
        let pidl = SHBrowseForFolderW(&bi);
        if pidl.is_null() {
            return None;
        }
        let mut buf = vec![0u16; crate::config::MAX_PATH_CHARS + 1];
        let ok = SHGetPathFromIDListEx(pidl, buf.as_mut_ptr(), buf.len() as u32, 0);
        CoTaskMemFree(pidl as *const c_void);
        if ok == 0 {
            return None;
        }
        OsString::from_wide(trim_nul(&buf)).into_string().ok()
    }
}

pub fn known_folder(id: &windows_sys::core::GUID) -> Option<String> {
    unsafe {
        let mut p = null_mut();
        if SHGetKnownFolderPath(id, 0, null_mut(), &mut p) != 0 || p.is_null() {
            return None;
        }
        let len = (0..).take_while(|&i| *p.add(i) != 0).count();
        let s = OsString::from_wide(std::slice::from_raw_parts(p, len)).into_string().ok();
        CoTaskMemFree(p as _);
        s
    }
}

pub fn message(owner: HWND, text: &str, flags: MESSAGEBOX_STYLE) -> i32 {
    let t = wide(text);
    let c = wide(crate::APP_NAME);
    unsafe { MessageBoxW(owner, t.as_ptr(), c.as_ptr(), flags | MB_SETFOREGROUND) }
}

pub fn confirm(owner: HWND, text: &str) -> bool {
    message(owner, text, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) == IDYES
}

/// dwmapi.dll wird bewusst erst zur Laufzeit und nur aus System32 geladen.
fn dwm(name: &'static std::ffi::CStr) -> Option<unsafe extern "system" fn() -> isize> {
    static LIB: OnceLock<usize> = OnceLock::new();
    let lib = *LIB.get_or_init(|| unsafe {
        LoadLibraryExW(wide("dwmapi.dll").as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) as usize
    });
    if lib == 0 {
        return None;
    }
    unsafe { GetProcAddress(lib as _, name.as_ptr().cast()) }
}

/// Ist ein Fenster "versteckt" (z. B. auf einem anderen virtuellen Desktop)?
pub fn is_cloaked(hwnd: HWND) -> bool {
    type F = unsafe extern "system" fn(HWND, u32, *mut c_void, u32) -> i32;
    static FUNC: OnceLock<Option<F>> = OnceLock::new();
    let Some(f) = *FUNC.get_or_init(|| dwm(c"DwmGetWindowAttribute").map(|p| unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, F>(p) })) else {
        return false;
    };
    let mut cloaked: u32 = 0;
    const DWMWA_CLOAKED: u32 = 14;
    unsafe { f(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4) == 0 && cloaked != 0 }
}

/// Fensterattribut setzen (z. B. dunkle Titelleiste, runde Ecken). Fehler werden ignoriert
/// (ältere Windows-Versionen kennen nicht alle Attribute).
pub fn dwm_set(hwnd: HWND, attr: u32, value: u32) {
    type F = unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
    if let Some(p) = dwm(c"DwmSetWindowAttribute") {
        unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, F>(p)(hwnd, attr, &value as *const u32 as *const c_void, 4) };
    }
}

/// Rahmen in den Client-Bereich ziehen: randlose Fenster behalten so den Schatten.
pub fn dwm_extend_frame(hwnd: HWND, top: i32) {
    #[repr(C)]
    struct Margins {
        l: i32,
        r: i32,
        t: i32,
        b: i32,
    }
    type F = unsafe extern "system" fn(HWND, *const Margins) -> i32;
    if let Some(p) = dwm(c"DwmExtendFrameIntoClientArea") {
        let m = Margins { l: 0, r: 0, t: top, b: 0 };
        unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, F>(p)(hwnd, &m) };
    }
}

pub const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
pub const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;

pub struct Menu(pub HMENU);
impl Menu {
    pub fn new() -> Self {
        Menu(unsafe { CreatePopupMenu() })
    }
    pub fn item(&self, id: usize, text: &str) {
        self.flags(id, text, MF_STRING);
    }
    pub fn flags(&self, id: usize, text: &str, flags: MENU_ITEM_FLAGS) {
        let t = wide(text);
        unsafe { AppendMenuW(self.0, flags, id, t.as_ptr()) };
    }
    /// Untermenü anhängen (wird mit dem übergeordneten Menü freigegeben).
    pub fn sub(&self, text: &str, sub: Menu, enabled: bool) {
        let t = wide(text);
        let flags = MF_POPUP | MF_STRING | if enabled { 0 } else { MF_GRAYED };
        unsafe { AppendMenuW(self.0, flags, sub.0 as usize, t.as_ptr()) };
        std::mem::forget(sub);
    }
    pub fn sep(&self) {
        unsafe { AppendMenuW(self.0, MF_SEPARATOR, 0, null()) };
    }
    /// Zeigt das Menü an der Mausposition und liefert die gewählte ID (0 = nichts).
    pub fn show(self, owner: HWND) -> usize {
        unsafe {
            let mut pt = zeroed();
            GetCursorPos(&mut pt);
            SetForegroundWindow(owner);
            let cmd = TrackPopupMenuEx(
                self.0,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                pt.x,
                pt.y,
                owner,
                null(),
            );
            PostMessageW(owner, WM_NULL, 0, 0);
            cmd as usize
        }
    }
}
impl Drop for Menu {
    fn drop(&mut self) {
        unsafe { DestroyMenu(self.0) };
    }
}

/// Funktion aus einer System-DLL, erst zur Laufzeit und nur aus System32 geladen
/// (kein Eintrag in der Importtabelle, kein Nachladen aus fremden Ordnern).
pub fn sys32(dll: &str, name: &std::ffi::CStr) -> Option<usize> {
    unsafe {
        let lib = LoadLibraryExW(wide(dll).as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if lib.is_null() {
            return None;
        }
        GetProcAddress(lib, name.as_ptr().cast()).map(|f| f as usize)
    }
}
