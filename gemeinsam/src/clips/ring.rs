//! Ringpuffer: die letzten Sekunden als fertig kodierte Pakete im Arbeitsspeicher.
//! Nichts davon landet auf der Platte, bis du einen Clip speicherst.

use std::collections::VecDeque;
use std::sync::Arc;

/// Zeit in 100-ns-Einheiten (wie Media Foundation)
pub const SEC: i64 = 10_000_000;
/// Obergrenze, egal wie hoch Auflösung und Qualität sind
pub const MAX_BYTES: usize = 1_536 << 20;

#[derive(Clone, Debug)]
pub struct Pkt {
    pub t: i64,
    pub dur: i64,
    pub key: bool,
    pub data: Arc<Vec<u8>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoInfo {
    pub w: u32,
    pub h: u32,
    pub fps: u32,
    pub bitrate: u32,
    /// SPS/PPS des Encoders, falls er sie getrennt liefert
    pub seq: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioInfo {
    /// AudioSpecificConfig-Daten des AAC-Encoders
    pub user_data: Vec<u8>,
    pub bytes_per_sec: u32,
}

#[derive(Default)]
pub struct Ring {
    pub video: VecDeque<Pkt>,
    pub audio: VecDeque<Pkt>,
    pub vinfo: Option<VideoInfo>,
    pub ainfo: Option<AudioInfo>,
    /// gewünschte Clip-Länge
    pub keep: i64,
    pub game: String,
    bytes: usize,
}

pub struct Clip {
    pub video: Vec<Pkt>,
    pub audio: Vec<Pkt>,
    pub vinfo: VideoInfo,
    pub ainfo: Option<AudioInfo>,
    pub game: String,
}

impl Ring {
    pub fn new(keep_secs: u32, game: &str) -> Ring {
        Ring { keep: keep_secs as i64 * SEC, game: game.into(), ..Ring::default() }
    }

    /// Bildformat setzen. Passt es nicht zu den Bildern im Puffer (andere Auflösung, Bildrate
    /// oder Kodierung), werden die alten Bilder verworfen – gemischt ergäbe das eine kaputte MP4.
    /// Liefert `Some(alte Info)`, wenn verworfen wurde.
    pub fn set_vinfo(&mut self, info: &VideoInfo) -> Option<VideoInfo> {
        let old = self.vinfo.as_ref()?;
        if old == info {
            return None;
        }
        let same_format = old.w == info.w && old.h == info.h && old.fps == info.fps && old.bitrate == info.bitrate;
        // Kodier-Daten kamen erst nach dem ersten Bild (gleiche Sitzung): nichts verwerfen
        if same_format && (old.seq.is_empty() || old.seq == info.seq) {
            self.vinfo = Some(info.clone());
            return None;
        }
        let old = self.vinfo.replace(info.clone());
        for p in self.video.drain(..) {
            self.bytes -= p.data.len();
        }
        old
    }

    pub fn push_video(&mut self, p: Pkt) {
        self.bytes += p.data.len();
        self.video.push_back(p);
        self.trim();
    }

    pub fn push_audio(&mut self, p: Pkt) {
        self.bytes += p.data.len();
        self.audio.push_back(p);
        self.trim();
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Wie viele Sekunden Bild liegen im Puffer (höchstens die Clip-Länge)?
    pub fn buffered_secs(&self) -> u32 {
        match (self.video.front(), self.video.back()) {
            (Some(a), Some(b)) => ((b.t + b.dur - a.t).min(self.keep) / SEC).max(0) as u32,
            _ => 0,
        }
    }

    fn trim(&mut self) {
        let newest = self.video.back().map_or(i64::MIN, |p| p.t).max(self.audio.back().map_or(i64::MIN, |p| p.t));
        if newest == i64::MIN {
            return;
        }
        // 2 s Reserve, damit vor dem Startpunkt noch ein Schlüsselbild liegt
        let limit = newest - self.keep - 2 * SEC;
        while let Some(f) = self.video.front() {
            if f.t < limit || self.bytes > MAX_BYTES {
                self.bytes -= f.data.len();
                self.video.pop_front();
            } else {
                break;
            }
        }
        while let Some(f) = self.audio.front() {
            if f.t < limit || (self.bytes > MAX_BYTES && self.video.is_empty()) {
                self.bytes -= f.data.len();
                self.audio.pop_front();
            } else {
                break;
            }
        }
    }

    /// Die letzten `keep` Sekunden, beginnend mit einem Schlüsselbild.
    pub fn snapshot(&self) -> Option<Clip> {
        let vinfo = self.vinfo.clone()?;
        let last = self.video.back()?;
        let end = last.t + last.dur;
        let want = end - self.keep;
        // letztes Schlüsselbild vor (oder genau am) Wunsch-Start, sonst das erste vorhandene
        let start = self
            .video
            .iter()
            .enumerate()
            .filter(|(_, p)| p.key && p.t <= want)
            .map(|(i, _)| i)
            .next_back()
            .or_else(|| self.video.iter().position(|p| p.key))?;
        let video: Vec<Pkt> = self.video.iter().skip(start).cloned().collect();
        let t0 = video[0].t;
        let audio = self.audio.iter().filter(|p| p.t >= t0 && p.t < end).cloned().collect();
        Some(Clip { video, audio, vinfo, ainfo: self.ainfo.clone(), game: self.game.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pk(t: i64, key: bool) -> Pkt {
        Pkt { t, dur: SEC / 10, key, data: Arc::new(vec![0; 100]) }
    }

    #[test]
    fn format_change_keeps_or_clears() {
        let hd = VideoInfo { w: 1920, h: 1080, fps: 60, bitrate: 1, seq: vec![1, 2] };
        let mut r = Ring::new(60, "g");
        r.vinfo = Some(hd.clone());
        for i in 0..10 {
            r.push_video(pk(i * SEC / 10, i == 0));
        }
        // neue Bild-Aufnahme, gleiches Format: Puffer bleibt
        assert!(r.set_vinfo(&hd).is_none());
        assert_eq!(r.video.len(), 10);
        // erst ohne, dann mit Kodier-Daten (gleiche Sitzung): bleibt
        r.vinfo = Some(VideoInfo { seq: vec![], ..hd.clone() });
        assert!(r.set_vinfo(&hd).is_none());
        assert_eq!(r.video.len(), 10);
        // andere Auflösung: verworfen
        let qhd = VideoInfo { w: 2560, h: 1440, ..hd.clone() };
        assert_eq!(r.set_vinfo(&qhd).map(|o| o.w), Some(1920));
        assert!(r.video.is_empty());
        assert_eq!(r.bytes(), 0);
        assert_eq!(r.vinfo.as_ref().map(|v| v.w), Some(2560));
    }

    #[test]
    fn keeps_and_cuts_at_keyframe() {
        let mut r = Ring::new(3, "game.exe");
        r.vinfo = Some(VideoInfo { w: 1920, h: 1080, fps: 10, ..Default::default() });
        // 20 s Video mit 10 Bildern/s, Schlüsselbild jede Sekunde; Audio alle 0,1 s
        for i in 0..200 {
            r.push_video(pk(i * SEC / 10, i % 10 == 0));
            r.push_audio(pk(i * SEC / 10, true));
        }
        // höchstens Länge + Reserve + Rest
        let span = r.video.back().unwrap().t - r.video.front().unwrap().t;
        assert!(span <= 5 * SEC + SEC, "{span}");
        let c = r.snapshot().unwrap();
        assert!(c.video[0].key);
        let len = c.video.last().unwrap().t + SEC / 10 - c.video[0].t;
        assert!(len >= 3 * SEC && len <= 4 * SEC, "{len}");
        assert!(c.audio.iter().all(|a| a.t >= c.video[0].t));
        assert!(!c.audio.is_empty());
    }

    #[test]
    fn empty_or_without_info() {
        let mut r = Ring::new(30, "x");
        assert!(r.snapshot().is_none());
        r.push_video(pk(0, false));
        r.vinfo = Some(VideoInfo::default());
        assert!(r.snapshot().is_none()); // kein Schlüsselbild
        r.push_video(pk(SEC, true));
        assert_eq!(r.snapshot().unwrap().video.len(), 1);
    }

    #[test]
    fn byte_cap() {
        let mut r = Ring::new(180, "x");
        let big = Arc::new(vec![0u8; 64 << 20]);
        for i in 0..40 {
            r.push_video(Pkt { t: i * SEC, dur: SEC, key: true, data: big.clone() });
        }
        assert!(r.bytes() <= MAX_BYTES);
    }
}
