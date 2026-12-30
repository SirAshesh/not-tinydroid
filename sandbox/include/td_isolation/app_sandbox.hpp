#pragma once

#include "td_isolation/types.hpp"

#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace td::isolation {

// Binary-compatible with Linux `struct sock_filter` (<linux/filter.h>).
struct BpfInstruction {
    std::uint16_t code = 0;
    std::uint8_t  jt = 0;
    std::uint8_t  jf = 0;
    std::uint32_t k = 0;
};
static_assert(sizeof(BpfInstruction) == 8, "struct sock_filter must be 8 bytes");

// Binary-compatible with Linux `struct seccomp_data` (<linux/seccomp.h>).
struct SeccompData {
    std::int32_t  nr = 0;
    std::uint32_t arch = 0;
    std::uint64_t instruction_pointer = 0;
    std::uint64_t args[6]{};
};
static_assert(sizeof(SeccompData) == 64, "struct seccomp_data must be 64 bytes");

inline constexpr std::uint32_t kAuditArchX86_64    = 0xC000003EU;
inline constexpr std::uint32_t kSeccompRetKillProc = 0x80000000U;
inline constexpr std::uint32_t kSeccompRetErrno    = 0x00050000U;
inline constexpr std::uint32_t kSeccompRetAllow    = 0x7FFF0000U;

struct SandboxConfig {
    std::string app_package_id;       // e.g., "com.example.game"
    std::string rootfs_staging_dir;   // Per-app isolated rootfs directory
    std::string system_image_dir;     // Read-only Android /system image path
    std::string app_data_dir;         // Per-app private /data/data/<pkg> path

    std::uint32_t sandbox_uid = 10000; // Unprivileged Android app UID inside userns
    std::uint32_t sandbox_gid = 10000;

    bool enable_user_ns   = true;
    bool enable_mount_ns  = true;
    bool enable_ipc_ns    = true;
    bool enable_uts_ns    = true;
    bool enable_net_ns    = false;    // Optional network namespace isolation
    bool allow_memfd_jit  = true;     // Allow memfd_create for W^X dual-mapped JIT
    bool soft_errno_deny  = false;    // false => SECCOMP_RET_KILL_PROCESS (production)

    // Resource limits (defense against DoS / fork-bomb / core-dump leakage).
    std::uint64_t rlimit_nofile = 4096;
    std::uint64_t rlimit_as_bytes = 8ULL * 1024ULL * 1024ULL * 1024ULL; // 8 GiB VA cap
    std::uint64_t rlimit_fsize_bytes = 512ULL * 1024ULL * 1024ULL;      // 512 MiB max file

    // Explicit host FDs to preserve across FD sanitization (e.g., IPC broker socket).
    std::vector<int> keep_fds;
};

// Compiles and verifies a strict x86_64 seccomp-BPF allowlist program.
class SeccompPolicy {
public:
    // Builds a minimal x86_64 allowlist policy that:
    // 1. Verifies AUDIT_ARCH_X86_64 (blocks i386/int 0x80 confusion)
    // 2. Blocks x32 ABI syscalls (nr & 0x40000000)
    // 3. Enforces W^X at kernel level: denies mmap/mprotect with (PROT_WRITE|PROT_EXEC)
    // 4. Allows only minimal syscalls needed by the translator runtime
    // 5. Kills (or returns EPERM) on all other syscalls (execve, ptrace, bpf, io_uring, etc.)
    [[nodiscard]] static std::vector<BpfInstruction> build_x86_64_translator_filter(
        bool allow_memfd_jit,
        bool soft_errno_deny);

    // Portable classic-BPF interpreter to verify compiled policy behavior in unit tests.
    [[nodiscard]] static std::uint32_t evaluate_filter(
        const std::vector<BpfInstruction>& program,
        const SeccompData& data) noexcept;
};

// Per-application Linux sandbox orchestrator.
class AppSandbox {
public:
    // Validates configuration paths (rejects empty paths or path traversal `..`).
    [[nodiscard]] static Status validate_config(const SandboxConfig& cfg) noexcept;

    // Closes all inherited host file descriptors except stdin/stdout/stderr and `keep_fds`.
    [[nodiscard]] static Status sanitize_fds(const std::vector<int>& keep_fds) noexcept;

    // Enters the full per-application sandbox:
    //   1. Validate config & sanitize inherited FDs
    //   2. Enter User / Mount / IPC / UTS (+ optional Net) namespaces & map unprivileged UID/GID
    //   3. Construct read-only /system + noexec /data rootfs & pivot_root
    //   4. Drop all Linux capabilities, set PR_SET_DUMPABLE(0), apply rlimits
    //   5. Lock PR_SET_NO_NEW_PRIVS(1) & install seccomp-BPF filter
    //
    // Must be invoked in a freshly forked single-threaded child process before
    // loading untrusted guest code.
    [[nodiscard]] static Status enter(const SandboxConfig& cfg) noexcept;
};

} // namespace td::isolation
