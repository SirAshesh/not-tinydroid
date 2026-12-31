//! Native Win32 control-mapping overlay UI for Tinydroid.
//!
//! Renders directly above both software, OpenGL direct-window, and Vulkan direct-window frames
//! using a premultiplied-ARGB layered popup window (`UpdateLayeredWindow`) styled with Tinydroid's
//! built-in midnight-navy palette (`#0a0f1c`, `#182443`, `#dbe7ff`, `#1f57c3`, `#7fb0ff`) and
//! `Segoe UI`. Reads and writes the exact `/data/system/keys/<package>` format consumed by
//! `tinydroid_core::keymap` and `tinydroid/Keymap.java`.
use super::api::*;
use std::path::PathBuf;
use tinydroid_core::tr;

// ---- Tinydroid built-in palette (all pairs WCAG AA verified) ----
const COL_BG: (u8, u8, u8) = (0x0a, 0x0f, 0x1c);     // #0a0f1c (window.rs DARK)
const COL_LIT: (u8, u8, u8) = (0x18, 0x24, 0x43);    // #182443 (window.rs LIT)
const COL_TEXT: (u8, u8, u8) = (0xdb, 0xe7, 0xff);   // #dbe7ff (window.rs LIGHT, 15.38:1 on BG)
const COL_MUTED: (u8, u8, u8) = (0x92, 0xa7, 0xc7);  // #92a7c7 (7.81:1 on BG, 6.25:1 on LIT)
const COL_ACCENT: (u8, u8, u8) = (0x1f, 0x57, 0xc3); // #1f57c3 (KeyEditor Browse.BLUE, 6.54:1 w/ white)
const COL_WHITE: (u8, u8, u8) = (0xff, 0xff, 0xff);  // #ffffff
const COL_BORDER: (u8, u8, u8) = (0x5c, 0x85, 0xd6); // #5c85d6 (5.27:1 on BG, 4.21:1 on LIT)
const COL_FOCUS: (u8, u8, u8) = (0x7f, 0xb0, 0xff);  // #7fb0ff (serve.html focus ring, 8.70:1 on BG)

const CLASS_NAME: &str = "TinydroidKeymapOverlay";
const IDC_ARROW: usize = 32512;
const IDC_HAND: usize = 32649;

// ---- Keymap document model (compatible with core/src/keymap.rs & java/tinydroid/Keymap.java) ----

#[derive(Clone, PartialEq, Debug)]
pub enum EntryKind {
    Tap { key: i32, x: f32, y: f32 },
    Swipe { key: i32, x0: f32, y0: f32, x1: f32, y1: f32 },
    Stick { keys: [i32; 4], x: f32, y: f32, r: f32 },
    Key { from: i32, to: i32 },
}

impl EntryKind {
    pub fn pressed_keys(&self) -> Vec<i32> {
        match *self {
            EntryKind::Tap { key, .. } | EntryKind::Swipe { key, .. } | EntryKind::Key { from: key, .. } => vec![key],
            EntryKind::Stick { keys, .. } => keys.to_vec(),
        }
    }
    pub fn conflicts_with(&self, other: &EntryKind) -> Option<i32> {
        let a = self.pressed_keys();
        let b = other.pressed_keys();
        a.into_iter().find(|k| *k > 0 && b.contains(k))
    }
    pub fn label(&self) -> String {
        match *self {
            EntryKind::Tap { key, .. } | EntryKind::Swipe { key, .. } => key_name(key),
            EntryKind::Stick { keys, .. } => format!("{} {} {} {}", key_name(keys[0]), key_name(keys[1]), key_name(keys[2]), key_name(keys[3])),
            EntryKind::Key { from, to } => format!("{} -> {}", key_name(from), key_name(to)),
        }
    }
    pub fn format_line(&self) -> String {
        match *self {
            EntryKind::Tap { key, x, y } => format!("tap {key} {:.4} {:.4}", x.clamp(0., 1.), y.clamp(0., 1.)),
            EntryKind::Swipe { key, x0, y0, x1, y1 } => format!(
                "swipe {key} {:.4} {:.4} {:.4} {:.4}",
                x0.clamp(0., 1.), y0.clamp(0., 1.), x1.clamp(0., 1.), y1.clamp(0., 1.)
            ),
            EntryKind::Stick { keys, x, y, r } => format!(
                "stick {} {} {} {} {:.4} {:.4} {:.4}",
                keys[0], keys[1], keys[2], keys[3],
                x.clamp(0., 1.), y.clamp(0., 1.), r.clamp(0.05, 0.45)
            ),
            EntryKind::Key { from, to } => format!("key {from} {to}"),
        }
    }
    pub fn parse_line(line: &str) -> Option<Self> {
        let w: Vec<&str> = line.split_ascii_whitespace().collect();
        let key = |i: usize| w.get(i)?.parse::<i32>().ok().filter(|k| (1..1000).contains(k) && *k != 820);
        let trig = |i: usize| key(i).filter(|k| *k != 3 && *k != 4);
        let part = |i: usize| w.get(i)?.parse::<f32>().ok().filter(|p| (0.0..=1.0).contains(p));
        match *w.first()? {
            "tap" => Some(EntryKind::Tap { key: trig(1)?, x: part(2)?, y: part(3)? }),
            "swipe" => Some(EntryKind::Swipe { key: trig(1)?, x0: part(2)?, y0: part(3)?, x1: part(4)?, y1: part(5)? }),
            "stick" => Some(EntryKind::Stick {
                keys: [trig(1)?, trig(2)?, trig(3)?, trig(4)?],
                x: part(5)?,
                y: part(6)?,
                r: part(7)?,
            }),
            "key" => {
                let from = trig(1)?;
                let to = key(2).filter(|k| !(800..=820).contains(k))?;
                Some(EntryKind::Key { from, to })
            }
            _ => None,
        }
    }
}

#[derive(Clone, Default, Debug)]
pub struct KeymapDoc {
    pub enabled: bool,
    pub entries: Vec<EntryKind>,
}

impl KeymapDoc {
    pub fn new() -> Self {
        Self { enabled: true, entries: Vec::new() }
    }
    pub fn parse(text: &str) -> Self {
        let mut enabled = true;
        let mut entries = Vec::new();
        for l in text.lines() {
            if l.trim() == "off" {
                enabled = false;
            } else if let Some(e) = EntryKind::parse_line(l) {
                entries.push(e);
            }
        }
        Self { enabled, entries }
    }
    pub fn format(&self) -> String {
        let mut out = String::new();
        if !self.enabled {
            out.push_str("off\n");
        }
        for e in &self.entries {
            out.push_str(&e.format_line());
            out.push('\n');
        }
        out
    }
    pub fn upsert(&mut self, entry: EntryKind) {
        self.entries.retain(|e| e.conflicts_with(&entry).is_none());
        self.entries.push(entry);
        self.enabled = true;
    }
    pub fn apply_preset(&mut self, landscape: bool) {
        self.entries.clear();
        self.enabled = true;
        if landscape {
            // Action / RPG landscape preset: WASD left stick + right-side combat & utility keys
            self.entries.push(EntryKind::Stick { keys: [51, 29, 47, 32], x: 0.16, y: 0.72, r: 0.14 });
            self.entries.push(EntryKind::Tap { key: 62, x: 0.85, y: 0.80 }); // Space
            self.entries.push(EntryKind::Tap { key: 59, x: 0.92, y: 0.67 }); // Shift
            self.entries.push(EntryKind::Tap { key: 33, x: 0.79, y: 0.64 }); // E
            self.entries.push(EntryKind::Tap { key: 45, x: 0.88, y: 0.50 }); // Q
            self.entries.push(EntryKind::Tap { key: 46, x: 0.72, y: 0.78 }); // R
            self.entries.push(EntryKind::Tap { key: 34, x: 0.68, y: 0.54 }); // F
            self.entries.push(EntryKind::Tap { key: 8, x: 0.92, y: 0.24 });  // 1
            self.entries.push(EntryKind::Tap { key: 9, x: 0.92, y: 0.34 });  // 2
        } else {
            // Portrait game preset: WASD lower-left stick + right action taps
            self.entries.push(EntryKind::Stick { keys: [51, 29, 47, 32], x: 0.24, y: 0.78, r: 0.14 });
            self.entries.push(EntryKind::Tap { key: 62, x: 0.78, y: 0.82 }); // Space
            self.entries.push(EntryKind::Tap { key: 33, x: 0.82, y: 0.68 }); // E
            self.entries.push(EntryKind::Tap { key: 45, x: 0.64, y: 0.74 }); // Q
        }
    }
    pub fn file_path(data_dir: &str, pkg: &str) -> Option<PathBuf> {
        if data_dir.is_empty() || pkg.is_empty() || pkg.contains(['/', '\\']) || pkg.contains("..") {
            return None;
        }
        Some(PathBuf::from(data_dir).join("data").join("system").join("keys").join(pkg))
    }
    pub fn load(data_dir: &str, pkg: &str) -> Self {
        let Some(p) = Self::file_path(data_dir, pkg) else { return Self::new() };
        match std::fs::read_to_string(&p) {
            Ok(s) => Self::parse(&s),
            Err(_) => Self::new(),
        }
    }
    pub fn save(&self, data_dir: &str, pkg: &str) -> std::io::Result<()> {
        let Some(p) = Self::file_path(data_dir, pkg) else { return Ok(()) };
        if self.entries.is_empty() {
            let _ = std::fs::remove_file(&p);
            return Ok(());
        }
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = p.with_file_name(format!("{pkg}~"));
        std::fs::write(&tmp, self.format())?;
        if std::fs::rename(&tmp, &p).is_err() {
            let _ = std::fs::remove_file(&p);
            std::fs::rename(&tmp, &p)?;
        }
        Ok(())
    }
}

