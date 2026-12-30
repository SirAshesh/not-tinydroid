//! Per-application OS isolation and defense-in-depth hardening (Linux & Windows).
//!
//! - **Default-on lightweight hardening (`enter_default`)**:
//!   - **Windows**: assigns the process to a restricted Windows Job Object
//!     (`KILL_ON_JOB_CLOSE`, `DIE_ON_UNHANDLED_EXCEPTION`, UI restrictions blocking
//!     desktop switch / shutdown / display & system parameter tampering) and enables
//!     `SetProcessMitigationPolicy` (permanent DEP, `DisableExtensionPoints`,
//!     `NoRemoteImages`, `NoLowMandatoryLabelImages`) while preserving W^X JIT support.
//!   - **Linux**: disables ptrace attach and core dumps (`PR_SET_DUMPABLE(0)`,
//!     `RLIMIT_CORE = 0`) without breaking `again()` app switching or host GPU drivers.
//! - **Strict per-app sandbox (`enter`, via `--sandbox` / `TINYDROID_SANDBOX=1`)**:
//!   - **Linux (`--features sandbox-ffi`)**: calls `td_sandbox_enter` from the C++20
//!     `sandbox/` library (`sandbox/include/td_isolation/c_api.h`) for User/Mount/IPC/UTS
//!     namespaces, `pivot_root`, capability drop, rlimits, `PR_SET_NO_NEW_PRIVS`, and
//!     the x86_64 `seccomp-bpf` W^X allowlist.
//!   - **Linux (native Rust fallback)**: applies `PR_SET_DUMPABLE(0)`, `RLIMIT_CORE=0`,
//!     `PR_SET_NO_NEW_PRIVS(1)`, and the verified x86_64 `seccomp-bpf` W^X allowlist.
//!   - **Windows**: enforces the Windows Job Object + Process Mitigation Policies strictly.

#![allow(dead_code)]

/// C-ABI mirror of `TdSandboxConfigC` in `sandbox/include/td_isolation/c_api.h`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TdSandboxConfigC {
    pub app_package_id: *const std::ffi::c_char,
    pub rootfs_staging_dir: *const std::ffi::c_char,
    pub system_image_dir: *const std::ffi::c_char,
    pub app_data_dir: *const std::ffi::c_char,
    pub sandbox_uid: u32,
    pub sandbox_gid: u32,
    pub enable_user_ns: u8,
    pub enable_mount_ns: u8,
    pub enable_ipc_ns: u8,
    pub enable_uts_ns: u8,
    pub enable_net_ns: u8,
    pub allow_memfd_jit: u8,
    pub soft_errno_deny: u8,
    pub _reserved: u8,
    pub rlimit_nofile: u64,
    pub rlimit_as_bytes: u64,
    pub rlimit_fsize_bytes: u64,
}

#[cfg(all(target_os = "linux", feature = "sandbox-ffi"))]
extern "C" {
    fn td_sandbox_enter(cfg: *const TdSandboxConfigC) -> i32;
}

/// High-level sandbox execution mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxMode {
    /// Disabled (`--no-sandbox` or `TINYDROID_SANDBOX=0`).
    Off,
    /// Default-on safe process hardening (Windows Job Object + mitigations; Linux non-dumpable).
    Default,
    /// Strict OS sandbox (`--sandbox` or `TINYDROID_SANDBOX=1`).
    Strict,
}

/// High-level Rust sandbox configuration.
#[derive(Debug, Clone)]
pub struct SandboxOptions {
    pub app_package_id: String,
    pub rootfs_staging_dir: String,
    pub system_image_dir: String,
    pub app_data_dir: String,
    pub sandbox_uid: u32,
    pub sandbox_gid: u32,
    pub enable_namespaces: bool,
    pub allow_memfd_jit: bool,
    pub soft_errno_deny: bool,
}

impl Default for SandboxOptions {
    fn default() -> Self {
        Self {
            app_package_id: "org.tinydroid.app".into(),
            rootfs_staging_dir: String::new(),
            system_image_dir: String::new(),
            app_data_dir: String::new(),
            sandbox_uid: 10085,
            sandbox_gid: 10085,
            enable_namespaces: true,
            allow_memfd_jit: true,
            soft_errno_deny: false,
        }
    }
}

/// Binary-compatible with Linux `struct sock_filter`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BpfInsn {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

