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
//! Dieselbe Datei nennt auch die Module, die zu dieser Version gehören, mit Größe und SHA-256
//! (`modul.rs`). Ein Schlüssel und eine Prüfung gelten damit für alle Programme.
//!
//! Neue Versionen erscheinen zuerst als Testversion (Release mit dem festen Namen `test`). Nur wer
//! „Testversionen“ einschaltet, bekommt sie angeboten; freigegeben wird später dieselbe Datei.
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
pub const MAX_MANIFEST: u64 = 16 * 1024;
pub const MAX_EXE: u64 = 20 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

pub const ARG_AFTER_UPDATE: &str = "--after-update";

// ---------------------------------------------------------------- Zustand

/// Inhalt einer Update-Datei, deren Signatur stimmt
#[derive(Clone)]
pub struct Katalog {
    version: String,
    notes: String,
    size: u64,
    sha256: [u8; 32],
    module: Vec<Eintrag>,
    /// die Datei selbst, samt Signatur
    pub roh: Vec<u8>,
}

/// Ein Modul in der Update-Datei
#[derive(Clone, Debug, PartialEq)]
pub struct Eintrag {
    pub id: String,
    pub version: String,
    pub size: u64,
    sha256: [u8; 32],
}

impl Eintrag {
    /// Ist das genau die beschriebene Datei?
    pub fn passt(&self, data: &[u8]) -> bool {
        data.len() as u64 == self.size && data.starts_with(b"MZ") && sha256(data) == Some(self.sha256)
    }
}

impl Katalog {
    pub fn modul(&self, id: &str) -> Option<Eintrag> {
        self.module.iter().find(|e| e.id == id).cloned()
    }
}

/// Was angeboten wird
#[derive(Clone)]
enum Neu {
    /// eine neue Zentrale; die passenden Module holt sie sich nach dem Neustart
    Zentrale(Katalog),
    /// neue Module zu dieser Zentrale
    Module(Vec<usize>),
}

#[derive(Default)]
enum St {
    #[default]
    Idle,
    Checking,
    Current,
    Available(Neu),
    Downloading(Katalog),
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

/// Ist `a` eine höhere Version als `b`?
pub fn neuer(a: &str, b: &str) -> bool {
    matches!((parse_version(a), parse_version(b)), (Some(a), Some(b)) if a > b)
}

/// „clips 0.19.0 1234567 <sha256>“
fn parse_modul(v: &str) -> Option<Eintrag> {
    let mut t = v.split(' ');
    let (id, version, size, sha) = (t.next()?, t.next()?, t.next()?, t.next()?);
    if t.next().is_some() || id.is_empty() || id.len() > 20 || !id.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    parse_version(version)?;
    Some(Eintrag {
        id: id.into(),
        version: version.into(),
        size: size.parse().ok().filter(|&n| n > 1024 && n <= MAX_EXE)?,
        sha256: unhex(sha)?.try_into().ok()?,
    })
}

/// Inhalt der (bereits geprüften) Update-Datei lesen.
fn parse_manifest(msg: &[u8]) -> Result<Katalog, &'static str> {
    let text = std::str::from_utf8(msg).map_err(|_| tr!("Update-Datei ist kein gültiger Text.", "Update file is not valid text."))?;
    let mut lines = text.split('\n');
    if lines.next() != Some("bitcubby-update 1") {
        return Err(tr!("Unbekanntes Format der Update-Datei.", "Unknown update file format."));
    }
    let (mut version, mut size, mut sha, mut notes) = (None, None, None, String::new());
    let mut module: Vec<Eintrag> = Vec::new();
    for l in lines {
        let Some((k, v)) = l.split_once('=') else { continue };
        match k {
            "version" => version = parse_version(v).map(|_| v.to_string()),
            "size" => size = v.parse::<u64>().ok().filter(|&n| n > 1024 && n <= MAX_EXE),
            "sha256" => sha = unhex(v).and_then(|b| <[u8; 32]>::try_from(b).ok()),
            "notes" => {
                notes = v.replace("\\n", "\n").chars().filter(|c| *c == '\n' || !c.is_control()).take(2000).collect();
            }
            // Versionen vor den Modulen überlesen diese Zeilen
            "modul" => {
                if let Some(e) = parse_modul(v).filter(|e| !module.iter().any(|m| m.id == e.id)) {
                    module.push(e);
                }
            }
            _ => {} // unbekannte Felder ignorieren
        }
    }
    match (version, size, sha) {
        (Some(version), Some(size), Some(sha256)) => Ok(Katalog { version, size, sha256, notes, module, roh: Vec::new() }),
        _ => Err(tr!("Update-Datei unvollständig.", "Update file incomplete.")),
    }
}

