//! Clip bildgenau schneiden.
//!
//! * Liegt der Anfang auf einem Schlüsselbild, wird das Bild unverändert übernommen
//!   (verlustfrei, in Sekunden fertig).
//! * Sonst wird das Bild neu kodiert – mit der Grafikkarte, falls vorhanden, und einer etwas
//!   höheren Datenrate als das Original (praktisch kein sichtbarer Verlust).
//! * Der Ton (AAC) wird immer unverändert übernommen.
//!
//! Geschrieben wird erst in eine `.part`-Datei; erst wenn alles fertig ist, wird umbenannt.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use super::media::{self, R, ANY_STREAM};

fn err(m: &str) -> windows::core::Error {
    windows::core::Error::new(E_FAIL, m)
}

/// Fortschritt in Promille
pub struct Progress {
    pub permille: AtomicU32,
    pub cancel: AtomicBool,
    /// verlustfrei kopiert (statt neu kodiert)?
    pub lossless: AtomicBool,
}

impl Progress {
    pub fn new() -> Progress {
        Progress { permille: AtomicU32::new(0), cancel: AtomicBool::new(false), lossless: AtomicBool::new(false) }
    }
}

/// `src` von `a` bis `b` (100 ns) nach `part` schreiben
pub fn run(src: &str, part: &Path, a: i64, b: i64, p: &Progress) -> R<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    // Quelle mit falschen Kodier-Daten: berichtigte Kopie schneiden (das Original bleibt unberührt),
    // sonst liest der Decoder die Bilder falsch (grüne Streifen)
    let tmp = part.with_extension("quelle");
    let fixed = match super::mp4fix::analyze(Path::new(src)) {
        super::mp4fix::Outcome::Broken(..) => match super::mp4fix::repair_to(Path::new(src), &tmp) {
            Ok(Some(_)) => {
                super::log::log("Schnitt: Kodier-Daten der Quelle berichtigt (Original unverändert)");
                true
            }
            Ok(None) => false,
            Err(e) => {
                super::log::log(&format!("Schnitt: Quelle nicht berichtigt ({e})"));
                false
            }
        },
        _ => false,
    };
    let from = if fixed { tmp.to_string_lossy().into_owned() } else { src.to_string() };
    let r = inner(&from, part, a, b, p);
    unsafe { CoUninitialize() };
    if fixed {
        let _ = std::fs::remove_file(&tmp);
    }
    if r.is_err() {
        let _ = std::fs::remove_file(part);
        return r;
    }
    // Neu kodierte Bilder können vom Encoder wieder falsche Kodier-Daten bekommen: Ergebnis prüfen
    let out = part.with_extension("fix");
    match super::mp4fix::repair_to(part, &out) {
        Ok(Some(_)) => {
            if std::fs::rename(&out, part).is_ok() {
                super::log::log("Schnitt: Kodier-Daten des Ergebnisses berichtigt");
            } else {
                let _ = std::fs::remove_file(&out);
            }
        }
        Ok(None) => {}
        Err(e) => super::log::log(&format!("Schnitt: Ergebnis-Prüfung nicht möglich ({e})")),
    }
    r
}

/// Liegt `a` (fast) genau auf einem Schlüsselbild?
fn starts_on_key(src: &str, a: i64, half: i64) -> R<bool> {
    let r = media::open(src, false)?;
    let v = media::streams(&r).video.ok_or_else(|| err("kein Video"))?;
    unsafe {
        r.SetStreamSelection(ANY_STREAM, false).ok();
        r.SetStreamSelection(v, true)?;
    }
    media::seek(&r, a)?;
    loop {
        let rd = media::read(&r, v)?;
        if rd.end {
            return Ok(false);
        }
        if rd.sample.is_some() {
            return Ok((rd.t - a).abs() <= half);
        }
    }
}

