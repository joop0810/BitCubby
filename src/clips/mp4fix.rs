//! Schon gespeicherte Clips reparieren, deren Kodier-Daten nicht zu den Bildern passen
//! (siehe `h264fix`). Gelesen werden nur das Inhaltsverzeichnis der MP4 (`moov`) und die
//! ersten Bilder; neu geschrieben wird nur der `avcC`-Eintrag mit der SPS. Alle Bilddaten
//! werden unverändert kopiert.
//!
//! Alles mit Grenzprüfung: fremde oder kaputte Dateien ergeben „nicht reparierbar“, nie
//! einen Absturz. Unbekannte Aufbauten (fragmentierte MP4, mehrere SPS …) werden nicht
//! angefasst.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use super::h264fix::{self, Check, Order};

/// größtes Inhaltsverzeichnis, das gelesen wird
const MAX_MOOV: u64 = 64 << 20;
/// größtes einzelnes Bild
const MAX_SAMPLE: u32 = 16 << 20;
/// Schnelltest: so viele Bilder
const QUICK: usize = 8;
/// gründliche Prüfung: so viele Bilder bzw. Bytes
const FULL: usize = 1800;
const FULL_BYTES: u64 = 256 << 20;

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// passt, nichts zu tun
    Fine,
    /// nicht prüfbar oder nicht eindeutig – bleibt, wie es ist
    Skip(&'static str),
    /// würde berichtigt
    Broken(Order, Order),
}

fn be16(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?))
}
fn be32(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?))
}
fn be64(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(i..i + 8)?.try_into().ok()?))
}

/// Ein Kasten in einem Puffer: (Start, Kopflänge, Ende, Typ)
#[derive(Clone, Copy, Debug)]
struct Bx {
    start: usize,
    head: usize,
    end: usize,
    kind: [u8; 4],
}

/// Kästen in `b[from..to]` aufzählen
fn boxes(b: &[u8], from: usize, to: usize) -> Option<Vec<Bx>> {
    let mut out = Vec::new();
    let mut i = from;
    while i + 8 <= to {
        let size32 = be32(b, i)? as u64;
        let kind: [u8; 4] = b.get(i + 4..i + 8)?.try_into().ok()?;
        let (size, head) = match size32 {
            0 => ((to - i) as u64, 8),
            1 => (be64(b, i + 8)?, 16),
            n => (n, 8),
        };
        if size < head as u64 || i as u64 + size > to as u64 {
            return None;
        }
        out.push(Bx { start: i, head, end: i + size as usize, kind });
        i += size as usize;
        if out.len() > 100_000 {
            return None;
        }
    }
    Some(out)
}

fn child(b: &[u8], parent: &Bx, kind: &[u8; 4]) -> Option<Bx> {
    boxes(b, parent.start + parent.head, parent.end)?.into_iter().find(|x| &x.kind == kind)
}

/// Was aus dem Inhaltsverzeichnis gebraucht wird
struct Video {
    /// Kette moov → … → avcC (für die Größenangaben)
    path: Vec<Bx>,
    avcc: Bx,
    sps: Vec<u8>,
    pps: Vec<u8>,
    /// Lage der ersten Bilder in der Datei (Offset, Größe)
    samples: Vec<(u64, u32)>,
}

