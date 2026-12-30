#pragma once

#include <array>
#include <cstddef>
#include <cstdint>
#include <limits>
#include <type_traits>

namespace td::isolation {

// Strong architectural address types to prevent accidental guest/host pointer confusion.
using GuestAddr = std::uint64_t;
using HostAddr  = std::uintptr_t;

inline constexpr std::size_t kPageSize  = 4096;
inline constexpr std::uint64_t kPageMask = ~(static_cast<std::uint64_t>(kPageSize) - 1ULL);

// Logical guest memory protection flags (matching Linux PROT_* bits).
enum GuestProt : std::uint32_t {
    kProtNone  = 0x0,
    kProtRead  = 0x1,
    kProtWrite = 0x2,
    kProtExec  = 0x4,
};

// Negative Linux-style errno return values (0 or positive = success).
enum class Status : std::int32_t {
    Ok           = 0,
    ErrPerm      = -1,   // EPERM
    ErrNoEnt     = -2,   // ENOENT
    ErrIo        = -5,   // EIO
    ErrAgain     = -11,  // EAGAIN
    ErrNoMem     = -12,  // ENOMEM
    ErrAccess    = -13,  // EACCES
    ErrFault     = -14,  // EFAULT
    ErrInval     = -22,  // EINVAL
    ErrRange     = -34,  // ERANGE
    ErrNoSys     = -38,  // ENOSYS
    ErrLoop      = -40,  // ELOOP
    ErrNameTooLong = -36 // ENAMETOOLONG
};

// Checked unsigned addition to prevent integer wraparound on guest (addr + len).
[[nodiscard]] inline constexpr bool checked_add_u64(
    std::uint64_t a, std::uint64_t b, std::uint64_t& out) noexcept {
    if (a > (std::numeric_limits<std::uint64_t>::max)() - b) {
        return false;
    }
    out = a + b;
    return true;
}

[[nodiscard]] inline constexpr bool is_page_aligned(std::uint64_t addr) noexcept {
    return (addr & (kPageSize - 1ULL)) == 0ULL;
}

[[nodiscard]] inline constexpr bool align_up_page(std::uint64_t val, std::uint64_t& out) noexcept {
    std::uint64_t tmp = 0;
    if (!checked_add_u64(val, kPageSize - 1ULL, tmp)) {
        return false;
    }
    out = tmp & kPageMask;
    return true;
}

// Complete architectural register file for an ARM64 (AArch64) guest thread.
// Layout is explicitly aligned for fast JIT access and SIMD vector storage.
struct alignas(16) Arm64CpuState {
    std::array<std::uint64_t, 31> x{};   // x0 - x30 (x29 = FP, x30 = LR)
    std::uint64_t sp = 0;                // Stack pointer (SP_EL0)
    std::uint64_t pc = 0;                // Program counter
    std::uint64_t pstate = 0;            // NZCV (bits 31:28) + EL0t mode bits
    std::uint64_t tpidr_el0 = 0;         // Thread-local storage pointer (Bionic TLS)
    std::array<std::array<std::uint64_t, 2>, 32> v{}; // v0 - v31 (128-bit NEON/ASIMD)
    std::uint32_t fpsr = 0;              // Floating-point status register
    std::uint32_t fpcr = 0;              // Floating-point control register
};

// ARM64 PSTATE NZCV flag bit positions (bits 31..28).
inline constexpr std::uint64_t kArm64PstateN = (1ULL << 31);
inline constexpr std::uint64_t kArm64PstateZ = (1ULL << 30);
inline constexpr std::uint64_t kArm64PstateC = (1ULL << 29);
inline constexpr std::uint64_t kArm64PstateV = (1ULL << 28);
inline constexpr std::uint64_t kArm64PstateNzcvMask =
    kArm64PstateN | kArm64PstateZ | kArm64PstateC | kArm64PstateV;

// x86_64 EFLAGS bit positions for flag synchronization.
inline constexpr std::uint64_t kX86FlagCF = (1ULL << 0);
inline constexpr std::uint64_t kX86FlagZF = (1ULL << 6);
inline constexpr std::uint64_t kX86FlagSF = (1ULL << 7);
inline constexpr std::uint64_t kX86FlagOF = (1ULL << 11);

} // namespace td::isolation
