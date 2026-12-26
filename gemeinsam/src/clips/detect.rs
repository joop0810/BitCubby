//! Spiel erkennen: ein randloses Fenster im Vordergrund, das seinen Monitor ganz ausfüllt
//! (Vollbild oder randloses Vollbild) und nicht zu einem Browser, Videoplayer o. Ä. gehört.
//! Nur Abfragen – nichts wird in andere Programme geladen.

use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowTextW, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, GWL_STYLE,
    WS_CAPTION,
};

use crate::util::trim_nul;

#[derive(Clone, Debug, PartialEq)]
pub struct Game {
    pub hwnd: isize,
    pub pid: u32,
    pub monitor: isize,
    pub exe: String,
}

/// Programme, die zwar Vollbild können, aber keine Spiele sind
const NOT_GAMES: [&str; 35] = [
    "explorer.exe",
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "opera.exe",
    "opera_gx.exe",
    "brave.exe",
    "vivaldi.exe",
    "iexplore.exe",
    "vlc.exe",
    "mpv.exe",
    "mpc-hc64.exe",
    "mpc-be64.exe",
    "potplayermini64.exe",
    "wmplayer.exe",
    "video.ui.exe",
    "microsoft.media.player.exe",
    "powerpnt.exe",
    "applicationframehost.exe",
    "searchhost.exe",
    "startmenuexperiencehost.exe",
    "shellexperiencehost.exe",
    "lockapp.exe",
    "textinputhost.exe",
    "taskmgr.exe",
    "obs64.exe",
    "bitclips.exe",
    "bitcubby.exe",
    "bitdesk.exe",
    "bittools.exe",
    "bitsmooth.exe",
    "mstsc.exe",
    "msrdc.exe",
    "vmconnect.exe",
    "screenclippinghost.exe",
];

const SHELL_CLASSES: [&str; 5] = ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd", "Windows.UI.Core.CoreWindow"];

pub fn exe_name(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_lowercase()
}

pub fn excluded(exe: &str) -> bool {
    NOT_GAMES.contains(&exe_name(exe).as_str())
}

/// Deckt das Fenster den Monitor vollständig ab?
pub fn covers(win: &RECT, mon: &RECT) -> bool {
    win.left <= mon.left && win.top <= mon.top && win.right >= mon.right && win.bottom >= mon.bottom
}

fn exe_of(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// Randloses Fenster im Vordergrund, das seinen Monitor ganz ausfüllt: (Fenster, PID, Monitor, Klasse)
fn fullscreen_fg(own_pid: u32) -> Option<(HWND, u32, isize, String)> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() {
            return None;
        }
        let mut cls = [0u16; 128];
        let n = GetClassNameW(fg, &mut cls);
        let cls = String::from_utf16_lossy(trim_nul(&cls[..n.max(0) as usize]));
        if SHELL_CLASSES.contains(&cls.as_str()) {
            return None;
        }
        // randlos: keine Titelleiste (maximierte normale Fenster haben eine)
        let style = GetWindowLongW(fg, GWL_STYLE) as u32;
        if style & WS_CAPTION.0 == WS_CAPTION.0 {
            return None;
        }
        let mut r = RECT::default();
        GetWindowRect(fg, &mut r).ok()?;
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() || !covers(&r, &mi.rcMonitor) {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == 0 || pid == own_pid {
            return None;
        }
        Some((fg, pid, mon.0 as isize, cls))
    }
}

/// Läuft gerade irgendein Vollbild-Fenster im Vordergrund (auch ein nicht erkanntes)?
pub fn fullscreen_foreground(own_pid: u32) -> bool {
    fullscreen_fg(own_pid).is_some()
}

pub fn foreground_game(own_pid: u32) -> Option<Game> {
    let (fg, pid, monitor, cls) = fullscreen_fg(own_pid)?;
    // Manche Anti-Cheat-Systeme (z. B. Riot Vanguard) verweigern selbst das Lesen des
    // Programmpfads: dann nach Fensterklasse bzw. Fenstertitel benennen
    let exe = exe_of(pid).or_else(|| fallback_exe(fg, &cls))?;
    if excluded(&exe) {
        return None;
    }
    Some(Game { hwnd: fg.0 as isize, pid, monitor, exe })
}

fn fallback_exe(fg: HWND, cls: &str) -> Option<String> {
    if cls == "RiotWindowClass" {
        return Some("League of Legends.exe".into());
    }
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(fg, &mut buf) }.max(0) as usize;
    let title = super::names::clean(&String::from_utf16_lossy(&buf[..n.min(buf.len())]));
    (!title.is_empty()).then(|| format!("{title}.exe"))
}

pub fn window_exists(hwnd: isize) -> bool {
    unsafe { IsWindow(Some(HWND(hwnd as *mut _))).as_bool() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        let m = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert!(covers(&RECT { left: 0, top: 0, right: 1920, bottom: 1080 }, &m));
        assert!(covers(&RECT { left: -8, top: -8, right: 1928, bottom: 1088 }, &m));
        assert!(!covers(&RECT { left: 0, top: 0, right: 1920, bottom: 1040 }, &m));
        assert!(excluded(r"C:\Program Files\Google\Chrome\Application\chrome.exe"));
        assert!(excluded("C:\\X\\MSEDGE.EXE"));
        assert!(!excluded(r"D:\SteamLibrary\steamapps\common\Game\game.exe"));
    }
}
