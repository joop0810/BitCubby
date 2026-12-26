//! Einträge in der Registry, ausschließlich unter HKEY_CURRENT_USER (keine Adminrechte):
//! - Autostart (…\CurrentVersion\Run)
//! - Menüpunkt "Neuer BitCubby-Bereich" im Rechtsklickmenü des Desktops
//!
//! Es wird kein Code in den Explorer geladen (keine Shell-Erweiterung) –
//! der Menüpunkt startet nur `bitdesk.exe --new`.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::*;

use crate::util::{trim_nul, wide};
use crate::produkt::{DESK, ZENTRALE};
use crate::APP_NAME;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const MENU_KEY: &str = r"Software\Classes\DesktopBackground\Shell\BitCubby";
const MENU_CMD_KEY: &str = r"Software\Classes\DesktopBackground\Shell\BitCubby\command";
pub const ARG_NEW: &str = "--new";

/// Pfad der laufenden EXE, immer in Anführungszeichen
/// (sonst Angriffsfläche "Unquoted Path" bei Leerzeichen im Pfad).
fn quoted_exe() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let s = exe.to_str()?;
    if s.contains('"') || s.chars().any(char::is_control) {
        return None;
    }
    Some(format!("\"{s}\""))
}

pub fn read_sz(key: &str, name: Option<&str>) -> Option<String> {
    let key = wide(key);
    let name = name.map(wide);
    let mut buf = vec![0u16; 2048];
    let mut size = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ref().map_or(null(), |n| n.as_ptr()),
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (rc == ERROR_SUCCESS).then(|| String::from_utf16_lossy(trim_nul(&buf)))
}

fn write_sz(key: &str, name: Option<&str>, value: &str) -> bool {
    let key = wide(key);
    let name = name.map(wide);
    let val = wide(value);
    unsafe {
        let mut hk: HKEY = null_mut();
        if RegCreateKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, null(), 0, KEY_SET_VALUE, null(), &mut hk, null_mut())
            != ERROR_SUCCESS
        {
            return false;
        }
        let rc = RegSetValueExW(
            hk,
            name.as_ref().map_or(null(), |n| n.as_ptr()),
            0,
            REG_SZ,
            val.as_ptr().cast(),
            (val.len() * 2) as u32,
        );
        RegCloseKey(hk);
        rc == ERROR_SUCCESS
    }
}

fn delete_value(key: &str, name: &str) -> bool {
    let key = wide(key);
    let name = wide(name);
    unsafe {
        let mut hk: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, KEY_SET_VALUE, &mut hk) != ERROR_SUCCESS {
            return true;
        }
        let rc = RegDeleteValueW(hk, name.as_ptr());
        RegCloseKey(hk);
        rc == ERROR_SUCCESS || rc == 2 // 2 = nicht vorhanden
    }
}

// ---------------------------------------------------------------- Autostart

pub fn is_enabled() -> bool {
    match (read_sz(RUN_KEY, Some(APP_NAME)), quoted_exe()) {
        (Some(v), Some(exe)) => v.eq_ignore_ascii_case(&exe),
        _ => false,
    }
}

pub fn set(enable: bool) -> bool {
    if enable {
        quoted_exe().is_some_and(|exe| write_sz(RUN_KEY, Some(APP_NAME), &exe))
    } else {
        delete_value(RUN_KEY, APP_NAME)
    }
}

/// Entfernt den Autostart-Eintrag der Testversion "Fach" (0.1.x).
pub fn remove_legacy() {
    delete_value(RUN_KEY, "Fach");
}

// ---------------------------------------------------------------- Desktop-Rechtsklickmenü

pub fn menu_enabled() -> bool {
    match (read_sz(MENU_CMD_KEY, None), quoted_exe()) {
        (Some(v), Some(exe)) => v.eq_ignore_ascii_case(&format!("{exe} {ARG_NEW}")),
        _ => false,
    }
}

