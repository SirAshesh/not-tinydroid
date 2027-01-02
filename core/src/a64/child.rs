//! fork, execve and wait. There is one process, so a child cannot live beside its parent. But nearly every child does the same: it closes and copies a few descriptors and
//! becomes another program. So the thread that forks does what the child does, with descriptors of its own, until there is a program or an end; then its registers and its
//! stack are what they were, and it goes on as the parent. The program is a job like any other that an app starts (adb/exec.rs). A child that wants more than that is
//! taken back, and fork has failed: that is what it always did before a program came of it. A program that has a process of its own may do more, see `split`.
use super::cpu::Stop;
use super::proc::*;
use crate::adb::exec;
use crate::vfs::{FKind, Fd};
use crate::vm::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};

// ---- Copy-on-Write (COW) memory isolation for forked AppChild processes ----
// While a forked child executes (all worker hands stopped via `hands::still()`),
// parent heap (`blocks`) and writable private VMAs are write-protected at 4 KiB granularity.
// First write traps in host VEH/SIGSEGV (`cow_fault`), snapshots the original 4 KiB page
// into a pre-allocated slab (zero heap allocations inside the signal/VEH handler!), and
// upgrades the page to RW. On child yield/exit, original parent bytes are restored cleanly.
const COW_CAP: usize = 2048;
static COW_ACTIVE: AtomicBool = AtomicBool::new(false);
static mut COW_RANGE_PROT: Option<fn(usize, usize, i32) -> bool> = None;
static mut COW_RO_TO_RW: Option<fn(usize) -> bool> = None;

struct CowState {
    ranges: Vec<(u64, u64)>,
    pages: Vec<u64>,
    data: Vec<[u8; 4096]>,
    len: usize,
}
static mut COW_STATE: Option<CowState> = None;

pub fn set_cow_protect(range_prot: fn(usize, usize, i32) -> bool, ro_to_rw: fn(usize) -> bool) {
    unsafe {
        COW_RANGE_PROT = Some(range_prot);
        COW_RO_TO_RW = Some(ro_to_rw);
    }
}

#[inline(always)]
fn cow_in_ranges(ranges: &[(u64, u64)], page: u64) -> bool {
    let idx = ranges.partition_point(|r| r.1 <= page);
    idx < ranges.len() && page >= ranges[idx].0 && page < ranges[idx].1
}

/// Called from host VEH / SIGSEGV handler on write faults. Lock-free and allocation-free.
#[allow(static_mut_refs)]
pub fn cow_fault(addr: usize) -> bool {
    if !COW_ACTIVE.load(Ordering::Acquire) { return false; }
    let page = (addr as u64) & !4095;
    unsafe {
        let Some(st) = COW_STATE.as_mut() else { return false };
        if !cow_in_ranges(&st.ranges, page) { return false; }
        let Some(ro_to_rw) = COW_RO_TO_RW else { return false };
        if !ro_to_rw(page as usize) { return false; }
        if !st.pages[..st.len].contains(&page) {
            if st.len >= st.data.len() { return true; }
            std::ptr::copy_nonoverlapping(page as usize as *const u8, st.data[st.len].as_mut_ptr(), 4096);
            st.pages[st.len] = page;
            st.len += 1;
        }
        true
    }
}

/// Called from host VEH / SIGSEGV handler immediately after `cold`/`mem`/`ghost` unpacks a page.
#[allow(static_mut_refs)]
pub fn cow_after_unpack(addr: usize, is_write: bool) {
    if !COW_ACTIVE.load(Ordering::Acquire) { return; }
    let page = (addr as u64) & !4095;
    unsafe {
        let Some(st) = COW_STATE.as_mut() else { return };
        if !cow_in_ranges(&st.ranges, page) { return; }
        if st.pages[..st.len].contains(&page) { return; }
        if is_write {
            if st.len < st.data.len() {
                std::ptr::copy_nonoverlapping(page as usize as *const u8, st.data[st.len].as_mut_ptr(), 4096);
                st.pages[st.len] = page;
                st.len += 1;
            }
        } else if let Some(range_prot) = COW_RANGE_PROT {
            range_prot(page as usize, 4096, 1);
        }
    }
}

#[allow(static_mut_refs)]
fn cow_peek_parent(addr: u64) -> Option<u64> {
    if !COW_ACTIVE.load(Ordering::Acquire) { return None; }
    let page = addr & !4095;
    let off = (addr & 4095) as usize;
    if off + 8 > 4096 { return None; }
    unsafe {
        let st = COW_STATE.as_ref()?;
        let idx = st.pages[..st.len].iter().position(|&p| p == page)?;
        Some(u64::from_le_bytes(st.data[idx][off..off + 8].try_into().unwrap()))
    }
}

#[allow(static_mut_refs)]
fn cow_poke_parent(addr: u64, val: u64) -> bool {
    if !COW_ACTIVE.load(Ordering::Acquire) { return false; }
    let page = addr & !4095;
    let off = (addr & 4095) as usize;
    unsafe {
        if let Some(st) = COW_STATE.as_mut() {
            if off + 8 <= 4096 {
                if let Some(idx) = st.pages[..st.len].iter().position(|&p| p == page) {
                    st.data[idx][off..off + 8].copy_from_slice(&val.to_le_bytes());
                } else if cow_in_ranges(&st.ranges, page) {
                    if let Some(ro_to_rw) = COW_RO_TO_RW { let _ = ro_to_rw(page as usize); }
                }
            }
        }
    }
    super::jit::invalidate(addr, 8);
    super::trap::catch(|| w64(addr, val)).is_some()
}

fn in_child_mmaps(mmaps: &HashMap<u64, u64>, addr: u64) -> bool {
    mmaps.iter().any(|(&base, &len)| addr >= base && addr < base.saturating_add(len))
}

fn unmap_child_mmaps(vm: &mut Vm, mmaps: &mut HashMap<u64, u64>) {
    for (base, len) in mmaps.drain() {
        unmap(vm, base, len);
    }
}

#[allow(static_mut_refs)]
fn cow_snapshot_mprotect(vm: &mut Vm, addr: u64, len: u64, mprot_orig: &mut HashMap<u64, i32>, child_mmaps: &HashMap<u64, u64>) {
    if !COW_ACTIVE.load(Ordering::Acquire) || len == 0 { return; }
    let start = addr & !4095;
    let end = addr.saturating_add(len).saturating_add(4095) & !4095;
    let mut p = start;
    while p < end {
        if !in_child_mmaps(child_mmaps, p) {
            let orig_prot = vm.proc().maps.iter().find(|m| m.0 <= p && p < m.1).map_or(5, |m| m.4);
            mprot_orig.entry(p).or_insert(orig_prot);
            unsafe {
                if let Some(st) = COW_STATE.as_mut() {
                    if !st.pages[..st.len].contains(&p) && st.len < st.data.len() {
                        let dst = st.data[st.len].as_mut_ptr();
                        if super::trap::catch(|| std::ptr::copy_nonoverlapping(p as usize as *const u8, dst, 4096)).is_some() {
                            st.pages[st.len] = p;
                            st.len += 1;
                        }
                    }
                }
            }
        }
        p = p.saturating_add(4096);
    }
}

#[allow(static_mut_refs)]
fn cow_arm(vm: &mut Vm, excl_lo: u64, excl_hi: u64, child_pages: &HashMap<u64, Vec<u8>>, child_mmaps: &HashMap<u64, u64>) -> bool {
    let Some(range_prot) = (unsafe { COW_RANGE_PROT }) else { return false };
    let mut raw: Vec<(u64, u64)> = Vec::new();
    for (a, n) in super::blocks::active_ranges() {
        if n > 0 { raw.push((a as u64, (a + n) as u64)); }
    }
    let stubs_lo = vm.proc().stubs & !4095;
    let stubs_hi = stubs_lo.saturating_add(0x4000);
    for m in &vm.proc().maps {
        if m.4 & 2 != 0 && m.1 > m.0 {
            let lo = m.0 & !4095;
            let hi = (m.1 + 4095) & !4095;
            if hi <= stubs_lo || lo >= stubs_hi {
                raw.push((lo, hi));
            }
        }
    }
    // Subtract caller stack slice (saved/restored directly) and child-owned private mmaps from COW ranges.
    let mut excls: Vec<(u64, u64)> = Vec::with_capacity(child_mmaps.len() + 1);
    excls.push((excl_lo & !4095, (excl_hi + 4095) & !4095));
    for (&base, &len) in child_mmaps {
        if len > 0 {
            excls.push((base & !4095, (base.saturating_add(len) + 4095) & !4095));
        }
    }
    let mut split: Vec<(u64, u64)> = raw;
    for (elo, ehi) in excls {
        if ehi <= elo { continue; }
        let mut next: Vec<(u64, u64)> = Vec::with_capacity(split.len() + 2);
        for (lo, hi) in split {
            if ehi <= lo || elo >= hi {
                next.push((lo, hi));
            } else {
                if lo < elo { next.push((lo, elo)); }
                if ehi < hi { next.push((ehi, hi)); }
            }
        }
        split = next;
    }
    split.sort_unstable_by_key(|r| r.0);
    let mut ranges: Vec<(u64, u64)> = Vec::with_capacity(split.len());
    for (lo, hi) in split {
        if let Some(last) = ranges.last_mut() {
            if lo <= last.1 { last.1 = last.1.max(hi); continue; }
        }
        ranges.push((lo, hi));
    }
    unsafe {
        let st = COW_STATE.get_or_insert_with(|| CowState {
            ranges: Vec::new(),
            pages: vec![0u64; COW_CAP],
            data: vec![[0u8; 4096]; COW_CAP],
            len: 0,
        });
        st.ranges = ranges;
        st.len = 0;
        // Apply any previously saved child private pages before arming RO.
        for (&page, bytes) in child_pages {
            if bytes.len() == 4096 && st.len < st.data.len() {
                let dst = st.data[st.len].as_mut_ptr();
                if super::trap::catch(|| std::ptr::copy_nonoverlapping(page as usize as *const u8, dst, 4096)).is_some() {
                    st.pages[st.len] = page;
                    st.len += 1;
                    let _ = range_prot(page as usize, 4096, 3);
                    let _ = super::trap::catch(|| std::ptr::copy_nonoverlapping(bytes.as_ptr(), page as usize as *mut u8, 4096));
                }
            }
        }
        for &(lo, hi) in &st.ranges {
            range_prot(lo as usize, (hi - lo) as usize, 1);
        }
        // Keep already-applied child private pages writable.
        for &page in &st.pages[..st.len] {
            range_prot(page as usize, 4096, 3);
        }
    }
    COW_ACTIVE.store(true, Ordering::Release);
    true
}

#[allow(static_mut_refs)]
fn cow_disarm(vm: &mut Vm, mut save_child: Option<&mut HashMap<u64, Vec<u8>>>, mprot_orig: &HashMap<u64, i32>) {
    COW_ACTIVE.store(false, Ordering::Release);
    let Some(range_prot) = (unsafe { COW_RANGE_PROT }) else { return };
    unsafe {
        let Some(st) = COW_STATE.as_mut() else { return };
        for &(lo, hi) in &st.ranges {
            range_prot(lo as usize, (hi - lo) as usize, 3);
        }
        for &page in mprot_orig.keys() {
            range_prot(page as usize, 4096, 3);
        }
        for i in 0..st.len {
            let page = st.pages[i];
            if let Some(ref mut cp) = save_child {
                let mut cur = vec![0u8; 4096];
                if super::trap::catch(|| std::ptr::copy_nonoverlapping(page as usize as *const u8, cur.as_mut_ptr(), 4096)).is_some() {
                    cp.insert(page, cur);
                }
            }
            let _ = super::trap::catch(|| std::ptr::copy_nonoverlapping(st.data[i].as_ptr(), page as usize as *mut u8, 4096));
        }
        st.len = 0;
        st.ranges.clear();
    }
    for (&page, &orig_prot) in mprot_orig {
        let host_prot = if orig_prot & 4 != 0 { orig_prot & !4 | 1 } else { orig_prot };
        vm.ext.files.fs.mprotect(page, 4096, host_prot);
        protect_maps(&mut vm.proc().maps, page, 4096, orig_prot);
        super::jit::invalidate(page, 4096);
    }
}

/// Child-private heap allocator backed by host `std::alloc`, completely outside `blocks`
/// so forked children never touch parent allocator state or trigger COW faults on their own allocations.
#[derive(Default)]
struct ChildAllocs {
    live: HashMap<u64, (usize, usize)>,
}
impl ChildAllocs {
    fn alloc(&mut self, size: u64, align: u64, zero: bool) -> u64 {
        if size > (1 << 30) || align > (1 << 20) { return 0; }
        let al = (align as usize).max(16).next_power_of_two();
        let sz = (size as usize).max(1);
        let Ok(layout) = std::alloc::Layout::from_size_align(sz, al) else { return 0 };
        let ptr = unsafe { if zero { std::alloc::alloc_zeroed(layout) } else { std::alloc::alloc(layout) } };
        if ptr.is_null() { return 0; }
        let u = ptr as usize as u64;
        self.live.insert(u, (sz, al));
        u
    }
    fn free(&mut self, p: u64) {
        if let Some((sz, al)) = self.live.remove(&p) {
            if let Ok(layout) = std::alloc::Layout::from_size_align(sz, al) {
                unsafe { std::alloc::dealloc(p as usize as *mut u8, layout); }
            }
        }
    }
    fn realloc(&mut self, p: u64, new_size: u64) -> u64 {
        if p == 0 { return self.alloc(new_size, 16, false); }
        if new_size == 0 { self.free(p); return 0; }
        if let Some(&(old_sz, al)) = self.live.get(&p) {
            let q = self.alloc(new_size, al as u64, false);
            if q != 0 {
                let k = old_sz.min(new_size as usize);
                unsafe { std::ptr::copy_nonoverlapping(p as usize as *const u8, q as usize as *mut u8, k); }
                self.free(p);
            }
            return q;
        }
        // Parent pointer: copy into child-private allocation without touching or freeing parent block.
        let q = self.alloc(new_size, 16, false);
        if q != 0 {
            let old_n = super::hle::g_size(p).map_or(0, |s| s.0).min(new_size) as usize;
            if old_n > 0 {
                let _ = super::trap::catch(|| unsafe { std::ptr::copy_nonoverlapping(p as usize as *const u8, q as usize as *mut u8, old_n); });
            }
        }
        q
    }
    fn usable_size(&self, p: u64) -> u64 {
        if p == 0 { return 0; }
        if let Some(&(sz, _)) = self.live.get(&p) { return sz as u64; }
        super::hle::g_size(p).map_or(0, |s| s.0)
    }
}
impl Drop for ChildAllocs {
    fn drop(&mut self) {
        for (p, (sz, al)) in self.live.drain() {
            if let Ok(layout) = std::alloc::Layout::from_size_align(sz, al) {
                unsafe { std::alloc::dealloc(p as usize as *mut u8, layout); }
            }
        }
    }
}

