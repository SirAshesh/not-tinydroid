#include "td_isolation/app_sandbox.hpp"
#include "td_isolation/memory_arena.hpp"
#include "td_isolation/signal_bridge.hpp"
#include "td_isolation/syscall_bridge.hpp"

#include <cassert>
#include <cstdio>
#include <cstring>
#include <iostream>
#include <string>

using namespace td::isolation;

namespace {

void test_memory_arena_and_virtual_procfs() {
    MemoryArena arena;
    MemoryArena::Config cfg{};
    cfg.guest_base = 0x0000'0000'1000'0000ULL;
    cfg.arena_size = 8ULL * 1024ULL * 1024ULL;
    cfg.guard_size = 4096ULL;
    assert(arena.init(cfg) == Status::Ok);

    // Map guest Bionic libc code segment (R-X) and writable heap (RW-).
    GuestAddr libc_base = 0;
    assert(arena.map_region(
               0x1000'0000ULL, 0x4000, kProtRead | kProtExec, false, true,
               "/system/lib64/libc.so", libc_base, 0, 1234) == Status::Ok);
    assert(libc_base == 0x1000'0000ULL);

    GuestAddr heap_base = 0;
    assert(arena.map_region(
               0, 0x4000, kProtRead | kProtWrite, false, false,
               "[heap]", heap_base) == Status::Ok);

    // Verify integer overflow and out-of-arena bounds checks.
    assert(!arena.validate_guest_range(0xFFFF'FFFF'FFFF'F000ULL, 0x2000));
    assert(!arena.validate_guest_range(0x0000'0000'0000'1000ULL, 0x1000));

    // Verify virtual /proc/self/maps shows ONLY guest VMAs and never leaks host addresses.
    const std::string maps = arena.render_proc_maps();
    assert(maps.find("/system/lib64/libc.so") != std::string::npos);
    assert(maps.find("r-xp") != std::string::npos);
    assert(maps.find("[heap]") != std::string::npos);
    assert(maps.find("ld-linux-x86-64") == std::string::npos);

    char host_addr_hex[32];
    std::snprintf(host_addr_hex, sizeof(host_addr_hex), "%llx",
                  static_cast<unsigned long long>(arena.host_arena_base()));
    assert(maps.find(host_addr_hex) == std::string::npos);

    // Verify virtual /proc/self/mem enforces guest permissions (blocks write to R-X libc).
    const std::uint32_t patch = 0xD503201FU; // ARM64 NOP
    assert(arena.proc_mem_pwrite(&patch, sizeof(patch), libc_base) ==
           static_cast<std::ptrdiff_t>(Status::ErrIo));

    // Allowed write/read on RW heap via /proc/self/mem.
    assert(arena.proc_mem_pwrite(&patch, sizeof(patch), heap_base) ==
           static_cast<std::ptrdiff_t>(sizeof(patch)));
    std::uint32_t readback = 0;
    assert(arena.proc_mem_pread(&readback, sizeof(readback), heap_base) ==
           static_cast<std::ptrdiff_t>(sizeof(readback)));
    assert(readback == patch);

    // Reject /proc/self/mem access to arbitrary host address.
    assert(arena.proc_mem_pread(&readback, sizeof(readback), arena.host_arena_base()) ==
           static_cast<std::ptrdiff_t>(Status::ErrIo));

    // Verify mprotect splitting & epoch increment.
    const std::uint64_t epoch_before = arena.vma_epoch();
    assert(arena.protect_region(heap_base + 0x1000, 0x1000, kProtRead) == Status::Ok);
    assert(arena.vma_epoch() > epoch_before);
    assert(!arena.check_permissions(heap_base + 0x1000, 0x1000, kProtWrite));
    assert(arena.check_permissions(heap_base, 0x1000, kProtWrite));
    assert(arena.check_permissions(heap_base + 0x2000, 0x1000, kProtWrite));

    std::cout << "[PASS] MemoryArena + Virtual /proc/self/{maps,mem}\n";
}

void test_syscall_abi_and_hardware_emulation() {
    MemoryArena arena;
    MemoryArena::Config cfg{};
    cfg.guest_base = 0x2000'0000ULL;
    cfg.arena_size = 4ULL * 1024ULL * 1024ULL;
    cfg.guard_size = 4096ULL;
    assert(arena.init(cfg) == Status::Ok);

    GuestAddr data_page = 0;
    assert(arena.map_region(0, 0x4000, kProtRead | kProtWrite, false, false, "[stack]", data_page) ==
           Status::Ok);

    HardwareProfile hw;
    GuestSignalTable sigs;
    SyscallBridge bridge(arena, hw, sigs);

    // 1. Verify ARM64 stat ABI translation (128-byte layout).
    HostStatInfo host_st{};
    host_st.ino = 0x12345678ULL;
    host_st.mode = 0100755;
    host_st.nlink = 2;
    host_st.size = 65536;
    const Arm64Stat a64_st = SyscallBridge::convert_stat_host_to_arm64(host_st);
    assert(a64_st.st_ino == 0x12345678ULL);
    assert(a64_st.st_mode == 0100755);
    assert(a64_st.st_nlink == 2);
    assert(a64_st.st_size == 65536);

    // 2. Verify uname syscall returns aarch64 cleanly.
    Arm64CpuState cpu{};
    cpu.x[8] = arm64_sys::kUname;
    cpu.x[0] = data_page;
    assert(bridge.dispatch(cpu, 1001, 1001) == 0);
    Arm64UtsName uts{};
    assert(arena.copy_from_guest(&uts, data_page, sizeof(uts)) == Status::Ok);
    assert(std::strcmp(uts.machine, "aarch64") == 0);
    assert(std::strcmp(uts.sysname, "Linux") == 0);

    // 3. Verify /proc/cpuinfo interception (including traversal canonicalization).
    const char* tricky_path = "/proc/self/../cpuinfo";
    assert(arena.copy_to_guest(data_page + 0x1000, tricky_path, std::strlen(tricky_path) + 1) ==
           Status::Ok);
    cpu.x[8] = arm64_sys::kOpenat;
    cpu.x[0] = static_cast<std::uint64_t>(-100); // AT_FDCWD
    cpu.x[1] = data_page + 0x1000;
    const std::int64_t fd = bridge.dispatch(cpu, 1001, 1001);
    assert(fd >= 0);

    cpu.x[8] = arm64_sys::kRead;
    cpu.x[0] = static_cast<std::uint64_t>(fd);
    cpu.x[1] = data_page + 0x2000;
    cpu.x[2] = 0x1000;
    const std::int64_t nread = bridge.dispatch(cpu, 1001, 1001);
    assert(nread > 0);
    std::string cpuinfo(static_cast<std::size_t>(nread), '\0');
    assert(arena.copy_from_guest(cpuinfo.data(), data_page + 0x2000, cpuinfo.size()) == Status::Ok);
    assert(cpuinfo.find("asimd") != std::string::npos);
    assert(cpuinfo.find("aes") != std::string::npos);
    assert(cpuinfo.find("sha2") != std::string::npos);
    assert(cpuinfo.find("GenuineIntel") == std::string::npos);
    assert(cpuinfo.find("AuthenticAMD") == std::string::npos);

    // 4. Verify Android properties consistency.
    std::string abi;
    assert(hw.get_android_property("ro.product.cpu.abi", abi) && abi == "arm64-v8a");

    // 5. Verify clone flag allowlist rejects CLONE_NEWUSER (0x10000000).
    ValidatedCloneRequest clone_req{};
    assert(bridge.validate_clone_args(
               0x10000000ULL | 0x00010900ULL, data_page + 0x1000, 0, 0, 0, clone_req) ==
           Status::ErrPerm);

    // 6. Verify futex rejects unaligned guest pointer and invalid timespec.
    ValidatedFutexRequest futex_req{};
    assert(bridge.validate_futex_args(data_page + 1, 0, 0, 0, 0, 0, futex_req) == Status::ErrInval);
    Arm64Timespec bad_ts{-1, 500};
    assert(arena.copy_to_guest(data_page + 0x200, &bad_ts, sizeof(bad_ts)) == Status::Ok);
    assert(bridge.validate_futex_args(data_page, 0, 0, data_page + 0x200, 0, 0, futex_req) ==
           Status::ErrInval);

    std::cout << "[PASS] SyscallBridge + ABI Translation + Virtual Hardware\n";
}

void test_signal_forwarding_and_register_sync() {
    MemoryArena arena;
    MemoryArena::Config cfg{};
    cfg.guest_base = 0x3000'0000ULL;
    cfg.arena_size = 4ULL * 1024ULL * 1024ULL;
    cfg.guard_size = 4096ULL;
    assert(arena.init(cfg) == Status::Ok);

    GuestAddr code_page = 0;
    GuestAddr stack_page = 0;
    assert(arena.map_region(0x3000'0000ULL, 0x4000, kProtRead | kProtExec, false, true,
                            "/data/app/game/libgame.so", code_page) == Status::Ok);
    assert(arena.map_region(0x3001'0000ULL, 0x10000, kProtRead | kProtWrite, false, true,
                            "[stack]", stack_page) == Status::Ok);

    JitCodeCache jit;
    assert(jit.init(64 * 1024) == Status::Ok);

    const std::uint8_t dummy_x86[8] = {0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0xC3};
    HostAddr rx_entry = 0;
    assert(jit.emit_code(0, dummy_x86, sizeof(dummy_x86), rx_entry) == Status::Ok);

    // Publish JIT metadata: RBX holds ARM64 x0, R12 holds ARM64 x1, R13 holds SP,
    // and x86 EFLAGS holds live SUB/CMP flags (CF=0 => ARM64 C=1).
    JitPcEntry entry = JitPcEntry::make_default();
    entry.host_rip = rx_entry;
    entry.host_len = 8;
    entry.guest_pc = code_page + 0x100;
    entry.flags_mode = FlagsSyncMode::FromX86SubFlags;
    entry.gpr_map[kX86Rbx] = 0;  // x0
    entry.gpr_map[kX86R12] = 1;  // x1
    entry.gpr_map[kX86R13] = 31; // SP
    entry.xmm_map[0] = 5;        // v5

    JitPcMap pc_map;
    pc_map.publish({entry});

    GuestSignalTable sig_table;
    Arm64KernelSigAction sa{};
    sa.sa_handler = code_page + 0x400; // Valid executable guest handler PC
    sa.sa_flags = 0x4;                 // SA_SIGINFO
    assert(sig_table.set_action(11 /* SIGSEGV */, &sa, nullptr) == Status::Ok);

    const GuestAddr trampoline = code_page + 0x800;
    SignalBridge sig_bridge(arena, jit, pc_map, sig_table, trampoline);

    // Simulate faulting x86_64 host state inside JIT RX cache.
    HostX86Context host_ctx{};
    host_ctx.rip = rx_entry + 2;
    host_ctx.gpr[kX86Rbx] = 0xDEAD'BEEF'0000'0001ULL;
    host_ctx.gpr[kX86R12] = 0xCAFE'BABE'0000'0002ULL;
    host_ctx.gpr[kX86R13] = stack_page + 0xF000;
    host_ctx.eflags = kX86FlagZF; // ZF=1, CF=0 => ARM64 Z=1, C=1 (no borrow)
    host_ctx.xmm[0] = {0x1122334455667788ULL, 0x99AABBCCDDEEFF00ULL};

    Arm64CpuState guest_cpu{};
    assert(sig_bridge.reconstruct_arm64_state(host_ctx, guest_cpu) == Status::Ok);
    assert(guest_cpu.x[0] == 0xDEAD'BEEF'0000'0001ULL);
    assert(guest_cpu.x[1] == 0xCAFE'BABE'0000'0002ULL);
    assert(guest_cpu.sp == stack_page + 0xF000);
    assert(guest_cpu.pc == code_page + 0x100);
    assert((guest_cpu.pstate & kArm64PstateZ) != 0);
    assert((guest_cpu.pstate & kArm64PstateC) != 0);
    assert(guest_cpu.v[5][0] == 0x1122334455667788ULL);

    // Deliver SIGSEGV to guest handler.
    GuestThreadSignalState thread_sig{};
    assert(sig_bridge.deliver_guest_signal(11, 1, 0x0, guest_cpu, thread_sig) == Status::Ok);
    assert(guest_cpu.pc == code_page + 0x400);
    assert(guest_cpu.x[0] == 11);
    assert(guest_cpu.x[30] == trampoline);
    assert((guest_cpu.sp & 15ULL) == 0);

    // Simulate guest handler advancing PC by 4 bytes inside ucontext before rt_sigreturn.
    Arm64RtSigFrame frame{};
    assert(arena.copy_from_guest(&frame, guest_cpu.sp, sizeof(frame)) == Status::Ok);
    assert(frame.info.si_signo == 11);
    assert(frame.uc.uc_mcontext.pc == code_page + 0x100);
    frame.uc.uc_mcontext.pc = code_page + 0x104;
    assert(arena.copy_to_guest(guest_cpu.sp, &frame, sizeof(frame)) == Status::Ok);

    // Execute rt_sigreturn and verify restored state.
    assert(sig_bridge.handle_guest_sigreturn(guest_cpu, thread_sig) == Status::Ok);
    assert(guest_cpu.pc == code_page + 0x104);
    assert(guest_cpu.x[0] == 0xDEAD'BEEF'0000'0001ULL);
    assert(guest_cpu.sp == stack_page + 0xF000);
    assert(guest_cpu.v[5][1] == 0x99AABBCCDDEEFF00ULL);

    // Verify faults outside JIT RX cache are rejected fail-closed.
    HostX86Context host_bug_ctx = host_ctx;
    host_bug_ctx.rip = 0x12345678ULL;
    assert(sig_bridge.reconstruct_arm64_state(host_bug_ctx, guest_cpu) == Status::ErrPerm);

    std::cout << "[PASS] SignalBridge + x86_64->ARM64 Context Sync + rt_sigreturn\n";
}

void test_seccomp_bpf_policy() {
    const auto prog = SeccompPolicy::build_x86_64_translator_filter(true, false);
    assert(!prog.empty());

    // Allowed normal syscall: futex (202) on x86_64.
    SeccompData d{};
    d.arch = kAuditArchX86_64;
    d.nr = 202;
    assert(SeccompPolicy::evaluate_filter(prog, d) == kSeccompRetAllow);

    // Allowed W^X compliant mmap: PROT_READ | PROT_WRITE (3).
    d.nr = 9; // mmap
    d.args[2] = 0x3;
    assert(SeccompPolicy::evaluate_filter(prog, d) == kSeccompRetAllow);

    // Blocked W^X violation mmap: PROT_READ | PROT_WRITE | PROT_EXEC (7).
    d.nr = 9;
    d.args[2] = 0x7;
    assert(SeccompPolicy::evaluate_filter(prog, d) == (kSeccompRetErrno | 1U));

    // Blocked W^X violation mprotect: PROT_WRITE | PROT_EXEC (6).
    d.nr = 10;
    d.args[2] = 0x6;
    assert(SeccompPolicy::evaluate_filter(prog, d) == (kSeccompRetErrno | 1U));

    // Blocked dangerous syscalls: execve (59), ptrace (101), mount (165), bpf (321), io_uring_setup (425).
    for (int dangerous_nr : {59, 101, 165, 310, 311, 321, 323, 425}) {
        d.arch = kAuditArchX86_64;
        d.nr = dangerous_nr;
        assert(SeccompPolicy::evaluate_filter(prog, d) == kSeccompRetKillProc);
    }

    // Blocked wrong architecture (i386 = 0x40000003).
    d.arch = 0x40000003U;
    d.nr = 0; // read
    assert(SeccompPolicy::evaluate_filter(prog, d) == kSeccompRetKillProc);

    // Blocked x32 ABI syscall (bit 30 set).
    d.arch = kAuditArchX86_64;
    d.nr = static_cast<std::int32_t>(0x40000000U | 0U);
    assert(SeccompPolicy::evaluate_filter(prog, d) == kSeccompRetKillProc);

    // Verify SandboxConfig rejects path traversal.
    SandboxConfig bad_cfg{};
    bad_cfg.app_package_id = "com.example.test";
    bad_cfg.rootfs_staging_dir = "/tmp/../etc";
    bad_cfg.system_image_dir = "/opt/system";
    bad_cfg.app_data_dir = "/opt/data";
    assert(AppSandbox::validate_config(bad_cfg) == Status::ErrInval);

    std::cout << "[PASS] Seccomp-BPF Policy + W^X Kernel Guard + Sandbox Config Validation\n";
}

} // namespace

int main() {
    test_memory_arena_and_virtual_procfs();
    test_syscall_abi_and_hardware_emulation();
    test_signal_forwarding_and_register_sync();
    test_seccomp_bpf_policy();
    std::cout << "All Tinydroid isolation & hardening tests passed!\n";
    return 0;
}