fn video_track(m: &[u8]) -> Option<Video> {
    let root = Bx { start: 0, head: 8, end: m.len(), kind: *b"moov" };
    // moov-Kopf kann 16 Byte haben
    let root = if be32(m, 0)? == 1 { Bx { head: 16, ..root } } else { root };
    for trak in boxes(m, root.start + root.head, root.end)?.into_iter().filter(|x| &x.kind == b"trak") {
        let Some(mdia) = child(m, &trak, b"mdia") else { continue };
        let Some(hdlr) = child(m, &mdia, b"hdlr") else { continue };
        if m.get(hdlr.start + hdlr.head + 8..hdlr.start + hdlr.head + 12) != Some(b"vide") {
            continue;
        }
        let minf = child(m, &mdia, b"minf")?;
        let stbl = child(m, &minf, b"stbl")?;
        let stsd = child(m, &stbl, b"stsd")?;
        // stsd: Version/Flags, Anzahl, dann die Einträge
        if be32(m, stsd.start + stsd.head + 4)? != 1 {
            return None;
        }
        let entries = boxes(m, stsd.start + stsd.head + 8, stsd.end)?;
        let avc1 = *entries.first()?;
        if &avc1.kind != b"avc1" && &avc1.kind != b"avc3" {
            return None;
        }
        // VisualSampleEntry: 78 Byte bis zu den Unter-Kästen
        let inner = avc1.start + avc1.head + 78;
        if inner > avc1.end {
            return None;
        }
        let avcc = boxes(m, inner, avc1.end)?.into_iter().find(|x| &x.kind == b"avcC")?;
        let a = &m[avcc.start + avcc.head..avcc.end];
        if a.len() < 7 || a[0] != 1 || a[4] & 3 != 3 || a[5] & 31 != 1 {
            return None; // nur: 4-Byte-Längen, genau eine SPS
        }
        let sl = be16(a, 6)? as usize;
        let sps = a.get(8..8 + sl)?.to_vec();
        let np = *a.get(8 + sl)?;
        if np < 1 {
            return None;
        }
        let pl = be16(a, 9 + sl)? as usize;
        let pps = a.get(11 + sl..11 + sl + pl)?.to_vec();

        // Lage der ersten Bilder
        let stsz = child(m, &stbl, b"stsz")?;
        let z = stsz.start + stsz.head;
        let fixed = be32(m, z + 4)?;
        let count = be32(m, z + 8)? as usize;
        let size_of = |i: usize| if fixed != 0 { Some(fixed) } else { be32(m, z + 12 + 4 * i) };
        let stsc = child(m, &stbl, b"stsc")?;
        let c = stsc.start + stsc.head;
        let nsc = be32(m, c + 4)? as usize;
        let mut runs = Vec::new();
        for k in 0..nsc.min(1_000_000) {
            runs.push((be32(m, c + 8 + 12 * k)?, be32(m, c + 12 + 12 * k)?));
        }
        let (co, wide) = match child(m, &stbl, b"stco") {
            Some(b) => (b, false),
            None => (child(m, &stbl, b"co64")?, true),
        };
        let o = co.start + co.head;
        let nchunks = be32(m, o + 4)? as usize;
        let chunk_off = |k: usize| if wide { be64(m, o + 8 + 8 * k) } else { be32(m, o + 8 + 4 * k).map(|v| v as u64) };
        let mut samples = Vec::new();
        let mut si = 0usize;
        'chunks: for ch in 0..nchunks {
            // Bilder pro Block laut stsc (Blöcke zählen ab 1)
            let per = runs.iter().rev().find(|r| r.0 as usize <= ch + 1).map(|r| r.1)? as usize;
            let mut off = chunk_off(ch)?;
            for _ in 0..per {
                if si >= count || samples.len() >= FULL {
                    break 'chunks;
                }
                let sz = size_of(si)?;
                samples.push((off, sz));
                off = off.checked_add(sz as u64)?;
                si += 1;
            }
        }
        let path = vec![root, trak, mdia, minf, stbl, stsd, avc1];
        return Some(Video { path, avcc, sps, pps, samples });
    }
    None
}

/// Kopf der Datei lesen: Lage von moov und ob die Bilddaten dahinter liegen
struct Layout {
    moov: (u64, u64),
    moov_first: bool,
}

fn layout(f: &mut File) -> Result<Layout, &'static str> {
    let len = f.metadata().map_err(|_| "nicht lesbar")?.len();
    let mut pos = 0u64;
    let (mut moov, mut mdat) = (None, None);
    let mut n = 0;
    while pos + 8 <= len {
        let mut h = [0u8; 16];
        f.seek(SeekFrom::Start(pos)).map_err(|_| "nicht lesbar")?;
        let got = f.read(&mut h).map_err(|_| "nicht lesbar")?;
        if got < 8 {
            break;
        }
        let size = match u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64 {
            0 => len - pos,
            1 if got >= 16 => u64::from_be_bytes(h[8..16].try_into().unwrap_or_default()),
            1 => return Err("kaputter Aufbau"),
            s => s,
        };
        if size < 8 || pos + size > len {
            return Err("kaputter Aufbau");
        }
        match &h[4..8] {
            b"moov" => moov = Some((pos, size)),
            b"mdat" if mdat.is_none() => mdat = Some(pos),
            b"moof" => return Err("fragmentierte MP4"),
            _ => {}
        }
        pos += size;
        n += 1;
        if n > 10_000 {
            return Err("kaputter Aufbau");
        }
    }
    let moov = moov.ok_or("kein Inhaltsverzeichnis")?;
    if moov.1 > MAX_MOOV {
        return Err("Inhaltsverzeichnis zu groß");
    }
    let mdat = mdat.ok_or("keine Bilddaten")?;
    Ok(Layout { moov, moov_first: moov.0 < mdat })
}