const EAGAIN: u64 = -11i64 as u64;
/// ns that a child may have, and all others wait
const LONG: u64 = 1_000_000_000;
/// So much of the stack above the child is put back
const STACK: u64 = 256 << 10;
/// Where bionic keeps the numbers of a thread: the child writes its own there
const SELF: u64 = 64;

/// What a child may do on the way to its program (or while running cooperatively as an `AppChild`).
fn harmless(nr: u64) -> bool {
    matches!(nr, 8..=10 | 17 | 19..=29 | 32..=38 | 43..=50 | 52..=57 | 59 | 61..=73 | 78..=83 | 85 | 86 | 88 | 90 | 91 | 95 | 98 | 99 | 101 | 113..=115 | 117..=126 | 132..=137 | 139..=141 | 144..=150 | 153..=157 | 159 | 160 | 163..=166 | 168 | 169 | 173..=177 | 179 | 198..=213 | 214..=216 | 222 | 226..=233 | 242 | 243 | 260 | 261 | 267 | 269 | 270 | 276 | 278 | 279 | 281 | 283 | 291 | 293 | 436 | 439)
}
fn diff_restore(vars: &[(u64, Vec<u8>)]) {
    for (at, want) in vars {
        let now = copy(*at, want.len() as u64);
        for (i, (a, b)) in want.chunks(8).zip(now.chunks(8)).enumerate() {
            if a != b { back(*at + i as u64 * 8, a); }
        }
    }
}
fn snapshot_vars(vars: &[(u64, Vec<u8>)]) -> Vec<(u64, Vec<u8>)> {
    vars.iter().map(|(at, b)| (*at, copy(*at, b.len() as u64))).collect()
}
fn copy(p: u64, n: u64) -> Vec<u8> { let mut v = vec![0u8; n as usize]; if super::trap::catch(|| unsafe { std::ptr::copy_nonoverlapping(p as usize as *const u8, v.as_mut_ptr(), n as usize) }).is_none() { v.clear(); } v }
fn back(p: u64, v: &[u8]) { unsafe { std::ptr::copy_nonoverlapping(v.as_ptr(), p as usize as *mut u8, v.len()); } }
/// The variables of the library that this address is in: where they are, and what is in them
fn variables(vm: &mut Vm, pc: u64) -> Vec<(u64, Vec<u8>)> {
    let l = &vm.proc().maps;
    let Some(name) = l.iter().find(|m| !m.2.is_empty() && !m.2.starts_with('[') && m.0 <= pc && pc < m.1).map(|m| m.2.clone()) else { return vec![] };
    // (what lies in an archive has its name and another offset)
    let Some(base) = l.iter().filter(|m| m.2 == name && m.0 <= pc && copy(m.0, 4) == b"\x7fELF").map(|m| m.0).max() else { return vec![] };
    let head = copy(base, 4096);
    let g = |o: usize, n: usize| head.get(o..o + n).map_or(0, |b| b.iter().rev().fold(0u64, |v, c| v << 8 | *c as u64));
    let base = if g(16, 2) == 2 { 0 } else { base };
    let mut v = vec![];
    for i in 0..g(56, 2) as usize {
        let p = g(32, 8) as usize + i * 56;
        // (what is only read once the library is there is none of them, and most of it is large)
        if g(p, 4) == 1 && g(p + 4, 4) & 2 != 0 { let (at, n) = (base + g(p + 16, 8), g(p + 40, 8)); if n < 32 << 20 { let b = copy(at, n); if !b.is_empty() { v.push((at, b)); } } }
    }
    v
}
/// A list of texts that ends with 0
pub(super) fn texts(mut p: u64) -> Vec<String> { let mut v = vec![]; if p == 0 { return v; } loop { let s = r64(p); if s == 0 { return v; } v.push(unsafe { cstr(s) }); p += 8; } }

/// What another program finds open: everything that was not marked to end then. An app passes on no more than the first three: which of its files Java has opened, and marks all of them, nobody has written down
fn open(vm: &mut Vm) -> exec::Has {
    let (ends, app) = (vm.proc().ends.clone(), vm.proc().exe.is_empty());
    let more = (3..if app { 3 } else { vm.ext.files.fds.len() as i32 }).filter(|i| !ends.contains(i)).filter_map(|i| Some((i, vm.ext.files.get(i).ok()?))).collect();
    let held = vm.ctx().map_or(0, |c| c.sigmask);
    exec::Has { f: [0, 1, 2].map(|i| vm.ext.files.get(i).ok()), more, deaf: super::signal::deaf(vm), held }
}

pub enum End { Program(Vec<String>, Vec<String>, String, exec::Has), Over(i32) }
enum Step { Done(End), Blocked(u64), Abort }

/// Per-child Linux `ptrace` tracee state (supports multi-thread attach, register access, and signal stops).
#[derive(Clone, Default)]
struct TraceState {
    /// Pending stop signal per attached tid (`Some(sig)` = unconsumed stop for wait4; `None` = running/consumed).
    traced: HashMap<u32, Option<u32>>,
    /// Last stop signal & fault/pc address per tid (for `PTRACE_GETSIGINFO`).
    last_sig: HashMap<u32, u32>,
    stop_addr: HashMap<u32, u64>,
    /// Signal passed to `PTRACE_CONT` / `PTRACE_DETACH` for the currently stopped tracee.
    resumed_sig: Option<u32>,
}

struct ActiveTracee<'a> {
    tid: u32,
    cpu: &'a mut super::cpu::Cpu,
    stack_lo: u64,
    p_stack: &'a mut [u8],
    p_vars: &'a mut [(u64, Vec<u8>)],
}

fn peek_tracee(addr: u64, active: Option<&ActiveTracee<'_>>) -> Option<u64> {
    if let Some(t) = active {
        if addr >= t.stack_lo && addr.saturating_add(8) <= t.stack_lo.saturating_add(t.p_stack.len() as u64) {
            let off = (addr - t.stack_lo) as usize;
            return Some(u64::from_le_bytes(t.p_stack[off..off + 8].try_into().unwrap()));
        }
        for (base, bytes) in t.p_vars.iter() {
            if addr >= *base && addr.saturating_add(8) <= base.saturating_add(bytes.len() as u64) {
                let off = (addr - *base) as usize;
                return Some(u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap()));
            }
        }
    }
    if let Some(v) = cow_peek_parent(addr) { return Some(v); }
    super::trap::catch(|| r64(addr))
}

fn poke_tracee(addr: u64, val: u64, active: Option<&mut ActiveTracee<'_>>) -> bool {
    if let Some(t) = active {
        if addr >= t.stack_lo && addr.saturating_add(8) <= t.stack_lo.saturating_add(t.p_stack.len() as u64) {
            let off = (addr - t.stack_lo) as usize;
            t.p_stack[off..off + 8].copy_from_slice(&val.to_le_bytes());
            return true;
        }
        for (base, bytes) in t.p_vars.iter_mut() {
            if addr >= *base && addr.saturating_add(8) <= base.saturating_add(bytes.len() as u64) {
                let off = (addr - *base) as usize;
                bytes[off..off + 8].copy_from_slice(&val.to_le_bytes());
                return true;
            }
        }
    }
    if COW_ACTIVE.load(Ordering::Acquire) { return cow_poke_parent(addr, val); }
    super::jit::invalidate(addr, 8);
    super::trap::catch(|| w64(addr, val)).is_some()
}

fn clear_tracer(vm: &mut Vm, tracer_pid: u32) {
    vm.proc().traced_tids.retain(|_, v| *v != tracer_pid);
}

fn is_parent_tid(vm: &Vm, ppid: u32, target: u32) -> bool {
    target == ppid || vm.threads.get(target as usize).and_then(|t| t.as_ref()).is_some_and(|t| !t.held)
}

/// Check whether a specific FD owned by an `AppChild` is actually readable/ready,
/// preventing spurious wakeups (and costly `hands::still()` + `cow_arm()` cycles) when
/// unrelated parent I/O bumps `vm.ext.files.news` while a child blocks on e.g. `inotify`.
fn child_fd_ready(fds: &[Option<Fd>], fd: i32, now: u64) -> Option<bool> {
    if fd < 0 { return None; }
    let Some(f) = fds.get(fd as usize).and_then(|x| x.as_ref()) else { return Some(true); };
    match &f.borrow().kind {
        FKind::Ear(e) => Some(!e.borrow().news.is_empty()),
        FKind::Chan(Some(q), _) => Some(!q.borrow().is_empty() || std::rc::Rc::strong_count(q) == 1),
        FKind::Event(v) => Some(*v > 0),
        FKind::Timer(at, _) => Some(*at != 0 && now >= *at),
        FKind::Epoll(v) => {
            let mut unknown = false;
            for w in v {
                let Some(wf) = w.of.upgrade() else { continue };
                let wb = wf.borrow();
                match &wb.kind {
                    FKind::Ear(e) => if !e.borrow().news.is_empty() { return Some(true); },
                    FKind::Chan(Some(q), _) => if !q.borrow().is_empty() || std::rc::Rc::strong_count(q) == 1 { return Some(true); },
                    FKind::Event(val) => if *val > 0 { return Some(true); },
                    FKind::Timer(at, _) => if *at != 0 && now >= *at { return Some(true); },
                    _ => unknown = true,
                }
            }
            if unknown { None } else { Some(false) }
        }
        _ => None,
    }
}

/// A cooperative thread running inside a forked `AppChild` process.
struct ChildThread {
    tid: u32,
    cpu: super::cpu::Cpu,
    pend: Pend,
    sigmask: u64,
    sigpend: u64,
    altstack: (u64, u64),
    clear_tid: u64,
    wake_at: u64,
    wait_io: bool,
    wait_fd: i32,
    seen_news: u64,
    wait_futex: u64,
    wait_ptrace: bool,
}

impl ChildThread {
    fn ready(&self, fds: &[Option<Fd>], now: u64, news: u64) -> bool {
        if self.wake_at == 0 || self.wake_at <= now || (self.sigpend & !self.sigmask != 0) {
            return true;
        }
        if self.wait_io {
            if let Some(r) = child_fd_ready(fds, self.wait_fd, now) {
                return r;
            }
            return self.seen_news != news;
        }
        false
    }
}

/// A forked child process of an Android app that blocked (e.g. pipe IPC, sleep, or ptrace monitor)
/// and runs cooperatively alongside the parent via stack/TLS/globals/FD context switching.
pub struct AppChild {
    pub pid: u32,
    pub ppid: u32,
    threads: Vec<ChildThread>,
    cwd: String,
    sigs: HashMap<u32, [u64; 4]>,
    ends: BTreeSet<i32>,
    fds: Vec<Option<Fd>>,
    own_addr: u64,
    own_bytes: Vec<u8>,
    stack_lo: u64,
    stack_bytes: Vec<u8>,
    vars: Vec<(u64, Vec<u8>)>,
    ctid_addr: u64,
    ctid_val: u32,
    over: Option<i32>,
    trace: TraceState,
    allocs: ChildAllocs,
    cow_pages: HashMap<u64, Vec<u8>>,
    mmaps: HashMap<u64, u64>,
}

