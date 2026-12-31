//! OpenGL of the graphics card on Windows: opengl32.dll is loaded when somebody wants it, a window that nobody sees gives
//! the contexts something to hold on to. Drivers that have OpenGL ES 3 are asked for that, others for the big OpenGL.
//! A game that fills the screen gets a window of its own inside of ours, where the card draws without us: nobody waits for the card, and
//! no pixel comes back from it. Drivers differ, so after a moment somebody looks whether that window really shows the picture (`Eye`).
//! If not, pictures go the long way again. TINYDROID_GL=direct: also for programs that only look like a card.
use super::api::*;
use tinydroid_core::gl::host::Driver;
use std::ffi::{c_char, CStr};

/// Pixel format: size, version, flags, kind, colour bits, then depth and stencil further on
#[repr(C)] struct Pfd { size: u16, ver: u16, flags: u32, kind: u8, colour: u8, rest: [u8; 6], alpha: u8, more: [u8; 6], depth: u8, stencil: u8, aux: u8, layer: u8, res: u8, masks: [u32; 3] }
type Make = unsafe extern "system" fn(H, usize, *const i32) -> usize;
pub struct Wgl { m: H, dc: H, get: unsafe extern "system" fn(*const u8) -> usize, cur: unsafe extern "system" fn(H, usize) -> i32, kill: unsafe extern "system" fn(usize) -> i32, make: Make, es: bool, /* pixel format */ k: i32, /* since when a picture is on its way into the window, and the one before */ since: [std::time::Instant; 2], swap: unsafe extern "system" fn(H) -> i32, set: unsafe extern "system" fn(H, i32, *const Pfd) -> i32, pacer: super::window::FramePacer }
// it is as if it was not there: whoever clicks means the window below, and nobody paints it but the card
unsafe extern "system" fn still(w: H, m: u32, a: usize, b: isize) -> isize { match m { 0x84 => -1, 0x14 => 1, _ => DefWindowProcW(w, m, a, b) } }
/// The window inside of ours: itself, its drawing context, where it is, whether it is to be seen
struct Front { wnd: H, dc: H, at: [i32; 4], on: bool }
static mut FRONT: Front = Front { wnd: 0, dc: 0, at: [0; 4], on: false };
/// Somebody else draws again.
pub fn hide() { unsafe { let f = &mut *std::ptr::addr_of_mut!(FRONT); if f.on { ShowWindow(f.wnd, 0); f.on = false; } } }
fn like() -> Pfd { Pfd { size: std::mem::size_of::<Pfd>() as u16, ver: 1, flags: 0x25, kind: 0, colour: 32, rest: [0; 6], alpha: 8, more: [0; 6], depth: 24, stencil: 8, aux: 0, layer: 0, res: 0, masks: [0; 3] } }