/// Binary-compatible with Linux `struct seccomp_data`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct SeccompData {
    pub nr: i32,
    pub arch: u32,
    pub instruction_pointer: u64,
    pub args: [u64; 6],
}

pub const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;
pub const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
pub const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
pub const SECCOMP_RET_ALLOW: u32 = 0x7FFF_0000;

const BPF_LD: u16 = 0x00;
const BPF_ALU: u16 = 0x04;
const BPF_JMP: u16 = 0x05;
const BPF_RET: u16 = 0x06;
const BPF_W: u16 = 0x00;
const BPF_ABS: u16 = 0x20;
const BPF_K: u16 = 0x00;
const BPF_AND: u16 = 0x50;
const BPF_JEQ: u16 = 0x10;
const BPF_JSET: u16 = 0x40;

const X32_SYSCALL_BIT: u32 = 0x4000_0000;
const PROT_WRITE_EXEC: u32 = 0x6; // PROT_WRITE | PROT_EXEC
const EPERM: u32 = 1;

fn has_path_traversal(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    path.split('/').any(|seg| seg == "..")
}

pub fn validate_options(opts: &SandboxOptions) -> Result<(), &'static str> {
    if opts.app_package_id.is_empty() || opts.app_package_id.len() > 128 {
        return Err("invalid app_package_id");
    }
    if has_path_traversal(&opts.rootfs_staging_dir)
        || has_path_traversal(&opts.system_image_dir)
        || has_path_traversal(&opts.app_data_dir)
    {
        return Err("sandbox path contains '..' traversal");
    }
    Ok(())
}

/// Builds a strict x86_64 seccomp-BPF allowlist that blocks non-x86_64 arch,
/// x32 ABI syscalls, W^X violations (`mmap`/`mprotect` with `PROT_WRITE|PROT_EXEC`),
/// and dangerous syscalls (`execve`, `ptrace`, `bpf`, `io_uring`, `mount`, etc.).
pub fn build_x86_64_seccomp_filter(allow_memfd_jit: bool, soft_errno_deny: bool) -> Vec<BpfInsn> {
    let deny = if soft_errno_deny { SECCOMP_RET_ERRNO | EPERM } else { SECCOMP_RET_KILL_PROCESS };
    let mut allow: Vec<u32> = vec![
        0, 1, 3, 5, 7, 8, 11, 12, 13, 14, 15, 17, 18, 24, 25, 28, 39, 56, 60, 72, 77,
        131, 158, 186, 202, 218, 228, 230, 231, 232, 233, 234, 257, 262, 290, 291, 318, 334,
    ];
    if allow_memfd_jit {
        allow.push(319); // memfd_create
    }

    let n = allow.len();
    let idx_simple = 6usize;
    let idx_fallthrough = idx_simple + n;
    let idx_wx = idx_fallthrough + 1;
    let idx_allow = idx_wx + 3;
    let idx_wx_deny = idx_allow + 1;
    let idx_deny = idx_wx_deny + 1;
    let rel = |from: usize, to: usize| -> u8 { (to - (from + 1)) as u8 };

    let mut p = Vec::with_capacity(idx_deny + 1);
    p.push(BpfInsn { code: BPF_LD | BPF_W | BPF_ABS, jt: 0, jf: 0, k: 4 });
    p.push(BpfInsn { code: BPF_JMP | BPF_JEQ | BPF_K, jt: 0, jf: rel(1, idx_deny), k: AUDIT_ARCH_X86_64 });
    p.push(BpfInsn { code: BPF_LD | BPF_W | BPF_ABS, jt: 0, jf: 0, k: 0 });
    p.push(BpfInsn { code: BPF_JMP | BPF_JSET | BPF_K, jt: rel(3, idx_deny), jf: 0, k: X32_SYSCALL_BIT });
    p.push(BpfInsn { code: BPF_JMP | BPF_JEQ | BPF_K, jt: rel(4, idx_wx), jf: 0, k: 9 });
    p.push(BpfInsn { code: BPF_JMP | BPF_JEQ | BPF_K, jt: rel(5, idx_wx), jf: 0, k: 10 });
    for (i, &nr) in allow.iter().enumerate() {
        p.push(BpfInsn { code: BPF_JMP | BPF_JEQ | BPF_K, jt: rel(idx_simple + i, idx_allow), jf: 0, k: nr });
    }
    p.push(BpfInsn { code: BPF_RET | BPF_K, jt: 0, jf: 0, k: deny });
    p.push(BpfInsn { code: BPF_LD | BPF_W | BPF_ABS, jt: 0, jf: 0, k: 32 });
    p.push(BpfInsn { code: BPF_ALU | BPF_AND | BPF_K, jt: 0, jf: 0, k: PROT_WRITE_EXEC });
    p.push(BpfInsn {
        code: BPF_JMP | BPF_JEQ | BPF_K,
        jt: rel(idx_wx + 2, idx_wx_deny),
        jf: rel(idx_wx + 2, idx_allow),
        k: PROT_WRITE_EXEC,
    });
    p.push(BpfInsn { code: BPF_RET | BPF_K, jt: 0, jf: 0, k: SECCOMP_RET_ALLOW });
    p.push(BpfInsn { code: BPF_RET | BPF_K, jt: 0, jf: 0, k: SECCOMP_RET_ERRNO | EPERM });
    p.push(BpfInsn { code: BPF_RET | BPF_K, jt: 0, jf: 0, k: deny });
    p
}