pub fn fork(vm: &mut Vm, c: &mut Ctx, a: &[u64; 6]) -> NRes {
    // a program without a linker has a libc of its own, which keeps them elsewhere: with its variables, or on the stack
    let bionic = vm.proc().linker.0 != 0;
    let (mut own, mut numbers) = (0, vec![]);
    if bionic {
        let at = copy(c.cpu.tpidr.wrapping_add(8), 8);
        if at.is_empty() { return Ok(EAGAIN); }
        own = u64::from_ne_bytes(at.try_into().unwrap());
        numbers = copy(own, SELF);
        if numbers.is_empty() { return Ok(EAGAIN); }
    }
    // up to where the stack of this thread ends (keep up to 64 KiB headroom below sp for cooperative children)
    let (lo, hi) = if c.tid == vm.main_tid { vm.proc().stack } else if bionic { let (b, n) = (r64(own + 32), r64(own + 40)); (b, b.wrapping_add(n)) } else { (0, 0) };
    let sp = c.cpu.sp;
    let mut stack_lo = if sp >= lo && sp < hi {
        let want = sp.saturating_sub(65536).max(lo.saturating_add(4096)) & !4095;
        if want < sp && hi.saturating_sub(want) <= STACK { want } else { sp }
    } else {
        sp
    };
    let stack = if sp >= lo && sp < hi {
        let s = copy(stack_lo, (hi - stack_lo).min(STACK));
        if s.is_empty() { stack_lo = sp; copy(sp, (hi - sp).min(STACK)) } else { s }
    } else {
        copy(sp, 4096)
    };
    if stack.is_empty() { return Ok(EAGAIN); }
    // Halt all worker hands before snapshotting and running a forked child so no other thread
    // races on library `.data`/`.bss` or heap state while the child executes.
    if !crate::hands::still() { return Err(Trap::Yield); }
    // (a child of vfork has the memory of its parent, and what it does there stays: what it took from the heap and left there must fit what the C library knows of the heap)
    let apart = a[0] & 0x100 == 0;
    let allow_coop = apart && vm.proc().exe.is_empty();
    let mut vars = if apart && !allow_coop { variables(vm, c.cpu.pc) } else { vec![] };
    let mut fp = c.cpu.x[29];
    for _ in 0..if apart && !allow_coop { 8 } else { 0 } {
        if fp < stack_lo || fp + 16 > stack_lo + stack.len() as u64 { break; }
        for entry in variables(vm, r64(fp + 8)) {
            if !vars.iter().any(|x| x.0 == entry.0) { vars.push(entry); }
        }
        let next = r64(fp);
        if next <= fp { break; }
        fp = next;
    }
    let (cpu, mask, late, alt) = (c.cpu.clone(), c.sigmask, c.sigpend, c.altstack);
    let (old_wait, old_wake) = (vm.t().wait, vm.t().wake_at);
    let parent_who = vm.proc().who;
    let (cwd, sigs, ends, fds) = (vm.proc().cwd.clone(), vm.proc().sigs.clone(), vm.proc().ends.clone(), vm.ext.files.fds.clone());
    let pid = exec::number(vm);
    let ctid_addr = if a[0] & 0x100_0000 != 0 { a[4] } else { 0 };
    let word = if ctid_addr != 0 { let w = r32(ctid_addr); w32(ctid_addr, pid); Some(w) } else { None };
    let mut child_cpu = c.cpu.clone();
    if a[1] != 0 { child_cpu.sp = a[1]; }
    child_cpu.w(0, 0);
    child_cpu.pid = pid;
    child_cpu.tid = pid;
    vm.proc().who = Who { pid, of: parent_who.pid, group: parent_who.group, turned: 0, since: vm.host.now() };
    let mut over = None;
    let mut trace = TraceState::default();
    let mut allocs = ChildAllocs::default();
    let mut cow_pages: HashMap<u64, Vec<u8>> = HashMap::new();
    let mut mmaps: HashMap<u64, u64> = HashMap::new();
    let mut mprot_orig: HashMap<u64, i32> = HashMap::new();
    let mut threads = vec![ChildThread {
        tid: pid,
        cpu: child_cpu,
        pend: Pend::None,
        sigmask: c.sigmask,
        sigpend: 0,
        altstack: c.altstack,
        clear_tid: if a[0] & 0x20_0000 != 0 { a[4] } else { 0 },
        wake_at: 0,
        wait_io: false,
        wait_fd: -1,
        seen_news: vm.ext.files.news,
        wait_futex: 0,
        wait_ptrace: false,
    }];
    let cow_on = if allow_coop { cow_arm(vm, stack_lo, stack_lo + stack.len() as u64, &cow_pages, &mmaps) } else { false };
    let step = child_run(vm, &mut threads, pid, parent_who.pid, &mut over, &mut trace, &mut allocs, &mut mmaps, &mut mprot_orig, allow_coop, LONG, None);
    let step = match step { Step::Abort if over.is_some() => Step::Done(End::Over(over.unwrap())), s => s };
    if let Step::Blocked(_) = step {
        if allow_coop {
            if cow_on { cow_disarm(vm, Some(&mut cow_pages), &mprot_orig); }
            let child_own = if bionic { copy(own, SELF) } else { vec![] };
            let child_stack = copy(stack_lo, stack.len() as u64);
            let child_vars = snapshot_vars(&vars);
            let child_ctid_val = if ctid_addr != 0 { r32(ctid_addr) } else { 0 };
            let child_fds = std::mem::replace(&mut vm.ext.files.fds, fds);
            let child_cwd = std::mem::replace(&mut vm.proc().cwd, cwd);
            let child_sigs = std::mem::replace(&mut vm.proc().sigs, sigs);
            let child_ends = std::mem::replace(&mut vm.proc().ends, ends);
            vm.proc().who = parent_who;
            (c.cpu, c.sigmask, c.sigpend, c.altstack, c.pend) = (cpu, mask, late, alt, Pend::None);
            (vm.t().wait, vm.t().wake_at) = (old_wait, old_wake);
            if let Some(w) = word { w32(ctid_addr, w); }
            diff_restore(&vars);
            if bionic { back(own, &numbers); }
            back(stack_lo, &stack);
            if a[0] & 0x10_0000 != 0 && a[2] != 0 { w32(a[2], pid); }
            vm.proc().app_children.push(Box::new(AppChild {
                pid, ppid: parent_who.pid, threads,
                cwd: child_cwd, sigs: child_sigs, ends: child_ends, fds: child_fds,
                own_addr: if bionic { own } else { 0 }, own_bytes: child_own,
                stack_lo, stack_bytes: child_stack, vars: child_vars,
                ctid_addr, ctid_val: child_ctid_val, over, trace, allocs, cow_pages, mmaps,
            }));
            return Ok(pid as u64);
        }
    }
    if cow_on { cow_disarm(vm, None, &mprot_orig); }
    unmap_child_mmaps(vm, &mut mmaps);
    clear_tracer(vm, pid);
    // whatever it had open and nobody else has ends with it
    for f in std::mem::replace(&mut vm.ext.files.fds, fds).into_iter().flatten() { vm.ext.files.end(f, false); }
    vm.ext.files.stirred = true;
    vm.proc().who = parent_who;
    (vm.proc().cwd, vm.proc().sigs, vm.proc().ends) = (cwd, sigs, ends);
    (c.cpu, c.sigmask, c.sigpend, c.altstack, c.pend) = (cpu, mask, late, alt, Pend::None);
    (vm.t().wait, vm.t().wake_at) = (old_wait, old_wake);
    if let Some(w) = word { w32(ctid_addr, w); }
    diff_restore(&vars);
    if apart { if bionic { back(own, &numbers); } back(stack_lo, &stack); }
    let r = match step {
        Step::Done(End::Program(argv, env, dir, f)) => { let me = vm.proc().who; exec::launch(vm, Who { pid, of: me.pid, ..me }, argv, env, dir, f) }
        Step::Done(End::Over(k)) => { let of = me(vm); exec::over(vm, pid, of, k); Ok(()) }
        Step::Blocked(_) | Step::Abort => return Ok(EAGAIN),
    };
    if a[0] & 0x10_0000 != 0 && a[2] != 0 { w32(a[2], pid); }
    Ok(r.map_or(EAGAIN, |_| pid as u64))
}

/// Step any ready cooperative forked children of an Android app.
/// Returns ns until the next child wakes up (0 if work/IO happened and parent should run now).
pub fn tick(vm: &mut Vm) -> u64 {
    if vm.proc().app_children.is_empty() { return u64::MAX; }
    let now = vm.host.now();
    let news = vm.ext.files.news;
    let ready = vm.proc().app_children.iter().position(|q| {
        q.threads.iter().any(|t| t.ready(&q.fds, now, news))
    });
    let Some(idx) = ready else {
        return vm.proc().app_children.iter()
            .flat_map(|q| q.threads.iter())
            .map(|t| if t.wake_at == u64::MAX { u64::MAX } else { t.wake_at.saturating_sub(now) })
            .min().unwrap_or(u64::MAX);
    };
    if !crate::hands::still() { return 1_000_000; }
    let mut q = vm.proc().app_children.remove(idx);
    let old_cur = vm.cur;
    vm.cur = vm.thread(vm.main_tid) as *mut Thread;
    let (old_wait, old_wake) = (vm.t().wait, vm.t().wake_at);
    let p_who = vm.proc().who;
    let p_cwd = std::mem::replace(&mut vm.proc().cwd, std::mem::take(&mut q.cwd));
    let p_sigs = std::mem::replace(&mut vm.proc().sigs, std::mem::take(&mut q.sigs));
    let p_ends = std::mem::replace(&mut vm.proc().ends, std::mem::take(&mut q.ends));
    let p_fds = std::mem::replace(&mut vm.ext.files.fds, std::mem::take(&mut q.fds));
    let p_own = if q.own_addr != 0 { copy(q.own_addr, SELF) } else { vec![] };
    let mut p_stack = copy(q.stack_lo, q.stack_bytes.len() as u64);
    let mut p_vars = snapshot_vars(&q.vars);
    let p_ctid = if q.ctid_addr != 0 { Some(r32(q.ctid_addr)) } else { None };
    vm.proc().who = Who { pid: q.pid, of: q.ppid, group: p_who.group, turned: 0, since: now };
    diff_restore(&q.vars);
    if q.own_addr != 0 && !q.own_bytes.is_empty() { back(q.own_addr, &q.own_bytes); }
    if !q.stack_bytes.is_empty() { back(q.stack_lo, &q.stack_bytes); }
    if q.ctid_addr != 0 { w32(q.ctid_addr, q.ctid_val); }
    let mut mprot_orig: HashMap<u64, i32> = HashMap::new();
    let cow_on = cow_arm(vm, q.stack_lo, q.stack_lo + q.stack_bytes.len() as u64, &q.cow_pages, &q.mmaps);
    let step = child_run(vm, &mut q.threads, q.pid, q.ppid, &mut q.over, &mut q.trace, &mut q.allocs, &mut q.mmaps, &mut mprot_orig, true, 50_000_000, None);
    let _ = (&mut p_stack, &mut p_vars);
    let step = match step { Step::Abort if q.over.is_some() => Step::Done(End::Over(q.over.unwrap())), s => s };
    if cow_on {
        if matches!(step, Step::Blocked(_)) { cow_disarm(vm, Some(&mut q.cow_pages), &mprot_orig); } else { cow_disarm(vm, None, &mprot_orig); }
    }
    let news_after = vm.ext.files.news;
    let res = match step {
        Step::Blocked(wake_at) => {
            q.own_bytes = if q.own_addr != 0 { copy(q.own_addr, SELF) } else { vec![] };
            q.stack_bytes = copy(q.stack_lo, q.stack_bytes.len() as u64);
            q.vars = snapshot_vars(&q.vars);
            q.ctid_val = if q.ctid_addr != 0 { r32(q.ctid_addr) } else { 0 };
            q.fds = std::mem::replace(&mut vm.ext.files.fds, p_fds);
            q.cwd = std::mem::replace(&mut vm.proc().cwd, p_cwd);
            q.sigs = std::mem::replace(&mut vm.proc().sigs, p_sigs);
            q.ends = std::mem::replace(&mut vm.proc().ends, p_ends);
            vm.proc().who = p_who;
            diff_restore(&p_vars);
            if q.own_addr != 0 && !p_own.is_empty() { back(q.own_addr, &p_own); }
            if !p_stack.is_empty() { back(q.stack_lo, &p_stack); }
            if let Some(w) = p_ctid { w32(q.ctid_addr, w); }
            (vm.t().wait, vm.t().wake_at) = (old_wait, old_wake);
            vm.cur = old_cur;
            // Child writes/closes call `wake_io` while `old_wait` is saved; re-stir so parent wakes!
            if news_after != news { vm.ext.files.stirred = true; }
            vm.proc().app_children.push(q);
            if wake_at == 0 || news_after != news || vm.ext.files.stirred { 0 } else if wake_at == u64::MAX { u64::MAX } else { wake_at.saturating_sub(vm.host.now()).max(1_000_000) }
        }
        Step::Done(End::Program(argv, env, dir, has)) => {
            unmap_child_mmaps(vm, &mut q.mmaps);
            clear_tracer(vm, q.pid);
            for f in std::mem::replace(&mut vm.ext.files.fds, p_fds).into_iter().flatten() { vm.ext.files.end(f, false); }
            vm.ext.files.stirred = true;
            vm.proc().who = p_who;
            (vm.proc().cwd, vm.proc().sigs, vm.proc().ends) = (p_cwd, p_sigs, p_ends);
            diff_restore(&p_vars);
            if q.own_addr != 0 && !p_own.is_empty() { back(q.own_addr, &p_own); }
            if !p_stack.is_empty() { back(q.stack_lo, &p_stack); }
            if let Some(w) = p_ctid { w32(q.ctid_addr, w); }
            (vm.t().wait, vm.t().wake_at) = (old_wait, old_wake);
            vm.cur = old_cur;
            let _ = exec::launch(vm, Who { pid: q.pid, of: q.ppid, ..p_who }, argv, env, dir, has);
            0
        }
        Step::Done(End::Over(code)) => {
            unmap_child_mmaps(vm, &mut q.mmaps);
            clear_tracer(vm, q.pid);
            for f in std::mem::replace(&mut vm.ext.files.fds, p_fds).into_iter().flatten() { vm.ext.files.end(f, false); }
            vm.ext.files.stirred = true;
            vm.proc().who = p_who;
            (vm.proc().cwd, vm.proc().sigs, vm.proc().ends) = (p_cwd, p_sigs, p_ends);
            diff_restore(&p_vars);
            if q.own_addr != 0 && !p_own.is_empty() { back(q.own_addr, &p_own); }
            if !p_stack.is_empty() { back(q.stack_lo, &p_stack); }
            if let Some(w) = p_ctid { w32(q.ctid_addr, w); }
            (vm.t().wait, vm.t().wake_at) = (old_wait, old_wake);
            vm.cur = old_cur;
            exec::over(vm, q.pid, q.ppid, code);
            0
        }
        Step::Abort => {
            unmap_child_mmaps(vm, &mut q.mmaps);
            clear_tracer(vm, q.pid);
            for f in std::mem::replace(&mut vm.ext.files.fds, p_fds).into_iter().flatten() { vm.ext.files.end(f, false); }
            vm.ext.files.stirred = true;
            vm.proc().who = p_who;
            (vm.proc().cwd, vm.proc().sigs, vm.proc().ends) = (p_cwd, p_sigs, p_ends);
            diff_restore(&p_vars);
            if q.own_addr != 0 && !p_own.is_empty() { back(q.own_addr, &p_own); }
            if !p_stack.is_empty() { back(q.stack_lo, &p_stack); }
            if let Some(w) = p_ctid { w32(q.ctid_addr, w); }
            (vm.t().wait, vm.t().wake_at) = (old_wait, old_wake);
            vm.cur = old_cur;
            exec::over(vm, q.pid, q.ppid, -9);
            0
        }
    };
    res
}

