//! Gemeinsame Hilfen für Editor, Wiedergabe und Schnitt: MP4 öffnen (Media Foundation
//! Source Reader), Streams finden, Bilder als RGB lesen.

use std::sync::Arc;

use windows::core::{Interface, GUID};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;

use super::ring::SEC;

pub type R<T> = windows::core::Result<T>;

pub const ANY_STREAM: u32 = 0xFFFF_FFFE;
const MEDIASOURCE: u32 = 0xFFFF_FFFF;

/// Bild im Format des Zeichenpuffers (0xAARRGGBB, deckend)
pub struct Frame {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

/// PROPVARIANT von Hand (nur VT_I8 / VT_UI8 werden gebraucht)
#[repr(C)]
struct RawPv {
    vt: u16,
    r: [u16; 3],
    val: i64,
    pad: u64,
}

pub fn pv_i64(v: i64) -> PROPVARIANT {
    let raw = RawPv { vt: 20 /* VT_I8 */, r: [0; 3], val: v, pad: 0 };
    unsafe { std::mem::transmute::<RawPv, PROPVARIANT>(raw) }
}

fn pv_read_i64(pv: &PROPVARIANT) -> Option<i64> {
    let raw = unsafe { &*(pv as *const PROPVARIANT as *const RawPv) };
    matches!(raw.vt, 20 | 21).then_some(raw.val)
}

pub fn u64_of(t: &IMFMediaType, key: &GUID) -> Option<(u32, u32)> {
    let v = unsafe { t.GetUINT64(key) }.ok()?;
    Some(((v >> 32) as u32, v as u32))
}

pub struct Streams {
    pub video: Option<u32>,
    pub audio: Option<u32>,
}

/// Streams nach Art (das erste Video und der erste Ton)
pub fn streams(r: &IMFSourceReader) -> Streams {
    let mut s = Streams { video: None, audio: None };
    for i in 0..16u32 {
        let Ok(t) = (unsafe { r.GetNativeMediaType(i, 0) }) else { break };
        let Ok(major) = (unsafe { t.GetGUID(&MF_MT_MAJOR_TYPE) }) else { continue };
        if major == MFMediaType_Video && s.video.is_none() {
            s.video = Some(i);
        } else if major == MFMediaType_Audio && s.audio.is_none() {
            s.audio = Some(i);
        }
    }
    s
}

/// Reader öffnen. `processing` = Farbumwandlung/Skalierung durch Windows erlauben.
pub fn open(path: &str, processing: bool) -> R<IMFSourceReader> {
    let a = super::sys::attributes(2)?;
    unsafe {
        if processing {
            a.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        }
    }
    super::sys::source_reader(&crate::util::wide(path), &a)
}

pub fn duration(r: &IMFSourceReader) -> i64 {
    unsafe { r.GetPresentationAttribute(MEDIASOURCE, &MF_PD_DURATION) }.ok().and_then(|pv| pv_read_i64(&pv)).unwrap_or(0)
}

pub fn seek(r: &IMFSourceReader, t: i64) -> R<()> {
    let pv = pv_i64(t.max(0));
    unsafe { r.SetCurrentPosition(&GUID::zeroed(), &pv) }
}

/// Bildgröße und Bildrate des Original-Videos
pub fn video_format(r: &IMFSourceReader, idx: u32) -> (u32, u32, f64) {
    let Ok(t) = (unsafe { r.GetNativeMediaType(idx, 0) }) else { return (0, 0, 30.0) };
    let (w, h) = u64_of(&t, &MF_MT_FRAME_SIZE).unwrap_or((0, 0));
    let fps = u64_of(&t, &MF_MT_FRAME_RATE).filter(|(_, d)| *d > 0).map_or(30.0, |(n, d)| n as f64 / d as f64);
    (w, h, fps.clamp(1.0, 240.0))
}

/// Ausgabe des Video-Streams als RGB32, möglichst gleich in Vorschaugröße. Liefert die Größe.
pub fn set_rgb(r: &IMFSourceReader, idx: u32, src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> R<(u32, u32)> {
    let (mut w, mut h) = (src_w.max(2), src_h.max(2));
    let k = (max_w as f64 / w as f64).min(max_h as f64 / h as f64).min(1.0);
    w = ((w as f64 * k) as u32 & !1).max(2);
    h = ((h as f64 * k) as u32 & !1).max(2);
    let make = |size: Option<(u32, u32)>| -> R<IMFMediaType> {
        let t = super::sys::media_type()?;
        unsafe {
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            if let Some((w, h)) = size {
                t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
            }
        }
        Ok(t)
    };
    unsafe {
        if r.SetCurrentMediaType(idx, None, &make(Some((w, h)))?).is_err() {
            r.SetCurrentMediaType(idx, None, &make(None)?)?;
        }
    }
    current_size(r, idx)
}

/// Ausweichweg, wenn der Reader kein RGB liefert (fehlender Farbumwandler): Rohausgabe des
/// Decoders als NV12, umgerechnet wird dann mit `nv12_to_frame`
pub fn set_nv12(r: &IMFSourceReader, idx: u32) -> R<(u32, u32)> {
    let t = super::sys::media_type()?;
    unsafe {
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        r.SetCurrentMediaType(idx, None, &t)?;
    }
    current_size(r, idx)
}

/// NV12-Bild (Y-Ebene, darunter U/V verschränkt in halber Auflösung) nach RGB.
/// `alloc_h` ist die Höhe des Puffers (oft auf 16 aufgerundet, z. B. 1088), `show_h` die sichtbare.
pub fn nv12_to_frame(s: &IMFSample, w: u32, alloc_h: u32, show_h: u32) -> R<Frame> {
    let (w, ah) = (w as usize, alloc_h as usize);
    let h = (show_h as usize).clamp(1, ah);
    let mut px = vec![0u32; w * h];
    let conv = |data: &[u8], pitch: usize, px: &mut [u32]| {
        let uv0 = pitch * ah;
        for y in 0..h {
            let row = &data[y * pitch..y * pitch + w];
            let uv = &data[uv0 + (y / 2) * pitch..uv0 + (y / 2) * pitch + (w & !1)];
            for x in 0..w {
                let c = row[x] as i32 - 16;
                let i = (x & !1).min(uv.len().saturating_sub(2));
                let (d, e) = (uv[i] as i32 - 128, uv[i + 1] as i32 - 128);
                let r = ((298 * c + 409 * e + 128) >> 8).clamp(0, 255) as u32;
                let g = ((298 * c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u32;
                let b = ((298 * c + 516 * d + 128) >> 8).clamp(0, 255) as u32;
                px[y * w + x] = 0xFF00_0000 | r << 16 | g << 8 | b;
            }
        }
    };
    let fail = || windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL);
    unsafe {
        let buf = s.ConvertToContiguousBuffer()?;
        if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
            let (mut p, mut pitch) = (std::ptr::null_mut(), 0i32);
            b2.Lock2D(&mut p, &mut pitch)?;
            let ok = pitch as usize >= w && pitch > 0;
            if ok {
                let data = std::slice::from_raw_parts(p as *const u8, pitch as usize * ah * 3 / 2);
                conv(data, pitch as usize, &mut px);
            }
            b2.Unlock2D()?;
            if !ok {
                return Err(fail());
            }
        } else {
            let (mut p, mut max, mut len) = (std::ptr::null_mut(), 0u32, 0u32);
            buf.Lock(&mut p, Some(&mut max), Some(&mut len))?;
            let ok = len as usize >= w * ah * 3 / 2;
            if ok {
                conv(std::slice::from_raw_parts(p as *const u8, len as usize), w, &mut px);
            }
            buf.Unlock()?;
            if !ok {
                return Err(fail());
            }
        }
    }
    Ok(Frame { w: w as i32, h: h as i32, px })
}

pub fn current_size(r: &IMFSourceReader, idx: u32) -> R<(u32, u32)> {
    let t = unsafe { r.GetCurrentMediaType(idx) }?;
    u64_of(&t, &MF_MT_FRAME_SIZE).ok_or_else(|| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, tr!("Bildgröße unbekannt", "Frame size unknown")))
}

/// Gelesenes Paket
pub struct Read {
    pub t: i64,
    pub stream: u32,
    pub sample: Option<IMFSample>,
    pub end: bool,
    pub changed: bool,
}

pub fn read(r: &IMFSourceReader, stream: u32) -> R<Read> {
    let (mut idx, mut flags, mut t) = (0u32, 0u32, 0i64);
    let mut sample = None;
    unsafe { r.ReadSample(stream, 0, Some(&mut idx), Some(&mut flags), Some(&mut t), Some(&mut sample))? };
    Ok(Read {
        stream: idx,
        t,
        sample,
        end: flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0,
        changed: flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0,
    })
}

/// RGB32-Sample in ein Bild umwandeln
pub fn to_frame(s: &IMFSample, w: u32, h: u32) -> R<Frame> {
    let (w, h) = (w as usize, h as usize);
    let mut px = vec![0u32; w * h];
    unsafe {
        let buf = s.ConvertToContiguousBuffer()?;
        if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
            let (mut p, mut pitch) = (std::ptr::null_mut(), 0i32);
            b2.Lock2D(&mut p, &mut pitch)?;
            for y in 0..h {
                let row = p.offset(y as isize * pitch as isize) as *const u32;
                let dst = &mut px[y * w..(y + 1) * w];
                for (x, d) in dst.iter_mut().enumerate() {
                    *d = *row.add(x) | 0xFF00_0000;
                }
            }
            b2.Unlock2D()?;
        } else {
            let (mut p, mut max, mut len) = (std::ptr::null_mut(), 0u32, 0u32);
            buf.Lock(&mut p, Some(&mut max), Some(&mut len))?;
            let n = (len as usize / 4).min(w * h);
            let src = std::slice::from_raw_parts(p as *const u32, n);
            for (d, s) in px.iter_mut().zip(src) {
                *d = *s | 0xFF00_0000;
            }
            buf.Unlock()?;
        }
    }
    Ok(Frame { w: w as i32, h: h as i32, px })
}