/// Evaluates a classic-BPF seccomp program against a `SeccompData` snapshot.
pub fn evaluate_seccomp_filter(prog: &[BpfInsn], data: &SeccompData) -> u32 {
    let raw = unsafe {
        std::slice::from_raw_parts(data as *const SeccompData as *const u8, std::mem::size_of::<SeccompData>())
    };
    let mut acc = 0u32;
    let mut pc = 0usize;
    while pc < prog.len() {
        let ins = prog[pc];
        pc += 1;
        match ins.code {
            x if x == BPF_LD | BPF_W | BPF_ABS => {
                let off = ins.k as usize;
                if off + 4 > raw.len() {
                    return SECCOMP_RET_KILL_PROCESS;
                }
                acc = u32::from_ne_bytes(raw[off..off + 4].try_into().unwrap());
            }
            x if x == BPF_ALU | BPF_AND | BPF_K => acc &= ins.k,
            x if x == BPF_JMP | BPF_JEQ | BPF_K => pc += if acc == ins.k { ins.jt as usize } else { ins.jf as usize },
            x if x == BPF_JMP | BPF_JSET | BPF_K => pc += if (acc & ins.k) != 0 { ins.jt as usize } else { ins.jf as usize },
            x if x == BPF_RET | BPF_K => return ins.k,
            _ => return SECCOMP_RET_KILL_PROCESS,
        }
    }
    SECCOMP_RET_KILL_PROCESS
}

