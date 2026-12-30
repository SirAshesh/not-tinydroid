#pragma once

#include "td_isolation/types.hpp"

#include <atomic>
#include <cstddef>
#include <cstdint>
#include <memory>
#include <shared_mutex>
#include <string>
#include <vector>

namespace td::isolation {

// Represents a single virtual memory area (VMA) visible to the ARM64 guest.
// Logical guest permissions (`prot`) are decoupled from host OS page permissions:
// guest PROT_EXEC pages are mapped non-executable on the x86_64 host.
struct GuestVma {
    GuestAddr start = 0;          // Inclusive, page-aligned
    GuestAddr end = 0;            // Exclusive, page-aligned
    std::uint32_t prot = 0;       // GuestProt bitmask (R/W/X)
    bool is_shared = false;       // MAP_SHARED ('s') vs MAP_PRIVATE ('p')
    std::uint64_t file_offset = 0;
    std::uint32_t dev_major = 0;
    std::uint32_t dev_minor = 0;
    std::uint64_t inode = 0;
    std::string label;            // e.g., "/system/lib64/libc.so", "[heap]", "[stack]"
};

// Dual-mapped W^X JIT code cache region:
// - `rw_view` is mapped PROT_READ | PROT_WRITE (used ONLY by translator emitter)
// - `rx_view` is mapped PROT_READ | PROT_EXEC  (used ONLY for executing translated x86_64 code)
// Neither view ever has PROT_WRITE | PROT_EXEC simultaneously, and both reside completely
// outside the guest virtual address arena.
class JitCodeCache {
public:
    JitCodeCache() = default;
    ~JitCodeCache();

    JitCodeCache(const JitCodeCache&) = delete;
    JitCodeCache& operator=(const JitCodeCache&) = delete;

    // Allocates a dual-mapped W^X region backed by an anonymous sealed memfd (Linux).
    [[nodiscard]] Status init(std::size_t size_bytes) noexcept;
    void destroy() noexcept;

    [[nodiscard]] HostAddr rw_base() const noexcept { return rw_base_; }
    [[nodiscard]] HostAddr rx_base() const noexcept { return rx_base_; }
    [[nodiscard]] std::size_t size() const noexcept { return size_; }

    // Checks whether a host x86_64 RIP belongs to the executable JIT cache.
    [[nodiscard]] bool contains_rx(HostAddr rip) const noexcept {
        return rx_base_ != 0 && rip >= rx_base_ && (rip - rx_base_) < size_;
    }

    // Safely writes emitted x86_64 machine code into the RW alias and returns the
    // corresponding executable RX entry point. Performs strict bounds checking.
    [[nodiscard]] Status emit_code(
        std::size_t offset,
        const std::uint8_t* code,
        std::size_t len,
        HostAddr& out_rx_entry) noexcept;

private:
    HostAddr rw_base_ = 0;
    HostAddr rx_base_ = 0;
    std::size_t size_ = 0;
    int backing_fd_ = -1;
};

// Isolated ARM64 Guest Virtual Address Arena.
// Reserves: [leading guard PROT_NONE] [guest VA window] [trailing guard PROT_NONE]
// All guest memory accesses, VMA mutations, and virtualized /proc/self/{maps,mem}
// operations pass through this class with strict bounds checks and reader-writer locking.
class MemoryArena {
public:
    struct Config {
        GuestAddr guest_base = 0x0000'0000'1000'0000ULL; // 256 MiB logical start
        std::size_t arena_size = 64ULL * 1024ULL * 1024ULL; // Default 64 MiB (configurable up to 4 GiB+)
        std::size_t guard_size = 16ULL * 1024ULL * 1024ULL; // PROT_NONE redzone on both ends
    };

    MemoryArena() = default;
    ~MemoryArena();

    MemoryArena(const MemoryArena&) = delete;
    MemoryArena& operator=(const MemoryArena&) = delete;

    [[nodiscard]] Status init(const Config& cfg) noexcept;
    void destroy() noexcept;

    [[nodiscard]] GuestAddr guest_base() const noexcept { return guest_base_; }
    [[nodiscard]] GuestAddr guest_limit() const noexcept { return guest_base_ + arena_size_; }
    [[nodiscard]] HostAddr host_arena_base() const noexcept { return host_base_; }
    [[nodiscard]] std::size_t arena_size() const noexcept { return arena_size_; }

