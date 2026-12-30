#pragma once

#include "td_isolation/memory_arena.hpp"
#include "td_isolation/syscall_bridge.hpp"
#include "td_isolation/types.hpp"

#include <array>
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <vector>

namespace td::isolation {

// ============================================================================
// Host x86_64 Register Snapshot (Populated from Linux ucontext_t)
// ============================================================================
enum X86GprIndex : std::uint8_t {
    kX86Rax = 0, kX86Rcx = 1, kX86Rdx = 2, kX86Rbx = 3,
    kX86Rsp = 4, kX86Rbp = 5, kX86Rsi = 6, kX86Rdi = 7,
    kX86R8  = 8, kX86R9  = 9, kX86R10 = 10, kX86R11 = 11,
    kX86R12 = 12, kX86R13 = 13, kX86R14 = 14, kX86R15 = 15,
};

struct HostX86Context {
    std::array<std::uint64_t, 16> gpr{};
    std::uint64_t rip = 0;
    std::uint64_t eflags = 0;
    std::array<std::array<std::uint64_t, 2>, 16> xmm{};
};

// ============================================================================
// Lock-Free Async-Signal-Safe JIT PC Metadata Table
// ============================================================================
enum class FlagsSyncMode : std::uint8_t {
    InGuestState     = 0, // Arm64CpuState::pstate is already up-to-date
    FromX86AddFlags  = 1, // EFLAGS holds live flags with direct carry (C = CF)
    FromX86SubFlags  = 2, // EFLAGS holds live SUB/CMP flags (ARM64 C = !x86 CF)
};

// Maps a translated x86_64 RIP inside JitCodeCache back to the exact ARM64 PC
// and identifies which guest registers currently reside in host x86_64 registers.
struct JitPcEntry {
    HostAddr host_rip = 0;       // Exact or start RIP of translated instruction
    std::uint32_t host_len = 0;  // Length of translated x86_64 instruction bytes
    GuestAddr guest_pc = 0;      // Corresponding ARM64 instruction PC (4-byte aligned)
    FlagsSyncMode flags_mode = FlagsSyncMode::InGuestState;

    // For each x86_64 GPR (0..15):
    //   0..30 => holds ARM64 x[0..30]
    //   31    => holds ARM64 SP
    //   0xFF  => not holding a live guest GPR (spilled in Arm64CpuState)
    std::array<std::uint8_t, 16> gpr_map{};

    // For each x86_64 XMM (0..15):
    //   0..31 => holds ARM64 v[0..31]
    //   0xFF  => not holding a live guest vector register
    std::array<std::uint8_t, 16> xmm_map{};

    static JitPcEntry make_default() noexcept {
        JitPcEntry e{};
        e.gpr_map.fill(0xFF);
        e.xmm_map.fill(0xFF);
        return e;
    }
};

// Async-signal-safe lookup table: writers publish an immutable sorted snapshot
// via atomic pointer; signal handlers perform zero allocations and zero locks.
class JitPcMap {
public:
    JitPcMap() = default;
    ~JitPcMap();

    JitPcMap(const JitPcMap&) = delete;
    JitPcMap& operator=(const JitPcMap&) = delete;

    // Publishes a new sorted snapshot (called from translator thread, never in signal handler).
    void publish(std::vector<JitPcEntry> entries);

