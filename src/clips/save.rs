//! Clip speichern: die Pakete aus dem Ringpuffer unverändert (ohne neu zu kodieren) mit dem
//! MP4-Schreiber von Windows in eine Datei legen. Erst als `.part`, dann umbenennen –
//! so liegt nie eine halbe MP4-Datei im Ordner.

use std::path::{Path, PathBuf};

use windows::core::GUID;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::clips::h264fix::{self, Check, Fix};
use crate::clips::ring::{Clip, Pkt};

/// Passen die Kodier-Daten des Encoders zu den Bildern? Wenn nicht, berichtigte Fassung.
/// Manche Hardware-Encoder melden sonst Daten, mit denen kein Player die
/// Bilder lesen kann – der Clip wäre schwarz bzw. grün.
/// Zweiter Wert: `true` = im Speicher nicht prüfbar, die fertige Datei wird nachgeprüft.
fn check_seq(clip: &Clip) -> (Option<Fix>, bool) {
    if clip.vinfo.seq.is_empty() {
        return (None, true);
    }
    let frames: Vec<&[u8]> = clip.video.iter().map(|p| p.data.as_slice()).collect();
    let (check, why) = h264fix::check_why(&clip.vinfo.seq, &frames);
    let fix = match check {
        Check::Fine => None,
        Check::Fixed(f) => {
            crate::clips::log::log(&format!(
                "Kodier-Daten des Encoders passten nicht zu den Bildern – berichtigt (Bildnummer {} Bit, Reihenfolge Typ {} → {} Bit, Typ {}{})",
                f.from.frame_num_bits,
                f.from.poc_type,
                f.to.frame_num_bits,
                f.to.poc_type,
                if f.to.poc_type == 0 { format!(", Zähler {} Bit", f.to.poc_lsb_bits) } else { String::new() }
            ));
            Some(f)
        }
        Check::Broken => {
            crate::clips::log::log("Achtung: Kodier-Daten des Encoders passen nicht zu den Bildern und ließen sich nicht eindeutig berichtigen");
            None
        }
        Check::Unknown => {
            crate::clips::log::log(&format!(
                "Hinweis: Kodier-Daten im Speicher nicht prüfbar ({}) – die Datei wird nach dem Speichern geprüft",
                why.as_deref().unwrap_or("?")
            ));
            return (None, true);
        }
    };
    (fix, false)
}

/// Fertige Datei so prüfen wie die Clip-Reparatur und, wenn nötig, sofort berichtigen.
/// Geändert werden nur die Kodier-Daten im Inhaltsverzeichnis, die Bilder bleiben unverändert.
fn check_file(part: &Path) {
    let fixed = part.with_extension("fix");
    match crate::clips::mp4fix::repair_to(part, &fixed) {
        Ok(None) => {}
        Ok(Some((from, to))) => {
            if std::fs::rename(&fixed, part).is_ok() {
                crate::clips::log::log(&format!(
                    "Kodier-Daten der Datei berichtigt (Reihenfolge Typ {} → {})",
                    from.poc_type, to.poc_type
                ));
            } else {
                let _ = std::fs::remove_file(&fixed);
                crate::clips::log::log("Achtung: berichtigte Datei konnte nicht übernommen werden");
            }
        }
        Err(e) => crate::clips::log::log(&format!("Hinweis: Datei-Prüfung nicht möglich ({e})")),
    }
}

pub fn clips_folder() -> Option<PathBuf> {
    let v = crate::shell::known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Videos)?;
    Some(PathBuf::from(v).join("BitClips"))
}

/// Dateiname aus Spielname und Uhrzeit, nur unbedenkliche Zeichen
pub fn file_name(game: &str, stamp: &str) -> String {
    let clean = crate::clips::names::clean(game);
    let name = if clean.is_empty() { "Clip" } else { &clean };
    format!("{name} {stamp}.mp4")
}

fn sample(p: &Pkt, t0: i64, fix: Option<&Fix>) -> windows::core::Result<IMFSample> {
    // eingebettete Kodier-Daten im Schlüsselbild ggf. ebenfalls berichtigen
    let fixed = if p.key { fix.and_then(|f| f.packet(&p.data)) } else { None };
    let data: &[u8] = fixed.as_deref().unwrap_or(&p.data);
    unsafe {
        let buf = crate::clips::sys::memory_buffer(data.len().max(1) as u32)?;
        let mut ptr = std::ptr::null_mut();
        buf.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        buf.Unlock()?;
        buf.SetCurrentLength(data.len() as u32)?;
        let s = crate::clips::sys::sample()?;
        s.AddBuffer(&buf)?;
        s.SetSampleTime(p.t - t0)?;
        s.SetSampleDuration(p.dur.max(1))?;
        if p.key {
            s.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
        }
        Ok(s)
    }
}

