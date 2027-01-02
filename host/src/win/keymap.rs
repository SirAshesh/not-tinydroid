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

// ---- Tinydroid built-in palette (all pairs WCAG AA / 1.4.11 verified) ----
const COL_BG: (u8, u8, u8) = (0x0a, 0x0f, 0x1c);     // #0a0f1c (panel surface)
const COL_WELL: (u8, u8, u8) = (0x08, 0x0d, 0x18);   // #080d18 (recessed segmented well)
const COL_SURF: (u8, u8, u8) = (0x11, 0x1a, 0x2e);   // #111a2e (elevated chip/button surface)
const COL_LIT: (u8, u8, u8) = (0x18, 0x24, 0x43);    // #182443 (hover surface)
const COL_TEXT: (u8, u8, u8) = (0xdb, 0xe7, 0xff);   // #dbe7ff (15.38:1 on BG, 12.31:1 on LIT)
const COL_MUTED: (u8, u8, u8) = (0x92, 0xa7, 0xc7);  // #92a7c7 (7.81:1 on BG, 7.08:1 on SURF)
const COL_ACCENT: (u8, u8, u8) = (0x1f, 0x57, 0xc3); // #1f57c3 (single deliberate accent, 6.54:1 w/ white)
const COL_WHITE: (u8, u8, u8) = (0xff, 0xff, 0xff);  // #ffffff
const COL_LINE: (u8, u8, u8) = (0x24, 0x36, 0x5c);   // #24365c (subtle internal divider)
const COL_RIM: (u8, u8, u8) = (0x4e, 0x72, 0xb8);    // #4e72b8 (4.03:1 on BG, 3.65:1 on SURF)
const COL_BORDER: (u8, u8, u8) = (0x5c, 0x85, 0xd6); // #5c85d6 (5.27:1 on BG, 4.21:1 on LIT)
const COL_FOCUS: (u8, u8, u8) = (0x7f, 0xb0, 0xff);  // #7fb0ff (focus ring, 8.70:1 on BG)
const COL_OK: (u8, u8, u8) = (0x4a, 0xde, 0x80);     // #4ade80 (active dot, 10.98:1 on BG)
const COL_DANGER: (u8, u8, u8) = (0xb9, 0x2b, 0x3b); // #b92b3b (destructive confirm/delete, 6.05:1 w/ white)
const COL_DANGER_RIM: (u8, u8, u8) = (0xff, 0x9a, 0xa6); // #ff9aa6 (danger highlight rim)

const CLASS_NAME: &str = "TinydroidKeymapOverlay";
const IDC_ARROW: usize = 32512;
const IDC_HAND: usize = 32649;

// ---- Keymap document model (compatible with core/src/keymap.rs & java/tinydroid/Keymap.java) ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PresetKind {
    ActionRpg,
    FpsAim,
    MobaSkill,
}

impl PresetKind {
    pub fn label(self) -> &'static str {
        match self {
            PresetKind::ActionRpg => "Action RPG",
            PresetKind::FpsAim => "FPS / Aim",
            PresetKind::MobaSkill => "MOBA",
        }
    }
    fn next(self) -> Self {
        match self {
            PresetKind::ActionRpg => PresetKind::FpsAim,
            PresetKind::FpsAim => PresetKind::MobaSkill,
            PresetKind::MobaSkill => PresetKind::ActionRpg,
        }
    }
}

pub const PROFILE_COUNT: usize = 3;
const PROFILE_NAMES: [&str; PROFILE_COUNT] = ["Main", "Combat", "Alt"];

#[derive(Clone, PartialEq, Debug)]
pub enum EntryKind {
    Tap { key: i32, x: f32, y: f32 },
    Swipe { key: i32, x0: f32, y0: f32, x1: f32, y1: f32 },
    Stick { keys: [i32; 4], x: f32, y: f32, r: f32 },
    Key { from: i32, to: i32 },
    Aim { key: i32, x: f32, y: f32, sens: f32 },
    Skill { key: i32, x: f32, y: f32, r: f32, cx: f32, cy: f32 },
    Zoom { x: f32, y: f32, r: f32, step: f32 },
}

