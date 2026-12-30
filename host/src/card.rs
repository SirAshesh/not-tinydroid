//! The driver of the graphics card runs in this process, and nobody knows it beforehand. If it takes the program down with it,
//! that must not happen at every start: a small file says that it is at work, and goes when the program ends as it should.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use tinydroid_core::tr;
static FILE: Mutex<Option<PathBuf>> = Mutex::new(None);
/// Per-process guard so calling both Vulkan (`vk()`) and OpenGL (`gl()`) in the same process never
/// mistakes the current live process's `"run"` marker for a previous crash.
/// 0 = untouched, 1 = active on GPU, 2 = resting on CPU for this run.
static PROC: AtomicU8 = AtomicU8::new(0);
/// Fingerprint of the running Tinydroid binary: updating Tinydroid automatically clears stale GPU crash markers.
fn stamp() -> &'static str {
    static S: OnceLock<String> = OnceLock::new();
    S.get_or_init(|| {
        std::env::current_exe()
            .and_then(|p| std::fs::metadata(p))
            .map(|m| {
                let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
                format!("{:x}-{:x}", m.len(), t)
            })
            .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string())
    })
}
fn rest_err() -> String { format!("Tinydroid ended while the card was at work the last time!{}", tr!("The graphics card isn't used this time, because Tinydroid stopped unexpectedly last time.")) }
/// How often it went wrong, and whether a run is under way (markers from an older Tinydroid build are ignored).
fn state(f: &Path) -> (u32, bool) {
    let s = crate::disk::text(f).unwrap_or_default();
    let mut w = s.split_whitespace();
    let n = w.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let run = w.next() == Some("run");
    if w.next() != Some(stamp()) { return (0, false); }
    (n, run)
}
/// Which app this is about
pub fn of(data: &str, app: &str) {
    let k: String = app.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '-' }).collect();
    *FILE.lock().unwrap() = Some(Path::new(data).join("data/system/gl").join(k.trim_matches('-')));
    PROC.store(0, Ordering::Relaxed);
}
/// The driver is about to come in. `sure`: somebody wants it whatever happened
pub fn begin(sure: bool) -> Result<(), String> {
    let g = FILE.lock().unwrap();
    let Some(f) = g.as_ref() else { return Ok(()) };
    match PROC.load(Ordering::Relaxed) {
        1 => return Ok(()),
        2 if !sure => return Err(rest_err()),
        _ => {}
    }
    let (mut n, run) = state(f);
    if run { n += 1; }
    if sure { n = 0; }
    // once may be chance (the program was killed, the power went): the next time without it, and then once more with it
    let no = run && !sure || n > 1;
    let _ = std::fs::create_dir_all(f.parent().unwrap());
    let _ = std::fs::write(f, format!("{n} {} {}\n", if no { "rest" } else { "run" }, stamp()));
    #[cfg(windows)]
    if !no { at(f); }
    PROC.store(if no { 2 } else { 1 }, Ordering::Relaxed);
    if no { Err(rest_err()) } else { Ok(()) }
}
/// Where the file is, for somebody who may not use the heap any more
#[cfg(windows)]
static mut AT: [u16; 1024] = [0; 1024];
#[cfg(windows)]
#[allow(static_mut_refs)]
fn at(f: &Path) { let v = crate::os::fs::long(&f.to_string_lossy()); unsafe { if v.len() <= AT.len() { AT[..v.len()].copy_from_slice(&v); } } }
/// The program ends for a reason that has nothing to do with the driver: that does not count against it.
#[cfg(windows)]
#[allow(static_mut_refs)]
pub fn pardon() { unsafe { if AT[0] != 0 { crate::os::api::DeleteFileW(AT.as_ptr()); } } }
/// Has it always gone well with this app?
#[allow(dead_code)]
pub fn trusted() -> bool { FILE.lock().unwrap().as_ref().map_or(true, |f| state(f) == (0, false)) }
/// This process ends as it should.
pub fn end() {
    PROC.store(0, Ordering::Relaxed);
    if let Some(f) = FILE.lock().unwrap().as_ref() { if state(f).1 { let _ = std::fs::remove_file(f); } }
}

#[cfg(test)]
mod test {
    use super::PROC;
    use std::sync::atomic::Ordering;
    fn crash() { PROC.store(0, Ordering::Relaxed); }

    #[test]
    fn ends() {
        let d = std::env::temp_dir().join(format!("tinydroid-card-{}", std::process::id()));
        super::of(d.to_str().unwrap(), "/data/app/a.b.apk");
        // all is well — even when both Vulkan and OpenGL call begin() in the same process
        for _ in 0..3 {
            assert!(super::begin(false).is_ok());
            assert!(super::begin(false).is_ok());
            super::end();
        }
        // the program falls: one run without (even across both vk+gl calls), one with it, and when it falls again none any more
        assert!(super::begin(false).is_ok()); crash();
        assert!(super::begin(false).is_err());
        assert!(super::begin(false).is_err()); super::end();
        assert!(super::begin(false).is_ok()); crash();
        for _ in 0..3 { assert!(super::begin(false).is_err()); super::end(); }
        // unless somebody insists
        assert!(super::begin(true).is_ok()); super::end(); assert!(super::begin(false).is_ok()); super::end();
        // once by chance, then all is well again
        assert!(super::begin(false).is_ok()); crash();
        assert!(super::begin(false).is_err()); super::end();
        for _ in 0..3 { assert!(super::begin(false).is_ok()); super::end(); }
        // stale marker from an older Tinydroid build is automatically cleared
        let f = d.join("data/system/gl/data-app-a.b.apk");
        std::fs::write(&f, "2 rest old-build\n").unwrap();
        assert!(super::trusted());
        assert!(super::begin(false).is_ok()); super::end();
        let _ = std::fs::remove_dir_all(d);
    }
}