fn inner(src: &str, part: &Path, a: i64, b: i64, p: &Progress) -> R<()> {
    let probe = media::open(src, false)?;
    let st = media::streams(&probe);
    let v = st.video.ok_or_else(|| err("kein Video"))?;
    let (w, h, fps) = media::video_format(&probe, v);
    let total = media::duration(&probe).max(1);
    let native_v = unsafe { probe.GetNativeMediaType(v, 0) }?;
    let src_rate = unsafe { native_v.GetUINT32(&MF_MT_AVG_BITRATE) }.ok().filter(|r| *r > 0).unwrap_or_else(|| {
        let size = std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
        (size as f64 * 8.0 / (total as f64 / 1e7)).min(80e6) as u32
    });
    drop(probe);

    let half = (1e7 / fps / 2.0) as i64;
    let lossless = starts_on_key(src, a, half)?;
    p.lossless.store(lossless, Ordering::Relaxed);

    // beim Neukodieren darf Windows das Bild umwandeln (NV12 in genau der Originalgröße,
    // ohne die Polsterzeilen des Decoders, z. B. 1088 statt 1080)
    let r = media::open(src, !lossless)?;
    unsafe {
        r.SetStreamSelection(ANY_STREAM, false).ok();
        r.SetStreamSelection(v, true)?;
        if let Some(ai) = st.audio {
            r.SetStreamSelection(ai, true)?;
        }
    }
    if !lossless {
        // dekodiert als NV12 lesen
        let t = super::sys::media_type()?;
        unsafe {
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
            r.SetCurrentMediaType(v, None, &t)?;
        }
    }

    let attrs = super::sys::attributes(3)?;
    unsafe {
        attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
    }
    let wr = super::sys::sink_writer(&crate::util::wide(&part.to_string_lossy()), &attrs)?;
    let vs = unsafe {
        if lossless {
            let t = r.GetCurrentMediaType(v)?;
            let s = wr.AddStream(&t)?;
            wr.SetInputMediaType(s, &t, None)?;
            s
        } else {
            let out = super::sys::media_type()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
            let (n, d) = media::u64_of(&native_v, &MF_MT_FRAME_RATE).filter(|(_, d)| *d > 0).unwrap_or((fps.round() as u32, 1));
            out.SetUINT64(&MF_MT_FRAME_RATE, ((n as u64) << 32) | d as u64)?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, ((src_rate as f64 * 1.3).clamp(4e6, 80e6)) as u32)?;
            let s = wr.AddStream(&out)?;
            let input = r.GetCurrentMediaType(v)?;
            wr.SetInputMediaType(s, &input, None)?;
            s
        }
    };
    let aus = match st.audio {
        Some(ai) => unsafe {
            let t = r.GetCurrentMediaType(ai)?;
            let s = wr.AddStream(&t)?;
            wr.SetInputMediaType(s, &t, None)?;
            Some((ai, s))
        },
        None => None,
    };

    unsafe { wr.BeginWriting()? };
    media::seek(&r, a)?;
    let (mut v_done, mut a_done) = (false, aus.is_none());
    let mut wrote_video = false;
    while !(v_done && a_done) {
        if p.cancel.load(Ordering::Relaxed) {
            return Err(err("abgebrochen"));
        }
        let rd = media::read(&r, ANY_STREAM)?;
        let is_v = rd.stream == v;
        if rd.end {
            if is_v {
                v_done = true;
            } else {
                a_done = true;
            }
            unsafe { r.SetStreamSelection(rd.stream, false).ok() };
            continue;
        }
        let Some(s) = rd.sample else { continue };
        let ts = rd.t;
        if is_v {
            if v_done {
                continue;
            }
            if ts + half < a {
                continue; // vor dem Anfang (nur beim Neukodieren)
            }
            if ts + half >= b {
                v_done = true;
                unsafe { r.SetStreamSelection(v, false).ok() };
                continue;
            }
            unsafe {
                s.SetSampleTime((ts - a).max(0))?;
                if media::sample_dur(&s) <= 0 {
                    s.SetSampleDuration((1e7 / fps) as i64)?;
                }
                wr.WriteSample(vs, &s)?;
            }
            wrote_video = true;
            let pm = ((ts - a) as f64 / (b - a).max(1) as f64 * 1000.0).clamp(0.0, 999.0) as u32;
            p.permille.store(pm, Ordering::Relaxed);
        } else if let Some((ai, out)) = aus {
            if rd.stream != ai || a_done {
                continue;
            }
            if ts < a {
                continue;
            }
            if ts >= b {
                a_done = true;
                unsafe { r.SetStreamSelection(ai, false).ok() };
                continue;
            }
            unsafe {
                s.SetSampleTime(ts - a)?;
                wr.WriteSample(out, &s)?;
            }
        }
    }
    if !wrote_video {
        return Err(err(tr!("Im gewählten Bereich ist kein Bild.", "There is no video in the selected range.")));
    }
    unsafe { wr.Finalize()? };
    p.permille.store(1000, Ordering::Relaxed);
    Ok(())
}

/// Freier Name „… (geschnitten).mp4“ bzw. „… (geschnitten 2).mp4“ im Zielordner
pub fn target_name(src: &Path, dir: &Path) -> PathBuf {
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Clip".into());
    let stem = super::names::clean(&stem);
    let stem = if stem.is_empty() { "Clip".to_string() } else { stem };
    let mut p = dir.join(trf!("{stem} (geschnitten).mp4", "{stem} (trimmed).mp4"));
    let mut n = 2;
    while p.exists() && n < 1000 {
        p = dir.join(trf!("{stem} (geschnitten {n}).mp4", "{stem} (trimmed {n}).mp4"));
        n += 1;
    }
    p
}

#[cfg(test)]
mod tests {
    #[test]
    fn names() {
        let p = super::target_name(std::path::Path::new(r"C:\x\Fortnite 2026-12-04 21-15-03.mp4"), std::path::Path::new("/nonexistent"));
        assert!(p.to_string_lossy().ends_with("Fortnite 2026-12-04 21-15-03 (geschnitten).mp4"));
    }
}