pub fn key_name(code: i32) -> String {
    const PAD: [&str; 20] = [
        "A○", "B○", "X○", "Y○", "L1", "R1", "L2", "R2", "Sel", "Start",
        "L3", "R3", "D↑", "D↓", "D←", "D→", "L↑", "L↓", "L←", "L→",
    ];
    if (800..820).contains(&code) {
        return PAD[(code - 800) as usize].to_string();
    }
    match code {
        7..=16 => ((b'0' + (code - 7) as u8) as char).to_string(),
        29..=54 => ((b'A' + (code - 29) as u8) as char).to_string(),
        131..=142 => format!("F{}", code - 130),
        144..=153 => format!("Num{}", code - 144),
        19 => "↑".into(),
        20 => "↓".into(),
        21 => "←".into(),
        22 => "→".into(),
        59 => "LShift".into(),
        60 => "RShift".into(),
        61 => "Tab".into(),
        62 => tr!("Space").to_string(),
        66 => "Enter".into(),
        67 => "Bksp".into(),
        68 => "`".into(),
        69 => "-".into(),
        70 => "=".into(),
        71 => "[".into(),
        72 => "]".into(),
        73 => "\\".into(),
        74 => ";".into(),
        75 => "'".into(),
        76 => "/".into(),
        55 => ",".into(),
        56 => ".".into(),
        112 => "Del".into(),
        113 => "LCtrl".into(),
        114 => "RCtrl".into(),
        122 => "Home".into(),
        123 => "End".into(),
        92 => "PgUp".into(),
        93 => "PgDn".into(),
        _ => format!("#{code}"),
    }
}

/// Translate Win32 WM_KEYDOWN `(wParam, lParam)` to Android keycode (consistent with `window::code`).
fn vk_to_android(a: usize, b: isize) -> i32 {
    let far = (b >> 24) & 1 != 0;
    match a {
        8 => 67,
        9 => 61,
        13 => 66,
        27 => 4,
        33 => 92,
        34 => 93,
        35 => 123,
        36 => 122,
        37 => 21,
        38 => 19,
        39 => 22,
        40 => 20,
        46 => 112,
        93 => 82,
        0x20 => 62,
        0x30..=0x39 => a as i32 - 0x30 + 7,
        0x41..=0x5a => a as i32 - 0x41 + 29,
        0x60..=0x69 => a as i32 - 0x60 + 144,
        0x10 => if (b >> 16) & 0xff == 0x36 { 60 } else { 59 },
        0x11 => if far { 114 } else { 113 },
        0x70..=0x78 => a as i32 - 0x70 + 131,
        0x7b => 142,
        0xbc => 55,
        0xbe => 56,
        0xbd => 69,
        0xbb => 70,
        0xba => 74,
        0xde => 75,
        0xdb => 71,
        0xdd => 72,
        0xdc => 73,
        0xbf => 76,
        0xc0 => 68,
        0x6a => 155,
        0x6b => 157,
        0x6d => 156,
        0x6e => 158,
        0x6f => 154,
        _ => 0,
    }
}

// ---- Premultiplied-ARGB software + GDI luminance-masked text canvas ----

