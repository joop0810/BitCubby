//! Bild: Desktop-Duplizierung (DXGI) des Monitors mit dem Spiel → Farbumwandlung auf der
//! Grafikkarte (D3D11-Videoprozessor, BGRA → NV12, ggf. verkleinert) → Hardware-Encoder
//! der Grafikkarte (H.264 über Media Foundation). Die Bilder verlassen die Grafikkarte nicht,
//! bis sie kodiert sind – deshalb kostet die Aufnahme kaum Leistung.
//!
//! Kein Einschleusen in das Spiel, kein Overlay, kein Hook: nur offizielle Windows-Schnittstellen.

use std::mem::ManuallyDrop;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use windows::core::{Interface, GUID};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE};
use windows::Win32::System::Variant::VARIANT;

use crate::clips::config::Config;
use crate::clips::recorder::{now_100ns, Ctl};
use crate::clips::ring::{Pkt, Ring, VideoInfo, SEC};

const POOL: usize = 8;
const TIMER_ALL_ACCESS: u32 = 0x1F0003;

pub fn run(monitor: isize, cfg: Config, ring: Arc<Mutex<Ring>>, ctl: Arc<Ctl>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    if let Err(e) = capture(monitor, cfg, &ring, &ctl) {
        ctl.fail(&trf!("Bild: {e}", "Video: {e}"));
    }
    unsafe { CoUninitialize() };
}

struct Out {
    adapter: IDXGIAdapter1,
    output: IDXGIOutput,
}

fn find_output(monitor: isize) -> windows::core::Result<Out> {
    unsafe {
        let f: IDXGIFactory1 = crate::clips::sys::dxgi_factory()?;
        let mut a = 0;
        while let Ok(adapter) = f.EnumAdapters1(a) {
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                let d = output.GetDesc()?;
                if d.Monitor.0 as isize == monitor {
                    return Ok(Out { adapter, output });
                }
                o += 1;
            }
            a += 1;
        }
    }
    Err(windows::core::Error::new(E_FAIL, tr!("Monitor nicht gefunden", "Monitor not found")))
}

fn duplicate(output: &IDXGIOutput, dev: &ID3D11Device) -> windows::core::Result<IDXGIOutputDuplication> {
    unsafe {
        // Output5 lässt Windows HDR-Bilder für uns in normales BGRA umwandeln
        if let Ok(o5) = output.cast::<IDXGIOutput5>() {
            if let Ok(d) = o5.DuplicateOutput1(dev, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) {
                return Ok(d);
            }
        }
        output.cast::<IDXGIOutput1>()?.DuplicateOutput(dev)
    }
}

/// Zielgröße: höchstens `max_h` hoch, Breite höchstens 4096 (Grenze vieler H.264-Encoder), gerade Werte
pub fn target_size(w: u32, h: u32, max_h: u32) -> (u32, u32) {
    let (mut tw, mut th) = (w as u64, h as u64);
    if max_h > 0 && th > max_h as u64 {
        tw = tw * max_h as u64 / th;
        th = max_h as u64;
    }
    if tw > 4096 {
        th = th * 4096 / tw;
        tw = 4096;
    }
    ((tw as u32 & !1).max(2), (th as u32 & !1).max(2))
}

fn texture(dev: &ID3D11Device, w: u32, h: u32, fmt: DXGI_FORMAT, bind: u32) -> windows::core::Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: fmt,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut t = None;
    unsafe { dev.CreateTexture2D(&desc, None, Some(&mut t))? };
    t.ok_or_else(|| windows::core::Error::new(E_FAIL, "Textur"))
}

struct Encoder {
    mft: IMFTransform,
    events: IMFMediaEventGenerator,
    provides: bool,
    out_size: u32,
    need: u32,
    name: String,
}

fn set_u64(t: &IMFMediaType, key: &GUID, hi: u32, lo: u32) -> windows::core::Result<()> {
    unsafe { t.SetUINT64(key, ((hi as u64) << 32) | lo as u64) }
}

fn video_type(sub: &GUID, w: u32, h: u32, fps: u32) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let t = crate::clips::sys::media_type()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, sub)?;
        set_u64(&t, &MF_MT_FRAME_SIZE, w, h)?;
        set_u64(&t, &MF_MT_FRAME_RATE, fps, 1)?;
        set_u64(&t, &MF_MT_PIXEL_ASPECT_RATIO, 1, 1)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(t)
    }
}