/// Deliver a Linux `ptrace` signal-delivery stop to an attached `AppChild` tracer.
/// Returns:
/// - `None`: tracee is not traced, or tracer re-injected a non-zero signal (deliver normally via `signal::fault`).
/// - `Some(true)`: tracer intercepted the stop and resumed tracee with signal 0 (continue with updated `c.cpu`).
/// - `Some(false)`: other worker threads are active; caller should `Trap::Yield` and retry on next turn.
pub fn ptrace_stop(vm: &mut Vm, c: &mut Ctx, s: &Stop) -> Option<bool> {
    let (sig, addr) = match s {
        Stop::Brk(_) => (5u32, c.cpu.pc),
        Stop::Fault(a) => (11u32, *a),
        Stop::Undef(_) => (4u32, c.cpu.pc),
        _ => return None,
    };
    let tracee_tid = if c.tid == vm.main_tid { first() } else { c.tid };
    let tracer_pid = vm.proc().traced_tids.get(&tracee_tid).copied()?;
    let idx = vm.proc().app_children.iter().position(|q| q.pid == tracer_pid)?;
    if !crate::hands::still() { return Some(false); }
    let mut q = vm.proc().app_children.remove(idx);
    let now = vm.host.now();
    let news = vm.ext.files.news;
    let old_cur = vm.cur;
    vm.cur = vm.thread(vm.main_tid) as *mut Thread;
    let (old_wait, old_wake) = (vm.t().wait, vm.t().wake_at);
    let p_who = vm.proc().who;
    let p_cwd = std::mem::replace(&mut vm.proc().cwd, std::mem::take(&mut q.cwd));
    let p_sigs = std::mem::replace(&mut vm.proc().sigs, std::mem::take(&mut q.sigs));
    let p_ends = std::mem::replace(&mut vm.proc().ends, std::mem::take(&mut q.ends));
    let p_fds = std::mem::replace(&mut vm.ext.files.fds, std::mem::take(&mut q.fds));
    let p_own = if q.own_addr != 0 { copy(q.own_addr, SELF) } else { vec![] };
    let mut p_stack = copy(q.stack_lo, q.stack_bytes.len() as u64);
    let mut p_vars = snapshot_vars(&q.vars);
    let p_ctid = if q.ctid_addr != 0 { Some(r32(q.ctid_addr)) } else { None };
    vm.proc().who = Who { pid: q.pid, of: q.ppid, group: p_who.group, turned: 0, since: now };
    diff_restore(&q.vars);
    if q.own_addr != 0 && !q.own_bytes.is_empty() { back(q.own_addr, &q.own_bytes); }
    if !q.stack_bytes.is_empty() { back(q.stack_lo, &q.stack_bytes); }
    if q.ctid_addr != 0 { w32(q.ctid_addr, q.ctid_val); }
    q.trace.traced.insert(tracee_tid, Some(sig));
    q.trace.last_sig.insert(tracee_tid, sig);
    q.trace.stop_addr.insert(tracee_tid, addr);
    q.trace.resumed_sig = None;
    for t in &mut q.threads {
        if t.wait_ptrace {
            t.wait_ptrace = false;
            t.wake_at = 0;
        }
    }
    let mut mprot_orig: HashMap<u64, i32> = HashMap::new();
    let cow_on = cow_arm(vm, q.stack_lo, q.stack_lo + q.stack_bytes.len() as u64, &q.cow_pages, &q.mmaps);
    let step = {
        let mut active = ActiveTracee { tid: tracee_tid, cpu: &mut c.cpu, stack_lo: q.stack_lo, p_stack: &mut p_stack, p_vars: &mut p_vars };
        child_run(vm, &mut q.threads, q.pid, q.ppid, &mut q.over, &mut q.trace, &mut q.allocs, &mut q.mmaps, &mut mprot_orig, true, 50_000_000, Some(&mut active))
    };
    let step = match step { Step::Abort if q.over.is_some() => Step::Done(End::Over(q.over.unwrap())), s => s };
    if cow_on {
        if matches!(step, Step::Blocked(_)) { cow_disarm(vm, Some(&mut q.cow_pages), &mprot_orig); } else { cow_disarm(vm, None, &mprot_orig); }
    }
    let resumed_sig = q.trace.resumed_sig;
    let news_after = vm.ext.files.news;
    match step {
        Step::Blocked(_) => {
            q.own_bytes = if q.own_addr != 0 { copy(q.own_addr, SELF) } else { vec![] };
            q.stack_bytes = copy(q.stack_lo, q.stack_bytes.len() as u64);
            q.vars = snapshot_vars(&q.vars);
            q.ctid_val = if q.ctid_addr != 0 { r32(q.ctid_addr) } else { 0 };
            q.fds = std::mem::replace(&mut vm.ext.files.fds, p_fds);
            q.cwd = std::mem::replace(&mut vm.proc().cwd, p_cwd);
            q.sigs = std::mem::replace(&mut vm.proc().sigs, p_sigs);
            q.ends = std::mem::replace(&mut vm.proc().ends, p_ends);
            vm.proc().who = p_who;
            diff_restore(&p_vars);
            if q.own_addr != 0 && !p_own.is_empty() { back(q.own_addr, &p_own); }
            if !p_stack.is_empty() { back(q.stack_lo, &p_stack); }
            if let Some(w) = p_ctid { w32(q.ctid_addr, w); }
            (vm.t().wait, vm.t().wake_at) = (old_wait, old_wake);
            vm.cur = old_cur;
            if news_after != news { vm.ext.files.stirred = true; }
            vm.proc().app_children.push(q);
        }
        Step::Done(End::Program(argv, env, dir, has)) => {
            unmap_child_mmaps(vm, &mut q.mmaps);
            clear_tracer(vm, q.pid);
            for f in std::mem::replace(&mut vm.ext.files.fds, p_fds).into_iter().flatten() { vm.ext.files.end(f, false); }
            vm.ext.files.stirred = true;
            vm.proc().who = p_who;
            (vm.proc().cwd, vm.proc().sigs, vm.proc().ends) = (p_cwd, p_sigs, p_ends);
            diff_restore(&p_vars);
            if q.own_addr != 0 && !p_own.is_empty() { back(q.own_addr, &p_own); }
            if !p_stack.is_empty() { back(q.stack_lo, &p_stack); }
            if let Some(w) = p_ctid { w32(q.ctid_addr, w); }
            (vm.t().wait, vm.t().wake_at) = (old_wait, old_wake);
            vm.cur = old_cur;
            let _ = exec::launch(vm, Who { pid: q.pid, of: q.ppid, ..p_who }, argv, env, dir, has);
        }
        Step::Done(End::Over(code)) => {
            unmap_child_mmaps(vm, &mut q.mmaps);
            clear_tracer(vm, q.pid);
            for f in std::mem::replace(&mut vm.ext.files.fds, p_fds).into_iter().flatten() { vm.ext.files.end(f, false); }
            vm.ext.files.stirred = true;
            vm.proc().who = p_who;
            (vm.proc().cwd, vm.proc().sigs, vm.proc().ends) = (p_cwd, p_sigs, p_ends);
            diff_restore(&p_vars);
            if q.own_addr != 0 && !p_own.is_empty() { back(q.own_addr, &p_own); }
            if !p_stack.is_empty() { back(q.stack_lo, &p_stack); }
            if let Some(w) = p_ctid { w32(q.ctid_addr, w); }
            (vm.t().wait, vm.t().wake_at) = (old_wait, old_wake);
            vm.cur = old_cur;
            exec::over(vm, q.pid, q.ppid, code);
        }
        Step::Abort => {
            unmap_child_mmaps(vm, &mut q.mmaps);
            clear_tracer(vm, q.pid);
            for f in std::mem::replace(&mut vm.ext.files.fds, p_fds).into_iter().flatten() { vm.ext.files.end(f, false); }
            vm.ext.files.stirred = true;
            vm.proc().who = p_who;
            (vm.proc().cwd, vm.proc().sigs, vm.proc().ends) = (p_cwd, p_sigs, p_ends);
            diff_restore(&p_vars);
            if q.own_addr != 0 && !p_own.is_empty() { back(q.own_addr, &p_own); }
            if !p_stack.is_empty() { back(q.stack_lo, &p_stack); }
            if let Some(w) = p_ctid { w32(q.ctid_addr, w); }
            (vm.t().wait, vm.t().wake_at) = (old_wait, old_wake);
            vm.cur = old_cur;
            exec::over(vm, q.pid, q.ppid, -9);
        }
    }
    match resumed_sig {
        Some(0) => Some(true),
        _ => None,
    }
}

fn wake_child_futex(threads: &mut [ChildThread], addr: u64, n: u32) -> u64 {
    let mut k = 0u64;
    for t in threads.iter_mut() {
        if k < n as u64 && t.wait_futex == addr {
            t.wait_futex = 0;
            t.wake_at = 0;
            t.pend = Pend::Futex(true);
            k += 1;
        }
    }
    k
}

/// Intra-child futex(2) across threads of the same `AppChild` (avoids waking parent threads on COW addresses).
fn child_futex(vm: &mut Vm, threads: &mut [ChildThread], cur: usize, a: &[u64; 6]) -> Result<u64, (u64, u64)> {
    let (addr, op, val) = (a[0], a[1] as u32 & 0x7f, a[2] as u32);
    let now = vm.host.now();
    match op {
        0 | 9 => {
            match threads[cur].pend {
                Pend::Futex(true) => {
                    threads[cur].pend = Pend::None;
                    threads[cur].wait_futex = 0;
                    return Ok(0);
                }
                Pend::Futex(false) => {
                    if threads[cur].sigpend & !threads[cur].sigmask != 0 {
                        threads[cur].pend = Pend::None;
                        threads[cur].wait_futex = 0;
                        return Ok(-4i64 as u64);
                    }
                    threads[cur].pend = Pend::None;
                    threads[cur].wait_futex = 0;
                    return Ok(-110i64 as u64);
                }
                _ => {}
            }
            let cur_val = match super::trap::catch(|| r32(addr)) {
                Some(v) => v,
                None => return Ok(-14i64 as u64),
            };
            if cur_val != val {
                return Ok(-11i64 as u64);
            }
            let end = if a[3] == 0 {
                u64::MAX
            } else {
                let ns = span(a[3]);
                if op == 0 {
                    now.saturating_add(ns)
                } else if a[1] & 256 != 0 {
                    now.saturating_add(ns.saturating_sub(vm.host.wall_ms() as u64 * 1_000_000))
                } else {
                    ns
                }
            };
            if end <= now { return Ok(-110i64 as u64); }
            threads[cur].pend = Pend::Futex(false);
            Err((addr, end))
        }
        10 if a[5] as u32 != u32::MAX => Ok(wake_child_futex(threads, addr, u32::MAX)),
        1 | 10 => Ok(wake_child_futex(threads, addr, val)),
        3 | 4 => {
            if op == 4 && super::trap::catch(|| r32(addr)) != Some(a[5] as u32) {
                return Ok(-11i64 as u64);
            }
            let n = wake_child_futex(threads, addr, val);
            let mut k = 0u64;
            for t in threads.iter_mut() {
                if t.wait_futex == addr && k < a[3] {
                    t.wait_futex = a[4];
                    k += 1;
                }
            }
            Ok(n + if op == 4 { k } else { 0 })
        }
        5 => {
            let (to, how) = (a[4], a[5] as u32);
            if to & 3 != 0 { return Ok(-22i64 as u64); }
            if to == 0 { return Ok(-14i64 as u64); }
            let (x, y) = ((how << 8) as i32 >> 20, (how << 20) as i32 >> 20);
            let x = if how >> 31 != 0 { 1i32.wrapping_shl(x as u32) } else { x };
            let new = |v: i32| Some(match how >> 28 & 7 { 0 => x, 1 => v.wrapping_add(x), 2 => v | x, 3 => v & !x, 4 => v ^ x, _ => return None });
            let (w, all) = (unsafe { &*(to as usize as *const std::sync::atomic::AtomicI32) }, std::sync::atomic::Ordering::SeqCst);
            let Ok(was) = w.try_update(all, all, new) else { return Ok(-38i64 as u64) };
            let more = match how >> 24 & 15 { 0 => was == y, 1 => was != y, 2 => was < y, 3 => was <= y, 4 => was > y, 5 => was >= y, _ => return Ok(-38i64 as u64) };
            let n = wake_child_futex(threads, addr, val);
            Ok(n + if more { wake_child_futex(threads, to, a[3] as u32) } else { 0 })
        }
        6 | 7 | 8 | 13 => {
            const WAITS: u32 = 1 << 31;
            if addr & 3 != 0 { return Ok(-22i64 as u64); }
            let (w, all) = (unsafe { &*(addr as usize as *const std::sync::atomic::AtomicU32) }, std::sync::atomic::Ordering::SeqCst);
            let my_tid = threads[cur].tid;
            if op == 7 {
                w.store(0, all);
                wake_child_futex(threads, addr, 1);
                return Ok(0);
            }
            loop {
                let v = w.load(all);
                let who = v & 0x3fff_ffff;
                if who == 0 {
                    let more = threads.iter().any(|t| t.wait_futex == addr);
                    if w.compare_exchange(v, my_tid | if more { WAITS } else { 0 }, all, all).is_ok() { return Ok(0); }
                } else if op == 8 {
                    return Ok(-11i64 as u64);
                } else if who == my_tid {
                    return Ok(-35i64 as u64);
                } else if w.compare_exchange(v, v | WAITS, all, all).is_ok() {
                    break;
                }
            }
            let end = if a[3] == 0 {
                u64::MAX
            } else {
                let (ns, day) = (span(a[3]), vm.host.wall_ms() as u64 * 1_000_000);
                if op == 13 && a[1] & 256 == 0 || ns < day / 2 { ns } else { now + ns.saturating_sub(day) }
            };
            if now >= end { return Ok(-110i64 as u64); }
            Err((addr, end))
        }
        _ => Ok(-38i64 as u64),
    }
}