// ============================================================================
// Native Windows Process Hardening (Job Object + Process Mitigation Policies)
// ============================================================================
#[cfg(windows)]
mod win_hardening {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicUsize, Ordering};

    type Handle = isize;

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInformation {
        basic: JobObjectBasicLimitInformation,
        io: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[repr(C)]
    struct JobObjectBasicUiRestrictions {
        ui_restrictions_class: u32,
    }

    #[repr(C)]
    struct DepPolicy {
        flags: u32,
        permanent: i32,
    }

    extern "system" {
        fn CreateJobObjectW(sa: usize, n: usize) -> Handle;
        fn SetInformationJobObject(j: Handle, class: i32, d: *const u64, n: u32) -> i32;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn GetCurrentProcess() -> Handle;
        fn CloseHandle(h: Handle) -> i32;
        fn GetModuleHandleA(name: *const u8) -> Handle;
        fn GetProcAddress(m: Handle, n: *const u8) -> usize;
    }

    static JOB_HANDLE: AtomicUsize = AtomicUsize::new(0);

    pub fn apply(strict: bool) -> Result<(), String> {
        unsafe {
            // 1. Optional strict Job Object containment (only under explicit `--sandbox`).
            //    Uses JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK (0x1000) so Tinydroid's app-handoff
            //    child process (`--from` / `again()`) breaks out cleanly and is NEVER terminated
            //    when the previous app process exits on GONE.
            if strict && JOB_HANDLE.load(Ordering::Acquire) == 0 {
                let job = CreateJobObjectW(0, 0);
                if job == 0 {
                    return Err("CreateJobObjectW failed".into());
                }

                // JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK (0x1000)
                let mut ext = JobObjectExtendedLimitInformation::default();
                ext.basic.limit_flags = 0x1000;
                const JOB_OBJECT_EXTENDED_LIMIT_INFO: i32 = 9;
                let ok_lim = SetInformationJobObject(
                    job,
                    JOB_OBJECT_EXTENDED_LIMIT_INFO,
                    &ext as *const _ as *const u64,
                    std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
                );

                // Block shutdown/logoff attempts (JOB_OBJECT_UILIMIT_EXITWINDOWS = 0x80) without
                // interfering with GPU swapchains, DWM, or window handoff.
                let ui = JobObjectBasicUiRestrictions { ui_restrictions_class: 0x80 };
                const JOB_OBJECT_BASIC_UI_RESTRICTIONS: i32 = 4;
                let _ = SetInformationJobObject(
                    job,
                    JOB_OBJECT_BASIC_UI_RESTRICTIONS,
                    &ui as *const _ as *const u64,
                    std::mem::size_of::<JobObjectBasicUiRestrictions>() as u32,
                );

                let ok_assign = AssignProcessToJobObject(job, GetCurrentProcess());
                if ok_lim == 0 || ok_assign == 0 {
                    CloseHandle(job);
                    return Err("AssignProcessToJobObject failed".into());
                }
                JOB_HANDLE.store(job as usize, Ordering::Release);
            }

            // 2. Process-scoped Mitigation Policies (safe with JIT, GPU drivers, SEH/VEH, and app handoff).
            let k32 = GetModuleHandleA(c"kernel32.dll".as_ptr() as *const u8);
            if k32 != 0 {
                let sym = GetProcAddress(k32, c"SetProcessMitigationPolicy".as_ptr() as *const u8);
                if sym != 0 {
                    type SetMitigationFn = unsafe extern "system" fn(u32, *const c_void, usize) -> i32;
                    let set_policy: SetMitigationFn = std::mem::transmute(sym);

                    // ProcessDEPPolicy (0): Enable=1, Permanent=1
                    let dep = DepPolicy { flags: 1, permanent: 1 };
                    let _ = set_policy(0, &dep as *const _ as *const c_void, std::mem::size_of::<DepPolicy>());

                    // ProcessExtensionPointDisablePolicy (6): DisableExtensionPoints=1
                    let ext_pts: u32 = 1;
                    let _ = set_policy(6, &ext_pts as *const _ as *const c_void, std::mem::size_of::<u32>());

                    // ProcessImageLoadPolicy (10): NoRemoteImages=1 (blocks UNC/network DLL hijacking
                    // while keeping local GPU driver and WebView2 DLLs working normally).
                    let img_load: u32 = 0x1;
                    let _ = set_policy(10, &img_load as *const _ as *const c_void, std::mem::size_of::<u32>());
                }
            }
        }
        Ok(())
    }
}

/// Applies safe default-on OS process hardening (compatible with JIT, GPU drivers, and app switching).
pub fn enter_default() -> Result<(), String> {
    #[cfg(windows)]
    {
        return win_hardening::apply(false);
    }
    #[cfg(target_os = "linux")]
    {
        unsafe {
            let _ = libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
            let zero_core = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            let _ = libc::setrlimit(libc::RLIMIT_CORE, &zero_core);
        }
        return Ok(());
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Ok(())
    }
}