pub fn set_menu(enable: bool) -> bool {
    if !enable {
        let key = wide(MENU_KEY);
        let rc = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
        return rc == ERROR_SUCCESS || rc == 2;
    }
    let Some(exe) = quoted_exe() else { return false };
    write_sz(MENU_KEY, Some("MUIVerb"), tr!("Neuer BitCubby-Bereich", "New BitCubby area"))
        && write_sz(MENU_KEY, Some("Icon"), &format!("{exe},0"))
        && write_sz(MENU_CMD_KEY, None, &format!("{exe} {ARG_NEW}"))
}

/// Wurde bitcubby.exe verschoben (z. B. neue Version in anderem Ordner entpackt),
/// zeigen Autostart und Menüeintrag noch auf den alten Pfad: beim Start korrigieren.
/// Ausgeschaltetes bleibt aus.
pub fn repair() {
    if ZENTRALE && read_sz(RUN_KEY, Some(APP_NAME)).is_some() && !is_enabled() {
        set(true);
    }
    if DESK && read_sz(MENU_CMD_KEY, None).is_some() && !menu_enabled() {
        set_menu(true);
    }
}

// ---------------------------------------------------------------- „Wer sperrt das?“ im Explorer

/// Shift + Rechtsklick auf Datei bzw. Ordner. Nur Registry-Einträge, kein Code im Explorer.
/// (Schlüssel, Menütext, Parameter)
const VERBS: [(&str, &str, &str); 2] = [
    (r"Software\Classes\*\shell\BitCubbyLocks", "", ARG_LOCKS),
    (r"Software\Classes\Directory\shell\BitCubbyLocks", "", ARG_LOCKS),
];

fn locks_text() -> &'static str {
    tr!("Wer sperrt das? (BitCubby)", "Who is locking this? (BitCubby)")
}
pub const ARG_LOCKS: &str = "--locks";

// ---------------------------------------------------------------- Übernahme vom alten Namen „Deskbit“

/// Einträge des Vorgängers „Deskbit“ (bis 0.8.0) entfernen und – falls sie an waren –
/// unter dem neuen Namen wieder einschalten. Ausgeschaltetes bleibt aus.
pub fn migrate_from_deskbit() {
    let tree = |k: &str| unsafe {
        let key = wide(k);
        RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr())
    };
    if read_sz(RUN_KEY, Some("Deskbit")).is_some() {
        delete_value(RUN_KEY, "Deskbit");
        set(true);
    }
    if read_sz(r"Software\Classes\DesktopBackground\Shell\Deskbit\command", None).is_some() {
        tree(r"Software\Classes\DesktopBackground\Shell\Deskbit");
        set_menu(true); // zeigt noch auf die Zentrale, BitDesk berichtigt es bei seinem Start
    }
    // „Wer sperrt das?“ und „Prüfsumme“: die neuen Einträge setzt der Start anhand der Einstellung
    tree(r"Software\Classes\*\shell\DeskbitLocks");
    tree(r"Software\Classes\Directory\shell\DeskbitLocks");
    tree(r"Software\Classes\*\shell\DeskbitHash");
}

fn verb_cmd(exe: &str, arg: &str) -> String {
    format!("{exe} {arg} \"%1\"")
}

pub fn locks_menu_enabled() -> bool {
    let Some(exe) = quoted_exe() else { return false };
    VERBS.iter().all(|(k, _, arg)| read_sz(&format!(r"{k}\command"), None).is_some_and(|v| v.eq_ignore_ascii_case(&verb_cmd(&exe, arg))))
}

pub fn set_locks_menu(enable: bool) -> bool {
    if !enable {
        return VERBS.iter().fold(true, |ok, (k, _, _)| {
            let key = wide(k);
            let rc = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
            ok && (rc == ERROR_SUCCESS || rc == 2)
        });
    }
    let Some(exe) = quoted_exe() else { return false };
    VERBS.iter().all(|(k, _, arg)| {
        write_sz(k, Some("MUIVerb"), locks_text())
            && write_sz(k, Some("Icon"), &format!("{exe},0"))
            // nur bei gedrückter Shift-Taste sichtbar
            && write_sz(k, Some("Extended"), "")
            && write_sz(&format!(r"{k}\command"), None, &verb_cmd(&exe, arg))
    })
}