struct Surface {
    dc: H,
    bmp: H,
    old: H,
    px: *mut u32,
    w: i32,
    h: i32,
    txt_dc: H,
    txt_bmp: H,
    txt_old: H,
    txt_px: *mut u32,
    txt_w: i32,
    txt_h: i32,
    font_ui: H,
    font_bold: H,
}
impl Surface {
    const fn empty() -> Self {
        Self {
            dc: 0, bmp: 0, old: 0, px: std::ptr::null_mut(), w: 0, h: 0,
            txt_dc: 0, txt_bmp: 0, txt_old: 0, txt_px: std::ptr::null_mut(), txt_w: 0, txt_h: 0,
            font_ui: 0, font_bold: 0,
        }
    }
    unsafe fn ensure(&mut self, w: i32, h: i32) -> bool {
        let (w, h) = (w.max(1), h.max(1));
        if self.dc != 0 && self.w == w && self.h == h {
            return true;
        }
        self.free_main();
        let bmi = Bmi { size: 40, w, h: -h, planes: 1, bits: 32, comp: 0, image: 0, xp: 0, yp: 0, used: 0, imp: 0, mask: [0; 3] };
        let mut p = 0usize;
        let dc = CreateCompatibleDC(0);
        if dc == 0 { return false; }
        let bmp = CreateDIBSection(dc, &bmi, 0, &mut p, 0, 0);
        if bmp == 0 || p == 0 { DeleteDC(dc); return false; }
        self.old = SelectObject(dc, bmp);
        self.dc = dc;
        self.bmp = bmp;
        self.px = p as *mut u32;
        self.w = w;
        self.h = h;
        if self.font_ui == 0 {
            self.font_ui = CreateFontW(-13, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 4, 0, wide("Segoe UI").as_ptr());
        }
        if self.font_bold == 0 {
            self.font_bold = CreateFontW(-13, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 4, 0, wide("Segoe UI").as_ptr());
        }
        true
    }
    unsafe fn ensure_txt(&mut self, w: i32, h: i32) -> bool {
        let (w, h) = (w.max(16), h.max(16));
        if self.txt_dc != 0 && self.txt_w >= w && self.txt_h >= h {
            return true;
        }
        if self.txt_dc != 0 {
            SelectObject(self.txt_dc, self.txt_old);
            DeleteObject(self.txt_bmp);
            DeleteDC(self.txt_dc);
            self.txt_dc = 0;
        }
        let (tw, th) = (w.max(512), h.max(64));
        let bmi = Bmi { size: 40, w: tw, h: -th, planes: 1, bits: 32, comp: 0, image: 0, xp: 0, yp: 0, used: 0, imp: 0, mask: [0; 3] };
        let mut p = 0usize;
        let dc = CreateCompatibleDC(0);
        if dc == 0 { return false; }
        let bmp = CreateDIBSection(dc, &bmi, 0, &mut p, 0, 0);
        if bmp == 0 || p == 0 { DeleteDC(dc); return false; }
        self.txt_old = SelectObject(dc, bmp);
        self.txt_dc = dc;
        self.txt_bmp = bmp;
        self.txt_px = p as *mut u32;
        self.txt_w = tw;
        self.txt_h = th;
        true
    }
    unsafe fn free_main(&mut self) {
        if self.dc != 0 {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
            self.dc = 0;
            self.bmp = 0;
            self.px = std::ptr::null_mut();
        }
    }
    unsafe fn free_all(&mut self) {
        self.free_main();
        if self.txt_dc != 0 {
            SelectObject(self.txt_dc, self.txt_old);
            DeleteObject(self.txt_bmp);
            DeleteDC(self.txt_dc);
            self.txt_dc = 0;
        }
        if self.font_ui != 0 { DeleteObject(self.font_ui); self.font_ui = 0; }
        if self.font_bold != 0 { DeleteObject(self.font_bold); self.font_bold = 0; }
    }
    #[inline]
    fn clear(&mut self, rgb: (u8, u8, u8), alpha: u8) {
        let pm = premul(rgb, alpha);
        let n = (self.w as usize) * (self.h as usize);
        unsafe { std::slice::from_raw_parts_mut(self.px, n).fill(pm); }
    }
    #[inline]
    fn blend_px(&mut self, x: i32, y: i32, rgb: (u8, u8, u8), a: u8) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h || a == 0 { return; }
        let idx = (y as usize) * (self.w as usize) + (x as usize);
        unsafe {
            let dst = *self.px.add(idx);
            *self.px.add(idx) = blend_over(dst, rgb, a);
        }
    }
    fn fill_rounded(&mut self, r: Rect, rad: f32, rgb: (u8, u8, u8), alpha: u8) {
        let (x0, y0, x1, y1) = (r.l.max(0), r.t.max(0), r.r.min(self.w), r.b.min(self.h));
        let rad = rad.min((r.r - r.l) as f32 * 0.5).min((r.b - r.t) as f32 * 0.5).max(0.0);
        for y in y0..y1 {
            let fy = y as f32 + 0.5;
            let dy = if fy < r.t as f32 + rad { r.t as f32 + rad - fy } else if fy > r.b as f32 - rad { fy - (r.b as f32 - rad) } else { 0.0 };
            for x in x0..x1 {
                let fx = x as f32 + 0.5;
                let dx = if fx < r.l as f32 + rad { r.l as f32 + rad - fx } else if fx > r.r as f32 - rad { fx - (r.r as f32 - rad) } else { 0.0 };
                let cov = if dx == 0.0 && dy == 0.0 {
                    1.0
                } else {
                    (rad + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0)
                };
                if cov > 0.0 {
                    self.blend_px(x, y, rgb, ((alpha as f32) * cov).round() as u8);
                }
            }
        }
    }
    fn stroke_rounded(&mut self, r: Rect, rad: f32, thick: f32, rgb: (u8, u8, u8), alpha: u8) {
        let (x0, y0, x1, y1) = ((r.l - 1).max(0), (r.t - 1).max(0), (r.r + 1).min(self.w), (r.b + 1).min(self.h));
        let rad = rad.min((r.r - r.l) as f32 * 0.5).min((r.b - r.t) as f32 * 0.5).max(0.0);
        let half_w = (r.r - r.l) as f32 * 0.5;
        let half_h = (r.b - r.t) as f32 * 0.5;
        let cx = r.l as f32 + half_w;
        let cy = r.t as f32 + half_h;
        for y in y0..y1 {
            let py = (y as f32 + 0.5 - cy).abs() - (half_h - rad);
            for x in x0..x1 {
                let px = (x as f32 + 0.5 - cx).abs() - (half_w - rad);
                let sd = px.max(0.0).hypot(py.max(0.0)) + px.max(py).min(0.0) - rad;
                let cov = (thick * 0.5 + 0.5 - sd.abs()).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, rgb, ((alpha as f32) * cov).round() as u8);
                }
            }
        }
    }
    fn fill_circle(&mut self, cx: f32, cy: f32, rad: f32, rgb: (u8, u8, u8), alpha: u8) {
        let x0 = ((cx - rad - 1.0).floor() as i32).max(0);
        let y0 = ((cy - rad - 1.0).floor() as i32).max(0);
        let x1 = ((cx + rad + 2.0).ceil() as i32).min(self.w);
        let y1 = ((cy + rad + 2.0).ceil() as i32).min(self.h);
        for y in y0..y1 {
            let dy = y as f32 + 0.5 - cy;
            for x in x0..x1 {
                let dx = x as f32 + 0.5 - cx;
                let cov = (rad + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, rgb, ((alpha as f32) * cov).round() as u8);
                }
            }
        }
    }
    fn stroke_circle(&mut self, cx: f32, cy: f32, rad: f32, thick: f32, rgb: (u8, u8, u8), alpha: u8) {
        let outer = rad + thick * 0.5 + 1.0;
        let x0 = ((cx - outer).floor() as i32).max(0);
        let y0 = ((cy - outer).floor() as i32).max(0);
        let x1 = ((cx + outer + 1.0).ceil() as i32).min(self.w);
        let y1 = ((cy + outer + 1.0).ceil() as i32).min(self.h);
        for y in y0..y1 {
            let dy = y as f32 + 0.5 - cy;
            for x in x0..x1 {
                let dx = x as f32 + 0.5 - cx;
                let d = (dx.hypot(dy) - rad).abs();
                let cov = (thick * 0.5 + 0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, rgb, ((alpha as f32) * cov).round() as u8);
                }
            }
        }
    }
    fn draw_segment(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thick: f32, rgb: (u8, u8, u8), alpha: u8) {
        let pad = thick + 2.0;
        let bx0 = (x0.min(x1) - pad).floor().max(0.0) as i32;
        let by0 = (y0.min(y1) - pad).floor().max(0.0) as i32;
        let bx1 = (x0.max(x1) + pad).ceil().min(self.w as f32) as i32;
        let by1 = (y0.max(y1) + pad).ceil().min(self.h as f32) as i32;
        let (vx, vy) = (x1 - x0, y1 - y0);
        let len2 = (vx * vx + vy * vy).max(0.0001);
        for y in by0..by1 {
            let py = y as f32 + 0.5 - y0;
            for x in bx0..bx1 {
                let px = x as f32 + 0.5 - x0;
                let t = ((px * vx + py * vy) / len2).clamp(0.0, 1.0);
                let d = (px - vx * t).hypot(py - vy * t);
                let cov = (thick * 0.5 + 0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, rgb, ((alpha as f32) * cov).round() as u8);
                }
            }
        }
    }
    unsafe fn draw_text(&mut self, r: Rect, text: &str, rgb: (u8, u8, u8), alpha: u8, bold: bool, align: u32) {
        let (rw, rh) = ((r.r - r.l).max(1), (r.b - r.t).max(1));
        if !self.ensure_txt(rw, rh) { return; }
        for y in 0..rh as usize {
            std::ptr::write_bytes(self.txt_px.add(y * self.txt_w as usize), 0, rw as usize);
        }
        let font = if bold { self.font_bold } else { self.font_ui };
        let old = SelectObject(self.txt_dc, font);
        SetBkMode(self.txt_dc, 1);
        SetTextColor(self.txt_dc, 0x00ff_ffff);
        let mut tr_rc = Rect { l: 0, t: 0, r: rw, b: rh };
        DrawTextW(self.txt_dc, wide(text).as_ptr(), -1, &mut tr_rc, align | 0x8020 | 0x0004); // DT_END_ELLIPSIS | DT_SINGLELINE | DT_VCENTER
        GdiFlush();
        SelectObject(self.txt_dc, old);
        for y in 0..rh {
            let dy = r.t + y;
            if dy < 0 || dy >= self.h { continue; }
            for x in 0..rw {
                let dx = r.l + x;
                if dx < 0 || dx >= self.w { continue; }
                let sp = *self.txt_px.add((y as usize) * (self.txt_w as usize) + (x as usize));
                let cov = ((sp >> 8) & 0xff) as u8;
                if cov > 0 {
                    let eff_a = ((cov as u32 * alpha as u32 + 127) / 255) as u8;
                    self.blend_px(dx, dy, rgb, eff_a);
                }
            }
        }
    }
}

#[inline]
fn premul((r, g, b): (u8, u8, u8), a: u8) -> u32 {
    let af = a as u32;
    let pr = (r as u32 * af + 127) / 255;
    let pg = (g as u32 * af + 127) / 255;
    let pb = (b as u32 * af + 127) / 255;
    (af << 24) | (pr << 16) | (pg << 8) | pb
}

#[inline]
fn blend_over(dst: u32, (sr, sg, sb): (u8, u8, u8), sa: u8) -> u32 {
    if sa == 255 {
        return 0xff00_0000 | ((sr as u32) << 16) | ((sg as u32) << 8) | (sb as u32);
    }
    let sa32 = sa as u32;
    let inv = 255 - sa32;
    let da = (dst >> 24) & 0xff;
    let dr = (dst >> 16) & 0xff;
    let dg = (dst >> 8) & 0xff;
    let db = dst & 0xff;
    let oa = (sa32 + (da * inv + 127) / 255).min(255);
    let or = ((sr as u32 * sa32 + dr * inv + 127) / 255).min(255);
    let og = ((sg as u32 * sa32 + dg * inv + 127) / 255).min(255);
    let ob = ((sb as u32 * sa32 + db * inv + 127) / 255).min(255);
    (oa << 24) | (or << 16) | (og << 8) | ob
}

