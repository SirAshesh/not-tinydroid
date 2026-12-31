//! Screen resolution presets, persistence (`<TINYDROID_DATA>/screen`), and native Tinydroid-themed
//! custom resolution dialog for Windows.
use super::api::*;
use std::path::PathBuf;
use tinydroid_core::tr;

/// Preset resolution entry: `(width, height, dpi, label)`.
/// `(0, 0, 0)` represents `Auto (fits monitor)`.
pub const PRESETS: [(i32, i32, i32, &str); 10] = [
    (0, 0, 0, "Auto (fits monitor)"),
    (540, 960, 240, "540 x 960 (qHD Portrait, 240 DPI)"),
    (720, 1280, 320, "720 x 1280 (HD Portrait, 320 DPI)"),
    (900, 1600, 400, "900 x 1600 (HD+ Portrait, 400 DPI)"),
    (1080, 1920, 480, "1080 x 1920 (Full HD Portrait, 480 DPI)"),
    (1440, 2560, 560, "1440 x 2560 (QHD Portrait, 560 DPI)"),
    (1280, 720, 240, "1280 x 720 (HD Landscape, 240 DPI)"),
    (1600, 900, 280, "1600 x 900 (HD+ Landscape, 280 DPI)"),
    (1920, 1080, 320, "1920 x 1080 (Full HD Landscape, 320 DPI)"),
    (2560, 1440, 440, "2560 x 1440 (QHD Landscape, 440 DPI)"),
];

pub const MIN_DIM: i32 = 320;
pub const MAX_DIM: i32 = 3840;
pub const MIN_DPI: i32 = 120;
pub const MAX_DPI: i32 = 640;

/// Compute a sensible Android DPI from pixel dimensions when the user omits DPI.
pub fn auto_dpi(w: i32, h: i32) -> i32 {
    let short = w.min(h).max(MIN_DIM);
    ((short * 160 / 360 + 10) / 20 * 20).clamp(MIN_DPI, MAX_DPI)
}

/// Validate and normalize `(w, h, dpi_opt)`.
pub fn validate(w: i32, h: i32, dpi: Option<i32>) -> Result<(i32, i32, i32), String> {
    if !(MIN_DIM..=MAX_DIM).contains(&w) || !(MIN_DIM..=MAX_DIM).contains(&h) {
        return Err(format!("Width and height must be between {MIN_DIM} and {MAX_DIM} px."));
    }
    let d = match dpi {
        Some(v) if !(MIN_DPI..=MAX_DPI).contains(&v) => {
            return Err(format!("DPI must be between {MIN_DPI} and {MAX_DPI} (or leave blank for auto)."));
        }
        Some(v) => v,
        None => auto_dpi(w, h),
    };
    Ok((w, h, d))
}

fn file_path(data_dir: &str) -> Option<PathBuf> {
    if data_dir.is_empty() { return None; }
    Some(PathBuf::from(data_dir).join("screen"))
}

/// Parse `"WxH DPI"` (or `"WxH"`). Empty / `"auto"` returns `None`.
pub fn parse_saved(text: &str) -> Option<(i32, i32, i32)> {
    let s = text.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("auto") {
        return None;
    }
    let mut parts = s.split_ascii_whitespace();
    let (ws, hs) = parts.next()?.split_once(['x', 'X'])?;
    let w: i32 = ws.parse().ok()?;
    let h: i32 = hs.parse().ok()?;
    let dpi = parts.next().and_then(|d| d.parse::<i32>().ok());
    validate(w, h, dpi).ok()
}

/// Read persisted screen resolution from `<data_dir>/screen`. `None` means `Auto`.
pub fn load_saved(data_dir: &str) -> Option<(i32, i32, i32)> {
    let p = file_path(data_dir)?;
    let s = std::fs::read_to_string(p).ok()?;
    parse_saved(&s)
}

/// Persist chosen screen resolution (`None` resets to `Auto`).
pub fn save(data_dir: &str, spec: Option<(i32, i32, i32)>) -> std::io::Result<()> {
    let Some(p) = file_path(data_dir) else { return Ok(()) };
    match spec {
        None => {
            let _ = std::fs::remove_file(&p);
            Ok(())
        }
        Some((w, h, dpi)) => {
            let (w, h, dpi) = validate(w, h, Some(dpi))
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
            std::fs::write(&p, format!("{w}x{h} {dpi}\n"))
        }
    }
}

