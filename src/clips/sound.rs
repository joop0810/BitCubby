//! Kurze, dezente Töne beim Speichern („Pling“) bzw. bei einem Fehler (tiefer).
//! Erzeugt beim ersten Gebrauch im Speicher, abgespielt über `PlaySound` aus winmm.dll –
//! die DLL wird erst zur Laufzeit und nur aus System32 geladen.
//! Im Clip landet der Ton nicht: aufgenommen wird nur der Ton des Spiels.

use std::sync::OnceLock;

const RATE: u32 = 44_100;

/// 0 = aus, 1 = dezent (eigener Ton), 2 = Windows-Standardton
pub fn play(kind: u8, ok: bool) {
    match kind {
        1 => {
            static OK: OnceLock<Vec<u8>> = OnceLock::new();
            static BAD: OnceLock<Vec<u8>> = OnceLock::new();
            let w = if ok {
                OK.get_or_init(|| wav(&[(1318.5, 0.055), (1760.0, 0.11)], 0.22))
            } else {
                BAD.get_or_init(|| wav(&[(440.0, 0.09), (311.1, 0.16)], 0.22))
            };
            play_memory(w);
        }
        2 => unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{MB_ICONHAND, MB_OK};
            let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(if ok { MB_OK } else { MB_ICONHAND });
        },
        _ => {}
    }
}

fn play_memory(w: &'static [u8]) {
    // SND_MEMORY | SND_ASYNC | SND_NODEFAULT
    const FLAGS: u32 = 0x0004 | 0x0001 | 0x0002;
    let Some(f) = crate::shell::sys32("winmm.dll", c"PlaySoundW") else { return };
    unsafe {
        let f: unsafe extern "system" fn(*const u8, *mut std::ffi::c_void, u32) -> i32 = std::mem::transmute(f);
        f(w.as_ptr(), std::ptr::null_mut(), FLAGS);
    }
}

/// Mono-WAV (16 Bit) aus Sinustönen mit weichem Ein- und Ausklingen
pub fn wav(notes: &[(f32, f32)], vol: f32) -> Vec<u8> {
    let mut pcm: Vec<i16> = Vec::new();
    for &(freq, dur) in notes {
        let n = (dur * RATE as f32) as usize;
        let attack = (0.004 * RATE as f32) as usize;
        for i in 0..n {
            let t = i as f32 / RATE as f32;
            let env = if i < attack { i as f32 / attack as f32 } else { (-(t - 0.004) * 9.0 / dur).exp() };
            let v = (t * freq * std::f32::consts::TAU).sin() * env * vol;
            pcm.push((v.clamp(-1.0, 1.0) * i16::MAX as f32) as i16);
        }
    }
    let data = (pcm.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn wav_header() {
        let w = super::wav(&[(1000.0, 0.1)], 0.2);
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(w.len(), 44 + 4410 * 2);
        assert_eq!(u32::from_le_bytes(w[40..44].try_into().unwrap()), 4410 * 2);
        let peak = w[44..].chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs()).max().unwrap();
        assert!(peak > 3000 && peak < 7500, "{peak}");
    }
}
