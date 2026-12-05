//! Speicherplatz: Welche Ordner und Dateien belegen die Platte? Nur Anzeige, nichts wird gelöscht.

use std::os::windows::fs::MetadataExt;
use std::sync::atomic::{AtomicU64, Ordering};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK};

use crate::gfx::Rgba;
use crate::settings::{buttons_right, prune_regions, Act, P, CX, C_FAINT, C_FG, C_MUTED};
use crate::text::Weight;
use crate::tools::{fmt_size, T};
use crate::util::{trim_nul, wide};
use crate::{bg, shell, tool_state};

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const MAX_NODES: usize = 3_000_000;
const TOP_FILES: usize = 30;
const SHOW_CHILDREN: usize = 200;
const MAX_ROWS: usize = 5000;

struct Node {
    name: String,
    parent: u32,
    size: u64,
    own: u64,
    kids: Vec<u32>,
}

struct Tree {
    nodes: Vec<Node>,
    big: Vec<(u64, String)>,
    unread: u32,
}

impl Tree {
    fn path(&self, mut i: u32) -> String {
        let mut parts = Vec::new();
        loop {
            parts.push(self.nodes[i as usize].name.as_str());
            if i == 0 {
                break;
            }
            i = self.nodes[i as usize].parent;
        }
        parts.reverse();
        let mut p = parts[0].trim_end_matches('\\').to_string();
        for x in &parts[1..] {
            p.push('\\');
            p.push_str(x);
        }
        if parts.len() == 1 && p.len() == 2 {
            p.push('\\');
        }
        p
    }
}

struct Drive {
    root: String,
    label: String,
    free: u64,
    total: u64,
}

#[derive(Default)]
struct State {
    drives: Vec<Drive>,
    tree: Option<Tree>,
    /// aufgeklappte Ordner (Index = Knoten)
    open: Vec<bool>,
    busy: bool,
    scanning: String,
}

tool_state!(State);

static GEN: AtomicU64 = AtomicU64::new(0);
static DIRS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);

pub fn busy() -> bool {
    with(|s| s.busy).unwrap_or(false)
}

fn drives() -> Vec<Drive> {
    let mask = unsafe { GetLogicalDrives() };
    let mut v = Vec::new();
    for i in 0..26 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + i as u8) as char);
        let w = wide(&root);
        let t = unsafe { GetDriveTypeW(w.as_ptr()) };
        if t != 3 && t != 2 {
            continue; // nur feste und Wechsel-Laufwerke (keine Netz- oder CD-Laufwerke)
        }
        let (mut free, mut total) = (0u64, 0u64);
        if unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) } == 0 {
            continue;
        }
        let mut name = [0u16; 64];
        unsafe {
            GetVolumeInformationW(w.as_ptr(), name.as_mut_ptr(), name.len() as u32, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0)
        };
        let label = String::from_utf16_lossy(trim_nul(&name));
        v.push(Drive { root, label, free, total });
    }
    v
}

pub fn opened() {
    let d = drives();
    with(|s| s.drives = d);
}

fn scan(root: String, gen: u64) -> Option<Tree> {
    DIRS.store(0, Ordering::Relaxed);
    BYTES.store(0, Ordering::Relaxed);
    let mut nodes = vec![Node { name: root.clone(), parent: 0, size: 0, own: 0, kids: Vec::new() }];
    let mut stack: Vec<(u32, String)> = vec![(0, root)];
    let mut big: Vec<(u64, String)> = Vec::new();
    let mut unread = 0u32;
    while let Some((idx, path)) = stack.pop() {
        if GEN.load(Ordering::Relaxed) != gen {
            return None; // abgebrochen
        }
        DIRS.fetch_add(1, Ordering::Relaxed);
        let Ok(rd) = std::fs::read_dir(&path) else {
            unread += 1;
            continue;
        };
        let mut own = 0u64;
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            if md.is_dir() {
                // Verknüpfte Ordner (Junctions, Links) nicht verfolgen: sonst doppelt gezählt
                if md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || nodes.len() >= MAX_NODES {
                    continue;
                }
                let child = nodes.len() as u32;
                nodes.push(Node { name: name.clone(), parent: idx, size: 0, own: 0, kids: Vec::new() });
                nodes[idx as usize].kids.push(child);
                let p = if path.ends_with('\\') { format!("{path}{name}") } else { format!("{path}\\{name}") };
                stack.push((child, p));
            } else {
                let sz = md.len();
                own += sz;
                if big.len() < TOP_FILES || sz > big.last().map_or(0, |b| b.0) {
                    let p = if path.ends_with('\\') { format!("{path}{name}") } else { format!("{path}\\{name}") };
                    big.push((sz, p));
                    big.sort_by_key(|b| std::cmp::Reverse(b.0));
                    big.truncate(TOP_FILES);
                }
            }
        }
        nodes[idx as usize].own = own;
        nodes[idx as usize].size = own;
        BYTES.fetch_add(own, Ordering::Relaxed);
    }
    // Größen nach oben aufsummieren (Kinder stehen immer hinter ihren Eltern)
    for i in (1..nodes.len()).rev() {
        let (p, s) = (nodes[i].parent as usize, nodes[i].size);
        nodes[p].size += s;
    }
    let sizes: Vec<u64> = nodes.iter().map(|n| n.size).collect();
    for n in &mut nodes {
        n.kids.sort_by(|a, b| sizes[*b as usize].cmp(&sizes[*a as usize]));
    }
    Some(Tree { nodes, big, unread })
}

