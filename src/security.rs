//! Härtung des eigenen Prozesses. Wird als Allererstes in `main` aufgerufen.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows_sys::Win32::System::LibraryLoader::{
    SetDefaultDllDirectories, SetDllDirectoryW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcessToken, ProcessExtensionPointDisablePolicy, ProcessImageLoadPolicy,
    SetProcessMitigationPolicy,
};

pub fn harden() {
    unsafe {
        // DLLs nur noch aus System32 nachladen: verhindert "DLL-Planting",
        // z. B. eine präparierte DLL neben der EXE im Downloads-Ordner.
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
        let empty = [0u16];
        SetDllDirectoryW(empty.as_ptr()); // aktuelles Verzeichnis aus der Suche entfernen

        // Veraltete Einschleus-Wege sperren (AppInit-DLLs, Winsock-LSPs, globale Hooks).
        let ext: u32 = 0b1; // DisableExtensionPoints
        SetProcessMitigationPolicy(
            ProcessExtensionPointDisablePolicy,
            &ext as *const u32 as *const c_void,
            size_of::<u32>(),
        );
        // Keine DLLs von Netzlaufwerken oder mit "Low"-Integrität laden, System32 bevorzugen.
        let img: u32 = 0b111; // NoRemoteImages | NoLowMandatoryLabelImages | PreferSystem32Images
        SetProcessMitigationPolicy(ProcessImageLoadPolicy, &img as *const u32 as *const c_void, size_of::<u32>());
    }
}

/// Läuft der Prozess mit Administratorrechten? Dann würden alle aus BitCubby
/// gestarteten Programme ebenfalls als Admin laufen – das wollen wir nicht.
pub fn is_elevated() -> bool {
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elev: TOKEN_ELEVATION = zeroed();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elev as *mut _ as *mut c_void,
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        CloseHandle(token);
        ok != 0 && elev.TokenIsElevated != 0
    }
}