fn set_u64(t: &IMFMediaType, key: &GUID, hi: u32, lo: u32) -> windows::core::Result<()> {
    unsafe { t.SetUINT64(key, ((hi as u64) << 32) | lo as u64) }
}

/// Reihenfolge beim Schreiben: nach Zeit verzahnt (Index in Video bzw. Audio)
pub fn interleave(v: &[Pkt], a: &[Pkt]) -> Vec<(bool, usize)> {
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::with_capacity(v.len() + a.len());
    while i < v.len() || j < a.len() {
        let take_v = j >= a.len() || (i < v.len() && v[i].t <= a[j].t);
        if take_v {
            out.push((true, i));
            i += 1;
        } else {
            out.push((false, j));
            j += 1;
        }
    }
    out
}

pub fn write(clip: &Clip, path: &Path) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let r = write_inner(clip, path);
    unsafe { CoUninitialize() };
    r
}

fn write_inner(clip: &Clip, path: &Path) -> windows::core::Result<()> {
    unsafe {
        let part = path.with_extension("mp4.part");
        let attrs = crate::clips::sys::attributes(2)?;
        attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        let w = crate::clips::sys::sink_writer(&crate::util::wide(&part.to_string_lossy()), &attrs)?;

        let vi = &clip.vinfo;
        let (fix, recheck) = check_seq(clip);
        let seq: &[u8] = fix.as_ref().map_or(&vi.seq, |f| &f.seq);
        let vt = crate::clips::sys::media_type()?;
        vt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        vt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        set_u64(&vt, &MF_MT_FRAME_SIZE, vi.w, vi.h)?;
        set_u64(&vt, &MF_MT_FRAME_RATE, vi.fps, 1)?;
        set_u64(&vt, &MF_MT_PIXEL_ASPECT_RATIO, 1, 1)?;
        vt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        vt.SetUINT32(&MF_MT_AVG_BITRATE, vi.bitrate)?;
        if !seq.is_empty() {
            vt.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, seq)?;
        }
        let vs = w.AddStream(&vt)?;
        w.SetInputMediaType(vs, &vt, None)?;

        let mut as_ = None;
        if let Some(ai) = &clip.ainfo {
            if !clip.audio.is_empty() {
                let at = crate::clips::sys::media_type()?;
                at.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                at.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
                at.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                at.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000)?;
                at.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                at.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, ai.bytes_per_sec)?;
                at.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 1)?;
                at.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
                if !ai.user_data.is_empty() {
                    at.SetBlob(&MF_MT_USER_DATA, &ai.user_data)?;
                }
                let s = w.AddStream(&at)?;
                w.SetInputMediaType(s, &at, None)?;
                as_ = Some(s);
            }
        }

        w.BeginWriting()?;
        let t0 = clip.video[0].t;
        let audio: &[Pkt] = if as_.is_some() { &clip.audio } else { &[] };
        for (is_v, i) in interleave(&clip.video, audio) {
            if is_v {
                w.WriteSample(vs, &sample(&clip.video[i], t0, fix.as_ref())?)?;
            } else if let Some(s) = as_ {
                w.WriteSample(s, &sample(&audio[i], t0, None)?)?;
            }
        }
        w.Finalize()?;
        drop(w);
        if recheck {
            check_file(&part);
        }
        std::fs::rename(&part, path).map_err(|_| windows::core::Error::new(E_FAIL, tr!("Umbenennen fehlgeschlagen", "Rename failed")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn names() {
        assert_eq!(file_name("Cyberpunk 2077", "2026-12-04 21-15-03"), "Cyberpunk 2077 2026-12-04 21-15-03.mp4");
        assert_eq!(file_name("..\\..\\evil<>|", "x"), "evil x.mp4");
        assert_eq!(file_name("", "x"), "Clip x.mp4");
    }

    #[test]
    fn order() {
        let p = |t| Pkt { t, dur: 1, key: true, data: Arc::new(vec![]) };
        let v = vec![p(0), p(10), p(20)];
        let a = vec![p(5), p(10), p(25)];
        assert_eq!(interleave(&v, &a), vec![(true, 0), (false, 0), (true, 1), (false, 1), (true, 2), (false, 2)]);
    }
}