// ---- Native Tinydroid-themed modal Custom Resolution dialog ----
// Built-in Tinydroid BGR colors (all WCAG AA verified):
const DARK: u32 = 0x1c0f0a;    // #0a0f1c
const LIT: u32 = 0x432418;     // #182443
const LIGHT: u32 = 0xffe7db;   // #dbe7ff
const MUTED: u32 = 0xc7a792;   // #92a7c7
const ACCENT: u32 = 0xc3571f;  // #1f57c3
const BORDER: u32 = 0xd6855c;  // #5c85d6
const FOCUS: u32 = 0xffb07f;   // #7fb0ff
const WHITE: u32 = 0xffffff;

const ID_W: isize = 101;
const ID_H: isize = 102;
const ID_DPI: isize = 103;
const ID_ERR: isize = 104;
const ID_SWAP: isize = 105;
const ID_CANCEL: isize = 2; // IDCANCEL
const ID_OK: isize = 1;     // IDOK

#[repr(C)]
struct DrawItem {
    ctl_type: u32,
    ctl_id: u32,
    item_id: u32,
    action: u32,
    state: u32,
    hwnd: H,
    dc: H,
    rc: Rect,
    data: usize,
}

struct Dlg {
    hwnd: H,
    ed_w: H,
    ed_h: H,
    ed_dpi: H,
    lbl_err: H,
    font: H,
    font_bold: H,
    br_dark: H,
    br_lit: H,
    br_accent: H,
    br_border: H,
    br_focus: H,
    done: bool,
    result: Option<(i32, i32, i32)>,
}

static mut DLG: Option<Dlg> = None;

#[allow(static_mut_refs)]
fn dlg() -> Option<&'static mut Dlg> { unsafe { DLG.as_mut() } }

unsafe fn read_edit(h: H) -> String {
    let mut b = [0u16; 64];
    let n = GetWindowTextW(h, b.as_mut_ptr(), b.len() as i32).max(0) as usize;
    String::from_utf16_lossy(&b[..n]).trim().to_string()
}

unsafe fn try_apply(d: &mut Dlg) {
    let ws = read_edit(d.ed_w);
    let hs = read_edit(d.ed_h);
    let ds = read_edit(d.ed_dpi);
    let w = ws.parse::<i32>();
    let h = hs.parse::<i32>();
    let dpi = if ds.is_empty() { Ok(None) } else { ds.parse::<i32>().map(Some) };
    match (w, h, dpi) {
        (Ok(w), Ok(h), Ok(dpi)) => match validate(w, h, dpi) {
            Ok(v) => {
                d.result = Some(v);
                d.done = true;
            }
            Err(e) => {
                SetWindowTextW(d.lbl_err, wide(&e).as_ptr());
                InvalidateRect(d.hwnd, std::ptr::null(), 1);
            }
        },
        _ => {
            SetWindowTextW(d.lbl_err, wide("Please enter valid whole numbers (e.g. 1080 x 1920, DPI 480).").as_ptr());
            InvalidateRect(d.hwnd, std::ptr::null(), 1);
        }
    }
}