fn start(root: String) {
    let gen = GEN.fetch_add(1, Ordering::Relaxed) + 1;
    with(|s| {
        s.busy = true;
        s.tree = None;
        s.open.clear();
        s.scanning = root.clone();
    });
    bg::run(move || {
        let t = scan(root, gen);
        Box::new(move || {
            if GEN.load(Ordering::Relaxed) == gen {
                with(|s| {
                    s.busy = false;
                    s.open = vec![false; t.as_ref().map_or(0, |t| t.nodes.len())];
                    s.tree = t;
                });
            }
        })
    });
}

pub fn act(hwnd: HWND, t: T) {
    match t {
        T::DiskDrive(i) => {
            if let Some(Some(r)) = with(|s| s.drives.get(i).map(|d| d.root.clone())) {
                start(r);
            }
        }
        T::DiskPick => {
            if let Some(p) = shell::browse_folder(hwnd, tr!("Welchen Ordner untersuchen?", "Which folder should be analyzed?")) {
                if crate::config::folder_allowed(&p) {
                    start(p);
                } else {
                    shell::message(hwnd, tr!("Nur Ordner auf lokalen Laufwerken.", "Only folders on local drives."), MB_ICONWARNING | MB_OK);
                }
            }
        }
        // Ordner auf-/zuklappen
        T::DiskOpen(n) => {
            with(|s| {
                if let Some(o) = s.open.get_mut(n as usize) {
                    *o = !*o;
                }
            });
        }
        T::DiskCollapse => {
            with(|s| s.open.iter_mut().for_each(|o| *o = false));
        }
        T::DiskShow(n) => {
            if let Some(Some(p)) = with(|s| s.tree.as_ref().map(|t| t.path(n))) {
                if n == 0 {
                    shell::open(&wide(&p));
                } else {
                    shell::show_in_explorer(&wide(&p));
                }
            }
        }
        T::DiskFile(i) => {
            if let Some(Some(p)) = with(|s| s.tree.as_ref().and_then(|t| t.big.get(i).map(|b| b.1.clone()))) {
                shell::show_in_explorer(&wide(&p));
            }
        }
        _ => {}
    }
    crate::settings::invalidate();
}

fn bar(p: &mut P, x: f32, y: f32, w: f32, frac: f32) {
    let r = p.rf(x, y, w, 6.0);
    p.c.fill_rrect(r, 3.0 * p.s, Rgba::new(255, 255, 255, 22));
    let acc = p.accent;
    let r2 = p.rf(x, y, (w * frac.clamp(0.0, 1.0)).max(6.0), 6.0);
    p.c.fill_rrect(r2, 3.0 * p.s, acc);
}

