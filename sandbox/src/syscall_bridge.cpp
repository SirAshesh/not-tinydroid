#include "td_isolation/syscall_bridge.hpp"

#include <algorithm>
#include <cstring>
#include <sstream>

namespace td::isolation {

namespace {

// Linux clone flag constants (uapi/linux/sched.h).
constexpr std::uint64_t kCloneVm             = 0x00000100ULL;
constexpr std::uint64_t kCloneFs             = 0x00000200ULL;
constexpr std::uint64_t kCloneFiles          = 0x00000400ULL;
constexpr std::uint64_t kCloneSighand        = 0x00000800ULL;
constexpr std::uint64_t kCloneThread         = 0x00010000ULL;
constexpr std::uint64_t kCloneSysvsem        = 0x00040000ULL;
constexpr std::uint64_t kCloneSettls         = 0x00080000ULL;
constexpr std::uint64_t kCloneParentSettid   = 0x00100000ULL;
constexpr std::uint64_t kCloneChildCleartid  = 0x00200000ULL;
constexpr std::uint64_t kCloneDetached       = 0x00400000ULL;
constexpr std::uint64_t kCloneChildSettid    = 0x01000000ULL;
constexpr std::uint64_t kCloneAllowedThreadMask =
    kCloneVm | kCloneFs | kCloneFiles | kCloneSighand | kCloneThread |
    kCloneSysvsem | kCloneSettls | kCloneParentSettid | kCloneChildCleartid |
    kCloneDetached | kCloneChildSettid | 0xFFULL; // lower 8 bits = exit signal

// Linux futex constants (uapi/linux/futex.h).
constexpr std::uint32_t kFutexWait         = 0;
constexpr std::uint32_t kFutexWake         = 1;
constexpr std::uint32_t kFutexRequeue      = 3;
constexpr std::uint32_t kFutexCmpRequeue   = 4;
constexpr std::uint32_t kFutexLockPi       = 6;
constexpr std::uint32_t kFutexUnlockPi     = 7;
constexpr std::uint32_t kFutexWaitBitset   = 9;
constexpr std::uint32_t kFutexWakeBitset   = 10;
constexpr std::uint32_t kFutexPrivateFlag  = 128;
constexpr std::uint32_t kFutexClockRealtime = 256;
constexpr std::uint32_t kFutexCmdMask      = ~(kFutexPrivateFlag | kFutexClockRealtime);

// Linux mmap flags.
constexpr std::uint32_t kMapShared    = 0x01;
constexpr std::uint32_t kMapFixed     = 0x10;
constexpr std::uint32_t kMapAnonymous = 0x20;

// Linux rt_sigaction flags allowed for guest handlers.
constexpr std::uint64_t kSaNocldstop = 0x00000001ULL;
constexpr std::uint64_t kSaNocldwait = 0x00000002ULL;
constexpr std::uint64_t kSaSiginfo   = 0x00000004ULL;
constexpr std::uint64_t kSaRestorer  = 0x04000000ULL;
constexpr std::uint64_t kSaOnstack   = 0x08000000ULL;
constexpr std::uint64_t kSaRestart   = 0x10000000ULL;
constexpr std::uint64_t kSaNodefer   = 0x40000000ULL;
constexpr std::uint64_t kSaResethand = 0x80000000ULL;
constexpr std::uint64_t kSaAllowedMask =
    kSaNocldstop | kSaNocldwait | kSaSiginfo | kSaRestorer |
    kSaOnstack | kSaRestart | kSaNodefer | kSaResethand;

constexpr std::uint32_t kSigKill = 9;
constexpr std::uint32_t kSigStop = 19;

void copy_cstr_bounded(char* dst, std::size_t dst_size, const std::string& src) noexcept {
    if (dst_size == 0) {
        return;
    }
    const std::size_t n = (std::min)(src.size(), dst_size - 1);
    std::memcpy(dst, src.data(), n);
    dst[n] = '\0';
}

bool is_valid_timespec(const Arm64Timespec& ts) noexcept {
    return ts.tv_sec >= 0 && ts.tv_nsec >= 0 && ts.tv_nsec < 1'000'000'000LL;
}

} // namespace

// ============================================================================
// HardwareProfile
// ============================================================================

HardwareProfile::HardwareProfile() : HardwareProfile(Config{}) {}

HardwareProfile::HardwareProfile(Config cfg) : cfg_(std::move(cfg)) {
    // Populate consistent AArch64 Android properties.
    props_["ro.product.cpu.abi"]       = "arm64-v8a";
    props_["ro.product.cpu.abilist"]   = "arm64-v8a";
    props_["ro.product.cpu.abilist64"] = "arm64-v8a";
    props_["ro.product.cpu.abilist32"] = "";
    props_["ro.arch"]                  = "arm64";
    props_["ro.hardware"]              = cfg_.soc_hardware;
    props_["ro.bionic.arch"]           = "arm64";
    props_["ro.bionic.cpu_variant"]    = "cortex-a76";
    props_["ro.build.version.sdk"]     = "30";
    props_["ro.build.version.release"] = "11";
}

Arm64UtsName HardwareProfile::build_uname() const noexcept {
    Arm64UtsName u{};
    copy_cstr_bounded(u.sysname, sizeof(u.sysname), "Linux");
    copy_cstr_bounded(u.nodename, sizeof(u.nodename), "localhost");
    copy_cstr_bounded(u.release, sizeof(u.release), cfg_.kernel_release);
    copy_cstr_bounded(u.version, sizeof(u.version), cfg_.kernel_version);
    copy_cstr_bounded(u.machine, sizeof(u.machine), "aarch64");
    copy_cstr_bounded(u.domainname, sizeof(u.domainname), "(none)");
    return u;
}

std::string HardwareProfile::build_feature_string() const {
    struct Entry {
        std::uint64_t bit;
        const char* name;
    };
    static constexpr Entry kFeatures[] = {
        {arm64_hwcap::kFp,       "fp"},
        {arm64_hwcap::kAsimd,    "asimd"},
        {arm64_hwcap::kEvtstrm,  "evtstrm"},
        {arm64_hwcap::kAes,      "aes"},
        {arm64_hwcap::kPmull,    "pmull"},
        {arm64_hwcap::kSha1,     "sha1"},
        {arm64_hwcap::kSha2,     "sha2"},
        {arm64_hwcap::kCrc32,    "crc32"},
        {arm64_hwcap::kAtomics,  "atomics"},
        {arm64_hwcap::kFphp,     "fphp"},
        {arm64_hwcap::kAsimdhp,  "asimdhp"},
        {arm64_hwcap::kCpuid,    "cpuid"},
        {arm64_hwcap::kAsimdrdm, "asimdrdm"},
        {arm64_hwcap::kLrcpc,    "lrcpc"},
        {arm64_hwcap::kDcpop,    "dcpop"},
        {arm64_hwcap::kAsimddp,  "asimddp"},
    };

    std::string out;
    for (const auto& f : kFeatures) {
        if ((cfg_.hwcap & f.bit) != 0) {
            if (!out.empty()) {
                out.push_back(' ');
            }
            out.append(f.name);
        }
    }
    return out;
}

std::string HardwareProfile::render_proc_cpuinfo() const {
    const std::string features = build_feature_string();
    const std::uint32_t cores = (std::max)(1U, (std::min)(cfg_.cpu_cores, 64U));

    std::ostringstream oss;
    oss << "Processor\t: AArch64 Processor rev " << cfg_.cpu_revision << " (aarch64)\n";
    for (std::uint32_t i = 0; i < cores; ++i) {
        oss << "processor\t: " << i << "\n"
            << "BogoMIPS\t: 38.40\n"
            << "Features\t: " << features << "\n"
            << "CPU implementer\t: 0x" << std::hex << cfg_.cpu_implementer << std::dec << "\n"
            << "CPU architecture: 8\n"
            << "CPU variant\t: 0x" << std::hex << cfg_.cpu_variant << std::dec << "\n"
            << "CPU part\t: 0x" << std::hex << cfg_.cpu_part << std::dec << "\n"
            << "CPU revision\t: " << cfg_.cpu_revision << "\n\n";
    }
    oss << "Hardware\t: " << cfg_.soc_hardware << "\n";
    return oss.str();
}

bool HardwareProfile::get_android_property(const std::string& key, std::string& out_value) const {
    std::lock_guard<std::mutex> lock(prop_mu_);
    auto it = props_.find(key);
    if (it == props_.end()) {
        return false;
    }
    out_value = it->second;
    return true;
}

void HardwareProfile::set_android_property(std::string key, std::string value) {
    std::lock_guard<std::mutex> lock(prop_mu_);
    props_[std::move(key)] = std::move(value);
}

// ============================================================================
// GuestSignalTable
// ============================================================================

Status GuestSignalTable::set_action(
    std::uint32_t signo,
    const Arm64KernelSigAction* new_act,
    Arm64KernelSigAction* old_act) noexcept {
    if (signo == 0 || signo > kMaxSignals || signo == kSigKill || signo == kSigStop) {
        return Status::ErrInval;
    }

    std::lock_guard<std::mutex> lock(mu_);
    if (old_act != nullptr) {
        *old_act = actions_[signo];
    }
    if (new_act != nullptr) {
        Arm64KernelSigAction sanitized = *new_act;
        sanitized.sa_flags &= kSaAllowedMask;
        // SIGKILL and SIGSTOP can never be masked.
        sanitized.sa_mask &= ~((1ULL << (kSigKill - 1)) | (1ULL << (kSigStop - 1)));
        actions_[signo] = sanitized;
    }
    return Status::Ok;
}

bool GuestSignalTable::get_action(
    std::uint32_t signo, Arm64KernelSigAction& out_act) const noexcept {
    if (signo == 0 || signo > kMaxSignals) {
        return false;
    }
    std::lock_guard<std::mutex> lock(mu_);
    out_act = actions_[signo];
    return true;
}

// ============================================================================
// SyscallBridge
// ============================================================================

SyscallBridge::SyscallBridge(MemoryArena& arena, HardwareProfile& hw, GuestSignalTable& sigs)
    : arena_(arena), hw_(hw), sigs_(sigs) {}

Arm64Stat SyscallBridge::convert_stat_host_to_arm64(const HostStatInfo& src) noexcept {
    Arm64Stat dst{};
    dst.st_dev        = src.dev;
    dst.st_ino        = src.ino;
    dst.st_mode       = src.mode;
    dst.st_nlink      = static_cast<std::uint32_t>(
        (std::min)(src.nlink, static_cast<std::uint64_t>(0xFFFF'FFFFULL)));
    dst.st_uid        = src.uid;
    dst.st_gid        = src.gid;
    dst.st_rdev       = src.rdev;
    dst.__pad1        = 0;
    dst.st_size       = src.size;
    dst.st_blksize    = static_cast<std::int32_t>(src.blksize);
    dst.__pad2        = 0;
    dst.st_blocks     = src.blocks;
    dst.st_atime_sec  = src.atime_sec;
    dst.st_atime_nsec = src.atime_nsec;
    dst.st_mtime_sec  = src.mtime_sec;
    dst.st_mtime_nsec = src.mtime_nsec;
    dst.st_ctime_sec  = src.ctime_sec;
    dst.st_ctime_nsec = src.ctime_nsec;
    dst.__unused4     = 0;
    dst.__unused5     = 0;
    return dst;
}

std::string SyscallBridge::canonicalize_guest_path(const std::string& raw_path) {
    if (raw_path.empty()) {
        return {};
    }
    std::vector<std::string> parts;
    std::size_t i = 0;
    const std::size_t n = raw_path.size();
    while (i < n) {
        while (i < n && raw_path[i] == '/') {
            ++i;
        }
        if (i >= n) {
            break;
        }
        std::size_t start = i;
        while (i < n && raw_path[i] != '/') {
            ++i;
        }
        std::string token = raw_path.substr(start, i - start);
        if (token == ".") {
            continue;
        }
        if (token == "..") {
            if (!parts.empty()) {
                parts.pop_back();
            }
            continue;
        }
        parts.push_back(std::move(token));
    }

    std::string out;
    if (raw_path[0] == '/') {
        out.push_back('/');
    }
    for (std::size_t idx = 0; idx < parts.size(); ++idx) {
        if (idx > 0) {
            out.push_back('/');
        }
        out.append(parts[idx]);
    }
    return out;
}

Status SyscallBridge::validate_clone_args(
    std::uint64_t flags,
    GuestAddr stack,
    GuestAddr ptid,
    GuestAddr tls,
    GuestAddr ctid,
    ValidatedCloneRequest& out) const noexcept {
    // Reject any disallowed namespace, ptrace, or kernel-internal flags.
    if ((flags & ~kCloneAllowedThreadMask) != 0) {
        return Status::ErrPerm;
    }

    // Require standard pthread-style thread creation inside sandboxed guest process.
    const std::uint64_t required = kCloneVm | kCloneSighand | kCloneThread;
    if ((flags & required) != required) {
        return Status::ErrPerm;
    }

    // Validate child stack pointer (must be 16-byte aligned and writable in guest arena).
    if (stack == 0 || (stack & 0xFULL) != 0) {
        return Status::ErrInval;
    }
    if (stack < arena_.guest_base() + 16 || !arena_.check_permissions(stack - 16, 16, kProtWrite)) {
        return Status::ErrFault;
    }

    if ((flags & kCloneParentSettid) != 0) {
        if ((ptid & 3ULL) != 0 || !arena_.check_permissions(ptid, sizeof(std::int32_t), kProtWrite)) {
            return Status::ErrFault;
        }
    }
    if ((flags & (kCloneChildSettid | kCloneChildCleartid)) != 0) {
        if ((ctid & 3ULL) != 0 || !arena_.check_permissions(ctid, sizeof(std::int32_t), kProtWrite)) {
            return Status::ErrFault;
        }
    }
    if ((flags & kCloneSettls) != 0 && tls != 0) {
        if (!arena_.validate_guest_range(tls, 8)) {
            return Status::ErrFault;
        }
    }

    out.flags = flags;
    out.child_stack = stack;
    out.parent_tid_ptr = ptid;
    out.tls_ptr = tls;
    out.child_tid_ptr = ctid;
    return Status::Ok;
}

Status SyscallBridge::validate_futex_args(
    GuestAddr uaddr,
    std::uint32_t op,
    std::uint32_t val,
    GuestAddr timeout_or_val2,
    GuestAddr uaddr2,
    std::uint32_t val3,
    ValidatedFutexRequest& out) const noexcept {
    // Linux requires futex word to be 4-byte aligned and accessible in guest space.
    if ((uaddr & 3ULL) != 0) {
        return Status::ErrInval;
    }
    if (!arena_.check_permissions(uaddr, sizeof(std::uint32_t), kProtRead)) {
        return Status::ErrFault;
    }

    const std::uint32_t cmd = op & kFutexCmdMask;
    switch (cmd) {
        case kFutexWait:
        case kFutexWake:
        case kFutexRequeue:
        case kFutexCmpRequeue:
        case kFutexLockPi:
        case kFutexUnlockPi:
        case kFutexWaitBitset:
        case kFutexWakeBitset:
            break;
        default:
            return Status::ErrNoSys;
    }

    ValidatedFutexRequest req{};
    req.uaddr = uaddr;
    req.cmd = cmd;
    req.is_private = (op & kFutexPrivateFlag) != 0;
    req.is_realtime = (op & kFutexClockRealtime) != 0;
    req.val = val;
    req.val3 = val3;

    if (cmd == kFutexWait || cmd == kFutexWaitBitset || cmd == kFutexLockPi) {
        if (timeout_or_val2 != 0) {
            // Single-copy snapshot to eliminate TOCTOU on timespec.
            Arm64Timespec ts{};
            const Status st = arena_.copy_from_guest(&ts, timeout_or_val2, sizeof(ts));
            if (st != Status::Ok) {
                return st;
            }
            if (!is_valid_timespec(ts)) {
                return Status::ErrInval;
            }
            req.has_timeout = true;
            req.timeout = ts;
        }
    } else if (cmd == kFutexRequeue || cmd == kFutexCmpRequeue) {
        if ((uaddr2 & 3ULL) != 0 ||
            !arena_.check_permissions(uaddr2, sizeof(std::uint32_t), kProtRead)) {
            return Status::ErrFault;
        }
        req.val2 = static_cast<std::uint32_t>(timeout_or_val2);
        req.uaddr2 = uaddr2;
    }

    out = req;
    return Status::Ok;
}

std::int64_t SyscallBridge::handle_openat(const Arm64CpuState& cpu, std::uint32_t guest_pid) {
    const GuestAddr path_ptr = cpu.x[1];
    std::string raw_path;
    const Status st = arena_.read_guest_cstring(path_ptr, 4096, raw_path);
    if (st != Status::Ok) {
        return static_cast<std::int64_t>(st);
    }

    const std::string canon = canonicalize_guest_path(raw_path);
    const std::string pid_prefix = "/proc/" + std::to_string(guest_pid);

    VirtualFd vfd{};
    bool matched = false;
    if (canon == "/proc/self/maps" || canon == pid_prefix + "/maps") {
        vfd.kind = VirtualFdKind::ProcSelfMaps;
        vfd.snapshot = arena_.render_proc_maps();
        matched = true;
    } else if (canon == "/proc/self/mem" || canon == pid_prefix + "/mem") {
        vfd.kind = VirtualFdKind::ProcSelfMem;
        matched = true;
    } else if (canon == "/proc/cpuinfo") {
        vfd.kind = VirtualFdKind::ProcCpuInfo;
        vfd.snapshot = hw_.render_proc_cpuinfo();
        matched = true;
    } else if (canon.rfind("/proc/", 0) == 0) {
        // Deny raw host /proc access by default to prevent host architecture leakage.
        return static_cast<std::int64_t>(Status::ErrNoEnt);
    }

    if (!matched) {
        // Non-virtual paths are delegated to the sandboxed VFS layer (not raw host FS).
        return static_cast<std::int64_t>(Status::ErrNoSys);
    }

    std::lock_guard<std::mutex> lock(vfd_mu_);
    const std::int32_t fd = next_vfd_++;
    vfds_.emplace(fd, std::move(vfd));
    return fd;
}

std::int64_t SyscallBridge::handle_close(std::int32_t fd) {
    std::lock_guard<std::mutex> lock(vfd_mu_);
    auto it = vfds_.find(fd);
    if (it == vfds_.end()) {
        return static_cast<std::int64_t>(Status::ErrNoSys);
    }
    vfds_.erase(it);
    return 0;
}

std::int64_t SyscallBridge::handle_read(std::int32_t fd, GuestAddr buf, std::size_t count) {
    std::lock_guard<std::mutex> lock(vfd_mu_);
    auto it = vfds_.find(fd);
    if (it == vfds_.end()) {
        return static_cast<std::int64_t>(Status::ErrNoSys);
    }
    if (it->second.kind == VirtualFdKind::ProcSelfMem) {
        return static_cast<std::int64_t>(Status::ErrIo);
    }
    const auto& snap = it->second.snapshot;
    if (it->second.offset >= snap.size() || count == 0) {
        return 0;
    }
    const std::size_t avail = snap.size() - it->second.offset;
    const std::size_t n = (std::min)(avail, count);
    const Status st = arena_.copy_to_guest(buf, snap.data() + it->second.offset, n);
    if (st != Status::Ok) {
        return static_cast<std::int64_t>(st);
    }
    it->second.offset += n;
    return static_cast<std::int64_t>(n);
}

std::int64_t SyscallBridge::handle_pread64(
    std::int32_t fd, GuestAddr buf, std::size_t count, std::uint64_t off) {
    VirtualFdKind kind{};
    std::string snap_copy;
    {
        std::lock_guard<std::mutex> lock(vfd_mu_);
        auto it = vfds_.find(fd);
        if (it == vfds_.end()) {
            return static_cast<std::int64_t>(Status::ErrNoSys);
        }
        kind = it->second.kind;
        if (kind != VirtualFdKind::ProcSelfMem) {
            snap_copy = it->second.snapshot;
        }
    }

    if (kind == VirtualFdKind::ProcSelfMem) {
        // Bound single read chunk to prevent unbounded host temporary allocation.
        constexpr std::size_t kMaxChunk = 1024ULL * 1024ULL;
        const std::size_t clamped = (std::min)(count, kMaxChunk);
        std::vector<std::uint8_t> tmp(clamped);
        const std::ptrdiff_t n = arena_.proc_mem_pread(tmp.data(), clamped, off);
        if (n < 0) {
            return n;
        }
        const Status st = arena_.copy_to_guest(buf, tmp.data(), static_cast<std::size_t>(n));
        if (st != Status::Ok) {
            return static_cast<std::int64_t>(st);
        }
        return n;
    }

    if (off >= snap_copy.size() || count == 0) {
        return 0;
    }
    const std::size_t n = (std::min)(snap_copy.size() - static_cast<std::size_t>(off), count);
    const Status st = arena_.copy_to_guest(buf, snap_copy.data() + off, n);
    if (st != Status::Ok) {
        return static_cast<std::int64_t>(st);
    }
    return static_cast<std::int64_t>(n);
}

std::int64_t SyscallBridge::handle_pwrite64(
    std::int32_t fd, GuestAddr buf, std::size_t count, std::uint64_t off) {
    VirtualFdKind kind{};
    {
        std::lock_guard<std::mutex> lock(vfd_mu_);
        auto it = vfds_.find(fd);
        if (it == vfds_.end()) {
            return static_cast<std::int64_t>(Status::ErrNoSys);
        }
        kind = it->second.kind;
    }

    if (kind != VirtualFdKind::ProcSelfMem) {
        return static_cast<std::int64_t>(Status::ErrAccess);
    }

    constexpr std::size_t kMaxChunk = 1024ULL * 1024ULL;
    const std::size_t clamped = (std::min)(count, kMaxChunk);
    std::vector<std::uint8_t> tmp(clamped);
    const Status st = arena_.copy_from_guest(tmp.data(), buf, clamped);
    if (st != Status::Ok) {
        return static_cast<std::int64_t>(st);
    }
    return arena_.proc_mem_pwrite(tmp.data(), clamped, off);
}

std::int64_t SyscallBridge::handle_fstat(std::int32_t fd, GuestAddr statbuf) {
    HostStatInfo info{};
    {
        std::lock_guard<std::mutex> lock(vfd_mu_);
        auto it = vfds_.find(fd);
        if (it == vfds_.end()) {
            return static_cast<std::int64_t>(Status::ErrNoSys);
        }
        info.mode = 0100444; // S_IFREG | 0444
        info.nlink = 1;
        info.blksize = 4096;
        info.size = static_cast<std::int64_t>(it->second.snapshot.size());
    }
    const Arm64Stat a64 = convert_stat_host_to_arm64(info);
    const Status st = arena_.copy_to_guest(statbuf, &a64, sizeof(a64));
    return st == Status::Ok ? 0 : static_cast<std::int64_t>(st);
}

std::int64_t SyscallBridge::handle_uname(GuestAddr uts_ptr) {
    const Arm64UtsName uts = hw_.build_uname();
    const Status st = arena_.copy_to_guest(uts_ptr, &uts, sizeof(uts));
    return st == Status::Ok ? 0 : static_cast<std::int64_t>(st);
}

std::int64_t SyscallBridge::handle_rt_sigaction(
    std::uint32_t signo, GuestAddr act_ptr, GuestAddr oldact_ptr, std::size_t sigsetsize) {
    if (sigsetsize != sizeof(std::uint64_t)) {
        return static_cast<std::int64_t>(Status::ErrInval);
    }

    Arm64KernelSigAction new_act{};
    Arm64KernelSigAction old_act{};
    bool has_new = false;
    if (act_ptr != 0) {
        const Status st = arena_.copy_from_guest(&new_act, act_ptr, sizeof(new_act));
        if (st != Status::Ok) {
            return static_cast<std::int64_t>(st);
        }
        has_new = true;
    }

    const Status st = sigs_.set_action(
        signo, has_new ? &new_act : nullptr, oldact_ptr != 0 ? &old_act : nullptr);
    if (st != Status::Ok) {
        return static_cast<std::int64_t>(st);
    }

    if (oldact_ptr != 0) {
        const Status copy_st = arena_.copy_to_guest(oldact_ptr, &old_act, sizeof(old_act));
        if (copy_st != Status::Ok) {
            return static_cast<std::int64_t>(copy_st);
        }
    }
    return 0;
}

std::int64_t SyscallBridge::handle_mmap(
    GuestAddr addr, std::size_t len, std::uint32_t prot, std::uint32_t flags,
    std::int32_t fd, std::uint64_t offset) {
    if (!is_page_aligned(offset)) {
        return static_cast<std::int64_t>(Status::ErrInval);
    }
    const bool is_anon = (flags & kMapAnonymous) != 0 || fd < 0;
    const bool is_shared = (flags & kMapShared) != 0;
    const bool is_fixed = (flags & kMapFixed) != 0;
    if (!is_anon) {
        // File-backed mmap goes through VFS loader path with verified inode/path.
        return static_cast<std::int64_t>(Status::ErrNoSys);
    }

    GuestAddr mapped = 0;
    const Status st = arena_.map_region(
        addr, len, prot, is_shared, is_fixed, "[anon:mmap]", mapped, 0, 0);
    if (st != Status::Ok) {
        return static_cast<std::int64_t>(st);
    }
    return static_cast<std::int64_t>(mapped);
}

std::int64_t SyscallBridge::handle_mprotect(GuestAddr addr, std::size_t len, std::uint32_t prot) {
    const Status st = arena_.protect_region(addr, len, prot);
    return st == Status::Ok ? 0 : static_cast<std::int64_t>(st);
}

std::int64_t SyscallBridge::handle_munmap(GuestAddr addr, std::size_t len) {
    const Status st = arena_.unmap_region(addr, len);
    return st == Status::Ok ? 0 : static_cast<std::int64_t>(st);
}

std::int64_t SyscallBridge::dispatch(
    Arm64CpuState& cpu, std::uint32_t guest_pid, std::uint32_t guest_tid) {
    const std::uint64_t nr = cpu.x[8];
    std::int64_t ret = static_cast<std::int64_t>(Status::ErrNoSys);

    switch (nr) {
        case arm64_sys::kOpenat:
            ret = handle_openat(cpu, guest_pid);
            break;
        case arm64_sys::kClose:
            ret = handle_close(static_cast<std::int32_t>(cpu.x[0]));
            break;
        case arm64_sys::kRead:
            ret = handle_read(
                static_cast<std::int32_t>(cpu.x[0]),
                cpu.x[1],
                static_cast<std::size_t>(cpu.x[2]));
            break;
        case arm64_sys::kPread64:
            ret = handle_pread64(
                static_cast<std::int32_t>(cpu.x[0]),
                cpu.x[1],
                static_cast<std::size_t>(cpu.x[2]),
                cpu.x[3]);
            break;
        case arm64_sys::kPwrite64:
            ret = handle_pwrite64(
                static_cast<std::int32_t>(cpu.x[0]),
                cpu.x[1],
                static_cast<std::size_t>(cpu.x[2]),
                cpu.x[3]);
            break;
        case arm64_sys::kFstat:
            ret = handle_fstat(static_cast<std::int32_t>(cpu.x[0]), cpu.x[1]);
            break;
        case arm64_sys::kUname:
            ret = handle_uname(cpu.x[0]);
            break;
        case arm64_sys::kGetpid:
            ret = static_cast<std::int64_t>(guest_pid);
            break;
        case arm64_sys::kGettid:
            ret = static_cast<std::int64_t>(guest_tid);
            break;
        case arm64_sys::kRtSigaction:
            ret = handle_rt_sigaction(
                static_cast<std::uint32_t>(cpu.x[0]),
                cpu.x[1],
                cpu.x[2],
                static_cast<std::size_t>(cpu.x[3]));
            break;
        case arm64_sys::kRtSigreturn:
            ret = sigreturn_cb_ ? sigreturn_cb_(cpu) : static_cast<std::int64_t>(Status::ErrNoSys);
            // rt_sigreturn restores cpu.x[0] directly; do not overwrite it on success.
            if (ret >= 0) {
                return ret;
            }
            break;
        case arm64_sys::kMmap:
            ret = handle_mmap(
                cpu.x[0],
                static_cast<std::size_t>(cpu.x[1]),
                static_cast<std::uint32_t>(cpu.x[2]),
                static_cast<std::uint32_t>(cpu.x[3]),
                static_cast<std::int32_t>(cpu.x[4]),
                cpu.x[5]);
            break;
        case arm64_sys::kMprotect:
            ret = handle_mprotect(
                cpu.x[0],
                static_cast<std::size_t>(cpu.x[1]),
                static_cast<std::uint32_t>(cpu.x[2]));
            break;
        case arm64_sys::kMunmap:
            ret = handle_munmap(cpu.x[0], static_cast<std::size_t>(cpu.x[1]));
            break;
        case arm64_sys::kClone: {
            ValidatedCloneRequest req{};
            // ARM64 argument order: x0=flags, x1=stack, x2=ptid, x3=tls, x4=ctid
            const Status st = validate_clone_args(
                cpu.x[0], cpu.x[1], cpu.x[2], cpu.x[3], cpu.x[4], req);
            if (st != Status::Ok) {
                ret = static_cast<std::int64_t>(st);
            } else {
                ret = clone_cb_ ? clone_cb_(req) : static_cast<std::int64_t>(Status::ErrNoSys);
            }
            break;
        }
        case arm64_sys::kFutex: {
            ValidatedFutexRequest req{};
            const Status st = validate_futex_args(
                cpu.x[0],
                static_cast<std::uint32_t>(cpu.x[1]),
                static_cast<std::uint32_t>(cpu.x[2]),
                cpu.x[3],
                cpu.x[4],
                static_cast<std::uint32_t>(cpu.x[5]),
                req);
            if (st != Status::Ok) {
                ret = static_cast<std::int64_t>(st);
            } else {
                ret = futex_cb_ ? futex_cb_(req) : static_cast<std::int64_t>(Status::ErrNoSys);
            }
            break;
        }
        default:
            ret = static_cast<std::int64_t>(Status::ErrNoSys);
            break;
    }

    cpu.x[0] = static_cast<std::uint64_t>(ret);
    return ret;
}

} // namespace td::isolation
