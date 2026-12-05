//! Updates – nur auf Klick (oder wenn ausdrücklich eingeschaltet, einmal beim Start).
//!
//! Ablauf:
//! 1. `update.txt` der neuesten GitHub-Version laden (HTTPS, nur github.com und GitHubs
//!    Download-Server, keine automatischen Weiterleitungen, mindestens TLS 1.2).
//! 2. Die Datei ist mit dem privaten Schlüssel des Herausgebers signiert (ECDSA P-256).
//!    Der öffentliche Schlüssel steckt in dieser EXE. Stimmt die Signatur nicht → Abbruch.
//! 3. Nur eine NEUERE Version wird angeboten (kein Zurückstufen auf alte, angreifbare Stände).
//! 4. Die neue EXE wird geladen und muss Größe und SHA-256 aus der signierten Datei haben.
//! 5. Austausch: alte EXE → `….exe.old` (Sicherung), neue EXE an ihre Stelle, Neustart.
//!
//! Netzwerk (winhttp.dll) und Kryptografie (bcrypt.dll) kommen von Windows selbst,
//! geladen erst bei Bedarf und nur aus System32.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE, HWND};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

use crate::settings::{Act, P, C_DANGER, C_FG, C_MUTED, C_OK};
use crate::text::Weight;
use crate::tools::{fmt_size, T};
use crate::util::wide;
use crate::{bg, tool_state, with_app};

/// GitHub-Repository „Besitzer/Name“. `None` = Updates noch nicht eingerichtet.
const REPO: Option<&str> = Some("joop0810/BitCubby");
/// Öffentliche Schlüssel des Herausgebers (X ‖ Y, je 32 Byte). Ein Update muss mit einem davon
/// signiert sein:
/// 1. der Schlüssel des Herausgebers (nicht exportierbar, nur auf seinem PC; Notfall-Weg
///    `werkzeuge/release-signieren.ps1`),
/// 2. der Schlüssel für automatische Veröffentlichung (`AUTO_PUBKEY_HEX`, GitHub-Ablauf
///    `release.yml`, liegt verschlüsselt als Secret im Repository).
const PUBKEY_HEX: Option<&str> = Some("5b26a2b70ab8d5bc33407521938b2c7852cf50fa8556001328551f972c0a3e175cb96bd40fb59de669764fc2ef8287988add853b2d81dde5855b74ce60b3ed06");

/// Nur zu diesen Servern wird verbunden (GitHub und seine Download-Server).
const HOSTS: [&str; 3] = ["github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"];
const MAX_MANIFEST: u64 = 16 * 1024;
const MAX_EXE: u64 = 20 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

pub const ARG_AFTER_UPDATE: &str = "--after-update";

// ---------------------------------------------------------------- Zustand

#[derive(Clone)]
struct Info {
    version: String,
    notes: String,
    size: u64,
    sha256: [u8; 32],
}

#[derive(Default)]
enum St {
    #[default]
    Idle,
    Checking,
    Current,
    Available(Info),
    Downloading(Info),
    Error(String),
}

#[derive(Default)]
struct State {
    st: St,
}

tool_state!(State);

static BUSY: AtomicBool = AtomicBool::new(false);
static DL_DONE: AtomicU64 = AtomicU64::new(0);
static DL_TOTAL: AtomicU64 = AtomicU64::new(0);

pub fn busy() -> bool {
    BUSY.load(Ordering::Relaxed)
}

pub fn configured() -> bool {
    REPO.is_some() && pubkey().is_some()
}

const AUTO_PUBKEY_HEX: Option<&str> = Some("741b7bcc037e770a86a1411d6a5074bcdc55f00042c05890c20035844c990e97b25b304f531b68b5563554a23204f7c314f63e96b8a86ffb712d7e5756851938");

fn pubkey() -> Option<[u8; 64]> {
    let v = unhex(PUBKEY_HEX?)?;
    v.try_into().ok()
}

fn auto_pubkey() -> Option<[u8; 64]> {
    let v = unhex(AUTO_PUBKEY_HEX?)?;
    v.try_into().ok()
}

// ---------------------------------------------------------------- kleine Hilfen (testbar)

fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// „1.2.3“ → [1, 2, 3]; nur Ziffern, genau drei Teile.
pub fn parse_version(s: &str) -> Option<[u32; 3]> {
    let mut out = [0u32; 3];
    let mut parts = s.split('.');
    for o in out.iter_mut() {
        let p = parts.next()?;
        if p.is_empty() || p.len() > 4 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *o = p.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// Signierter Teil (bis einschließlich Zeilenende vor „sig=“) und Signatur.
pub fn split_signed(text: &[u8]) -> Option<(&[u8], [u8; 64])> {
    let pos = text.windows(5).position(|w| w == b"\nsig=")?;
    let msg = &text[..pos + 1];
    let rest = std::str::from_utf8(&text[pos + 5..]).ok()?;
    let sig = unhex(rest.lines().next()?)?;
    Some((msg, sig.try_into().ok()?))
}

/// Inhalt der (bereits geprüften) Update-Datei lesen.
pub fn parse_manifest(msg: &[u8]) -> Result<(String, u64, [u8; 32], String), &'static str> {
    let text = std::str::from_utf8(msg).map_err(|_| tr!("Update-Datei ist kein gültiger Text.", "Update file is not valid text."))?;
    let mut lines = text.split('\n');
    if lines.next() != Some("bitcubby-update 1") {
        return Err(tr!("Unbekanntes Format der Update-Datei.", "Unknown update file format."));
    }
    let (mut version, mut size, mut sha, mut notes) = (None, None, None, String::new());
    for l in lines {
        let Some((k, v)) = l.split_once('=') else { continue };
        match k {
            "version" => version = parse_version(v).map(|_| v.to_string()),
            "size" => size = v.parse::<u64>().ok().filter(|&n| n > 1024 && n <= MAX_EXE),
            "sha256" => sha = unhex(v).and_then(|b| <[u8; 32]>::try_from(b).ok()),
            "notes" => {
                notes = v.replace("\\n", "\n").chars().filter(|c| *c == '\n' || !c.is_control()).take(2000).collect();
            }
            _ => {} // unbekannte Felder ignorieren
        }
    }
    match (version, size, sha) {
        (Some(v), Some(s), Some(h)) => Ok((v, s, h, notes)),
        _ => Err(tr!("Update-Datei unvollständig.", "Update file incomplete.")),
    }
}

/// „https://host/pfad“ → (host, pfad). Nur HTTPS, nur erlaubte Server, kein Port, keine Anmeldedaten.
pub fn split_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let host = host.to_ascii_lowercase();
    if !HOSTS.contains(&host.as_str()) || path.chars().any(|c| c.is_control() || c == ' ') {
        return None;
    }
    Some((host, path.to_string()))
}

// ---------------------------------------------------------------- Windows: Bibliotheken aus System32

struct Lib(HMODULE);