impl EntryKind {
    pub fn pressed_keys(&self) -> Vec<i32> {
        match *self {
            EntryKind::Tap { key, .. }
            | EntryKind::Swipe { key, .. }
            | EntryKind::Key { from: key, .. }
            | EntryKind::Aim { key, .. }
            | EntryKind::Skill { key, .. } => vec![key],
            EntryKind::Stick { keys, .. } => keys.to_vec(),
            EntryKind::Zoom { .. } => Vec::new(),
        }
    }
    pub fn conflicts_with(&self, other: &EntryKind) -> Option<i32> {
        if matches!((self, other), (EntryKind::Aim { .. }, EntryKind::Aim { .. })) {
            return Some(1);
        }
        if matches!((self, other), (EntryKind::Zoom { .. }, EntryKind::Zoom { .. })) {
            return Some(1);
        }
        let a = self.pressed_keys();
        let b = other.pressed_keys();
        a.into_iter().find(|k| *k > 0 && b.contains(k))
    }
    pub fn label(&self) -> String {
        match *self {
            EntryKind::Tap { key, .. } | EntryKind::Swipe { key, .. } => key_name(key),
            EntryKind::Stick { keys, .. } => format!("{} {} {} {}", key_name(keys[0]), key_name(keys[1]), key_name(keys[2]), key_name(keys[3])),
            EntryKind::Key { from, to } => format!("{} -> {}", key_name(from), key_name(to)),
            EntryKind::Aim { key, sens, .. } => format!("Aim {} ({:.1}x)", key_name(key), sens),
            EntryKind::Skill { key, .. } => format!("Skill {}", key_name(key)),
            EntryKind::Zoom { .. } => "Scroll Zoom".into(),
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
            EntryKind::Aim { key, x, y, sens } => format!(
                "aim {key} {:.4} {:.4} {:.2}",
                x.clamp(0., 1.), y.clamp(0., 1.), sens.clamp(0.2, 3.0)
            ),
            EntryKind::Skill { key, x, y, r, cx, cy } => format!(
                "skill {key} {:.4} {:.4} {:.4} {:.4} {:.4}",
                x.clamp(0., 1.), y.clamp(0., 1.), r.clamp(0.05, 0.35), cx.clamp(0., 1.), cy.clamp(0., 1.)
            ),
            EntryKind::Zoom { x, y, r, step } => format!(
                "zoom {:.4} {:.4} {:.4} {:.4}",
                x.clamp(0., 1.), y.clamp(0., 1.), r.clamp(0.08, 0.35), step.clamp(0.03, 0.22)
            ),
        }
    }
    pub fn parse_line(line: &str) -> Option<Self> {
        let w: Vec<&str> = line.split_ascii_whitespace().collect();
        let key = |i: usize| w.get(i)?.parse::<i32>().ok().filter(|k| (1..1000).contains(k) && *k != 820);
        let trig = |i: usize| key(i).filter(|k| *k != 3 && *k != 4);
        let part = |i: usize| w.get(i)?.parse::<f32>().ok().filter(|p| (0.0..=1.0).contains(p));
        let num = |i: usize, lo: f32, hi: f32| w.get(i)?.parse::<f32>().ok().filter(|p| p.is_finite() && *p >= lo && *p <= hi);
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
            "aim" => Some(EntryKind::Aim {
                key: trig(1)?,
                x: part(2)?,
                y: part(3)?,
                sens: num(4, 0.1, 4.0).unwrap_or(1.0),
            }),
            "skill" => Some(EntryKind::Skill {
                key: trig(1)?,
                x: part(2)?,
                y: part(3)?,
                r: num(4, 0.04, 0.40)?,
                cx: part(5).unwrap_or(0.5),
                cy: part(6).unwrap_or(0.5),
            }),
            "zoom" => Some(EntryKind::Zoom {
                x: part(1)?,
                y: part(2)?,
                r: num(3, 0.06, 0.40).unwrap_or(0.18),
                step: num(4, 0.02, 0.25).unwrap_or(0.09),
            }),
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
    pub fn apply_genre_preset(&mut self, kind: PresetKind, landscape: bool) {
        self.entries.clear();
        self.enabled = true;
        match kind {
            PresetKind::ActionRpg => {
                if landscape {
                    self.entries.push(EntryKind::Stick { keys: [51, 29, 47, 32], x: 0.16, y: 0.72, r: 0.14 });
                    self.entries.push(EntryKind::Tap { key: 62, x: 0.85, y: 0.80 }); // Space
                    self.entries.push(EntryKind::Tap { key: 59, x: 0.92, y: 0.67 }); // Shift
                    self.entries.push(EntryKind::Tap { key: 33, x: 0.79, y: 0.64 }); // E
                    self.entries.push(EntryKind::Tap { key: 45, x: 0.88, y: 0.50 }); // Q
                    self.entries.push(EntryKind::Tap { key: 46, x: 0.72, y: 0.78 }); // R
                    self.entries.push(EntryKind::Tap { key: 34, x: 0.68, y: 0.54 }); // F
                    self.entries.push(EntryKind::Tap { key: 8, x: 0.92, y: 0.24 });  // 1
                    self.entries.push(EntryKind::Tap { key: 9, x: 0.92, y: 0.34 });  // 2
                    self.entries.push(EntryKind::Zoom { x: 0.50, y: 0.45, r: 0.18, step: 0.09 });
                } else {
                    self.entries.push(EntryKind::Stick { keys: [51, 29, 47, 32], x: 0.24, y: 0.78, r: 0.14 });
                    self.entries.push(EntryKind::Tap { key: 62, x: 0.78, y: 0.82 }); // Space
                    self.entries.push(EntryKind::Tap { key: 33, x: 0.82, y: 0.68 }); // E
                    self.entries.push(EntryKind::Tap { key: 45, x: 0.64, y: 0.74 }); // Q
                    self.entries.push(EntryKind::Zoom { x: 0.50, y: 0.45, r: 0.18, step: 0.09 });
                }
            }
            PresetKind::FpsAim => {
                self.entries.push(EntryKind::Stick { keys: [51, 29, 47, 32], x: 0.16, y: 0.72, r: 0.14 });
                self.entries.push(EntryKind::Aim { key: 68, x: 0.62, y: 0.45, sens: 1.0 }); // Backtick / Mid-Click
                self.entries.push(EntryKind::Tap { key: tinydroid_core::keymap::LMB, x: 0.86, y: 0.74 }); // Fire
                self.entries.push(EntryKind::Tap { key: tinydroid_core::keymap::RMB, x: 0.93, y: 0.52 }); // Scope/ADS
                self.entries.push(EntryKind::Tap { key: 46, x: 0.80, y: 0.86 }); // R Reload
                self.entries.push(EntryKind::Tap { key: 62, x: 0.92, y: 0.82 }); // Space Jump
                self.entries.push(EntryKind::Tap { key: 31, x: 0.74, y: 0.86 }); // C Crouch
                self.entries.push(EntryKind::Tap { key: 34, x: 0.66, y: 0.62 }); // F Interact
                self.entries.push(EntryKind::Zoom { x: 0.50, y: 0.45, r: 0.16, step: 0.08 });
            }
            PresetKind::MobaSkill => {
                self.entries.push(EntryKind::Stick { keys: [51, 29, 47, 32], x: 0.16, y: 0.74, r: 0.14 });
                self.entries.push(EntryKind::Skill { key: 45, x: 0.74, y: 0.82, r: 0.12, cx: 0.50, cy: 0.50 }); // Q Skill 1
                self.entries.push(EntryKind::Skill { key: 33, x: 0.80, y: 0.66, r: 0.12, cx: 0.50, cy: 0.50 }); // E Skill 2
                self.entries.push(EntryKind::Skill { key: 46, x: 0.90, y: 0.56, r: 0.13, cx: 0.50, cy: 0.50 }); // R Ultimate
                self.entries.push(EntryKind::Tap { key: 62, x: 0.88, y: 0.80 }); // Space Basic Attack
                self.entries.push(EntryKind::Tap { key: 34, x: 0.66, y: 0.86 }); // F Spell / Recall
                self.entries.push(EntryKind::Zoom { x: 0.50, y: 0.45, r: 0.16, step: 0.08 });
            }
        }
    }
    pub fn file_path(data_dir: &str, pkg: &str) -> Option<PathBuf> {
        if data_dir.is_empty() || pkg.is_empty() || pkg.contains(['/', '\\']) || pkg.contains("..") {
            return None;
        }
        Some(PathBuf::from(data_dir).join("data").join("system").join("keys").join(pkg))
    }
    pub fn profiles_dir(data_dir: &str, pkg: &str) -> Option<PathBuf> {
        let p = Self::file_path(data_dir, pkg)?;
        Some(p.with_file_name(format!("{pkg}.profiles")))
    }
    pub fn load_active_slot(data_dir: &str, pkg: &str) -> usize {
        let Some(dir) = Self::profiles_dir(data_dir, pkg) else { return 0 };
        std::fs::read_to_string(dir.join("active.txt"))
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|&i| i < PROFILE_COUNT)
            .unwrap_or(0)
    }
    pub fn load_slot(data_dir: &str, pkg: &str, slot: usize) -> Self {
        let slot = slot.min(PROFILE_COUNT - 1);
        if let Some(dir) = Self::profiles_dir(data_dir, pkg) {
            let sp = dir.join(format!("slot_{slot}.cfg"));
            if let Ok(s) = std::fs::read_to_string(&sp) {
                return Self::parse(&s);
            }
        }
        if slot == 0 { Self::load(data_dir, pkg) } else { Self::new() }
    }
    pub fn save_slot(&self, data_dir: &str, pkg: &str, slot: usize) -> std::io::Result<()> {
        let slot = slot.min(PROFILE_COUNT - 1);
        if let Some(dir) = Self::profiles_dir(data_dir, pkg) {
            std::fs::create_dir_all(&dir)?;
            let sp = dir.join(format!("slot_{slot}.cfg"));
            std::fs::write(&sp, self.format())?;
            std::fs::write(dir.join("active.txt"), format!("{slot}\n"))?;
        }
        self.save(data_dir, pkg)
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
        821 => "LMB".into(),
        822 => "RMB".into(),
        823 => "MMB".into(),
        57 => "LAlt".into(),
        58 => "RAlt".into(),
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
        0x12 => if far { 58 } else { 57 },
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
    font_sm: H,
    font_title: H,
}
impl Surface {
    const fn empty() -> Self {
        Self {
            dc: 0, bmp: 0, old: 0, px: std::ptr::null_mut(), w: 0, h: 0,
            txt_dc: 0, txt_bmp: 0, txt_old: 0, txt_px: std::ptr::null_mut(), txt_w: 0, txt_h: 0,
            font_ui: 0, font_bold: 0, font_sm: 0, font_title: 0,
        }
    }
    unsafe fn ensure_fonts(&mut self) {
        let face = wide("Segoe UI");
        if self.font_ui == 0 {
            self.font_ui = CreateFontW(-13, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 4, 0, face.as_ptr());
        }
        if self.font_bold == 0 {
            self.font_bold = CreateFontW(-13, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 4, 0, face.as_ptr());
        }
        if self.font_sm == 0 {
            self.font_sm = CreateFontW(-11, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 4, 0, face.as_ptr());
        }
        if self.font_title == 0 {
            self.font_title = CreateFontW(-15, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 4, 0, face.as_ptr());
        }
    }
    unsafe fn ensure(&mut self, w: i32, h: i32) -> bool {
        let (w, h) = (w.max(1), h.max(1));
        self.ensure_fonts();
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
        if self.font_sm != 0 { DeleteObject(self.font_sm); self.font_sm = 0; }
        if self.font_title != 0 { DeleteObject(self.font_title); self.font_title = 0; }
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
    fn fill_rect(&mut self, r: Rect, rgb: (u8, u8, u8), alpha: u8) {
        let (x0, y0, x1, y1) = (r.l.max(0), r.t.max(0), r.r.min(self.w), r.b.min(self.h));
        for y in y0..y1 {
            for x in x0..x1 {
                self.blend_px(x, y, rgb, alpha);
            }
        }
    }
    fn fill_shadow_rounded(&mut self, r: Rect, rad: f32, spread: i32, max_alpha: u8) {
        let s = spread.max(1);
        let (x0, y0, x1, y1) = ((r.l - s).max(0), (r.t - s + 2).max(0), (r.r + s).min(self.w), (r.b + s + 4).min(self.h));
        let half_w = (r.r - r.l) as f32 * 0.5;
        let half_h = (r.b - r.t) as f32 * 0.5;
        let cx = r.l as f32 + half_w;
        let cy = r.t as f32 + half_h + 2.5;
        let rad = rad.min(half_w).min(half_h).max(0.0);
        let sf = s as f32;
        for y in y0..y1 {
            let py = (y as f32 + 0.5 - cy).abs() - (half_h - rad);
            for x in x0..x1 {
                let px = (x as f32 + 0.5 - cx).abs() - (half_w - rad);
                let sd = px.max(0.0).hypot(py.max(0.0)) + px.max(py).min(0.0) - rad;
                if sd > 0.0 && sd < sf {
                    let t = 1.0 - (sd / sf);
                    let a = ((max_alpha as f32) * t * t).round() as u8;
                    self.blend_px(x, y, (0x02, 0x05, 0x0c), a);
                }
            }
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
    unsafe fn measure_text(&mut self, text: &str, font_kind: u8) -> i32 {
        self.ensure_fonts();
        if !self.ensure_txt(64, 32) {
            return (text.chars().count() as i32) * 7;
        }
        let font = match font_kind {
            1 => self.font_bold,
            2 => self.font_sm,
            3 => self.font_title,
            _ => self.font_ui,
        };
        let old = SelectObject(self.txt_dc, font);
        let w = wide(text);
        let mut sz = Point::default();
        GetTextExtentPoint32W(self.txt_dc, w.as_ptr(), (w.len().saturating_sub(1)) as i32, &mut sz);
        SelectObject(self.txt_dc, old);
        sz.x.max(4)
    }
    unsafe fn draw_text_font(&mut self, r: Rect, text: &str, rgb: (u8, u8, u8), alpha: u8, font_kind: u8, align: u32) {
        self.ensure_fonts();
        let (rw, rh) = ((r.r - r.l).max(1), (r.b - r.t).max(1));
        if !self.ensure_txt(rw, rh) { return; }
        for y in 0..rh as usize {
            std::ptr::write_bytes(self.txt_px.add(y * self.txt_w as usize), 0, rw as usize);
        }
        let font = match font_kind {
            1 => self.font_bold,
            2 => self.font_sm,
            3 => self.font_title,
            _ => self.font_ui,
        };
        let old = SelectObject(self.txt_dc, font);
        SetBkMode(self.txt_dc, 1);
        SetTextColor(self.txt_dc, 0x00ff_ffff);
        let mut tr_rc = Rect { l: 0, t: 0, r: rw, b: rh };
        DrawTextW(self.txt_dc, wide(text).as_ptr(), -1, &mut tr_rc, align | 0x8020 | 0x0004);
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
    unsafe fn draw_text(&mut self, r: Rect, text: &str, rgb: (u8, u8, u8), alpha: u8, bold: bool, align: u32) {
        self.draw_text_font(r, text, rgb, alpha, if bold { 1 } else { 0 }, align);
    }
}

/// Crisp custom SDF micro-icons (uniform 1.45px stroke weight, zero OS font dependency).
fn draw_tb_icon(surf: &mut Surface, id: usize, cx: f32, cy: f32, col: (u8, u8, u8), active: bool, bar_bottom: bool) {
    let t = 1.45;
    match id {
        0 => {
            // Tap / Swipe: target circle + center dot
            surf.stroke_circle(cx, cy, 5.2, t, col, 255);
            surf.fill_circle(cx, cy, 1.9, col, 255);
        }
        1 => {
            // Stick: circular pad + 4-way D-pad cross
            surf.stroke_circle(cx, cy, 5.6, 1.25, col, 220);
            surf.draw_segment(cx - 3.0, cy, cx + 3.0, cy, t, col, 255);
            surf.draw_segment(cx, cy - 3.0, cx, cy + 3.0, t, col, 255);
        }
        2 => {
            // Remap: opposing horizontal swap arrows
            surf.draw_segment(cx - 4.5, cy - 2.3, cx + 4.0, cy - 2.3, t, col, 255);
            surf.draw_segment(cx + 1.8, cy - 4.5, cx + 4.2, cy - 2.3, t, col, 255);
            surf.draw_segment(cx + 4.5, cy + 2.3, cx - 4.0, cy + 2.3, t, col, 255);
            surf.draw_segment(cx - 1.8, cy + 4.5, cx - 4.2, cy + 2.3, t, col, 255);
        }
        3 => {
            // Preset: 2x2 layout grid
            for (dx, dy) in [(-3.0f32, -3.0f32), (2.2, -3.0), (-3.0, 2.2), (2.2, 2.2)] {
                let r = Rect {
                    l: (cx + dx - 1.6).round() as i32,
                    t: (cy + dy - 1.6).round() as i32,
                    r: (cx + dx + 2.2).round() as i32,
                    b: (cy + dy + 2.2).round() as i32,
                };
                surf.stroke_rounded(r, 1.2, 1.25, col, 255);
            }
        }
        4 => {
            // Active/Paused: real state indicator dot (paired with visible text label)
            if active {
                surf.fill_circle(cx, cy, 3.6, COL_OK, 255);
            } else {
                surf.stroke_circle(cx, cy, 3.6, 1.5, COL_MUTED, 255);
            }
        }
        5 => {
            // HUD: eye glyph (slashed when off)
            surf.draw_segment(cx - 5.2, cy, cx - 1.8, cy - 3.0, t, col, 255);
            surf.draw_segment(cx - 1.8, cy - 3.0, cx + 1.8, cy - 3.0, t, col, 255);
            surf.draw_segment(cx + 1.8, cy - 3.0, cx + 5.2, cy, t, col, 255);
            surf.draw_segment(cx - 5.2, cy, cx - 1.8, cy + 3.0, t, col, 255);
            surf.draw_segment(cx - 1.8, cy + 3.0, cx + 1.8, cy + 3.0, t, col, 255);
            surf.draw_segment(cx + 1.8, cy + 3.0, cx + 5.2, cy, t, col, 255);
            surf.fill_circle(cx, cy, 1.6, col, 255);
            if !active {
                surf.draw_segment(cx - 4.6, cy + 4.2, cx + 4.6, cy - 4.2, 1.5, COL_MUTED, 255);
            }
        }
        6 => {
            // Clear: clean trash bin outline
            surf.draw_segment(cx - 4.4, cy - 3.2, cx + 4.4, cy - 3.2, t, col, 255);
            surf.draw_segment(cx - 1.8, cy - 5.0, cx + 1.8, cy - 5.0, t, col, 255);
            surf.draw_segment(cx - 3.2, cy - 3.0, cx - 2.6, cy + 4.8, t, col, 255);
            surf.draw_segment(cx + 3.2, cy - 3.0, cx + 2.6, cy + 4.8, t, col, 255);
            surf.draw_segment(cx - 2.6, cy + 4.8, cx + 2.6, cy + 4.8, t, col, 255);
        }
        7 => {
            // Dock Top/Bottom: frame + highlighted dock strip at the target position
            let frame = Rect {
                l: (cx - 5.5).round() as i32,
                t: (cy - 5.5).round() as i32,
                r: (cx + 5.5).round() as i32,
                b: (cy + 5.5).round() as i32,
            };
            surf.stroke_rounded(frame, 2.0, 1.25, col, 235);
            let strip_y = if bar_bottom { cy - 2.8 } else { cy + 2.8 };
            surf.draw_segment(cx - 3.2, strip_y, cx + 3.2, strip_y, 2.1, col, 255);
        }
        8 => {
            // Done: crisp checkmark
            surf.draw_segment(cx - 4.4, cy + 0.3, cx - 1.2, cy + 3.6, 1.7, col, 255);
            surf.draw_segment(cx - 1.2, cy + 3.6, cx + 4.8, cy - 3.4, 1.7, col, 255);
        }
        9 => {
            // Aim (Shooting Mode): precision crosshair reticle
            surf.stroke_circle(cx, cy, 4.4, 1.3, col, 255);
            surf.draw_segment(cx - 6.2, cy, cx - 2.6, cy, t, col, 255);
            surf.draw_segment(cx + 2.6, cy, cx + 6.2, cy, t, col, 255);
            surf.draw_segment(cx, cy - 6.2, cx, cy - 2.6, t, col, 255);
            surf.draw_segment(cx, cy + 2.6, cx, cy + 6.2, t, col, 255);
        }
        10 => {
            // Skill (MOBA Smart Cast): skill button + directional aim arrow
            surf.stroke_circle(cx - 1.2, cy + 1.2, 3.6, 1.3, col, 255);
            surf.draw_segment(cx + 1.2, cy - 1.2, cx + 5.2, cy - 5.2, t, col, 255);
            surf.draw_segment(cx + 2.2, cy - 5.2, cx + 5.2, cy - 5.2, t, col, 255);
            surf.draw_segment(cx + 5.2, cy - 2.2, cx + 5.2, cy - 5.2, t, col, 255);
        }
        11 => {
            // Zoom (Scroll Pinch): opposing diagonal pinch arrows
            surf.draw_segment(cx - 4.8, cy - 4.8, cx - 1.4, cy - 1.4, t, col, 255);
            surf.draw_segment(cx - 4.8, cy - 4.8, cx - 1.8, cy - 4.8, t, col, 255);
            surf.draw_segment(cx - 4.8, cy - 4.8, cx - 4.8, cy - 1.8, t, col, 255);
            surf.draw_segment(cx + 4.8, cy + 4.8, cx + 1.4, cy + 1.4, t, col, 255);
            surf.draw_segment(cx + 4.8, cy + 4.8, cx + 1.8, cy + 4.8, t, col, 255);
            surf.draw_segment(cx + 4.8, cy + 4.8, cx + 4.8, cy + 1.8, t, col, 255);
        }
        _ => {}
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
    Aim,
    Skill,
    Zoom,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Pending {
    None,
    /// User pressed a key first; next click/drag places a Tap or Swipe for that key.
    PlaceKey(i32),
    /// User clicked/dragged on screen first; next key press finishes binding the Tap/Swipe.
    AwaitKeyForTap(f32, f32),
    AwaitKeyForSwipe(f32, f32, f32, f32),
    /// User placed a MOBA smart-cast skill circle; next key press assigns its trigger key.
    AwaitKeyForSkill(f32, f32, f32),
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
    /// Creating a new Tap/Swipe, Stick, Aim, Skill, or Zoom on empty canvas
    CreateNew { x0: f32, y0: f32, x: f32, y: f32 },
    /// Repositioning an existing entry (`idx`, optional swipe-end flag)
    MoveEntry { idx: usize, swipe_end: bool },
    /// Resizing radius/sensitivity of Stick, Skill, Zoom, or Aim via its corner handle
    ResizeEntry { idx: usize },
}

const TB_COUNT: usize = 12;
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
    profile_slot: usize,
    preset_kind: PresetKind,
    doc: KeymapDoc,
    tool: Tool,
    pending: Pending,
    selected: Option<usize>,
    hover_btn: Option<usize>,
    focus_btn: Option<usize>,
    hover_entry: Option<usize>,
    hover_delete: bool,
    hover_resize: bool,
    hover_empty_preset: Option<usize>,
    hover_profile: Option<usize>,
    hover_cancel: bool,
    drag: DragMode,
    btns: Vec<Btn>,
    profile_rects: [Rect; PROFILE_COUNT],
    empty_preset_rects: [Rect; 3],
    bar_rect: Rect,
    well_rect: Rect,
    cancel_rect: Rect,
    bounds: Rect, // screen-space rect of device area
    surf: Surface,
    status_override: Option<String>,
    /// Currently pressed keycodes during gameplay for live HUD highlight & stick deflection
    live_keys: Vec<i32>,
    /// Whether Shooting Mode (Aim Lock) cursor capture is currently active
    aim_locked: bool,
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
    profile_slot: 0,
    preset_kind: PresetKind::ActionRpg,
    doc: KeymapDoc { enabled: true, entries: Vec::new() },
    tool: Tool::TapSwipe,
    pending: Pending::None,
    selected: None,
    hover_btn: None,
    focus_btn: None,
    hover_entry: None,
    hover_delete: false,
    hover_resize: false,
    hover_empty_preset: None,
    hover_profile: None,
    hover_cancel: false,
    drag: DragMode::None,
    btns: Vec::new(),
    profile_rects: [Rect { l: 0, t: 0, r: 0, b: 0 }; PROFILE_COUNT],
    empty_preset_rects: [Rect { l: 0, t: 0, r: 0, b: 0 }; 3],
    bar_rect: Rect { l: 0, t: 0, r: 0, b: 0 },
    well_rect: Rect { l: 0, t: 0, r: 0, b: 0 },
    cancel_rect: Rect { l: 0, t: 0, r: 0, b: 0 },
    bounds: Rect { l: 0, t: 0, r: 0, b: 0 },
    surf: Surface::empty(),
    status_override: None,
    live_keys: Vec::new(),
    aim_locked: false,
};

#[allow(static_mut_refs)]
fn ui() -> &'static mut UiState { unsafe { &mut UI } }

/// Is the interactive control-mapping editor currently open?
pub fn is_open() -> bool { ui().open }

/// Switch active multi-profile slot (`0..PROFILE_COUNT`) live via hotkey (`Ctrl+Shift+1..3`) or toolbar.
pub fn switch_profile_slot(slot: usize) -> Option<String> {
    if slot >= PROFILE_COUNT { return None; }
    let u = ui();
    if u.pkg.is_empty() || u.pkg == "id.tinydroid.home" { return None; }
    // Save current slot before switching
    let _ = u.doc.save_slot(&u.data_dir, &u.pkg, u.profile_slot);
    u.profile_slot = slot;
    u.doc = KeymapDoc::load_slot(&u.data_dir, &u.pkg, slot);
    let _ = u.doc.save_slot(&u.data_dir, &u.pkg, slot);
    u.selected = None;
    u.pending = Pending::None;
    u.live_keys.clear();
    let msg = format!("Controls: Profile {} ({})", slot + 1, PROFILE_NAMES[slot]);
    u.status_override = Some(msg.clone());
    super::window::push_ask(super::window::Ask::KeymapReload(u.open));
    sync_bounds();
    if u.open || u.hud || u.aim_locked { redraw(); }
    Some(msg)
}

/// Update live pressed-key state during gameplay so the HUD highlights active controls immediately.
pub fn notify_key(code: i32, down: bool) {
    if code <= 0 { return; }
    let u = ui();
    if u.open { return; }
    let relevant = u.doc.entries.iter().any(|e| e.pressed_keys().contains(&code));
    if !relevant { return; }
    let changed = if down {
        if !u.live_keys.contains(&code) { u.live_keys.push(code); true } else { false }
    } else {
        let before = u.live_keys.len();
        u.live_keys.retain(|&k| k != code);
        u.live_keys.len() != before
    };
    if changed && u.hud && u.doc.enabled && !u.doc.entries.is_empty() {
        redraw();
    }
}

/// Clear all live pressed keys on window focus loss.
pub fn clear_live_keys() {
    let u = ui();
    if !u.live_keys.is_empty() {
        u.live_keys.clear();
        if !u.open && u.hud && u.doc.enabled { redraw(); }
    }
}

/// Update Shooting Mode (Aim Lock) state for the HUD indicator pill.
pub fn set_aim_locked(locked: bool) {
    let u = ui();
    if u.aim_locked == locked { return; }
    u.aim_locked = locked;
    if locked && u.hwnd == 0 {
        unsafe { ensure_window(); }
    }
    sync_bounds();
    if !u.open && (u.hud || locked) {
        redraw();
    }
}

/// Set current foreground app package + data directory (called when switching apps or opening editor).
pub fn set_context(data_dir: &str, pkg: &str) {
    let u = ui();
    let changed = u.pkg != pkg || u.data_dir != data_dir;
    if changed {
        u.data_dir = data_dir.to_string();
        u.pkg = pkg.to_string();
        u.profile_slot = KeymapDoc::load_active_slot(data_dir, pkg);
        u.doc = KeymapDoc::load_slot(data_dir, pkg, u.profile_slot);
        u.selected = None;
        u.pending = Pending::None;
        u.status_override = None;
        u.live_keys.clear();
        u.aim_locked = false;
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
    super::window::unlock_aim();
    u.data_dir = data_dir.to_string();
    u.pkg = pkg.to_string();
    u.profile_slot = KeymapDoc::load_active_slot(data_dir, pkg);
    u.doc = KeymapDoc::load_slot(data_dir, pkg, u.profile_slot);
    u.tool = Tool::TapSwipe;
    u.pending = Pending::None;
    u.selected = None;
    u.hover_btn = None;
    u.focus_btn = None;
    u.hover_entry = None;
    u.hover_delete = false;
    u.hover_resize = false;
    u.hover_empty_preset = None;
    u.hover_profile = None;
    u.hover_cancel = false;
    u.drag = DragMode::None;
    u.status_override = None;
    u.live_keys.clear();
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
    u.hover_delete = false;
    u.hover_resize = false;
    u.hover_empty_preset = None;
    u.hover_profile = None;
    u.hover_cancel = false;
    let _ = u.doc.save_slot(&u.data_dir, &u.pkg, u.profile_slot);
    unsafe {
        if u.hwnd != 0 {
            if u.aim_locked || (u.hud && u.doc.enabled && !u.doc.entries.is_empty()) {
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
    u.aim_locked = false;
    u.live_keys.clear();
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
    let visible_needed = u.open || u.aim_locked || (u.hud && u.doc.enabled && !u.doc.entries.is_empty());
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
            let r = 22.0;
            (x * w - r, y * h - r, x * w + r, y * h + r)
        }
        EntryKind::Aim { x, y, .. } => {
            let r = 26.0;
            (x * w - r, y * h - r, x * w + r, y * h + r)
        }
        EntryKind::Stick { x, y, r, .. } => {
            let rad = (r * w.min(h)).max(38.0);
            (x * w - rad, y * h - rad, x * w + rad, y * h + rad)
        }
        EntryKind::Skill { x, y, r, .. } => {
            let rad = (r * w.min(h)).max(30.0);
            (x * w - rad, y * h - rad, x * w + rad, y * h + rad)
        }
        EntryKind::Zoom { x, y, r, .. } => {
            let rad = (r * w.min(h)).max(34.0);
            (x * w - rad, y * h - rad, x * w + rad, y * h + rad)
        }
        EntryKind::Key { .. } => {
            let n = all[..idx].iter().filter(|o| matches!(o, EntryKind::Key { .. })).count();
            let rows = ((h * 0.56) / 40.0).floor().max(1.0) as usize;
            let l = 14.0 + (n / rows) as f32 * 136.0;
            let t = h * 0.25 + (n % rows) as f32 * 40.0;
            (l, t, l + 126.0, t + 34.0)
        }
    }
}

/// Center of the quick-delete `x` handle for a selected entry.
fn delete_handle_center(e: &EntryKind, w: f32, h: f32, all: &[EntryKind], idx: usize) -> (f32, f32) {
    match *e {
        EntryKind::Tap { x, y, .. } | EntryKind::Swipe { x0: x, y0: y, .. } => {
            let (cx, cy) = (x * w, y * h);
            ((cx + 18.0).clamp(12.0, w - 12.0), (cy - 18.0).clamp(12.0, h - 12.0))
        }
        EntryKind::Aim { x, y, .. } => {
            ((x * w + 22.0).clamp(12.0, w - 12.0), (y * h - 22.0).clamp(12.0, h - 12.0))
        }
        EntryKind::Stick { x, y, r, .. } => {
            let rad = (r * w.min(h)).max(38.0);
            let d = rad * 0.72;
            ((x * w + d).clamp(12.0, w - 12.0), (y * h - d).clamp(12.0, h - 12.0))
        }
        EntryKind::Skill { x, y, r, .. } => {
            let rad = (r * w.min(h)).max(30.0);
            let d = rad * 0.72;
            ((x * w + d).clamp(12.0, w - 12.0), (y * h - d).clamp(12.0, h - 12.0))
        }
        EntryKind::Zoom { x, y, r, .. } => {
            let rad = (r * w.min(h)).max(34.0);
            let d = rad * 0.72;
            ((x * w + d).clamp(12.0, w - 12.0), (y * h - d).clamp(12.0, h - 12.0))
        }
        EntryKind::Key { .. } => {
            let (_, t, r, _) = entry_box(e, w, h, all, idx);
            ((r - 2.0).clamp(12.0, w - 12.0), (t + 2.0).clamp(12.0, h - 12.0))
        }
    }
}

/// Center of the bottom-right resize/sensitivity handle for Stick, Skill, Zoom, or Aim.
fn entry_resize_center(e: &EntryKind, w: f32, h: f32) -> Option<(f32, f32)> {
    match *e {
        EntryKind::Stick { x, y, r, .. } => {
            let rad = (r * w.min(h)).max(38.0);
            let d = rad * 0.72;
            Some(((x * w + d).clamp(12.0, w - 12.0), (y * h + d).clamp(12.0, h - 12.0)))
        }
        EntryKind::Skill { x, y, r, .. } => {
            let rad = (r * w.min(h)).max(30.0);
            let d = rad * 0.72;
            Some(((x * w + d).clamp(12.0, w - 12.0), (y * h + d).clamp(12.0, h - 12.0)))
        }
        EntryKind::Zoom { x, y, r, .. } => {
            let rad = (r * w.min(h)).max(34.0);
            let d = rad * 0.72;
            Some(((x * w + d).clamp(12.0, w - 12.0), (y * h + d).clamp(12.0, h - 12.0)))
        }
        EntryKind::Aim { x, y, .. } => {
            Some(((x * w + 22.0).clamp(12.0, w - 12.0), (y * h + 22.0).clamp(12.0, h - 12.0)))
        }
        _ => None,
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
    // Check smaller badges before larger stick/zoom rings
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

fn btn_disabled(u: &UiState, id: usize) -> bool {
    id == 6 && u.doc.entries.is_empty() && !matches!(u.pending, Pending::ConfirmClear)
}

fn toolbar_labels(u: &UiState) -> [String; TB_COUNT] {
    [
        tr!("Tap/Swipe").to_string(),
        tr!("Stick").to_string(),
        tr!("Remap").to_string(),
        tr!("Preset").to_string(),
        if u.doc.enabled { tr!("Active").to_string() } else { tr!("Paused").to_string() },
        if u.hud { tr!("HUD: On").to_string() } else { tr!("HUD").to_string() },
        if matches!(u.pending, Pending::ConfirmClear) { tr!("Confirm?").to_string() } else { tr!("Clear").to_string() },
        String::new(), // Icon-only Dock Top/Bottom button
        tr!("Done").to_string(),
        tr!("Aim").to_string(),
        tr!("Skill").to_string(),
        tr!("Zoom").to_string(),
    ]
}

fn layout_toolbar(u: &mut UiState, w: i32, h: i32) {
    u.btns.clear();
    u.well_rect = Rect::default();
    u.cancel_rect = Rect::default();
    u.profile_rects = [Rect::default(); PROFILE_COUNT];

    let pad = 10;
    let gap = 5;
    let btn_h = 28;
    let max_bar_w = (w - 16).clamp(264, 760);
    let labels = toolbar_labels(u);

    // Measure exact button widths (icon + text + balanced horizontal padding)
    let mut bw = [0i32; TB_COUNT];
    for id in 0..TB_COUNT {
        if id == 7 {
            bw[id] = 28;
        } else {
            let tw = unsafe { u.surf.measure_text(&labels[id], if id == 8 { 1 } else { 0 }) };
            bw[id] = (tw + 28).clamp(52, 118);
        }
    }

    let inner_w = max_bar_w - pad * 2;
    let bar_l = (w - max_bar_w) / 2;

    // Header right controls: 4 (Active), 5 (HUD), 7 (Dock), 8 (Done)
    let header_ids = [4usize, 5, 7, 8];
    let header_ctrl_w: i32 = header_ids.iter().map(|&id| bw[id]).sum::<i32>() + gap * 3;
    let left_header_w = 200; // "Controls" + key chip + P1/P2/P3 pills
    let header_single = header_ctrl_w + left_header_w + gap <= inner_w;

    // Recessed well tools + actions: [0, 1, 9, 10, 11, 2] | [3, 6]
    let well_order = [0usize, 1, 9, 10, 11, 2, 3, 6];
    let well_total_w: i32 = well_order.iter().map(|&id| bw[id]).sum::<i32>() + gap * 7 + 10;
    let tools_single = well_total_w + 8 <= inner_w;

    let header_h = if header_single { btn_h } else { 24 + 6 + btn_h };
    let tools_h = if tools_single { btn_h + 8 } else { (btn_h * 2 + gap) + 8 };
    let status_h = 28;
    let bar_h = pad + header_h + 8 + tools_h + 8 + status_h + 6;
    let bar_t = if u.bar_bottom { (h - bar_h - 14).max(8) } else { 12 };
    u.bar_rect = Rect { l: bar_l, t: bar_t, r: bar_l + max_bar_w, b: bar_t + bar_h };

    // Profile pills P1 / P2 / P3 placed cleanly in header top-left after title
    let p_y = bar_t + pad + 3;
    let mut px = bar_l + 80;
    for slot in 0..PROFILE_COUNT {
        let pw = 28;
        u.profile_rects[slot] = Rect { l: px, t: p_y, r: px + pw, b: p_y + 21 };
        px += pw + 4;
    }

    let mut placed = [Rect::default(); TB_COUNT];

    // Place Header controls (4, 5, 7, 8)
    let hy = if header_single { bar_t + pad } else { bar_t + pad + 28 };
    if header_single {
        let mut x = bar_l + max_bar_w - pad - header_ctrl_w;
        for &id in &header_ids {
            placed[id] = Rect { l: x, t: hy, r: x + bw[id], b: hy + btn_h };
            x += bw[id] + gap;
        }
    } else {
        let total = header_ctrl_w.min(inner_w);
        let scale = if header_ctrl_w > inner_w { inner_w as f32 / header_ctrl_w as f32 } else { 1.0 };
        let mut x = bar_l + pad + (inner_w - total) / 2;
        for &id in &header_ids {
            let w_i = ((bw[id] as f32) * scale).round().max(26.0) as i32;
            placed[id] = Rect { l: x, t: hy, r: (x + w_i).min(bar_l + max_bar_w - pad), b: hy + btn_h };
            x += w_i + gap;
        }
    }

    // Place Recessed Tools & Actions row
    let well_t = bar_t + pad + header_h + 8;
    u.well_rect = Rect { l: bar_l + pad, t: well_t, r: bar_l + max_bar_w - pad, b: well_t + tools_h };
    if tools_single {
        let y = well_t + 4;
        let mut x = u.well_rect.l + 4;
        for &id in &[0usize, 1, 9, 10, 11, 2] {
            placed[id] = Rect { l: x, t: y, r: x + bw[id], b: y + btn_h };
            x += bw[id] + gap;
        }
        let act_w = bw[3] + gap + bw[6];
        let mut ax = u.well_rect.r - 4 - act_w;
        for &id in &[3usize, 6] {
            placed[id] = Rect { l: ax, t: y, r: ax + bw[id], b: y + btn_h };
            ax += bw[id] + gap;
        }
    } else {
        // Two balanced rows inside recessed well: row 1 = [0, 1, 9, 10], row 2 = [11, 2, 3, 6]
        let avail = (u.well_rect.r - u.well_rect.l - 8).max(180);
        for (ri, row) in [&[0usize, 1, 9, 10][..], &[11usize, 2, 3, 6][..]].iter().enumerate() {
            let y = well_t + 4 + (ri as i32) * (btn_h + gap);
            let raw_w: i32 = row.iter().map(|&id| bw[id]).sum::<i32>() + gap * (row.len() as i32 - 1);
            let scale = if raw_w > avail { avail as f32 / raw_w as f32 } else { 1.0 };
            let used = ((raw_w as f32) * scale).round() as i32;
            let mut x = u.well_rect.l + (u.well_rect.r - u.well_rect.l - used) / 2;
            for &id in *row {
                let w_i = ((bw[id] as f32) * scale).round().max(42.0) as i32;
                placed[id] = Rect { l: x, t: y, r: (x + w_i).min(u.well_rect.r - 4), b: y + btn_h };
                x += w_i + gap;
            }
        }
    }

    // Store in canonical ID order 0..TB_COUNT so Tab navigation stays logical and deterministic
    for id in 0..TB_COUNT {
        u.btns.push(Btn { rect: placed[id], id });
    }

    // Cancel chip in status bar when an interactive flow is pending
    if !matches!(u.pending, Pending::None) {
        let cy = u.bar_rect.b - 28;
        u.cancel_rect = Rect { l: u.bar_rect.r - pad - 68, t: cy + 2, r: u.bar_rect.r - pad, b: cy + 22 };
    }
}

fn status_tag_and_line(u: &UiState) -> (&'static str, String, bool) {
    if let Some(ref s) = u.status_override {
        return ("DONE", s.clone(), false);
    }
    match u.pending {
        Pending::PlaceKey(k) => (
            "PLACE",
            format!("Key {}: click screen for Tap, or drag for Swipe.", key_name(k)),
            true,
        ),
        Pending::AwaitKeyForTap(_, _) => (
            "BIND",
            "Press any keyboard key to assign this Tap.".into(),
            true,
        ),
        Pending::AwaitKeyForSwipe(_, _, _, _) => (
            "BIND",
            "Press any keyboard key to assign this Swipe.".into(),
            true,
        ),
        Pending::AwaitKeyForSkill(_, _, _) => (
            "SKILL",
            "Press a key (Q, E, R...) to bind this MOBA Smart-Cast skill.".into(),
            true,
        ),
        Pending::Stick { keys, .. } => (
            "STICK",
            format!(
                "Click or drag center ({} {} {} {}). Press 4 keys for custom.",
                key_name(keys[0]), key_name(keys[1]), key_name(keys[2]), key_name(keys[3])
            ),
            true,
        ),
        Pending::RemapFrom => (
            "STEP 1",
            "Press the source keyboard key to remap.".into(),
            true,
        ),
        Pending::RemapTo(from) => (
            "STEP 2",
            format!("{}: now press the Android target key.", key_name(from)),
            true,
        ),
        Pending::ConfirmClear => (
            "CONFIRM",
            "Click Confirm? to remove all controls in this profile.".into(),
            true,
        ),
        Pending::None => {
            if let Some(i) = u.selected {
                if let Some(e) = u.doc.entries.get(i) {
                    let extra = match e {
                        EntryKind::Stick { .. } | EntryKind::Skill { .. } | EntryKind::Zoom { .. } => {
                            "Drag center to move, corner handle to resize, or x to delete."
                        }
                        EntryKind::Aim { .. } => {
                            "Drag to move, corner handle adjusts sensitivity, press key to rebind toggle."
                        }
                        _ => "Drag to move, press a key to rebind, or click x / Del to remove.",
                    };
                    return ("EDIT", format!("[{}] {}", e.label(), extra), false);
                }
            }
            match u.tool {
                Tool::Aim => ("AIM", "Click right side of screen to place Shooting Mode camera look anchor.".into(), true),
                Tool::Skill => ("SKILL", "Click or drag on a MOBA skill button to place Smart-Cast aim.".into(), true),
                Tool::Zoom => ("ZOOM", "Click center of screen to place Scroll Wheel Pinch Zoom.".into(), true),
                _ => {
                    if u.doc.entries.is_empty() {
                        ("TIP", "No controls yet. Click screen for Tap, drag for Swipe, or pick a Preset.".into(), false)
                    } else {
                        (
                            "TIP",
                            format!("Profile {} ({}): Ctrl+Shift+1..3 switches profiles live.", u.profile_slot + 1, PROFILE_NAMES[u.profile_slot]),
                            false,
                        )
                    }
                }
            }
        }
    }
}

#[cfg(test)]
fn status_line(u: &UiState) -> String {
    status_tag_and_line(u).1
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
    u.empty_preset_rects = [Rect::default(); 3];

    if u.open {
        // Subtle midnight-navy scrim matching Tinydroid's DARK tone
        u.surf.clear(COL_BG, 96);
    } else {
        // Click-through HUD mode: fully transparent background
        u.surf.clear((0, 0, 0), 0);
    }

    let show_entries = u.open || (u.hud && u.doc.enabled);
    let badge_alpha = if u.open { 232u8 } else { 142u8 };
    let ring_alpha = if u.open { 255u8 } else { 170u8 };

    // 1. Draw all saved bindings (with live HUD key-press glow when playing)
    if show_entries {
        for i in 0..u.doc.entries.len() {
            let e = u.doc.entries[i].clone();
            let is_sel = u.open && u.selected == Some(i);
            let is_hov = u.open && u.hover_entry == Some(i);
            let is_moving = matches!(u.drag, DragMode::MoveEntry { idx, .. } if idx == i);
            let live_hit = !u.open && (
                e.pressed_keys().iter().any(|k| u.live_keys.contains(k))
                || (matches!(e, EntryKind::Aim { .. }) && u.aim_locked)
            );
            draw_entry(
                &mut u.surf, &e, wf, hf, &u.doc.entries, i,
                if live_hit { 236 } else { badge_alpha },
                if live_hit { 255 } else { ring_alpha },
                is_sel, is_hov, is_moving,
                u.hover_delete && is_sel, u.hover_resize && is_sel,
                if u.open { &[] } else { &u.live_keys },
                live_hit,
                u.aim_locked,
            );
        }
    }

    // 1b. Live Shooting Mode indicator pill in HUD when Aim Lock is active
    if !u.open && u.aim_locked {
        let aim_key_txt = u.doc.entries.iter().find_map(|e| match *e {
            EntryKind::Aim { key, .. } => Some(key_name(key)),
            _ => None,
        }).unwrap_or_else(|| "`".into());
        let txt = format!("AIM LOCKED  |  {aim_key_txt} / Mid-Click / Esc to unlock");
        let pw = (u.surf.measure_text(&txt, 2) + 32).min(w - 24);
        let rc = Rect { l: (w - pw) / 2, t: 10, r: (w + pw) / 2, b: 32 };
        u.surf.fill_rounded(rc, 6.0, COL_BG, 232);
        u.surf.stroke_rounded(rc, 6.0, 1.2, COL_OK, 240);
        u.surf.fill_circle(rc.l as f32 + 11.0, (rc.t + rc.b) as f32 * 0.5, 3.2, COL_OK, 255);
        u.surf.draw_text_font(Rect { l: rc.l + 18, t: rc.t, r: rc.r - 6, b: rc.b }, &txt, COL_TEXT, 255, 2, 1);
    }

    // 2. Draw live drag preview or pending placement badge + anchored callout
    if u.open {
        match u.drag {
            DragMode::CreateNew { x0, y0, x, y } => {
                let dist = (x - x0).hypot(y - y0);
                if matches!(u.pending, Pending::Stick { .. }) || u.tool == Tool::Stick {
                    let keys = match u.pending { Pending::Stick { keys, .. } => keys, _ => [51, 29, 47, 32] };
                    let r = if dist < 12.0 { 0.14 } else { (dist / wf.min(hf)).clamp(0.06, 0.35) };
                    let preview = EntryKind::Stick { keys, x: x0 / wf, y: y0 / hf, r };
                    draw_entry(&mut u.surf, &preview, wf, hf, &[], 0, 210, 255, true, false, true, false, false, &[], false, false);
                } else if u.tool == Tool::Aim {
                    let preview = EntryKind::Aim { key: 68, x: x0 / wf, y: y0 / hf, sens: 1.0 };
                    draw_entry(&mut u.surf, &preview, wf, hf, &[], 0, 210, 255, true, false, true, false, false, &[], false, false);
                } else if u.tool == Tool::Skill {
                    let r = if dist < 12.0 { 0.12 } else { (dist / wf.min(hf)).clamp(0.06, 0.30) };
                    let preview = EntryKind::Skill { key: 0, x: x0 / wf, y: y0 / hf, r, cx: 0.5, cy: 0.5 };
                    draw_entry(&mut u.surf, &preview, wf, hf, &[], 0, 210, 255, true, false, true, false, false, &[], false, false);
                } else if u.tool == Tool::Zoom {
                    let r = if dist < 12.0 { 0.18 } else { (dist / wf.min(hf)).clamp(0.08, 0.35) };
                    let preview = EntryKind::Zoom { x: x0 / wf, y: y0 / hf, r, step: 0.09 };
                    draw_entry(&mut u.surf, &preview, wf, hf, &[], 0, 210, 255, true, false, true, false, false, &[], false, false);
                } else {
                    let k = match u.pending { Pending::PlaceKey(k) => k, _ => 0 };
                    let preview = if dist < 12.0 {
                        EntryKind::Tap { key: k, x: x0 / wf, y: y0 / hf }
                    } else {
                        EntryKind::Swipe { key: k, x0: x0 / wf, y0: y0 / hf, x1: x / wf, y1: y / hf }
                    };
                    draw_entry(&mut u.surf, &preview, wf, hf, &[], 0, 210, 255, true, false, true, false, false, &[], false, false);
                }
            }
            DragMode::None => match u.pending {
                Pending::AwaitKeyForTap(nx, ny) => {
                    let preview = EntryKind::Tap { key: 0, x: nx, y: ny };
                    draw_entry(&mut u.surf, &preview, wf, hf, &[], 0, 225, 255, true, false, false, false, false, &[], false, false);
                    draw_key_callout(&mut u.surf, nx * wf, ny * hf, wf, hf, "Press any key...");
                }
                Pending::AwaitKeyForSwipe(x0, y0, x1, y1) => {
                    let preview = EntryKind::Swipe { key: 0, x0, y0, x1, y1 };
                    draw_entry(&mut u.surf, &preview, wf, hf, &[], 0, 225, 255, true, false, false, false, false, &[], false, false);
                    draw_key_callout(&mut u.surf, x0 * wf, y0 * hf, wf, hf, "Press any key...");
                }
                Pending::AwaitKeyForSkill(nx, ny, r) => {
                    let preview = EntryKind::Skill { key: 0, x: nx, y: ny, r, cx: 0.5, cy: 0.5 };
                    draw_entry(&mut u.surf, &preview, wf, hf, &[], 0, 225, 255, true, false, false, false, false, &[], false, false);
                    draw_key_callout(&mut u.surf, nx * wf, ny * hf, wf, hf, "Press skill key (Q/E/R)...");
                }
                _ => {}
            },
            _ => {}
        }

        // 3. Layout & draw floating two-zone Tinydroid Controls toolbar
        layout_toolbar(u, w, h);

        // 4. Empty-state onboarding card (only when canvas has zero controls and user is idle)
        if u.doc.entries.is_empty() && matches!(u.pending, Pending::None) && matches!(u.drag, DragMode::None) {
            draw_empty_card(u, w, h);
        }

        let br = u.bar_rect;
        u.surf.fill_shadow_rounded(br, 12.0, 10, 120);
        u.surf.fill_rounded(br, 12.0, COL_BG, 246);
        u.surf.stroke_rounded(br, 12.0, 1.5, COL_RIM, 255);

        // Header title + Multi-Profile switcher (P1 / P2 / P3) + real live key count chip
        let title_y = br.t + 10;
        let title_rc = Rect { l: br.l + 12, t: title_y, r: br.l + 78, b: title_y + 24 };
        u.surf.draw_text_font(title_rc, tr!("Controls"), COL_TEXT, 255, 1, 0);
        for slot in 0..PROFILE_COUNT {
            let pr = u.profile_rects[slot];
            let is_cur = u.profile_slot == slot;
            let is_hov = u.hover_profile == Some(slot);
            let pbg = if is_cur { COL_ACCENT } else if is_hov { COL_LIT } else { COL_SURF };
            let pfg = if is_cur { COL_WHITE } else { COL_MUTED };
            let pbd = if is_cur { COL_FOCUS } else if is_hov { COL_BORDER } else { COL_LINE };
            u.surf.fill_rounded(pr, 5.0, pbg, 255);
            u.surf.stroke_rounded(pr, 5.0, 1.0, pbd, 255);
            let plabel = format!("P{}", slot + 1);
            u.surf.draw_text_font(pr, &plabel, pfg, 255, 2, 1);
        }
        let count_txt = if u.doc.entries.len() == 1 {
            "1 key".to_string()
        } else {
            format!("{} keys", u.doc.entries.len())
        };
        let cw = u.surf.measure_text(&count_txt, 2) + 12;
        let chip_l = u.profile_rects[PROFILE_COUNT - 1].r + 6;
        if chip_l + cw < br.r - 12 {
            let chip_rc = Rect { l: chip_l, t: title_y + 3, r: chip_l + cw, b: title_y + 21 };
            let overlaps_hdr = u.btns.iter().any(|b| matches!(b.id, 4 | 5 | 7 | 8) && b.rect.t < chip_rc.b && b.rect.l < chip_rc.r + 4);
            if !overlaps_hdr {
                u.surf.fill_rounded(chip_rc, 5.0, COL_SURF, 255);
                u.surf.stroke_rounded(chip_rc, 5.0, 1.0, COL_LINE, 255);
                u.surf.draw_text_font(chip_rc, &count_txt, COL_MUTED, 255, 2, 1);
            }
        }

        // Recessed segmented well for tools & actions
        if u.well_rect.r > u.well_rect.l {
            u.surf.fill_rounded(u.well_rect, 8.0, COL_WELL, 255);
            u.surf.stroke_rounded(u.well_rect, 8.0, 1.0, COL_LINE, 255);
            // Quiet vertical divider between mode tools [0,1,9,10,11,2] and actions [3,6] on single row
            if let (Some(b2), Some(b3)) = (u.btns.get(2), u.btns.get(3)) {
                if b2.rect.t == b3.rect.t && b3.rect.l > b2.rect.r + 6 {
                    let dx = (b2.rect.r + b3.rect.l) / 2;
                    u.surf.fill_rect(Rect { l: dx, t: u.well_rect.t + 6, r: dx + 1, b: u.well_rect.b - 6 }, COL_LINE, 255);
                }
            }
        }

        // Render all 12 buttons with custom SDF icons & distinct hierarchy
        let labels = toolbar_labels(u);
        for btn in &u.btns {
            let active = match btn.id {
                0 => u.tool == Tool::TapSwipe && !matches!(u.pending, Pending::Stick { .. } | Pending::RemapFrom | Pending::RemapTo(_)),
                1 => u.tool == Tool::Stick || matches!(u.pending, Pending::Stick { .. }),
                2 => u.tool == Tool::Remap || matches!(u.pending, Pending::RemapFrom | Pending::RemapTo(_)),
                9 => u.tool == Tool::Aim,
                10 => u.tool == Tool::Skill || matches!(u.pending, Pending::AwaitKeyForSkill(..)),
                11 => u.tool == Tool::Zoom,
                4 => u.doc.enabled,
                5 => u.hud,
                6 => matches!(u.pending, Pending::ConfirmClear),
                _ => false,
            };
            let disabled = btn_disabled(u, btn.id);
            let hovered = !disabled && u.hover_btn == Some(btn.id);
            let focused = u.focus_btn == Some(btn.id);
            let is_primary = btn.id == 8;
            let is_danger = btn.id == 6 && active;
            let is_tool = matches!(btn.id, 0 | 1 | 2 | 9 | 10 | 11);

            let (bg, fg, border_col, border_w) = if is_primary {
                (
                    if hovered { (0x28, 0x67, 0xde) } else { COL_ACCENT },
                    COL_WHITE,
                    if focused { COL_WHITE } else { COL_FOCUS },
                    if focused { 2.0 } else { 1.2 },
                )
            } else if is_danger {
                (
                    if hovered { (0xd1, 0x36, 0x47) } else { COL_DANGER },
                    COL_WHITE,
                    if focused { COL_WHITE } else { COL_DANGER_RIM },
                    if focused { 2.0 } else { 1.2 },
                )
            } else if disabled {
                (COL_WELL, COL_MUTED, COL_LINE, 1.0)
            } else if is_tool && active {
                (COL_LIT, COL_WHITE, if focused { COL_FOCUS } else { COL_BORDER }, if focused { 2.0 } else { 1.3 })
            } else if (btn.id == 4 || btn.id == 5) && active {
                (COL_SURF, COL_TEXT, if focused { COL_FOCUS } else { COL_RIM }, if focused { 2.0 } else { 1.2 })
            } else if hovered {
                (COL_LIT, COL_TEXT, if focused { COL_FOCUS } else { COL_BORDER }, if focused { 2.0 } else { 1.1 })
            } else {
                (
                    if is_tool { COL_WELL } else { COL_SURF },
                    if is_tool { COL_MUTED } else { COL_TEXT },
                    if focused { COL_FOCUS } else if is_tool { COL_WELL } else { COL_LINE },
                    if focused { 2.0 } else { 1.0 },
                )
            };

            let rad = if is_primary { 7.0 } else { 6.0 };
            u.surf.fill_rounded(btn.rect, rad, bg, if disabled { 165 } else { 255 });
            if border_col != bg || focused {
                u.surf.stroke_rounded(btn.rect, rad, border_w, border_col, if disabled { 140 } else { 255 });
            }

            let cy = (btn.rect.t + btn.rect.b) as f32 * 0.5;
            if btn.id == 7 {
                let cx = (btn.rect.l + btn.rect.r) as f32 * 0.5;
                draw_tb_icon(&mut u.surf, btn.id, cx, cy, fg, active, u.bar_bottom);
            } else {
                let icon_col = if disabled {
                    COL_MUTED
                } else if is_tool && active {
                    COL_FOCUS
                } else {
                    fg
                };
                let icx = btn.rect.l as f32 + 12.0;
                draw_tb_icon(&mut u.surf, btn.id, icx, cy, icon_col, active, u.bar_bottom);
                let txt_rc = Rect { l: btn.rect.l + 20, t: btn.rect.t, r: btn.rect.r - 4, b: btn.rect.b };
                let font_k = if btn.rect.r - btn.rect.l < 64 { 2 } else if is_primary || is_danger || (is_tool && active) { 1 } else { 0 };
                u.surf.draw_text_font(txt_rc, &labels[btn.id], fg, if disabled { 140 } else { 255 }, font_k, 1);
            }
        }

        // Bottom status strip divider + contextual step badge + readable instruction + Cancel chip
        let foot_top = br.b - 31;
        u.surf.fill_rect(Rect { l: br.l + 10, t: foot_top, r: br.r - 10, b: foot_top + 1 }, COL_LINE, 255);

        let (tag, msg, urgent) = status_tag_and_line(u);
        let tag_w = u.surf.measure_text(tag, 2) + 12;
        let tag_rc = Rect { l: br.l + 12, t: foot_top + 6, r: br.l + 12 + tag_w, b: foot_top + 24 };
        let (tag_bg, tag_fg) = if matches!(u.pending, Pending::ConfirmClear) {
            (COL_DANGER, COL_WHITE)
        } else if urgent {
            (COL_ACCENT, COL_WHITE)
        } else {
            (COL_SURF, COL_MUTED)
        };
        u.surf.fill_rounded(tag_rc, 4.0, tag_bg, 255);
        u.surf.draw_text_font(tag_rc, tag, tag_fg, 255, 2, 1);

        let msg_r = if u.cancel_rect.r > u.cancel_rect.l { u.cancel_rect.l - 8 } else { br.r - 12 };
        let hint_rc = Rect { l: tag_rc.r + 8, t: foot_top + 4, r: msg_r.max(tag_rc.r + 20), b: br.b - 4 };
        u.surf.draw_text(hint_rc, &msg, if urgent { COL_TEXT } else { COL_MUTED }, 255, urgent, 0);

        if u.cancel_rect.r > u.cancel_rect.l {
            let cbg = if u.hover_cancel { COL_LIT } else { COL_SURF };
            u.surf.fill_rounded(u.cancel_rect, 5.0, cbg, 255);
            u.surf.stroke_rounded(u.cancel_rect, 5.0, 1.0, if u.hover_cancel { COL_BORDER } else { COL_RIM }, 255);
            u.surf.draw_text_font(u.cancel_rect, "Cancel", COL_TEXT, 255, 2, 1);
        }
    }
}

unsafe fn draw_empty_card(u: &mut UiState, w: i32, h: i32) {
    // Only show when there is comfortable canvas space away from the toolbar
    let (avail_t, avail_b) = if u.bar_bottom {
        (16, u.bar_rect.t - 16)
    } else {
        (u.bar_rect.b + 16, h - 16)
    };
    let avail_h = avail_b - avail_t;
    if w < 280 || avail_h < 186 {
        return;
    }

    let card_w = (w - 36).clamp(256, 376);
    let card_h = 176;
    let cl = (w - card_w) / 2;
    let ct = avail_t + (avail_h - card_h) / 2;
    let card = Rect { l: cl, t: ct, r: cl + card_w, b: ct + card_h };

    u.surf.fill_shadow_rounded(card, 12.0, 12, 115);
    u.surf.fill_rounded(card, 12.0, COL_BG, 240);
    u.surf.stroke_rounded(card, 12.0, 1.5, COL_RIM, 255);

    u.surf.draw_text_font(
        Rect { l: card.l + 18, t: card.t + 14, r: card.r - 18, b: card.t + 36 },
        "Map keyboard & mouse controls",
        COL_TEXT, 255, 3, 1,
    );
    u.surf.draw_text(
        Rect { l: card.l + 18, t: card.t + 42, r: card.r - 18, b: card.t + 62 },
        "Click game screen for Tap, or drag for Swipe",
        COL_MUTED, 255, false, 1,
    );
    u.surf.draw_text(
        Rect { l: card.l + 18, t: card.t + 62, r: card.r - 18, b: card.t + 82 },
        "Or pick a genre preset below to start immediately:",
        COL_MUTED, 255, false, 1,
    );

    u.surf.fill_rect(Rect { l: card.l + 20, t: card.t + 94, r: card.r - 20, b: card.t + 95 }, COL_LINE, 255);

    // 3 Genre Preset buttons: Action RPG, FPS / Aim, MOBA
    let presets = [
        (PresetKind::ActionRpg, 3usize),
        (PresetKind::FpsAim, 9usize),
        (PresetKind::MobaSkill, 10usize),
    ];
    let gap = 8;
    let pad = 16;
    let btn_w = (card_w - pad * 2 - gap * 2) / 3;
    let py = card.t + 110;
    for (idx, (kind, icon_id)) in presets.iter().enumerate() {
        let bx = card.l + pad + (idx as i32) * (btn_w + gap);
        let rc = Rect { l: bx, t: py, r: bx + btn_w, b: py + 36 };
        u.empty_preset_rects[idx] = rc;
        let hov = u.hover_empty_preset == Some(idx);
        let is_primary = idx == 0;
        let bg = if is_primary {
            if hov { (0x28, 0x67, 0xde) } else { COL_ACCENT }
        } else if hov {
            COL_LIT
        } else {
            COL_SURF
        };
        let bd = if is_primary { COL_FOCUS } else if hov { COL_BORDER } else { COL_RIM };
        u.surf.fill_rounded(rc, 7.0, bg, 255);
        u.surf.stroke_rounded(rc, 7.0, 1.2, bd, 255);
        draw_tb_icon(&mut u.surf, *icon_id, rc.l as f32 + 14.0, (rc.t + rc.b) as f32 * 0.5, COL_WHITE, false, false);
        u.surf.draw_text_font(Rect { l: rc.l + 22, t: rc.t, r: rc.r - 4, b: rc.b }, kind.label(), COL_WHITE, 255, 2, 1);
    }
    u.surf.draw_text_font(
        Rect { l: card.l + 14, t: card.t + 150, r: card.r - 14, b: card.t + 168 },
        "Tip: Switch P1-P3 profiles anytime with Ctrl+Shift+1..3",
        COL_MUTED, 255, 2, 1,
    );
}

unsafe fn draw_key_callout(surf: &mut Surface, ax: f32, ay: f32, wf: f32, hf: f32, label: &str) {
    let pw = (surf.measure_text(label, 1) + 22).max(108);
    let ph = 26;
    let cx = (ax as i32 - pw / 2).clamp(8, (wf as i32 - pw - 8).max(8));
    let cy = if ay + 58.0 < hf { (ay + 28.0) as i32 } else { (ay - 54.0).max(8.0) as i32 };
    let rc = Rect { l: cx, t: cy, r: cx + pw, b: cy + ph };
    surf.fill_rounded(rc, 6.0, COL_BG, 248);
    surf.stroke_rounded(rc, 6.0, 1.5, COL_FOCUS, 255);
    surf.draw_text(rc, label, COL_TEXT, 255, true, 1);
}

unsafe fn draw_resize_handle(surf: &mut Surface, rx: f32, ry: f32, hover_resize: bool) {
    let hr = 9.0;
    surf.fill_circle(rx, ry, hr + 1.5, COL_BG, 230);
    surf.fill_circle(rx, ry, hr, if hover_resize { COL_ACCENT } else { COL_LIT }, 255);
    surf.stroke_circle(rx, ry, hr, 1.5, COL_FOCUS, 255);
    surf.draw_segment(rx - 3.2, ry - 3.2, rx + 3.2, ry + 3.2, 1.4, COL_WHITE, 255);
    surf.draw_segment(rx + 0.6, ry + 3.2, rx + 3.2, ry + 3.2, 1.4, COL_WHITE, 255);
    surf.draw_segment(rx + 3.2, ry + 0.6, rx + 3.2, ry + 3.2, 1.4, COL_WHITE, 255);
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
    moving: bool,
    hover_delete: bool,
    hover_resize: bool,
    live_keys: &[i32],
    live_hit: bool,
    aim_locked: bool,
) {
    let core_fill = if selected || live_hit { COL_ACCENT } else if hovered { COL_LIT } else { COL_SURF };
    let ring_col = if selected || live_hit { COL_FOCUS } else if hovered { COL_TEXT } else { COL_BORDER };
    let ring_w = if selected || live_hit { 2.4 } else { 1.8 };

    match *e {
        EntryKind::Tap { key, x, y } => {
            let (cx, cy, r) = (x * w, y * h, 21.0);
            surf.fill_circle(cx, cy, r + 2.5, COL_BG, (ring_a as u32 * 3 / 4) as u8);
            surf.fill_circle(cx, cy, r, core_fill, fill_a);
            surf.stroke_circle(cx, cy, r, ring_w, ring_col, ring_a);
            if moving {
                surf.draw_segment(cx - 5.0, cy, cx + 5.0, cy, 1.2, COL_FOCUS, 210);
                surf.draw_segment(cx, cy - 5.0, cx, cy + 5.0, 1.2, COL_FOCUS, 210);
            }
            let txt = if key == 0 { "?".into() } else { key_name(key) };
            let rc = Rect { l: (cx - r) as i32, t: (cy - r) as i32, r: (cx + r) as i32, b: (cy + r) as i32 };
            let font_kind = if txt.chars().count() > 4 { 2 } else { 1 };
            surf.draw_text_font(rc, &txt, COL_WHITE, ring_a, font_kind, 1);
        }
        EntryKind::Swipe { key, x0, y0, x1, y1 } => {
            let (sx, sy, ex, ey) = (x0 * w, y0 * h, x1 * w, y1 * h);
            surf.draw_segment(sx, sy, ex, ey, 5.2, COL_BG, (ring_a as u32 * 3 / 4) as u8);
            surf.draw_segment(sx, sy, ex, ey, 2.6, ring_col, ring_a);
            let ang = (ey - sy).atan2(ex - sx);
            let head = 11.0;
            for d in [2.6f32, -2.6f32] {
                surf.draw_segment(ex, ey, ex + head * (ang + d).cos(), ey + head * (ang + d).sin(), 2.6, ring_col, ring_a);
            }
            let end_r = if selected { 7.5 } else { 6.0 };
            surf.fill_circle(ex, ey, end_r + 1.5, COL_BG, (ring_a as u32 * 3 / 4) as u8);
            surf.fill_circle(ex, ey, end_r, COL_ACCENT, fill_a);
            surf.stroke_circle(ex, ey, end_r, 1.5, COL_WHITE, ring_a);
            let r = 21.0;
            surf.fill_circle(sx, sy, r + 2.5, COL_BG, (ring_a as u32 * 3 / 4) as u8);
            surf.fill_circle(sx, sy, r, core_fill, fill_a);
            surf.stroke_circle(sx, sy, r, ring_w, ring_col, ring_a);
            let txt = if key == 0 { "?".into() } else { key_name(key) };
            let rc = Rect { l: (sx - r) as i32, t: (sy - r) as i32, r: (sx + r) as i32, b: (sy + r) as i32 };
            let font_kind = if txt.chars().count() > 4 { 2 } else { 1 };
            surf.draw_text_font(rc, &txt, COL_WHITE, ring_a, font_kind, 1);
        }
        EntryKind::Stick { keys, x, y, r } => {
            let (cx, cy) = (x * w, y * h);
            let rad = (r * w.min(h)).max(38.0);
            surf.fill_circle(cx, cy, rad, COL_BG, (fill_a as u32 * 5 / 9) as u8);
            surf.stroke_circle(cx, cy, rad + 1.5, 2.0, COL_BG, (ring_a as u32 / 2) as u8);
            surf.stroke_circle(cx, cy, rad, ring_w, ring_col, ring_a);
            // Live thumbstick deflection when playing in HUD mode
            let mut vx = 0.0f32;
            let mut vy = 0.0f32;
            if live_keys.contains(&keys[0]) { vy -= 1.0; }
            if live_keys.contains(&keys[1]) { vx -= 1.0; }
            if live_keys.contains(&keys[2]) { vy += 1.0; }
            if live_keys.contains(&keys[3]) { vx += 1.0; }
            let vlen = vx.hypot(vy).max(1.0);
            let knob_x = cx + (vx / vlen) * rad * 0.42;
            let knob_y = cy + (vy / vlen) * rad * 0.42;
            let inner = (rad * 0.28).clamp(11.0, 22.0);
            let knob_fill = if vx != 0. || vy != 0. { COL_ACCENT } else { COL_SURF };
            surf.fill_circle(knob_x, knob_y, inner, knob_fill, (fill_a as u32 * 4 / 5) as u8);
            surf.stroke_circle(knob_x, knob_y, inner, 1.4, ring_col, (ring_a as u32 * 4 / 5) as u8);
            let tick_in = inner + 5.0;
            let tick_out = (rad - 18.0).max(tick_in + 4.0);
            surf.draw_segment(cx, cy - tick_in, cx, cy - tick_out, 1.2, ring_col, (ring_a as u32 / 2) as u8);
            surf.draw_segment(cx, cy + tick_in, cx, cy + tick_out, 1.2, ring_col, (ring_a as u32 / 2) as u8);
            surf.draw_segment(cx - tick_in, cy, cx - tick_out, cy, 1.2, ring_col, (ring_a as u32 / 2) as u8);
            surf.draw_segment(cx + tick_in, cy, cx + tick_out, cy, 1.2, ring_col, (ring_a as u32 / 2) as u8);

            let dirs = [(0.0, -rad), (-rad, 0.0), (0.0, rad), (rad, 0.0)];
            for (k, (dx, dy)) in keys.iter().zip(dirs) {
                let (kx, ky) = (cx + dx, cy + dy);
                let txt = key_name(*k);
                let half_w = if txt.chars().count() > 2 { 19.0 } else { 14.0 };
                let half_h = 13.0;
                let rc = Rect {
                    l: (kx - half_w).round() as i32,
                    t: (ky - half_h).round() as i32,
                    r: (kx + half_w).round() as i32,
                    b: (ky + half_h).round() as i32,
                };
                let k_lit = selected || live_keys.contains(k);
                surf.fill_rounded(rc, 6.0, if k_lit { COL_ACCENT } else { COL_SURF }, if k_lit { 245 } else { fill_a });
                surf.stroke_rounded(rc, 6.0, 1.4, if k_lit { COL_FOCUS } else { ring_col }, ring_a);
                surf.draw_text_font(rc, &txt, COL_WHITE, ring_a, if txt.chars().count() > 3 { 2 } else { 1 }, 1);
            }
            if selected {
                if let Some((rx, ry)) = entry_resize_center(e, w, h) {
                    draw_resize_handle(surf, rx, ry, hover_resize);
                }
            }
        }
        EntryKind::Aim { key, x, y, sens } => {
            let (cx, cy, r) = (x * w, y * h, 24.0);
            surf.fill_circle(cx, cy, r + 2.5, COL_BG, (ring_a as u32 * 3 / 4) as u8);
            surf.fill_circle(cx, cy, r, if aim_locked { COL_LIT } else { core_fill }, fill_a);
            surf.stroke_circle(cx, cy, r, ring_w, if aim_locked { COL_OK } else { ring_col }, ring_a);
            // Crosshair lines
            let ret_col = if aim_locked { COL_OK } else { COL_WHITE };
            surf.draw_segment(cx - 14.0, cy, cx - 5.0, cy, 1.6, ret_col, ring_a);
            surf.draw_segment(cx + 5.0, cy, cx + 14.0, cy, 1.6, ret_col, ring_a);
            surf.draw_segment(cx, cy - 14.0, cx, cy - 5.0, 1.6, ret_col, ring_a);
            surf.draw_segment(cx, cy + 5.0, cx, cy + 14.0, 1.6, ret_col, ring_a);
            surf.fill_circle(cx, cy, 2.2, ret_col, ring_a);
            // Bottom keycap + sensitivity label
            let tag = format!("{} {:.1}x", key_name(key), sens);
            let tw = (surf.measure_text(&tag, 2) + 14).max(46);
            let pill = Rect { l: cx as i32 - tw / 2, t: (cy + r + 3.0) as i32, r: cx as i32 + tw / 2, b: (cy + r + 21.0) as i32 };
            surf.fill_rounded(pill, 5.0, COL_BG, 236);
            surf.stroke_rounded(pill, 5.0, 1.0, if aim_locked { COL_OK } else { ring_col }, ring_a);
            surf.draw_text_font(pill, &tag, COL_TEXT, ring_a, 2, 1);
            if selected {
                if let Some((rx, ry)) = entry_resize_center(e, w, h) {
                    draw_resize_handle(surf, rx, ry, hover_resize);
                }
            }
        }
        EntryKind::Skill { key, x, y, r, .. } => {
            let (cx, cy) = (x * w, y * h);
            let rad = (r * w.min(h)).max(30.0);
            // Translucent MOBA smart-cast range ring + aim direction vector hint
            surf.fill_circle(cx, cy, rad, COL_BG, (fill_a as u32 / 2) as u8);
            surf.stroke_circle(cx, cy, rad, 1.6, ring_col, (ring_a as u32 * 4 / 5) as u8);
            let aim_x = cx - rad * 0.65;
            let aim_y = cy - rad * 0.65;
            surf.draw_segment(cx, cy, aim_x, aim_y, 2.0, COL_FOCUS, ring_a);
            surf.draw_segment(aim_x, aim_y, aim_x + 7.0, aim_y + 1.5, 1.8, COL_FOCUS, ring_a);
            surf.draw_segment(aim_x, aim_y, aim_x + 1.5, aim_y + 7.0, 1.8, COL_FOCUS, ring_a);
            // Center skill key badge
            let br = 19.0;
            surf.fill_circle(cx, cy, br + 2.0, COL_BG, (ring_a as u32 * 3 / 4) as u8);
            surf.fill_circle(cx, cy, br, core_fill, fill_a);
            surf.stroke_circle(cx, cy, br, ring_w, ring_col, ring_a);
            let txt = if key == 0 { "?".into() } else { key_name(key) };
            let rc = Rect { l: (cx - br) as i32, t: (cy - br) as i32, r: (cx + br) as i32, b: (cy + br) as i32 };
            surf.draw_text_font(rc, &txt, COL_WHITE, ring_a, if txt.chars().count() > 3 { 2 } else { 1 }, 1);
            if selected {
                if let Some((rx, ry)) = entry_resize_center(e, w, h) {
                    draw_resize_handle(surf, rx, ry, hover_resize);
                }
            }
        }
        EntryKind::Zoom { x, y, r, .. } => {
            let (cx, cy) = (x * w, y * h);
            let rad = (r * w.min(h)).max(34.0);
            surf.fill_circle(cx, cy, rad, COL_BG, (fill_a as u32 / 3) as u8);
            surf.stroke_circle(cx, cy, rad, 1.6, ring_col, (ring_a as u32 * 4 / 5) as u8);
            // Diagonal two-finger pinch visualization
            let d = rad * 0.48;
            surf.draw_segment(cx - d, cy - d, cx + d, cy + d, 1.6, COL_FOCUS, (ring_a as u32 * 3 / 4) as u8);
            surf.fill_circle(cx - d, cy - d, 5.5, core_fill, fill_a);
            surf.stroke_circle(cx - d, cy - d, 5.5, 1.4, COL_WHITE, ring_a);
            surf.fill_circle(cx + d, cy + d, 5.5, core_fill, fill_a);
            surf.stroke_circle(cx + d, cy + d, 5.5, 1.4, COL_WHITE, ring_a);
            let pill = Rect { l: cx as i32 - 30, t: cy as i32 - 10, r: cx as i32 + 30, b: cy as i32 + 10 };
            surf.fill_rounded(pill, 5.0, COL_BG, 236);
            surf.stroke_rounded(pill, 5.0, 1.0, ring_col, ring_a);
            surf.draw_text_font(pill, "ZOOM", COL_TEXT, ring_a, 2, 1);
            if selected {
                if let Some((rx, ry)) = entry_resize_center(e, w, h) {
                    draw_resize_handle(surf, rx, ry, hover_resize);
                }
            }
        }
        EntryKind::Key { from, to } => {
            let (l, t, r, b) = entry_box(e, w, h, all, idx);
            let rc = Rect { l: l as i32, t: t as i32, r: r as i32, b: b as i32 };
            surf.fill_rounded(rc, 8.0, COL_BG, fill_a);
            surf.stroke_rounded(rc, 8.0, ring_w, ring_col, ring_a);
            let mid = (rc.l + rc.r) / 2;
            let left_cap = Rect { l: rc.l + 5, t: rc.t + 5, r: mid - 10, b: rc.b - 5 };
            let right_cap = Rect { l: mid + 10, t: rc.t + 5, r: rc.r - 5, b: rc.b - 5 };
            surf.fill_rounded(left_cap, 4.0, core_fill, 255);
            surf.fill_rounded(right_cap, 4.0, COL_SURF, 255);
            surf.stroke_rounded(right_cap, 4.0, 1.0, COL_RIM, 255);
            surf.draw_text_font(left_cap, &key_name(from), COL_WHITE, ring_a, 2, 1);
            surf.draw_text_font(right_cap, &key_name(to), COL_TEXT, ring_a, 2, 1);
            let cy = (rc.t + rc.b) as f32 * 0.5;
            let mx = mid as f32;
            surf.draw_segment(mx - 5.0, cy, mx + 4.5, cy, 1.4, COL_FOCUS, ring_a);
            surf.draw_segment(mx + 1.8, cy - 2.8, mx + 4.8, cy, 1.4, COL_FOCUS, ring_a);
            surf.draw_segment(mx + 1.8, cy + 2.8, mx + 4.8, cy, 1.4, COL_FOCUS, ring_a);
        }
    }

    // Selected quick-delete `x` handle (for every saved entry in editor mode)
    if selected && !all.is_empty() {
        let (dx, dy) = delete_handle_center(e, w, h, all, idx);
        let dr = 9.0;
        surf.fill_circle(dx, dy, dr + 1.5, COL_BG, 235);
        surf.fill_circle(dx, dy, dr, if hover_delete { COL_DANGER } else { COL_LIT }, 255);
        surf.stroke_circle(dx, dy, dr, 1.4, if hover_delete { COL_WHITE } else { COL_DANGER_RIM }, 255);
        surf.draw_segment(dx - 3.0, dy - 3.0, dx + 3.0, dy + 3.0, 1.5, COL_WHITE, 255);
        surf.draw_segment(dx + 3.0, dy - 3.0, dx - 3.0, dy + 3.0, 1.5, COL_WHITE, 255);
    }
}

// ---- Actions & Input Handling ----

fn save_and_notify(u: &mut UiState) {
    let _ = u.doc.save_slot(&u.data_dir, &u.pkg, u.profile_slot);
}

fn apply_genre_preset_ui(u: &mut UiState, kind: PresetKind) {
    let landscape = (u.bounds.r - u.bounds.l) >= (u.bounds.b - u.bounds.t);
    u.preset_kind = kind;
    u.doc.apply_genre_preset(kind, landscape);
    u.pending = Pending::None;
    u.selected = None;
    u.tool = Tool::TapSwipe;
    save_and_notify(u);
    let hint = match kind {
        PresetKind::ActionRpg => "Action RPG preset applied (WASD + Combat + Scroll Zoom). Click Preset again for FPS.",
        PresetKind::FpsAim => "FPS / Aim preset applied (` or Mid-Click locks mouse, LMB fire, RMB scope). Click Preset for MOBA.",
        PresetKind::MobaSkill => "MOBA Smart-Cast preset applied (Q/E/R aim toward cursor + Scroll Zoom). Click Preset for RPG.",
    };
    u.status_override = Some(hint.into());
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
            let next = if u.doc.entries.is_empty() { PresetKind::ActionRpg } else { u.preset_kind.next() };
            apply_genre_preset_ui(u, next);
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
                u.status_override = Some("All controls cleared for this profile.".into());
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
        9 => {
            u.tool = Tool::Aim;
            u.selected = None;
            u.pending = Pending::None;
        }
        10 => {
            u.tool = Tool::Skill;
            u.selected = None;
            u.pending = Pending::None;
        }
        11 => {
            u.tool = Tool::Zoom;
            u.selected = None;
            u.pending = Pending::None;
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
    // Ctrl+Shift+1..3 switches profile slots inside editor too
    if matches!(vk, 0x31..=0x33) && ctrl && shift {
        let slot = vk - 0x31;
        let _ = u.doc.save_slot(&u.data_dir, &u.pkg, u.profile_slot);
        u.profile_slot = slot;
        u.doc = KeymapDoc::load_slot(&u.data_dir, &u.pkg, slot);
        let _ = u.doc.save_slot(&u.data_dir, &u.pkg, slot);
        u.selected = None;
        u.pending = Pending::None;
        u.status_override = Some(format!("Switched to Profile {} ({}).", slot + 1, PROFILE_NAMES[slot]));
        redraw();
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
    // Enter or Space activates focused toolbar button when not awaiting a key binding (R-32)
    if matches!(vk, 13 | 0x20) && matches!(u.pending, Pending::None | Pending::ConfirmClear) {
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
        Pending::AwaitKeyForSkill(nx, ny, r) => {
            u.doc.upsert(EntryKind::Skill { key: k, x: nx, y: ny, r, cx: 0.5, cy: 0.5 });
            u.pending = Pending::None;
            u.tool = Tool::TapSwipe;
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
            // If an existing Tap/Swipe/Key/Aim/Skill is selected, pressing a key rebinds it in place!
            if let Some(i) = u.selected {
                if let Some(old) = u.doc.entries.get(i).cloned() {
                    let updated = match old {
                        EntryKind::Tap { x, y, .. } => Some(EntryKind::Tap { key: k, x, y }),
                        EntryKind::Swipe { x0, y0, x1, y1, .. } => Some(EntryKind::Swipe { key: k, x0, y0, x1, y1 }),
                        EntryKind::Key { to, .. } if k != to => Some(EntryKind::Key { from: k, to }),
                        EntryKind::Aim { x, y, sens, .. } => Some(EntryKind::Aim { key: k, x, y, sens }),
                        EntryKind::Skill { x, y, r, cx, cy, .. } => Some(EntryKind::Skill { key: k, x, y, r, cx, cy }),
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
            // Otherwise start key-first placement flow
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
            // WM_SETCURSOR: pointer hand over enabled controls, profiles, handles, and draggable badges (R-39)
            let enabled_btn = u.hover_btn.map_or(false, |id| !btn_disabled(u, id));
            let hand = enabled_btn
                || u.hover_profile.is_some()
                || u.hover_entry.is_some()
                || u.hover_delete
                || u.hover_resize
                || u.hover_empty_preset.is_some()
                || u.hover_cancel;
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
                DragMode::ResizeEntry { idx } => {
                    if let Some(e) = u.doc.entries.get_mut(idx) {
                        match e {
                            EntryKind::Stick { x, y, r, .. } => {
                                let dist = (mx as f32 - *x * wf).hypot(my as f32 - *y * hf);
                                *r = (dist / wf.min(hf)).clamp(0.06, 0.35);
                            }
                            EntryKind::Skill { x, y, r, .. } => {
                                let dist = (mx as f32 - *x * wf).hypot(my as f32 - *y * hf);
                                *r = (dist / wf.min(hf)).clamp(0.06, 0.32);
                            }
                            EntryKind::Zoom { x, y, r, .. } => {
                                let dist = (mx as f32 - *x * wf).hypot(my as f32 - *y * hf);
                                *r = (dist / wf.min(hf)).clamp(0.08, 0.35);
                            }
                            EntryKind::Aim { x, y, sens, .. } => {
                                let dist = (mx as f32 - *x * wf).hypot(my as f32 - *y * hf);
                                *sens = ((dist / 36.0) * 1.0).clamp(0.2, 3.0);
                            }
                            _ => {}
                        }
                        redraw();
                    }
                }
                DragMode::MoveEntry { idx, swipe_end } => {
                    let nx = (mx as f32 / wf).clamp(0.0, 1.0);
                    let ny = (my as f32 / hf).clamp(0.0, 1.0);
                    if let Some(e) = u.doc.entries.get_mut(idx) {
                        match e {
                            EntryKind::Tap { x, y, .. }
                            | EntryKind::Stick { x, y, .. }
                            | EntryKind::Aim { x, y, .. }
                            | EntryKind::Skill { x, y, .. }
                            | EntryKind::Zoom { x, y, .. } => {
                                *x = nx; *y = ny;
                            }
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
                    let hp = u.profile_rects.iter().position(|r| in_rect(*r, mx, my));
                    let hc = in_rect(u.cancel_rect, mx, my);
                    let hpre = u.empty_preset_rects.iter().position(|r| in_rect(*r, mx, my));
                    let mut hdel = false;
                    let mut hres = false;
                    if !in_rect(u.bar_rect, mx, my) {
                        if let Some(si) = u.selected {
                            if let Some(se) = u.doc.entries.get(si) {
                                let (dx, dy) = delete_handle_center(se, wf, hf, &u.doc.entries, si);
                                if (mx as f32 - dx).hypot(my as f32 - dy) <= 11.0 {
                                    hdel = true;
                                } else if let Some((rx, ry)) = entry_resize_center(se, wf, hf) {
                                    if (mx as f32 - rx).hypot(my as f32 - ry) <= 11.0 {
                                        hres = true;
                                    }
                                }
                            }
                        }
                    }
                    let he = if in_rect(u.bar_rect, mx, my) || hpre.is_some() || hdel || hres {
                        None
                    } else {
                        hit_entry(&u.doc.entries, wf, hf, mx as f32, my as f32).map(|(i, _)| i)
                    };
                    if hb != u.hover_btn || hp != u.hover_profile || he != u.hover_entry || hdel != u.hover_delete || hres != u.hover_resize || hpre != u.hover_empty_preset || hc != u.hover_cancel {
                        u.hover_btn = hb;
                        u.hover_profile = hp;
                        u.hover_entry = he;
                        u.hover_delete = hdel;
                        u.hover_resize = hres;
                        u.hover_empty_preset = hpre;
                        u.hover_cancel = hc;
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
            if in_rect(u.cancel_rect, mx, my) && !matches!(u.pending, Pending::None) {
                u.pending = Pending::None;
                u.tool = Tool::TapSwipe;
                u.hover_cancel = false;
                redraw();
                ReleaseCapture();
                return 0;
            }
            // Profile switcher pills (P1 / P2 / P3)
            if let Some(slot) = u.profile_rects.iter().position(|r| in_rect(*r, mx, my)) {
                if slot != u.profile_slot {
                    let _ = u.doc.save_slot(&u.data_dir, &u.pkg, u.profile_slot);
                    u.profile_slot = slot;
                    u.doc = KeymapDoc::load_slot(&u.data_dir, &u.pkg, slot);
                    let _ = u.doc.save_slot(&u.data_dir, &u.pkg, slot);
                    u.selected = None;
                    u.pending = Pending::None;
                    u.status_override = Some(format!("Profile {} ({}) loaded.", slot + 1, PROFILE_NAMES[slot]));
                    redraw();
                }
                ReleaseCapture();
                return 0;
            }
            if let Some(btn) = u.btns.iter().find(|btn| in_rect(btn.rect, mx, my)) {
                let id = btn.id;
                if !btn_disabled(u, id) {
                    u.focus_btn = Some(id);
                    activate_button(u, id);
                }
                ReleaseCapture();
                return 0;
            }
            if in_rect(u.bar_rect, mx, my) {
                ReleaseCapture();
                return 0;
            }
            // Empty-state one-click Genre Preset buttons (Action RPG / FPS Aim / MOBA)
            if let Some(idx) = u.empty_preset_rects.iter().position(|r| in_rect(*r, mx, my)) {
                let kind = match idx {
                    0 => PresetKind::ActionRpg,
                    1 => PresetKind::FpsAim,
                    _ => PresetKind::MobaSkill,
                };
                u.hover_empty_preset = None;
                apply_genre_preset_ui(u, kind);
                redraw();
                ReleaseCapture();
                return 0;
            }
            u.focus_btn = None;
            // Selected entry's quick-delete `x` handle or resize/sensitivity handle
            if matches!(u.pending, Pending::None) {
                if let Some(si) = u.selected {
                    if let Some(se) = u.doc.entries.get(si) {
                        let (dx, dy) = delete_handle_center(se, wf, hf, &u.doc.entries, si);
                        if (mx as f32 - dx).hypot(my as f32 - dy) <= 11.0 {
                            u.doc.entries.remove(si);
                            u.selected = None;
                            u.hover_delete = false;
                            save_and_notify(u);
                            redraw();
                            ReleaseCapture();
                            return 0;
                        }
                        if let Some((rx, ry)) = entry_resize_center(se, wf, hf) {
                            if (mx as f32 - rx).hypot(my as f32 - ry) <= 11.0 {
                                u.drag = DragMode::ResizeEntry { idx: si };
                                redraw();
                                return 0;
                            }
                        }
                    }
                }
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
                DragMode::MoveEntry { .. } | DragMode::ResizeEntry { .. } => {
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
                        _ => match u.tool {
                            Tool::Aim => {
                                u.doc.upsert(EntryKind::Aim { key: 68, x: nx0, y: ny0, sens: 1.0 });
                                u.tool = Tool::TapSwipe;
                                u.selected = Some(u.doc.entries.len() - 1);
                                save_and_notify(u);
                                u.status_override = Some("Shooting Mode placed. Press ` or Middle Click in game to lock mouse.".into());
                            }
                            Tool::Skill => {
                                let r = if dist < 12.0 { 0.12 } else { (dist / wf.min(hf)).clamp(0.06, 0.30) };
                                u.pending = Pending::AwaitKeyForSkill(nx0, ny0, r);
                            }
                            Tool::Zoom => {
                                let r = if dist < 12.0 { 0.18 } else { (dist / wf.min(hf)).clamp(0.08, 0.35) };
                                u.doc.upsert(EntryKind::Zoom { x: nx0, y: ny0, r, step: 0.09 });
                                u.tool = Tool::TapSwipe;
                                u.selected = Some(u.doc.entries.len() - 1);
                                save_and_notify(u);
                                u.status_override = Some("Scroll Wheel Pinch Zoom placed. Scroll up/down in game to zoom.".into());
                            }
                            _ => {
                                u.pending = if dist < 12.0 {
                                    Pending::AwaitKeyForTap(nx0, ny0)
                                } else {
                                    Pending::AwaitKeyForSwipe(nx0, ny0, nx1, ny1)
                                };
                            }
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
        doc.upsert(EntryKind::Aim { key: 68, x: 0.62, y: 0.45, sens: 1.25 });
        doc.upsert(EntryKind::Skill { key: 33, x: 0.80, y: 0.66, r: 0.12, cx: 0.5, cy: 0.5 });
        doc.upsert(EntryKind::Zoom { x: 0.5, y: 0.45, r: 0.18, step: 0.09 });
        assert_eq!(doc.entries.len(), 7);

        // Replacing a conflicting key (Space = 62) and singleton Aim/Zoom must remove old entries cleanly
        doc.upsert(EntryKind::Tap { key: 62, x: 0.8, y: 0.9 });
        doc.upsert(EntryKind::Aim { key: 57, x: 0.65, y: 0.50, sens: 0.9 });
        doc.upsert(EntryKind::Zoom { x: 0.5, y: 0.5, r: 0.2, step: 0.1 });
        assert_eq!(doc.entries.len(), 7);

        // Off toggle serializes with `off` line and parses back identically
        doc.enabled = false;
        let text = doc.format();
        assert!(text.starts_with("off\n"));
        let parsed = KeymapDoc::parse(&text);
        assert!(!parsed.enabled);
        assert_eq!(parsed.entries.len(), 7);
        assert_eq!(parsed.entries, doc.entries);

        // Verify disk save/load & Multi-Profile slots round-trip in isolated temp dir
        let tmp = std::env::temp_dir().join(format!("td_keymap_ui_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let dir = tmp.to_string_lossy();
        doc.save_slot(&dir, "com.example.game", 0).unwrap();
        let mut p2 = KeymapDoc::new();
        p2.apply_genre_preset(PresetKind::FpsAim, true);
        p2.save_slot(&dir, "com.example.game", 1).unwrap();
        assert_eq!(KeymapDoc::load_active_slot(&dir, "com.example.game"), 1);
        let loaded_p1 = KeymapDoc::load_slot(&dir, "com.example.game", 0);
        let loaded_p2 = KeymapDoc::load_slot(&dir, "com.example.game", 1);
        assert_eq!(loaded_p1.entries, doc.entries);
        assert!(loaded_p2.entries.iter().any(|e| matches!(e, EntryKind::Aim { .. })));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn keymap_preset_hit_testing_and_surface_render() {
        let mut doc = KeymapDoc::new();
        doc.apply_genre_preset(PresetKind::FpsAim, true);
        assert!(doc.enabled);
        assert!(doc.entries.iter().any(|e| matches!(e, EntryKind::Aim { .. })));
        assert!(doc.entries.iter().any(|e| matches!(e, EntryKind::Zoom { .. })));
        // Hit-testing stick center at (0.16 * 1280, 0.72 * 720) must find entry 0
        let hit = hit_entry(&doc.entries, 1280.0, 720.0, 0.16 * 1280.0, 0.72 * 720.0);
        assert_eq!(hit, Some((0, false)));

        // Smoke-test premultiplied ARGB surface renderer (editor + live HUD feedback + Aim Lock pill)
        let mut u = UiState {
            reg: false, hwnd: 0, owner: 0, open: true, hud: true, bar_bottom: false,
            pkg: "com.example.game".into(), data_dir: String::new(),
            profile_slot: 0, preset_kind: PresetKind::FpsAim, doc,
            tool: Tool::TapSwipe, pending: Pending::None, selected: Some(0),
            hover_btn: Some(1), focus_btn: Some(0), hover_entry: Some(1),
            hover_delete: false, hover_resize: false, hover_empty_preset: None, hover_profile: None, hover_cancel: false,
            drag: DragMode::None,
            btns: Vec::new(), profile_rects: [Rect::default(); PROFILE_COUNT],
            empty_preset_rects: [Rect::default(); 3],
            bar_rect: Rect::default(), well_rect: Rect::default(), cancel_rect: Rect::default(),
            bounds: Rect { l: 0, t: 0, r: 960, b: 540 },
            surf: Surface::empty(), status_override: None,
            live_keys: vec![51, tinydroid_core::keymap::LMB], aim_locked: true,
        };
        unsafe {
            assert!(u.surf.ensure(960, 540));
            render_into(&mut u, 960, 540);
            assert_eq!(u.btns.len(), TB_COUNT);
            let px = std::slice::from_raw_parts(u.surf.px, 960 * 540);
            assert!(px.iter().any(|&p| (p >> 24) == 255), "expected opaque toolbar pixels");
            let (dx, dy) = delete_handle_center(&u.doc.entries[0], 960.0, 540.0, &u.doc.entries, 0);
            let (rx, ry) = entry_resize_center(&u.doc.entries[0], 960.0, 540.0).unwrap();
            assert!(dx > 0.0 && dy > 0.0 && rx > 0.0 && ry > 0.0);

            // Switch to gameplay HUD mode with Aim Lock + live pressed keys
            u.open = false;
            render_into(&mut u, 960, 540);
            let hud_px = std::slice::from_raw_parts(u.surf.px, 960 * 540);
            assert!(hud_px.iter().any(|&p| (p >> 24) > 200), "expected live HUD + AIM LOCKED pill pixels");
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

        // 2. Exercise every toolbar button, 3-preset empty card, Aim/Skill/Zoom tools, keyboard flow, and portrait/landscape layout
        let mut u = UiState {
            reg: false, hwnd: 0, owner: 0, open: true, hud: false, bar_bottom: false,
            pkg: "com.test.rpg".into(), data_dir: data.clone(),
            profile_slot: 0, preset_kind: PresetKind::ActionRpg, doc: KeymapDoc::new(),
            tool: Tool::TapSwipe, pending: Pending::None, selected: None,
            hover_btn: None, focus_btn: None, hover_entry: None,
            hover_delete: false, hover_resize: false, hover_empty_preset: None, hover_profile: None, hover_cancel: false,
            drag: DragMode::None,
            btns: Vec::new(), profile_rects: [Rect::default(); PROFILE_COUNT],
            empty_preset_rects: [Rect::default(); 3],
            bar_rect: Rect::default(), well_rect: Rect::default(), cancel_rect: Rect::default(),
            bounds: Rect { l: 0, t: 0, r: 380, b: 700 },
            surf: Surface::empty(), status_override: None,
            live_keys: Vec::new(), aim_locked: false,
        };
        unsafe {
            assert!(u.surf.ensure(380, 700));
            render_into(&mut u, 380, 700);
        }
        assert_eq!(u.btns.len(), TB_COUNT);
        for (i, b) in u.btns.iter().enumerate() {
            assert!(b.rect.l >= u.bar_rect.l && b.rect.r <= u.bar_rect.r, "toolbar button {i} overflowed container");
            assert!(b.rect.t >= u.bar_rect.t && b.rect.b <= u.bar_rect.b, "toolbar button {i} overflowed vertically");
            for (j, o) in u.btns.iter().enumerate() {
                if i != j {
                    let overlap = b.rect.l < o.rect.r && b.rect.r > o.rect.l && b.rect.t < o.rect.b && b.rect.b > o.rect.t;
                    assert!(!overlap, "toolbar buttons {i} and {j} overlapped");
                }
            }
        }
        // Empty state card must render all 3 genre preset buttons cleanly, and Clear must be disabled
        for (idx, r) in u.empty_preset_rects.iter().enumerate() {
            assert!(r.r > r.l && r.b > r.t, "empty preset button {idx} missing");
        }
        assert!(btn_disabled(&u, 6));
        assert!(status_line(&u).contains("No controls yet"));

        // Tab keyboard navigation cycles buttons; Space activates button 3 (Preset -> Action RPG, then FPS, then MOBA)
        for step in 0..4 {
            handle_key(&mut u, 9, 0); // Tab
            assert_eq!(u.focus_btn, Some(step));
        }
        handle_key(&mut u, 0x20, 0); // Space -> Action RPG preset
        assert_eq!(u.preset_kind, PresetKind::ActionRpg);
        assert!(!u.doc.entries.is_empty(), "Preset button must populate controls");
        assert!(!btn_disabled(&u, 6));
        activate_button(&mut u, 3); // Cycles to FPS / Aim preset
        assert_eq!(u.preset_kind, PresetKind::FpsAim);
        assert!(u.doc.entries.iter().any(|e| matches!(e, EntryKind::Aim { .. })));
        activate_button(&mut u, 3); // Cycles to MOBA Smart-Cast preset
        assert_eq!(u.preset_kind, PresetKind::MobaSkill);
        assert!(u.doc.entries.iter().any(|e| matches!(e, EntryKind::Skill { .. })));

        // Aim / Skill / Zoom tool buttons (9, 10, 11)
        activate_button(&mut u, 9);
        assert_eq!(u.tool, Tool::Aim);
        activate_button(&mut u, 10);
        assert_eq!(u.tool, Tool::Skill);
        activate_button(&mut u, 11);
        assert_eq!(u.tool, Tool::Zoom);

        // Toggle Active -> Paused -> Active (btn 4)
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
        layout_toolbar(&mut u, 380, 700);
        assert!(u.bar_rect.t > top_y);

        // Stick mode (btn 1) + Cancel rect appears + Esc cancels cleanly
        activate_button(&mut u, 1);
        assert!(matches!(u.pending, Pending::Stick { .. }));
        layout_toolbar(&mut u, 380, 700);
        assert!(u.cancel_rect.r > u.cancel_rect.l);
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

        unsafe { u.surf.free_all(); }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