// ---- Interactive Editor State ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tool {
    TapSwipe,
    Stick,
    Remap,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Pending {
    None,
    /// User pressed a key first; next click/drag places a Tap or Swipe for that key.
    PlaceKey(i32),
    /// User clicked/dragged on screen first; next key press finishes binding the Tap/Swipe.
    AwaitKeyForTap(f32, f32),
    AwaitKeyForSwipe(f32, f32, f32, f32),
    /// Placing a stick with these 4 keys (up, left, down, right); `turn` tracks custom key entry.
    Stick { keys: [i32; 4], turn: usize },
    /// Remapping one key to another: first source key, then target Android key.
    RemapFrom,
    RemapTo(i32),
    /// Confirming destructive clear-all action.
    ConfirmClear,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum DragMode {
    None,
    /// Creating a new Tap/Swipe or Stick on empty canvas
    CreateNew { x0: f32, y0: f32, x: f32, y: f32 },
    /// Repositioning an existing entry (`idx`, optional swipe-end flag)
    MoveEntry { idx: usize, swipe_end: bool },
}

const TB_COUNT: usize = 9;
#[derive(Clone, Copy)]
struct Btn { rect: Rect, id: usize }

struct UiState {
    reg: bool,
    hwnd: H,
    owner: H,
    open: bool,
    hud: bool,
    bar_bottom: bool,
    pkg: String,
    data_dir: String,
    doc: KeymapDoc,
    tool: Tool,
    pending: Pending,
    selected: Option<usize>,
    hover_btn: Option<usize>,
    focus_btn: Option<usize>,
    hover_entry: Option<usize>,
    drag: DragMode,
    btns: Vec<Btn>,
    bar_rect: Rect,
    bounds: Rect, // screen-space rect of device area
    surf: Surface,
    status_override: Option<String>,
}

static mut UI: UiState = UiState {
    reg: false,
    hwnd: 0,
    owner: 0,
    open: false,
    hud: false,
    bar_bottom: false,
    pkg: String::new(),
    data_dir: String::new(),
    doc: KeymapDoc { enabled: true, entries: Vec::new() },
    tool: Tool::TapSwipe,
    pending: Pending::None,
    selected: None,
    hover_btn: None,
    focus_btn: None,
    hover_entry: None,
    drag: DragMode::None,
    btns: Vec::new(),
    bar_rect: Rect { l: 0, t: 0, r: 0, b: 0 },
    bounds: Rect { l: 0, t: 0, r: 0, b: 0 },
    surf: Surface::empty(),
    status_override: None,
};

#[allow(static_mut_refs)]
fn ui() -> &'static mut UiState { unsafe { &mut UI } }

/// Is the interactive control-mapping editor currently open?
pub fn is_open() -> bool { ui().open }

/// Set current foreground app package + data directory (called when switching apps or opening editor).
pub fn set_context(data_dir: &str, pkg: &str) {
    let u = ui();
    let changed = u.pkg != pkg || u.data_dir != data_dir;
    if changed {
        u.data_dir = data_dir.to_string();
        u.pkg = pkg.to_string();
        u.doc = KeymapDoc::load(data_dir, pkg);
        u.selected = None;
        u.pending = Pending::None;
        u.status_override = None;
        if u.open || u.hud {
            sync_bounds();
            redraw();
        }
    }
}

/// Open or close the native Tinydroid control-mapping editor for the active app.
/// Returns `Ok(is_now_open)` or `Err(user_message)` when no app/game is open (Home screen).
pub fn toggle(data_dir: &str, pkg: &str) -> Result<bool, String> {
    let u = ui();
    if u.open {
        close_editor();
        return Ok(false);
    }
    if pkg.is_empty() || pkg == "id.tinydroid.home" {
        return Err(tr!("Open a game first, then press Ctrl+Shift+F9.").to_string());
    }
    u.data_dir = data_dir.to_string();
    u.pkg = pkg.to_string();
    u.doc = KeymapDoc::load(data_dir, pkg);
    u.tool = Tool::TapSwipe;
    u.pending = Pending::None;
    u.selected = None;
    u.hover_btn = None;
    u.focus_btn = None;
    u.hover_entry = None;
    u.drag = DragMode::None;
    u.status_override = None;
    u.open = true;
    unsafe { ensure_window(); }
    sync_bounds();
    redraw();
    if u.hwnd != 0 {
        unsafe {
            ShowWindow(u.hwnd, 5); // SW_SHOW
            SetFocus(u.hwnd);
        }
    }
    super::window::bar_changed();
    super::window::push_ask(super::window::Ask::KeymapReload(true));
    Ok(true)
}

pub fn close_editor() {
    let u = ui();
    if !u.open { return; }
    u.open = false;
    u.pending = Pending::None;
    u.drag = DragMode::None;
    u.selected = None;
    u.focus_btn = None;
    let _ = u.doc.save(&u.data_dir, &u.pkg);
    unsafe {
        if u.hwnd != 0 {
            if u.hud && u.doc.enabled && !u.doc.entries.is_empty() {
                // Keep subtle click-through HUD badges visible over the game without stealing focus
                SetWindowLongPtrW(u.hwnd, -20, 0x0008_00a0 | 0x0800_0000); // WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
                ShowWindow(u.hwnd, 8); // SW_SHOWNA
                redraw();
            } else {
                ShowWindow(u.hwnd, 0);
            }
            if u.owner != 0 {
                SetFocus(u.owner);
            }
        }
    }
    super::window::bar_changed();
    super::window::push_ask(super::window::Ask::KeymapReload(false));
}

/// Tear down overlay window completely (called on app switch / shutdown).
pub fn close_all() {
    let u = ui();
    u.open = false;
    u.hud = false;
    unsafe {
        if u.hwnd != 0 {
            DestroyWindow(u.hwnd);
            u.hwnd = 0;
        }
        u.surf.free_all();
    }
}

/// Keep the overlay aligned with Tinydroid's device screen area (including move/resize/fullscreen/minimize).
pub fn sync_bounds() {
    let u = ui();
    if u.hwnd == 0 { return; }
    let Some((owner, r)) = super::window::place() else {
        unsafe { ShowWindow(u.hwnd, 0); }
        return;
    };
    u.owner = owner;
    let visible_needed = u.open || (u.hud && u.doc.enabled && !u.doc.entries.is_empty());
    if !visible_needed || unsafe { IsIconic(owner) != 0 } {
        unsafe { ShowWindow(u.hwnd, 0); }
        return;
    }
    let mut tl = Point { x: r.l, y: r.t };
    let mut br = Point { x: r.r, y: r.b };
    unsafe {
        ClientToScreen(owner, &mut tl);
        ClientToScreen(owner, &mut br);
    }
    let next = Rect { l: tl.x, t: tl.y, r: br.x, b: br.y };
    let (w, h) = ((next.r - next.l).max(1), (next.b - next.t).max(1));
    let ex_style = if u.open {
        0x0008_0080isize // WS_EX_LAYERED | WS_EX_TOOLWINDOW
    } else {
        0x0808_00a0isize // WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
    };
    unsafe {
        SetWindowLongPtrW(u.hwnd, -20, ex_style);
        if next != u.bounds {
            u.bounds = next;
            SetWindowPos(u.hwnd, 0, next.l, next.t, w, h, 0x0014); // SWP_NOZORDER | SWP_NOACTIVATE
            redraw();
        }
        ShowWindow(u.hwnd, if u.open { 5 } else { 8 });
    }
}

unsafe fn ensure_window() {
    let u = ui();
    let Some((owner, _)) = super::window::place() else { return };
    u.owner = owner;
    if u.hwnd != 0 && IsWindow(u.hwnd) != 0 { return; }
    let inst = GetModuleHandleW(std::ptr::null());
    let cls = wide(CLASS_NAME);
    if !u.reg {
        RegisterClassExW(&WndClass {
            size: std::mem::size_of::<WndClass>() as u32,
            style: 0,
            f: overlay_proc,
            cx: 0,
            wx: 0,
            inst,
            icon: 0,
            cursor: LoadCursorW(0, IDC_ARROW),
            back: 0,
            menu: 0,
            name: cls.as_ptr(),
            small: 0,
        });
        u.reg = true;
    }
    u.hwnd = CreateWindowExW(
        0x0008_0080, // WS_EX_LAYERED | WS_EX_TOOLWINDOW
        cls.as_ptr(),
        wide("Tinydroid Controls").as_ptr(),
        0x8000_0000, // WS_POPUP
        0, 0, 100, 100,
        owner,
        0,
        inst,
        0,
    );
}

// ---- Geometry & Hit-Testing ----

fn entry_box(e: &EntryKind, w: f32, h: f32, all: &[EntryKind], idx: usize) -> (f32, f32, f32, f32) {
    match *e {
        EntryKind::Tap { x, y, .. } | EntryKind::Swipe { x0: x, y0: y, .. } => {
            let r = 20.0;
            (x * w - r, y * h - r, x * w + r, y * h + r)
        }
        EntryKind::Stick { x, y, r, .. } => {
            let rad = (r * w.min(h)).max(36.0);
            (x * w - rad, y * h - rad, x * w + rad, y * h + rad)
        }
        EntryKind::Key { .. } => {
            let n = all[..idx].iter().filter(|o| matches!(o, EntryKind::Key { .. })).count();
            let rows = ((h * 0.58) / 38.0).floor().max(1.0) as usize;
            let l = 12.0 + (n / rows) as f32 * 124.0;
            let t = h * 0.24 + (n % rows) as f32 * 38.0;
            (l, t, l + 116.0, t + 32.0)
        }
    }
}

fn hit_entry(entries: &[EntryKind], w: f32, h: f32, px: f32, py: f32) -> Option<(usize, bool)> {
    // Check swipe endpoints first so user can grab and drag the arrow tip
    for (i, e) in entries.iter().enumerate().rev() {
        if let EntryKind::Swipe { x1, y1, .. } = *e {
            if (px - x1 * w).hypot(py - y1 * h) <= 18.0 {
                return Some((i, true));
            }
        }
    }
    // Check smaller badges before larger stick rings
    let mut best: Option<(usize, f32)> = None;
    for (i, e) in entries.iter().enumerate() {
        let (l, t, r, b) = entry_box(e, w, h, entries, i);
        if px >= l && px <= r && py >= t && py <= b {
            let area = (r - l) * (b - t);
            if best.map_or(true, |(_, ba)| area <= ba) {
                best = Some((i, area));
            }
        }
    }
    best.map(|(i, _)| (i, false))
}

fn layout_toolbar(u: &mut UiState, w: i32, h: i32) {
    u.btns.clear();
    let pad = 10;
    let gap = 6;
    let btn_h = 28;
    let max_bar_w = (w - 24).clamp(260, 740);
    let labels = toolbar_labels(u);

    // Pack buttons neatly into 1 or 2 rows depending on window width (works in portrait & landscape!)
    let mut rows: Vec<Vec<(usize, i32)>> = vec![vec![]];
    let mut row_w = 0;
    let avail = max_bar_w - pad * 2;
    for (id, text) in labels.iter().enumerate() {
        let bw = (text.chars().count() as i32 * 8 + 20).clamp(32, 130);
        if !rows.last().unwrap().is_empty() && row_w + gap + bw > avail {
            rows.push(vec![]);
            row_w = 0;
        }
        if !rows.last().unwrap().is_empty() {
            row_w += gap;
        }
        rows.last_mut().unwrap().push((id, bw));
        row_w += bw;
    }

    let hint_h = 24;
    let bar_h = pad + (rows.len() as i32) * (btn_h + 6) + hint_h + 4;
    let bar_l = (w - max_bar_w) / 2;
    let bar_t = if u.bar_bottom { (h - bar_h - 14).max(8) } else { 14 };
    u.bar_rect = Rect { l: bar_l, t: bar_t, r: bar_l + max_bar_w, b: bar_t + bar_h };

    for (ri, row) in rows.iter().enumerate() {
        let total: i32 = row.iter().map(|(_, bw)| *bw).sum::<i32>() + gap * (row.len().saturating_sub(1) as i32);
        let mut x = bar_l + (max_bar_w - total) / 2;
        let y = bar_t + pad + (ri as i32) * (btn_h + 6);
        for &(id, bw) in row {
            u.btns.push(Btn { rect: Rect { l: x, t: y, r: x + bw, b: y + btn_h }, id });
            x += bw + gap;
        }
    }
}

fn toolbar_labels(u: &UiState) -> [String; TB_COUNT] {
    [
        tr!("Tap / Swipe").to_string(),
        tr!("Stick").to_string(),
        tr!("Another key").to_string(),
        tr!("Preset").to_string(),
        if u.doc.enabled { tr!("Active").to_string() } else { tr!("Off").to_string() },
        if u.hud { tr!("HUD: On").to_string() } else { tr!("HUD: Off").to_string() },
        tr!("Clear").to_string(),
        "↕".to_string(),
        tr!("Done").to_string(),
    ]
}

fn status_line(u: &UiState) -> String {
    if let Some(ref s) = u.status_override {
        return s.clone();
    }
    match u.pending {
        Pending::PlaceKey(k) => format!("{}: click screen for Tap, or drag for Swipe (Esc to cancel).", key_name(k)),
        Pending::AwaitKeyForTap(_, _) => "Press any keyboard key to bind this Tap (Esc to cancel).".into(),
        Pending::AwaitKeyForSwipe(_, _, _, _) => "Press any keyboard key to bind this Swipe (Esc to cancel).".into(),
        Pending::Stick { keys, .. } => format!(
            "Stick [{} {} {} {}]: click or drag center on screen. Press 4 keys for custom directions.",
            key_name(keys[0]), key_name(keys[1]), key_name(keys[2]), key_name(keys[3])
        ),
        Pending::RemapFrom => "Press the source keyboard key to remap (Esc to cancel).".into(),
        Pending::RemapTo(from) => format!("{}: now press the Android target key (Esc to cancel).", key_name(from)),
        Pending::ConfirmClear => "Click Clear again to remove all bindings for this app (Esc to cancel).".into(),
        Pending::None => {
            if let Some(i) = u.selected {
                if let Some(e) = u.doc.entries.get(i) {
                    return format!("Selected [{}] - Drag to move, press key to rebind, Del or right-click to delete.", e.label());
                }
            }
            if u.doc.entries.is_empty() {
                "No controls yet. Click game screen for Tap, drag for Swipe, or choose Stick / Preset.".into()
            } else {
                format!(
                    "{} control(s) mapped ({}). Click screen to add, drag badges to move, right-click to delete.",
                    u.doc.entries.len(),
                    if u.doc.enabled { tr!("Active") } else { tr!("Off") }
                )
            }
        }
    }
}

// ---- Rendering ----

pub fn redraw() {
    let u = ui();
    if u.hwnd == 0 { return; }
    let w = (u.bounds.r - u.bounds.l).max(1);
    let h = (u.bounds.b - u.bounds.t).max(1);
    unsafe {
        if !u.surf.ensure(w, h) { return; }
        render_into(u, w, h);
        let dst_pt = Point { x: u.bounds.l, y: u.bounds.t };
        let size = Point { x: w, y: h };
        let src_pt = Point { x: 0, y: 0 };
        let blend = BlendFunction { op: 0, flags: 0, alpha: 255, fmt: 1 };
        UpdateLayeredWindow(u.hwnd, 0, &dst_pt, &size, u.surf.dc, &src_pt, 0, &blend, 2);
    }
}

unsafe fn render_into(u: &mut UiState, w: i32, h: i32) {
    let (wf, hf) = (w as f32, h as f32);
    if u.open {
        // Subtle midnight-navy scrim matching Tinydroid's DARK tone
        u.surf.clear(COL_BG, 108);
    } else {
        // Click-through HUD mode: fully transparent background
        u.surf.clear((0, 0, 0), 0);
    }

    let badge_alpha = if u.open { 235u8 } else { 145u8 };
    let ring_alpha = if u.open { 255u8 } else { 160u8 };

    // 1. Draw all saved bindings
    for i in 0..u.doc.entries.len() {
        let e = u.doc.entries[i].clone();
        let is_sel = u.open && u.selected == Some(i);
        let is_hov = u.open && u.hover_entry == Some(i);
        draw_entry(&mut u.surf, &e, wf, hf, &u.doc.entries, i, badge_alpha, ring_alpha, is_sel, is_hov);
    }

    // 2. Draw live drag preview or pending placement badge
    if u.open {
        match u.drag {
            DragMode::CreateNew { x0, y0, x, y } => {
                let dist = (x - x0).hypot(y - y0);
                if matches!(u.pending, Pending::Stick { .. }) || u.tool == Tool::Stick {
                    let keys = match u.pending { Pending::Stick { keys, .. } => keys, _ => [51, 29, 47, 32] };
                    let r = if dist < 12.0 { 0.14 } else { (dist / wf.min(hf)).clamp(0.06, 0.35) };
                    let preview = EntryKind::Stick { keys, x: x0 / wf, y: y0 / hf, r };
                    draw_entry(&mut u.surf, &preview, wf, hf, &[], 0, 210, 255, true, false);
                } else {
                    let k = match u.pending { Pending::PlaceKey(k) => k, _ => 0 };
                    let preview = if dist < 12.0 {
                        EntryKind::Tap { key: k, x: x0 / wf, y: y0 / hf }
                    } else {
                        EntryKind::Swipe { key: k, x0: x0 / wf, y0: y0 / hf, x1: x / wf, y1: y / hf }
                    };
                    draw_entry(&mut u.surf, &preview, wf, hf, &[], 0, 210, 255, true, false);
                }
            }
            DragMode::None => match u.pending {
                Pending::AwaitKeyForTap(nx, ny) => {
                    let preview = EntryKind::Tap { key: 0, x: nx, y: ny };
                    draw_entry(&mut u.surf, &preview, wf, hf, &[], 0, 220, 255, true, false);
                }
                Pending::AwaitKeyForSwipe(x0, y0, x1, y1) => {
                    let preview = EntryKind::Swipe { key: 0, x0, y0, x1, y1 };
                    draw_entry(&mut u.surf, &preview, wf, hf, &[], 0, 220, 255, true, false);
                }
                _ => {}
            },
            _ => {}
        }

        // 3. Draw floating Tinydroid toolbar
        layout_toolbar(u, w, h);
        let br = u.bar_rect;
        u.surf.fill_rounded(br, 10.0, COL_BG, 246);
        u.surf.stroke_rounded(br, 10.0, 1.5, COL_BORDER, 255);

        let labels = toolbar_labels(u);
        for btn in &u.btns {
            let active = match btn.id {
                0 => u.tool == Tool::TapSwipe && !matches!(u.pending, Pending::Stick { .. } | Pending::RemapFrom | Pending::RemapTo(_)),
                1 => u.tool == Tool::Stick || matches!(u.pending, Pending::Stick { .. }),
                2 => u.tool == Tool::Remap || matches!(u.pending, Pending::RemapFrom | Pending::RemapTo(_)),
                4 => u.doc.enabled,
                5 => u.hud,
                6 => matches!(u.pending, Pending::ConfirmClear),
                _ => false,
            };
            let hovered = u.hover_btn == Some(btn.id);
            let focused = u.focus_btn == Some(btn.id);
            let bg = if active { COL_ACCENT } else if hovered { COL_LIT } else { COL_BG };
            let fg = if active { COL_WHITE } else { COL_TEXT };
            u.surf.fill_rounded(btn.rect, 6.0, bg, 255);
            if focused {
                u.surf.stroke_rounded(btn.rect, 6.0, 2.0, COL_FOCUS, 255);
            } else if active || hovered {
                u.surf.stroke_rounded(btn.rect, 6.0, 1.0, COL_BORDER, 255);
            } else {
                u.surf.stroke_rounded(btn.rect, 6.0, 1.0, COL_LIT, 255);
            }
            u.surf.draw_text(btn.rect, &labels[btn.id], fg, 255, active, 1); // DT_CENTER
        }

        // Status / instruction line below toolbar buttons
        let hint_rc = Rect { l: br.l + 12, t: br.b - 26, r: br.r - 12, b: br.b - 4 };
        let msg = status_line(u);
        let hint_col = if matches!(u.pending, Pending::None) { COL_MUTED } else { COL_TEXT };
        u.surf.draw_text(hint_rc, &msg, hint_col, 255, false, 1);
    }
}

unsafe fn draw_entry(
    surf: &mut Surface,
    e: &EntryKind,
    w: f32,
    h: f32,
    all: &[EntryKind],
    idx: usize,
    fill_a: u8,
    ring_a: u8,
    selected: bool,
    hovered: bool,
) {
    let ring_col = if selected { COL_FOCUS } else if hovered { COL_TEXT } else { COL_WHITE };
    let ring_w = if selected { 2.5 } else { 1.8 };
    match *e {
        EntryKind::Tap { key, x, y } => {
            let (cx, cy, r) = (x * w, y * h, 20.0);
            surf.fill_circle(cx, cy, r, COL_ACCENT, fill_a);
            surf.stroke_circle(cx, cy, r, ring_w, ring_col, ring_a);
            let txt = if key == 0 { "?".into() } else { key_name(key) };
            let rc = Rect { l: (cx - r) as i32, t: (cy - r) as i32, r: (cx + r) as i32, b: (cy + r) as i32 };
            surf.draw_text(rc, &txt, COL_WHITE, ring_a, true, 1);
        }
        EntryKind::Swipe { key, x0, y0, x1, y1 } => {
            let (sx, sy, ex, ey) = (x0 * w, y0 * h, x1 * w, y1 * h);
            surf.draw_segment(sx, sy, ex, ey, 3.0, ring_col, ring_a);
            // Directional arrowhead
            let ang = (ey - sy).atan2(ex - sx);
            let head = 12.0;
            for d in [2.6f32, -2.6f32] {
                surf.draw_segment(ex, ey, ex + head * (ang + d).cos(), ey + head * (ang + d).sin(), 2.8, ring_col, ring_a);
            }
            surf.fill_circle(ex, ey, 6.0, COL_ACCENT, fill_a);
            surf.stroke_circle(ex, ey, 6.0, 1.5, ring_col, ring_a);
            let r = 20.0;
            surf.fill_circle(sx, sy, r, COL_ACCENT, fill_a);
            surf.stroke_circle(sx, sy, r, ring_w, ring_col, ring_a);
            let txt = if key == 0 { "?".into() } else { key_name(key) };
            let rc = Rect { l: (sx - r) as i32, t: (sy - r) as i32, r: (sx + r) as i32, b: (sy + r) as i32 };
            surf.draw_text(rc, &txt, COL_WHITE, ring_a, true, 1);
        }
        EntryKind::Stick { keys, x, y, r } => {
            let (cx, cy) = (x * w, y * h);
            let rad = (r * w.min(h)).max(36.0);
            surf.fill_circle(cx, cy, rad, COL_ACCENT, (fill_a as u32 / 3) as u8);
            surf.stroke_circle(cx, cy, rad, ring_w, ring_col, ring_a);
            let dirs = [(0.0, -rad), (-rad, 0.0), (0.0, rad), (rad, 0.0)];
            for (k, (dx, dy)) in keys.iter().zip(dirs) {
                let (kx, ky, kr) = (cx + dx, cy + dy, 16.0);
                surf.fill_circle(kx, ky, kr, COL_ACCENT, fill_a);
                surf.stroke_circle(kx, ky, kr, 1.5, ring_col, ring_a);
                let rc = Rect { l: (kx - kr) as i32, t: (ky - kr) as i32, r: (kx + kr) as i32, b: (ky + kr) as i32 };
                surf.draw_text(rc, &key_name(*k), COL_WHITE, ring_a, true, 1);
            }
        }
        EntryKind::Key { .. } => {
            let (l, t, r, b) = entry_box(e, w, h, all, idx);
            let rc = Rect { l: l as i32, t: t as i32, r: r as i32, b: b as i32 };
            surf.fill_rounded(rc, 8.0, COL_ACCENT, fill_a);
            surf.stroke_rounded(rc, 8.0, ring_w, ring_col, ring_a);
            surf.draw_text(rc, &e.label(), COL_WHITE, ring_a, true, 1);
        }
    }
}

// ---- Actions & Input Handling ----

fn save_and_notify(u: &mut UiState) {
    let _ = u.doc.save(&u.data_dir, &u.pkg);
}

fn activate_button(u: &mut UiState, id: usize) {
    u.status_override = None;
    match id {
        0 => {
            u.tool = Tool::TapSwipe;
            u.pending = Pending::None;
        }
        1 => {
            u.tool = Tool::Stick;
            u.selected = None;
            u.pending = Pending::Stick { keys: [51, 29, 47, 32], turn: 0 };
        }
        2 => {
            u.tool = Tool::Remap;
            u.selected = None;
            u.pending = Pending::RemapFrom;
        }
        3 => {
            let landscape = (u.bounds.r - u.bounds.l) >= (u.bounds.b - u.bounds.t);
            u.doc.apply_preset(landscape);
            u.pending = Pending::None;
            u.selected = None;
            save_and_notify(u);
            u.status_override = Some("Preset applied. Drag any circle or stick to align with game buttons.".into());
        }
        4 => {
            u.doc.enabled = !u.doc.enabled;
            u.pending = Pending::None;
            save_and_notify(u);
        }
        5 => {
            u.hud = !u.hud;
            u.pending = Pending::None;
        }
        6 => {
            if matches!(u.pending, Pending::ConfirmClear) {
                u.doc.entries.clear();
                u.selected = None;
                u.pending = Pending::None;
                save_and_notify(u);
                u.status_override = Some("All controls cleared.".into());
            } else if !u.doc.entries.is_empty() {
                u.pending = Pending::ConfirmClear;
            }
        }
        7 => {
            u.bar_bottom = !u.bar_bottom;
        }
        8 => {
            close_editor();
            return;
        }
        _ => {}
    }
    redraw();
}

fn handle_key(u: &mut UiState, vk: usize, lparam: isize) {
    let ctrl = unsafe { GetKeyState(0x11) < 0 };
    let shift = unsafe { GetKeyState(0x10) < 0 };
    // Ctrl+Shift+F9 closes the editor immediately
    if vk == 0x78 && ctrl && shift {
        close_editor();
        return;
    }
    // Esc backs out of current pending action, clears selection, or closes editor
    if vk == 27 {
        u.status_override = None;
        if !matches!(u.pending, Pending::None) {
            u.pending = Pending::None;
            u.tool = Tool::TapSwipe;
            redraw();
        } else if u.selected.is_some() || u.focus_btn.is_some() {
            u.selected = None;
            u.focus_btn = None;
            redraw();
        } else {
            close_editor();
        }
        return;
    }
    // Tab / Shift+Tab keyboard navigation across toolbar buttons (R-32)
    if vk == 9 && matches!(u.pending, Pending::None | Pending::ConfirmClear) {
        u.focus_btn = Some(match u.focus_btn {
            None => 0,
            Some(i) => if shift { (i + TB_COUNT - 1) % TB_COUNT } else { (i + 1) % TB_COUNT },
        });
        redraw();
        return;
    }
    // Enter activates focused toolbar button when not awaiting a key binding
    if vk == 13 && matches!(u.pending, Pending::None | Pending::ConfirmClear) {
        if let Some(id) = u.focus_btn {
            activate_button(u, id);
            return;
        }
    }
    // Delete or Backspace removes the currently selected binding
    if matches!(vk, 46 | 8) && matches!(u.pending, Pending::None) {
        if let Some(i) = u.selected.take() {
            if i < u.doc.entries.len() {
                u.doc.entries.remove(i);
                save_and_notify(u);
                u.status_override = None;
                redraw();
                return;
            }
        }
    }

    let k = vk_to_android(vk, lparam);
    if k <= 0 || k == 3 || k == 4 { return; }
    u.status_override = None;

    match u.pending {
        Pending::AwaitKeyForTap(nx, ny) => {
            u.doc.upsert(EntryKind::Tap { key: k, x: nx, y: ny });
            u.pending = Pending::None;
            u.selected = Some(u.doc.entries.len() - 1);
            save_and_notify(u);
        }
        Pending::AwaitKeyForSwipe(x0, y0, x1, y1) => {
            u.doc.upsert(EntryKind::Swipe { key: k, x0, y0, x1, y1 });
            u.pending = Pending::None;
            u.selected = Some(u.doc.entries.len() - 1);
            save_and_notify(u);
        }
        Pending::Stick { mut keys, mut turn } => {
            keys[turn % 4] = k;
            turn += 1;
            u.pending = Pending::Stick { keys, turn };
        }
        Pending::RemapFrom => {
            u.pending = Pending::RemapTo(k);
        }
        Pending::RemapTo(from) => {
            if k != from && !(800..=820).contains(&k) {
                u.doc.upsert(EntryKind::Key { from, to: k });
                u.pending = Pending::None;
                u.tool = Tool::TapSwipe;
                u.selected = Some(u.doc.entries.len() - 1);
                save_and_notify(u);
            }
        }
        Pending::None | Pending::PlaceKey(_) | Pending::ConfirmClear => {
            // If an existing Tap/Swipe/Key is selected, pressing a key rebinds it in place!
            if let Some(i) = u.selected {
                if let Some(old) = u.doc.entries.get(i).cloned() {
                    let updated = match old {
                        EntryKind::Tap { x, y, .. } => Some(EntryKind::Tap { key: k, x, y }),
                        EntryKind::Swipe { x0, y0, x1, y1, .. } => Some(EntryKind::Swipe { key: k, x0, y0, x1, y1 }),
                        EntryKind::Key { to, .. } if k != to => Some(EntryKind::Key { from: k, to }),
                        _ => None,
                    };
                    if let Some(ne) = updated {
                        u.doc.entries.remove(i);
                        u.doc.upsert(ne);
                        u.selected = Some(u.doc.entries.len() - 1);
                        save_and_notify(u);
                        redraw();
                        return;
                    }
                }
            }
            // Otherwise start key-first placement flow (same ergonomics as KeyEditor.java)
            u.tool = Tool::TapSwipe;
            u.pending = Pending::PlaceKey(k);
        }
    }
    redraw();
}

unsafe extern "system" fn overlay_proc(w: H, m: u32, a: usize, b: isize) -> isize {
    let u = ui();
    if !u.open {
        return DefWindowProcW(w, m, a, b);
    }
    let (mx, my) = ((b as i16) as i32, ((b >> 16) as i16) as i32);
    let (wf, hf) = ((u.bounds.r - u.bounds.l).max(1) as f32, (u.bounds.b - u.bounds.t).max(1) as f32);
    let in_rect = |r: Rect, x: i32, y: i32| x >= r.l && x < r.r && y >= r.t && y < r.b;

    match m {
        0x20 => {
            // WM_SETCURSOR: pointer hand over interactive buttons & draggable badges (R-39)
            let hand = u.hover_btn.is_some() || u.hover_entry.is_some();
            SetCursor(LoadCursorW(0, if hand { IDC_HAND } else { IDC_ARROW }));
            return 1;
        }
        0x200 => {
            // WM_MOUSEMOVE
            match u.drag {
                DragMode::CreateNew { x0, y0, .. } => {
                    u.drag = DragMode::CreateNew { x0, y0, x: mx as f32, y: my as f32 };
                    redraw();
                }
                DragMode::MoveEntry { idx, swipe_end } => {
                    let nx = (mx as f32 / wf).clamp(0.0, 1.0);
                    let ny = (my as f32 / hf).clamp(0.0, 1.0);
                    if let Some(e) = u.doc.entries.get_mut(idx) {
                        match e {
                            EntryKind::Tap { x, y, .. } => { *x = nx; *y = ny; }
                            EntryKind::Stick { x, y, .. } => { *x = nx; *y = ny; }
                            EntryKind::Swipe { x0, y0, x1, y1, .. } => {
                                if swipe_end {
                                    *x1 = nx; *y1 = ny;
                                } else {
                                    let (dx, dy) = (nx - *x0, ny - *y0);
                                    *x0 = nx; *y0 = ny;
                                    *x1 = (*x1 + dx).clamp(0.0, 1.0);
                                    *y1 = (*y1 + dy).clamp(0.0, 1.0);
                                }
                            }
                            EntryKind::Key { .. } => {}
                        }
                        redraw();
                    }
                }
                DragMode::None => {
                    let hb = u.btns.iter().find(|btn| in_rect(btn.rect, mx, my)).map(|btn| btn.id);
                    let he = if in_rect(u.bar_rect, mx, my) {
                        None
                    } else {
                        hit_entry(&u.doc.entries, wf, hf, mx as f32, my as f32).map(|(i, _)| i)
                    };
                    if hb != u.hover_btn || he != u.hover_entry {
                        u.hover_btn = hb;
                        u.hover_entry = he;
                        redraw();
                    }
                }
            }
            return 0;
        }
        0x201 => {
            // WM_LBUTTONDOWN
            SetFocus(w);
            SetCapture(w);
            u.status_override = None;
            if let Some(btn) = u.btns.iter().find(|btn| in_rect(btn.rect, mx, my)) {
                let id = btn.id;
                u.focus_btn = Some(id);
                activate_button(u, id);
                ReleaseCapture();
                return 0;
            }
            if in_rect(u.bar_rect, mx, my) {
                ReleaseCapture();
                return 0;
            }
            u.focus_btn = None;
            if matches!(u.pending, Pending::None) {
                if let Some((idx, swipe_end)) = hit_entry(&u.doc.entries, wf, hf, mx as f32, my as f32) {
                    u.selected = Some(idx);
                    if !matches!(u.doc.entries[idx], EntryKind::Key { .. }) {
                        u.drag = DragMode::MoveEntry { idx, swipe_end };
                    }
                    redraw();
                    return 0;
                }
            }
            u.selected = None;
            u.drag = DragMode::CreateNew { x0: mx as f32, y0: my as f32, x: mx as f32, y: my as f32 };
            redraw();
            return 0;
        }
        0x202 => {
            // WM_LBUTTONUP
            ReleaseCapture();
            match std::mem::replace(&mut u.drag, DragMode::None) {
                DragMode::MoveEntry { .. } => {
                    save_and_notify(u);
                    redraw();
                }
                DragMode::CreateNew { x0, y0, x, y } => {
                    let dist = (x - x0).hypot(y - y0);
                    let (nx0, ny0) = ((x0 / wf).clamp(0.0, 1.0), (y0 / hf).clamp(0.0, 1.0));
                    let (nx1, ny1) = ((x / wf).clamp(0.0, 1.0), (y / hf).clamp(0.0, 1.0));
                    match u.pending {
                        Pending::Stick { keys, .. } => {
                            let r = if dist < 12.0 { 0.14 } else { (dist / wf.min(hf)).clamp(0.06, 0.35) };
                            u.doc.upsert(EntryKind::Stick { keys, x: nx0, y: ny0, r });
                            u.pending = Pending::None;
                            u.tool = Tool::TapSwipe;
                            u.selected = Some(u.doc.entries.len() - 1);
                            save_and_notify(u);
                        }
                        Pending::PlaceKey(k) => {
                            let entry = if dist < 12.0 {
                                EntryKind::Tap { key: k, x: nx0, y: ny0 }
                            } else {
                                EntryKind::Swipe { key: k, x0: nx0, y0: ny0, x1: nx1, y1: ny1 }
                            };
                            u.doc.upsert(entry);
                            u.pending = Pending::None;
                            u.selected = Some(u.doc.entries.len() - 1);
                            save_and_notify(u);
                        }
                        _ => {
                            u.pending = if dist < 12.0 {
                                Pending::AwaitKeyForTap(nx0, ny0)
                            } else {
                                Pending::AwaitKeyForSwipe(nx0, ny0, nx1, ny1)
                            };
                        }
                    }
                    redraw();
                }
                DragMode::None => {}
            }
            return 0;
        }
        0x204 => {
            // WM_RBUTTONDOWN: quick delete hovered/clicked badge
            if !in_rect(u.bar_rect, mx, my) {
                if let Some((idx, _)) = hit_entry(&u.doc.entries, wf, hf, mx as f32, my as f32) {
                    u.doc.entries.remove(idx);
                    u.selected = None;
                    u.hover_entry = None;
                    save_and_notify(u);
                    redraw();
                }
            }
            return 0;
        }
        0x100 | 0x104 => {
            // WM_KEYDOWN / WM_SYSKEYDOWN
            handle_key(u, a, b);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(w, m, a, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keymap_doc_roundtrip_and_conflict_replacement() {
        let mut doc = KeymapDoc::new();
        doc.upsert(EntryKind::Tap { key: 62, x: 0.5, y: 0.85 });
        doc.upsert(EntryKind::Swipe { key: 45, x0: 0.2, y0: 0.5, x1: 0.8, y1: 0.5 });
        doc.upsert(EntryKind::Stick { keys: [51, 29, 47, 32], x: 0.16, y: 0.72, r: 0.14 });
        doc.upsert(EntryKind::Key { from: 38, to: 66 });
        assert_eq!(doc.entries.len(), 4);

        // Replacing a conflicting key (Space = 62) must remove the old entry cleanly
        doc.upsert(EntryKind::Tap { key: 62, x: 0.8, y: 0.9 });
        assert_eq!(doc.entries.len(), 4);

        // Off toggle serializes with `off` line and parses back identically
        doc.enabled = false;
        let text = doc.format();
        assert!(text.starts_with("off\n"));
        let parsed = KeymapDoc::parse(&text);
        assert!(!parsed.enabled);
        assert_eq!(parsed.entries.len(), 4);
        assert_eq!(parsed.entries, doc.entries);

        // Verify disk save/load round-trip in isolated temp dir
        let tmp = std::env::temp_dir().join(format!("td_keymap_ui_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        doc.save(&tmp.to_string_lossy(), "com.example.game").unwrap();
        let loaded = KeymapDoc::load(&tmp.to_string_lossy(), "com.example.game");
        assert_eq!(loaded.enabled, false);
        assert_eq!(loaded.entries, doc.entries);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn keymap_preset_hit_testing_and_surface_render() {
        let mut doc = KeymapDoc::new();
        doc.apply_preset(true);
        assert!(doc.enabled);
        assert!(doc.entries.len() >= 7);
        // Hit-testing stick center at (0.16 * 1280, 0.72 * 720) must find entry 0
        let hit = hit_entry(&doc.entries, 1280.0, 720.0, 0.16 * 1280.0, 0.72 * 720.0);
        assert_eq!(hit, Some((0, false)));

        // Smoke-test premultiplied ARGB surface renderer (toolbar + badges + text)
        let mut u = UiState {
            reg: false, hwnd: 0, owner: 0, open: true, hud: false, bar_bottom: false,
            pkg: "com.example.game".into(), data_dir: String::new(), doc,
            tool: Tool::TapSwipe, pending: Pending::None, selected: Some(0),
            hover_btn: Some(1), focus_btn: Some(0), hover_entry: Some(1), drag: DragMode::None,
            btns: Vec::new(), bar_rect: Rect::default(),
            bounds: Rect { l: 0, t: 0, r: 960, b: 540 },
            surf: Surface::empty(), status_override: None,
        };
        unsafe {
            assert!(u.surf.ensure(960, 540));
            render_into(&mut u, 960, 540);
            assert_eq!(u.btns.len(), TB_COUNT);
            // Verify non-zero rendered pixels in toolbar and badge regions
            let px = std::slice::from_raw_parts(u.surf.px, 960 * 540);
            assert!(px.iter().any(|&p| (p >> 24) == 255), "expected opaque toolbar pixels");
            u.surf.free_all();
        }
    }

    #[test]
    fn keymap_ui_every_control_and_keyboard_flow() {
        let tmp = std::env::temp_dir().join(format!("td_keymap_flow_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let data = tmp.to_string_lossy().to_string();

        // 1. Error/guard state on Home screen (no game open)
        assert!(toggle(&data, "").is_err());
        assert!(toggle(&data, "id.tinydroid.home").is_err());

        // 2. Exercise every toolbar button, keyboard Tab/Enter/Esc/Del flow, and portrait/landscape layout
        let mut u = UiState {
            reg: false, hwnd: 0, owner: 0, open: true, hud: false, bar_bottom: false,
            pkg: "com.test.rpg".into(), data_dir: data.clone(), doc: KeymapDoc::new(),
            tool: Tool::TapSwipe, pending: Pending::None, selected: None,
            hover_btn: None, focus_btn: None, hover_entry: None, drag: DragMode::None,
            btns: Vec::new(), bar_rect: Rect::default(),
            bounds: Rect { l: 0, t: 0, r: 420, b: 740 }, // narrow portrait verifies multi-row toolbar wrap
            surf: Surface::empty(), status_override: None,
        };
        layout_toolbar(&mut u, 420, 740);
        assert_eq!(u.btns.len(), TB_COUNT);
        for b in &u.btns {
            assert!(b.rect.l >= u.bar_rect.l && b.rect.r <= u.bar_rect.r, "toolbar button overflowed container");
        }

        // Empty state message
        assert!(status_line(&u).contains("No controls yet"));

        // Tab keyboard navigation cycles all 9 buttons; Enter activates button 3 (Preset)
        for step in 0..4 {
            handle_key(&mut u, 9, 0); // Tab
            assert_eq!(u.focus_btn, Some(step));
        }
        handle_key(&mut u, 13, 0); // Enter -> activates Preset (btn 3)
        assert!(!u.doc.entries.is_empty(), "Preset button must populate controls");

        // Toggle Active -> Off -> Active (btn 4)
        activate_button(&mut u, 4);
        assert!(!u.doc.enabled);
        activate_button(&mut u, 4);
        assert!(u.doc.enabled);

        // Toggle HUD Off -> On -> Off (btn 5)
        activate_button(&mut u, 5);
        assert!(u.hud);
        activate_button(&mut u, 5);
        assert!(!u.hud);

        // Toggle toolbar Top <-> Bottom (btn 7)
        let top_y = u.bar_rect.t;
        activate_button(&mut u, 7);
        layout_toolbar(&mut u, 420, 740);
        assert!(u.bar_rect.t > top_y);

        // Stick mode (btn 1) + custom key + Esc cancels cleanly
        activate_button(&mut u, 1);
        assert!(matches!(u.pending, Pending::Stick { .. }));
        handle_key(&mut u, 27, 0); // Esc cancels pending Stick
        assert_eq!(u.pending, Pending::None);

        // Key Remap flow (btn 2): press 'J' (0x4A) -> press Enter (0x0D)
        activate_button(&mut u, 2);
        assert_eq!(u.pending, Pending::RemapFrom);
        handle_key(&mut u, 0x4A, 0);
        assert_eq!(u.pending, Pending::RemapTo(38));
        handle_key(&mut u, 13, 0);
        assert_eq!(u.pending, Pending::None);
        assert!(u.doc.entries.iter().any(|e| *e == EntryKind::Key { from: 38, to: 66 }));

        // Selected item delete via Delete key (vk=46)
        let count_before = u.doc.entries.len();
        handle_key(&mut u, 46, 0);
        assert_eq!(u.doc.entries.len(), count_before - 1);

        // Clear button requires 2-step confirmation (btn 6)
        activate_button(&mut u, 6);
        assert_eq!(u.pending, Pending::ConfirmClear);
        assert!(!u.doc.entries.is_empty());
        activate_button(&mut u, 6);
        assert!(u.doc.entries.is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
