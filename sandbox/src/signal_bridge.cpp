#include "td_isolation/signal_bridge.hpp"

#include <algorithm>
#include <cstring>

#ifdef __linux__
#include <signal.h>
#include <sys/mman.h>
#endif

namespace td::isolation {

namespace {

constexpr std::uint64_t kSaOnstack   = 0x08000000ULL;
constexpr std::uint64_t kSaNodefer   = 0x40000000ULL;
constexpr std::uint64_t kSaResethand = 0x80000000ULL;
constexpr std::uint64_t kSigDfl      = 0ULL;
constexpr std::uint64_t kSigIgn      = 1ULL;
constexpr std::uint32_t kSigKill     = 9U;
constexpr std::uint32_t kSigStop     = 19U;

// ARM64 EL0t safe PSTATE mask: only NZCV (bits 31:28) may be mutated by guest sigreturn.
constexpr std::uint64_t kSafeEl0PstateMask = kArm64PstateNzcvMask;

bool is_on_altstack(GuestAddr sp, const GuestThreadSignalState& ts) noexcept {
    if (!ts.altstack_enabled || ts.altstack_size == 0) {
        return false;
    }
    std::uint64_t alt_end = 0;
    if (!checked_add_u64(ts.altstack_base, ts.altstack_size, alt_end)) {
        return false;
    }
    return sp >= ts.altstack_base && sp < alt_end;
}

} // namespace

// ============================================================================
// JitPcMap (Lock-Free Async-Signal-Safe Lookup)
// ============================================================================

JitPcMap::~JitPcMap() {
    const Snapshot* cur = active_.exchange(nullptr, std::memory_order_acq_rel);
    delete cur;
    for (Snapshot* old : retired_) {
        delete old;
    }
    retired_.clear();
}

void JitPcMap::publish(std::vector<JitPcEntry> entries) {
    std::sort(
        entries.begin(), entries.end(),
        [](const JitPcEntry& a, const JitPcEntry& b) { return a.host_rip < b.host_rip; });

    auto* next = new Snapshot{std::move(entries)};
    const Snapshot* prev = active_.exchange(next, std::memory_order_acq_rel);
    if (prev != nullptr) {
        retired_.push_back(const_cast<Snapshot*>(prev));
    }
}

bool JitPcMap::lookup_async_safe(HostAddr host_rip, JitPcEntry& out) const noexcept {
    // Pure atomic acquire load + binary search: 100% async-signal-safe.
    const Snapshot* snap = active_.load(std::memory_order_acquire);
    if (snap == nullptr || snap->entries.empty()) {
        return false;
    }

    const auto& vec = snap->entries;
    std::size_t lo = 0;
    std::size_t hi = vec.size();
    while (lo < hi) {
        const std::size_t mid = lo + (hi - lo) / 2;
        if (vec[mid].host_rip <= host_rip) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if (lo == 0) {
        return false;
    }

    const JitPcEntry& candidate = vec[lo - 1];
    std::uint64_t end_rip = 0;
    if (!checked_add_u64(candidate.host_rip, candidate.host_len, end_rip)) {
        return false;
    }
    if (host_rip < candidate.host_rip || host_rip >= end_rip) {
        return false;
    }

    out = candidate;
    return true;
}

// ============================================================================
// SignalBridge
// ============================================================================

SignalBridge::SignalBridge(
    MemoryArena& arena,
    const JitCodeCache& jit_cache,
    const JitPcMap& pc_map,
    const GuestSignalTable& sig_table,
    GuestAddr sigreturn_trampoline)
    : arena_(arena),
      jit_cache_(jit_cache),
      pc_map_(pc_map),
      sig_table_(sig_table),
      sigreturn_trampoline_(sigreturn_trampoline) {}

std::uint64_t SignalBridge::sync_eflags_to_pstate(
    std::uint64_t base_pstate,
    std::uint64_t x86_eflags,
    FlagsSyncMode mode) noexcept {
    if (mode == FlagsSyncMode::InGuestState) {
        return base_pstate;
    }

    std::uint64_t pstate = base_pstate & ~kArm64PstateNzcvMask;
    if ((x86_eflags & kX86FlagSF) != 0) {
        pstate |= kArm64PstateN;
    }
    if ((x86_eflags & kX86FlagZF) != 0) {
        pstate |= kArm64PstateZ;
    }
    const bool cf = (x86_eflags & kX86FlagCF) != 0;
    // ARM64 SUB/CMP sets C = !borrow, whereas x86_64 sets CF = borrow.
    const bool arm_c = (mode == FlagsSyncMode::FromX86SubFlags) ? !cf : cf;
    if (arm_c) {
        pstate |= kArm64PstateC;
    }
    if ((x86_eflags & kX86FlagOF) != 0) {
        pstate |= kArm64PstateV;
    }
    return pstate;
}

Status SignalBridge::reconstruct_arm64_state(
    const HostX86Context& host_ctx,
    Arm64CpuState& guest_cpu) const noexcept {
    // Fail-closed: only faults originating inside the executable JIT RX cache
    // belong to translated guest code. Faults in translator C++/Rust code MUST NOT
    // be forwarded to the guest.
    if (!jit_cache_.contains_rx(host_ctx.rip)) {
        return Status::ErrPerm;
    }

    JitPcEntry entry{};
    if (!pc_map_.lookup_async_safe(host_ctx.rip, entry)) {
        return Status::ErrNoEnt;
    }

    // Materialize live GPRs mapped into host x86_64 registers back into Arm64CpuState.
    for (std::size_t host_r = 0; host_r < 16; ++host_r) {
        const std::uint8_t guest_r = entry.gpr_map[host_r];
        if (guest_r < 31) {
            guest_cpu.x[guest_r] = host_ctx.gpr[host_r];
        } else if (guest_r == 31) {
            guest_cpu.sp = host_ctx.gpr[host_r];
        }
    }

    // Materialize live SIMD XMM registers back into ARM64 v0..v31.
    for (std::size_t host_v = 0; host_v < 16; ++host_v) {
        const std::uint8_t guest_v = entry.xmm_map[host_v];
        if (guest_v < 32) {
            guest_cpu.v[guest_v] = host_ctx.xmm[host_v];
        }
    }

    guest_cpu.pc = entry.guest_pc;
    guest_cpu.pstate = sync_eflags_to_pstate(
        guest_cpu.pstate, host_ctx.eflags, entry.flags_mode);
    return Status::Ok;
}

Status SignalBridge::deliver_guest_signal(
    std::uint32_t signo,
    std::int32_t si_code,
    GuestAddr fault_addr,
    Arm64CpuState& guest_cpu,
    GuestThreadSignalState& thread_sig) noexcept {
    if (signo == 0 || signo > GuestSignalTable::kMaxSignals) {
        return Status::ErrInval;
    }

    const std::uint64_t sig_bit = (1ULL << (signo - 1));
    // Synchronous fault arriving while its own signal is blocked is fatal (prevents recursion).
    if ((thread_sig.sigmask & sig_bit) != 0) {
        return Status::ErrPerm;
    }

    Arm64KernelSigAction act{};
    if (!sig_table_.get_action(signo, act)) {
        return Status::ErrNoEnt;
    }
    if (act.sa_handler == kSigDfl || act.sa_handler == kSigIgn) {
        return Status::ErrNoEnt;
    }

    // Validate guest handler PC is 4-byte aligned and resides in an executable guest VMA.
    if ((act.sa_handler & 3ULL) != 0 ||
        !arena_.check_permissions(act.sa_handler, 4, kProtExec)) {
        return Status::ErrFault;
    }

    // Infinite fault-loop detection (defends against buggy/malicious handlers returning
    // to the exact same faulting PC without fixing page protections or registers).
    if (thread_sig.last_fault_pc == guest_cpu.pc &&
        thread_sig.last_fault_addr == fault_addr &&
        thread_sig.last_signo == signo) {
        if (++thread_sig.consecutive_same_faults > GuestThreadSignalState::kMaxConsecutiveFaults) {
            return Status::ErrLoop;
        }
    } else {
        thread_sig.last_fault_pc = guest_cpu.pc;
        thread_sig.last_fault_addr = fault_addr;
        thread_sig.last_signo = signo;
        thread_sig.consecutive_same_faults = 1;
    }

    // Select target stack: guest sigaltstack if requested via SA_ONSTACK and not already on it.
    GuestAddr stack_top = guest_cpu.sp;
    if ((act.sa_flags & kSaOnstack) != 0 &&
        thread_sig.altstack_enabled &&
        !is_on_altstack(guest_cpu.sp, thread_sig)) {
        std::uint64_t alt_end = 0;
        if (!checked_add_u64(thread_sig.altstack_base, thread_sig.altstack_size, alt_end)) {
            return Status::ErrFault;
        }
        stack_top = alt_end;
    } else {
        // Reserve 128-byte safety gap below current SP.
        if (stack_top < 128ULL) {
            return Status::ErrFault;
        }
        stack_top -= 128ULL;
    }

    const std::size_t frame_size = sizeof(Arm64RtSigFrame);
    if (stack_top < frame_size) {
        return Status::ErrFault;
    }
    const GuestAddr frame_sp = (stack_top - frame_size) & ~15ULL; // Mandatory 16-byte ARM64 alignment

    // Verify full signal frame fits in writable guest memory before touching anything.
    if (!arena_.check_permissions(frame_sp, frame_size, kProtWrite)) {
        return Status::ErrFault;
    }

    // Construct exact ARM64 Linux rt_sigframe in host buffer first (single copy to guest).
    Arm64RtSigFrame frame{};
    frame.info.si_signo = static_cast<std::int32_t>(signo);
    frame.info.si_errno = 0;
    frame.info.si_code  = si_code;
    frame.info.si_addr  = fault_addr;

    frame.uc.uc_flags = 0;
    frame.uc.uc_link = 0;
    frame.uc.uc_stack.ss_sp = thread_sig.altstack_base;
    frame.uc.uc_stack.ss_flags = thread_sig.altstack_enabled ? 0 : 2; // SS_DISABLE = 2
    frame.uc.uc_stack.ss_size = thread_sig.altstack_size;
    frame.uc.uc_sigmask = thread_sig.sigmask;

    frame.uc.uc_mcontext.fault_address = fault_addr;
    frame.uc.uc_mcontext.regs = guest_cpu.x;
    frame.uc.uc_mcontext.sp = guest_cpu.sp;
    frame.uc.uc_mcontext.pc = guest_cpu.pc;
    frame.uc.uc_mcontext.pstate = guest_cpu.pstate;

    // Populate FPSIMD extension record inside uc_mcontext.__reserved.
    Arm64FpsimdContext fpsimd{};
    fpsimd.head.magic = kArm64FpsimdMagic;
    fpsimd.head.size  = sizeof(Arm64FpsimdContext);
    fpsimd.fpsr       = guest_cpu.fpsr;
    fpsimd.fpcr       = guest_cpu.fpcr;
    fpsimd.vregs      = guest_cpu.v;

    static_assert(
        sizeof(Arm64FpsimdContext) + sizeof(Arm64RecordHead) <=
            sizeof(frame.uc.uc_mcontext.reserved),
        "FPSIMD record + terminator must fit in sigcontext.__reserved");
    std::memcpy(frame.uc.uc_mcontext.reserved.data(), &fpsimd, sizeof(fpsimd));
    // Terminator record {magic=0, size=0} is already zero-initialized.

    const Status write_st = arena_.copy_to_guest(frame_sp, &frame, sizeof(frame));
    if (write_st != Status::Ok) {
        return write_st;
    }

    // Update guest signal mask for the duration of handler execution.
    thread_sig.sigmask |= act.sa_mask;
    if ((act.sa_flags & kSaNodefer) == 0) {
        thread_sig.sigmask |= sig_bit;
    }
    thread_sig.sigmask &= ~((1ULL << (kSigKill - 1)) | (1ULL << (kSigStop - 1)));

    // Set up ARM64 ABI handler arguments:
    //   x0 = signo, x1 = &frame.info, x2 = &frame.uc, x30(LR) = rt_sigreturn trampoline
    const GuestAddr siginfo_addr = frame_sp + offsetof(Arm64RtSigFrame, info);
    const GuestAddr ucontext_addr = frame_sp + offsetof(Arm64RtSigFrame, uc);

    guest_cpu.x[0] = signo;
    guest_cpu.x[1] = siginfo_addr;
    guest_cpu.x[2] = ucontext_addr;
    guest_cpu.x[29] = 0; // Terminate frame pointer chain cleanly
    guest_cpu.x[30] = (act.sa_restorer != 0) ? act.sa_restorer : sigreturn_trampoline_;
    guest_cpu.sp = frame_sp;
    guest_cpu.pc = act.sa_handler;

    (void)kSaResethand; // Caller/table resets to SIG_DFL if SA_RESETHAND is active.
    return Status::Ok;
}

Status SignalBridge::handle_guest_sigreturn(
    Arm64CpuState& guest_cpu,
    GuestThreadSignalState& thread_sig) const noexcept {
    // Single-copy snapshot of rt_sigframe from guest stack.
    Arm64RtSigFrame frame{};
    const Status st = arena_.copy_from_guest(&frame, guest_cpu.sp, sizeof(frame));
    if (st != Status::Ok) {
        return st;
    }

    // Defensively validate restored PC and SP so a malicious handler cannot
    // pivot execution outside the guest executable arena.
    const GuestAddr next_pc = frame.uc.uc_mcontext.pc;
    const GuestAddr next_sp = frame.uc.uc_mcontext.sp;
    if ((next_pc & 3ULL) != 0 || !arena_.check_permissions(next_pc, 4, kProtExec)) {
        return Status::ErrFault;
    }
    if (!arena_.validate_guest_range(next_sp, 0)) {
        return Status::ErrFault;
    }

    // Restore GPRs, SP, PC, and sanitized EL0 PSTATE.
    guest_cpu.x = frame.uc.uc_mcontext.regs;
    guest_cpu.sp = next_sp;
    guest_cpu.pc = next_pc;
    guest_cpu.pstate =
        (guest_cpu.pstate & ~kSafeEl0PstateMask) |
        (frame.uc.uc_mcontext.pstate & kSafeEl0PstateMask);

    // Parse FPSIMD extension record if valid magic + size are present.
    Arm64RecordHead head{};
    std::memcpy(&head, frame.uc.uc_mcontext.reserved.data(), sizeof(head));
    if (head.magic == kArm64FpsimdMagic && head.size == sizeof(Arm64FpsimdContext)) {
        Arm64FpsimdContext fpsimd{};
        std::memcpy(&fpsimd, frame.uc.uc_mcontext.reserved.data(), sizeof(fpsimd));
        guest_cpu.fpsr = fpsimd.fpsr;
        guest_cpu.fpcr = fpsimd.fpcr;
        guest_cpu.v    = fpsimd.vregs;
    }

    // Restore guest signal mask (never allow masking SIGKILL or SIGSTOP).
    thread_sig.sigmask =
        frame.uc.uc_sigmask & ~((1ULL << (kSigKill - 1)) | (1ULL << (kSigStop - 1)));
    return Status::Ok;
}

Status SignalBridge::install_host_signal_handlers(
    void (*handler)(int, void*, void*),
    std::size_t host_altstack_size) noexcept {
    if (handler == nullptr || host_altstack_size < 16384) {
        return Status::ErrInval;
    }
#ifdef __linux__
    // Allocate a dedicated host sigaltstack surrounded by a PROT_NONE guard page.
    std::uint64_t alloc_size = 0;
    if (!align_up_page(host_altstack_size, alloc_size) ||
        !checked_add_u64(alloc_size, kPageSize, alloc_size)) {
        return Status::ErrRange;
    }
    void* raw = ::mmap(
        nullptr,
        static_cast<std::size_t>(alloc_size),
        PROT_READ | PROT_WRITE,
        MAP_PRIVATE | MAP_ANONYMOUS,
        -1,
        0);
    if (raw == MAP_FAILED) {
        return Status::ErrNoMem;
    }
    // Protect bottom page as stack overflow guard.
    (void)::mprotect(raw, kPageSize, PROT_NONE);

    stack_t ss{};
    ss.ss_sp = static_cast<std::uint8_t*>(raw) + kPageSize;
    ss.ss_size = static_cast<std::size_t>(alloc_size - kPageSize);
    ss.ss_flags = 0;
    if (::sigaltstack(&ss, nullptr) != 0) {
        ::munmap(raw, static_cast<std::size_t>(alloc_size));
        return Status::ErrPerm;
    }

    struct sigaction sa{};
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
    sa.sa_sigaction = reinterpret_cast<void (*)(int, siginfo_t*, void*)>(handler);

    static constexpr int kSignals[] = {SIGSEGV, SIGILL, SIGTRAP, SIGBUS, SIGFPE};
    for (int sig : kSignals) {
        if (::sigaction(sig, &sa, nullptr) != 0) {
            return Status::ErrPerm;
        }
    }
    return Status::Ok;
#else
    return Status::ErrNoSys;
#endif
}

} // namespace td::isolation