/// Hardware-H.264-Encoder der Grafikkarte, auf der das Bild liegt
fn find_encoder(luid: &LUID) -> windows::core::Result<(IMFTransform, String)> {
    unsafe {
        let info = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        let attrs = crate::clips::sys::attributes(1)?;
        let luid_bytes: [u8; 8] = std::mem::transmute(*luid);
        attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, &luid_bytes)?;
        let flags = (MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER).0 as u32;
        let mut list = crate::clips::sys::enum_encoders(MFT_CATEGORY_VIDEO_ENCODER, flags, &info, Some(&attrs)).unwrap_or_default();
        if list.is_empty() {
            list = crate::clips::sys::enum_encoders(MFT_CATEGORY_VIDEO_ENCODER, flags, &info, None)?;
        }
        let first = list.into_iter().next().ok_or_else(|| windows::core::Error::new(E_FAIL, tr!("Kein Hardware-Encoder gefunden (Grafiktreiber aktuell?)", "No hardware encoder found (graphics driver up to date?)")))?;
        // Name des Encoders fürs Protokoll
        let mut name = String::new();
        if let Ok(n) = first.GetStringLength(&MFT_FRIENDLY_NAME_Attribute) {
            if n > 0 && n < 512 {
                let mut buf = vec![0u16; n as usize + 1];
                if first.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, None).is_ok() {
                    name = String::from_utf16_lossy(&buf[..n as usize]);
                }
            }
        }
        Ok((first.ActivateObject::<IMFTransform>()?, name))
    }
}

fn codec_set(api: &ICodecAPI, key: &GUID, v: VARIANT) {
    unsafe {
        let _ = api.SetValue(key, &v);
    }
}

fn setup_encoder(dev: &ID3D11Device, luid: &LUID, w: u32, h: u32, fps: u32, bitrate: u32) -> windows::core::Result<Encoder> {
    unsafe {
        let (mft, name) = find_encoder(luid)?;
        let attrs = mft.GetAttributes()?;
        attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);

        let (token, mgr) = crate::clips::sys::dxgi_device_manager()?;
        mgr.ResetDevice(dev, token)?;
        mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize)?;

        if let Ok(api) = mft.cast::<ICodecAPI>() {
            codec_set(&api, &CODECAPI_AVEncCommonRateControlMode, VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32));
            codec_set(&api, &CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(bitrate));
            // ein Schlüsselbild pro Sekunde: Clips lassen sich sekundengenau schneiden
            codec_set(&api, &CODECAPI_AVEncMPVGOPSize, VARIANT::from(fps));
            // keine B-Bilder: einfache Zeitstempel, geringe Verzögerung
            codec_set(&api, &CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
            codec_set(&api, &CODECAPI_AVLowLatencyMode, VARIANT::from(true));
        }

        let out = video_type(&MFVideoFormat_H264, w, h, fps)?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        mft.SetOutputType(0, &out, 0)?;
        let inp = video_type(&MFVideoFormat_NV12, w, h, fps)?;
        mft.SetInputType(0, &inp, 0)?;

        let info = mft.GetOutputStreamInfo(0)?;
        let provides = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
        mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        let events = mft.cast::<IMFMediaEventGenerator>()?;
        Ok(Encoder { mft, events, provides, out_size: info.cbSize.max(1 << 20), need: 0, name })
    }
}

fn seq_header(mft: &IMFTransform) -> Vec<u8> {
    unsafe {
        let Ok(t) = mft.GetOutputCurrentType(0) else { return Vec::new() };
        let Ok(n) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else { return Vec::new() };
        if n == 0 || n > 4096 {
            return Vec::new();
        }
        let mut b = vec![0u8; n as usize];
        let mut got = 0u32;
        if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut b, Some(&mut got)).is_err() {
            return Vec::new();
        }
        b.truncate(got as usize);
        b
    }
}

pub fn sample_bytes(s: &IMFSample) -> windows::core::Result<Vec<u8>> {
    unsafe {
        let buf = s.ConvertToContiguousBuffer()?;
        let mut p = std::ptr::null_mut();
        let mut len = 0u32;
        buf.Lock(&mut p, None, Some(&mut len))?;
        let v = std::slice::from_raw_parts(p, len as usize).to_vec();
        buf.Unlock()?;
        Ok(v)
    }
}

