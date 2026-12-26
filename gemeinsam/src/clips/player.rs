//! Wiedergabe im Editor: Bild und Ton aus der MP4, Ton über WASAPI (Standard-Ausgabegerät).
//! Der Ton ist die Uhr; das Bild folgt ihm. Ohne Tonspur läuft eine eigene Uhr.
//! Alles in einem eigenen Thread – das Fenster schickt nur Befehle.

use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};

use super::media::{self, Frame, R};
use super::ring::SEC;

pub enum Cmd {
    /// Standbild an dieser Stelle zeigen
    Show(i64),
    /// von … bis … abspielen
    Play(i64, i64),
    Pause,
    Quit,
}

#[derive(Default)]
pub struct Shared {
    pub frame: Option<Arc<Frame>>,
    pub pos: i64,
    pub playing: bool,
    /// neu zeichnen
    pub dirty: bool,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Default)]
pub struct Info {
    pub duration: i64,
    pub fps: f64,
    pub w: u32,
    pub h: u32,
    pub audio: bool,
}

pub struct Player {
    tx: Sender<Cmd>,
    pub shared: Arc<Mutex<Shared>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Player {
    /// Datei öffnen; wartet, bis Länge und Format bekannt sind
    pub fn open(path: &str, max_w: u32, max_h: u32) -> Result<(Player, Info), String> {
        let (tx, rx) = channel();
        let (itx, irx) = channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let sh = shared.clone();
        let p = path.to_string();
        let thread = std::thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            match Engine::new(&p, max_w, max_h, sh) {
                Ok(mut e) => {
                    let _ = itx.send(Ok(e.info));
                    e.run(rx);
                }
                Err(err) => {
                    let _ = itx.send(Err(format!("{err}")));
                }
            }
            unsafe { CoUninitialize() };
        });
        match irx.recv_timeout(Duration::from_secs(15)) {
            Ok(Ok(info)) => Ok((Player { tx, shared, thread: Some(thread) }, info)),
            Ok(Err(e)) => Err(trf!("Video kann nicht geöffnet werden: {e}", "Cannot open video: {e}")),
            Err(_) => Err(tr!("Video kann nicht geöffnet werden (Zeitüberschreitung).", "Cannot open video (timeout).").into()),
        }
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Audio {
    client: IAudioClient,
    render: IAudioRenderClient,
    /// Puffergröße in Frames
    size: u32,
    rate: u32,
    ch: usize,
    fifo: VecDeque<i16>,
    written: u64,
    started: bool,
}

impl Audio {
    fn new(rate: u32, ch: u16) -> R<Audio> {
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let wf = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: ch,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * ch as u32 * 2,
                nBlockAlign: ch * 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, 2_000_000, 0, &wf, None)?;
            let size = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            Ok(Audio { client, render, size, rate, ch: ch as usize, fifo: VecDeque::new(), written: 0, started: false })
        }
    }

    fn reset(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            let _ = self.client.Reset();
        }
        self.fifo.clear();
        self.written = 0;
        self.started = false;
    }

    /// So viel wie möglich aus dem Zwischenspeicher an Windows geben
    fn feed(&mut self) {
        unsafe {
            let pad = self.client.GetCurrentPadding().unwrap_or(self.size);
            let free = self.size.saturating_sub(pad) as usize;
            let n = free.min(self.fifo.len() / self.ch);
            if n == 0 {
                return;
            }
            let Ok(p) = self.render.GetBuffer(n as u32) else { return };
            let dst = std::slice::from_raw_parts_mut(p as *mut i16, n * self.ch);
            for d in dst.iter_mut() {
                *d = self.fifo.pop_front().unwrap_or(0);
            }
            let _ = self.render.ReleaseBuffer(n as u32, 0);
            self.written += n as u64;
            if !self.started && self.written >= self.rate as u64 / 10 {
                let _ = self.client.Start();
                self.started = true;
            }
        }
    }

    /// gespielte Zeit seit dem Start (100 ns)
    fn played(&self) -> i64 {
        if !self.started {
            return 0;
        }
        let pad = unsafe { self.client.GetCurrentPadding() }.unwrap_or(0) as u64;
        (self.written.saturating_sub(pad) as i128 * SEC as i128 / self.rate as i128) as i64
    }

    fn buffered(&self) -> usize {
        self.fifo.len() / self.ch
    }
}