/// Goes on until there is a program, the child ends, or (if `allow_coop`) all child threads block/yield.
/// `over`: it has called exit with this.
fn child_run(vm: &mut Vm, threads: &mut Vec<ChildThread>, pid: u32, ppid: u32, over: &mut Option<i32>, trace: &mut TraceState, allocs: &mut ChildAllocs, mmaps: &mut HashMap<u64, u64>, mprot_orig: &mut HashMap<u64, i32>, allow_coop: bool, slice_ns: u64, mut active: Option<&mut ActiveTracee<'_>>) -> Step {
    struct ForkGuard;
    impl Drop for ForkGuard { fn drop(&mut self) { super::hle::IN_FORK_CHILD.store(false, std::sync::atomic::Ordering::Relaxed); } }
    super::hle::IN_FORK_CHILD.store(true, std::sync::atomic::Ordering::Relaxed);
    let _guard = ForkGuard;
    let t0 = vm.host.now();
    let [exit, flush] = ["exit", "fflush"].map(|n| vm.proc().fns.get(n).copied());
    if threads.is_empty() { return Step::Done(End::Over(over.unwrap_or(0))); }
    let mut rr = 0usize;
    let mut c = Ctx::new(threads[0].cpu.clone(), vm.main_tid);
    loop {
        if threads.is_empty() { return Step::Done(End::Over(over.unwrap_or(0))); }
        let now = vm.host.now();
        if now.saturating_sub(t0) > slice_ns {
            return if allow_coop { Step::Blocked(0) } else { Step::Abort };
        }
        let news = vm.ext.files.news;
        let len = threads.len();
        let Some(ti) = (0..len).map(|off| (rr + off) % len).find(|&i| threads[i].ready(&vm.ext.files.fds, now, news)) else {
            if !allow_coop { return Step::Abort; }
            let wake_at = threads.iter().map(|t| t.wake_at).min().unwrap_or(u64::MAX);
            return Step::Blocked(wake_at);
        };
        let cur_tid = threads[ti].tid;
        c.cpu = threads[ti].cpu.clone();
        c.pend = threads[ti].pend;
        c.sigmask = threads[ti].sigmask;
        c.sigpend = threads[ti].sigpend;
        c.altstack = threads[ti].altstack;
        // Ensure lock-free getpid(172)/gettid(178) fast paths in cpu::walk() return this child thread's PID/TID.
        c.cpu.pid = pid;
        c.cpu.tid = cur_tid;
        threads[ti].wake_at = 0;
        threads[ti].wait_io = false;
        threads[ti].wait_fd = -1;
        threads[ti].wait_ptrace = false;

        // exit would do what the app has left for its own end, to things that the app still needs. Only what was printed comes out
        if over.is_none() && exit == Some(c.cpu.pc) {
            *over = Some(c.cpu.x[0] as i32 & 255);
            let Some(fl) = flush else { return Step::Done(End::Over(over.unwrap())); };
            (c.cpu.x[0], c.cpu.x[30], c.cpu.pc) = (0, vm.proc().ret, fl);
        }
        // (one block after the other, to see that)
        let (s, _) = c.cpu.walk(100_000);
        // Save back updated register/signal state before handling Stop or switching threads.
        let save_back = |threads: &mut [ChildThread], ti: usize, c: &Ctx| {
            threads[ti].cpu = c.cpu.clone();
            threads[ti].pend = c.pend;
            threads[ti].sigmask = c.sigmask;
            threads[ti].sigpend = c.sigpend;
            threads[ti].altstack = c.altstack;
        };
        match s {
            Stop::Budget => {
                save_back(threads, ti, &c);
                rr = (ti + 1) % threads.len();
            }
            Stop::Svc => {
                let a = [c.cpu.x[0], c.cpu.x[1], c.cpu.x[2], c.cpu.x[3], c.cpu.x[4], c.cpu.x[5]];
                let nr = c.cpu.x[8];
                let mut thread_blocked = false;
                let mut thread_exited = false;
                let v = match nr {
                    94 => return Step::Done(End::Over(a[0] as i32 & 255)),
                    93 => {
                        let code = a[0] as i32 & 255;
                        let ctid = threads[ti].clear_tid;
                        if ctid != 0 {
                            let _ = super::trap::catch(|| w32(ctid, 0));
                            wake_child_futex(threads, ctid, 1);
                        }
                        threads.remove(ti);
                        if threads.is_empty() {
                            return Step::Done(End::Over(code));
                        }
                        rr = ti % threads.len();
                        thread_exited = true;
                        0
                    }
                    96 => {
                        threads[ti].clear_tid = a[0];
                        cur_tid as u64
                    }
                    172 | 157 => pid as u64,
                    178 => cur_tid as u64,
                    173 => ppid as u64,
                    98 => {
                        save_back(threads, ti, &c);
                        match child_futex(vm, threads, ti, &a) {
                            Ok(rv) => {
                                c.pend = threads[ti].pend;
                                rv
                            }
                            Err((faddr, wake_at)) => {
                                if !allow_coop { return Step::Abort; }
                                threads[ti].cpu.pc -= 4;
                                threads[ti].wait_futex = faddr;
                                threads[ti].wake_at = wake_at;
                                rr = (ti + 1) % threads.len();
                                thread_blocked = true;
                                0
                            }
                        }
                    }
                    220 => {
                        let (flags, stack, ptid, tls, ctid) = (a[0], a[1], a[2], a[3], a[4]);
                        if flags & 0x10000 != 0 && allow_coop {
                            let new_tid = exec::number(vm);
                            let mut ncpu = c.cpu.clone();
                            if stack != 0 { ncpu.sp = stack; }
                            ncpu.w(0, 0);
                            ncpu.pid = pid;
                            ncpu.tid = new_tid;
                            if flags & 0x80000 != 0 { ncpu.tpidr = tls; }
                            if flags & 0x10_0000 != 0 && ptid != 0 { let _ = super::trap::catch(|| w32(ptid, new_tid)); }
                            if flags & 0x100_0000 != 0 && ctid != 0 { let _ = super::trap::catch(|| w32(ctid, new_tid)); }
                            threads.push(ChildThread {
                                tid: new_tid,
                                cpu: ncpu,
                                pend: Pend::None,
                                sigmask: c.sigmask,
                                sigpend: 0,
                                altstack: (0, 0),
                                clear_tid: if flags & 0x20_0000 != 0 { ctid } else { 0 },
                                wake_at: 0,
                                wait_io: false,
                                wait_fd: -1,
                                seen_news: vm.ext.files.news,
                                wait_futex: 0,
                                wait_ptrace: false,
                            });
                            if super::trace::enabled() {
                                vm.log(5, "fork-child", &format!("child(pid={pid}) clone_thread(flags=0x{flags:x}, stack=0x{stack:x}) -> tid={new_tid}"));
                            }
                            new_tid as u64
                        } else if allow_coop {
                            if super::trace::enabled() {
                                vm.log(5, "fork-child", &format!("child(pid={pid}) nested fork(flags=0x{flags:x}) -> -EAGAIN"));
                            }
                            EAGAIN
                        } else {
                            vm.log(5, "fork-child", &format!("a child without a program wants system call 220 (a0=0x{:x}, a1=0x{:x}, a2=0x{:x}): there is no process for it", a[0], a[1], a[2]));
                            return Step::Abort;
                        }
                    }
                    // Linux ptrace(2) semantics for self-attaching child monitors (parent + sibling TIDs)
                    117 => {
                        let (req, target) = (a[0], a[1] as u32);
                        // PTRACE_TRACEME (0) asks the parent to trace this child; abort so fork() fails cleanly with EAGAIN.
                        if req == 0 { return Step::Abort; }
                        let rv: i64 = match req {
                            16 => { // PTRACE_ATTACH
                                if is_parent_tid(vm, ppid, target) && vm.proc().traced_tids.get(&target).is_none_or(|&t| t == pid) {
                                    trace.traced.insert(target, Some(19));
                                    trace.last_sig.insert(target, 19);
                                    vm.proc().traced_tids.insert(target, pid);
                                    0
                                } else { -1 }
                            }
                            0x4206 => { // PTRACE_SEIZE
                                if is_parent_tid(vm, ppid, target) && vm.proc().traced_tids.get(&target).is_none_or(|&t| t == pid) {
                                    trace.traced.insert(target, None);
                                    vm.proc().traced_tids.insert(target, pid);
                                    0
                                } else { -1 }
                            }
                            17 => { // PTRACE_DETACH
                                if trace.traced.remove(&target).is_some() {
                                    if vm.proc().traced_tids.get(&target) == Some(&pid) { vm.proc().traced_tids.remove(&target); }
                                    if active.as_ref().is_some_and(|t| t.tid == target) {
                                        trace.resumed_sig = Some(a[3] as u32);
                                    }
                                    0
                                } else { -3 }
                            }
                            7 | 24 => { // PTRACE_CONT / PTRACE_SYSCALL
                                if let Some(st) = trace.traced.get_mut(&target) {
                                    *st = None;
                                    if active.as_ref().is_some_and(|t| t.tid == target) {
                                        trace.resumed_sig = Some(a[3] as u32);
                                    }
                                    0
                                } else { -3 }
                            }
                            0x4207 => { // PTRACE_INTERRUPT
                                if let Some(st) = trace.traced.get_mut(&target) { *st = Some(19); 0 } else { -3 }
                            }
                            1 | 2 => { // PTRACE_PEEKTEXT / PTRACE_PEEKDATA
                                if trace.traced.contains_key(&target) && a[2] >= 4096 && a[3] >= 4096 {
                                    match peek_tracee(a[2], active.as_deref()) {
                                        Some(val) => { w64(a[3], val); 0 }
                                        None => -5,
                                    }
                                } else { -3 }
                            }
                            4 | 5 => { // PTRACE_POKETEXT / PTRACE_POKEDATA
                                if trace.traced.contains_key(&target) && a[2] >= 4096 {
                                    if poke_tracee(a[2], a[3], active.as_deref_mut()) { 0 } else { -5 }
                                } else { -3 }
                            }
                            0x4200 => if trace.traced.contains_key(&target) { 0 } else { -3 }, // PTRACE_SETOPTIONS
                            0x4201 => { if a[3] >= 4096 { w64(a[3], 0); } 0 } // PTRACE_GETEVENTMSG
                            0x4202 => { // PTRACE_GETSIGINFO
                                if a[3] >= 4096 {
                                    let sig = trace.last_sig.get(&target).copied().unwrap_or(19);
                                    let addr = trace.stop_addr.get(&target).copied().unwrap_or(0);
                                    sl(a[3], 128).fill(0);
                                    w32(a[3], sig);
                                    w32(a[3] + 8, 1);
                                    w64(a[3] + 16, addr);
                                }
                                0
                            }
                            0x4204 => { // PTRACE_GETREGSET
                                if !trace.traced.contains_key(&target) {
                                    -3
                                } else if a[3] < 4096 {
                                    -14
                                } else {
                                    let nt = a[2];
                                    let base = r64(a[3]);
                                    let len = r64(a[3] + 8) as usize;
                                    let cpu_opt: Option<&super::cpu::Cpu> = if let Some(t) = active.as_deref().filter(|t| t.tid == target) {
                                        Some(&*t.cpu)
                                    } else {
                                        let lookup = if target == ppid { vm.main_tid } else { target };
                                        vm.proc().ctx.get(&lookup).map(|ctx| &ctx.cpu)
                                    };
                                    if let Some(tcpu) = cpu_opt {
                                        if nt == 1 { // NT_PRSTATUS -> struct user_pt_regs (272 bytes)
                                            let mut buf = [0u8; 272];
                                            for i in 0..31 { buf[i * 8..i * 8 + 8].copy_from_slice(&tcpu.x[i].to_le_bytes()); }
                                            buf[248..256].copy_from_slice(&tcpu.sp.to_le_bytes());
                                            buf[256..264].copy_from_slice(&tcpu.pc.to_le_bytes());
                                            buf[264..272].copy_from_slice(&(tcpu.nzcv() as u64).to_le_bytes());
                                            let n = len.min(272);
                                            if base >= 4096 && n > 0 { sl(base, n as u64).copy_from_slice(&buf[..n]); }
                                            w64(a[3] + 8, n as u64);
                                            0
                                        } else if nt == 2 { // NT_PRFPREG -> struct user_fpsimd_state (528 bytes)
                                            let mut buf = [0u8; 528];
                                            for i in 0..32 {
                                                buf[i * 16..i * 16 + 8].copy_from_slice(&tcpu.v[i][0].to_le_bytes());
                                                buf[i * 16 + 8..i * 16 + 16].copy_from_slice(&tcpu.v[i][1].to_le_bytes());
                                            }
                                            buf[512..516].copy_from_slice(&tcpu.fpsr.to_le_bytes());
                                            buf[516..520].copy_from_slice(&tcpu.fpcr.to_le_bytes());
                                            let n = len.min(528);
                                            if base >= 4096 && n > 0 { sl(base, n as u64).copy_from_slice(&buf[..n]); }
                                            w64(a[3] + 8, n as u64);
                                            0
                                        } else { -22 }
                                    } else { -3 }
                                }
                            }
                            0x4205 => { // PTRACE_SETREGSET
                                if !trace.traced.contains_key(&target) {
                                    -3
                                } else if a[3] < 4096 {
                                    -14
                                } else {
                                    let nt = a[2];
                                    let base = r64(a[3]);
                                    let len = r64(a[3] + 8) as usize;
                                    let cpu_opt: Option<&mut super::cpu::Cpu> = if let Some(t) = active.as_deref_mut().filter(|t| t.tid == target) {
                                        Some(&mut *t.cpu)
                                    } else {
                                        let lookup = if target == ppid { vm.main_tid } else { target };
                                        vm.proc().ctx.get_mut(&lookup).map(|ctx| &mut ctx.cpu)
                                    };
                                    if let Some(tcpu) = cpu_opt {
                                        if nt == 1 && base >= 4096 {
                                            let n = len.min(272);
                                            let src = sl(base, n as u64);
                                            for i in 0..31 {
                                                if i * 8 + 8 <= n { tcpu.x[i] = u64::from_le_bytes(src[i * 8..i * 8 + 8].try_into().unwrap()); }
                                            }
                                            if 256 <= n { tcpu.sp = u64::from_le_bytes(src[248..256].try_into().unwrap()); }
                                            if 264 <= n { tcpu.pc = u64::from_le_bytes(src[256..264].try_into().unwrap()); }
                                            if 272 <= n { tcpu.set_nzcv(u64::from_le_bytes(src[264..272].try_into().unwrap()) as u32); }
                                            0
                                        } else if nt == 2 && base >= 4096 {
                                            let n = len.min(528);
                                            let src = sl(base, n as u64);
                                            for i in 0..32 {
                                                if i * 16 + 16 <= n {
                                                    tcpu.v[i][0] = u64::from_le_bytes(src[i * 16..i * 16 + 8].try_into().unwrap());
                                                    tcpu.v[i][1] = u64::from_le_bytes(src[i * 16 + 8..i * 16 + 16].try_into().unwrap());
                                                }
                                            }
                                            if 516 <= n { tcpu.fpsr = u32::from_le_bytes(src[512..516].try_into().unwrap()); }
                                            if 520 <= n { tcpu.fpcr = u32::from_le_bytes(src[516..520].try_into().unwrap()); }
                                            0
                                        } else { -22 }
                                    } else { -3 }
                                }
                            }
                            _ => 0,
                        };
                        if super::trace::enabled() {
                            vm.log(5, "fork-child", &format!("child(pid={pid}) ptrace(req=0x{req:x}, pid={target}, a2=0x{:x}, a3=0x{:x}) -> {rv}", a[2], a[3]));
                        }
                        rv as u64
                    }
                    // wait4 on ptrace-attached tracees (standard Linux ptrace stop delivery)
                    260 if !trace.traced.is_empty() && (a[0] as i32 == -1 || trace.traced.contains_key(&(a[0] as u32))) => {
                        let (who, opts) = (a[0] as i32, a[2]);
                        let hit = if who == -1 {
                            trace.traced.iter().find_map(|(&tid, &st)| st.map(|sig| (tid, sig)))
                        } else {
                            trace.traced.get(&(who as u32)).and_then(|&st| st.map(|sig| (who as u32, sig)))
                        };
                        let rv = if let Some((tid, sig)) = hit {
                            trace.traced.insert(tid, None);
                            trace.last_sig.insert(tid, sig);
                            if a[1] != 0 { w32(a[1], (sig << 8) | 0x7f); } // WIFSTOPPED, WSTOPSIG = sig
                            if a[3] != 0 { sl(a[3], 144).fill(0); }
                            tid as u64
                        } else if opts & NOHANG != 0 {
                            0
                        } else if allow_coop {
                            if super::trace::enabled() {
                                vm.log(5, "fork-child", &format!("child(pid={pid}) wait4(who={who}, opts=0x{opts:x}) -> block"));
                            }
                            c.cpu.pc -= 4;
                            save_back(threads, ti, &c);
                            threads[ti].wake_at = u64::MAX;
                            threads[ti].wait_ptrace = true;
                            rr = (ti + 1) % threads.len();
                            thread_blocked = true;
                            0
                        } else {
                            ECHILD
                        };
                        if !thread_blocked && super::trace::enabled() {
                            vm.log(5, "fork-child", &format!("child(pid={pid}) wait4(who={who}, opts=0x{opts:x}) -> {}", rv as i64));
                        }
                        rv
                    }
                    // signals from child (to self, parent/sibling threads, or unknown pids)
                    nr @ (129..=131 | 240) => {
                        let target = if nr == 131 || nr == 240 { a[1] as u32 } else { a[0] as u32 };
                        let to_self = target == pid || threads.iter().any(|t| t.tid == target)
                            || ((nr == 131 || nr == 240) && a[0] as u32 == pid);
                        let k = a[if nr < 131 { 1 } else { 2 }] as i32;
                        if to_self {
                            if super::trace::enabled() {
                                super::proc::trace_event(vm, &mut c, "child_signal", format!("nr={nr}, pid={pid}, tid={cur_tid}, sig={k}"), 0);
                                if matches!(k, 6 | 9 | 15) { super::proc::dump_trace(vm, &mut c, &format!("child signal {k}")); }
                            }
                            if k == 0 { 0 } else if matches!(k, 6 | 9 | 15) { return Step::Done(End::Over(-k)); } else { return Step::Abort; }
                        } else if is_parent_tid(vm, ppid, target) {
                            if super::trace::enabled() {
                                vm.log(5, "fork-child", &format!("child(pid={pid}) signal nr={nr} target={target} sig={k}"));
                            }
                            if k == 0 {
                                0
                            } else if matches!(k, 6 | 9 | 15) {
                                super::proc::dump_trace(vm, &mut c, &format!("child killed parent target={target} sig={k}"));
                                vm.proc().fell = k;
                                return Step::Abort;
                            } else {
                                if k == 19 { if let Some(st) = trace.traced.get_mut(&target) { *st = Some(19); } }
                                0
                            }
                        } else {
                            if super::trace::enabled() {
                                vm.log(5, "fork-child", &format!("child(pid={pid}) signal nr={nr} target={target} sig={k} -> -ESRCH"));
                            }
                            -3i64 as u64
                        }
                    }
                    // the names of threads and the like belong to the parent, and so do its timers
                    103 | 167 => 0,
                    221 => {
                        let Some((path, mut argv, env, dir)) = super::trap::catch(|| (unsafe { cstr(a[0]) }, texts(a[1]), texts(a[2]), vm.proc().cwd.clone())) else { return Step::Abort; };
                        match exec::able(vm, &path, &dir) {
                            Err(e) => { vm.log(3, "exec", &format!("{path}: error {e}")); -(e as i64) as u64 }
                            Ok(()) => { let path = if path.contains('/') { path } else { format!("./{path}") }; if argv.is_empty() { argv.push(path); } else { argv[0] = path; } return Step::Done(End::Program(argv, env, dir, open(vm))); }
                        }
                    }
                    nr if harmless(nr) => {
                        if nr == 226 && a[2] & 2 != 0 {
                            cow_snapshot_mprotect(vm, a[0], a[1], mprot_orig, mmaps);
                        }
                        if nr == 215 && mmaps.remove(&a[0]).is_none() && !in_child_mmaps(mmaps, a[0]) {
                            // Never unmap parent VMAs from inside a forked child.
                            0
                        } else {
                            let res = kernel(vm, &mut c, nr, a);
                            if super::trace::enabled() {
                                let msg = match &res { Ok(v) => format!("ok={}", *v as i64), Err(Trap::Block(w)) => format!("block={w:?}"), Err(Trap::Yield) => "yield".into(), Err(_) => "trap".into() };
                                let extra = if matches!(nr, 27 | 56) && a[1] >= 4096 {
                                    super::trap::catch(|| unsafe { cstr(a[1]) }).map_or(String::new(), |p| format!(" path=\"{p}\""))
                                } else {
                                    String::new()
                                };
                                vm.log(5, "fork-child", &format!("child(pid={pid}, tid={cur_tid}) svc nr={nr} a0=0x{:x} a1=0x{:x} a2=0x{:x}{extra} -> {msg}", a[0], a[1], a[2]));
                            }
                            match res {
                                Ok(v) => {
                                    if nr == 222 && (v as i64) > 0 {
                                        let actual = vm.proc().maps.iter()
                                            .find(|m| m.0 <= v && v < m.1)
                                            .map_or(up(a[1]), |m| m.1.saturating_sub(v));
                                        if actual > 0 { mmaps.insert(v, actual); }
                                    }
                                    c.pend = Pend::None; note(vm.proc(), nr, &a, v); v
                                }
                                Err(Trap::Block(w)) if allow_coop => {
                                    c.cpu.pc -= 4;
                                    save_back(threads, ti, &c);
                                    threads[ti].wake_at = match w { Wait::Sleep | Wait::Io(_, _) | Wait::Futex(_) => vm.t().wake_at, _ => u64::MAX };
                                    threads[ti].wait_io = matches!(w, Wait::Io(_, _));
                                    threads[ti].wait_fd = match w {
                                        Wait::Io(fd, _) if fd >= 0 => fd,
                                        Wait::Io(_, _) if matches!(nr, 22 | 63 | 67 | 207 | 212) => a[0] as i32,
                                        _ => -1,
                                    };
                                    threads[ti].seen_news = vm.ext.files.news;
                                    rr = (ti + 1) % threads.len();
                                    thread_blocked = true;
                                    0
                                }
                                Err(Trap::Yield) if allow_coop => {
                                    c.cpu.pc -= 4;
                                    save_back(threads, ti, &c);
                                    threads[ti].wake_at = 0;
                                    rr = (ti + 1) % threads.len();
                                    thread_blocked = true;
                                    0
                                }
                                Err(_) => return Step::Abort,
                            }
                        }
                    }
                    nr => { vm.log(5, "fork-child", &format!("a child without a program wants system call {nr} (a0=0x{:x}, a1=0x{:x}, a2=0x{:x}): there is no process for it", a[0], a[1], a[2])); return Step::Abort; }
                };
                if !thread_blocked && !thread_exited {
                    c.cpu.w(0, v);
                    save_back(threads, ti, &c);
                }
            }
            Stop::Hle(0) => return if let Some(k) = *over { Step::Done(End::Over(k)) } else { Step::Abort },
            Stop::Hle(n) => {
                let hname = super::hle::name(n);
                let v = match hname {
                    "malloc" => allocs.alloc(c.cpu.x[0], 16, false),
                    "calloc" => match c.cpu.x[0].checked_mul(c.cpu.x[1]) { Some(sz) => allocs.alloc(sz, 16, true), None => 0 },
                    "free" => { allocs.free(c.cpu.x[0]); 0 }
                    "realloc" => allocs.realloc(c.cpu.x[0], c.cpu.x[1]),
                    "reallocarray" => match c.cpu.x[1].checked_mul(c.cpu.x[2]) { Some(sz) => allocs.realloc(c.cpu.x[0], sz), None => 0 },
                    "memalign" => allocs.alloc(c.cpu.x[1], c.cpu.x[0], false),
                    "aligned_alloc" => if c.cpu.x[0].is_power_of_two() { allocs.alloc(c.cpu.x[1], c.cpu.x[0], false) } else { 0 },
                    "posix_memalign" => {
                        let (out, al, sz) = (c.cpu.x[0], c.cpu.x[1], c.cpu.x[2]);
                        if !al.is_power_of_two() || al < 8 { 22 } else {
                            let p = allocs.alloc(sz, al, false);
                            if p == 0 { 12 } else { if out >= 4096 { w64(out, p); } 0 }
                        }
                    }
                    "valloc" => allocs.alloc(c.cpu.x[0], 4096, false),
                    "pvalloc" => allocs.alloc(c.cpu.x[0].saturating_add(4095) & !4095, 4096, false),
                    "malloc_usable_size" => allocs.usable_size(c.cpu.x[0]),
                    _ => {
                        let f = super::hle::get(n);
                        let Some(res) = super::trap::catch(|| f(vm, &mut c)) else { return Step::Abort; };
                        let Ok(v) = res else { return Step::Abort; };
                        v
                    }
                };
                c.cpu.w(0, v);
                c.cpu.pc = c.cpu.x[30];
                if c.tail != 0 { c.cpu.x[30] = c.tail; c.tail = 0; }
                save_back(threads, ti, &c);
            }
            s => {
                if super::signal::fault(vm, &mut c, &s).is_some() {
                    save_back(threads, ti, &c);
                    continue;
                }
                let sig = match s { Stop::Undef(_) => -4, Stop::Brk(_) => -5, _ => -11 };
                let r = report(vm, &mut c, &s);
                vm.log(5, "native", &format!("a child fell before it had a program: {r}"));
                return Step::Done(End::Over(sig));
            }
        }
    }
}