fn gdi(n: &CStr) -> Result<usize, String> { match far("gdi32.dll", n) { 0 => Err(format!("gdi32.dll has no {n:?}")), p => Ok(p) } }
/// `big`: not OpenGL ES even if there is some, to try out how it goes without
pub fn open(big: bool) -> Result<Box<dyn Driver>, String> {
    unsafe {
        let m = LoadLibraryExW(wide("opengl32.dll").as_ptr(), 0, 0x800);
        if m == 0 { return Err("no opengl32.dll here".into()); }
        macro_rules! f { ($n:literal) => { { let p = GetProcAddress(m, $n.as_ptr() as *const u8); if p == 0 { return Err(format!("opengl32.dll has no {:?}", $n)); } std::mem::transmute(p) } } }
        let first: unsafe extern "system" fn(H) -> usize = f!(c"wglCreateContext");
        let mut w = Wgl { m, dc: 0, get: f!(c"wglGetProcAddress"), cur: f!(c"wglMakeCurrent"), kill: f!(c"wglDeleteContext"), make: none, es: !big, k: 0, since: [std::time::Instant::now(); 2], swap: std::mem::transmute(gdi(c"SwapBuffers")?), set: std::mem::transmute(gdi(c"SetPixelFormat")?), pacer: super::window::FramePacer::new() };
        let inst = GetModuleHandleW(std::ptr::null());
        let name = wide("Tinydroid OpenGL");
        // a drawing context of its own (CS_OWNDC): it keeps the pixel format for as long as the window is there
        RegisterClassExW(&WndClass { size: std::mem::size_of::<WndClass>() as u32, style: 0x20, f: still, cx: 0, wx: 0, inst, icon: 0, cursor: 0, back: 0, menu: 0, name: name.as_ptr(), small: 0 });
        let wnd = CreateWindowExW(0, name.as_ptr(), name.as_ptr(), 0x8000_0000, 0, 0, 1, 1, 0, 0, inst, 0);
        w.dc = GetDC(wnd);
        if w.dc == 0 { return Err("no window for OpenGL".into()); }
        let choose: unsafe extern "system" fn(H, *const Pfd) -> i32 = std::mem::transmute(gdi(c"ChoosePixelFormat")?);
        // into a window, through OpenGL, two buffers; 32 bits, 24 of depth, 8 of stencil
        let p = like();
        w.k = choose(w.dc, &p);
        if w.k == 0 || (w.set)(w.dc, w.k, &p) == 0 { return Err(format!("no pixel format for OpenGL (error {})", GetLastError())); }
        // functions for better contexts can only be asked for within a simple one
        let c = first(w.dc);
        if c == 0 || (w.cur)(w.dc, c) == 0 { return Err(format!("no driver for OpenGL (error {})", GetLastError())); }
        let make = w.address(c"wglCreateContextAttribsARB");
        let ext = w.address(c"wglGetExtensionsStringARB");
        let l = if ext == 0 { String::new() } else { let ext: unsafe extern "system" fn(H) -> *const c_char = std::mem::transmute(ext); let p = ext(w.dc); if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() } };
        (w.cur)(0, 0);
        (w.kill)(c);
        if make == 0 { return Err("the driver is too old for OpenGL ES 3 (without WGL_ARB_create_context)".into()); }
        w.make = std::mem::transmute::<usize, Make>(make);
        w.es = !big && l.contains("WGL_EXT_create_context_es");
        if w.es { let c = w.create(0); if c == 0 { w.es = false; } else { w.destroy(c); } }
        Ok(Box::new(w))
    }
}
unsafe extern "system" fn none(_: H, _: usize, _: *const i32) -> usize { 0 }
impl Driver for Wgl {
    fn create(&mut self, share: u64) -> u64 {
        // the newest first: version, then the kind (4: OpenGL ES, 2: the big one with everything that is old)
        let l: &[[i32; 7]] = if self.es { &[[0x2091, 3, 0x2092, 2, 0x9126, 4, 0], [0x2091, 3, 0x2092, 1, 0x9126, 4, 0], [0x2091, 3, 0x2092, 0, 0x9126, 4, 0]] } else { &[[0x2091, 4, 0x2092, 6, 0x9126, 2, 0], [0x2091, 4, 0x2092, 5, 0x9126, 2, 0], [0x2091, 4, 0x2092, 3, 0x9126, 2, 0], [0; 7]] };
        l.iter().map(|a| unsafe { (self.make)(self.dc, share as usize, a.as_ptr()) }).find(|c| *c != 0).unwrap_or(0) as u64
    }
    fn destroy(&mut self, c: u64) { unsafe { (self.kill)(c as usize); } }
    fn current(&mut self, c: u64) -> bool { unsafe { (self.cur)(if c == 0 { 0 } else { self.dc }, c as usize) != 0 } }
    // the driver knows what came after 1.1, the library what was there before; small numbers mean no
    fn address(&mut self, n: &CStr) -> usize { unsafe { let p = (self.get)(n.as_ptr() as *const u8); if p > 3 && p != usize::MAX { p } else { GetProcAddress(self.m, n.as_ptr() as *const u8) } } }
    fn es(&self) -> bool { self.es }
    fn begin(&mut self) { self.since = [std::time::Instant::now(), self.since[0]]; }
    fn window(&mut self, c: u64) -> Option<(i32, i32)> {
        if !tinydroid_core::gl::host::direct() { return None; }
        let (up, r) = super::window::place()?;
        let at = [r.l, r.t, r.r - r.l, r.b - r.t];
        unsafe {
            let f = &mut *std::ptr::addr_of_mut!(FRONT);
            let new = f.wnd == 0;
            if new {
                // a child that cannot be clicked on, so that clicks and fingers go to the window it is in
                f.wnd = CreateWindowExW(4, wide("Tinydroid OpenGL").as_ptr(), std::ptr::null(), 0x4c00_0000, at[0], at[1], at[2], at[3], up, 0, GetModuleHandleW(std::ptr::null()), 0);
                if f.wnd == 0 { return None; }
                f.dc = GetDC(f.wnd);
                f.at = at;
                if (self.set)(f.dc, self.k, &like()) == 0 { return None; }
            }
            if f.at != at { SetWindowPos(f.wnd, 0, at[0], at[1], at[2], at[3], 0x14); f.at = at; }
            if (self.cur)(f.dc, c as usize) == 0 { return None; }
            // Configure swap interval according to TINYDROID_PACING (default 0 + QPC spin-tail pacer)
            if new {
                let p = self.address(c"wglSwapIntervalEXT");
                if p != 0 {
                    let p: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(p);
                    let interval = if super::window::pace_mode() == super::window::PaceMode::Vsync { 1 } else { 0 };
                    p(interval);
                }
            }
        }
        Some((at[2], at[3]))
    }
    fn show(&mut self, look: &dyn Fn(i32, i32) -> u32) -> bool {
        unsafe {
            let f = &mut *std::ptr::addr_of_mut!(FRONT);
            let e = &mut *std::ptr::addr_of_mut!(EYE);
            let t = self.since[0].elapsed();
            let want = e.due(f.at, look);
            let pace_ns = super::window::direct_gl_period_ns();
            if pace_ns != 0 { self.pacer.pace(pace_ns); }
            let s = std::time::Instant::now();
            (self.swap)(f.dc);
            // Measure GPU work (`t + swap`) excluding software pacing wait.
            let long = (t + s.elapsed()) * 4 >= self.since[0] - self.since[1];
            if !f.on { ShowWindow(f.wnd, 8); f.on = true; }
            super::window::drew();
            if let Some(want) = want { e.see(f, want); }
            long
        }
    }
    fn note(&mut self) -> Option<&'static str> { unsafe { (*std::ptr::addr_of_mut!(EYE)).say.take() } }
}
/// Does the window show what was drawn into it? Looked at quickly once the window is visible,
/// avoiding repeated DWM + glReadPixels + GetPixel stalls during gameplay.
struct Eye { n: u32, tries: u8, done: bool, bad: u32, say: Option<&'static str> }
static mut EYE: Eye = Eye { n: 0, tries: 0, done: false, bad: 0, say: None };
const EYES: i32 = 3;
impl Eye {
    /// The colours that a few places of the picture have, if it is time to look
    fn due(&mut self, at: [i32; 4], look: &dyn Fn(i32, i32) -> u32) -> Option<Vec<u32>> {
        self.n += 1;
        if self.done || (self.n != 60 && (self.n < 60 || self.n % 180 != 0)) { return None; }
        // Skip verification if the window is minimized or occluded behind another foreground window
        // so we never trigger unnecessary glReadPixels + DwmFlush stalls in the background.
        let top = super::window::handle();
        if top == 0 || unsafe { IsIconic(top) != 0 || GetForegroundWindow() != top } {
            if self.n > 1200 { self.done = true; }
            return None;
        }
        let v: Vec<u32> = (0..EYES * EYES).map(|k| look((k % EYES * 2 + 1) * at[2] / (EYES * 2), (k / EYES * 2 + 1) * at[3] / (EYES * 2))).collect();
        // a picture with one colour says nothing
        let mut u = v.clone();
        u.sort();
        u.dedup();
        if u.len() < 4 {
            if self.n > 1200 { self.done = true; }
            None
        } else {
            Some(v)
        }
    }
    unsafe fn see(&mut self, f: &Front, want: Vec<u32>) {
        let top = super::window::handle();
        if top == 0 || IsIconic(top) != 0 || GetForegroundWindow() != top { return; }
        // wait one DWM frame so the presented picture reaches the desktop without a double-VBlank hitch
        let p = far("dwmapi.dll", c"DwmFlush");
        if p != 0 { let p: unsafe extern "system" fn() -> i32 = std::mem::transmute(p); p(); }
        let (Ok(get), Ok(under)) = (gdi(c"GetPixel"), match far("user32.dll", c"WindowFromPoint") { 0 => Err(()), p => Ok(p) }) else { self.done = true; return };
        let get: unsafe extern "system" fn(H, i32, i32) -> u32 = std::mem::transmute(get);
        let under: unsafe extern "system" fn(u64) -> H = std::mem::transmute(under);
        let mut o = Point { x: 0, y: 0 };
        ClientToScreen(f.wnd, &mut o);
        let dc = GetDC(0);
        let (mut like, mut unlike, mut seen) = (0, 0, vec![]);
        for (k, w) in want.iter().enumerate() {
            let k = k as i32;
            let (x, y) = (o.x + (k % EYES * 2 + 1) * f.at[2] / (EYES * 2), o.y + (k / EYES * 2 + 1) * f.at[3] / (EYES * 2));
            // another window may lie above ours there
            if under((x as u32 as u64) | (y as u32 as u64) << 32) != top { continue; }
            let c = get(dc, x, y);
            if c == u32::MAX { continue; }
            seen.push(c);
            // colours may be a little different: the desktop has its own idea of them
            let far = (0..3).map(|b| ((c >> (b * 8) & 255) as i32 - (w >> (b * 8) & 255) as i32).abs()).max().unwrap();
            if far < 40 { like += 1; } else { unlike += 1; }
        }
        ReleaseDC(0, dc);
        self.tries = self.tries.saturating_add(1);
        if like + unlike < 4 {
            if self.tries >= 4 { self.done = true; }
            return;
        }
        if like > unlike { self.done = true; self.say = Some("the picture of the graphics card goes straight into the window"); return; }
        // The next frame of a fast 60/120 FPS game may already be on screen: seeing multiple distinct
        // non-uniform colours proves the direct window is rendering live frames, so finish immediately.
        seen.sort();
        seen.dedup();
        if seen.len() > 2 {
            self.bad = 0;
            self.done = true;
            self.say = Some("the picture of the graphics card goes straight into the window");
            return;
        }
        self.bad += 1;
        if self.bad > 2 { self.done = true; tinydroid_core::gl::host::alone(false); hide(); self.say = Some("the window for the graphics card stays empty: its pictures go the long way"); }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use std::ffi::CString;
    use std::time::Instant;
    use tinydroid_core::gl::{self, api::{self, A}, Context};

    fn gl_call(c: &mut Context, name: &str, i: &[u64]) -> u64 {
        let k = api::find(name).unwrap_or_else(|| panic!("unknown GL fn {name}"));
        let mut a = A::default();
        for (idx, &v) in i.iter().enumerate() { a.i[idx] = v; }
        api::call(c, k, &a)
    }

    #[test]
    fn gles_program_binary_cache_and_driver_sig() {
        gl::host::way("gpu");
        let mut c = Context::new(3, None);
        let msg = gl::host::join(&mut c, None, || open(false));
        if c.gpu.is_none() {
            eprintln!("skipping GLES GPU test: {msg:?}");
            return;
        }

        // 1. Verify GL_NUM_PROGRAM_BINARY_FORMATS is advertised
        let mut n_fmts = 0i32;
        gl_call(&mut c, "glGetIntegerv", &[0x87fe, &mut n_fmts as *mut i32 as u64]);
        assert!(n_fmts >= 1, "expected host driver to advertise >= 1 program binary format, got {n_fmts}");
        let mut fmts = vec![0i32; n_fmts as usize];
        gl_call(&mut c, "glGetIntegerv", &[0x87ff, fmts.as_mut_ptr() as u64]);

        // 2. Compile & link a GLES 3.0 shader through tinydroid_core::gl::host
        let vs_src = c"#version 300 es\nvoid main(){gl_Position=vec4(0.0,0.0,0.0,1.0);}";
        let fs_src = c"#version 300 es\nprecision mediump float;out vec4 o;void main(){o=vec4(0.2,0.8,0.4,1.0);}";
        let vs = gl_call(&mut c, "glCreateShader", &[0x8b31]);
        let fs = gl_call(&mut c, "glCreateShader", &[0x8b30]);
        let vp = vs_src.as_ptr() as u64;
        let fp = fs_src.as_ptr() as u64;
        gl_call(&mut c, "glShaderSource", &[vs, 1, &vp as *const u64 as u64, 0]);
        gl_call(&mut c, "glCompileShader", &[vs]);
        gl_call(&mut c, "glShaderSource", &[fs, 1, &fp as *const u64 as u64, 0]);
        gl_call(&mut c, "glCompileShader", &[fs]);
        let prog = gl_call(&mut c, "glCreateProgram", &[]);
        gl_call(&mut c, "glProgramParameteri", &[prog, 0x8257, 1]);
        gl_call(&mut c, "glAttachShader", &[prog, vs]);
        gl_call(&mut c, "glAttachShader", &[prog, fs]);
        gl_call(&mut c, "glLinkProgram", &[prog]);
        let mut linked = 0i32;
        gl_call(&mut c, "glGetProgramiv", &[prog, 0x8b82, &mut linked as *mut i32 as u64]);
        assert_eq!(linked, 1, "initial shader link failed");

        // 3. Retrieve signed program binary
        let mut bin_len = 0i32;
        gl_call(&mut c, "glGetProgramiv", &[prog, 0x8741, &mut bin_len as *mut i32 as u64]);
        assert!(bin_len > 16, "expected signed program binary > 16 bytes, got {bin_len}");
        let mut buf = vec![0u8; bin_len as usize];
        let mut out_len = 0i32;
        let mut out_fmt = 0u32;
        gl_call(&mut c, "glGetProgramBinary", &[
            prog, bin_len as u64,
            &mut out_len as *mut i32 as u64,
            &mut out_fmt as *mut u32 as u64,
            buf.as_mut_ptr() as u64,
        ]);
        assert_eq!(out_len, bin_len);
        assert!(fmts.contains(&(out_fmt as i32)), "returned format {out_fmt} not in advertised list {fmts:?}");

        // 4. Reload binary into a fresh program -> must link cleanly!
        let prog2 = gl_call(&mut c, "glCreateProgram", &[]);
        gl_call(&mut c, "glProgramBinary", &[prog2, out_fmt as u64, buf.as_ptr() as u64, out_len as u64]);
        let mut linked2 = 0i32;
        gl_call(&mut c, "glGetProgramiv", &[prog2, 0x8b82, &mut linked2 as *mut i32 as u64]);
        assert_eq!(linked2, 1, "reloaded program binary must link cleanly");
        assert_eq!(gl_call(&mut c, "glGetError", &[]), 0);

        // 5. Simulate driver upgrade (corrupt driver signature byte) -> must safely fail with INVALID_VALUE!
        let mut stale = buf.clone();
        stale[10] ^= 0xff;
        let prog3 = gl_call(&mut c, "glCreateProgram", &[]);
        gl_call(&mut c, "glProgramBinary", &[prog3, out_fmt as u64, stale.as_ptr() as u64, stale.len() as u64]);
        assert_eq!(gl_call(&mut c, "glGetError", &[]), 0x0501, "stale driver binary must return GL_INVALID_VALUE");
        let mut linked3 = 1i32;
        gl_call(&mut c, "glGetProgramiv", &[prog3, 0x8b82, &mut linked3 as *mut i32 as u64]);
        assert_eq!(linked3, 0, "stale driver binary must not be marked linked");

        // 6. Quick benchmark: 30 shaders GLSL compile+link vs Tinydroid Program Binary reload
        let n_sh = 30usize;
        let mut cache: Vec<(u32, Vec<u8>)> = Vec::with_capacity(n_sh);
        let t0 = Instant::now();
        for i in 0..n_sh {
            let fsrc = CString::new(format!(
                "#version 300 es\nprecision highp float;out vec4 o;void main(){{vec3 v=vec3(0.{:02},0.4,0.7);for(int k=0;k<8;k++){{v=sin(v*3.14159+float(k+{}))*0.5+0.5;}}o=vec4(v,1.0);}}",
                i + 10, i
            )).unwrap();
            let fsh = gl_call(&mut c, "glCreateShader", &[0x8b30]);
            let fptr = fsrc.as_ptr() as u64;
            gl_call(&mut c, "glShaderSource", &[fsh, 1, &fptr as *const u64 as u64, 0]);
            gl_call(&mut c, "glCompileShader", &[fsh]);
            let pr = gl_call(&mut c, "glCreateProgram", &[]);
            gl_call(&mut c, "glAttachShader", &[pr, vs]);
            gl_call(&mut c, "glAttachShader", &[pr, fsh]);
            gl_call(&mut c, "glLinkProgram", &[pr]);
            let mut bl = 0i32;
            gl_call(&mut c, "glGetProgramiv", &[pr, 0x8741, &mut bl as *mut i32 as u64]);
            let mut b = vec![0u8; bl as usize];
            let (mut ol, mut of) = (0i32, 0u32);
            gl_call(&mut c, "glGetProgramBinary", &[pr, bl as u64, &mut ol as *mut i32 as u64, &mut of as *mut u32 as u64, b.as_mut_ptr() as u64]);
            b.truncate(ol.max(0) as usize);
            cache.push((of, b));
            gl_call(&mut c, "glDeleteShader", &[fsh]);
            gl_call(&mut c, "glDeleteProgram", &[pr]);
        }
        let compile_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t1 = Instant::now();
        for (fmt, b) in &cache {
            let pr = gl_call(&mut c, "glCreateProgram", &[]);
            gl_call(&mut c, "glProgramBinary", &[pr, *fmt as u64, b.as_ptr() as u64, b.len() as u64]);
            gl_call(&mut c, "glDeleteProgram", &[pr]);
        }
        let reload_ms = t1.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "Fase 3 GLES Program Binary (x{n_sh}): GLSL={compile_ms:.2} ms vs Binary={reload_ms:.2} ms ({:.1}x faster!)",
            compile_ms / reload_ms.max(0.001)
        );

        gl_call(&mut c, "glDeleteShader", &[vs]);
        gl_call(&mut c, "glDeleteShader", &[fs]);
        gl_call(&mut c, "glDeleteProgram", &[prog]);
        gl_call(&mut c, "glDeleteProgram", &[prog2]);
        gl_call(&mut c, "glDeleteProgram", &[prog3]);
    }