    // Async-signal-safe binary search for `host_rip`.
    [[nodiscard]] bool lookup_async_safe(HostAddr host_rip, JitPcEntry& out) const noexcept;

private:
    struct Snapshot {
        std::vector<JitPcEntry> entries;
    };
    std::atomic<const Snapshot*> active_{nullptr};
    std::vector<Snapshot*> retired_; // Freed at teardown (or via QSBR/epoch reclamation)
};

// ============================================================================
// ARM64 Linux Signal Frame ABI Structures
// ============================================================================
inline constexpr std::uint32_t kArm64FpsimdMagic = 0x46508001U;

struct Arm64SigInfo {
    std::int32_t si_signo = 0;
    std::int32_t si_errno = 0;
    std::int32_t si_code = 0;
    std::uint32_t _pad0 = 0;
    GuestAddr si_addr = 0;
    std::uint8_t _pad[128 - 24]{};
};
static_assert(sizeof(Arm64SigInfo) == 128, "ARM64 siginfo_t must be 128 bytes");

struct Arm64StackT {
    GuestAddr ss_sp = 0;
    std::int32_t ss_flags = 0;
    std::uint32_t _pad0 = 0;
    std::uint64_t ss_size = 0;
};
static_assert(sizeof(Arm64StackT) == 24, "ARM64 stack_t must be 24 bytes");

struct Arm64RecordHead {
    std::uint32_t magic = 0;
    std::uint32_t size = 0;
};

struct alignas(16) Arm64FpsimdContext {
    Arm64RecordHead head{kArm64FpsimdMagic, 0};
    std::uint32_t fpsr = 0;
    std::uint32_t fpcr = 0;
    std::array<std::array<std::uint64_t, 2>, 32> vregs{};
};
static_assert(sizeof(Arm64FpsimdContext) == 528, "ARM64 fpsimd_context must be 528 bytes");

struct alignas(16) Arm64SigContext {
    std::uint64_t fault_address = 0;
    std::array<std::uint64_t, 31> regs{};
    std::uint64_t sp = 0;
    std::uint64_t pc = 0;
    std::uint64_t pstate = 0;
    alignas(16) std::array<std::uint8_t, 4096> reserved{};
};

struct alignas(16) Arm64UContext {
    std::uint64_t uc_flags = 0;
    GuestAddr uc_link = 0;
    Arm64StackT uc_stack{};
    std::uint64_t uc_sigmask = 0;
    std::array<std::uint8_t, 128 - sizeof(std::uint64_t)> _sigmask_pad{}; // 1024-bit ABI slot
    Arm64SigContext uc_mcontext{};
};

struct alignas(16) Arm64RtSigFrame {
    Arm64SigInfo info{};
    Arm64UContext uc{};
};

// Per-guest-thread signal state (mask, altstack, and fault-loop protection).
struct GuestThreadSignalState {
    std::uint64_t sigmask = 0;
    GuestAddr altstack_base = 0;
    std::uint64_t altstack_size = 0;
    bool altstack_enabled = false;

    // Infinite fault-loop guard.
    GuestAddr last_fault_pc = 0;
    GuestAddr last_fault_addr = 0;
    std::uint32_t last_signo = 0;
    std::uint32_t consecutive_same_faults = 0;
    static constexpr std::uint32_t kMaxConsecutiveFaults = 8;
};

// ============================================================================
// SignalBridge: Host x86_64 Fault -> ARM64 Signal Frame Forwarding
// ============================================================================
class SignalBridge {
public:
    SignalBridge(
        MemoryArena& arena,
        const JitCodeCache& jit_cache,
        const JitPcMap& pc_map,
        const GuestSignalTable& sig_table,
        GuestAddr sigreturn_trampoline);

    // Converts host x86_64 EFLAGS to ARM64 PSTATE NZCV bits cleanly.
    [[nodiscard]] static std::uint64_t sync_eflags_to_pstate(
        std::uint64_t base_pstate,
        std::uint64_t x86_eflags,
        FlagsSyncMode mode) noexcept;

    // Reconstructs full ARM64 register state (`x0-x30`, `sp`, `pc`, `pstate`, `v0-v31`)
    // from a faulting host x86_64 context + JIT PC map metadata.
    [[nodiscard]] Status reconstruct_arm64_state(
        const HostX86Context& host_ctx,
        Arm64CpuState& guest_cpu) const noexcept;

    // Delivers a synchronous signal (SIGSEGV, SIGILL, SIGTRAP, SIGBUS, SIGFPE)
    // onto the guest stack (or sigaltstack) and redirects guest PC to the handler.
    [[nodiscard]] Status deliver_guest_signal(
        std::uint32_t signo,
        std::int32_t si_code,
        GuestAddr fault_addr,
        Arm64CpuState& guest_cpu,
        GuestThreadSignalState& thread_sig) noexcept;

    // Handles ARM64 `rt_sigreturn` (SVC #139): validates and restores guest register
    // state from the `Arm64RtSigFrame` pointed to by `guest_cpu.sp`.
    [[nodiscard]] Status handle_guest_sigreturn(
        Arm64CpuState& guest_cpu,
        GuestThreadSignalState& thread_sig) const noexcept;

    // Installs Linux host `SA_SIGINFO | SA_ONSTACK` signal handlers with a dedicated
    // host signal stack (no-op returning ErrNoSys on non-Linux).
    [[nodiscard]] static Status install_host_signal_handlers(
        void (*handler)(int, void*, void*),
        std::size_t host_altstack_size = 64 * 1024) noexcept;

private:
    MemoryArena& arena_;
    const JitCodeCache& jit_cache_;
    const JitPcMap& pc_map_;
    const GuestSignalTable& sig_table_;
    GuestAddr sigreturn_trampoline_ = 0;
};

} // namespace td::isolation