impl Lib {
    fn load(name: &str) -> Option<Lib> {
        let h = unsafe { LoadLibraryExW(wide(name).as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        (!h.is_null()).then_some(Lib(h))
    }
    /// Funktionszeiger; der Typ steht beim Aufrufer.
    unsafe fn f<F: Copy>(&self, name: &str) -> Option<F> {
        debug_assert_eq!(size_of::<F>(), size_of::<usize>());
        let c = std::ffi::CString::new(name).ok()?;
        let p = GetProcAddress(self.0, c.as_ptr().cast())?;
        Some(std::mem::transmute_copy::<unsafe extern "system" fn() -> isize, F>(&p))
    }
}

impl Drop for Lib {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

// ---------------------------------------------------------------- Kryptografie (bcrypt.dll)

type Handle = *mut c_void;

fn sha256(data: &[u8]) -> Option<[u8; 32]> {
    let lib = Lib::load("bcrypt.dll")?;
    unsafe {
        let open: unsafe extern "system" fn(*mut Handle, *const u16, *const u16, u32) -> i32 = lib.f("BCryptOpenAlgorithmProvider")?;
        let hash: unsafe extern "system" fn(Handle, *const u8, u32, *const u8, u32, *mut u8, u32) -> i32 = lib.f("BCryptHash")?;
        let close: unsafe extern "system" fn(Handle, u32) -> i32 = lib.f("BCryptCloseAlgorithmProvider")?;
        let mut alg: Handle = null_mut();
        if open(&mut alg, wide("SHA256").as_ptr(), null(), 0) != 0 {
            return None;
        }
        let mut out = [0u8; 32];
        let ok = u32::try_from(data.len()).is_ok_and(|n| hash(alg, null(), 0, data.as_ptr(), n, out.as_mut_ptr(), 32) == 0);
        close(alg, 0);
        ok.then_some(out)
    }
}

/// ECDSA-P256-Signatur (r ‖ s) über SHA-256(msg) prüfen.
fn verify(msg: &[u8], sig: &[u8; 64], key: &[u8; 64]) -> bool {
    let Some(digest) = sha256(msg) else { return false };
    let Some(lib) = Lib::load("bcrypt.dll") else { return false };
    unsafe {
        let Some(open) = lib.f::<unsafe extern "system" fn(*mut Handle, *const u16, *const u16, u32) -> i32>("BCryptOpenAlgorithmProvider") else { return false };
        let Some(import) = lib.f::<unsafe extern "system" fn(Handle, Handle, *const u16, *mut Handle, *const u8, u32, u32) -> i32>("BCryptImportKeyPair") else { return false };
        let Some(check) = lib.f::<unsafe extern "system" fn(Handle, *const c_void, *const u8, u32, *const u8, u32, u32) -> i32>("BCryptVerifySignature") else { return false };
        let Some(destroy) = lib.f::<unsafe extern "system" fn(Handle) -> i32>("BCryptDestroyKey") else { return false };
        let Some(close) = lib.f::<unsafe extern "system" fn(Handle, u32) -> i32>("BCryptCloseAlgorithmProvider") else { return false };
        let mut alg: Handle = null_mut();
        if open(&mut alg, wide("ECDSA_P256").as_ptr(), null(), 0) != 0 {
            return false;
        }
        // BCRYPT_ECCKEY_BLOB: Magic „ECS1“, Schlüssellänge 32, dann X und Y
        let mut blob = Vec::with_capacity(72);
        blob.extend_from_slice(&0x3153_4345u32.to_le_bytes());
        blob.extend_from_slice(&32u32.to_le_bytes());
        blob.extend_from_slice(key);
        let mut k: Handle = null_mut();
        let mut ok = false;
        if import(alg, null_mut(), wide("ECCPUBLICBLOB").as_ptr(), &mut k, blob.as_ptr(), blob.len() as u32, 0) == 0 {
            ok = check(k, null(), digest.as_ptr(), 32, sig.as_ptr(), 64, 0) == 0;
            destroy(k);
        }
        close(alg, 0);
        ok
    }
}

// ---------------------------------------------------------------- HTTPS (winhttp.dll)

/// Datei von GitHub laden. Weiterleitungen werden selbst verfolgt und jede geprüft.
fn fetch(url: &str, limit: u64, progress: &dyn Fn(u64, u64)) -> Result<Vec<u8>, String> {
    let lib = Lib::load("winhttp.dll").ok_or(tr!("Windows-Netzwerkdienst nicht verfügbar.", "Windows network service not available."))?;
    type H = *mut c_void;
    unsafe {
        let open: unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, u32) -> H = lib.f("WinHttpOpen").ok_or("WinHTTP")?;
        let connect: unsafe extern "system" fn(H, *const u16, u16, u32) -> H = lib.f("WinHttpConnect").ok_or("WinHTTP")?;
        let request: unsafe extern "system" fn(H, *const u16, *const u16, *const u16, *const u16, *const *const u16, u32) -> H =
            lib.f("WinHttpOpenRequest").ok_or("WinHTTP")?;
        let set_opt: unsafe extern "system" fn(H, u32, *const c_void, u32) -> i32 = lib.f("WinHttpSetOption").ok_or("WinHTTP")?;
        let timeouts: unsafe extern "system" fn(H, i32, i32, i32, i32) -> i32 = lib.f("WinHttpSetTimeouts").ok_or("WinHTTP")?;
        let send: unsafe extern "system" fn(H, *const u16, u32, *const c_void, u32, u32, usize) -> i32 = lib.f("WinHttpSendRequest").ok_or("WinHTTP")?;
        let receive: unsafe extern "system" fn(H, *mut c_void) -> i32 = lib.f("WinHttpReceiveResponse").ok_or("WinHTTP")?;
        let query: unsafe extern "system" fn(H, u32, *const u16, *mut c_void, *mut u32, *mut u32) -> i32 = lib.f("WinHttpQueryHeaders").ok_or("WinHTTP")?;
        let read: unsafe extern "system" fn(H, *mut c_void, u32, *mut u32) -> i32 = lib.f("WinHttpReadData").ok_or("WinHTTP")?;
        let close: unsafe extern "system" fn(H) -> i32 = lib.f("WinHttpCloseHandle").ok_or("WinHTTP")?;

        let agent = wide(&format!("BitCubby/{}", crate::VERSION));
        // 4 = automatischer Proxy (Windows 8.1+), sonst 0 = Standard-Proxy
        let mut session = open(agent.as_ptr(), 4, null(), null(), 0);
        if session.is_null() {
            session = open(agent.as_ptr(), 0, null(), null(), 0);
        }
        if session.is_null() {
            return Err(tr!("Keine Internetverbindung möglich.", "No internet connection possible.").into());
        }
        let _s = Guard(session, close);
        // Nur TLS 1.2 / 1.3
        let tls: u32 = 0x800 | 0x2000;
        if set_opt(session, 84, &tls as *const u32 as *const c_void, 4) == 0 {
            let tls12: u32 = 0x800;
            set_opt(session, 84, &tls12 as *const u32 as *const c_void, 4);
        }
        timeouts(session, 15_000, 15_000, 15_000, 30_000);

        let mut url = url.to_string();
        for _ in 0..=MAX_REDIRECTS {
            let (host, path) = split_url(&url).ok_or_else(|| trf!("Unerwartete Adresse – abgebrochen ({}).", "Unexpected address – cancelled ({}).", url.chars().take(60).collect::<String>()))?;
            let conn = connect(session, wide(&host).as_ptr(), 443, 0);
            if conn.is_null() {
                return Err(trf!("{host} nicht erreichbar.", "{host} not reachable."));
            }
            let _c = Guard(conn, close);
            // WINHTTP_FLAG_SECURE: Zertifikat wird von Windows geprüft (keine Ausnahmen gesetzt)
            let req = request(conn, wide("GET").as_ptr(), wide(&path).as_ptr(), null(), null(), null(), 0x0080_0000);
            if req.is_null() {
                return Err(tr!("Anfrage fehlgeschlagen.", "Request failed.").into());
            }
            let _r = Guard(req, close);
            let never: u32 = 0; // WINHTTP_OPTION_REDIRECT_POLICY: nie automatisch weiterleiten
            set_opt(req, 88, &never as *const u32 as *const c_void, 4);
            let no_cookies: u32 = 1; // WINHTTP_OPTION_DISABLE_FEATURE: keine Cookies
            set_opt(req, 63, &no_cookies as *const u32 as *const c_void, 4);
            if send(req, null(), 0, null(), 0, 0, 0) == 0 || receive(req, null_mut()) == 0 {
                return Err(tr!("Verbindung zu GitHub fehlgeschlagen (Internet oder Firewall?).", "Connection to GitHub failed (internet or firewall?).").into());
            }
            let mut status = 0u32;
            let mut len = 4u32;
            // WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER
            query(req, 19 | 0x2000_0000, null(), &mut status as *mut u32 as *mut c_void, &mut len, null_mut());
            match status {
                200 => {}
                301 | 302 | 303 | 307 | 308 => {
                    let mut buf = vec![0u16; 4096];
                    let mut blen = (buf.len() * 2) as u32;
                    if query(req, 33, null(), buf.as_mut_ptr() as *mut c_void, &mut blen, null_mut()) == 0 {
                        return Err(tr!("Weiterleitung ohne Ziel.", "Redirect without target.").into());
                    }
                    let loc = String::from_utf16_lossy(&buf[..(blen as usize / 2).min(buf.len())]);
                    url = if loc.starts_with('/') { format!("https://{host}{loc}") } else { loc };
                    continue;
                }
                404 => return Err(tr!("Auf GitHub wurde keine Update-Datei gefunden.", "No update file found on GitHub.").into()),
                s => return Err(trf!("GitHub antwortet mit Fehler {s}.", "GitHub responded with error {s}.")),
            }
            // Inhalt lesen, mit Obergrenze
            let mut total = 0u64;
            let mut clen = [0u16; 32];
            let mut cl = (clen.len() * 2) as u32;
            if query(req, 5, null(), clen.as_mut_ptr() as *mut c_void, &mut cl, null_mut()) != 0 {
                total = String::from_utf16_lossy(&clen[..cl as usize / 2]).trim().parse().unwrap_or(0);
            }
            if total > limit {
                return Err(tr!("Datei ist unerwartet groß – abgebrochen.", "File is unexpectedly large – cancelled.").into());
            }
            let mut out: Vec<u8> = Vec::with_capacity(total as usize);
            let mut chunk = vec![0u8; 64 * 1024];
            loop {
                let mut n = 0u32;
                if read(req, chunk.as_mut_ptr() as *mut c_void, chunk.len() as u32, &mut n) == 0 {
                    return Err(tr!("Download abgebrochen.", "Download cancelled.").into());
                }
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&chunk[..n as usize]);
                if out.len() as u64 > limit {
                    return Err(tr!("Datei ist unerwartet groß – abgebrochen.", "File is unexpectedly large – cancelled.").into());
                }
                progress(out.len() as u64, total);
            }
            return Ok(out);
        }
        Err(tr!("Zu viele Weiterleitungen.", "Too many redirects.").into())
    }
}

struct Guard(*mut c_void, unsafe extern "system" fn(*mut c_void) -> i32);

impl Drop for Guard {
    fn drop(&mut self) {
        unsafe { (self.1)(self.0) };
    }
}

// ---------------------------------------------------------------- Prüfen

fn check_now() -> Result<Option<Info>, String> {
    let (Some(repo), Some(key)) = (REPO, pubkey()) else {
        return Err(tr!("Updates sind in dieser Version noch nicht eingerichtet.", "Updates are not set up in this version.").into());
    };
    let raw = fetch(&format!("https://github.com/{repo}/releases/latest/download/update.txt"), MAX_MANIFEST, &|_, _| {})?;
    let (msg, sig) = split_signed(&raw).ok_or(tr!("Update-Datei ohne gültige Signatur – ignoriert.", "Update file without a valid signature – ignored."))?;
    if !verify(msg, &sig, &key) && !auto_pubkey().is_some_and(|k| verify(msg, &sig, &k)) {
        return Err(tr!("Signatur der Update-Datei stimmt NICHT – Update abgelehnt.", "Update file signature does NOT match – update rejected.").into());
    }
    let (version, size, sha256, notes) = parse_manifest(msg)?;
    let (Some(new), Some(cur)) = (parse_version(&version), parse_version(crate::VERSION)) else {
        return Err(tr!("Unbekannte Versionsnummer.", "Unknown version number.").into());
    };
    Ok((new > cur).then_some(Info { version, notes, size, sha256 }))
}

/// Nach Updates suchen (im Hintergrund). `quiet`: nur melden, wenn es eins gibt.
pub fn check(quiet: bool) {
    if busy() {
        return;
    }
    BUSY.store(true, Ordering::Relaxed);
    with(|s| s.st = St::Checking);
    crate::settings::invalidate();
    bg::run(move || {
        let r = check_now();
        Box::new(move || {
            BUSY.store(false, Ordering::Relaxed);
            let new_version = match &r {
                Ok(Some(i)) => Some(i.version.clone()),
                _ => None,
            };
            with(|s| {
                s.st = match r {
                    Ok(Some(i)) => St::Available(i),
                    Ok(None) => St::Current,
                    Err(_) if quiet => St::Idle, // beim Start still bleiben
                    Err(e) => St::Error(e),
                }
            });
            if let (true, Some(v)) = (quiet, new_version) {
                crate::toast::show(&trf!("BitCubby {v} ist verfügbar – Einstellungen → Über", "BitCubby {v} is available – Settings → About"));
            }
        })
    });
}

/// Einmal beim Start, falls eingeschaltet – mit etwas Abstand, damit der Start schnell bleibt.
pub fn startup() {
    if !with_app(|a| a.settings.behavior.update_check).unwrap_or(false) || !configured() {
        return;
    }
    bg::run(|| {
        std::thread::sleep(std::time::Duration::from_secs(45));
        Box::new(|| check(true))
    });
}

// ---------------------------------------------------------------- Installieren

fn install(info: Info) {
    if busy() {
        return;
    }
    BUSY.store(true, Ordering::Relaxed);
    DL_DONE.store(0, Ordering::Relaxed);
    DL_TOTAL.store(info.size, Ordering::Relaxed);
    with(|s| s.st = St::Downloading(info.clone()));
    crate::settings::invalidate();
    bg::run(move || {
        let r = download_and_replace(&info);
        Box::new(move || {
            BUSY.store(false, Ordering::Relaxed);
            match r {
                Ok(exe) => restart(&exe),
                Err(e) => {
                    with(|s| s.st = St::Error(e));
                }
            }
        })
    });
}

fn download_and_replace(info: &Info) -> Result<PathBuf, String> {
    let repo = REPO.ok_or(tr!("Updates nicht eingerichtet.", "Updates not set up."))?;
    let exe = std::env::current_exe().map_err(|_| tr!("Eigener Pfad unbekannt.", "Own path unknown."))?;
    let dir = exe.parent().ok_or(tr!("Eigener Ordner unbekannt.", "Own folder unknown."))?.to_path_buf();
    if !crate::config::folder_allowed(&dir.to_string_lossy()) {
        return Err(tr!("BitCubby liegt nicht auf einem lokalen Laufwerk – bitte von Hand aktualisieren.", "BitCubby is not on a local drive – please update manually.").into());
    }
    let url = format!("https://github.com/{repo}/releases/download/v{}/bitcubby.exe", info.version);
    let data = fetch(&url, MAX_EXE, &|d, _| DL_DONE.store(d, Ordering::Relaxed))?;
    // Genau die Datei aus der signierten Beschreibung?
    if data.len() as u64 != info.size || sha256(&data) != Some(info.sha256) || !data.starts_with(b"MZ") {
        return Err(tr!("Die geladene Datei passt nicht zur signierten Beschreibung – NICHT installiert.", "The downloaded file doesn't match the signed description – NOT installed.").into());
    }
    replace_exe(&exe, &dir, &data)?;
    Ok(exe)
}

fn replace_exe(exe: &Path, dir: &Path, data: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let name = exe.file_name().ok_or(tr!("Dateiname unbekannt.", "File name unknown."))?.to_string_lossy().into_owned();
    let new = dir.join(format!("{name}.new"));
    let old = dir.join(format!("{name}.old"));
    let _ = std::fs::remove_file(&new); // eigener Zwischenstand von einem abgebrochenen Versuch
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&new)
        .map_err(|_| tr!("Der BitCubby-Ordner ist nicht beschreibbar (z. B. unter „Programme“) – bitte von Hand aktualisieren.", "The BitCubby folder is not writable (e.g. under “Program Files”) – please update manually.").to_string())?;
    f.write_all(data).and_then(|_| f.sync_all()).map_err(|e| trf!("Schreiben fehlgeschlagen ({e}).", "Writing failed ({e})."))?;
    drop(f);
    // Noch einmal von der Platte prüfen, was wirklich dort liegt
    let back = std::fs::read(&new).map_err(|_| tr!("Neue Datei nicht lesbar.", "New file not readable."))?;
    if back != data {
        let _ = std::fs::remove_file(&new);
        return Err(tr!("Neue Datei wurde beim Speichern verändert (Virenscanner?).", "New file was changed while saving (virus scanner?).").into());
    }
    let _ = std::fs::remove_file(&old);
    // Laufende EXE kann man umbenennen, aber nicht überschreiben
    std::fs::rename(exe, &old).map_err(|e| {
        let _ = std::fs::remove_file(&new);
        trf!("Alte Version ließ sich nicht sichern ({e}).", "Could not back up the old version ({e}).")
    })?;
    if let Err(e) = std::fs::rename(&new, exe) {
        let _ = std::fs::rename(&old, exe); // zurück
        let _ = std::fs::remove_file(&new);
        return Err(trf!("Neue Version ließ sich nicht einsetzen ({e}). Alte Version bleibt.", "Could not install the new version ({e}). The old version stays."));
    }
    Ok(())
}

