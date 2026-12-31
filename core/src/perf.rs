//! Frame-time profiler & automatic lag-spike tagger (Fase 0).
//!
//! Enabled via `TINYDROID_PERF`:
//! - `TINYDROID_PERF=1` -> report every 5 s, tag spikes >= 25 ms
//! - `TINYDROID_PERF=10` -> report every 10 s, tag spikes >= 25 ms
//! - `TINYDROID_PERF=5,20` -> report every 5 s, tag spikes >= 20 ms
//! - `TINYDROID_PERF=0` (or unset) -> off (single Relaxed atomic load on hot paths)
//!
//! Hot-path source recording (`record` / `Scope`) is strictly lock-free and allocation-free so it
//! is safe inside Windows VEH fault handlers, `quiet()`, JIT locks, and worker hands.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Source {
    FaultQuiet = 0,
    ReclaimCold = 1,
    Jit = 2,
    Astc = 3,
    Shader = 4,
    BigWait = 5,
}

impl Source {
    pub const COUNT: usize = 6;
    pub const ALL: [Source; Self::COUNT] = [
        Source::FaultQuiet,
        Source::ReclaimCold,
        Source::Jit,
        Source::Astc,
        Source::Shader,
        Source::BigWait,
    ];
    pub const fn name(self) -> &'static str {
        match self {
            Source::FaultQuiet => "fault/quiet",
            Source::ReclaimCold => "reclaim/cold",
            Source::Jit => "jit",
            Source::Astc => "astc",
            Source::Shader => "shader",
            Source::BigWait => "big_wait",
        }
    }
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static INITED: AtomicBool = AtomicBool::new(false);
static INTERVAL_MS: AtomicU64 = AtomicU64::new(5_000);
static SPIKE_US: AtomicU64 = AtomicU64::new(25_000);

/// Per-frame lock-free accumulators (reset each presented frame).
static FRAME_NS: [AtomicU64; Source::COUNT] = [const { AtomicU64::new(0) }; Source::COUNT];
static FRAME_CNT: [AtomicU32; Source::COUNT] = [const { AtomicU32::new(0) }; Source::COUNT];

fn init_from_env() {
    if INITED.swap(true, Relaxed) {
        return;
    }
    if let Ok(v) = std::env::var("TINYDROID_PERF") {
        let v = v.trim();
        if v.is_empty() || v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off") {
            return;
        }
        let mut parts = v.split(',');
        if let Some(first) = parts.next() {
            if let Ok(secs) = first.trim().parse::<u64>() {
                if secs >= 2 {
                    INTERVAL_MS.store(secs.min(120) * 1_000, Relaxed);
                }
            }
        }
        if let Some(second) = parts.next() {
            if let Ok(ms) = second.trim().parse::<u64>() {
                if ms >= 5 {
                    SPIKE_US.store(ms * 1_000, Relaxed);
                }
            }
        }
        ENABLED.store(true, Relaxed);
    }
}

#[inline(always)]
pub fn on() -> bool {
    if !INITED.load(Relaxed) {
        init_from_env();
    }
    ENABLED.load(Relaxed)
}

/// Enable or disable frame-time profiling dynamically (e.g. from console/tests).
pub fn set(enable: bool, interval_ms: Option<u64>, spike_ms: Option<u64>) {
    INITED.store(true, Relaxed);
    if let Some(ms) = interval_ms {
        INTERVAL_MS.store(ms.max(100), Relaxed);
    }
    if let Some(ms) = spike_ms {
        SPIKE_US.store(ms.max(1) * 1_000, Relaxed);
    }
    ENABLED.store(enable, Relaxed);
    if !enable {
        for i in 0..Source::COUNT {
            FRAME_NS[i].store(0, Relaxed);
            FRAME_CNT[i].store(0, Relaxed);
        }
    }
}