unsafe extern "system" fn dlg_proc(w: H, m: u32, a: usize, b: isize) -> isize {
    let Some(d) = dlg() else { return DefWindowProcW(w, m, a, b) };
    match m {
        0x133 => {
            // WM_CTLCOLOREDIT
            SetTextColor(a as H, LIGHT);
            SetBkColor(a as H, LIT);
            return d.br_lit;
        }
        0x138 => {
            // WM_CTLCOLORSTATIC
            let is_err = b == d.lbl_err;
            SetTextColor(a as H, if is_err { FOCUS } else { MUTED });
            SetBkColor(a as H, DARK);
            return d.br_dark;
        }
        0x2b => {
            // WM_DRAWITEM: custom-drawn Tinydroid buttons (Swap, Cancel, Apply)
            let di = &*(b as *const DrawItem);
            let is_ok = di.ctl_id == ID_OK as u32;
            let focused = (di.state & 0x10) != 0; // ODS_FOCUS
            let pressed = (di.state & 0x01) != 0; // ODS_SELECTED
            let bg = if is_ok { d.br_accent } else if pressed { d.br_accent } else { d.br_lit };
            FillRect(di.dc, &di.rc, bg);
            FrameRect(di.dc, &di.rc, if focused { d.br_focus } else { d.br_border });
            let text = read_edit(di.hwnd);
            let old = SelectObject(di.dc, if is_ok { d.font_bold } else { d.font });
            SetBkMode(di.dc, 1);
            SetTextColor(di.dc, if is_ok { WHITE } else { LIGHT });
            let mut rc = di.rc;
            DrawTextW(di.dc, wide(&text).as_ptr(), -1, &mut rc, 0x25); // DT_CENTER | DT_VCENTER | DT_SINGLELINE
            SelectObject(di.dc, old);
            return 1;
        }
        0x111 => {
            // WM_COMMAND
            let id = (a & 0xffff) as isize;
            match id {
                ID_OK => try_apply(d),
                ID_CANCEL => d.done = true,
                ID_SWAP => {
                    let ws = read_edit(d.ed_w);
                    let hs = read_edit(d.ed_h);
                    SetWindowTextW(d.ed_w, wide(&hs).as_ptr());
                    SetWindowTextW(d.ed_h, wide(&ws).as_ptr());
                }
                _ => {}
            }
            return 0;
        }
        0x10 => {
            d.done = true;
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(w, m, a, b)
}

/// Show a modal Tinydroid-themed custom resolution dialog centered over `owner`.
/// Returns `Some((width, height, dpi))` if user clicked Apply, or `None` if cancelled.
pub fn prompt_custom(owner: H, cur_w: i32, cur_h: i32, cur_dpi: i32) -> Option<(i32, i32, i32)> {
    unsafe {
        let inst = GetModuleHandleW(std::ptr::null());
        let cls = wide("TinydroidResolutionDlg");
        let br_dark = CreateSolidBrush(DARK);
        let br_lit = CreateSolidBrush(LIT);
        let br_accent = CreateSolidBrush(ACCENT);
        let br_border = CreateSolidBrush(BORDER);
        let br_focus = CreateSolidBrush(FOCUS);
        RegisterClassExW(&WndClass {
            size: std::mem::size_of::<WndClass>() as u32,
            style: 0,
            f: dlg_proc,
            cx: 0,
            wx: 0,
            inst,
            icon: 0,
            cursor: LoadCursorW(0, 32512),
            back: br_dark,
            menu: 0,
            name: cls.as_ptr(),
            small: 0,
        });

        let (cw, ch) = (360, 232);
        let style: u32 = 0x80c8_0000; // WS_POPUP | WS_CAPTION | WS_SYSMENU
        let mut wr = Rect { l: 0, t: 0, r: cw, b: ch };
        AdjustWindowRectEx(&mut wr, style, 0, 0x10000);
        let (fw, fh) = (wr.r - wr.l, wr.b - wr.t);
        let mut or = Rect::default();
        if owner != 0 { GetWindowRect(owner, &mut or); }
        let x = if owner != 0 { (or.l + or.r - fw) / 2 } else { 200 };
        let y = if owner != 0 { (or.t + or.b - fh) / 2 } else { 200 };

        let hwnd = CreateWindowExW(
            0x0001_0000, // WS_EX_CONTROLPARENT (enables Tab navigation)
            cls.as_ptr(),
            wide(tr!("Custom screen resolution")).as_ptr(),
            style,
            x, y, fw, fh,
            owner,
            0,
            inst,
            0,
        );
        if hwnd == 0 {
            for o in [br_dark, br_lit, br_accent, br_border, br_focus] { DeleteObject(o); }
            return None;
        }
        // Match Tinydroid's dark Windows 10/11 titlebar
        let f_dwm = far("dwmapi.dll", c"DwmSetWindowAttribute");
        if f_dwm != 0 {
            let f_dwm: unsafe extern "system" fn(H, u32, *const i32, u32) -> i32 = std::mem::transmute(f_dwm);
            f_dwm(hwnd, 20, &1, 4);
        }

        let font = CreateFontW(-14, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, wide("Segoe UI").as_ptr());
        let font_bold = CreateFontW(-14, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, wide("Segoe UI").as_ptr());
        let set_font = |h: H, f: H| {
            let mut r = 0usize;
            SendMessageTimeoutW(h, 0x30, f as usize, 1, 0, 100, &mut r); // WM_SETFONT
        };

        let mk_label = |txt: &str, x: i32, y: i32, w: i32, h: i32, id: isize| -> H {
            let ctl = CreateWindowExW(0, wide("STATIC").as_ptr(), wide(txt).as_ptr(), 0x5000_0000, x, y, w, h, hwnd, id, inst, 0);
            set_font(ctl, font);
            ctl
        };
        let mk_edit = |val: &str, x: i32, y: i32, w: i32, h: i32, id: isize| -> H {
            // WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_BORDER | ES_NUMBER | ES_AUTOHSCROLL
            let ctl = CreateWindowExW(0, wide("EDIT").as_ptr(), wide(val).as_ptr(), 0x5081_2080, x, y, w, h, hwnd, id, inst, 0);
            set_font(ctl, font);
            ctl
        };
        let mk_btn = |txt: &str, x: i32, y: i32, w: i32, h: i32, id: isize| -> H {
            // WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW
            let ctl = CreateWindowExW(0, wide("BUTTON").as_ptr(), wide(txt).as_ptr(), 0x5001_000b, x, y, w, h, hwnd, id, inst, 0);
            set_font(ctl, font);
            ctl
        };

        mk_label(tr!("Width (px)"), 20, 18, 120, 20, 0);
        let ed_w = mk_edit(&cur_w.to_string(), 20, 40, 118, 28, ID_W);

        mk_label(tr!("Height (px)"), 152, 18, 120, 20, 0);
        let ed_h = mk_edit(&cur_h.to_string(), 152, 40, 118, 28, ID_H);

        mk_btn(tr!("Swap"), 282, 40, 58, 28, ID_SWAP);

        mk_label(tr!("DPI (optional)"), 20, 82, 220, 20, 0);
        let ed_dpi = mk_edit(&cur_dpi.to_string(), 20, 104, 118, 28, ID_DPI);

        let lbl_err = mk_label("", 20, 142, 320, 32, ID_ERR);

        mk_btn(tr!("Cancel"), 166, 184, 82, 32, ID_CANCEL);
        mk_btn(tr!("Apply"), 258, 184, 82, 32, ID_OK);

        DLG = Some(Dlg {
            hwnd, ed_w, ed_h, ed_dpi, lbl_err, font, font_bold,
            br_dark, br_lit, br_accent, br_border, br_focus,
            done: false, result: None,
        });

        if owner != 0 { EnableWindow(owner, 0); }
        ShowWindow(hwnd, 5);
        SetFocus(ed_w);

        let mut msg = Msg::default();
        while !dlg().map_or(true, |d| d.done) {
            if GetMessageW(&mut msg, 0, 0, 0) <= 0 { break; }
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let res = dlg().and_then(|d| d.result);
        if owner != 0 {
            EnableWindow(owner, 1);
            SetForegroundWindow(owner);
        }
        DestroyWindow(hwnd);
        if let Some(d) = (*std::ptr::addr_of_mut!(DLG)).take() {
            for o in [d.font, d.font_bold, d.br_dark, d.br_lit, d.br_accent, d.br_border, d.br_focus] {
                DeleteObject(o);
            }
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_resolution_validation_and_persistence() {
        assert_eq!(validate(720, 1280, None).unwrap(), (720, 1280, 320));
        assert_eq!(validate(1920, 1080, Some(320)).unwrap(), (1920, 1080, 320));
        assert!(validate(200, 1080, None).is_err());
        assert!(validate(1080, 5000, None).is_err());
        assert!(validate(1080, 1920, Some(50)).is_err());

        let tmp = std::env::temp_dir().join(format!("td_screen_res_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let dir = tmp.to_string_lossy().to_string();

        assert_eq!(load_saved(&dir), None);
        save(&dir, Some((1080, 1920, 480))).unwrap();
        assert_eq!(load_saved(&dir), Some((1080, 1920, 480)));
        save(&dir, Some((1920, 1080, 320))).unwrap();
        assert_eq!(load_saved(&dir), Some((1920, 1080, 320)));
        save(&dir, None).unwrap();
        assert_eq!(load_saved(&dir), None);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