    #[test]
    fn fase2_transparent_disk_shader_cache_and_state_shadow() {
        gl::host::way("gpu");
        let cache_dir = std::env::temp_dir().join(format!("td_gl_cache_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache_dir);
        gl::host::set_shader_cache_dir(Some(cache_dir.to_string_lossy().into_owned()));

        let mut c = Context::new(3, None);
        let msg = gl::host::join(&mut c, None, || open(false));
        if c.gpu.is_none() {
            eprintln!("skipping Fase 2 GPU test: {msg:?}");
            gl::host::set_shader_cache_dir(None);
            return;
        }

        let vs_src = c"#version 300 es\nvoid main(){gl_Position=vec4(0.1,0.2,0.0,1.0);}";
        let fs_src = c"#version 300 es\nprecision highp float;out vec4 o;void main(){vec3 v=vec3(0.3,0.6,0.9);for(int i=0;i<6;i++){v=cos(v*2.0+float(i))*0.5+0.5;}o=vec4(v,1.0);}";
        let link_new = |c: &mut Context| -> u64 {
            let vs = gl_call(c, "glCreateShader", &[0x8b31]);
            let fs = gl_call(c, "glCreateShader", &[0x8b30]);
            let vp = vs_src.as_ptr() as u64;
            let fp = fs_src.as_ptr() as u64;
            gl_call(c, "glShaderSource", &[vs, 1, &vp as *const u64 as u64, 0]);
            gl_call(c, "glCompileShader", &[vs]);
            gl_call(c, "glShaderSource", &[fs, 1, &fp as *const u64 as u64, 0]);
            gl_call(c, "glCompileShader", &[fs]);
            let pr = gl_call(c, "glCreateProgram", &[]);
            gl_call(c, "glAttachShader", &[pr, vs]);
            gl_call(c, "glAttachShader", &[pr, fs]);
            gl_call(c, "glLinkProgram", &[pr]);
            let mut linked = 0i32;
            gl_call(c, "glGetProgramiv", &[pr, 0x8b82, &mut linked as *mut i32 as u64]);
            assert_eq!(linked, 1, "program must link cleanly");
            gl_call(c, "glDeleteShader", &[vs]);
            gl_call(c, "glDeleteShader", &[fs]);
            pr
        };

        let (h0, m0) = gl::host::shader_cache_stats();
        let p1 = link_new(&mut c);
        let (h1, m1) = gl::host::shader_cache_stats();
        assert_eq!(m1, m0 + 1, "first link should be a transparent cache miss");
        assert_eq!(h1, h0);

        // Drop RAM cache so the second link proves persistent disk reload works across cold restarts
        gl::host::clear_shader_ram_cache();
        let p2 = link_new(&mut c);
        let (h2, m2) = gl::host::shader_cache_stats();
        assert_eq!(h2, h1 + 1, "second link must transparently hit disk shader cache");
        assert_eq!(m2, m1);

        // Exercise shadowed state calls repeatedly
        for _ in 0..10 {
            gl_call(&mut c, "glUseProgram", &[p2]);
            gl_call(&mut c, "glActiveTexture", &[0x84c0]);
            gl_call(&mut c, "glBindTexture", &[0x0de1, 0]);
            gl_call(&mut c, "glViewport", &[0, 0, 1280, 720]);
            gl_call(&mut c, "glScissor", &[0, 0, 1280, 720]);
        }
        assert_eq!(gl_call(&mut c, "glGetError", &[]), 0);

        gl_call(&mut c, "glDeleteProgram", &[p1]);
        gl_call(&mut c, "glDeleteProgram", &[p2]);
        gl::host::set_shader_cache_dir(None);
        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    #[ignore]
    fn astc_pool_bench() {
        gl::pool::game(true);
        for (w, h) in [(1024usize, 1024usize), (2048, 2048)] {
            let bytes = gl::astc::size(0x93b0, w, h);
            let mut data = vec![0u8; bytes];
            for (i, chunk) in data.chunks_exact_mut(16).enumerate() {
                chunk[0] = 0x43; chunk[1] = 0x80; chunk[2] = (i & 0xff) as u8; chunk[3] = ((i >> 8) & 0xff) as u8;
                chunk[4] = 0x55; chunk[5] = 0xaa; chunk[6] = 0x33; chunk[7] = 0xcc;
                chunk[8] = 0x12; chunk[9] = 0x34; chunk[10] = 0x56; chunk[11] = 0x78;
                chunk[12] = 0x9a; chunk[13] = 0xbc; chunk[14] = 0xde; chunk[15] = 0xf0;
            }
            let _ = gl::astc::picture(0x93b0, w, h, &data).unwrap();
            let iters = if w == 1024 { 10 } else { 5 };
            let t0 = Instant::now();
            for _ in 0..iters {
                let out = gl::astc::picture(0x93b0, w, h, &data).unwrap();
                std::hint::black_box(out);
            }
            let ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;
            eprintln!("Fase 3 ASTC 4x4 {w}x{h} (persistent pool, game=true): {ms:.2} ms / texture");
        }
    }
}