/// Neue Version starten; sie wartet, bis diese Instanz beendet ist.
fn restart(exe: &Path) {
    let pid = std::process::id().to_string();
    match std::process::Command::new(exe).arg(ARG_AFTER_UPDATE).arg(&pid).spawn() {
        Ok(_) => crate::quit_for_update(),
        Err(_) => {
            with(|s| s.st = St::Error(tr!("Update installiert – bitte BitCubby neu starten.", "Update installed – please restart BitCubby.").into()));
        }
    }
}

/// In der neuen Instanz: auf das Ende der alten warten (höchstens 15 s).
pub fn wait_for_old() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some(ARG_AFTER_UPDATE) {
        return;
    }
    let Some(pid) = args.next().and_then(|p| p.parse::<u32>().ok()) else { return };
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !h.is_null() {
            WaitForSingleObject(h, 15_000);
            CloseHandle(h);
        }
    }
}

// ---------------------------------------------------------------- Seite „Über“

pub fn act(_hwnd: HWND, t: T) {
    match t {
        T::UpdCheck => check(false),
        T::UpdInstall => {
            if let Some(i) = with(|s| match &s.st {
                St::Available(i) => Some(i.clone()),
                _ => None,
            })
            .flatten()
            {
                install(i);
            }
        }
        T::UpdAuto => {
            with_app(|a| {
                let mut b = a.settings.behavior;
                b.update_check = !b.update_check;
                a.set_behavior(b);
            });
        }
        _ => {}
    }
    crate::settings::invalidate();
}

