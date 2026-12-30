#include "td_isolation/memory_arena.hpp"

#include <algorithm>
#include <cstdio>
#include <cstring>
#include <sstream>

#ifdef __linux__
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>
#endif

namespace td::isolation {

namespace {

// Never grant host PROT_EXEC to guest ARM64 code pages; guest instructions are
// only decoded/translated by the DBT and executed from JitCodeCache::rx_base().
#ifdef __linux__
int guest_prot_to_host_prot(std::uint32_t guest_prot) noexcept {
    int hp = PROT_NONE;
    if ((guest_prot & kProtRead) != 0 || (guest_prot & kProtExec) != 0) {
        hp |= PROT_READ;
    }
    if ((guest_prot & kProtWrite) != 0) {
        hp |= PROT_WRITE;
    }
    return hp;
}
#endif

} // namespace

// ============================================================================
// JitCodeCache (Dual-Mapped W^X)
// ============================================================================

JitCodeCache::~JitCodeCache() {
    destroy();
}

Status JitCodeCache::init(std::size_t size_bytes) noexcept {
    if (size_bytes == 0 || !is_page_aligned(size_bytes)) {
        return Status::ErrInval;
    }
    destroy();

#ifdef __linux__
    // Create an anonymous in-memory file descriptor for dual RW / RX mapping.
    int fd = static_cast<int>(::syscall(SYS_memfd_create, "td_jit_cache", MFD_CLOEXEC));
    if (fd < 0) {
        return Status::ErrNoMem;
    }
    if (::ftruncate(fd, static_cast<off_t>(size_bytes)) != 0) {
        ::close(fd);
        return Status::ErrNoMem;
    }

    void* rw = ::mmap(nullptr, size_bytes, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (rw == MAP_FAILED) {
        ::close(fd);
        return Status::ErrNoMem;
    }

    void* rx = ::mmap(nullptr, size_bytes, PROT_READ | PROT_EXEC, MAP_SHARED, fd, 0);
    if (rx == MAP_FAILED) {
        ::munmap(rw, size_bytes);
        ::close(fd);
        return Status::ErrNoMem;
    }

    // Do not leak JIT cache into child processes or core dumps.
    (void)::madvise(rw, size_bytes, MADV_DONTFORK | MADV_DONTDUMP);
    (void)::madvise(rx, size_bytes, MADV_DONTFORK | MADV_DONTDUMP);

    rw_base_ = reinterpret_cast<HostAddr>(rw);
    rx_base_ = reinterpret_cast<HostAddr>(rx);
    size_ = size_bytes;
    backing_fd_ = fd;
    return Status::Ok;
#else
    // Non-Linux fallback for host unit testing only (not executable).
    auto* mem = new (std::nothrow) std::uint8_t[size_bytes]();
    if (!mem) {
        return Status::ErrNoMem;
    }
    rw_base_ = reinterpret_cast<HostAddr>(mem);
    rx_base_ = rw_base_;
    size_ = size_bytes;
    backing_fd_ = -1;
    return Status::Ok;
#endif
}

void JitCodeCache::destroy() noexcept {
#ifdef __linux__
    if (rx_base_ != 0) {
        ::munmap(reinterpret_cast<void*>(rx_base_), size_);
    }
    if (rw_base_ != 0) {
        ::munmap(reinterpret_cast<void*>(rw_base_), size_);
    }
    if (backing_fd_ >= 0) {
        ::close(backing_fd_);
    }
#else
    if (rw_base_ != 0) {
        delete[] reinterpret_cast<std::uint8_t*>(rw_base_);
    }
#endif
    rw_base_ = 0;
    rx_base_ = 0;
    size_ = 0;
    backing_fd_ = -1;
}

Status JitCodeCache::emit_code(
    std::size_t offset,
    const std::uint8_t* code,
    std::size_t len,
    HostAddr& out_rx_entry) noexcept {
    if (rw_base_ == 0 || rx_base_ == 0 || code == nullptr || len == 0) {
        return Status::ErrInval;
    }
    std::uint64_t end = 0;
    if (!checked_add_u64(offset, len, end) || end > size_) {
        return Status::ErrRange;
    }

    auto* dst = reinterpret_cast<std::uint8_t*>(rw_base_ + offset);
    std::memcpy(dst, code, len);
    // Ensure stores to the RW alias are globally visible before RX execution.
    std::atomic_thread_fence(std::memory_order_release);

    out_rx_entry = rx_base_ + offset;
    return Status::Ok;
}

// ============================================================================
// MemoryArena (Guest VA Isolation + Virtual /proc/self/maps & /proc/self/mem)
// ============================================================================

MemoryArena::~MemoryArena() {
    destroy();
}

Status MemoryArena::init(const Config& cfg) noexcept {
    if (cfg.arena_size == 0 || !is_page_aligned(cfg.arena_size) ||
        !is_page_aligned(cfg.guest_base) || !is_page_aligned(cfg.guard_size)) {
        return Status::ErrInval;
    }

    std::uint64_t guest_end = 0;
    if (!checked_add_u64(cfg.guest_base, cfg.arena_size, guest_end)) {
        return Status::ErrRange;
    }

    std::uint64_t total_reserve = 0;
    if (!checked_add_u64(cfg.arena_size, cfg.guard_size, total_reserve) ||
        !checked_add_u64(total_reserve, cfg.guard_size, total_reserve)) {
        return Status::ErrRange;
    }

    destroy();

    std::unique_lock<std::shared_mutex> lock(vma_mu_);

#ifdef __linux__
    // Reserve [leading PROT_NONE guard][guest arena PROT_NONE][trailing PROT_NONE guard].
    // MAP_NORESERVE avoids committing swap/RAM for unmapped guest regions.
    void* raw = ::mmap(
        nullptr,
        static_cast<std::size_t>(total_reserve),
        PROT_NONE,
        MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE,
        -1,
        0);
    if (raw == MAP_FAILED) {
        return Status::ErrNoMem;
    }

    raw_reservation_ = reinterpret_cast<HostAddr>(raw);
    raw_reservation_size_ = static_cast<std::size_t>(total_reserve);
    host_base_ = raw_reservation_ + cfg.guard_size;
    using_mmap_ = true;
#else
    fallback_buf_.reset(new (std::nothrow) std::uint8_t[cfg.arena_size]());
    if (!fallback_buf_) {
        return Status::ErrNoMem;
    }
    raw_reservation_ = reinterpret_cast<HostAddr>(fallback_buf_.get());
    raw_reservation_size_ = cfg.arena_size;
    host_base_ = raw_reservation_;
    using_mmap_ = false;
#endif

    guest_base_ = cfg.guest_base;
    arena_size_ = cfg.arena_size;
    guard_size_ = cfg.guard_size;
    vmas_.clear();
    vma_epoch_.fetch_add(1, std::memory_order_release);
    return Status::Ok;
}

void MemoryArena::destroy() noexcept {
    std::unique_lock<std::shared_mutex> lock(vma_mu_);
#ifdef __linux__
    if (using_mmap_ && raw_reservation_ != 0) {
        ::munmap(reinterpret_cast<void*>(raw_reservation_), raw_reservation_size_);
    }
#endif
    fallback_buf_.reset();
    raw_reservation_ = 0;
    raw_reservation_size_ = 0;
    host_base_ = 0;
    guest_base_ = 0;
    arena_size_ = 0;
    guard_size_ = 0;
    using_mmap_ = false;
    vmas_.clear();
    vma_epoch_.fetch_add(1, std::memory_order_release);
}

bool MemoryArena::validate_guest_range(GuestAddr addr, std::size_t len) const noexcept {
    if (host_base_ == 0 || arena_size_ == 0) {
        return false;
    }
    std::uint64_t end = 0;
    if (!checked_add_u64(addr, len, end)) {
        return false;
    }
    const GuestAddr limit = guest_base_ + arena_size_;
    return addr >= guest_base_ && end <= limit;
}

Status MemoryArena::apply_host_prot_locked(
    GuestAddr addr, std::size_t len, std::uint32_t guest_prot) noexcept {
    if (len == 0) {
        return Status::Ok;
    }
    if (!validate_guest_range(addr, len) || !is_page_aligned(addr) || !is_page_aligned(len)) {
        return Status::ErrInval;
    }
#ifdef __linux__
    if (using_mmap_) {
        void* p = guest_to_host_ptr_unchecked(addr);
        if (::mprotect(p, len, guest_prot_to_host_prot(guest_prot)) != 0) {
            return Status::ErrNoMem;
        }
    }
#else
    (void)guest_prot;
#endif
    return Status::Ok;
}

bool MemoryArena::check_permissions_locked(
    GuestAddr addr, std::size_t len, std::uint32_t required_prot) const noexcept {
    if (len == 0) {
        return validate_guest_range(addr, 0);
    }
    if (!validate_guest_range(addr, len)) {
        return false;
    }

    const GuestAddr target_end = addr + len;
    GuestAddr cursor = addr;

    // Binary search for first VMA whose end > cursor.
    auto it = std::lower_bound(
        vmas_.begin(), vmas_.end(), cursor,
        [](const GuestVma& v, GuestAddr pos) { return v.end <= pos; });

    while (cursor < target_end) {
        if (it == vmas_.end() || it->start > cursor) {
            return false; // Unmapped hole in guest VA space
        }
        if ((it->prot & required_prot) != required_prot) {
            return false; // Missing logical read/write/exec permission
        }
        cursor = (std::min)(it->end, target_end);
        ++it;
    }
    return true;
}

bool MemoryArena::check_permissions(
    GuestAddr addr, std::size_t len, std::uint32_t required_prot) const noexcept {
    std::shared_lock<std::shared_mutex> lock(vma_mu_);
    return check_permissions_locked(addr, len, required_prot);
}

bool MemoryArena::find_free_gap_locked(
    GuestAddr hint, std::size_t len, GuestAddr& out_addr) const noexcept {
    const GuestAddr limit = guest_base_ + arena_size_;
    if (len == 0 || len > arena_size_) {
        return false;
    }

    // Try hint first if it lies within the arena and does not overlap any VMA.
    if (hint != 0 && is_page_aligned(hint) && validate_guest_range(hint, len)) {
        const GuestAddr hint_end = hint + len;
        bool overlap = false;
        for (const auto& v : vmas_) {
            if (v.start < hint_end && hint < v.end) {
                overlap = true;
                break;
            }
        }
        if (!overlap) {
            out_addr = hint;
            return true;
        }
    }

    // First-fit linear scan over sorted VMAs.
    GuestAddr candidate = guest_base_;
    for (const auto& v : vmas_) {
        if (v.start > candidate && (v.start - candidate) >= len) {
            out_addr = candidate;
            return true;
        }
        if (v.end > candidate) {
            candidate = v.end;
        }
    }
    if (limit > candidate && (limit - candidate) >= len) {
        out_addr = candidate;
        return true;
    }
    return false;
}

void MemoryArena::cut_vmas_locked(GuestAddr start, GuestAddr end) {
    std::vector<GuestVma> updated;
    updated.reserve(vmas_.size() + 2);

    for (const auto& v : vmas_) {
        if (v.end <= start || v.start >= end) {
            updated.push_back(v);
            continue;
        }
        // Left remainder
        if (v.start < start) {
            GuestVma left = v;
            left.end = start;
            updated.push_back(std::move(left));
        }
        // Right remainder
        if (v.end > end) {
            GuestVma right = v;
            const std::uint64_t delta = end - v.start;
            right.start = end;
            if (!right.label.empty() && right.label[0] == '/') {
                right.file_offset += delta;
            }
            updated.push_back(std::move(right));
        }
    }
    vmas_ = std::move(updated);
}

void MemoryArena::insert_vma_locked(GuestVma vma) {
    auto it = std::lower_bound(
        vmas_.begin(), vmas_.end(), vma.start,
        [](const GuestVma& cur, GuestAddr addr) { return cur.start < addr; });
    vmas_.insert(it, std::move(vma));
}

Status MemoryArena::map_region(
    GuestAddr hint,
    std::size_t len,
    std::uint32_t guest_prot,
    bool is_shared,
    bool fixed,
    const std::string& label,
    GuestAddr& out_addr,
    std::uint64_t file_offset,
    std::uint64_t inode) noexcept {
    if (len == 0) {
        return Status::ErrInval;
    }
    std::uint64_t aligned_len = 0;
    if (!align_up_page(len, aligned_len)) {
        return Status::ErrRange;
    }

    std::unique_lock<std::shared_mutex> lock(vma_mu_);
    if (host_base_ == 0) {
        return Status::ErrNoMem;
    }

    GuestAddr target = 0;
    if (fixed) {
        if (!is_page_aligned(hint) ||
            !validate_guest_range(hint, static_cast<std::size_t>(aligned_len))) {
            return Status::ErrInval;
        }
        target = hint;
        cut_vmas_locked(target, target + aligned_len);
    } else {
        if (!find_free_gap_locked(hint, static_cast<std::size_t>(aligned_len), target)) {
            return Status::ErrNoMem;
        }
    }

    const Status st = apply_host_prot_locked(
        target, static_cast<std::size_t>(aligned_len), guest_prot);
    if (st != Status::Ok) {
        return st;
    }

    // Zero-initialize freshly mapped anonymous pages to prevent stale data leaks.
    if ((guest_prot & kProtWrite) != 0) {
        std::memset(guest_to_host_ptr_unchecked(target), 0, static_cast<std::size_t>(aligned_len));
    }

    GuestVma vma;
    vma.start = target;
    vma.end = target + aligned_len;
    vma.prot = guest_prot & (kProtRead | kProtWrite | kProtExec);
    vma.is_shared = is_shared;
    vma.file_offset = file_offset;
    vma.inode = inode;
    vma.label = label;
    insert_vma_locked(std::move(vma));

    vma_epoch_.fetch_add(1, std::memory_order_release);
    out_addr = target;
    return Status::Ok;
}

Status MemoryArena::protect_region(
    GuestAddr addr, std::size_t len, std::uint32_t new_guest_prot) noexcept {
    if (!is_page_aligned(addr) || len == 0) {
        return Status::ErrInval;
    }
    std::uint64_t aligned_len = 0;
    if (!align_up_page(len, aligned_len) ||
        !validate_guest_range(addr, static_cast<std::size_t>(aligned_len))) {
        return Status::ErrNoMem;
    }

    const GuestAddr end = addr + aligned_len;
    const std::uint32_t masked_prot = new_guest_prot & (kProtRead | kProtWrite | kProtExec);

    std::unique_lock<std::shared_mutex> lock(vma_mu_);

    // Verify entire range is mapped before mutating (atomic semantics).
    if (!check_permissions_locked(addr, static_cast<std::size_t>(aligned_len), kProtNone)) {
        return Status::ErrNoMem;
    }

    const Status st = apply_host_prot_locked(
        addr, static_cast<std::size_t>(aligned_len), masked_prot);
    if (st != Status::Ok) {
        return st;
    }

    std::vector<GuestVma> updated;
    updated.reserve(vmas_.size() + 2);
    for (const auto& v : vmas_) {
        if (v.end <= addr || v.start >= end) {
            updated.push_back(v);
            continue;
        }
        if (v.start < addr) {
            GuestVma left = v;
            left.end = addr;
            updated.push_back(std::move(left));
        }
        GuestVma mid = v;
        mid.start = (std::max)(v.start, addr);
        mid.end = (std::min)(v.end, end);
        if (!mid.label.empty() && mid.label[0] == '/') {
            mid.file_offset += (mid.start - v.start);
        }
        mid.prot = masked_prot;
        updated.push_back(std::move(mid));

        if (v.end > end) {
            GuestVma right = v;
            right.start = end;
            if (!right.label.empty() && right.label[0] == '/') {
                right.file_offset += (end - v.start);
            }
            updated.push_back(std::move(right));
        }
    }

    vmas_ = std::move(updated);
    vma_epoch_.fetch_add(1, std::memory_order_release);
    return Status::Ok;
}

Status MemoryArena::unmap_region(GuestAddr addr, std::size_t len) noexcept {
    if (!is_page_aligned(addr) || len == 0) {
        return Status::ErrInval;
    }
    std::uint64_t aligned_len = 0;
    if (!align_up_page(len, aligned_len) ||
        !validate_guest_range(addr, static_cast<std::size_t>(aligned_len))) {
        return Status::ErrInval;
    }

    std::unique_lock<std::shared_mutex> lock(vma_mu_);
    cut_vmas_locked(addr, addr + aligned_len);

#ifdef __linux__
    if (using_mmap_) {
        void* p = guest_to_host_ptr_unchecked(addr);
        // Drop physical pages immediately and revoke access back to PROT_NONE.
        (void)::madvise(p, static_cast<std::size_t>(aligned_len), MADV_DONTNEED);
        (void)::mprotect(p, static_cast<std::size_t>(aligned_len), PROT_NONE);
    }
#endif

    vma_epoch_.fetch_add(1, std::memory_order_release);
    return Status::Ok;
}

Status MemoryArena::copy_from_guest(
    void* host_dst, GuestAddr guest_src, std::size_t len) const noexcept {
    if (len == 0) {
        return Status::Ok;
    }
    if (host_dst == nullptr) {
        return Status::ErrFault;
    }
    std::shared_lock<std::shared_mutex> lock(vma_mu_);
    if (!check_permissions_locked(guest_src, len, kProtRead)) {
        return Status::ErrFault;
    }
    std::memcpy(host_dst, guest_to_host_ptr_unchecked(guest_src), len);
    return Status::Ok;
}

Status MemoryArena::copy_to_guest(
    GuestAddr guest_dst, const void* host_src, std::size_t len) noexcept {
    if (len == 0) {
        return Status::Ok;
    }
    if (host_src == nullptr) {
        return Status::ErrFault;
    }
    std::shared_lock<std::shared_mutex> lock(vma_mu_);
    if (!check_permissions_locked(guest_dst, len, kProtWrite)) {
        return Status::ErrFault;
    }
    std::memcpy(guest_to_host_ptr_unchecked(guest_dst), host_src, len);
    return Status::Ok;
}

Status MemoryArena::read_guest_cstring(
    GuestAddr guest_src, std::size_t max_len, std::string& out) const noexcept {
    out.clear();
    if (max_len == 0) {
        return Status::ErrInval;
    }

    std::shared_lock<std::shared_mutex> lock(vma_mu_);
    if (!validate_guest_range(guest_src, 1)) {
        return Status::ErrFault;
    }

    std::size_t copied = 0;
    GuestAddr cur = guest_src;
    while (copied < max_len) {
        // Check page permissions one page at a time so reading a short string
        // near the end of a page does not fault on an adjacent unmapped page.
        const std::size_t page_rem = kPageSize - static_cast<std::size_t>(cur & (kPageSize - 1ULL));
        const std::size_t chunk = (std::min)(page_rem, max_len - copied);
        if (!check_permissions_locked(cur, chunk, kProtRead)) {
            return Status::ErrFault;
        }
        const auto* ptr = reinterpret_cast<const char*>(guest_to_host_ptr_unchecked(cur));
        const void* nul = std::memchr(ptr, '\0', chunk);
        if (nul != nullptr) {
            const auto n = static_cast<std::size_t>(static_cast<const char*>(nul) - ptr);
            out.append(ptr, n);
            return Status::Ok;
        }
        out.append(ptr, chunk);
        copied += chunk;
        cur += chunk;
    }
    return Status::ErrNameTooLong;
}

std::string MemoryArena::render_proc_maps() const {
    std::shared_lock<std::shared_mutex> lock(vma_mu_);
    std::ostringstream oss;
    char line[512];

    for (const auto& v : vmas_) {
        const char r = (v.prot & kProtRead) ? 'r' : '-';
        const char w = (v.prot & kProtWrite) ? 'w' : '-';
        const char x = (v.prot & kProtExec) ? 'x' : '-';
        const char s = v.is_shared ? 's' : 'p';

        int written = 0;
        if (v.label.empty()) {
            written = std::snprintf(
                line, sizeof(line),
                "%012llx-%012llx %c%c%c%c %08llx %02x:%02x %llu\n",
                static_cast<unsigned long long>(v.start),
                static_cast<unsigned long long>(v.end),
                r, w, x, s,
                static_cast<unsigned long long>(v.file_offset),
                v.dev_major, v.dev_minor,
                static_cast<unsigned long long>(v.inode));
        } else {
            written = std::snprintf(
                line, sizeof(line),
                "%012llx-%012llx %c%c%c%c %08llx %02x:%02x %llu  %s\n",
                static_cast<unsigned long long>(v.start),
                static_cast<unsigned long long>(v.end),
                r, w, x, s,
                static_cast<unsigned long long>(v.file_offset),
                v.dev_major, v.dev_minor,
                static_cast<unsigned long long>(v.inode),
                v.label.c_str());
        }
        if (written > 0) {
            const std::size_t n = (std::min)(static_cast<std::size_t>(written), sizeof(line) - 1);
            oss.write(line, static_cast<std::streamsize>(n));
        }
    }
    return oss.str();
}

std::ptrdiff_t MemoryArena::proc_mem_pread(
    void* host_dst, std::size_t count, GuestAddr offset) const noexcept {
    if (count == 0) {
        return 0;
    }
    if (host_dst == nullptr) {
        return static_cast<std::ptrdiff_t>(Status::ErrFault);
    }

    std::shared_lock<std::shared_mutex> lock(vma_mu_);
    // Strictly prevent reading host memory or unmapped guest holes.
    if (!check_permissions_locked(offset, count, kProtRead)) {
        return static_cast<std::ptrdiff_t>(Status::ErrIo);
    }
    std::memcpy(host_dst, guest_to_host_ptr_unchecked(offset), count);
    return static_cast<std::ptrdiff_t>(count);
}

std::ptrdiff_t MemoryArena::proc_mem_pwrite(
    const void* host_src, std::size_t count, GuestAddr offset) noexcept {
    if (count == 0) {
        return 0;
    }
    if (host_src == nullptr) {
        return static_cast<std::ptrdiff_t>(Status::ErrFault);
    }

    std::shared_lock<std::shared_mutex> lock(vma_mu_);
    // Unlike host Linux /proc/self/mem (which can bypass PROT_READ via FOLL_FORCE),
    // our virtual /proc/self/mem strictly enforces guest kProtWrite so untrusted code
    // cannot tamper with read-only mapped binaries or translator structures.
    if (!check_permissions_locked(offset, count, kProtWrite)) {
        return static_cast<std::ptrdiff_t>(Status::ErrIo);
    }
    std::memcpy(guest_to_host_ptr_unchecked(offset), host_src, count);
    return static_cast<std::ptrdiff_t>(count);
}

std::vector<GuestVma> MemoryArena::snapshot_vmas() const {
    std::shared_lock<std::shared_mutex> lock(vma_mu_);
    return vmas_;
}

} // namespace td::isolation