/// Record elapsed nanoseconds for a stutter source (lock-free, allocation-free).
#[inline(always)]
pub fn add(src: Source, ns: u64) {
    if !on() {
        return;
    }
    FRAME_NS[src as usize].fetch_add(ns, Relaxed);
    FRAME_CNT[src as usize].fetch_add(1, Relaxed);
}

/// RAII scope timer that records into `Source` only when profiling is enabled.
pub struct Scope {
    src: Source,
    start: Option<Instant>,
}

impl Scope {
    #[inline(always)]
    pub fn new(src: Source) -> Self {
        Self {
            src,
            start: on().then(Instant::now),
        }
    }
}

impl Drop for Scope {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(t) = self.start {
            add(self.src, t.elapsed().as_nanos() as u64);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Summary {
    pub frames: usize,
    pub avg_ms: f64,
    pub avg_fps: f64,
    pub low_1pct_fps: f64,
    pub low_01pct_fps: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub spikes_25ms: u32,
    pub spikes_33ms: u32,
    pub spikes_50ms: u32,
    pub src_ns: [u64; Source::COUNT],
    pub src_cnt: [u64; Source::COUNT],
}

impl Summary {
    pub fn format_line(&self) -> String {
        let mut bd = String::new();
        for s in Source::ALL {
            let i = s as usize;
            if self.src_cnt[i] > 0 || self.src_ns[i] > 0 {
                if !bd.is_empty() {
                    bd.push(' ');
                }
                bd.push_str(&format!(
                    "{}={:.2}ms({})",
                    s.name(),
                    self.src_ns[i] as f64 / 1e6,
                    self.src_cnt[i]
                ));
            }
        }
        if bd.is_empty() {
            bd.push_str("none");
        }
        format!(
            "[perf] frames={} avg={:.2}ms ({:.1} FPS) 1%low={:.1} FPS 0.1%low={:.1} FPS p95={:.2}ms p99={:.2}ms max={:.2}ms spikes(>25/33/50ms)={}/{}/{} | {}",
            self.frames,
            self.avg_ms,
            self.avg_fps,
            self.low_1pct_fps,
            self.low_01pct_fps,
            self.p95_ms,
            self.p99_ms,
            self.max_ms,
            self.spikes_25ms,
            self.spikes_33ms,
            self.spikes_50ms,
            bd
        )
    }
}

struct Window {
    last_frame: Option<Instant>,
    window_start: Instant,
    frame_us: Vec<u32>,
    spikes_25: u32,
    spikes_33: u32,
    spikes_50: u32,
    src_ns: [u64; Source::COUNT],
    src_cnt: [u64; Source::COUNT],
    last_summary: Option<Summary>,
}

impl Window {
    fn new() -> Self {
        Self {
            last_frame: None,
            window_start: Instant::now(),
            frame_us: Vec::with_capacity(1024),
            spikes_25: 0,
            spikes_33: 0,
            spikes_50: 0,
            src_ns: [0; Source::COUNT],
            src_cnt: [0; Source::COUNT],
            last_summary: None,
        }
    }

    fn compute_summary(&self) -> Summary {
        if self.frame_us.is_empty() {
            return Summary::default();
        }
        let mut sorted = self.frame_us.clone();
        sorted.sort_unstable();
        let n = sorted.len();
        let sum_us: u64 = sorted.iter().map(|&v| v as u64).sum();
        let avg_us = sum_us as f64 / n as f64;
        let avg_ms = avg_us / 1_000.0;
        let avg_fps = if avg_ms > 0.0 { 1_000.0 / avg_ms } else { 0.0 };

        let pct = |p: f64| -> f64 {
            let idx = ((n as f64 * p).ceil() as usize).saturating_sub(1).min(n - 1);
            sorted[idx] as f64 / 1_000.0
        };
        let p95_ms = pct(0.95);
        let p99_ms = pct(0.99);
        let max_ms = sorted[n - 1] as f64 / 1_000.0;

        let tail_fps = |frac: f64| -> f64 {
            let k = ((n as f64 * frac).ceil() as usize).max(1).min(n);
            let tail_sum: u64 = sorted[n - k..].iter().map(|&v| v as u64).sum();
            let tail_avg_ms = (tail_sum as f64 / k as f64) / 1_000.0;
            if tail_avg_ms > 0.0 { 1_000.0 / tail_avg_ms } else { 0.0 }
        };

        Summary {
            frames: n,
            avg_ms,
            avg_fps,
            low_1pct_fps: tail_fps(0.01),
            low_01pct_fps: tail_fps(0.001),
            p95_ms,
            p99_ms,
            max_ms,
            spikes_25ms: self.spikes_25,
            spikes_33ms: self.spikes_33,
            spikes_50ms: self.spikes_50,
            src_ns: self.src_ns,
            src_cnt: self.src_cnt,
        }
    }

