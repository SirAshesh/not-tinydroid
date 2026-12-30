#pragma once

#include "td_isolation/memory_arena.hpp"
#include "td_isolation/types.hpp"

#include <array>
#include <cstddef>
#include <cstdint>
#include <functional>
#include <mutex>
#include <string>
#include <unordered_map>
#include <vector>

namespace td::isolation {

// ============================================================================
// ARM64 (asm-generic/unistd.h) Syscall Numbers
// ============================================================================
namespace arm64_sys {
inline constexpr std::uint64_t kOpenat        = 56;
inline constexpr std::uint64_t kClose         = 57;
inline constexpr std::uint64_t kRead          = 63;
inline constexpr std::uint64_t kWrite         = 64;
inline constexpr std::uint64_t kPread64       = 67;
inline constexpr std::uint64_t kPwrite64      = 68;
inline constexpr std::uint64_t kNewfstatat    = 79;
inline constexpr std::uint64_t kFstat         = 80;
inline constexpr std::uint64_t kExit          = 93;
inline constexpr std::uint64_t kExitGroup     = 94;
inline constexpr std::uint64_t kFutex         = 98;
inline constexpr std::uint64_t kRtSigaction   = 134;
inline constexpr std::uint64_t kRtSigprocmask = 135;
inline constexpr std::uint64_t kRtSigreturn   = 139;
inline constexpr std::uint64_t kUname         = 160;
inline constexpr std::uint64_t kGetpid        = 172;
inline constexpr std::uint64_t kGettid        = 178;
inline constexpr std::uint64_t kBrk           = 214;
inline constexpr std::uint64_t kMunmap        = 215;
inline constexpr std::uint64_t kClone         = 220;
inline constexpr std::uint64_t kMmap          = 222;
inline constexpr std::uint64_t kMprotect      = 226;
inline constexpr std::uint64_t kClone3        = 435;
} // namespace arm64_sys

// ============================================================================
// ARM64 Linux ABI Structures (Verified Size & Alignment)
// ============================================================================

// Exact layout of Linux `struct stat` on aarch64 (asm-generic/stat.h): 128 bytes.
// NOTE: Differs from x86_64 `struct stat` (144 bytes, swapped st_nlink/st_mode).
struct Arm64Stat {
    std::uint64_t st_dev = 0;
    std::uint64_t st_ino = 0;
    std::uint32_t st_mode = 0;
    std::uint32_t st_nlink = 0;
    std::uint32_t st_uid = 0;
    std::uint32_t st_gid = 0;
    std::uint64_t st_rdev = 0;
    std::uint64_t __pad1 = 0;
    std::int64_t  st_size = 0;
    std::int32_t  st_blksize = 0;
    std::int32_t  __pad2 = 0;
    std::int64_t  st_blocks = 0;
    std::int64_t  st_atime_sec = 0;
    std::int64_t  st_atime_nsec = 0;
    std::int64_t  st_mtime_sec = 0;
    std::int64_t  st_mtime_nsec = 0;
    std::int64_t  st_ctime_sec = 0;
    std::int64_t  st_ctime_nsec = 0;
    std::uint32_t __unused4 = 0;
    std::uint32_t __unused5 = 0;
};
static_assert(sizeof(Arm64Stat) == 128, "ARM64 struct stat ABI must be 128 bytes");

// Exact layout of kernel `struct sigaction` passed to rt_sigaction(2) on aarch64.
struct Arm64KernelSigAction {
    GuestAddr sa_handler = 0;
    std::uint64_t sa_flags = 0;
    GuestAddr sa_restorer = 0;
    std::uint64_t sa_mask = 0;
};
static_assert(sizeof(Arm64KernelSigAction) == 32, "ARM64 kernel sigaction must be 32 bytes");

struct Arm64Timespec {
    std::int64_t tv_sec = 0;
    std::int64_t tv_nsec = 0;
};
static_assert(sizeof(Arm64Timespec) == 16, "ARM64 timespec must be 16 bytes");

struct Arm64UtsName {
    char sysname[65]{};
    char nodename[65]{};
    char release[65]{};
    char version[65]{};
    char machine[65]{};
    char domainname[65]{};
};
static_assert(sizeof(Arm64UtsName) == 390, "Linux utsname must be 390 bytes");

// Neutral intermediate stat record for safe host->guest ABI translation.
struct HostStatInfo {
    std::uint64_t dev = 0;
    std::uint64_t ino = 0;
    std::uint32_t mode = 0;
    std::uint64_t nlink = 0;
    std::uint32_t uid = 0;
    std::uint32_t gid = 0;
    std::uint64_t rdev = 0;
    std::int64_t  size = 0;
    std::int64_t  blksize = 4096;
    std::int64_t  blocks = 0;
    std::int64_t  atime_sec = 0;
    std::int64_t  atime_nsec = 0;
    std::int64_t  mtime_sec = 0;
    std::int64_t  mtime_nsec = 0;
    std::int64_t  ctime_sec = 0;
    std::int64_t  ctime_nsec = 0;
};

// ARM64 AT_HWCAP bit definitions (arch/arm64/include/uapi/asm/hwcap.h).
namespace arm64_hwcap {
inline constexpr std::uint64_t kFp      = (1ULL << 0);
inline constexpr std::uint64_t kAsimd   = (1ULL << 1);
inline constexpr std::uint64_t kEvtstrm = (1ULL << 2);
inline constexpr std::uint64_t kAes     = (1ULL << 3);
inline constexpr std::uint64_t kPmull   = (1ULL << 4);
inline constexpr std::uint64_t kSha1    = (1ULL << 5);
inline constexpr std::uint64_t kSha2    = (1ULL << 6);
inline constexpr std::uint64_t kCrc32   = (1ULL << 7);
inline constexpr std::uint64_t kAtomics = (1ULL << 8);
inline constexpr std::uint64_t kFphp    = (1ULL << 9);
inline constexpr std::uint64_t kAsimdhp = (1ULL << 10);
inline constexpr std::uint64_t kCpuid   = (1ULL << 11);
inline constexpr std::uint64_t kAsimdrdm = (1ULL << 12);
inline constexpr std::uint64_t kLrcpc   = (1ULL << 15);
inline constexpr std::uint64_t kDcpop   = (1ULL << 16);
inline constexpr std::uint64_t kAsimddp = (1ULL << 20);
} // namespace arm64_hwcap

// ============================================================================
// Consistent Virtual ARM64 Hardware & Android Property Profile
// ============================================================================
class HardwareProfile {
public:
    struct Config {
        std::uint32_t cpu_cores = 4;
        std::uint64_t hwcap =
            arm64_hwcap::kFp | arm64_hwcap::kAsimd | arm64_hwcap::kEvtstrm |
            arm64_hwcap::kAes | arm64_hwcap::kPmull | arm64_hwcap::kSha1 |
            arm64_hwcap::kSha2 | arm64_hwcap::kCrc32 | arm64_hwcap::kAtomics |
            arm64_hwcap::kFphp | arm64_hwcap::kAsimdhp | arm64_hwcap::kCpuid |
            arm64_hwcap::kAsimdrdm | arm64_hwcap::kLrcpc | arm64_hwcap::kDcpop |
            arm64_hwcap::kAsimddp;
        std::uint64_t hwcap2 = 0;
        std::string kernel_release = "5.15.104-android13-8-g000000000000";
        std::string kernel_version = "#1 SMP PREEMPT Thu Jan 1 00:00:00 UTC 2026";
        std::string soc_hardware   = "tinydroid-arm64";
        std::uint32_t cpu_implementer = 0x41; // ARM Ltd.
        std::uint32_t cpu_variant     = 0x3;
        std::uint32_t cpu_part        = 0xd0b; // Cortex-A76 class profile
        std::uint32_t cpu_revision    = 0x1;
    };

