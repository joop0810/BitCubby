//! Aussehen eines Bereichs: Maße, Aufteilung und Zeichnen. Plattformunabhängig.

use crate::gfx::*;
use crate::style::*;

#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub s: f32,
    /// Rand um den sichtbaren Körper für den Schatten
    pub margin: i32,
    pub header: i32,
    pub pad: i32,
    pub icon: i32,
    pub cell_w: i32,
    pub cell_h: i32,
    pub title_px: i32,
    pub label_px: i32,
    #[allow(dead_code)]
    pub line_h: i32,
    /// Maximale Breite einer Beschriftung
    pub label_w: i32,
}

pub fn metrics(st: &Style, dpi: u32) -> Metrics {
    let s = dpi.max(48) as f32 / 96.0;
    let px = |v: f32| (v * s).round() as i32;
    let icon = px(match st.icon {
        IconSize::S => 32.0,
        IconSize::M => 48.0,
        IconSize::L => 64.0,
    });
    let label_px = px(12.0);
    let line_h = (label_px as f32 * 1.36).ceil() as i32;
    let cell_w = icon + px(42.0);
    Metrics {
        s,
        margin: if st.shadow && st.theme != Theme::Minimal { px(24.0) } else { px(2.0) },
        header: px(34.0),
        pad: px(8.0),
        icon,
        cell_w,
        cell_h: icon + px(18.0) + 2 * line_h,
        title_px: px(12.5),
        label_px,
        line_h,
        label_w: cell_w - px(8.0),
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub body: RectI,
    pub header: Option<RectI>,
    pub grid: RectI,
    pub cols: i32,
    pub cell_w: i32,
    pub cell_h: i32,
    pub rows: i32,
}

pub fn layout(m: &Metrics, win_w: i32, win_h: i32, n_items: usize, show_header: bool) -> Layout {
    let body = RectI::new(m.margin, m.margin, (win_w - 2 * m.margin).max(1), (win_h - 2 * m.margin).max(1));
    let header = show_header.then(|| RectI::new(body.x, body.y, body.w, m.header.min(body.h)));
    let top = body.y + if show_header { m.header } else { 0 };
    let grid = RectI::new(body.x + m.pad, top + m.pad, (body.w - 2 * m.pad).max(1), (body.bottom() - top - 2 * m.pad).max(0));
    let cols = (grid.w / m.cell_w).max(1);
    let n = n_items as i32;
    Layout { body, header, grid, cols, cell_w: grid.w / cols, cell_h: m.cell_h, rows: (n + cols - 1) / cols }
}

impl Layout {
    pub fn cell(&self, i: usize, scroll: i32) -> RectI {
        let (row, col) = (i as i32 / self.cols, i as i32 % self.cols);
        RectI::new(self.grid.x + col * self.cell_w, self.grid.y + row * self.cell_h - scroll, self.cell_w, self.cell_h)
    }
    pub fn max_scroll(&self) -> i32 {
        (self.rows * self.cell_h - self.grid.h).max(0)
    }
    pub fn hit(&self, x: i32, y: i32, scroll: i32, n: usize) -> Option<usize> {
        if !self.grid.contains(x, y) {
            return None;
        }
        let col = (x - self.grid.x) / self.cell_w;
        let row = (y - self.grid.y + scroll) / self.cell_h;
        if col >= self.cols || row < 0 {
            return None;
        }
        let i = (row * self.cols + col) as usize;
        (i < n).then_some(i)
    }
}

pub struct ItemVis<'a> {
    pub icon: Option<&'a Image>,
    pub label: Option<&'a Mask>,
    pub label_shadow: Option<&'a Mask>,
    pub web: bool,
    pub spoof: bool,
    pub more: bool,
}