// ---- a program with a process of its own ----
// Nobody else is there, so what fork makes of it are several tasks that take turns at the same addresses: one of them is here, and what the others have in their memory
// lies aside. Whoever waits, or computes for long, gives its place to one that can go on. A child that becomes another program gets a process of its own and leaves its
// place, so most of them are short: a shell makes one for each program that it starts and for each pair of brackets. A child may have threads of its own: they stand
// still while it is not here.

/// What a program has mapped: up to where, its rights, and what kind it is
pub type Areas = BTreeMap<u64, (u64, i32, u8)>;
/// Others see what is written there; behind it is a file
const SHARED: u8 = 1;
const FILE: u8 = 2;
const PAGE: u64 = 4096;
/// The number of the program itself, before it had children
static FIRST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(4321);
pub fn first() -> u32 { FIRST.load(std::sync::atomic::Ordering::Relaxed) }
/// A program begins, in a process of its own: it has the number that whoever has started it knows
pub fn begin(vm: &mut Vm, pid: u32, of: u32) { FIRST.store(pid, std::sync::atomic::Ordering::Relaxed); let p = vm.proc(); (p.who, p.from) = (Who::default(), of); }
/// So long somebody may compute while others could go on, in ns
const TURN: u64 = 50_000_000;
/// It can go on at once
const NOW: u64 = u64::MAX;