/// Update-Datei: erst die Signatur prüfen, dann lesen.
pub fn lesen(raw: &[u8]) -> Result<Katalog, String> {
    let key = pubkey().ok_or(tr!("Updates sind in dieser Version noch nicht eingerichtet.", "Updates are not set up in this version."))?;
    let (msg, sig) = split_signed(raw).ok_or(tr!("Update-Datei ohne gültige Signatur – ignoriert.", "Update file without a valid signature – ignored."))?;
    if !verify(msg, &sig, &key) && !auto_pubkey().is_some_and(|k| verify(msg, &sig, &k)) {
        return Err(tr!("Signatur der Update-Datei stimmt NICHT – abgelehnt.", "Update file signature does NOT match – rejected.").into());
    }
    let mut k = parse_manifest(msg)?;
    k.roh = raw.to_vec();
    Ok(k)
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
pub fn laden(url: &str, limit: u64, progress: &dyn Fn(u64, u64)) -> Result<Vec<u8>, String> {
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

fn katalog(release: &str) -> Result<Katalog, String> {
    let repo = REPO.ok_or(tr!("Updates nicht eingerichtet.", "Updates not set up."))?;
    lesen(&laden(&format!("https://github.com/{repo}/releases/{release}/update.txt"), MAX_MANIFEST, &|_, _| {})?)
}

/// Der Katalog, der zu genau dieser Version gehört. Er nennt die Module, die zu ihr passen.
pub fn eigener_katalog() -> Result<Katalog, String> {
    let k = katalog(&format!("download/v{}", crate::VERSION))?;
    if k.version != crate::VERSION {
        return Err(tr!("Unbekannte Versionsnummer.", "Unknown version number.").into());
    }
    Ok(k)
}

/// `test`: auch Versionen, die noch erprobt werden
fn check_now(test: bool) -> Result<Option<Katalog>, String> {
    let fest = katalog("latest/download");
    let probe = if test { katalog("download/test").ok() } else { None };
    let k = match (fest, probe) {
        (Ok(a), Some(b)) => if neuer(&b.version, &a.version) { b } else { a },
        (Err(_), Some(b)) => b,
        (r, None) => r?,
    };
    Ok(neuer(&k.version, crate::VERSION).then_some(k))
}

/// Nach Updates suchen (im Hintergrund). `quiet`: nur melden, wenn es eins gibt.
pub fn check(quiet: bool) {
    if busy() {
        return;
    }
    BUSY.store(true, Ordering::Relaxed);
    with(|s| s.st = St::Checking);
    crate::settings::invalidate();
    let test = with_app(|a| a.settings.behavior.update_test).unwrap_or(false);
    bg::run(move || {
        // Erst die Zentrale. Ist sie aktuell, die Module.
        let r = check_now(test).map(|k| match k {
            Some(k) => (Some(k), None),
            None => (None, eigener_katalog().ok()),
        });
        Box::new(move || {
            BUSY.store(false, Ordering::Relaxed);
            let r = r.map(|(z, kat)| match (z, kat.map(|k| crate::modul::veraltet(&k))) {
                (Some(k), _) => Some(Neu::Zentrale(k)),
                (None, Some(v)) if !v.is_empty() => Some(Neu::Module(v)),
                _ => None,
            });
            let new_version = match &r {
                Ok(Some(Neu::Zentrale(k))) => Some(trf!("BitCubby {} ist verfügbar – Einstellungen → Über", "BitCubby {} is available – Settings → About", k.version)),
                Ok(Some(Neu::Module(v))) => Some(trf!("Update für {} – Einstellungen → Über", "Update for {} – Settings → About", namen(v))),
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
                crate::toast::show(&v);
            }
        })
    });
}

fn namen(v: &[usize]) -> String {
    v.iter().map(|&i| crate::modul::MODULE[i].name).collect::<Vec<_>>().join(", ")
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

fn install(info: Katalog) {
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

fn download_and_replace(info: &Katalog) -> Result<PathBuf, String> {
    let repo = REPO.ok_or(tr!("Updates nicht eingerichtet.", "Updates not set up."))?;
    let exe = std::env::current_exe().map_err(|_| tr!("Eigener Pfad unbekannt.", "Own path unknown."))?;
    let dir = exe.parent().ok_or(tr!("Eigener Ordner unbekannt.", "Own folder unknown."))?.to_path_buf();
    if !crate::config::folder_allowed(&dir.to_string_lossy()) {
        return Err(tr!("BitCubby liegt nicht auf einem lokalen Laufwerk – bitte von Hand aktualisieren.", "BitCubby is not on a local drive – please update manually.").into());
    }
    let url = format!("https://github.com/{repo}/releases/download/v{}/bitcubby.exe", info.version);
    let data = laden(&url, MAX_EXE, &|d, _| DL_DONE.store(d, Ordering::Relaxed))?;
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
                match i {
                    Neu::Zentrale(k) => install(k),
                    Neu::Module(v) => {
                        with(|s| s.st = St::Idle);
                        v.into_iter().for_each(crate::modul::holen);
                        crate::settings::open(crate::settings::Page::Module, None);
                    }
                }
            }
        }
        T::UpdAuto | T::UpdTest => {
            with_app(|a| {
                let mut b = a.settings.behavior;
                if t == T::UpdAuto {
                    b.update_check = !b.update_check;
                } else {
                    b.update_test = !b.update_test;
                }
                a.set_behavior(b);
            });
        }
        _ => {}
    }
    crate::settings::invalidate();
}

/// Karte „Updates“. Liefert die Höhe.
pub fn card(p: &mut P, x: f32, y: f32, w: f32) -> f32 {
    let (auto, test) = with_app(|a| (a.settings.behavior.update_check, a.settings.behavior.update_test)).unwrap_or_default();
    let ok = configured();
    let h = 182.0;
    p.card(x, y, w, h);
    ST.with(|c| {
        let Ok(s) = c.try_borrow() else { return };
        let (line, col): (String, _) = match &s.st {
            St::Idle if !ok => (tr!("In dieser Version noch nicht eingerichtet.", "Not set up in this version.").into(), C_MUTED),
            St::Idle => (tr!("Nur auf Klick – eine HTTPS-Anfrage an GitHub, nur signierte Updates.", "Only on click – one HTTPS request to GitHub, signed updates only.").into(), C_MUTED),
            St::Checking => (tr!("Suche …", "Checking …").into(), C_MUTED),
            St::Current => (trf!("BitCubby {} ist aktuell.", "BitCubby {} is up to date.", crate::VERSION), C_OK),
            St::Available(Neu::Zentrale(i)) => (trf!("Version {} ist verfügbar ({}).", "Version {} is available ({}).", i.version, fmt_size(i.size)), C_FG),
            St::Available(Neu::Module(v)) => (trf!("Neue Version von {}.", "New version of {}.", namen(v)), C_FG),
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
        if let St::Available(Neu::Zentrale(i)) = &s.st {
            if !i.notes.is_empty() {
                p.para(&i.notes, x + 18.0, y + 58.0, 11.5, C_MUTED, w - 36.0, 1);
            }
        }
    });
    p.line(x + 16.0, y + 62.0, w - 32.0);
    p.text_c(tr!("Beim Start automatisch nachsehen", "Check automatically at startup"), x + 18.0, y + 84.0, 13.0, Weight::Normal, if ok { C_FG } else { C_MUTED }, w - 100.0);
    p.text_c(tr!("Einmal pro Start, ohne etwas zu installieren", "Once per start, without installing anything"), x + 18.0, y + 102.0, 11.0, Weight::Normal, C_MUTED, w - 100.0);
    p.toggle(x + w - 56.0, y + 93.0, auto, ok, Act::Tool(T::UpdAuto));
    p.line(x + 16.0, y + 120.0, w - 32.0);
    p.text_c(tr!("Testversionen", "Test versions"), x + 18.0, y + 142.0, 13.0, Weight::Normal, if ok { C_FG } else { C_MUTED }, w - 100.0);
    p.text_c(tr!("Neues früher bekommen – Fehler auch", "Get new things earlier – and mistakes too"), x + 18.0, y + 160.0, 11.0, Weight::Normal, C_MUTED, w - 100.0);
    p.toggle(x + w - 56.0, y + 151.0, test, ok, Act::Tool(T::UpdTest));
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
        let k = parse_manifest(msg).unwrap();
        assert_eq!((k.version.as_str(), k.size, k.notes.as_str()), ("0.8.0", 900000, "Neu:\nTon"));
        assert!(k.module.is_empty(), "so sahen die Dateien vor den Modulen aus");
        assert!(parse_manifest(b"bitcubby-update 2\n").is_err());
    }

    #[test]
    fn module_im_katalog() {
        let sha = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
        let zeilen = [
            format!("clips 0.19.0 2000000 {sha}"),
            format!("smooth 0.6.0 3000000 {sha}"),
            // Zweiter Eintrag, falsche Version, zu groß, zu klein, Pfad als Name, Anhang, kurze Summe
            format!("clips 9.9.9 2000000 {sha}"),
            format!("desk 1.2 2000000 {sha}"),
            format!("tools 0.19.0 99999999999 {sha}"),
            format!("tools 0.19.0 10 {sha}"),
            format!("../x 0.19.0 2000000 {sha}"),
            format!("tools 0.19.0 2000000 {sha} mehr"),
            "tools 0.19.0 2000000 abcd".into(),
        ];
        let text = format!("bitcubby-update 1\nversion=0.19.0\nsize=900000\nsha256={sha}\nnotes=\n{}", zeilen.map(|z| format!("modul={z}\n")).concat());
        let k = parse_manifest(text.as_bytes()).unwrap();
        assert_eq!(k.module.iter().map(|e| (e.id.as_str(), e.version.as_str())).collect::<Vec<_>>(), [("clips", "0.19.0"), ("smooth", "0.6.0")]);
        assert!(k.modul("desk").is_none());
    }

    #[test]
    fn nur_die_beschriebene_datei_passt() {
        let mut data = vec![0u8; 2000];
        data[..2].copy_from_slice(b"MZ");
        let e = Eintrag { id: "clips".into(), version: "1.0.0".into(), size: 2000, sha256: sha256(&data).unwrap() };
        assert!(e.passt(&data));
        data[1999] = 1;
        assert!(!e.passt(&data));
        assert!(!e.passt(&data[..1999]));
    }

    #[test]
    fn hoeher() {
        assert!(neuer("0.10.0", "0.9.9") && !neuer("0.9.9", "0.10.0") && !neuer("1.0.0", "1.0.0") && !neuer("x", "0.0.1"));
    }

    #[test]
    fn unsigniertes_wird_abgelehnt() {
        assert!(lesen(b"bitcubby-update 1\nversion=9.9.9\n").is_err());
        let falsch = format!("bitcubby-update 1\nversion=9.9.9\nsize=900000\nsha256={}\nsig={}\n", "0".repeat(64), "a".repeat(128));
        assert!(lesen(falsch.as_bytes()).is_err());
    }
}