pub struct Frame<'a> {
    pub style: &'a Style,
    pub m: &'a Metrics,
    pub l: &'a Layout,
    pub title: Option<&'a Mask>,
    pub title_shadow: Option<&'a Mask>,
    pub count: Option<&'a Mask>,
    pub message: Option<&'a Mask>,
    pub items: &'a [ItemVis<'a>],
    pub hover: Option<usize>,
    pub selected: Option<usize>,
    pub inside: bool,
    pub scroll: i32,
    pub rolled: bool,
    /// Titelzeile zeichnen (bei „Titel nur bei Maus“ sonst nur Platz freihalten)
    pub header_visible: bool,
    pub mark_web: bool,
    pub mark_spoof: bool,
}

const C_WEB: Rgba = Rgba::new(232, 145, 45, 255);
const C_SPOOF: Rgba = Rgba::new(225, 65, 65, 255);

/// Zeichnet den Bereich. `backdrop(x, y)` liefert die (weichgezeichnete) Farbe
/// des Hintergrundbilds unter dem Canvas-Pixel, falls bekannt.
pub fn draw(c: &mut Canvas, f: &Frame, backdrop: &dyn Fn(i32, i32) -> Option<[f32; 3]>) {
    let st = f.style;
    let pal = palette(st.theme);
    let s = f.m.s;
    let body = f.l.body.f();
    let rad = (st.radius as f32 * s).min(body.h * 0.5);
    let line = s.max(1.0).round();
    let accent = Rgba::hex(st.accent, 255);

    // Schatten und Hintergrund
    if st.theme == Theme::Minimal {
        // fast unsichtbar, damit Klicks zwischen den Symbolen ankommen
        c.fill_rrect(body, rad, Rgba::new(0, 0, 0, 1));
        if f.inside {
            c.fill_rrect(body, rad, Rgba::new(255, 255, 255, 14));
            c.stroke_rrect(body, rad, line, pal.border);
        } else if f.items.is_empty() {
            // Leerer Bereich: sonst wäre er unsichtbar – als Ablagefläche zeigen
            c.fill_rrect(body, rad, Rgba::new(0, 0, 0, 40));
            c.stroke_rrect(body, rad, line, pal.border.with_a(110));
        }
    } else {
        if st.shadow {
            c.shadow_rrect(body, rad, 14.0 * s, 7.0 * s, Rgba::new(0, 0, 0, pal.shadow));
        }
        let op = st.opacity as f32 / 100.0;
        let [tr, tg, tb] = pal.tint.map(|v| v as f32);
        let centre = (f.l.body.x + f.l.body.w / 2, f.l.body.y + f.l.body.h / 2);
        if st.blur && backdrop(centre.0, centre.1).is_some() {
            // Glas: weichgezeichnetes Hintergrundbild, eingefärbt
            c.paint_rrect(body, rad, |x, y| {
                let [br, bg, bb] = backdrop(x, y).unwrap_or([tr, tg, tb]);
                [br + (tr - br) * op, bg + (tg - bg) * op, bb + (tb - bb) * op, 255.0]
            });
        } else {
            c.fill_rrect(body, rad, Rgba::new(pal.tint[0], pal.tint[1], pal.tint[2], ((op * 255.0).round() as u8).max(1)));
        }
        c.stroke_rrect(body, rad, line, pal.border);
    }

    let text_shadow = Rgba::new(0, 0, 0, pal.label_shadow);

    // Titelleiste
    if let Some(h) = f.l.header.filter(|_| f.header_visible) {
        if !f.rolled {
            c.fill_rect(RectI::new(h.x + (rad * 0.5) as i32, h.bottom() - line as i32, h.w - rad as i32, line as i32), pal.divider);
        }
        let sq = (6.0 * s).round();
        let gap = (8.0 * s).round() as i32;
        let tw = f.title.map_or(0, |m| m.w);
        let cw = f.count.map_or(0, |m| m.w);
        let inner = (14.0 * s) as i32;
        let start = match st.align {
            Align::Left => h.x + inner,
            Align::Center => h.x + (h.w - (sq as i32 + gap + tw + gap + cw)) / 2,
        };
        let cy = h.y + h.h / 2;
        c.fill_rrect(RectF { x: start as f32, y: cy as f32 - sq / 2.0, w: sq, h: sq }, 1.5 * s, accent);
        if let Some(t) = f.title {
            let tx = start + sq as i32 + gap;
            let ty = cy - t.h / 2;
            if let (Some(sh), true) = (f.title_shadow, pal.label_shadow > 0) {
                let r = (sh.w - t.w) / 2;
                c.draw_mask(sh, tx - r, ty - r + line as i32, text_shadow);
            }
            c.draw_mask(t, tx, ty, pal.fg);
        }
        if let Some(n) = f.count {
            let nx = match st.align {
                Align::Left => h.right() - inner - n.w,
                Align::Center => start + sq as i32 + gap + tw + gap,
            };
            c.draw_mask(n, nx, cy - n.h / 2, pal.muted);
        }
    }
    if f.rolled {
        return;
    }

    // Inhalt
    c.set_clip(Some(RectI::new(f.l.body.x, f.l.grid.y - f.m.pad / 2, f.l.body.w, f.l.grid.h + f.m.pad)));
    if let Some(msg) = f.message {
        let g = f.l.grid;
        c.draw_mask(msg, g.x + (g.w - msg.w) / 2, g.y + (g.h - msg.h) / 2, pal.muted);
    }
    let first = (f.scroll / f.l.cell_h).max(0) as usize * f.l.cols as usize;
    let last = (((f.scroll + f.l.grid.h) / f.l.cell_h + 1) as usize + 1) * f.l.cols as usize;
    for i in first..last.min(f.items.len()) {
        let it = &f.items[i];
        let cell = f.l.cell(i, f.scroll);
        let hl = cell.inset((2.0 * s) as i32).f();
        if f.selected == Some(i) {
            c.fill_rrect(hl, 8.0 * s, pal.hover);
            c.stroke_rrect(hl, 8.0 * s, line, accent.with_a(110));
        } else if f.hover == Some(i) {
            c.fill_rrect(hl, 8.0 * s, pal.hover);
        }
        let ix = cell.x + (cell.w - f.m.icon) / 2;
        let iy = cell.y + (8.0 * s) as i32;
        if let Some(img) = it.icon {
            c.draw_image(img, ix + (f.m.icon - img.w) / 2, iy + (f.m.icon - img.h) / 2, 1.0);
        }
        let dot = if it.spoof && f.mark_spoof {
            Some(C_SPOOF)
        } else if it.web && f.mark_web {
            Some(C_WEB)
        } else {
            None
        };
        if let Some(col) = dot {
            let r = 4.5 * s;
            let (dx, dy) = ((ix + f.m.icon) as f32 - r * 0.6, iy as f32 + r * 0.6);
            c.fill_circle(dx, dy, r + 1.5 * s, Rgba::new(0, 0, 0, 70));
            c.fill_circle(dx, dy, r, col);
        }
        if let Some(lb) = it.label {
            let lx = cell.x + (cell.w - lb.w) / 2;
            let ly = iy + f.m.icon + (6.0 * s) as i32;
            if let (Some(sh), true) = (it.label_shadow, pal.label_shadow > 0) {
                let r = (sh.w - lb.w) / 2;
                c.draw_mask(sh, lx - r, ly - r + line as i32, text_shadow);
            }
            c.draw_mask(lb, lx, ly, if it.more { accent } else { pal.fg });
        }
    }
    // Rollbalken, solange die Maus darüber ist
    let max = f.l.max_scroll();
    if max > 0 && f.inside {
        let g = f.l.grid;
        let total = (f.l.rows * f.l.cell_h) as f32;
        let th = (g.h as f32 * g.h as f32 / total).max(24.0 * s);
        let ty = g.y as f32 + (g.h as f32 - th) * (f.scroll as f32 / max as f32);
        let w = 3.0 * s;
        c.fill_rrect(RectF { x: (f.l.body.right() as f32) - w - 4.0 * s, y: ty, w, h: th }, w / 2.0, pal.fg.with_a(90));
    }
    c.set_clip(None);
}