fn read_moov(f: &mut File, l: &Layout) -> Result<Vec<u8>, &'static str> {
    let mut m = vec![0u8; l.moov.1 as usize];
    f.seek(SeekFrom::Start(l.moov.0)).map_err(|_| "nicht lesbar")?;
    f.read_exact(&mut m).map_err(|_| "nicht lesbar")?;
    Ok(m)
}

/// Bilder lesen, mit Längenpräfix wie in der Datei
fn read_samples(f: &mut File, s: &[(u64, u32)], max: usize) -> Result<Vec<Vec<u8>>, &'static str> {
    let mut out = Vec::new();
    let mut total = 0u64;
    for &(off, sz) in s.iter().take(max) {
        if sz > MAX_SAMPLE {
            return Err("Bild zu groß");
        }
        total += sz as u64;
        if total > FULL_BYTES {
            break;
        }
        let mut b = vec![0u8; sz as usize];
        f.seek(SeekFrom::Start(off)).map_err(|_| "nicht lesbar")?;
        f.read_exact(&mut b).map_err(|_| "Bilddaten unvollständig")?;
        out.push(b);
    }
    Ok(out)
}

fn seq_of(v: &Video) -> Vec<u8> {
    let mut seq = Vec::new();
    for u in [&v.sps, &v.pps] {
        seq.extend_from_slice(&[0, 0, 0, 1]);
        seq.extend_from_slice(u);
    }
    seq
}

/// Prüfen, mit möglichst wenig Lesen: erst wenige Bilder, nur bei Verdacht mehr
fn examine(f: &mut File) -> Result<(Layout, Vec<u8>, Video, Option<h264fix::Fix>), &'static str> {
    let l = layout(f)?;
    let m = read_moov(f, &l)?;
    let v = video_track(&m).ok_or("kein passendes H.264-Video")?;
    let seq = seq_of(&v);
    let quick = read_samples(f, &v.samples, QUICK)?;
    let refs: Vec<&[u8]> = quick.iter().map(|x| x.as_slice()).collect();
    match h264fix::check(&seq, &refs) {
        Check::Fine => return Ok((l, m, v, None)),
        Check::Unknown => return Err("nicht prüfbar"),
        _ => {}
    }
    let all = read_samples(f, &v.samples, FULL)?;
    let refs: Vec<&[u8]> = all.iter().map(|x| x.as_slice()).collect();
    match h264fix::check(&seq, &refs) {
        Check::Fine => Ok((l, m, v, None)),
        Check::Unknown => Err("nicht prüfbar"),
        Check::Broken => Err("keine eindeutige Berichtigung"),
        Check::Fixed(fix) => {
            // eingebettete SPS in den Bildern würden die Bildgrößen ändern: nicht anfassen
            if all.iter().any(|x| fix.packet(x).is_some()) {
                return Err("SPS in den Bildern");
            }
            Ok((l, m, v, Some(fix)))
        }
    }
}

pub fn analyze(path: &Path) -> Outcome {
    let Ok(mut f) = File::open(path) else { return Outcome::Skip("nicht lesbar") };
    match examine(&mut f) {
        Ok((.., None)) => Outcome::Fine,
        Ok((.., Some(fix))) => Outcome::Broken(fix.from, fix.to),
        Err(e) => Outcome::Skip(e),
    }
}

/// Größenangabe eines Kastens um `delta` ändern
fn grow(m: &mut [u8], b: &Bx, delta: i64) -> Option<()> {
    if b.head == 16 {
        let v = (be64(m, b.start + 8)? as i64).checked_add(delta)?;
        m[b.start + 8..b.start + 16].copy_from_slice(&(v as u64).to_be_bytes());
    } else {
        let v = (be32(m, b.start)? as i64).checked_add(delta)?;
        m[b.start..b.start + 4].copy_from_slice(&u32::try_from(v).ok()?.to_be_bytes());
    }
    Some(())
}

