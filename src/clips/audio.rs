//! Ton: Spielsound (nur der Ton des Spiels selbst – kein Discord, keine Musik nebenbei)
//! über die Prozess-Loopback-Aufnahme von Windows, Mikrofon optional. Beides wird auf
//! 48 kHz Stereo gemischt und mit dem AAC-Encoder von Windows kodiert.
//!
//! Der Ton läuft nach einer eigenen Uhr (dieselbe wie das Bild): Liefert eine Quelle gerade
//! nichts, wird Stille eingesetzt – so bleiben Bild und Ton synchron.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use windows::core::{implement, Interface, Ref};
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};

use crate::clips::recorder::{now_100ns, Ctl};
use crate::clips::ring::{AudioInfo, Pkt, Ring, SEC};

const RATE: u32 = 48_000;
const CH: usize = 2;
/// höchstens so viel Ton je Quelle zwischenspeichern (0,25 s), sonst Älteres verwerfen
const MAX_FIFO: usize = RATE as usize / 4 * CH;
/// Ton wird mit dieser Verzögerung gemischt, damit späte Pakete noch ankommen
const LAG: i64 = SEC / 10;

pub fn run(pid: u32, game: bool, mic: Option<String>, ring: Arc<Mutex<Ring>>, ctl: Arc<Ctl>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    if let Err(e) = record(pid, game, mic.as_deref(), &ring, &ctl) {
        ctl.fail(&trf!("Ton: {e}", "Audio: {e}"));
    }
    unsafe { CoUninitialize() };
}

fn wave_format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: CH as u16,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * 4,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Done(isize);

impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(&self, _op: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        unsafe { SetEvent(HANDLE(self.0 as *mut _)) }
    }
}

/// Nur den Ton eines Prozesses (und seiner Unterprozesse) aufnehmen – ab Windows 10 2004
fn game_client(pid: u32) -> windows::core::Result<IAudioClient> {
    #[repr(C)]
    struct Params {
        kind: u32,
        pid: u32,
        mode: u32,
    }
    #[repr(C)]
    struct RawBlobVariant {
        vt: u16,
        r: [u16; 3],
        size: u32,
        data: *const u8,
    }
    unsafe {
        let params = Params { kind: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK.0 as u32, pid, mode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE.0 as u32 };
        let raw = RawBlobVariant { vt: 65 /* VT_BLOB */, r: [0; 3], size: std::mem::size_of::<Params>() as u32, data: &params as *const Params as *const u8 };
        // nur geliehen: darf nicht freigegeben werden (ManuallyDrop)
        const _: () = assert!(std::mem::size_of::<PROPVARIANT>() == std::mem::size_of::<RawBlobVariant>());
        let pv = ManuallyDrop::new(std::mem::transmute_copy::<RawBlobVariant, PROPVARIANT>(&raw));
        let event = CreateEventW(None, false, false, None)?;
        let handler: IActivateAudioInterfaceCompletionHandler = Done(event.0 as isize).into();
        let op = crate::clips::sys::activate_audio(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, &*pv as *const PROPVARIANT, &handler)?;
        let wait = WaitForSingleObject(event, 5000);
        let _ = CloseHandle(event);
        if wait != WAIT_OBJECT_0 {
            return Err(windows::core::Error::new(E_FAIL, "Spielton: keine Antwort"));
        }
        let mut hr = windows::core::HRESULT(0);
        let mut unk = None;
        op.GetActivateResult(&mut hr, &mut unk)?;
        hr.ok()?;
        let client: IAudioClient = unk.ok_or_else(|| windows::core::Error::new(E_FAIL, "Spielton"))?.cast()?;
        let wf = wave_format();
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, 2_000_000, 0, &wf, None)?;
        Ok(client)
    }
}

/// Mikrofon: gewähltes Gerät, sonst (oder wenn es fehlt) der Windows-Standard
fn mic_client(id: &str) -> windows::core::Result<IAudioClient> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let chosen = if id.is_empty() {
            None
        } else {
            let w = crate::util::wide(id);
            en.GetDevice(windows::core::PCWSTR(w.as_ptr())).ok()
        };
        let dev = match chosen {
            Some(d) => d,
            None => en.GetDefaultAudioEndpoint(eCapture, eCommunications).or_else(|_| en.GetDefaultAudioEndpoint(eCapture, eConsole))?,
        };
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
        let wf = wave_format();
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, 2_000_000, 0, &wf, None)?;
        Ok(client)
    }
}

struct Source {
    cap: IAudioCaptureClient,
    client: IAudioClient,
    fifo: VecDeque<i16>,
}

