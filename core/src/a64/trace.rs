//! Toggleable diagnostic ARM64 syscall & property ring-buffer logger.
//!
//! Controlled via `TINYDROID_TRACE_SYSCALL`:
//! - unset / `0` / `off` / `false`: disabled (zero allocation, single relaxed check).
//! - `1` / `on` / `true` / `ring`: records the last 64 traced events per thread in memory
//!   without flooding logs during normal execution, then dumps up to the last 50 entries
//!   immediately when a fatal signal syscall (`SIGKILL`, `SIGABRT`, `SIGTERM`) is invoked.
//! - `2` / `live` / `all`: keeps the per-thread ring buffer and also logs each traced event live.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

pub const RING_CAP: usize = 256;
pub const DUMP_LAST: usize = 100;

static SEQ: AtomicU64 = AtomicU64::new(1);

/// 0 = off, 1 = ring buffer (dump on SIGKILL/fatal signal), 2 = live + ring buffer,
/// 3 = live filtered for anti-cheat/direct-syscall threads (`anogs`/`probe`).
#[inline]
pub fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("TINYDROID_TRACE_SYSCALL").ok().as_deref() {
        Some(v) => match v.trim().to_ascii_lowercase().as_str() {
            "" | "0" | "false" | "off" => 0,
            "2" | "live" | "all" | "verbose" => 2,
            "3" | "anogs" | "probe" => 3,
            _ => 1,
        },
        None => 0,
    })
}

#[inline]
pub fn enabled() -> bool {
    mode() != 0
}

#[inline]
pub fn live() -> bool {
    mode() == 2
}

#[inline]
pub fn anogs() -> bool {
    mode() == 3
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub seq: u64,
    pub ts_ms: u64,
    pub tid: u32,
    pub kind: &'static str,
    pub detail: String,
    pub ret: i64,
    pub caller: String,
}

impl Entry {
    pub fn format(&self) -> String {
        format!(
            "#{:06} {:>7}ms [tid={}] {}({}) = {}  @ {}",
            self.seq, self.ts_ms, self.tid, self.kind, self.detail, self.ret, self.caller
        )
    }
}

#[derive(Default)]
pub struct SyscallRing {
    entries: VecDeque<Entry>,
}

impl SyscallRing {
    pub fn record(
        &mut self,
        ts_ms: u64,
        tid: u32,
        kind: &'static str,
        detail: String,
        ret: i64,
        caller: String,
    ) -> Entry {
        let entry = Entry {
            seq: SEQ.fetch_add(1, Ordering::Relaxed),
            ts_ms,
            tid,
            kind,
            detail,
            ret,
            caller,
        };
        if self.entries.len() >= RING_CAP {
            self.entries.pop_front();
        }
        self.entries.push_back(entry.clone());
        entry
    }

    pub fn last_lines(&self, count: usize) -> Vec<String> {
        let n = count.min(self.entries.len());
        let skip = self.entries.len().saturating_sub(n);
        self.entries.iter().skip(skip).map(Entry::format).collect()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Sanitize a guest-visible path string so host/Windows paths never leak.
pub fn is_clean_guest_path(p: &str) -> bool {
    if p.is_empty() || p.starts_with('[') || p.starts_with("anon_inode:") || p.starts_with("pipe:") || p.starts_with("socket:") {
        return true;
    }
    if p.contains('\\') || p.starts_with("\\\\?\\") {
        return false;
    }
    // Reject Windows drive-letter prefixes such as "C:/..." or "F:/...".
    let b = p.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_caps_and_dumps_last_entries_in_order() {
        let mut ring = SyscallRing::default();
        let total = RING_CAP as u64 + 64;
        for i in 0..total {
            ring.record(
                i * 10,
                84,
                "openat",
                format!("dir=-100, path=\"/proc/self/status\", flags=0x0 #{i}"),
                if i % 2 == 0 { 12 } else { -2 },
                "libanogs.so+0x1234".into(),
            );
        }
        assert_eq!(ring.len(), RING_CAP);
        let lines = ring.last_lines(DUMP_LAST);
        assert_eq!(lines.len(), DUMP_LAST);
        let first_expected = format!("#{})", total - DUMP_LAST as u64);
        let last_expected = format!("#{})", total - 1);
        assert!(lines.first().unwrap().contains(&first_expected));
        assert!(lines.last().unwrap().contains(&last_expected));
        assert!(lines.last().unwrap().contains("[tid=84] openat("));
        assert!(lines.last().unwrap().contains("@ libanogs.so+0x1234"));
    }

    #[test]
    fn clean_guest_path_rejects_windows_paths() {
        assert!(is_clean_guest_path("/system/lib64/libc.so"));
        assert!(is_clean_guest_path("[stack]"));
        assert!(is_clean_guest_path("/memfd:jit-cache (deleted)"));
        assert!(!is_clean_guest_path(r"F:\Project\tinydroid\target\tinydroid.exe"));
        assert!(!is_clean_guest_path("C:/Windows/System32/ntdll.dll"));
        assert!(!is_clean_guest_path(r"\\?\C:\foo"));
    }
}
