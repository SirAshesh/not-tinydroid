#include "td_isolation/app_sandbox.hpp"

#include <algorithm>
#include <array>
#include <cstdio>
#include <cstdlib>
#include <cstring>

#ifdef __linux__
#include <cerrno>
#include <dirent.h>
#include <fcntl.h>
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <sched.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>
#endif

namespace td::isolation {

namespace {

// Classic BPF opcodes (matching <linux/bpf_common.h>).
constexpr std::uint16_t kBpfLd  = 0x00;
constexpr std::uint16_t kBpfAlu = 0x04;
constexpr std::uint16_t kBpfJmp = 0x05;
constexpr std::uint16_t kBpfRet = 0x06;
constexpr std::uint16_t kBpfW   = 0x00;
constexpr std::uint16_t kBpfAbs = 0x20;
constexpr std::uint16_t kBpfK   = 0x00;
constexpr std::uint16_t kBpfAnd = 0x50;
constexpr std::uint16_t kBpfJeq = 0x10;
constexpr std::uint16_t kBpfJset = 0x40;

constexpr std::uint32_t kX32SyscallBit = 0x40000000U;
constexpr std::uint32_t kProtWriteExec = 0x6U; // PROT_WRITE(2) | PROT_EXEC(4)
constexpr std::uint32_t kEperm         = 1U;

// Host Linux x86_64 syscall numbers (arch/x86/entry/syscalls/syscall_64.tbl).
namespace x86_sys {
constexpr std::uint32_t kRead           = 0;
constexpr std::uint32_t kWrite          = 1;
constexpr std::uint32_t kClose          = 3;
constexpr std::uint32_t kFstat          = 5;
constexpr std::uint32_t kPoll           = 7;
constexpr std::uint32_t kLseek          = 8;
constexpr std::uint32_t kMmap           = 9;
constexpr std::uint32_t kMprotect       = 10;
constexpr std::uint32_t kMunmap         = 11;
constexpr std::uint32_t kBrk            = 12;
constexpr std::uint32_t kRtSigaction    = 13;
constexpr std::uint32_t kRtSigprocmask  = 14;
constexpr std::uint32_t kRtSigreturn    = 15;
constexpr std::uint32_t kPread64        = 17;
constexpr std::uint32_t kPwrite64       = 18;
constexpr std::uint32_t kSchedYield     = 24;
constexpr std::uint32_t kMremap         = 25;
constexpr std::uint32_t kMadvise        = 28;
constexpr std::uint32_t kGetpid         = 39;
constexpr std::uint32_t kClone          = 56;
constexpr std::uint32_t kExit           = 60;
constexpr std::uint32_t kFcntl          = 72;
constexpr std::uint32_t kFtruncate      = 77;
constexpr std::uint32_t kSigaltstack    = 131;
constexpr std::uint32_t kArchPrctl      = 158;
constexpr std::uint32_t kGettid         = 186;
constexpr std::uint32_t kFutex          = 202;
constexpr std::uint32_t kSetTidAddress  = 218;
constexpr std::uint32_t kClockGettime   = 228;
constexpr std::uint32_t kClockNanosleep = 230;
constexpr std::uint32_t kExitGroup      = 231;
constexpr std::uint32_t kEpollWait      = 232;
constexpr std::uint32_t kEpollCtl       = 233;
constexpr std::uint32_t kTgkill         = 234;
constexpr std::uint32_t kOpenat         = 257;
constexpr std::uint32_t kNewfstatat     = 262;
constexpr std::uint32_t kEventfd2       = 290;
constexpr std::uint32_t kEpollCreate1   = 291;
constexpr std::uint32_t kGetrandom      = 318;
constexpr std::uint32_t kMemfdCreate    = 319;
constexpr std::uint32_t kRseq           = 334;
} // namespace x86_sys

BpfInstruction bpf_stmt(std::uint16_t code, std::uint32_t k) noexcept {
    return BpfInstruction{code, 0, 0, k};
}

BpfInstruction bpf_jump(
    std::uint16_t code, std::uint32_t k, std::uint8_t jt, std::uint8_t jf) noexcept {
    return BpfInstruction{code, jt, jf, k};
}

bool contains_traversal(const std::string& p) noexcept {
    if (p.empty() || p[0] != '/') {
        return true;
    }
    std::size_t pos = 0;
    while (pos < p.size()) {
        const std::size_t slash = p.find('/', pos);
        const std::size_t end = (slash == std::string::npos) ? p.size() : slash;
        if (end - pos == 2 && p[pos] == '.' && p[pos + 1] == '.') {
            return true;
        }
        if (slash == std::string::npos) {
            break;
        }
        pos = slash + 1;
    }
    return false;
}

#ifdef __linux__
bool write_proc_file(const char* path, const char* content) noexcept {
    int fd = ::open(path, O_WRONLY | O_CLOEXEC);
    if (fd < 0) {
        return false;
    }
    const std::size_t len = std::strlen(content);
    const ssize_t n = ::write(fd, content, len);
    ::close(fd);
    return n == static_cast<ssize_t>(len);
}

bool drop_all_capabilities() noexcept {
    // Linux capability v3 header/data structures (avoids external libcap dependency).
    struct CapHeader {
        std::uint32_t version;
        int pid;
    };
    struct CapData {
        std::uint32_t effective;
        std::uint32_t permitted;
        std::uint32_t inheritable;
    };
    constexpr std::uint32_t kLinuxCapabilityVersion3 = 0x20080522U;

    // Clear bounding set for all standard capabilities (0..63).
    for (int cap = 0; cap < 64; ++cap) {
        if (::prctl(PR_CAPBSET_DROP, cap, 0, 0, 0) != 0 && errno != EINVAL) {
            return false;
        }
    }

    CapHeader hdr{kLinuxCapabilityVersion3, 0};
    CapData data[2]{};
    return ::syscall(SYS_capset, &hdr, data) == 0;
}
#endif

} // namespace

// ============================================================================
// SeccompPolicy
// ============================================================================

std::vector<BpfInstruction> SeccompPolicy::build_x86_64_translator_filter(
    bool allow_memfd_jit,
    bool soft_errno_deny) {
    const std::uint32_t deny_action =
        soft_errno_deny ? (kSeccompRetErrno | kEperm) : kSeccompRetKillProc;

    std::vector<std::uint32_t> simple_allow = {
        x86_sys::kRead,
        x86_sys::kWrite,
        x86_sys::kClose,
        x86_sys::kFstat,
        x86_sys::kPoll,
        x86_sys::kLseek,
        x86_sys::kMunmap,
        x86_sys::kBrk,
        x86_sys::kRtSigaction,
        x86_sys::kRtSigprocmask,
        x86_sys::kRtSigreturn,
        x86_sys::kPread64,
        x86_sys::kPwrite64,
        x86_sys::kSchedYield,
        x86_sys::kMremap,
        x86_sys::kMadvise,
        x86_sys::kGetpid,
        x86_sys::kClone,
        x86_sys::kExit,
        x86_sys::kFcntl,
        x86_sys::kFtruncate,
        x86_sys::kSigaltstack,
        x86_sys::kArchPrctl,
        x86_sys::kGettid,
        x86_sys::kFutex,
        x86_sys::kSetTidAddress,
        x86_sys::kClockGettime,
        x86_sys::kClockNanosleep,
        x86_sys::kExitGroup,
        x86_sys::kEpollWait,
        x86_sys::kEpollCtl,
        x86_sys::kTgkill,
        x86_sys::kOpenat,
        x86_sys::kNewfstatat,
        x86_sys::kEventfd2,
        x86_sys::kEpollCreate1,
        x86_sys::kGetrandom,
        x86_sys::kRseq,
    };
    if (allow_memfd_jit) {
        simple_allow.push_back(x86_sys::kMemfdCreate);
    }

    // Program layout:
    //   [0] LD arch (offset 4)
    //   [1] JEQ AUDIT_ARCH_X86_64 -> next, else -> DENY
    //   [2] LD nr (offset 0)
    //   [3] JSET x32_bit -> DENY, else -> next
    //   [4] JEQ mmap (9) -> wx_check, else -> next
    //   [5] JEQ mprotect (10) -> wx_check, else -> simple_allow[0]
    //   [6 .. 6 + N - 1] simple_allow checks: if match -> ALLOW
    //   [6 + N]     JMP/fallthrough -> DENY
    //   [wx_check]:
    //     [wx+0] LD args[2] low 32-bit (prot, offset 32)
    //     [wx+1] ALU AND (PROT_WRITE | PROT_EXEC)
    //     [wx+2] JEQ (PROT_WRITE | PROT_EXEC) -> DENY_EPERM, else -> ALLOW
    //   [ALLOW]:      RET SECCOMP_RET_ALLOW
    //   [DENY_EPERM]: RET SECCOMP_RET_ERRNO | EPERM
    //   [DENY]:       RET deny_action

    const std::size_t n = simple_allow.size();
    const std::size_t idx_simple_start = 6;
    const std::size_t idx_fallthrough_deny = idx_simple_start + n;
    const std::size_t idx_wx_check = idx_fallthrough_deny + 1;
    const std::size_t idx_allow = idx_wx_check + 3;
    const std::size_t idx_deny_eperm = idx_allow + 1;
    const std::size_t idx_deny = idx_deny_eperm + 1;

    auto rel = [](std::size_t from, std::size_t to) -> std::uint8_t {
        // BPF jump offset is relative to `pc + 1`.
        return static_cast<std::uint8_t>(to - (from + 1));
    };

    std::vector<BpfInstruction> prog;
    prog.reserve(idx_deny + 1);

    // [0] Load seccomp_data.arch
    prog.push_back(bpf_stmt(kBpfLd | kBpfW | kBpfAbs, offsetof(SeccompData, arch)));
    // [1] Require AUDIT_ARCH_X86_64
    prog.push_back(bpf_jump(kBpfJmp | kBpfJeq | kBpfK, kAuditArchX86_64, 0, rel(1, idx_deny)));
    // [2] Load seccomp_data.nr
    prog.push_back(bpf_stmt(kBpfLd | kBpfW | kBpfAbs, offsetof(SeccompData, nr)));
    // [3] Reject x32 ABI syscalls
    prog.push_back(bpf_jump(kBpfJmp | kBpfJset | kBpfK, kX32SyscallBit, rel(3, idx_deny), 0));
    // [4] Check mmap -> W^X guard
    prog.push_back(bpf_jump(kBpfJmp | kBpfJeq | kBpfK, x86_sys::kMmap, rel(4, idx_wx_check), 0));
    // [5] Check mprotect -> W^X guard
    prog.push_back(bpf_jump(kBpfJmp | kBpfJeq | kBpfK, x86_sys::kMprotect, rel(5, idx_wx_check), 0));

    // [6 .. 6+N-1] Simple allowlist checks
    for (std::size_t i = 0; i < n; ++i) {
        const std::size_t cur = idx_simple_start + i;
        prog.push_back(bpf_jump(kBpfJmp | kBpfJeq | kBpfK, simple_allow[i], rel(cur, idx_allow), 0));
    }

    // [6 + N] Unmatched syscall -> deny
    prog.push_back(bpf_stmt(kBpfRet | kBpfK, deny_action));

    // [wx_check] Enforce W^X on mmap/mprotect args[2] (`prot` low 32-bit on LE x86_64)
    prog.push_back(bpf_stmt(kBpfLd | kBpfW | kBpfAbs, offsetof(SeccompData, args) + 2 * sizeof(std::uint64_t)));
    prog.push_back(bpf_stmt(kBpfAlu | kBpfAnd | kBpfK, kProtWriteExec));
    prog.push_back(bpf_jump(
        kBpfJmp | kBpfJeq | kBpfK,
        kProtWriteExec,
        rel(idx_wx_check + 2, idx_deny_eperm),
        rel(idx_wx_check + 2, idx_allow)));

    // [ALLOW]
    prog.push_back(bpf_stmt(kBpfRet | kBpfK, kSeccompRetAllow));
    // [DENY_EPERM] (W^X violation rejected with EPERM)
    prog.push_back(bpf_stmt(kBpfRet | kBpfK, kSeccompRetErrno | kEperm));
    // [DENY]
    prog.push_back(bpf_stmt(kBpfRet | kBpfK, deny_action));

    return prog;
}

std::uint32_t SeccompPolicy::evaluate_filter(
    const std::vector<BpfInstruction>& program,
    const SeccompData& data) noexcept {
    std::uint32_t acc = 0;
    std::size_t pc = 0;
    const auto* raw = reinterpret_cast<const std::uint8_t*>(&data);

    while (pc < program.size()) {
        const BpfInstruction& ins = program[pc];
        ++pc;
        switch (ins.code) {
            case (kBpfLd | kBpfW | kBpfAbs): {
                if (ins.k + sizeof(std::uint32_t) > sizeof(SeccompData)) {
                    return kSeccompRetKillProc;
                }
                std::memcpy(&acc, raw + ins.k, sizeof(std::uint32_t));
                break;
            }
            case (kBpfAlu | kBpfAnd | kBpfK): {
                acc &= ins.k;
                break;
            }
            case (kBpfJmp | kBpfJeq | kBpfK): {
                pc += (acc == ins.k) ? ins.jt : ins.jf;
                break;
            }
            case (kBpfJmp | kBpfJset | kBpfK): {
                pc += ((acc & ins.k) != 0) ? ins.jt : ins.jf;
                break;
            }
            case (kBpfRet | kBpfK): {
                return ins.k;
            }
            default:
                return kSeccompRetKillProc;
        }
    }
    return kSeccompRetKillProc;
}

// ============================================================================
// AppSandbox
// ============================================================================

Status AppSandbox::validate_config(const SandboxConfig& cfg) noexcept {
    if (cfg.app_package_id.empty() || cfg.app_package_id.size() > 128) {
        return Status::ErrInval;
    }
    if (cfg.enable_mount_ns) {
        if (contains_traversal(cfg.rootfs_staging_dir) ||
            contains_traversal(cfg.system_image_dir) ||
            contains_traversal(cfg.app_data_dir)) {
            return Status::ErrInval;
        }
    }
    return Status::Ok;
}

Status AppSandbox::sanitize_fds(const std::vector<int>& keep_fds) noexcept {
#ifdef __linux__
    auto should_keep = [&](int fd) {
        if (fd <= 2) {
            return true;
        }
        return std::find(keep_fds.begin(), keep_fds.end(), fd) != keep_fds.end();
    };

    DIR* dir = ::opendir("/proc/self/fd");
    if (dir == nullptr) {
        return Status::ErrIo;
    }
    const int dir_fd = ::dirfd(dir);
    std::vector<int> to_close;
    while (struct dirent* ent = ::readdir(dir)) {
        if (ent->d_name[0] == '.') {
            continue;
        }
        char* endp = nullptr;
        const long fd = std::strtol(ent->d_name, &endp, 10);
        if (endp == ent->d_name || *endp != '\0' || fd < 0) {
            continue;
        }
        const int ifd = static_cast<int>(fd);
        if (ifd != dir_fd && !should_keep(ifd)) {
            to_close.push_back(ifd);
        }
    }
    ::closedir(dir);

    for (int fd : to_close) {
        (void)::close(fd);
    }
    return Status::Ok;
#else
    (void)keep_fds;
    return Status::Ok;
#endif
}

Status AppSandbox::enter(const SandboxConfig& cfg) noexcept {
    const Status cfg_st = validate_config(cfg);
    if (cfg_st != Status::Ok) {
        return cfg_st;
    }

#ifdef __linux__
    // 1. Close all unexpected host FDs before entering namespaces.
    const Status fd_st = sanitize_fds(cfg.keep_fds);
    if (fd_st != Status::Ok) {
        return fd_st;
    }

    const uid_t host_uid = ::geteuid();
    const gid_t host_gid = ::getegid();

    // 2. Enter Linux namespaces (User, Mount, IPC, UTS, optional Net).
    int ns_flags = 0;
    if (cfg.enable_user_ns)  ns_flags |= CLONE_NEWUSER;
    if (cfg.enable_mount_ns) ns_flags |= CLONE_NEWNS;
    if (cfg.enable_ipc_ns)   ns_flags |= CLONE_NEWIPC;
    if (cfg.enable_uts_ns)   ns_flags |= CLONE_NEWUTS;
    if (cfg.enable_net_ns)   ns_flags |= CLONE_NEWNET;

    if (ns_flags != 0 && ::unshare(ns_flags) != 0) {
        return Status::ErrPerm;
    }

    if (cfg.enable_user_ns) {
        // Required on modern Linux kernels before writing gid_map as unprivileged user.
        if (!write_proc_file("/proc/self/setgroups", "deny\n")) {
            return Status::ErrPerm;
        }
        char map_buf[128];
        std::snprintf(
            map_buf, sizeof(map_buf), "%u %u 1\n",
            cfg.sandbox_uid, static_cast<unsigned>(host_uid));
        if (!write_proc_file("/proc/self/uid_map", map_buf)) {
            return Status::ErrPerm;
        }
        std::snprintf(
            map_buf, sizeof(map_buf), "%u %u 1\n",
            cfg.sandbox_gid, static_cast<unsigned>(host_gid));
        if (!write_proc_file("/proc/self/gid_map", map_buf)) {
            return Status::ErrPerm;
        }
    }

    if (cfg.enable_uts_ns) {
        const char* host = "localhost";
        (void)::sethostname(host, std::strlen(host));
    }

    // 3. Isolate filesystem using private mount propagation + pivot_root.
    if (cfg.enable_mount_ns) {
        if (::mount(nullptr, "/", nullptr, MS_REC | MS_PRIVATE, nullptr) != 0) {
            return Status::ErrPerm;
        }
        // Make staging dir a mount point for pivot_root.
        if (::mount(cfg.rootfs_staging_dir.c_str(), cfg.rootfs_staging_dir.c_str(),
                    nullptr, MS_BIND | MS_REC, nullptr) != 0) {
            return Status::ErrPerm;
        }

        const std::string sys_dst  = cfg.rootfs_staging_dir + "/system";
        const std::string data_dst = cfg.rootfs_staging_dir + "/data";
        const std::string old_root = cfg.rootfs_staging_dir + "/.old_root";
        (void)::mkdir(sys_dst.c_str(), 0755);
        (void)::mkdir(data_dst.c_str(), 0700);
        (void)::mkdir(old_root.c_str(), 0700);

        // Bind-mount /system read-only, nosuid, nodev.
        if (::mount(cfg.system_image_dir.c_str(), sys_dst.c_str(), nullptr, MS_BIND, nullptr) != 0 ||
            ::mount(nullptr, sys_dst.c_str(), nullptr,
                    MS_BIND | MS_REMOUNT | MS_RDONLY | MS_NOSUID | MS_NODEV, nullptr) != 0) {
            return Status::ErrPerm;
        }

        // Bind-mount per-app /data read-write, nosuid, nodev, noexec.
        if (::mount(cfg.app_data_dir.c_str(), data_dst.c_str(), nullptr, MS_BIND, nullptr) != 0 ||
            ::mount(nullptr, data_dst.c_str(), nullptr,
                    MS_BIND | MS_REMOUNT | MS_NOSUID | MS_NODEV | MS_NOEXEC, nullptr) != 0) {
            return Status::ErrPerm;
        }

        if (::syscall(SYS_pivot_root, cfg.rootfs_staging_dir.c_str(), old_root.c_str()) != 0) {
            return Status::ErrPerm;
        }
        if (::chdir("/") != 0) {
            return Status::ErrPerm;
        }
        if (::umount2("/.old_root", MNT_DETACH) != 0) {
            return Status::ErrPerm;
        }
        (void)::rmdir("/.old_root");
    }

    // 4. Hardening: disable core dumps / ptrace attach, enforce rlimits, drop capabilities.
    if (::prctl(PR_SET_DUMPABLE, 0, 0, 0, 0) != 0) {
        return Status::ErrPerm;
    }

    struct rlimit lim{};
    lim.rlim_cur = lim.rlim_max = 0;
    (void)::setrlimit(RLIMIT_CORE, &lim);
    lim.rlim_cur = lim.rlim_max = cfg.rlimit_nofile;
    (void)::setrlimit(RLIMIT_NOFILE, &lim);
    lim.rlim_cur = lim.rlim_max = cfg.rlimit_as_bytes;
    (void)::setrlimit(RLIMIT_AS, &lim);
    lim.rlim_cur = lim.rlim_max = cfg.rlimit_fsize_bytes;
    (void)::setrlimit(RLIMIT_FSIZE, &lim);

    if (!drop_all_capabilities()) {
        return Status::ErrPerm;
    }

    // 5. Lock NO_NEW_PRIVS and install strict x86_64 seccomp-BPF allowlist.
    if (::prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0) {
        return Status::ErrPerm;
    }

    const auto filter = SeccompPolicy::build_x86_64_translator_filter(
        cfg.allow_memfd_jit, cfg.soft_errno_deny);
    struct sock_fprog prog{};
    prog.len = static_cast<unsigned short>(filter.size());
    prog.filter = const_cast<struct sock_filter*>(
        reinterpret_cast<const struct sock_filter*>(filter.data()));

    if (::syscall(SYS_seccomp, SECCOMP_SET_MODE_FILTER, 0, &prog) != 0) {
        return Status::ErrPerm;
    }

    return Status::Ok;
#else
    return Status::ErrNoSys;
#endif
}

} // namespace td::isolation
