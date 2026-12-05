//! Eine laufende Aufnahme: ein Bild-Thread, ein Ton-Thread, gemeinsamer Ringpuffer.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};

use crate::clips::config::Config;
use crate::clips::ring::{Clip, Ring, SEC};

pub struct Ctl {
    pub stop: AtomicBool,
    /// nur die Bild-Aufnahme beenden (Ton läuft weiter), z. B. für einen Monitorwechsel
    pub video_stop: AtomicBool,
    /// Spiel im Vordergrund? Sonst werden keine Bilder aufgenommen
    pub active: AtomicBool,
    /// Bildschirmmodus geändert: Aufnahme neu starten
    pub restart: AtomicBool,
    /// Startzeit (QueryPerformanceCounter)
    pub base: i64,
    pub errors: Mutex<Vec<String>>,
}

impl Ctl {
    pub fn fail(&self, msg: &str) {
        if let Ok(mut e) = self.errors.lock() {
            if e.len() < 10 {
                e.push(msg.to_string());
            }
        }
    }
}

fn qpc() -> (i64, i64) {
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    (c, f.max(1))
}

/// Zeit seit `base` in 100-ns-Einheiten
pub fn now_100ns(base: i64) -> i64 {
    let (c, f) = qpc();
    ((c - base) as i128 * SEC as i128 / f as i128) as i64
}

pub struct Recorder {
    pub hwnd: isize,
    pub pid: u32,
    pub monitor: isize,
    pub ring: Arc<Mutex<Ring>>,
    pub ctl: Arc<Ctl>,
    cfg: Config,
    /// [0] = Bild, [1] = Ton (falls an)
    threads: Vec<JoinHandle<()>>,
    /// Zeitpunkte, zu denen die Bild-Aufnahme nach einem Fehler neu gestartet wurde
    retries: Vec<std::time::Instant>,
}

fn spawn_video(monitor: isize, cfg: Config, ring: Arc<Mutex<Ring>>, ctl: Arc<Ctl>) -> JoinHandle<()> {
    std::thread::spawn(move || {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        }
        crate::clips::video::run(monitor, cfg, ring, ctl);
    })
}

impl Recorder {
    pub fn start(hwnd: isize, pid: u32, monitor: isize, game: &str, cfg: Config) -> Recorder {
        let ring = Arc::new(Mutex::new(Ring::new(cfg.seconds, game)));
        let ctl = Arc::new(Ctl {
            stop: AtomicBool::new(false),
            video_stop: AtomicBool::new(false),
            active: AtomicBool::new(true),
            restart: AtomicBool::new(false),
            base: qpc().0,
            errors: Mutex::new(Vec::new()),
        });
        let mut threads = vec![spawn_video(monitor, cfg.clone(), ring.clone(), ctl.clone())];
        if cfg.game_audio || cfg.mic {
            let (r, c) = (ring.clone(), ctl.clone());
            let mic = cfg.mic.then(|| cfg.mic_dev.clone());
            let game_audio = cfg.game_audio;
            threads.push(std::thread::spawn(move || crate::clips::audio::run(pid, game_audio, mic, r, c)));
        }
        Recorder { hwnd, pid, monitor, ring, ctl, cfg, threads, retries: Vec::new() }
    }

    /// Nur die Bild-Aufnahme neu starten (Bildschirmmodus gewechselt, kurz unterbrochen,
    /// anderer Monitor). Puffer, Zeitbasis und Ton laufen weiter – der Clip behält alles davor.
    /// `false`, wenn es nach Fehlern zu oft hintereinander nötig war (dann aufgeben).
    pub fn restart_video(&mut self, monitor: isize, after_error: bool) -> bool {
        if after_error {
            let now = std::time::Instant::now();
            self.retries.retain(|t| now.duration_since(*t).as_secs() < 60);
            if self.retries.len() >= 5 {
                return false;
            }
            self.retries.push(now);
            if let Ok(mut e) = self.ctl.errors.lock() {
                e.clear();
            }
        }
        if let Some(old) = self.threads.first_mut() {
            if !old.is_finished() {
                return true;
            }
        }
        self.ctl.restart.store(false, Ordering::Relaxed);
        self.ctl.video_stop.store(false, Ordering::Relaxed);
        self.monitor = monitor;
        let t = spawn_video(monitor, self.cfg.clone(), self.ring.clone(), self.ctl.clone());
        if let Some(old) = self.threads.first_mut() {
            let _ = std::mem::replace(old, t).join();
        } else {
            self.threads.push(t);
        }
        true
    }

    /// Bild-Aufnahme auf einem anderen Monitor neu verbinden (Ton und Puffer laufen weiter)
    pub fn move_to(&mut self, monitor: isize) {
        self.ctl.video_stop.store(true, Ordering::Relaxed);
        let t0 = std::time::Instant::now();
        while self.alive() && t0.elapsed().as_secs() < 3 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !self.alive() {
            self.restart_video(monitor, false);
        }
    }

    pub fn buffered_secs(&self) -> u32 {
        self.ring.lock().map(|r| r.buffered_secs()).unwrap_or(0)
    }

    pub fn set_active(&self, on: bool) {
        self.ctl.active.store(on, Ordering::Relaxed);
    }

    pub fn set_length(&self, secs: u32) {
        if let Ok(mut r) = self.ring.lock() {
            r.keep = secs as i64 * SEC;
        }
    }

    pub fn snapshot(&self) -> Option<Clip> {
        self.ring.lock().ok()?.snapshot()
    }

    /// Läuft der Bild-Thread noch?
    pub fn alive(&self) -> bool {
        self.threads.first().is_some_and(|t| !t.is_finished())
    }

    pub fn errors(&self) -> Vec<String> {
        self.ctl.errors.lock().map(|e| e.clone()).unwrap_or_default()
    }

    pub fn buffered_mb(&self) -> usize {
        self.ring.lock().map(|r| r.bytes() >> 20).unwrap_or(0)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.ctl.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}
