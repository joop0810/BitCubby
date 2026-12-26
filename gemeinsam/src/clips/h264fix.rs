//! Prüft, ob die Kodier-Daten (SPS/PPS) des Hardware-Encoders zu den Bildern passen, und
//! berichtigt sie wenn nötig, bevor ein Clip gespeichert wird.
//!
//! Hintergrund: Manche Hardware-Encoder melden über `MF_MT_MPEG_SEQUENCE_HEADER` eine
//! SPS, die nicht zu den tatsächlich gelieferten Bildern passt (z. B. eine andere Art, die
//! Bildreihenfolge zu zählen). Die Bilder selbst sind dann fehlerfrei, aber kein Player kann
//! sie lesen: schwarz bzw. grün. Hier werden die Kopfzeilen der ersten Bilder gelesen und
//! gegen die SPS geprüft. Passt sie nicht, werden die üblichen Varianten der beiden betroffenen
//! Felder durchprobiert; nur wenn genau eine stimmige Variante übrig bleibt, wird die SPS
//! umgeschrieben. Die Bilddaten werden nie verändert.
//!
//! Alles liest nur mit Grenzprüfung; kaputte oder fremde Daten führen zu „nicht prüfbar“,
//! nie zu einem Absturz.

/// Wie viele Bilder ab dem Schlüsselbild zuerst geprüft werden; Varianten, die das bestehen,
/// müssen danach bis zu `MAX_FRAMES` Bilder bestehen
const CHECK_FRAMES: usize = 90;
const MAX_FRAMES: usize = 7200;
/// Für die Kopfzeile eines Bildes reichen die ersten Bytes
const HEAD_BYTES: usize = 160;

// ---------------------------------------------------------------- NAL-Einheiten

#[derive(Clone, Copy, PartialEq, Debug)]
enum Framing {
    /// 00 00 01 / 00 00 00 01 vor jeder Einheit
    AnnexB,
    /// 4 Byte Länge vor jeder Einheit
    Length4,
}

/// Bereiche der NAL-Einheiten (ohne Startcode bzw. Länge)
fn split(buf: &[u8]) -> Option<(Framing, Vec<(usize, usize)>)> {
    // Erst Längenpräfixe versuchen: Eine Länge von 256–511 Byte beginnt mit 00 00 01 und sähe
    // sonst wie ein Startcode aus. Annex-B geht fast nie zufällig genau mit Längen auf.
    if let Some(units) = split_len4(buf) {
        return Some((Framing::Length4, units));
    }
    if buf.len() >= 3 && buf[0] == 0 && buf[1] == 0 && (buf[2] == 1 || (buf[2] == 0 && buf.len() >= 4 && buf[3] == 1)) {
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 <= buf.len() {
            if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 {
                starts.push((i, i + 3));
                i += 3;
            } else {
                i += 1;
            }
        }
        let mut out = Vec::with_capacity(starts.len());
        for (k, &(_, s)) in starts.iter().enumerate() {
            let mut e = starts.get(k + 1).map_or(buf.len(), |n| n.0);
            // Null-Bytes vor dem nächsten Startcode gehören nicht zur Einheit
            while e > s && buf[e - 1] == 0 {
                e -= 1;
            }
            if e > s {
                out.push((s, e));
            }
        }
        return Some((Framing::AnnexB, out));
    }
    None
}

fn split_len4(buf: &[u8]) -> Option<Vec<(usize, usize)>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < buf.len() {
        if i + 4 > buf.len() {
            return None;
        }
        let n = u32::from_be_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]) as usize;
        let s = i + 4;
        let e = s.checked_add(n)?;
        // leere Einheit oder gesetztes Verbotsbit: keine Längen
        if n == 0 || e > buf.len() || buf[s] & 0x80 != 0 {
            return None;
        }
        out.push((s, e));
        i = e;
    }
    (!out.is_empty()).then_some(out)
}