pub fn page(p: &mut P, scroll: i32) -> i32 {
    let x = CX;
    let w = p.w - 34.0 - x;
    let top = 76.0;
    let view_h = p.h - 24.0 - top;
    let clip = p.r(x - 2.0, top, w + 4.0, view_h);
    p.c.set_clip(Some(clip));
    let before = p.regions.len();
    let y0 = top - scroll as f32 / p.s;
    let mut y = y0;
    ST.with(|c| {
        let Ok(s) = c.try_borrow() else { return };
        // Laufwerke
        let n = s.drives.len().max(1);
        let cols = n.min(3);
        let dw = (w - (cols as f32 - 1.0) * 10.0) / cols as f32;
        for (i, d) in s.drives.iter().enumerate() {
            let (cx, cy) = (x + (i % cols) as f32 * (dw + 10.0), y + (i / cols) as f32 * 76.0);
            let a = Act::Tool(T::DiskDrive(i));
            let r = p.rf(cx, cy, dw, 66.0);
            let col = if p.hot(a) { Rgba::hex(0x2B2B31, 255) } else { crate::settings::C_CARD };
            p.c.fill_rrect(r, 10.0 * p.s, col);
            let title = if d.label.is_empty() { d.root.trim_end_matches('\\').to_string() } else { format!("{} {}", d.root.trim_end_matches('\\'), d.label) };
            p.text_c(&title, cx + 14.0, cy + 18.0, 13.0, Weight::Semi, C_FG, dw - 28.0);
            p.text_c(&trf!("{} frei von {}", "{} free of {}", fmt_size(d.free), fmt_size(d.total)), cx + 14.0, cy + 36.0, 11.5, Weight::Normal, C_MUTED, dw - 28.0);
            bar(p, cx + 14.0, cy + 50.0, dw - 28.0, 1.0 - d.free as f32 / d.total.max(1) as f32);
            let rr = p.r(cx, cy, dw, 66.0);
            p.region(rr, a);
        }
        y += s.drives.len().div_ceil(cols).max(1) as f32 * 76.0;
        p.button(x, y, tr!("Ordner wählen …", "Choose folder …"), 0, Act::Tool(T::DiskPick));
        y += 48.0;

        if s.busy {
            let msg = trf!(
                "{} wird gelesen … {} Ordner, {}",
                "Reading {} … {} folders, {}",
                s.scanning,
                DIRS.load(Ordering::Relaxed),
                fmt_size(BYTES.load(Ordering::Relaxed))
            );
            p.text_c(&msg, x, y + 8.0, 12.5, Weight::Normal, C_MUTED, w);
            y += 30.0;
            return;
        }
        let Some(t) = &s.tree else {
            p.text_c(tr!("Laufwerk anklicken – BitCubby zeigt, welche Ordner wie viel Platz belegen.", "Click a drive – BitCubby shows which folders take up how much space."), x, y + 8.0, 12.5, Weight::Normal, C_MUTED, w);
            y += 30.0;
            return;
        };
        let root = &t.nodes[0];
        // Kopf: Pfad, Größe, Knöpfe
        let mut btns: Vec<(&str, u8, Act)> = vec![(tr!("Im Explorer", "In Explorer"), 0, Act::Tool(T::DiskShow(0)))];
        if s.open.iter().any(|o| *o) {
            btns.push((tr!("Alle zuklappen", "Collapse all"), 0, Act::Tool(T::DiskCollapse)));
        }
        let left = buttons_right(p, x + w, y, &btns);
        p.text_c(&t.path(0), x, y + 10.0, 13.5, Weight::Semi, C_FG, left - x - 10.0);
        p.text_c(&fmt_size(root.size), x, y + 28.0, 11.5, Weight::Normal, C_MUTED, 200.0);
        y += 46.0;
        if t.unread > 0 {
            p.text_c(&trf!("{} Ordner ohne Leserecht übersprungen (z. B. Systemordner).", "{} folders without read access skipped (e.g. system folders).", t.unread), x, y, 11.0, Weight::Normal, C_FAINT, w);
            y += 18.0;
        }

        // Sichtbare Zeilen als Baum: (Knoten oder None = „Dateien direkt hier“, Tiefe, Elternknoten)
        let mut rows: Vec<(Option<u32>, usize, u32)> = Vec::new();
        fn walk(t: &Tree, open: &[bool], n: u32, depth: usize, rows: &mut Vec<(Option<u32>, usize, u32)>) {
            let node = &t.nodes[n as usize];
            for &k in node.kids.iter().take(SHOW_CHILDREN) {
                if rows.len() >= MAX_ROWS {
                    return;
                }
                rows.push((Some(k), depth, n));
                if open.get(k as usize).copied().unwrap_or(false) {
                    walk(t, open, k, depth + 1, rows);
                }
            }
            if node.own > 0 && !node.kids.is_empty() && rows.len() < MAX_ROWS {
                rows.push((None, depth, n));
            }
        }
        walk(t, &s.open, 0, 0, &mut rows);

        let rh = 38.0;
        p.card(x, y, w, rh * rows.len().max(1) as f32);
        if rows.is_empty() {
            p.text_c(tr!("Keine Unterordner.", "No subfolders."), x + 18.0, y + rh / 2.0, 12.5, Weight::Normal, C_MUTED, w);
        }
        let sw = 80.0;
        let bar_w = 120.0;
        for (k, (id, depth, parent)) in rows.iter().enumerate() {
            let ry = y + k as f32 * rh;
            if ry + rh < top || ry > top + view_h {
                continue;
            }
            if k > 0 {
                p.line(x + 16.0, ry, w - 32.0);
            }
            let ind = x + 14.0 + *depth as f32 * 18.0;
            let (name, size, has_kids, open) = match id {
                Some(i) => {
                    let n = &t.nodes[*i as usize];
                    (n.name.as_str(), n.size, !n.kids.is_empty(), s.open.get(*i as usize).copied().unwrap_or(false))
                }
                None => (tr!("(Dateien direkt in diesem Ordner)", "(files directly in this folder)"), t.nodes[*parent as usize].own, false, false),
            };
            if let Some(i) = id {
                let a = Act::Tool(T::DiskOpen(*i));
                let show = Act::Tool(T::DiskShow(*i));
                let hot = p.hot(a) || p.hot(show);
                if hot {
                    let r = p.rf(x + 4.0, ry + 2.0, w - 8.0, rh - 4.0);
                    p.c.fill_rrect(r, 7.0 * p.s, Rgba::new(255, 255, 255, 10));
                }
                let rr = p.r(x, ry, w, rh);
                p.region(rr, a);
                if has_kids {
                    p.text_c(if open { "▼" } else { "►" }, ind, ry + rh / 2.0, 8.5, Weight::Normal, C_MUTED, 14.0); // WGL4-Zeichen, in Segoe UI enthalten
                }
                // „Zeigen“ öffnet den Ordner im Explorer (nur bei Maus darüber sichtbar)
                if hot {
                    let tw = p.text_w(tr!("Zeigen", "Show"), 11.5, Weight::Semi);
                    let bx = x + w - 18.0 - sw - bar_w - 30.0 - tw;
                    p.text_c(tr!("Zeigen", "Show"), bx, ry + rh / 2.0, 11.5, Weight::Semi, p.accent, tw + 4.0);
                    let br = p.r(bx - 6.0, ry, tw + 12.0, rh);
                    p.region(br, show);
                }
            }
            let total = t.nodes[*parent as usize].size.max(1) as f32;
            let pct = size as f32 / total;
            let name_w = (x + w - 18.0 - sw - bar_w - 100.0) - (ind + 16.0);
            p.text_c(name, ind + 16.0, ry + rh / 2.0, 12.5, if id.is_some() { Weight::Semi } else { Weight::Normal }, if id.is_some() { C_FG } else { C_MUTED }, name_w);
            let sz = fmt_size(size);
            let tw = p.text_w(&sz, 12.0, Weight::Normal);
            p.text_c(&sz, x + w - 18.0 - tw, ry + rh / 2.0, 12.0, Weight::Normal, C_MUTED, sw);
            bar(p, x + w - 18.0 - sw - bar_w, ry + rh / 2.0 - 3.0, bar_w - 40.0, pct);
            p.text_c(&format!("{:.0} %", pct * 100.0), x + w - 18.0 - sw - 36.0, ry + rh / 2.0, 10.5, Weight::Normal, C_FAINT, 34.0);
        }
        y += rh * rows.len().max(1) as f32;
        if rows.len() >= MAX_ROWS {
            p.text_c(tr!("Sehr viele Zeilen aufgeklappt – einige werden nicht angezeigt.", "Very many rows expanded – some are not shown."), x, y + 12.0, 11.0, Weight::Normal, C_FAINT, w);
            y += 20.0;
        }

        // größte Dateien
        if !t.big.is_empty() {
            y += 26.0;
            p.text_c(tr!("Größte Dateien", "Largest files"), x, y + 8.0, 14.0, Weight::Semi, C_FG, w);
            y += 26.0;
            let rh = 44.0;
            let n = t.big.len().min(20);
            p.card(x, y, w, rh * n as f32);
            for (k, (sz, path)) in t.big.iter().take(n).enumerate() {
                let ry = y + k as f32 * rh;
                if k > 0 {
                    p.line(x + 16.0, ry, w - 32.0);
                }
                if ry + rh < top || ry > top + view_h {
                    continue;
                }
                let left = buttons_right(p, x + w - 12.0, ry + 6.0, &[(tr!("Zeigen", "Show"), 0, Act::Tool(T::DiskFile(k)))]);
                let s2 = fmt_size(*sz);
                let tw = p.text_w(&s2, 12.0, Weight::Normal);
                p.text_c(&s2, left - 10.0 - tw, ry + rh / 2.0, 12.0, Weight::Normal, C_MUTED, 100.0);
                let name = path.rsplit('\\').next().unwrap_or(path);
                p.text_c(name, x + 18.0, ry + 15.0, 12.5, Weight::Semi, C_FG, left - x - tw - 40.0);
                p.text_c(path, x + 18.0, ry + 31.0, 10.5, Weight::Normal, C_MUTED, left - x - tw - 40.0);
            }
            y += rh * n as f32;
        }
        y += 20.0;
    });
    p.c.set_clip(None);
    prune_regions(p, before, clip);
    (((y - y0) - view_h) * p.s).max(0.0) as i32
}