#[derive(Clone, Copy)]
pub struct Who { pub pid: u32, /* whose child, and in which group */ pub of: u32, pub group: u32, /* the program that it has become: it waits for its end */ pub turned: u32, /* since when it is here */ since: u64 }
impl Default for Who { fn default() -> Who { Who { pid: first(), of: 1, group: first(), turned: 0, since: 0 } } }
/// One that is not here
pub struct Task {
    who: Who, cpu: super::cpu::Cpu, pend: Pend, held: Vec<(u64, Pend)>, mask: u64, old: Option<u64>, late: u64, alt: (u64, u64), /* what for and until when it waits */ wait: (Wait, u64),
    /// Its other threads: number, state, and the same of each
    more: Vec<(u32, Box<Ctx>, (Wait, u64))>,
    /// When it goes on by itself, how much had happened when it began to wait (or NOW), and whether what happens to files is no news for it
    wake: u64, seen: u64, waits: bool,
    cwd: String, sigs: HashMap<u32, [u64; 4]>, fds: Vec<Option<Fd>>, ends: BTreeSet<i32>, areas: Areas,
    /// Its memory: from where to where, with which rights, and the pages that have something in them
    live: Vec<(u64, u64, i32)>, at: Vec<u64>, was: Vec<u8>,
}
fn up(n: u64) -> u64 { n.saturating_add(PAGE - 1) & !(PAGE - 1) }
/// What the list has between `a` and `b`, the last one first
fn parts(l: &Areas, a: u64, b: u64) -> Vec<(u64, u64, i32, u8)> { l.range(..b).rev().take_while(|x| x.1.0 > a).map(|(f, x)| ((*f).max(a), x.0.min(b), x.1, x.2)).collect() }
/// Takes that out of it
fn cut(l: &mut Areas, a: u64, b: u64) -> Vec<(u64, u64, i32, u8)> {
    let v = parts(l, a, b);
    let whole: Vec<u64> = l.range(..b).rev().take_while(|x| x.1.0 > a).map(|x| *x.0).collect();
    for f in whole { let (t, p, k) = l.remove(&f).unwrap(); if f < a { l.insert(f, (a, p, k)); } if t > b { l.insert(b, (t, p, k)); } }
    v
}
/// What the list does not have of these
fn rest(l: &Areas, v: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    let mut r = vec![];
    for (mut a, b) in v { for (f, t, ..) in parts(l, a, b).into_iter().rev() { if f > a { r.push((a, f)); } a = t; } if a < b { r.push((a, b)); } }
    r
}
fn empty(p: u64) -> bool { unsafe { &*(p as usize as *const [u64; PAGE as usize / 8]) }.iter().fold(0, |a, x| a | x) == 0 }
/// Somebody has mapped this
pub fn mapped(vm: &mut Vm, a: u64, n: u64, prot: i32, shared: bool, file: bool) {
    let p = vm.proc();
    if p.exe.is_empty() { return; }
    cut(&mut p.areas, a, a + up(n));
    p.areas.insert(a, (a + up(n), prot, if shared { SHARED } else { 0 } | if file { FILE } else { 0 }));
}
/// munmap. What another one still has there stays
pub fn unmap(vm: &mut Vm, a: u64, n: u64) {
    let p = vm.proc();
    super::proc::cut(&mut p.maps, a, n);
    let mut v = vec![(a, a + up(n))];
    if !p.exe.is_empty() { cut(&mut p.areas, a, a + up(n)); for q in &p.aside { v = rest(&q.areas, v); } }
    for (f, t) in v { vm.ext.files.fs.munmap(f, (t - f) as usize); }
}
pub fn protect(vm: &mut Vm, a: u64, n: u64, prot: i32) {
    let p = vm.proc();
    if !p.exe.is_empty() { for (f, t, _, k) in cut(&mut p.areas, a, a + up(n)) { p.areas.insert(f, (t, prot, k)); } }
    vm.ext.files.fs.mprotect(a, n as usize, prot);
}
/// Which descriptors end when it becomes another program. `v`: what the system call has answered
pub fn note(p: &mut Proc, nr: u64, a: &[u64; 6], v: u64) {
    if v as i64 >= 0 && matches!(nr, 19 | 20 | 23..=26 | 56 | 57 | 59 | 85 | 198 | 199 | 242 | 279) {
        let on = |f: u64| f & 0o2000000 != 0;
        let mut set = |n: u64, e: bool| if e { p.ends.insert(n as i32); } else { p.ends.remove(&(n as i32)); };
        match nr {
            19 | 85 | 198 => set(v, on(a[1])), 20 | 26 => set(v, on(a[0])), 23 => set(v, false), 24 | 56 => set(v, on(a[2])), 242 => set(v, on(a[3])), 279 => set(v, a[1] & 1 != 0), 57 => set(a[0], false),
            59 => for k in [0, 4] { set(r32(a[0] + k) as u64, on(a[1])); },
            199 => for k in [0, 4] { set(r32(a[3] + k) as u64, on(a[1])); },
            _ => match a[1] { 0 => set(v, false), 1030 => set(v, true), 2 => set(a[0], a[2] & 1 != 0), _ => {} },
        }
    }
}
/// Is this a program that can have children here?
pub fn lone(vm: &mut Vm) -> bool { let p = vm.proc(); !p.exe.is_empty() && p.ctx.len() == 1 }
/// The number of whoever is here
pub fn me(vm: &mut Vm) -> u32 { vm.proc().who.pid }
/// The group of somebody, 0: of whoever is here
pub fn group(vm: &mut Vm, pid: u32) -> u32 {
    let p = vm.proc();
    if pid == 0 || pid == p.who.pid { p.who.group } else if let Some(q) = p.aside.iter().find(|q| q.who.pid == pid) { q.who.group } else { exec::group(vm, pid, 0).unwrap_or(p.who.group) }
}
/// setpgid
pub fn regroup(vm: &mut Vm, pid: u32, group: u32) {
    let p = vm.proc();
    let pid = if pid == 0 { p.who.pid } else { pid };
    let group = if group == 0 { pid } else { group };
    if pid == p.who.pid { p.who.group = group; } else if let Some(q) = p.aside.iter_mut().find(|q| q.who.pid == pid) { q.who.group = group; } else { exec::group(vm, pid, group); }
}
/// A signal for one that is not here. False: there is none with this number
pub fn tell(vm: &mut Vm, pid: u32, sig: u32) -> bool { vm.proc().aside.iter_mut().find(|q| q.who.pid == pid).map(|q| q.hears(sig)).is_some() }
impl Task {
    /// (the first of its threads that lets it through)
    fn hears(&mut self, sig: u32) {
        let bit = 1 << (sig - 1);
        match self.more.iter_mut().find(|x| self.mask & bit != 0 && x.1.sigmask & bit == 0) { Some(x) => x.1.sigpend |= bit, None => self.late |= bit }
        self.seen = NOW;
    }
}
/// One from outside for the program itself, whoever is here and whatever it has become
pub fn heard(vm: &mut Vm, sig: u32) {
    let me = vm.proc().who;
    match std::iter::once(me).chain(vm.proc().aside.iter().map(|q| q.who)).find(|w| w.pid == first()) {
        Some(w) if w.turned != 0 => { exec::kill(vm, w.turned as i32, sig as i32); }
        Some(_) if me.pid == first() => { let t = super::signal::any(vm, vm.main_tid, sig); super::signal::send(vm, 0, t, sig); }
        _ => { tell(vm, first(), sig); }
    }
}
/// A signal from the terminal for those in front
pub fn strike(vm: &mut Vm, t: &crate::pty::Pty, sig: u8) {
    let p = vm.proc();
    for q in &mut p.aside { if q.who.turned == 0 && exec::front(t, q.who.group) { q.hears(sig as u32); } }
    if p.who.turned == 0 && exec::front(t, p.who.group) { let t = vm.main_tid; super::signal::send(vm, 0, t, sig as u32); }
}
/// kill(2) for others: children here, and programs that somebody has started. None: whoever is here is meant, too
pub fn kill(vm: &mut Vm, who: i32, sig: i32) -> Option<i64> {
    let (me, app) = (vm.proc().who, vm.proc().exe.is_empty());
    let hit = |h: &Who| match who { 0 => h.group == me.group, -1 => true, 1.. => h.pid == who as u32, _ => h.group == who.unsigned_abs() };
    let v: Vec<u32> = vm.proc().aside.iter().filter(|q| hit(&q.who)).map(|q| q.who.pid).collect();
    if (1..65).contains(&sig) { for p in &v { tell(vm, *p, sig as u32); } }
    let mut app_hit = false;
    if who > 0 {
        if let Some(i) = vm.proc().app_children.iter().position(|q| q.pid == who as u32) {
            app_hit = true;
            if matches!(sig, 9 | 15) {
                let mut q = vm.proc().app_children.remove(i);
                unmap_child_mmaps(vm, &mut q.mmaps);
                clear_tracer(vm, q.pid);
                for f in q.fds.into_iter().flatten() { vm.ext.files.end(f, false); }
                vm.ext.files.stirred = true;
                exec::over(vm, q.pid, q.ppid, -sig);
            } else if (1..65).contains(&sig) {
                let q = &mut vm.proc().app_children[i];
                let bit = 1u64 << (sig - 1);
                let ti = q.threads.iter().position(|t| t.sigmask & bit == 0).unwrap_or(0);
                if let Some(t) = q.threads.get_mut(ti) {
                    t.sigpend |= bit;
                    t.wake_at = 0;
                }
            }
        }
    }
    let r = exec::kill(vm, who, sig);
    // (the number of a thread stands for its process, too)
    let own = app && who > 0 && vm.threads.get(who as usize).and_then(|t| t.as_ref()).is_some_and(|t| t.realm == vm.realm());
    if hit(&me) && who != -1 || own { None } else if v.is_empty() && !app_hit { r.or(Some(-3)) } else { Some(0) }
}