/// Fertige Bilder abholen und in den Ringpuffer legen
fn pull_output(enc: &Encoder, ring: &Mutex<Ring>, info: &mut VideoInfo) -> windows::core::Result<()> {
    unsafe {
        let own = if enc.provides {
            None
        } else {
            let s = crate::clips::sys::sample()?;
            let b = crate::clips::sys::memory_buffer(enc.out_size)?;
            s.AddBuffer(&b)?;
            Some(s)
        };
        let mut out = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(own), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
        let mut status = 0u32;
        let r = enc.mft.ProcessOutput(0, &mut out, &mut status);
        let sample = ManuallyDrop::take(&mut out[0].pSample);
        drop(ManuallyDrop::take(&mut out[0].pEvents));
        match r {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                let t = enc.mft.GetOutputAvailableType(0, 0)?;
                enc.mft.SetOutputType(0, &t, 0)?;
                info.seq = seq_header(&enc.mft);
                return Ok(());
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
            Err(e) => return Err(e),
        }
        let Some(s) = sample else { return Ok(()) };
        let t = s.GetSampleTime().unwrap_or(0);
        let dur = s.GetSampleDuration().unwrap_or(SEC / info.fps.max(1) as i64);
        let key = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
        let data = sample_bytes(&s)?;
        if info.seq.is_empty() {
            info.seq = seq_header(&enc.mft);
        }
        if let Ok(mut r) = ring.lock() {
            if r.vinfo.is_none() {
                r.vinfo = Some(info.clone());
            } else if let Some(old) = r.set_vinfo(info) {
                crate::clips::log::log(&format!("Bildformat geändert ({}×{} → {}×{}): Puffer neu begonnen", old.w, old.h, info.w, info.h));
            }
            r.push_video(Pkt { t, dur, key, data: Arc::new(data) });
        }
        Ok(())
    }
}

/// Grafikkarte, Treiber und Encoder ins Protokoll – damit sich Fehler einer Karte zuordnen lassen
fn log_hardware(adapter: &IDXGIAdapter1, encoder: &str, w: u32, h: u32, fps: u32) {
    unsafe {
        let gpu = adapter.GetDesc1().map(|d| {
            let n = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
            String::from_utf16_lossy(&d.Description[..n])
        });
        let driver = adapter.CheckInterfaceSupport(&IDXGIDevice::IID).map(|v| {
            let v = v as u64;
            format!("{}.{}.{}.{}", v >> 48, (v >> 32) & 0xffff, (v >> 16) & 0xffff, v & 0xffff)
        });
        crate::clips::log::log(&format!(
            "Aufnahme: {} (Treiber {}), Encoder „{}“, {w}×{h} @ {fps} fps",
            gpu.as_deref().unwrap_or("?"),
            driver.as_deref().unwrap_or("?"),
            if encoder.is_empty() { "?" } else { encoder }
        ));
    }
}