pub fn sample_dur(s: &IMFSample) -> i64 {
    unsafe { s.GetSampleDuration() }.unwrap_or(0)
}

/// Vorschaubilder gleichmäßig über den Clip verteilt (eigener Reader, im Hintergrund)
pub fn thumbnails(path: &str, n: usize, th: u32, out: &std::sync::Mutex<Vec<Option<Arc<Frame>>>>, stop: &std::sync::atomic::AtomicBool) -> R<()> {
    let r = open(path, true)?;
    let st = streams(&r);
    let Some(v) = st.video else { return Ok(()) };
    unsafe {
        r.SetStreamSelection(ANY_STREAM /* = alle */, false).ok();
        r.SetStreamSelection(v, true)?;
    }
    let (sw, sh, _) = video_format(&r, v);
    let tw = (th as f64 * sw.max(1) as f64 / sh.max(1) as f64) as u32;
    let (w, h) = set_rgb(&r, v, sw, sh, tw.max(2), th)?;
    let dur = duration(&r).max(1);
    for i in 0..n {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let t = (dur as f64 * (i as f64 + 0.5) / n as f64) as i64;
        seek(&r, t)?;
        loop {
            let rd = read(&r, v)?;
            if rd.end {
                break;
            }
            if let Some(s) = rd.sample {
                let f = to_frame(&s, w, h)?;
                if let Ok(mut o) = out.lock() {
                    if let Some(slot) = o.get_mut(i) {
                        *slot = Some(Arc::new(f));
                    }
                }
                break;
            }
        }
    }
    Ok(())
}

/// „1:05,40“
pub fn fmt_time(t: i64) -> String {
    let cs = (t.max(0) + SEC / 200) / (SEC / 100);
    format!("{}:{:02},{:02}", cs / 6000, (cs / 100) % 60, cs % 100)
}

#[cfg(test)]
mod tests {
    #[test]
    fn times() {
        use super::*;
        assert_eq!(fmt_time(0), "0:00,00");
        assert_eq!(fmt_time(65 * SEC + SEC * 4 / 10), "1:05,40");
        assert_eq!(fmt_time(-5), "0:00,00");
    }
}