/// Karte „Updates“. Liefert die Höhe.
pub fn card(p: &mut P, x: f32, y: f32, w: f32) -> f32 {
    let auto = with_app(|a| a.settings.behavior.update_check).unwrap_or(false);
    let ok = configured();
    let h = 124.0;
    p.card(x, y, w, h);
    ST.with(|c| {
        let Ok(s) = c.try_borrow() else { return };
        let (line, col): (String, _) = match &s.st {
            St::Idle if !ok => (tr!("In dieser Version noch nicht eingerichtet.", "Not set up in this version.").into(), C_MUTED),
            St::Idle => (tr!("Nur auf Klick – eine HTTPS-Anfrage an GitHub, nur signierte Updates.", "Only on click – one HTTPS request to GitHub, signed updates only.").into(), C_MUTED),
            St::Checking => (tr!("Suche …", "Checking …").into(), C_MUTED),
            St::Current => (trf!("BitCubby {} ist aktuell.", "BitCubby {} is up to date.", crate::VERSION), C_OK),
            St::Available(i) => (trf!("Version {} ist verfügbar ({}).", "Version {} is available ({}).", i.version, fmt_size(i.size)), C_FG),
            St::Downloading(i) => {
                let d = DL_DONE.load(Ordering::Relaxed);
                (trf!("Lade Version {} … {} von {}", "Downloading version {} … {} of {}", i.version, fmt_size(d), fmt_size(i.size)), C_MUTED)
            }
            St::Error(e) => (e.clone(), C_DANGER),
        };
        p.text_c("Updates", x + 18.0, y + 22.0, 13.5, Weight::Normal, C_FG, w - 240.0);
        p.text_c(&line, x + 18.0, y + 42.0, 11.5, Weight::Normal, col, w - 240.0);
        let (label, kind, a) = match &s.st {
            St::Available(_) => (tr!("Jetzt installieren", "Install now"), 1, Act::Tool(T::UpdInstall)),
            _ => (tr!("Nach Updates suchen", "Check for updates"), 0, Act::Tool(T::UpdCheck)),
        };
        if ok && !matches!(s.st, St::Checking | St::Downloading(_)) {
            let bw = p.text_w(label, 12.5, Weight::Semi) + 28.0;
            p.button(x + w - 18.0 - bw, y + 15.0, label, kind, a);
        }
        if let St::Available(i) = &s.st {
            if !i.notes.is_empty() {
                p.para(&i.notes, x + 18.0, y + 58.0, 11.5, C_MUTED, w - 36.0, 1);
            }
        }
    });
    p.line(x + 16.0, y + 62.0, w - 32.0);
    p.text_c(tr!("Beim Start automatisch nachsehen", "Check automatically at startup"), x + 18.0, y + 84.0, 13.0, Weight::Normal, if ok { C_FG } else { C_MUTED }, w - 100.0);
    p.text_c(tr!("Einmal pro Start, ohne etwas zu installieren", "Once per start, without installing anything"), x + 18.0, y + 102.0, 11.0, Weight::Normal, C_MUTED, w - 100.0);
    p.toggle(x + w - 56.0, y + 93.0, auto, ok, Act::Tool(T::UpdAuto));
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_openssl_signature() {
        // von werkzeuge/sign_update.py (OpenSSL) erzeugt – so signiert der GitHub-Ablauf
        let key: [u8; 64] = unhex("7a1080163ba6c08bdb083a0a2602857bca6b28210a9816bc85bed859e83283e3d4c3fdd7b5345200119978f971ad2626ea2b8e9e26a61ada1be724097371ed85").unwrap().try_into().unwrap();
        let raw: &[u8] = &[98, 105, 116, 99, 117, 98, 98, 121, 45, 117, 112, 100, 97, 116, 101, 32, 49, 10, 118, 101, 114, 115, 105, 111, 110, 61, 48, 46, 49, 55, 46, 52, 10, 115, 105, 122, 101, 61, 49, 53, 54, 57, 50, 56, 48, 10, 115, 104, 97, 50, 53, 54, 61, 101, 49, 100, 50, 48, 99, 100, 97, 48, 50, 54, 102, 49, 98, 54, 51, 97, 97, 99, 99, 101, 54, 102, 98, 56, 102, 49, 54, 50, 102, 52, 55, 101, 57, 100, 48, 100, 56, 98, 50, 48, 99, 51, 99, 100, 57, 54, 56, 49, 57, 98, 56, 97, 55, 50, 52, 57, 102, 50, 51, 48, 57, 99, 55, 10, 110, 111, 116, 101, 115, 61, 84, 101, 115, 116, 32, 110, 111, 116, 101, 115, 32, 195, 164, 195, 182, 10, 115, 105, 103, 61, 49, 51, 56, 56, 54, 102, 98, 100, 102, 55, 54, 101, 50, 57, 97, 57, 101, 49, 100, 97, 102, 98, 48, 52, 99, 56, 97, 101, 99, 54, 102, 50, 56, 54, 48, 50, 56, 49, 52, 52, 100, 55, 54, 99, 54, 54, 51, 49, 54, 54, 51, 49, 57, 52, 48, 56, 97, 56, 56, 98, 57, 57, 98, 52, 54, 97, 51, 99, 51, 53, 50, 52, 98, 52, 57, 100, 100, 55, 49, 53, 101, 97, 53, 54, 50, 49, 51, 49, 55, 51, 98, 56, 48, 102, 53, 100, 53, 102, 54, 97, 100, 54, 102, 102, 52, 101, 54, 48, 52, 98, 97, 51, 53, 51, 55, 50, 51, 48, 98, 56, 50, 50, 50, 99, 52, 56, 56, 54, 10];
        let (msg, sig) = split_signed(raw).unwrap();
        assert!(verify(msg, &sig, &key));
        let mut bad = msg.to_vec();
        bad[20] ^= 1;
        assert!(!verify(&bad, &sig, &key));
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("0.7.3"), Some([0, 7, 3]));
        assert!(parse_version("1.2").is_none());
        assert!(parse_version("1.2.3.4").is_none());
        assert!(parse_version("1.x.3").is_none());
        assert!(parse_version("1.2.-3").is_none());
        assert!(parse_version("0.8.0").unwrap() > parse_version("0.7.10").unwrap());
    }

    #[test]
    fn urls() {
        assert!(split_url("https://github.com/a/b").is_some());
        assert!(split_url("http://github.com/a/b").is_none());
        assert!(split_url("https://evil.com/a").is_none());
        assert!(split_url("https://github.com.evil.com/a").is_none());
        assert!(split_url("https://github.com:8443/a").is_none());
        assert!(split_url("https://user@github.com/a").is_none());
    }

    #[test]
    fn manifest() {
        let t = b"bitcubby-update 1\nversion=0.8.0\nsize=900000\nsha256=00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff\nnotes=Neu:\\nTon\nsig=".to_vec();
        let mut t = t;
        t.extend_from_slice(&[b'a'; 128]);
        t.push(b'\n');
        let (msg, sig) = split_signed(&t).unwrap();
        assert_eq!(sig, [0xaa; 64]);
        assert!(msg.ends_with(b"\\nTon\n"));
        let (v, s, _, n) = parse_manifest(msg).unwrap();
        assert_eq!((v.as_str(), s, n.as_str()), ("0.8.0", 900000, "Neu:\nTon"));
        assert!(parse_manifest(b"bitcubby-update 2\n").is_err());
    }
}