    // Monotonic epoch incremented on any VMA permission/unmap change so JIT threads
    // can invalidate stale translated blocks without race conditions.
    [[nodiscard]] std::uint64_t vma_epoch() const noexcept {
        return vma_epoch_.load(std::memory_order_acquire);
    }

    // Translates and validates a contiguous guest range [addr, addr + len) into a host address.
    // Returns false on integer overflow or out-of-arena access.
    [[nodiscard]] bool validate_guest_range(GuestAddr addr, std::size_t len) const noexcept;

    // Maps a page-aligned guest region with logical ARM64 protections.
    // Host pages are NEVER mapped PROT_EXEC; guest PROT_EXEC becomes host PROT_READ.
    [[nodiscard]] Status map_region(
        GuestAddr hint,
        std::size_t len,
        std::uint32_t guest_prot,
        bool is_shared,
        bool fixed,
        const std::string& label,
        GuestAddr& out_addr,
        std::uint64_t file_offset = 0,
        std::uint64_t inode = 0) noexcept;

    // Updates logical guest protections (splits overlapping VMAs safely).
    [[nodiscard]] Status protect_region(
        GuestAddr addr,
        std::size_t len,
        std::uint32_t new_guest_prot) noexcept;

    // Unmaps a guest region, revoking host backing access to PROT_NONE.
    [[nodiscard]] Status unmap_region(GuestAddr addr, std::size_t len) noexcept;

    // Safe single-copy guest memory accessors (prevent TOCTOU / host-pointer escape).
    [[nodiscard]] Status copy_from_guest(
        void* host_dst, GuestAddr guest_src, std::size_t len) const noexcept;
    [[nodiscard]] Status copy_to_guest(
        GuestAddr guest_dst, const void* host_src, std::size_t len) noexcept;

    // Reads a NUL-terminated string from guest memory up to `max_len` bytes safely.
    [[nodiscard]] Status read_guest_cstring(
        GuestAddr guest_src, std::size_t max_len, std::string& out) const noexcept;

    // Checks whether [addr, addr + len) is fully covered by VMAs satisfying `required_prot`.
    [[nodiscard]] bool check_permissions(
        GuestAddr addr, std::size_t len, std::uint32_t required_prot) const noexcept;

    // Virtualizes `/proc/self/maps`: emits ONLY guest VMAs with logical ARM64 permissions.
    // Zero host addresses, zero JIT cache mappings, zero translator libraries are exposed.
    [[nodiscard]] std::string render_proc_maps() const;

    // Virtualizes `/proc/self/mem` pread/pwrite:
    // Strictly restricts reads/writes to mapped guest VMAs; blocks access to host memory
    // and enforces guest read/write permissions (prevents overwriting translator/JIT code).
    [[nodiscard]] std::ptrdiff_t proc_mem_pread(
        void* host_dst, std::size_t count, GuestAddr offset) const noexcept;
    [[nodiscard]] std::ptrdiff_t proc_mem_pwrite(
        const void* host_src, std::size_t count, GuestAddr offset) noexcept;

    // Snapshot of current guest VMAs (thread-safe copy).
    [[nodiscard]] std::vector<GuestVma> snapshot_vmas() const;

private:
    [[nodiscard]] std::uint8_t* guest_to_host_ptr_unchecked(GuestAddr addr) const noexcept {
        return reinterpret_cast<std::uint8_t*>(host_base_ + (addr - guest_base_));
    }

    [[nodiscard]] Status apply_host_prot_locked(
        GuestAddr addr, std::size_t len, std::uint32_t guest_prot) noexcept;

    [[nodiscard]] bool check_permissions_locked(
        GuestAddr addr, std::size_t len, std::uint32_t required_prot) const noexcept;

    [[nodiscard]] bool find_free_gap_locked(
        GuestAddr hint, std::size_t len, GuestAddr& out_addr) const noexcept;

    void cut_vmas_locked(GuestAddr start, GuestAddr end);
    void insert_vma_locked(GuestVma vma);

    HostAddr raw_reservation_ = 0;
    std::size_t raw_reservation_size_ = 0;
    HostAddr host_base_ = 0;
    GuestAddr guest_base_ = 0;
    std::size_t arena_size_ = 0;
    std::size_t guard_size_ = 0;
    bool using_mmap_ = false;
    std::unique_ptr<std::uint8_t[]> fallback_buf_;

    mutable std::shared_mutex vma_mu_;
    std::vector<GuestVma> vmas_; // Always sorted by `start`, non-overlapping
    std::atomic<std::uint64_t> vma_epoch_{1};
};

} // namespace td::isolation