/// Die Einheiten neu zusammensetzen; `f` darf einzelne Einheiten ersetzen
fn rebuild(buf: &[u8], f: impl Fn(&[u8]) -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    let (fr, units) = split(buf)?;
    let mut out = Vec::with_capacity(buf.len() + 16);
    let mut changed = false;
    for (s, e) in units {
        let u = &buf[s..e];
        let new = f(u);
        changed |= new.is_some();
        let u = new.as_deref().unwrap_or(u);
        match fr {
            Framing::AnnexB => out.extend_from_slice(&[0, 0, 0, 1]),
            Framing::Length4 => out.extend_from_slice(&(u.len() as u32).to_be_bytes()),
        }
        out.extend_from_slice(u);
    }
    changed.then_some(out)
}

fn nal_type(u: &[u8]) -> u8 {
    u.first().map_or(0, |b| b & 31)
}

/// Emulations-Schutzbytes (00 00 03) entfernen
fn unescape(u: &[u8], max: usize) -> Vec<u8> {
    let mut o = Vec::with_capacity(u.len().min(max));
    let mut zeros = 0;
    for &b in u {
        if o.len() >= max {
            break;
        }
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        o.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    o
}

/// Emulations-Schutzbytes einfügen
fn escape(r: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(r.len() + 4);
    let mut zeros = 0;
    for &b in r {
        if zeros >= 2 && b <= 3 {
            o.push(3);
            zeros = 0;
        }
        o.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    o
}

// ---------------------------------------------------------------- Bits

struct Bits<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Bits<'a> {
    fn new(b: &'a [u8]) -> Self {
        Bits { b, p: 0 }
    }
    fn u(&mut self, n: u32) -> Option<u32> {
        if n > 32 {
            return None;
        }
        let mut v: u32 = 0;
        for _ in 0..n {
            let byte = *self.b.get(self.p >> 3)?;
            v = (v << 1) | ((byte >> (7 - (self.p & 7))) & 1) as u32;
            self.p += 1;
        }
        Some(v)
    }
    fn flag(&mut self) -> Option<bool> {
        Some(self.u(1)? == 1)
    }
    fn ue(&mut self) -> Option<u32> {
        let mut z = 0;
        while self.u(1)? == 0 {
            z += 1;
            if z > 31 {
                return None;
            }
        }
        Some(((1u64 << z) - 1 + self.u(z)? as u64).min(u32::MAX as u64) as u32)
    }
    fn se(&mut self) -> Option<i32> {
        let k = self.ue()? as i64;
        Some(if k & 1 == 1 { ((k + 1) / 2) as i32 } else { -(k / 2) as i32 })
    }
}

struct Writer {
    out: Vec<u8>,
    n: usize,
}

impl Writer {
    fn new() -> Self {
        Writer { out: Vec::new(), n: 0 }
    }
    fn bit(&mut self, b: u32) {
        if self.n.is_multiple_of(8) {
            self.out.push(0);
        }
        if b & 1 == 1 {
            let last = self.out.len() - 1;
            self.out[last] |= 0x80 >> (self.n % 8);
        }
        self.n += 1;
    }
    fn ue(&mut self, v: u32) {
        let x = v as u64 + 1;
        let len = 64 - x.leading_zeros();
        for _ in 0..len - 1 {
            self.bit(0);
        }
        for i in (0..len).rev() {
            self.bit(((x >> i) & 1) as u32);
        }
    }
}

// ---------------------------------------------------------------- SPS / PPS

/// Die beiden Felder, die bei manchen Encodern nicht stimmen
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Order {
    pub frame_num_bits: u32,
    /// 0 = mit Zählwert im Bild, 2 = aus der Bildnummer abgeleitet (1 wird nur gelesen)
    pub poc_type: u32,
    pub poc_lsb_bits: u32,
}

#[derive(Clone, Debug)]
struct Sps {
    id: u32,
    order: Order,
    poc1_always_zero: bool,
    separate_colour: bool,
    frame_mbs_only: bool,
    /// Bit-Bereich von log2_max_frame_num_minus4 bis Ende der POC-Felder (im RBSP)
    order_bits: (usize, usize),
    /// Bitposition des Stoppbits
    stop_bit: usize,
}

fn skip_scaling_list(b: &mut Bits, size: usize) -> Option<()> {
    let (mut last, mut next) = (8i32, 8i32);
    for _ in 0..size {
        if next != 0 {
            let d = b.se()?;
            next = (last + d + 256).rem_euclid(256);
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

fn parse_sps(nal: &[u8]) -> Option<(Vec<u8>, Sps)> {
    let r = unescape(nal, 4096);
    let mut b = Bits::new(&r);
    b.u(8)?; // NAL-Kopf
    let profile = b.u(8)?;
    b.u(16)?; // Flags, Level
    let id = b.ue()?;
    if id > 31 {
        return None;
    }
    let mut separate_colour = false;
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        let chroma = b.ue()?;
        if chroma > 3 {
            return None;
        }
        if chroma == 3 {
            separate_colour = b.flag()?;
        }
        b.ue()?;
        b.ue()?;
        b.u(1)?;
        if b.flag()? {
            let n = if chroma == 3 { 12 } else { 8 };
            for i in 0..n {
                if b.flag()? {
                    skip_scaling_list(&mut b, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    let start = b.p;
    let fnb = b.ue()? + 4;
    let poc_type = b.ue()?;
    let mut lsb = 0;
    let mut poc1_always_zero = false;
    match poc_type {
        0 => lsb = b.ue()? + 4,
        1 => {
            poc1_always_zero = b.flag()?;
            b.se()?;
            b.se()?;
            let n = b.ue()?;
            if n > 255 {
                return None;
            }
            for _ in 0..n {
                b.se()?;
            }
        }
        2 => {}
        _ => return None,
    }
    if !(4..=16).contains(&fnb) || (poc_type == 0 && !(4..=16).contains(&lsb)) {
        return None;
    }
    let end = b.p;
    b.ue()?; // max_num_ref_frames
    b.u(1)?;
    b.ue()?;
    b.ue()?;
    let frame_mbs_only = b.flag()?;
    // Stoppbit: das letzte gesetzte Bit
    let last = r.iter().rposition(|&x| x != 0)?;
    let stop_bit = last * 8 + 7 - r[last].trailing_zeros() as usize;
    if stop_bit < end {
        return None;
    }
    let sps = Sps {
        id,
        order: Order { frame_num_bits: fnb, poc_type, poc_lsb_bits: lsb },
        poc1_always_zero,
        separate_colour,
        frame_mbs_only,
        order_bits: (start, end),
        stop_bit,
    };
    Some((r, sps))
}

/// SPS mit anderen Werten für Bildnummer und Bildreihenfolge neu schreiben
fn write_sps(rbsp: &[u8], sps: &Sps, o: Order) -> Vec<u8> {
    let mut b = Bits::new(rbsp);
    let mut w = Writer::new();
    for _ in 0..sps.order_bits.0 {
        w.bit(b.u(1).unwrap_or(0));
    }
    w.ue(o.frame_num_bits - 4);
    w.ue(o.poc_type);
    if o.poc_type == 0 {
        w.ue(o.poc_lsb_bits - 4);
    }
    b.p = sps.order_bits.1;
    while b.p <= sps.stop_bit {
        w.bit(b.u(1).unwrap_or(0));
    }
    escape(&w.out)
}

#[derive(Clone, Debug)]
struct Pps {
    id: u32,
    sps_id: u32,
    cabac: bool,
    bottom_field_order: bool,
    weighted_pred: bool,
    weighted_bipred: u32,
    init_qp: i32,
    deblock_ctrl: bool,
    redundant: bool,
}

fn parse_pps(nal: &[u8]) -> Option<Pps> {
    let r = unescape(nal, 512);
    let mut b = Bits::new(&r);
    b.u(8)?;
    let id = b.ue()?;
    let sps_id = b.ue()?;
    let cabac = b.flag()?;
    let bottom_field_order = b.flag()?;
    if b.ue()? != 0 {
        return None; // Slice-Gruppen: nicht prüfbar
    }
    b.ue()?;
    b.ue()?;
    let weighted_pred = b.flag()?;
    let weighted_bipred = b.u(2)?;
    let init_qp = 26 + b.se()?;
    b.se()?;
    b.se()?;
    let deblock_ctrl = b.flag()?;
    b.u(1)?;
    let redundant = b.flag()?;
    if id > 255 || sps_id > 31 {
        return None;
    }
    Some(Pps { id, sps_id, cabac, bottom_field_order, weighted_pred, weighted_bipred, init_qp, deblock_ctrl, redundant })
}

// ---------------------------------------------------------------- Bild-Kopfzeilen

struct SliceHead {
    idr: bool,
    reference: bool,
    frame_num: u32,
    poc_lsb: u32,
}

enum Head {
    Ok(SliceHead),
    Bad,
    /// mit gewichteter Vorhersage o. Ä. – hier nicht prüfbar
    Unknown,
}

fn parse_slice(nal: &[u8], sps: &Sps, o: Order, pps: &Pps) -> Head {
    match slice_inner(nal, sps, o, pps) {
        Some(Some(h)) => Head::Ok(h),
        Some(None) => Head::Unknown,
        None => Head::Bad,
    }
}

fn slice_inner(nal: &[u8], sps: &Sps, o: Order, pps: &Pps) -> Option<Option<SliceHead>> {
    let r = unescape(nal, HEAD_BYTES);
    let mut b = Bits::new(&r);
    let head = b.u(8)?;
    let t = head & 31;
    let idr = t == 5;
    let reference = (head >> 5) & 3 != 0;
    b.ue()?; // first_mb_in_slice
    let st = b.ue()?;
    if st > 9 {
        return None;
    }
    let st = st % 5; // 0 P, 1 B, 2 I, 3 SP, 4 SI
    if b.ue()? != pps.id {
        return None;
    }
    if sps.separate_colour {
        b.u(2)?;
    }
    let frame_num = b.u(o.frame_num_bits)?;
    let mut field = false;
    if !sps.frame_mbs_only {
        field = b.flag()?;
        if field {
            b.u(1)?;
        }
    }
    if idr {
        if frame_num != 0 || !matches!(st, 2 | 4) {
            return None;
        }
        if b.ue()? > 65535 {
            return None;
        }
    }
    let mut poc_lsb = 0;
    if o.poc_type == 0 {
        poc_lsb = b.u(o.poc_lsb_bits)?;
        if pps.bottom_field_order && !field {
            b.se()?;
        }
    }
    if o.poc_type == 1 && !sps.poc1_always_zero {
        b.se()?;
        if pps.bottom_field_order && !field {
            b.se()?;
        }
    }
    if pps.redundant {
        b.ue()?;
    }
    if st == 1 {
        b.u(1)?;
    }
    if matches!(st, 0 | 1 | 3) && b.flag()? {
        if b.ue()? > 31 {
            return None;
        }
        if st == 1 && b.ue()? > 31 {
            return None;
        }
    }
    let lists = match st {
        0 | 3 => 1,
        1 => 2,
        _ => 0,
    };
    for _ in 0..lists {
        if b.flag()? {
            let mut n = 0;
            loop {
                let idc = b.ue()?;
                if idc == 3 {
                    break;
                }
                if idc > 2 {
                    return None;
                }
                b.ue()?;
                n += 1;
                if n > 33 {
                    return None;
                }
            }
        }
    }
    if (pps.weighted_pred && matches!(st, 0 | 3)) || (pps.weighted_bipred == 1 && st == 1) {
        return Some(None);
    }
    if reference {
        if idr {
            b.u(2)?;
        } else if b.flag()? {
            let mut n = 0;
            loop {
                let op = b.ue()?;
                if op == 0 {
                    break;
                }
                if op > 6 {
                    return None;
                }
                if op == 1 || op == 3 {
                    b.ue()?;
                }
                if op == 2 || op == 3 || op == 6 || op == 4 {
                    b.ue()?;
                }
                n += 1;
                if n > 66 {
                    return None;
                }
            }
        }
    }
    if pps.cabac && !matches!(st, 2 | 4) && b.ue()? > 2 {
        return None;
    }
    let qp = pps.init_qp + b.se()?;
    if !(0..=51).contains(&qp) {
        return None;
    }
    if matches!(st, 3 | 4) {
        if st == 3 {
            b.u(1)?;
        }
        b.se()?;
    }
    if pps.deblock_ctrl {
        let d = b.ue()?;
        if d > 2 {
            return None;
        }
        if d != 1 {
            let (a, c) = (b.se()?, b.se()?);
            if !(-6..=6).contains(&a) || !(-6..=6).contains(&c) {
                return None;
            }
        }
    }
    Some(Some(SliceHead { idr, reference, frame_num, poc_lsb }))
}

/// Passen alle geprüften Bilder zu dieser Variante? None = nicht prüfbar
fn fits(frames: &[Vec<&[u8]>], sps: &Sps, o: Order, pps: &Pps) -> Option<bool> {
    let fn_max = 1u64 << o.frame_num_bits;
    let mut prev: Option<SliceHead> = None;
    let mut checked = 0;
    for slices in frames {
        // nur die erste Scheibe eines Bildes zählt für die Abfolge
        let mut first = None;
        for s in slices {
            match parse_slice(s, sps, o, pps) {
                Head::Bad => return Some(false),
                Head::Unknown => return None,
                Head::Ok(h) => {
                    if first.is_none() {
                        first = Some(h);
                    }
                }
            }
        }
        let Some(h) = first else { continue };
        checked += 1;
        if let Some(p) = &prev {
            if !h.idr {
                // Bildnummer: gleich oder +1 nach einem Referenzbild
                let want = if p.reference { (p.frame_num as u64 + 1) % fn_max } else { p.frame_num as u64 };
                if h.frame_num as u64 != want {
                    return Some(false);
                }
                // Zählwert: zwei aufeinanderfolgende Bilder haben nie denselben
                if o.poc_type == 0 && h.poc_lsb == p.poc_lsb {
                    return Some(false);
                }
            }
        }
        prev = Some(h);
    }
    (checked >= 2).then_some(true)
}

// ---------------------------------------------------------------- Prüfung

pub struct Fix {
    /// neue Kodier-Daten (gleiches Format wie vorher)
    pub seq: Vec<u8>,
    old_sps: Vec<u8>,
    new_sps: Vec<u8>,
    pub from: Order,
    pub to: Order,
}

impl Fix {
    /// alte und neue SPS (NAL-Einheit ohne Startcode)
    pub fn sps(&self) -> (&[u8], &[u8]) {
        (&self.old_sps, &self.new_sps)
    }

    /// Ein Bild mit eingebetteter (alter) SPS anpassen; None = unverändert
    pub fn packet(&self, data: &[u8]) -> Option<Vec<u8>> {
        let (_, units) = split(data)?;
        if !units.iter().any(|&(s, e)| &data[s..e] == self.old_sps.as_slice()) {
            return None;
        }
        rebuild(data, |u| (u == self.old_sps.as_slice()).then(|| self.new_sps.clone()))
    }
}

pub enum Check {
    /// Kodier-Daten passen
    Fine,
    /// passen nicht, berichtigte Fassung
    Fixed(Fix),
    /// passen nicht, keine eindeutige Berichtigung gefunden
    Broken,
    /// konnte nicht geprüft werden (unbekanntes Format, zu wenige Bilder …)
    Unknown,
}

/// `seq`: Kodier-Daten des Encoders, `frames`: Bilder ab dem ersten Schlüsselbild
pub fn check(seq: &[u8], frames: &[&[u8]]) -> Check {
    check_why(seq, frames).0
}

/// Wie `check`, bei `Unknown` zusätzlich der Grund (nur technische Angaben, fürs Protokoll)
pub fn check_why(seq: &[u8], frames: &[&[u8]]) -> (Check, Option<String>) {
    match check_inner(seq, frames) {
        Ok(c) => (c, None),
        Err(why) => (Check::Unknown, Some(why)),
    }
}

fn check_inner(seq: &[u8], frames: &[&[u8]]) -> Result<Check, String> {
    let (_, units) = split(seq).ok_or("Kodier-Daten nicht zerlegbar")?;
    let mut sps_nal = None;
    let mut pps_nal = None;
    for (s, e) in &units {
        let u = &seq[*s..*e];
        match nal_type(u) {
            7 if sps_nal.is_none() => sps_nal = Some(u),
            8 if pps_nal.is_none() => pps_nal = Some(u),
            _ => {}
        }
    }
    let sps_nal = sps_nal.ok_or("keine SPS")?;
    let (rbsp, sps) = parse_sps(sps_nal).ok_or("SPS nicht lesbar")?;
    let pps = parse_pps(pps_nal.ok_or("keine PPS")?).ok_or("PPS nicht lesbar")?;
    if pps.sps_id != sps.id {
        return Err("PPS gehört zu anderer SPS".into());
    }

    // Bilder in Scheiben zerlegen
    let mut sliced: Vec<Vec<&[u8]>> = Vec::new();
    for (i, f) in frames.iter().take(MAX_FRAMES).enumerate() {
        let (_, us) = split(f).ok_or_else(|| format!("Bild {i} nicht zerlegbar ({} Byte)", f.len()))?;
        let mut v = Vec::new();
        for (s, e) in us {
            let u = &f[s..e];
            match nal_type(u) {
                1 | 5 => v.push(u),
                // eigene SPS/PPS im Bild: dann gelten die, nicht prüfbar
                t @ (7 | 8) if u != sps_nal && Some(u) != pps_nal => {
                    return Err(format!("Bild {i}: abweichende {} im Bild", if t == 7 { "SPS" } else { "PPS" }));
                }
                _ => {}
            }
        }
        sliced.push(v);
    }
    if !sliced.first().is_some_and(|f| f.iter().any(|u| nal_type(u) == 5)) {
        return Err("erstes Bild ohne IDR".into());
    }

    let quick = &sliced[..sliced.len().min(CHECK_FRAMES)];
    match fits(quick, &sps, sps.order, &pps) {
        Some(true) => return Ok(Check::Fine),
        None => return Err("Bildkopf nicht lesbar (erste Bilder)".into()),
        Some(false) => {}
    }

    let mut found: Vec<Order> = Vec::new();
    for fnb in 4..=16 {
        for (pt, lsb) in std::iter::once((2, 0)).chain((4..=16).map(|l| (0, l))) {
            let o = Order { frame_num_bits: fnb, poc_type: pt, poc_lsb_bits: lsb };
            if o == sps.order {
                continue;
            }
            if fits(quick, &sps, o, &pps) == Some(true) {
                found.push(o);
            }
        }
    }
    // was den Schnelltest besteht, muss auch den Rest bestehen
    found.retain(|&o| fits(&sliced, &sps, o, &pps) == Some(true));
    if found.len() != 1 {
        return Ok(Check::Broken);
    }
    let to = found[0];
    let new_sps = write_sps(&rbsp, &sps, to);
    // Gegenprobe: die neue SPS muss sich wieder lesen lassen und die neuen Werte tragen
    let (_, back) = parse_sps(&new_sps).ok_or("neue SPS nicht lesbar")?;
    if back.order != to || back.id != sps.id {
        return Ok(Check::Broken);
    }
    let old_sps = sps_nal.to_vec();
    let seq = rebuild(seq, |u| (u == old_sps.as_slice()).then(|| new_sps.clone())).ok_or("Kodier-Daten nicht neu zusammensetzbar")?;
    Ok(Check::Fixed(Fix { seq, old_sps, new_sps, from: sps.order, to }))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Echte Encoder-Daten: Kodier-Daten des Encoders und die
    // Anfänge der ersten 240 Bilder (Annex-B, je Einheit auf 160 Byte gekürzt).
    const SAMPLE: &[u8] = include_bytes!("testdata/encoder_sample.bin");

    fn load(d: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
        // Format: u32 Länge + Daten, erst Kodier-Daten, dann Bilder
        let mut out = Vec::new();
        let mut i = 0;
        while i + 4 <= d.len() {
            let n = u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]) as usize;
            out.push(d[i + 4..i + 4 + n].to_vec());
            i += 4 + n;
        }
        let seq = out.remove(0);
        (seq, out)
    }

    #[test]
    fn mismatched_header_is_fixed() {
        let (seq, frames) = load(SAMPLE);
        let refs: Vec<&[u8]> = frames.iter().map(|f| f.as_slice()).collect();
        let Check::Fixed(fix) = check(&seq, &refs) else { panic!("nicht berichtigt") };
        assert_eq!(fix.from, Order { frame_num_bits: 4, poc_type: 2, poc_lsb_bits: 0 });
        assert_eq!(fix.to, Order { frame_num_bits: 4, poc_type: 0, poc_lsb_bits: 5 });
        // berichtigte Daten bestehen die Prüfung
        assert!(matches!(check(&fix.seq, &refs), Check::Fine));
    }

    #[test]
    fn unknown_names_reason() {
        let (seq, frames) = load(SAMPLE);
        let mut refs: Vec<&[u8]> = frames.iter().map(|f| f.as_slice()).collect();
        refs.push(&[]);
        let (c, why) = check_why(&seq, &refs);
        assert!(matches!(c, Check::Unknown));
        assert!(why.is_some_and(|w| w.contains("nicht zerlegbar")));
    }

    #[test]
    fn length_prefixed_too() {
        let (seq, frames) = load(SAMPLE);
        let to_len = |b: &[u8]| {
            let (_, us) = split(b).unwrap();
            let mut o = Vec::new();
            for (s, e) in us {
                o.extend_from_slice(&((e - s) as u32).to_be_bytes());
                o.extend_from_slice(&b[s..e]);
            }
            o
        };
        let seq = to_len(&seq);
        let frames: Vec<Vec<u8>> = frames.iter().map(|f| to_len(f)).collect();
        let refs: Vec<&[u8]> = frames.iter().map(|f| f.as_slice()).collect();
        let Check::Fixed(fix) = check(&seq, &refs) else { panic!("nicht berichtigt") };
        assert!(split(&fix.seq).is_some_and(|(f, _)| f == Framing::Length4));
        assert!(matches!(check(&fix.seq, &refs), Check::Fine));
    }

    #[test]
    fn garbage_is_harmless() {
        assert!(matches!(check(&[], &[]), Check::Unknown));
        assert!(matches!(check(&[0, 0, 1, 0x67], &[&[0, 0, 1, 0x65, 0xff]]), Check::Unknown));
        let mut x = 12345u32;
        for len in 0..300 {
            let mut v = Vec::new();
            for _ in 0..len {
                x = x.wrapping_mul(1103515245).wrapping_add(12345);
                v.push((x >> 16) as u8);
            }
            let _ = check(&v, &[&v, &v]);
            let mut w = vec![0, 0, 0, 1, 0x67];
            w.extend_from_slice(&v);
            let _ = check(&w, &[&w]);
        }
    }

    #[test]
    fn short_length_is_not_a_start_code() {
        // Länge 0x0000_01A0 beginnt mit 00 00 01
        let mut v = vec![0, 0, 1, 0xA0, 0x41];
        v.extend(std::iter::repeat_n(0x55, 0x1A0 - 1));
        let (f, u) = split(&v).unwrap();
        assert_eq!(f, Framing::Length4);
        assert_eq!(u, vec![(4, 4 + 0x1A0)]);
        let (f, _) = split(&[0, 0, 0, 1, 0x09, 0x10, 0, 0, 0, 1, 0x65, 0x88]).unwrap();
        assert_eq!(f, Framing::AnnexB);
    }

    #[test]
    fn escape_roundtrip() {
        let r = [0u8, 0, 1, 0, 0, 0, 0, 3, 5];
        assert_eq!(unescape(&escape(&r), 100), r);
    }
}