impl Source {
    fn new(client: IAudioClient) -> windows::core::Result<Source> {
        unsafe {
            let cap: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Source { cap, client, fifo: VecDeque::new() })
        }
    }

    fn read(&mut self) -> windows::core::Result<()> {
        unsafe {
            loop {
                let n = self.cap.GetNextPacketSize()?;
                if n == 0 {
                    return Ok(());
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let count = frames as usize * CH;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    self.fifo.extend(std::iter::repeat_n(0, count));
                } else {
                    let s = std::slice::from_raw_parts(data as *const i16, count);
                    self.fifo.extend(s.iter().copied());
                }
                self.cap.ReleaseBuffer(frames)?;
                if self.fifo.len() > MAX_FIFO {
                    let drop_n = self.fifo.len() - MAX_FIFO;
                    self.fifo.drain(..drop_n);
                }
            }
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// Zwei Quellen mischen, mit Begrenzung statt Übersteuern
pub fn mix_into(out: &mut [i16], src: &mut VecDeque<i16>) {
    for o in out.iter_mut() {
        let Some(v) = src.pop_front() else { break };
        *o = (*o as i32 + v as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    }
}

struct Aac {
    mft: IMFTransform,
    out_size: u32,
}

fn aac_encoder() -> windows::core::Result<(Aac, AudioInfo)> {
    unsafe {
        let mft: IMFTransform = CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER)?;
        let bytes_per_sec = 24_000; // 192 kbit/s
        let out = crate::clips::sys::media_type()?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CH as u32)?;
        out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_sec)?;
        out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
        mft.SetOutputType(0, &out, 0)?;
        let inp = crate::clips::sys::media_type()?;
        inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        inp.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        inp.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        inp.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        inp.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CH as u32)?;
        inp.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        inp.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE * 4)?;
        mft.SetInputType(0, &inp, 0)?;
        let cur = mft.GetOutputCurrentType(0)?;
        let mut user = vec![0u8; 64];
        let mut n = 0u32;
        if cur.GetBlob(&MF_MT_USER_DATA, &mut user, Some(&mut n)).is_ok() {
            user.truncate(n as usize);
        } else {
            user.clear();
        }
        let out_size = mft.GetOutputStreamInfo(0)?.cbSize.max(8192);
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok((Aac { mft, out_size }, AudioInfo { user_data: user, bytes_per_sec }))
    }
}

impl Aac {
    fn encode(&self, pcm: &[i16], t: i64, ring: &Mutex<Ring>) -> windows::core::Result<()> {
        unsafe {
            let bytes = pcm.len() * 2;
            let buf = crate::clips::sys::memory_buffer(bytes as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, p, bytes);
            buf.Unlock()?;
            buf.SetCurrentLength(bytes as u32)?;
            let s = crate::clips::sys::sample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(t)?;
            s.SetSampleDuration((pcm.len() / CH) as i64 * SEC / RATE as i64)?;
            self.mft.ProcessInput(0, &s, 0)?;
            loop {
                let os = crate::clips::sys::sample()?;
                let ob = crate::clips::sys::memory_buffer(self.out_size)?;
                os.AddBuffer(&ob)?;
                let mut out = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(Some(os)), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
                let mut st = 0u32;
                let r = self.mft.ProcessOutput(0, &mut out, &mut st);
                let sample = ManuallyDrop::take(&mut out[0].pSample);
                drop(ManuallyDrop::take(&mut out[0].pEvents));
                match r {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(e) => return Err(e),
                }
                let Some(s) = sample else { return Ok(()) };
                let data = crate::clips::video::sample_bytes(&s)?;
                if data.is_empty() {
                    continue;
                }
                let t = s.GetSampleTime().unwrap_or(t);
                let dur = s.GetSampleDuration().unwrap_or(1024 * SEC / RATE as i64);
                if let Ok(mut r) = ring.lock() {
                    r.push_audio(Pkt { t, dur, key: true, data: Arc::new(data) });
                }
            }
        }
    }
}

fn record(pid: u32, game: bool, mic: Option<&str>, ring: &Mutex<Ring>, ctl: &Ctl) -> windows::core::Result<()> {
    let mut sources = Vec::new();
    if game {
        match game_client(pid).and_then(Source::new) {
            Ok(s) => sources.push(s),
            Err(e) => ctl.fail(&trf!("Spielton nicht verfügbar: {e}", "Game audio not available: {e}")),
        }
    }
    if let Some(id) = mic {
        match mic_client(id).and_then(Source::new) {
            Ok(s) => sources.push(s),
            Err(e) => ctl.fail(&trf!("Mikrofon nicht verfügbar: {e}", "Microphone not available: {e}")),
        }
    }
    if sources.is_empty() {
        return Ok(());
    }
    let (aac, info) = aac_encoder()?;
    if let Ok(mut r) = ring.lock() {
        r.ainfo = Some(info);
    }
    // Ton-Zeitleiste in Frames ab Aufnahmestart
    let mut produced: i64 = now_100ns(ctl.base).max(0) * RATE as i64 / SEC;
    while !ctl.stop.load(Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(10));
        for s in &mut sources {
            s.read()?;
        }
        let target = (now_100ns(ctl.base) - LAG).max(0) * RATE as i64 / SEC;
        if target - produced > RATE as i64 {
            produced = target - RATE as i64 / 10; // nach einem Hänger nicht endlos aufholen
        }
        while target - produced >= 480 {
            let n = (target - produced).min(1024) as usize;
            let mut pcm = vec![0i16; n * CH];
            for s in &mut sources {
                mix_into(&mut pcm, &mut s.fifo);
            }
            let t = produced * SEC / RATE as i64;
            aac.encode(&pcm, t, ring)?;
            produced += n as i64;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixing_clamps() {
        let mut out = vec![30000i16, -30000, 5, 0];
        let mut src: VecDeque<i16> = [10000, -10000, 5].into_iter().collect();
        mix_into(&mut out, &mut src);
        assert_eq!(out, vec![32767, -32768, 10, 0]);
        assert!(src.is_empty());
    }
}