fn capture(monitor: isize, cfg: Config, ring: &Mutex<Ring>, ctl: &Ctl) -> windows::core::Result<()> {
    unsafe {
        let out = find_output(monitor)?;
        let luid = out.adapter.GetDesc1()?.AdapterLuid;
        let adapter: IDXGIAdapter = out.adapter.cast()?;
        let (dev, ctx) = crate::clips::sys::d3d11_device(
            &adapter,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            &[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0],
        )?;
        if let Ok(mt) = ctx.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }

        let mut dup = duplicate(&out.output, &dev)?;
        let dd = dup.GetDesc();
        let (sw, sh) = (dd.ModeDesc.Width, dd.ModeDesc.Height);
        let (tw, th) = target_size(sw, sh, cfg.max_h);
        let fps = cfg.fps;
        let bitrate = cfg.bitrate(tw, th);

        // Videoprozessor: BGRA (Bildschirm) → NV12 (Encoder), dabei ggf. verkleinern
        let vdev: ID3D11VideoDevice = dev.cast()?;
        let vctx: ID3D11VideoContext = ctx.cast()?;
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL { Numerator: fps, Denominator: 1 },
            InputWidth: sw,
            InputHeight: sh,
            OutputFrameRate: DXGI_RATIONAL { Numerator: fps, Denominator: 1 },
            OutputWidth: tw,
            OutputHeight: th,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let venum = vdev.CreateVideoProcessorEnumerator(&content)?;
        let vp = vdev.CreateVideoProcessor(&venum, 0)?;
        // Eingang: volles RGB; Ausgang: BT.709 mit begrenztem Bereich (Standard für Videos)
        vctx.VideoProcessorSetStreamColorSpace(&vp, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 });
        vctx.VideoProcessorSetOutputColorSpace(&vp, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 4 | 16 });
        vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);

        let latest = texture(&dev, sw, sh, DXGI_FORMAT_B8G8R8A8_UNORM, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
        let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
        };
        let mut in_view = None;
        vdev.CreateVideoProcessorInputView(&latest, &venum, &in_desc, Some(&mut in_view))?;
        let in_view = in_view.ok_or_else(|| windows::core::Error::new(E_FAIL, "Eingangsansicht"))?;
        let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
        };
        let mut pool = Vec::new();
        for _ in 0..POOL {
            let t = texture(&dev, tw, th, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET.0 as u32)?;
            let mut v = None;
            vdev.CreateVideoProcessorOutputView(&t, &venum, &out_desc, Some(&mut v))?;
            pool.push((t, v.ok_or_else(|| windows::core::Error::new(E_FAIL, "Ausgangsansicht"))?));
        }

        let mut enc = setup_encoder(&dev, &luid, tw, th, fps, bitrate)?;
        let mut info = VideoInfo { w: tw, h: th, fps, bitrate, seq: Vec::new() };
        log_hardware(&out.adapter, &enc.name, tw, th, fps);

        // Takt: hochauflösender Timer, ein Bild pro Intervall
        let timer = CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS)?;
        let frame = SEC / fps as i64;
        let mut next = now_100ns(ctl.base) + frame;
        let mut have_frame = false;
        let mut slot = 0usize;

        while !ctl.stop.load(Ordering::Relaxed) && !ctl.video_stop.load(Ordering::Relaxed) {
            let now = now_100ns(ctl.base);
            if next > now {
                let due = -(next - now);
                if SetWaitableTimer(timer, &due, 0, None, None, false).is_ok() {
                    WaitForSingleObject(timer, INFINITE);
                }
            } else if now - next > 4 * frame {
                next = now; // zu weit zurück (z. B. nach einer Pause): nicht aufholen
            }
            let t = next;
            next += frame;

            // neues Bild vom Bildschirm holen (falls es eins gibt)
            let mut fi = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            match dup.AcquireNextFrame(0, &mut fi, &mut res) {
                Ok(()) => {
                    if let Some(r) = res {
                        if fi.LastPresentTime != 0 || !have_frame {
                            if let Ok(tex) = r.cast::<ID3D11Texture2D>() {
                                let mut d = D3D11_TEXTURE2D_DESC::default();
                                tex.GetDesc(&mut d);
                                if d.Width == sw && d.Height == sh {
                                    ctx.CopyResource(&latest, &tex);
                                    have_frame = true;
                                }
                            }
                        }
                    }
                    let _ = dup.ReleaseFrame();
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {}
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    // Auflösungswechsel, UAC, Sperrbildschirm …: neu verbinden
                    drop(dup);
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    dup = match duplicate(&out.output, &dev) {
                        Ok(d) => d,
                        Err(_) => {
                            // z. B. Sperrbildschirm: Aufnahme gleich neu starten lassen
                            ctl.restart.store(true, Ordering::Relaxed);
                            break;
                        }
                    };
                    let d2 = dup.GetDesc();
                    if d2.ModeDesc.Width != sw || d2.ModeDesc.Height != sh {
                        ctl.restart.store(true, Ordering::Relaxed);
                        break;
                    }
                    continue;
                }
                Err(e) => return Err(e),
            }

            // Encoder-Ereignisse abarbeiten (ohne zu warten)
            loop {
                match enc.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(ev) => match ev.GetType()? {
                        x if x == METransformNeedInput.0 as u32 => enc.need += 1,
                        x if x == METransformHaveOutput.0 as u32 => pull_output(&enc, ring, &mut info)?,
                        _ => {}
                    },
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                    Err(e) => return Err(e),
                }
            }

            // Spiel nicht im Vordergrund (Alt+Tab): nichts vom Desktop aufnehmen
            if !have_frame || !ctl.active.load(Ordering::Relaxed) || enc.need == 0 {
                continue;
            }
            let (nv12, view) = &pool[slot];
            slot = (slot + 1) % POOL;
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: std::ptr::null_mut(),
                pInputSurface: ManuallyDrop::new(Some(in_view.clone())),
                ppFutureSurfaces: std::ptr::null_mut(),
                ppPastSurfacesRight: std::ptr::null_mut(),
                pInputSurfaceRight: ManuallyDrop::new(None),
                ppFutureSurfacesRight: std::ptr::null_mut(),
            };
            let mut streams = [stream];
            let blt = vctx.VideoProcessorBlt(&vp, view, 0, &streams);
            drop(ManuallyDrop::take(&mut streams[0].pInputSurface));
            blt?;

            let buf = crate::clips::sys::dxgi_surface_buffer(nv12)?;
            if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
                if let Ok(len) = b2.GetContiguousLength() {
                    let _ = buf.SetCurrentLength(len);
                }
            }
            let s = crate::clips::sys::sample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(t)?;
            s.SetSampleDuration(frame)?;
            enc.mft.ProcessInput(0, &s, 0)?;
            enc.need -= 1;
        }
        let _ = CloseHandle(timer);
        let _ = enc.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
        let _ = enc.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::target_size;

    #[test]
    fn sizes() {
        assert_eq!(target_size(1920, 1080, 1080), (1920, 1080));
        assert_eq!(target_size(2560, 1440, 1080), (1920, 1080));
        assert_eq!(target_size(3840, 2160, 0), (3840, 2160));
        assert_eq!(target_size(5120, 1440, 0), (4096, 1152));
        assert_eq!(target_size(3440, 1440, 1080), (2580, 1080));
        assert_eq!(target_size(1366, 768, 720), (1280, 720));
    }
}