    HardwareProfile();
    explicit HardwareProfile(Config cfg);

    [[nodiscard]] Arm64UtsName build_uname() const noexcept;
    [[nodiscard]] std::string render_proc_cpuinfo() const;
    [[nodiscard]] std::uint64_t hwcap() const noexcept { return cfg_.hwcap; }
    [[nodiscard]] std::uint64_t hwcap2() const noexcept { return cfg_.hwcap2; }

    // Android read-only system properties (e.g. ro.product.cpu.abi -> arm64-v8a).
    [[nodiscard]] bool get_android_property(const std::string& key, std::string& out_value) const;
    void set_android_property(std::string key, std::string value);

private:
    [[nodiscard]] std::string build_feature_string() const;

    Config cfg_;
    mutable std::mutex prop_mu_;
    std::unordered_map<std::string, std::string> props_;
};

// ============================================================================
// Virtual Signal Action Table (Per-Guest-Process)
// ============================================================================
class GuestSignalTable {
public:
    static constexpr std::uint32_t kMaxSignals = 64;

    [[nodiscard]] Status set_action(
        std::uint32_t signo,
        const Arm64KernelSigAction* new_act,
        Arm64KernelSigAction* old_act) noexcept;

    [[nodiscard]] bool get_action(
        std::uint32_t signo, Arm64KernelSigAction& out_act) const noexcept;

private:
    mutable std::mutex mu_;
    std::array<Arm64KernelSigAction, kMaxSignals + 1> actions_{};
};

// ============================================================================
// Validated Clone & Futex Request Snapshots (Double-Fetch-Free)
// ============================================================================
struct ValidatedCloneRequest {
    std::uint64_t flags = 0;
    GuestAddr child_stack = 0;
    GuestAddr parent_tid_ptr = 0;
    GuestAddr tls_ptr = 0;
    GuestAddr child_tid_ptr = 0;
};

struct ValidatedFutexRequest {
    GuestAddr uaddr = 0;
    std::uint32_t cmd = 0;
    bool is_private = false;
    bool is_realtime = false;
    std::uint32_t val = 0;
    bool has_timeout = false;
    Arm64Timespec timeout{};
    std::uint32_t val2 = 0;
    GuestAddr uaddr2 = 0;
    std::uint32_t val3 = 0;
};

// ============================================================================
// Virtual File Descriptor Entry for Intercepted /proc/* Files
// ============================================================================
enum class VirtualFdKind : std::uint8_t {
    ProcSelfMaps,
    ProcSelfMem,
    ProcCpuInfo,
};

struct VirtualFd {
    VirtualFdKind kind = VirtualFdKind::ProcSelfMaps;
    std::string snapshot; // Immutable snapshot taken at open() for text procfs files
    std::size_t offset = 0;
};

// ============================================================================
// SyscallBridge: Safe ARM64 -> Host x86_64 Syscall Translator
// ============================================================================
class SyscallBridge {
public:
    using CloneCallback = std::function<std::int64_t(const ValidatedCloneRequest&)>;
    using FutexCallback = std::function<std::int64_t(const ValidatedFutexRequest&)>;
    using SigReturnCallback = std::function<std::int64_t(Arm64CpuState&)>;