/// Alle Block-Offsets (stco/co64) aller Spuren verschieben
fn shift_chunks(m: &mut [u8], delta: i64) -> Option<()> {
    fn walk(m: &mut [u8], from: usize, to: usize, delta: i64, depth: u32) -> Option<()> {
        if depth > 8 {
            return Some(());
        }
        for b in boxes(m, from, to)? {
            match &b.kind {
                b"trak" | b"mdia" | b"minf" | b"stbl" => walk(m, b.start + b.head, b.end, delta, depth + 1)?,
                b"stco" => {
                    let o = b.start + b.head;
                    let n = be32(m, o + 4)? as usize;
                    for k in 0..n {
                        let i = o + 8 + 4 * k;
                        let v = (be32(m, i)? as i64).checked_add(delta)?;
                        m.get_mut(i..i + 4)?.copy_from_slice(&u32::try_from(v).ok()?.to_be_bytes());
                    }
                }
                b"co64" => {
                    let o = b.start + b.head;
                    let n = be32(m, o + 4)? as usize;
                    for k in 0..n {
                        let i = o + 8 + 8 * k;
                        let v = (be64(m, i)? as i64).checked_add(delta)?;
                        m.get_mut(i..i + 8)?.copy_from_slice(&(v as u64).to_be_bytes());
                    }
                }
                _ => {}
            }
        }
        Some(())
    }
    let head = if be32(m, 0)? == 1 { 16 } else { 8 };
    let len = m.len();
    walk(m, head, len, delta, 0)
}

/// Neues Inhaltsverzeichnis mit berichtigter SPS
fn new_moov(m: &[u8], v: &Video, new_sps: &[u8]) -> Option<Vec<u8>> {
    let a0 = v.avcc.start + v.avcc.head;
    // avcC: 6 Byte Kopf, 2 Byte Länge, SPS, Rest unverändert
    let sps_at = a0 + 8;
    let old_len = v.sps.len();
    let delta = new_sps.len() as i64 - old_len as i64;
    let mut out = Vec::with_capacity(m.len() + 16);
    out.extend_from_slice(&m[..a0 + 6]);
    out.extend_from_slice(&u16::try_from(new_sps.len()).ok()?.to_be_bytes());
    out.extend_from_slice(new_sps);
    out.extend_from_slice(m.get(sps_at + old_len..)?);
    // Größen der umschließenden Kästen (alle liegen vor der Änderung, Positionen bleiben)
    for b in v.path.iter().chain(std::iter::once(&v.avcc)) {
        grow(&mut out, b, delta)?;
    }
    Some(out)
}

/// Repariertes Abbild nach `out` schreiben. Ok(None) = nichts zu tun.
pub fn repair_to(src: &Path, out: &Path) -> Result<Option<(Order, Order)>, &'static str> {
    let mut f = File::open(src).map_err(|_| "nicht lesbar")?;
    let (l, m, v, fix) = examine(&mut f)?;
    let Some(fix) = fix else { return Ok(None) };
    let (old, new) = fix.sps();
    if old != v.sps.as_slice() {
        return Err("SPS unerwartet");
    }
    let mut nm = new_moov(&m, &v, new).ok_or("Inhaltsverzeichnis nicht änderbar")?;
    let delta = nm.len() as i64 - m.len() as i64;
    if l.moov_first && delta != 0 {
        shift_chunks(&mut nm, delta).ok_or("Blockverweise nicht änderbar")?;
    }
    // Gegenprobe am neuen Verzeichnis: muss sich lesen lassen und die neue SPS tragen
    let check = video_track(&nm).ok_or("neues Verzeichnis unlesbar")?;
    if check.sps != new || check.pps != v.pps || check.samples.len() != v.samples.len() {
        return Err("Gegenprobe fehlgeschlagen");
    }
    let shift = if l.moov_first { delta } else { 0 };
    if check.samples.iter().zip(&v.samples).any(|(a, b)| a.1 != b.1 || a.0 as i64 != b.0 as i64 + shift) {
        return Err("Gegenprobe fehlgeschlagen");
    }

    let mut w = File::create(out).map_err(|_| "nicht schreibbar")?;
    let r = (|| -> std::io::Result<()> {
        f.seek(SeekFrom::Start(0))?;
        std::io::copy(&mut (&mut f).take(l.moov.0), &mut w)?;
        w.write_all(&nm)?;
        f.seek(SeekFrom::Start(l.moov.0 + l.moov.1))?;
        std::io::copy(&mut f, &mut w)?;
        w.sync_all()
    })();
    drop(w);
    if r.is_err() {
        let _ = std::fs::remove_file(out);
        return Err("Schreiben fehlgeschlagen");
    }
    // Ergebnis noch einmal ganz normal prüfen
    if analyze(out) != Outcome::Fine {
        let _ = std::fs::remove_file(out);
        return Err("Ergebnis besteht die Prüfung nicht");
    }
    Ok(Some((fix.from, fix.to)))
}