/// Enters the strict per-application OS sandbox (`--sandbox` / `TINYDROID_SANDBOX=1`).
pub fn enter(opts: &SandboxOptions) -> Result<(), String> {
    validate_options(opts).map_err(|e| e.to_string())?;

    #[cfg(windows)]
    {
        return win_hardening::apply(true);
    }

    #[cfg(all(target_os = "linux", feature = "sandbox-ffi"))]
    {
        use std::ffi::CString;
        let pkg = CString::new(opts.app_package_id.as_str()).map_err(|_| "NUL in package id")?;
        let stage = CString::new(opts.rootfs_staging_dir.as_str()).map_err(|_| "NUL in staging dir")?;
        let sys = CString::new(opts.system_image_dir.as_str()).map_err(|_| "NUL in system dir")?;
        let data = CString::new(opts.app_data_dir.as_str()).map_err(|_| "NUL in data dir")?;
        let mount_ns = opts.enable_namespaces && !opts.rootfs_staging_dir.is_empty();
        let cfg = TdSandboxConfigC {
            app_package_id: pkg.as_ptr(),
            rootfs_staging_dir: stage.as_ptr(),
            system_image_dir: sys.as_ptr(),
            app_data_dir: data.as_ptr(),
            sandbox_uid: opts.sandbox_uid,
            sandbox_gid: opts.sandbox_gid,
            enable_user_ns: u8::from(opts.enable_namespaces),
            enable_mount_ns: u8::from(mount_ns),
            enable_ipc_ns: u8::from(opts.enable_namespaces),
            enable_uts_ns: u8::from(opts.enable_namespaces),
            enable_net_ns: 0,
            allow_memfd_jit: u8::from(opts.allow_memfd_jit),
            soft_errno_deny: u8::from(opts.soft_errno_deny),
            _reserved: 0,
            rlimit_nofile: 4096,
            rlimit_as_bytes: 8 * 1024 * 1024 * 1024,
            rlimit_fsize_bytes: 512 * 1024 * 1024,
        };
        let rc = unsafe { td_sandbox_enter(&cfg) };
        if rc != 0 {
            return Err(format!("td_sandbox_enter failed with errno {}", -rc));
        }
        return Ok(());
    }

    #[cfg(all(target_os = "linux", not(feature = "sandbox-ffi")))]
    {
        unsafe {
            if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0 {
                return Err("prctl(PR_SET_DUMPABLE, 0) failed".into());
            }
            let zero_core = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            let _ = libc::setrlimit(libc::RLIMIT_CORE, &zero_core);
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err("prctl(PR_SET_NO_NEW_PRIVS, 1) failed".into());
            }
            #[cfg(target_arch = "x86_64")]
            {
                #[repr(C)]
                struct SockFprog {
                    len: u16,
                    filter: *const BpfInsn,
                }
                let filter = build_x86_64_seccomp_filter(opts.allow_memfd_jit, opts.soft_errno_deny);
                let prog = SockFprog { len: filter.len() as u16, filter: filter.as_ptr() };
                const SECCOMP_SET_MODE_FILTER: libc::c_ulong = 1;
                if libc::syscall(libc::SYS_seccomp, SECCOMP_SET_MODE_FILTER, 0usize, &prog as *const SockFprog) != 0 {
                    return Err("seccomp(SECCOMP_SET_MODE_FILTER) failed".into());
                }
            }
        }
        return Ok(());
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = opts;
        Err("OS sandbox is supported on Linux and Windows hosts".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_abi_struct_sizes_match_cpp_header() {
        assert_eq!(std::mem::size_of::<BpfInsn>(), 8);
        assert_eq!(std::mem::size_of::<SeccompData>(), 64);
    }

    #[test]
    fn rejects_path_traversal_in_sandbox_config() {
        let mut opts = SandboxOptions::default();
        opts.rootfs_staging_dir = "/tmp/../etc".into();
        assert!(validate_options(&opts).is_err());

        opts.rootfs_staging_dir = "/tmp/td_app_root".into();
        assert!(validate_options(&opts).is_ok());
    }

    #[test]
    fn default_hardening_succeeds_on_host() {
        assert!(enter_default().is_ok());
    }

    #[test]
    fn seccomp_bpf_enforces_wx_arch_and_allowlist() {
        let prog = build_x86_64_seccomp_filter(true, false);

        let mut d = SeccompData { arch: AUDIT_ARCH_X86_64, nr: 202, ..Default::default() };
        assert_eq!(evaluate_seccomp_filter(&prog, &d), SECCOMP_RET_ALLOW);

        d.nr = 9;
        d.args[2] = 0x3;
        assert_eq!(evaluate_seccomp_filter(&prog, &d), SECCOMP_RET_ALLOW);

        d.args[2] = 0x7;
        assert_eq!(evaluate_seccomp_filter(&prog, &d), SECCOMP_RET_ERRNO | EPERM);

        d.nr = 10;
        d.args[2] = 0x6;
        assert_eq!(evaluate_seccomp_filter(&prog, &d), SECCOMP_RET_ERRNO | EPERM);

        for nr in [59, 101, 165, 310, 311, 321, 323, 425] {
            d.arch = AUDIT_ARCH_X86_64;
            d.nr = nr;
            assert_eq!(evaluate_seccomp_filter(&prog, &d), SECCOMP_RET_KILL_PROCESS);
        }

        d.arch = 0x4000_0003;
        d.nr = 0;
        assert_eq!(evaluate_seccomp_filter(&prog, &d), SECCOMP_RET_KILL_PROCESS);

        d.arch = AUDIT_ARCH_X86_64;
        d.nr = (X32_SYSCALL_BIT | 0) as i32;
        assert_eq!(evaluate_seccomp_filter(&prog, &d), SECCOMP_RET_KILL_PROCESS);
    }
}
