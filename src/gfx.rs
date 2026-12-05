//! Eigene kleine 2D-Grafik: geglättete Rundrechtecke, Schatten, Masken, Bilder.
//! Alle Pixel vormultipliziert (premultiplied) als BGRA in u32. Plattformunabhängig.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Rgba { r, g, b, a }
    }
    pub const fn hex(rgb: u32, a: u8) -> Self {
        Rgba { r: (rgb >> 16) as u8, g: (rgb >> 8) as u8, b: rgb as u8, a }
    }
    pub const fn with_a(self, a: u8) -> Self {
        Rgba { a, ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RectI {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl RectI {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        RectI { x, y, w, h }
    }
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
    pub fn f(&self) -> RectF {
        RectF { x: self.x as f32, y: self.y as f32, w: self.w as f32, h: self.h as f32 }
    }
    pub fn inset(&self, d: i32) -> RectI {
        RectI { x: self.x + d, y: self.y + d, w: (self.w - 2 * d).max(0), h: (self.h - 2 * d).max(0) }
    }
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn intersect(&self, o: &RectI) -> RectI {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        RectI { x, y, w: (self.right().min(o.right()) - x).max(0), h: (self.bottom().min(o.bottom()) - y).max(0) }
    }
}

/// Signierter Abstand eines Punktes zu einem Rundrechteck (negativ = innen).
pub fn sdf_rrect(px: f32, py: f32, r: &RectF, rad: f32) -> f32 {
    let hw = r.w * 0.5;
    let hh = r.h * 0.5;
    let rad = rad.min(hw).min(hh).max(0.0);
    let qx = (px - (r.x + hw)).abs() - (hw - rad);
    let qy = (py - (r.y + hh)).abs() - (hh - rad);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - rad
}

#[inline]
fn pack(r: f32, g: f32, b: f32, a: f32) -> u32 {
    let c = |v: f32| (v + 0.5).clamp(0.0, 255.0) as u32;
    c(b) | c(g) << 8 | c(r) << 16 | c(a) << 24
}

#[inline]
pub fn unpack(p: u32) -> [f32; 4] {
    [((p >> 16) & 0xff) as f32, ((p >> 8) & 0xff) as f32, (p & 0xff) as f32, (p >> 24) as f32]
}

/// "Source over" mit vormultiplizierter Quelle (Werte 0..255).
#[inline]
fn blend(dst: &mut u32, r: f32, g: f32, b: f32, a: f32) {
    if a <= 0.0 {
        return;
    }
    let ia = 1.0 - a / 255.0;
    let [dr, dg, db, da] = unpack(*dst);
    *dst = pack(r + dr * ia, g + dg * ia, b + db * ia, a + da * ia);
}

pub struct Canvas {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
    clip: RectI,
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Canvas {
        let (w, h) = (w.max(1), h.max(1));
        Canvas { w, h, px: vec![0; (w as usize) * (h as usize)], clip: RectI::new(0, 0, w, h) }
    }

    pub fn clear(&mut self, c: Rgba) {
        let a = c.a as f32 / 255.0;
        let v = pack(c.r as f32 * a, c.g as f32 * a, c.b as f32 * a, c.a as f32);
        self.px.fill(v);
    }

    pub fn set_clip(&mut self, r: Option<RectI>) {
        let full = RectI::new(0, 0, self.w, self.h);
        self.clip = r.map_or(full, |r| r.intersect(&full));
    }

    fn span(&self, r: &RectF, grow: f32) -> (i32, i32, i32, i32) {
        let c = &self.clip;
        (
            ((r.x - grow).floor() as i32).max(c.x),
            ((r.y - grow).floor() as i32).max(c.y),
            ((r.x + r.w + grow).ceil() as i32).min(c.right()),
            ((r.y + r.h + grow).ceil() as i32).min(c.bottom()),
        )
    }

    #[inline]
    fn at(&mut self, x: i32, y: i32) -> &mut u32 {
        &mut self.px[(y * self.w + x) as usize]
    }

    pub fn fill_rrect(&mut self, r: RectF, rad: f32, c: Rgba) {
        if c.a == 0 || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let (x0, y0, x1, y1) = self.span(&r, 1.0);
        let a = c.a as f32;
        for y in y0..y1 {
            for x in x0..x1 {
                let cov = (0.5 - sdf_rrect(x as f32 + 0.5, y as f32 + 0.5, &r, rad)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let al = a * cov / 255.0;
                    blend(self.at(x, y), c.r as f32 * al, c.g as f32 * al, c.b as f32 * al, a * cov);
                }
            }
        }
    }

    pub fn fill_rect(&mut self, r: RectI, c: Rgba) {
        self.fill_rrect(r.f(), 0.0, c);
    }

    /// Füllt ein Rundrechteck mit Farben aus `shader` (vormultipliziert, volle Deckung).
    pub fn paint_rrect(&mut self, r: RectF, rad: f32, mut shader: impl FnMut(i32, i32) -> [f32; 4]) {
        let (x0, y0, x1, y1) = self.span(&r, 1.0);
        for y in y0..y1 {
            for x in x0..x1 {
                let cov = (0.5 - sdf_rrect(x as f32 + 0.5, y as f32 + 0.5, &r, rad)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let [cr, cg, cb, ca] = shader(x, y);
                    blend(self.at(x, y), cr * cov, cg * cov, cb * cov, ca * cov);
                }
            }
        }
    }

    /// Kontur innen am Rand des Rundrechtecks.
    pub fn stroke_rrect(&mut self, r: RectF, rad: f32, width: f32, c: Rgba) {
        if c.a == 0 {
            return;
        }
        let (x0, y0, x1, y1) = self.span(&r, 1.0);
        let a = c.a as f32;
        for y in y0..y1 {
            for x in x0..x1 {
                let d = sdf_rrect(x as f32 + 0.5, y as f32 + 0.5, &r, rad);
                let cov = (0.5 - d).clamp(0.0, 1.0) - (0.5 - (d + width)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let al = a * cov / 255.0;
                    blend(self.at(x, y), c.r as f32 * al, c.g as f32 * al, c.b as f32 * al, a * cov);
                }
            }
        }
    }

    /// Weicher Schatten außerhalb des Rundrechtecks (scheint nicht durch den Körper durch).
    pub fn shadow_rrect(&mut self, r: RectF, rad: f32, blur: f32, dy: f32, c: Rgba) {
        if c.a == 0 || blur <= 0.0 {
            return;
        }
        let shifted = RectF { y: r.y + dy, ..r };
        let (x0, y0, x1, y1) = self.span(&shifted, blur * 2.6);
        let a = c.a as f32;
        for y in y0..y1 {
            for x in x0..x1 {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let body = (0.5 - sdf_rrect(fx, fy, &r, rad)).clamp(0.0, 1.0);
                if body >= 1.0 {
                    continue;
                }
                let d = sdf_rrect(fx, fy, &shifted, rad + blur * 0.5) + blur * 0.5;
                let t = (d.max(0.0) / blur).min(3.0);
                let s = a * (-t * t * 1.6).exp() * (1.0 - body);
                if s > 0.25 {
                    let al = s / 255.0;
                    blend(self.at(x, y), c.r as f32 * al, c.g as f32 * al, c.b as f32 * al, s);
                }
            }
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, rad: f32, c: Rgba) {
        self.fill_rrect(RectF { x: cx - rad, y: cy - rad, w: rad * 2.0, h: rad * 2.0 }, rad, c);
    }

    /// Zeichnet eine Graustufen-Maske (z. B. Text) in Farbe `c`.
    pub fn draw_mask(&mut self, m: &Mask, x: i32, y: i32, c: Rgba) {
        let r = RectI::new(x, y, m.w, m.h).intersect(&self.clip);
        let a = c.a as f32 / 255.0;
        for py in r.y..r.bottom() {
            for px in r.x..r.right() {
                let cov = m.a[((py - y) * m.w + (px - x)) as usize] as f32 * a;
                if cov > 0.0 {
                    let al = cov / 255.0;
                    blend(self.at(px, py), c.r as f32 * al, c.g as f32 * al, c.b as f32 * al, cov);
                }
            }
        }
    }

    pub fn draw_image(&mut self, img: &Image, x: i32, y: i32, opacity: f32) {
        let r = RectI::new(x, y, img.w, img.h).intersect(&self.clip);
        for py in r.y..r.bottom() {
            for px in r.x..r.right() {
                let [sr, sg, sb, sa] = unpack(img.px[((py - y) * img.w + (px - x)) as usize]);
                blend(self.at(px, py), sr * opacity, sg * opacity, sb * opacity, sa * opacity);
            }
        }
    }

    /// Kopiert einen Ausschnitt eines anderen Canvas hinein (ersetzt Pixel).
    pub fn put(&mut self, src: &Canvas, x: i32, y: i32) {
        let r = RectI::new(x, y, src.w, src.h).intersect(&self.clip);
        for py in r.y..r.bottom() {
            let s = ((py - y) * src.w + (r.x - x)) as usize;
            let d = (py * self.w + r.x) as usize;
            self.px[d..d + r.w as usize].copy_from_slice(&src.px[s..s + r.w as usize]);
        }
    }
}

/// Graustufen-Deckung, z. B. gerenderter Text.
#[derive(Clone, Debug)]
pub struct Mask {
    pub w: i32,
    pub h: i32,
    pub a: Vec<u8>,
}

impl Mask {
    /// Weichgezeichnete Kopie, um `rad` Pixel nach allen Seiten vergrößert.
    pub fn blurred(&self, rad: i32) -> Mask {
        let (w, h) = (self.w + 2 * rad, self.h + 2 * rad);
        let mut v = vec![0f32; (w * h) as usize];
        for y in 0..self.h {
            for x in 0..self.w {
                v[((y + rad) * w + x + rad) as usize] = self.a[(y * self.w + x) as usize] as f32;
            }
        }
        for _ in 0..2 {
            box_blur_1d(&mut v, w as usize, h as usize, rad.max(1) as usize, true);
            box_blur_1d(&mut v, w as usize, h as usize, rad.max(1) as usize, false);
        }
        Mask { w, h, a: v.into_iter().map(|f| (f + 0.5).clamp(0.0, 255.0) as u8).collect() }
    }
}

/// Bild mit vormultiplizierten BGRA-Pixeln.
#[derive(Clone, Debug)]
pub struct Image {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

impl Image {
    pub fn opaque_bounds(&self) -> Option<RectI> {
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, -1, -1);
        for y in 0..self.h {
            for x in 0..self.w {
                if self.px[(y * self.w + x) as usize] >> 24 > 8 {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x);
                    y1 = y1.max(y);
                }
            }
        }
        (x1 >= 0).then(|| RectI::new(x0, y0, x1 - x0 + 1, y1 - y0 + 1))
    }

    /// Hochwertig skalieren: Flächenmittel beim Verkleinern, bilinear beim Vergrößern.
    pub fn resized(&self, nw: i32, nh: i32) -> Image {
        let (nw, nh) = (nw.max(1), nh.max(1));
        let mut out = vec![0u32; (nw * nh) as usize];
        let sx = self.w as f32 / nw as f32;
        let sy = self.h as f32 / nh as f32;
        for y in 0..nh {
            for x in 0..nw {
                let px = if sx >= 1.0 && sy >= 1.0 {
                    let (x0, x1) = ((x as f32 * sx) as i32, (((x + 1) as f32 * sx) as i32).max((x as f32 * sx) as i32 + 1).min(self.w));
                    let (y0, y1) = ((y as f32 * sy) as i32, (((y + 1) as f32 * sy) as i32).max((y as f32 * sy) as i32 + 1).min(self.h));
                    let mut acc = [0f32; 4];
                    for yy in y0..y1 {
                        for xx in x0..x1 {
                            let p = unpack(self.px[(yy * self.w + xx) as usize]);
                            for k in 0..4 {
                                acc[k] += p[k];
                            }
                        }
                    }
                    let n = ((x1 - x0) * (y1 - y0)).max(1) as f32;
                    pack(acc[0] / n, acc[1] / n, acc[2] / n, acc[3] / n)
                } else {
                    let fx = ((x as f32 + 0.5) * sx - 0.5).clamp(0.0, (self.w - 1) as f32);
                    let fy = ((y as f32 + 0.5) * sy - 0.5).clamp(0.0, (self.h - 1) as f32);
                    let (ix, iy) = (fx as i32, fy as i32);
                    let (tx, ty) = (fx - ix as f32, fy - iy as f32);
                    let g = |xx: i32, yy: i32| unpack(self.px[(yy.min(self.h - 1) * self.w + xx.min(self.w - 1)) as usize]);
                    let (a, b, c, d) = (g(ix, iy), g(ix + 1, iy), g(ix, iy + 1), g(ix + 1, iy + 1));
                    let l = |k: usize| (a[k] * (1.0 - tx) + b[k] * tx) * (1.0 - ty) + (c[k] * (1.0 - tx) + d[k] * tx) * ty;
                    pack(l(0), l(1), l(2), l(3))
                };
                out[(y * nw + x) as usize] = px;
            }
        }
        Image { w: nw, h: nh, px: out }
    }
}

/// Gleitender Mittelwert in einer Richtung (für Weichzeichner).
pub fn box_blur_1d(v: &mut [f32], w: usize, h: usize, rad: usize, horizontal: bool) {
    let (n, m) = if horizontal { (h, w) } else { (w, h) };
    let idx = |line: usize, i: usize| if horizontal { line * w + i } else { i * w + line };
    let mut tmp = vec![0f32; m];
    let win = (2 * rad + 1) as f32;
    for line in 0..n {
        let mut sum = 0f32;
        for i in 0..=rad.min(m - 1) {
            sum += v[idx(line, i)];
        }
        // linker Rand: fehlende Werte als 0 (Masken) – für Bilder wird vorher gespiegelt
        for i in 0..m {
            tmp[i] = sum / win;
            let add = i + rad + 1;
            if add < m {
                sum += v[idx(line, add)];
            }
            if i >= rad {
                sum -= v[idx(line, i - rad)];
            }
        }
        for i in 0..m {
            v[idx(line, i)] = tmp[i];
        }
    }
}

/// Weichzeichner für RGB-Bilder mit Randbehandlung durch Klemmen.
pub fn blur_rgb(px: &mut [[f32; 3]], w: usize, h: usize, rad: usize, passes: usize) {
    if w == 0 || h == 0 {
        return;
    }
    let win = (2 * rad + 1) as f32;
    let mut tmp = vec![[0f32; 3]; w.max(h)];
    for _ in 0..passes {
        for horizontal in [true, false] {
            let (lines, len) = if horizontal { (h, w) } else { (w, h) };
            let idx = |line: usize, i: usize| if horizontal { line * w + i } else { i * w + line };
            for line in 0..lines {
                let get = |i: isize| px[idx(line, i.clamp(0, len as isize - 1) as usize)];
                let mut sum = [0f32; 3];
                for i in -(rad as isize)..=(rad as isize) {
                    let p = get(i);
                    for k in 0..3 {
                        sum[k] += p[k];
                    }
                }
                for i in 0..len {
                    tmp[i] = [sum[0] / win, sum[1] / win, sum[2] / win];
                    let add = get(i as isize + rad as isize + 1);
                    let sub = get(i as isize - rad as isize);
                    for k in 0..3 {
                        sum[k] += add[k] - sub[k];
                    }
                }
                for i in 0..len {
                    px[idx(line, i)] = tmp[i];
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rrect_coverage() {
        let mut c = Canvas::new(40, 40);
        c.fill_rrect(RectF { x: 5.0, y: 5.0, w: 30.0, h: 30.0 }, 8.0, Rgba::new(255, 0, 0, 255));
        assert_eq!(c.px[20 * 40 + 20], 0xFFFF0000);
        assert_eq!(c.px[0], 0);
        assert!(c.px[5 * 40 + 5] >> 24 < 40); // Ecke gerundet
    }
    #[test]
    fn resize_keeps_color() {
        let img = Image { w: 4, h: 4, px: vec![0xFF336699; 16] };
        let r = img.resized(2, 2);
        assert!(r.px.iter().all(|&p| p == 0xFF336699));
        let u = img.resized(8, 8);
        assert!(u.px.iter().all(|&p| p == 0xFF336699));
    }
}