    fn reset_window(&mut self, now: Instant) {
        self.window_start = now;
        self.frame_us.clear();
        self.spikes_25 = 0;
        self.spikes_33 = 0;
        self.spikes_50 = 0;
        self.src_ns = [0; Source::COUNT];
        self.src_cnt = [0; Source::COUNT];
    }
}

fn state() -> &'static Mutex<Window> {
    static W: OnceLock<Mutex<Window>> = OnceLock::new();
    W.get_or_init(|| Mutex::new(Window::new()))
}

fn drain_frame_sources() -> ([u64; Source::COUNT], [u32; Source::COUNT]) {
    let mut ns = [0u64; Source::COUNT];
    let mut cnt = [0u32; Source::COUNT];
    for i in 0..Source::COUNT {
        ns[i] = FRAME_NS[i].swap(0, Relaxed);
        cnt[i] = FRAME_CNT[i].swap(0, Relaxed);
    }
    (ns, cnt)
}

/// Record a completed frame using wall-clock delta since the previous presented frame.
pub fn frame_presented() {
    if !on() {
        return;
    }
    let now = Instant::now();
    let (dns, dcnt) = drain_frame_sources();
    let mut w = state().lock().unwrap_or_else(|e| e.into_inner());
    let Some(prev) = w.last_frame.replace(now) else {
        w.window_start = now;
        return;
    };
    let dt_us = now.saturating_duration_since(prev).as_micros().min(u32::MAX as u128) as u32;
    record_frame_locked(&mut w, now, dt_us, dns, dcnt, true);
}

/// Record a frame with explicit duration in microseconds (useful for deterministic tests or custom callers).
pub fn frame_with_us(dt_us: u32, emit_log: bool) -> Option<String> {
    if !on() {
        return None;
    }
    let now = Instant::now();
    let (dns, dcnt) = drain_frame_sources();
    let mut w = state().lock().unwrap_or_else(|e| e.into_inner());
    record_frame_locked(&mut w, now, dt_us, dns, dcnt, emit_log)
}

fn record_frame_locked(
    w: &mut Window,
    now: Instant,
    dt_us: u32,
    dns: [u64; Source::COUNT],
    dcnt: [u32; Source::COUNT],
    emit_log: bool,
) -> Option<String> {
    // Ignore huge pauses (> 2 s, e.g. app switch / minimized) from distorting window averages.
    if dt_us > 2_000_000 {
        return None;
    }
    if w.frame_us.len() < 16_384 {
        w.frame_us.push(dt_us);
    }
    if dt_us >= 25_000 {
        w.spikes_25 += 1;
    }
    if dt_us >= 33_000 {
        w.spikes_33 += 1;
    }
    if dt_us >= 50_000 {
        w.spikes_50 += 1;
    }
    for i in 0..Source::COUNT {
        w.src_ns[i] += dns[i];
        w.src_cnt[i] += dcnt[i] as u64;
    }

    let mut spike_msg = None;
    let spike_thresh = SPIKE_US.load(Relaxed) as u32;
    if dt_us >= spike_thresh {
        let mut best_i = None;
        let mut best_ns = 0u64;
        let mut parts = String::new();
        for s in Source::ALL {
            let i = s as usize;
            if dns[i] > best_ns {
                best_ns = dns[i];
                best_i = Some(s);
            }
            if dcnt[i] > 0 || dns[i] > 0 {
                if !parts.is_empty() {
                    parts.push(' ');
                }
                parts.push_str(&format!("{}={:.2}ms({})", s.name(), dns[i] as f64 / 1e6, dcnt[i]));
            }
        }
        let top = best_i.map_or("gpu/app", Source::name);
        let msg = format!(
            "[perf] SPIKE {:.2}ms (top={top}): {}",
            dt_us as f64 / 1_000.0,
            if parts.is_empty() { "gpu/app".to_string() } else { parts }
        );
        if emit_log {
            eprintln!("{msg}");
        }
        spike_msg = Some(msg);
    }

    let interval = Duration::from_millis(INTERVAL_MS.load(Relaxed));
    if now.saturating_duration_since(w.window_start) >= interval && !w.frame_us.is_empty() {
        let sum = w.compute_summary();
        if emit_log {
            eprintln!("{}", sum.format_line());
        }
        w.last_summary = Some(sum);
        w.reset_window(now);
    }
    spike_msg
}

/// Snapshot current window stats without resetting.
pub fn snapshot() -> Summary {
    let w = state().lock().unwrap_or_else(|e| e.into_inner());
    if !w.frame_us.is_empty() {
        w.compute_summary()
    } else {
        w.last_summary.clone().unwrap_or_default()
    }
}

/// Reset profiler window and accumulators (for tests / fresh measurement sessions).
pub fn reset() {
    for i in 0..Source::COUNT {
        FRAME_NS[i].store(0, Relaxed);
        FRAME_CNT[i].store(0, Relaxed);
    }
    let mut w = state().lock().unwrap_or_else(|e| e.into_inner());
    w.last_frame = None;
    w.last_summary = None;
    w.reset_window(Instant::now());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_metrics_and_spike_tagging() {
        set(true, Some(60_000), Some(25));
        reset();
        // 98 frames at 16.0 ms, 1 frame at 34.0 ms (ASTC spike), 1 frame at 55.0 ms (fault/quiet spike)
        for _ in 0..98 {
            assert!(frame_with_us(16_000, false).is_none());
        }
        add(Source::Astc, 22_500_000);
        add(Source::Shader, 1_000_000);
        let s1 = frame_with_us(34_000, false).expect("34ms must tag spike");
        assert!(s1.contains("top=astc"), "got: {s1}");
        assert!(s1.contains("astc=22.50ms(1)"), "got: {s1}");

        add(Source::FaultQuiet, 41_000_000);
        add(Source::FaultQuiet, 2_000_000);
        let s2 = frame_with_us(55_000, false).expect("55ms must tag spike");
        assert!(s2.contains("top=fault/quiet"), "got: {s2}");
        assert!(s2.contains("fault/quiet=43.00ms(2)"), "got: {s2}");

        let sum = snapshot();
        assert_eq!(sum.frames, 100);
        assert_eq!(sum.spikes_25ms, 2);
        assert_eq!(sum.spikes_33ms, 2);
        assert_eq!(sum.spikes_50ms, 1);
        assert!((sum.p99_ms - 34.0).abs() < 0.01 || (sum.p99_ms - 55.0).abs() < 0.01);
        assert!((sum.max_ms - 55.0).abs() < 0.01);
        assert!(sum.avg_fps > 58.0 && sum.avg_fps < 61.5, "avg_fps={}", sum.avg_fps);
        assert!(sum.low_1pct_fps > 17.5 && sum.low_1pct_fps < 19.0, "1%low={}", sum.low_1pct_fps);
        let line = sum.format_line();
        assert!(line.contains("astc=22.50ms(1)"), "line={line}");
        assert!(line.contains("fault/quiet=43.00ms(2)"), "line={line}");
        set(false, None, None);
    }
}