    SyscallBridge(MemoryArena& arena, HardwareProfile& hw, GuestSignalTable& sigs);

    // Converts a host stat snapshot safely into the 128-byte ARM64 ABI struct stat.
    [[nodiscard]] static Arm64Stat convert_stat_host_to_arm64(const HostStatInfo& src) noexcept;

    // Canonicalizes a guest path (resolves `.` and `..`, collapses `//`) to prevent
    // path-traversal bypasses against virtual `/proc` interception.
    [[nodiscard]] static std::string canonicalize_guest_path(const std::string& raw_path);

    // Validates and snapshots ARM64 clone(flags, stack, ptid, tls, ctid) arguments.
    // Explicitly resolves the ARM64 vs x86_64 (tls <-> ctid) argument swap.
    [[nodiscard]] Status validate_clone_args(
        std::uint64_t flags,
        GuestAddr stack,
        GuestAddr ptid,
        GuestAddr tls,
        GuestAddr ctid,
        ValidatedCloneRequest& out) const noexcept;

    // Validates and snapshots ARM64 futex(uaddr, op, val, timeout_or_val2, uaddr2, val3).
    [[nodiscard]] Status validate_futex_args(
        GuestAddr uaddr,
        std::uint32_t op,
        std::uint32_t val,
        GuestAddr timeout_or_val2,
        GuestAddr uaddr2,
        std::uint32_t val3,
        ValidatedFutexRequest& out) const noexcept;

    void set_clone_callback(CloneCallback cb) { clone_cb_ = std::move(cb); }
    void set_futex_callback(FutexCallback cb) { futex_cb_ = std::move(cb); }
    void set_sigreturn_callback(SigReturnCallback cb) { sigreturn_cb_ = std::move(cb); }

    // Main ARM64 SVC #0 dispatcher:
    // Reads syscall number from cpu.x[8] and args from cpu.x[0..5],
    // writes negative errno or return value into cpu.x[0].
    std::int64_t dispatch(Arm64CpuState& cpu, std::uint32_t guest_pid, std::uint32_t guest_tid);

private:
    static constexpr std::int32_t kVirtualFdBase = 0x4000'0000;

    std::int64_t handle_openat(const Arm64CpuState& cpu, std::uint32_t guest_pid);
    std::int64_t handle_close(std::int32_t fd);
    std::int64_t handle_read(std::int32_t fd, GuestAddr buf, std::size_t count);
    std::int64_t handle_pread64(std::int32_t fd, GuestAddr buf, std::size_t count, std::uint64_t off);
    std::int64_t handle_pwrite64(std::int32_t fd, GuestAddr buf, std::size_t count, std::uint64_t off);
    std::int64_t handle_fstat(std::int32_t fd, GuestAddr statbuf);
    std::int64_t handle_uname(GuestAddr uts_ptr);
    std::int64_t handle_rt_sigaction(
        std::uint32_t signo, GuestAddr act_ptr, GuestAddr oldact_ptr, std::size_t sigsetsize);
    std::int64_t handle_mmap(
        GuestAddr addr, std::size_t len, std::uint32_t prot, std::uint32_t flags,
        std::int32_t fd, std::uint64_t offset);
    std::int64_t handle_mprotect(GuestAddr addr, std::size_t len, std::uint32_t prot);
    std::int64_t handle_munmap(GuestAddr addr, std::size_t len);

    MemoryArena& arena_;
    HardwareProfile& hw_;
    GuestSignalTable& sigs_;

    CloneCallback clone_cb_;
    FutexCallback futex_cb_;
    SigReturnCallback sigreturn_cb_;

    mutable std::mutex vfd_mu_;
    std::int32_t next_vfd_ = kVirtualFdBase;
    std::unordered_map<std::int32_t, VirtualFd> vfds_;
};

} // namespace td::isolation