/// Is what it waits for something else than a file?
fn deaf(c: &Ctx) -> bool { matches!(c.pend, Pend::Futex(_)) || c.pend != Pend::None && matches!(c.cpu.x[8], 95 | 221 | 260) }
/// Everything that belongs to whoever is here, to put it aside
fn keep(vm: &mut Vm, c: &Ctx) -> Option<Box<Task>> {
    let (sp, stack) = (c.cpu.sp, vm.proc().stack);
    let own = sp >= stack.0 && sp < stack.1;
    // what lies below its end on the stack nobody needs
    let live: Vec<(u64, u64, i32)> = vm.proc().areas.iter().filter(|(_, x)| x.2 & SHARED == 0 && (x.1 & 2 != 0 || x.1 != 0 && x.2 & FILE == 0)).map(|(f, x)| (if own && (*f..x.0).contains(&sp) { sp & !(PAGE - 1) } else { *f }, x.0, x.1)).collect();
    let (mut at, mut was) = (vec![], vec![]);
    super::trap::catch(|| for (f, t, _) in &live { for p in (*f..*t).step_by(PAGE as usize) { if !empty(p) { at.push(p); was.extend_from_slice(sl(p, PAGE)); } } })?;
    let (main, p) = (vm.main_tid, vm.proc());
    let ids: Vec<u32> = p.ctx.keys().copied().filter(|i| *i != main).collect();
    let still = |i: u32| { let t = vm.thread(i); (t.wait, t.wake_at) };
    let wait = still(main);
    let more: Vec<_> = ids.into_iter().filter_map(|i| Some((i, p.ctx.remove(&i)?, still(i)))).collect();
    for (i, ..) in &more { let t = vm.thread(*i); (t.held, t.wait, t.wake_at) = (true, Wait::Never, u64::MAX); }
    let (seen, fds) = (vm.ext.files.news, vm.ext.files.fds.clone());
    let (wake, waits) = (more.iter().fold(wait.1, |w, x| w.min(x.2.1)), deaf(c) && more.iter().all(|x| deaf(&x.1)));
    Some(Box::new(Task { who: p.who, cpu: c.cpu.clone(), pend: c.pend, held: c.held.clone(), mask: c.sigmask, old: c.oldmask, late: c.sigpend, alt: c.altstack, wait, more, wake, seen, waits, cwd: p.cwd.clone(), sigs: p.sigs.clone(), fds, ends: p.ends.clone(), areas: p.areas.clone(), live, at, was }))
}
/// This one is here again. What the one before had mapped
fn resume(vm: &mut Vm, c: &mut Ctx, q: Task) -> Areas {
    vm.ext.files.fds = q.fds;
    let p = vm.proc();
    let before = std::mem::replace(&mut p.areas, q.areas);
    for (&a, &(b, prot, kind)) in &p.areas {
        for (f, t, was, k) in parts(&before, a, b) {
            // somebody has put a file there, or what others see: that makes room, and what was in it comes back below
            if k != 0 && k != kind && kind & SHARED == 0 { super::jit::invalidate(f, t - f); let _ = vm.ext.files.fs.mmap(f, (t - f) as usize, prot, 0x4032, None, 0); } else if was != prot { vm.ext.files.fs.mprotect(f, (t - f) as usize, prot); }
        }
        // (what the one before had let go is still there, with some rights or other)
        for (f, t) in rest(&before, vec![(a, b)]) { vm.ext.files.fs.mprotect(f, (t - f) as usize, prot); }
    }
    let (mut k, mut new): (usize, Vec<(u64, u64)>) = (0, vec![]);
    for (f, t, prot) in q.live {
        let mut open = prot & 2 != 0;
        for at in (f..t).step_by(PAGE as usize) {
            let old = if q.at.get(k) == Some(&at) { k += 1; Some(&q.was[(k - 1) * PAGE as usize..k * PAGE as usize]) } else { None };
            if old.map_or_else(|| empty(at), |b| *sl(at, PAGE) == *b) { continue; }
            if !open { open = true; vm.ext.files.fs.mprotect(f, (t - f) as usize, 3); }
            match old { Some(b) => sl(at, PAGE).copy_from_slice(b), None => sl(at, PAGE).fill(0) }
            match new.last_mut() { Some(x) if x.1 == at => x.1 += PAGE, _ => new.push((at, at + PAGE)) }
        }
        if open && prot & 2 == 0 { vm.ext.files.fs.mprotect(f, (t - f) as usize, prot); }
    }
    for (f, t) in new { super::jit::invalidate(f, t - f); }
    (p.who, p.cwd, p.sigs, p.ends) = (Who { since: vm.host.now(), ..q.who }, q.cwd, q.sigs, q.ends);
    (c.cpu, c.pend, c.held, c.sigmask, c.oldmask, c.sigpend, c.altstack) = (q.cpu, q.pend, q.held, q.mask, q.old, q.late, q.alt);
    // whoever waits for a word in memory goes on with that, and everybody else asks once more for what he wants
    let wakes = |i: u32, c: &Ctx, was: (Wait, u64)| { let (t, hit) = (vm.thread(i), c.sigpend & !c.sigmask != 0); t.held = false; t.signaled |= hit; (t.wait, t.wake_at) = if c.pend == Pend::Futex(false) && !hit { was } else { (Wait::None, u64::MAX) }; };
    wakes(c.tid, c, q.wait);
    for (i, x, was) in q.more { wakes(i, &x, was); p.ctx.insert(i, x); }
    before
}
/// One of them wakes others that wait for a word which all of them see: how many of those that are not here
pub fn wake(vm: &mut Vm, addr: u64, n: u32) -> u32 {
    let p = vm.proc();
    let mut k = 0;
    if p.aside.is_empty() || !parts(&p.areas, addr, addr + 4).iter().any(|x| x.3 & SHARED != 0) { return 0; }
    for q in &mut p.aside {
        for (pend, wait) in std::iter::once((&mut q.pend, &mut q.wait)).chain(q.more.iter_mut().map(|x| (&mut x.1.pend, &mut x.2))) { if k < n && wait.0 == Wait::Futex(addr) { (*pend, *wait, q.seen) = (Pend::Futex(true), (Wait::None, u64::MAX), NOW); k += 1; } }
    }
    k
}
/// fork: the parent goes aside, its child goes on
pub fn split(vm: &mut Vm, c: &mut Ctx, a: &[u64; 6]) -> NRes {
    let pid = exec::number(vm);
    if a[0] & 0x10_0000 != 0 && a[2] != 0 { w32(a[2], pid); }
    let Some(mut q) = keep(vm, c) else { return Ok(EAGAIN) };
    q.cpu.w(0, pid as u64);
    (q.seen, q.wake) = (NOW, u64::MAX);
    let p = vm.proc();
    p.aside.push(q);
    p.who = Who { pid, of: p.who.pid, group: p.who.group, turned: 0, since: vm.host.now() };
    c.cpu.pid = pid;
    c.cpu.tid = 0;
    if a[1] != 0 { c.cpu.sp = a[1]; }
    if a[0] & 0x100_0000 != 0 && a[4] != 0 { w32(a[4], pid); }
    c.sigpend = 0;
    Ok(0)
}
/// Whoever is here waits, or has computed for long: another one goes on. False: none of them can
pub fn shift(vm: &mut Vm) -> bool {
    if vm.proc().aside.is_empty() { return false; }
    let (now, news, ids) = (vm.host.now(), vm.ext.files.news, vm.proc().ctx.keys().copied().collect::<Vec<_>>());
    let busy = ids.into_iter().any(|i| vm.thread(i).wait == Wait::None);
    if busy && now < vm.proc().who.since + TURN { return false; }
    let Some(i) = vm.proc().aside.iter().position(|q| q.seen == NOW || q.wake <= now || !q.waits && q.seen != news) else { return false };
    let Some(c) = vm.proc().ctx.get_mut(&vm.main_tid) else { return false };
    let Some(mut t) = keep(vm, c) else { return false };
    if busy { t.seen = NOW; }
    let p = vm.proc();
    let q = p.aside.remove(i);
    p.aside.push(t);
    resume(vm, c, *q);
    true
}
/// When the first of those who are not here goes on by itself, in ns from now
pub fn next(vm: &mut Vm) -> u64 { let now = vm.host.now(); vm.proc().aside.iter().map(|q| q.wake.saturating_sub(now)).min().unwrap_or(u64::MAX) }
/// Whoever is here is at its end, with this code or by this signal (less than 0), or it is a program with a process of its own now. False: nobody else is left
pub fn gone(vm: &mut Vm, c: &mut Ctx, code: Option<i32>) -> bool {
    for f in std::mem::take(&mut vm.ext.files.fds).into_iter().flatten() { vm.ext.files.end(f, false); }
    vm.ext.files.stirred = true;
    let me = vm.proc().who;
    exec::leave(vm, me.pid);
    vm.proc().timers.leave(me.pid, code.is_none());
    for q in &mut vm.proc().aside { if q.who.of == me.pid { q.who.of = 1; } }
    if let Some(k) = code { if me.pid == first() { (vm.proc().code, vm.proc().fell) = (Some(if k < 0 { 128 - k } else { k }), (-k).max(0)); } else if me.of != 1 { exec::over(vm, me.pid, me.of, k); } }
    let p = vm.proc();
    if p.aside.is_empty() { return false; }
    // (its parent has probably been waiting for this)
    let i = p.aside.iter().position(|q| q.who.pid == me.of).unwrap_or(0);
    let q = p.aside.remove(i);
    let before = resume(vm, c, *q);
    let mut v: Vec<(u64, u64)> = before.iter().map(|(f, x)| (*f, x.0)).collect();
    for l in std::iter::once(&p.areas).chain(p.aside.iter().map(|q| &q.areas)) { v = rest(l, v); }
    for (f, t) in v { super::jit::invalidate(f, t - f); vm.ext.files.fs.munmap(f, (t - f) as usize); }
    true
}
/// Does somebody else go on when whoever is here ends?
pub fn others(vm: &mut Vm) -> bool { !vm.proc().exe.is_empty() && (!vm.proc().aside.is_empty() || exec::working(vm)) }
/// Only its first thread is left, and the system call that this one makes that one makes again. False: this is another one, and at its end now
fn single(vm: &mut Vm, c: &mut Ctx) -> Result<bool, Trap> {
    let (main, me, now, p) = (vm.main_tid, vm.t().id, vm.host.now(), vm.proc());
    let mut away = false;
    // (whoever is on another processor at this moment is called home)
    for (i, x) in p.ctx.iter_mut() { if vm.thread(*i).on != 0 { (x.tied, away) = (true, true); } }
    if away { vm.t().wake_at = now + 100_000; return Err(Trap::Block(Wait::Sleep)); }
    for i in p.ctx.keys().copied().filter(|i| *i != main && *i != me).collect::<Vec<_>>() { if let Some(x) = p.ctx.remove(&i) { super::jni::env_back(vm, &x); } vm.free_thread(i); }
    if me == main { return Ok(true); }
    if let Some(m) = p.ctx.get_mut(&main) {
        (m.cpu, m.pend, m.held, m.sigmask, m.oldmask) = (c.cpu.clone(), Pend::None, vec![], c.sigmask, None);
        m.cpu.pc -= 4;
        let t = vm.thread(main);
        (t.wait, t.wake_at) = (Wait::None, u64::MAX);
    }
    (c.cpu.pc, c.cpu.x[0], c.sigmask) = (p.ret, 0, !0);
    Ok(false)
}
/// The same as the answer to a system call: another one goes on where it was. If nobody is left the process ends, but not before the programs that it has started
pub fn exit(vm: &mut Vm, c: &mut Ctx, code: Option<i32>) -> NRes {
    if !single(vm, c)? { return Ok(0); }
    if gone(vm, c, code) { c.cpu.pc += 4; return Err(Trap::Yield); }
    if !exec::working(vm) { return Err(Trap::Exit(vm.proc().code.unwrap_or(0))); }
    (c.sigmask, vm.proc().empty, vm.t().wake_at) = (!0, true, u64::MAX);
    Err(Trap::Block(Wait::Never))
}
/// Is there nobody left, and nothing that they have started? The code of the program itself
pub fn over(vm: &mut Vm) -> Option<i32> { if vm.proc().empty && !exec::working(vm) { Some(vm.proc().code.unwrap_or(0)) } else { None } }
/// execve. A child leaves its place. The program itself waits for the other one, which has everything that it had open, and ends as that does.
pub fn turn(vm: &mut Vm, c: &mut Ctx, a: &[u64; 6]) -> NRes {
    if vm.proc().who.turned == 0 {
        let Some((path, mut argv, env)) = super::trap::catch(|| (unsafe { cstr(a[0]) }, texts(a[1]), texts(a[2]))) else { return Ok(-14i64 as u64) };
        let dir = vm.proc().cwd.clone();
        if let Err(e) = exec::able(vm, &path, &dir) { vm.log(3, "exec", &format!("{path}: error {e}")); return Ok(-(e as i64) as u64); }
        if !single(vm, c)? { return Ok(0); }
        let path = if path.contains('/') { path } else { format!("./{path}") };
        if argv.is_empty() { argv.push(path); } else { argv[0] = path; }
        let f = open(vm);
        let me = vm.proc().who;
        let who = if me.pid == first() { Who { pid: exec::number(vm), of: first(), ..me } } else { me };
        if let Err(e) = exec::launch(vm, who, argv, env, dir, f) { return Ok(-(e as i64) as u64); }
        if me.pid != first() { return exit(vm, c, None); }
        let from = vm.proc().from;
        exec::stands(vm, who.pid, (me.pid, from));
        for f in std::mem::replace(&mut vm.ext.files.fds, vec![None, None, None]).into_iter().flatten() { vm.ext.files.end(f, false); }
        vm.ext.files.stirred = true;
        vm.proc().who.turned = who.pid;
        vm.proc().timers.leave(me.pid, true);
    }
    let pid = vm.proc().who.turned as i32;
    match ended(vm, c, pid, 0, false) { Ok((_, k)) => exit(vm, c, Some(k)), Err(Ok(_)) => exit(vm, c, Some(127)), Err(r) => r }
}

const ECHILD: u64 = -10i64 as u64;
const NOHANG: u64 = 1;
/// The child that somebody waits for: (its number, how it ended), 0 while none of them has, or an error
fn ended(vm: &mut Vm, c: &mut Ctx, who: i32, opts: u64, keep: bool) -> Result<(u32, i32), NRes> {
    let me = vm.proc().who;
    let has_child = vm.proc().aside.iter().any(|q| q.who.of == me.pid && match who { -1 => true, 0 => q.who.group == me.group, 1.. => q.who.pid == who as u32, _ => q.who.group == who.unsigned_abs() })
        || vm.proc().app_children.iter().any(|q| q.ppid == me.pid && match who { -1 | 0 => true, 1.. => q.pid == who as u32, _ => me.group == who.unsigned_abs() });
    match exec::ended(vm, who, keep) {
        // (one that is not here still lives)
        None if !has_child => Err(Ok(ECHILD)),
        Some(Some(r)) => Ok(r),
        _ if opts & NOHANG != 0 => Ok((0, 0)),
        _ => { c.pend = Pend::Until(u64::MAX); vm.t().wake_at = u64::MAX; Err(Err(Trap::Block(Wait::Io(-1, false)))) }
    }
}
pub fn wait4(vm: &mut Vm, c: &mut Ctx, a: &[u64; 6]) -> NRes {
    let (pid, k) = match ended(vm, c, a[0] as i32, a[2], false) { Ok(r) => r, Err(r) => return r };
    if pid != 0 && a[1] != 0 { w32(a[1], if k < 0 { -k as u32 } else { (k as u32 & 255) << 8 }); }
    if a[3] != 0 { sl(a[3], 144).fill(0); }
    Ok(pid as u64)
}
pub fn waitid(vm: &mut Vm, c: &mut Ctx, a: &[u64; 6]) -> NRes {
    let who = match a[0] { 0 => -1, 1 => a[1] as i32, _ => -(a[1] as i32) };
    let (pid, k) = match ended(vm, c, who, a[3], a[3] & 0x100_0000 != 0) { Ok(r) => r, Err(r) => return r };
    if a[2] != 0 { sl(a[2], 128).fill(0); if pid != 0 { for (at, v) in [(0, 17), (8, if k < 0 { 2 } else { 1 }), (16, pid), (20, vm.ext.uid()), (24, k.unsigned_abs())] { w32(a[2] + at, v); } } }
    Ok(0)
}