struct Engine {
    r: IMFSourceReader,
    v: u32,
    a: Option<u32>,
    w: u32,
    h: u32,
    info: Info,
    shared: Arc<Mutex<Shared>>,
    audio: Option<Audio>,
    audio_eos: bool,
}

impl Engine {
    fn new(path: &str, max_w: u32, max_h: u32, shared: Arc<Mutex<Shared>>) -> R<Engine> {
        let r = media::open(path, true)?;
        let st = media::streams(&r);
        let v = st.video.ok_or_else(|| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, "kein Video"))?;
        let (sw, sh, fps) = media::video_format(&r, v);
        let (w, h) = media::set_rgb(&r, v, sw, sh, max_w, max_h)?;
        let mut audio = None;
        let mut a = None;
        if let Some(ai) = st.audio {
            // Ton als 16-Bit-PCM ausgeben lassen
            let t = super::sys::media_type()?;
            unsafe {
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            }
            if unsafe { r.SetCurrentMediaType(ai, None, &t) }.is_ok() {
                let cur = unsafe { r.GetCurrentMediaType(ai) }?;
                let rate = unsafe { cur.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) }.unwrap_or(48_000);
                let ch = unsafe { cur.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) }.unwrap_or(2) as u16;
                // ohne Ausgabegerät trotzdem bearbeiten können (dann stumm)
                if let Ok(au) = Audio::new(rate, ch.clamp(1, 8)) {
                    audio = Some(au);
                    a = Some(ai);
                }
            }
            if a.is_none() {
                unsafe { r.SetStreamSelection(ai, false).ok() };
            }
        }
        let info = Info { duration: media::duration(&r), fps, w: sw, h: sh, audio: a.is_some() };
        Ok(Engine { r, v, a, w, h, info, shared, audio, audio_eos: false })
    }

    fn publish(&self, f: Option<Frame>, pos: i64, playing: bool) {
        if let Ok(mut s) = self.shared.lock() {
            if let Some(f) = f {
                s.frame = Some(Arc::new(f));
            }
            s.pos = pos;
            s.playing = playing;
            s.dirty = true;
        }
    }

    fn fail(&self, e: &windows::core::Error) {
        if let Ok(mut s) = self.shared.lock() {
            s.error = Some(trf!("Wiedergabe: {e}", "Playback: {e}"));
            s.playing = false;
            s.dirty = true;
        }
    }

    /// Nächstes Bild (None = Ende)
    fn next_frame(&mut self) -> R<Option<(i64, IMFSample)>> {
        loop {
            let rd = media::read(&self.r, self.v)?;
            if rd.changed {
                let (w, h) = media::current_size(&self.r, self.v)?;
                self.w = w;
                self.h = h;
            }
            if rd.end {
                return Ok(None);
            }
            if let Some(s) = rd.sample {
                return Ok(Some((rd.t, s)));
            }
        }
    }

    fn half_frame(&self) -> i64 {
        (SEC as f64 / self.info.fps / 2.0) as i64
    }

    /// Standbild bei `t`
    fn show(&mut self, t: i64) -> R<()> {
        media::seek(&self.r, t)?;
        let mut last = None;
        while let Some((ts, s)) = self.next_frame()? {
            let done = ts + self.half_frame() >= t;
            last = Some((ts, s));
            if done {
                break;
            }
        }
        if let Some((_, s)) = last {
            let f = media::to_frame(&s, self.w, self.h)?;
            self.publish(Some(f), t, false);
        } else {
            self.publish(None, t, false);
        }
        Ok(())
    }

    /// Ton bis zu einem Vorrat von 0,3 s nachlesen
    fn fill_audio(&mut self, from: i64) -> R<()> {
        let Some(ai) = self.a else { return Ok(()) };
        while !self.audio_eos && self.audio.as_ref().is_some_and(|a| a.buffered() < a.rate as usize * 3 / 10) {
            let rd = media::read(&self.r, ai)?;
            if rd.end {
                self.audio_eos = true;
                break;
            }
            let Some(s) = rd.sample else { continue };
            let au = self.audio.as_mut().unwrap();
            unsafe {
                let buf = s.ConvertToContiguousBuffer()?;
                let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                buf.Lock(&mut p, None, Some(&mut len))?;
                let data = std::slice::from_raw_parts(p as *const i16, len as usize / 2);
                // vor dem Startpunkt liegenden Teil abschneiden
                let skip = if rd.t < from { (((from - rd.t) as i128 * au.rate as i128 / SEC as i128) as usize * au.ch).min(data.len()) } else { 0 };
                au.fifo.extend(&data[skip..]);
                buf.Unlock()?;
            }
        }
        if let Some(a) = self.audio.as_mut() {
            a.feed();
        }
        Ok(())
    }

    fn run(&mut self, rx: Receiver<Cmd>) {
        let mut playing: Option<(i64, i64, Instant)> = None; // (Start, Ende, Startzeit ohne Ton)
        let mut pending: Option<(i64, IMFSample)> = None;
        loop {
            let cmd = if playing.is_some() {
                match rx.recv_timeout(Duration::from_millis(3)) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                match rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => return,
                }
            };
            if let Some(mut c) = cmd {
                // bei schnellem Ziehen nur das letzte Standbild zeigen
                if matches!(c, Cmd::Show(_)) {
                    while let Ok(n) = rx.try_recv() {
                        c = n;
                        if !matches!(c, Cmd::Show(_)) {
                            break;
                        }
                    }
                }
                match c {
                    Cmd::Quit => return,
                    Cmd::Pause => {
                        playing = None;
                        if let Some(a) = self.audio.as_mut() {
                            a.reset();
                        }
                        pending = None;
                        let pos = self.shared.lock().map(|s| s.pos).unwrap_or(0);
                        self.publish(None, pos, false);
                    }
                    Cmd::Show(t) => {
                        playing = None;
                        pending = None;
                        if let Some(a) = self.audio.as_mut() {
                            a.reset();
                        }
                        if let Err(e) = self.show(t) {
                            self.fail(&e);
                        }
                    }
                    Cmd::Play(from, to) => {
                        pending = None;
                        if let Some(a) = self.audio.as_mut() {
                            a.reset();
                        }
                        self.audio_eos = false;
                        if let Err(e) = media::seek(&self.r, from) {
                            self.fail(&e);
                            continue;
                        }
                        // Bilder vor dem Startpunkt überspringen
                        loop {
                            match self.next_frame() {
                                Ok(Some((ts, s))) => {
                                    if ts + self.half_frame() >= from {
                                        pending = Some((ts, s));
                                        break;
                                    }
                                }
                                Ok(None) => break,
                                Err(e) => {
                                    self.fail(&e);
                                    break;
                                }
                            }
                        }
                        if let Err(e) = self.fill_audio(from) {
                            self.fail(&e);
                        }
                        playing = Some((from, to, Instant::now()));
                        self.publish(None, from, true);
                    }
                }
            }
            let Some((from, to, t0)) = playing else { continue };
            if let Err(e) = self.fill_audio(from) {
                self.fail(&e);
                playing = None;
                continue;
            }
            let now = match &self.audio {
                Some(a) if !self.audio_eos || a.started => from + a.played(),
                _ => from + t0.elapsed().as_nanos() as i64 / 100,
            };
            // fälliges Bild zeigen (zu späte überspringen, nur das neueste anzeigen)
            let mut show = None;
            loop {
                if pending.is_none() {
                    match self.next_frame() {
                        Ok(f) => pending = f,
                        Err(e) => {
                            self.fail(&e);
                            break;
                        }
                    }
                }
                match &pending {
                    Some((ts, _)) if *ts <= now => show = pending.take(),
                    _ => break,
                }
            }
            let frame = show.and_then(|(_, s)| media::to_frame(&s, self.w, self.h).ok());
            let end = now >= to || (pending.is_none() && self.audio.as_ref().is_none_or(|a| a.buffered() == 0));
            if end {
                playing = None;
                if let Some(a) = self.audio.as_mut() {
                    a.reset();
                }
                pending = None;
                self.publish(frame, now.min(to), false);
            } else if frame.is_some() {
                self.publish(frame, now, true);
            } else if let Ok(mut s) = self.shared.lock() {
                s.pos = now;
            }
        }
    }
}
