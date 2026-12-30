# Cetak Biru Arsitektur Isolasi & Hardening Lapisan Translasi ARM64-ke-x86_64 (Fork Tinydroid)

Dokumen ini mendefinisikan cetak biru arsitektur, analisis model ancaman (*threat model*), dan panduan integrasi modul C/C++ (`sandbox/`) untuk evolusi fork Tinydroid dengan model eksekusi berlapis yang terisolasi penuh:

```text
[Host x86_64 Kernel & OS]
   └── [Per-App Isolated Sandbox: User/Mount/PID/IPC/UTS NS + NoNewPrivs + Seccomp-BPF]
          └── [Lapisan Translasi Biner ARM64 (Host x86_64 DBT + Dual-Mapped W^X JIT Cache)]
                 ├── [Syscall & ABI Bridge (ARM64 -> x86_64 + Virtual Hardware/ProcFS)]
                 ├── [Signal Forwarding & Context Sync (x86_64 ucontext -> ARM64 rt_sigframe)]
                 └── [Guest Virtual Address Arena (Guard-Isolated ARM64 Memory Space)]
                        └── [Aplikasi Android ARM64: Bionic libc, linker64, app .so, DEX/ART]
```

> **Catatan Konteks Repository Saat Ini**
> Pada implementasi Tinydroid saat ini ([SECURITY.md](../SECURITY.md), [docs/architecture.md](architecture.md)), kode native ARM64 berjalan di dalam ruang alamat proses yang sama dengan runtime host (`core/src/a64/proc.rs`, `core/src/a64/jit/mod.rs`, `core/src/a64/signal.rs`, `core/src/a64/trap.rs`) tanpa dinding isolasi OS lapis kedua. Modul di direktori [`sandbox/`](../sandbox/) merancang dan mengimplementasikan komponen defensif ber-ABI C/C++ agar dapat diintegrasikan secara bertahap ke `host/src/unix/` dan `core/src/a64/` melalui FFI.

---

## 1. Pemisahan Ruang Memori antara Translator (x86_64) dan Guest (ARM64)

### 1.1 Strategi Partisi Virtual Address Space (VAS)
Pada arsitektur x86_64 dengan 4-level paging (48-bit user VA: `0x0000_0000_0000` – `0x0000_7FFF_FFFF_FFFF`), ruang alamat dipartisi secara tegas menjadi zona yang tidak saling tumpang tindih:

| Rentang Alamat Virtual | Pemilik | Proteksi Host | Keterangan |
|---|---|---|---|
| `0x0000_0000_0000` – `0x0000_0001_0000` | Null/Zero Guard | `PROT_NONE` | Menangkap null-dereference guest |
| `0x0000_1000_0000` – `0x0000_7FFF_0000` (atau arena 4 GiB / 39-bit) | **Guest ARM64 Arena** | Dinamis per VMA guest (`R/W/PROT_NONE`) | Bionic `linker64`, `libc.so`, `.so` aplikasi, heap, stack, `mmap` guest. **Halaman kode guest tidak pernah diberi bit `PROT_EXEC` host** — eksekusi hanya melalui DBT/JIT. |
| `0x0000_8000_0000` – `0x0001_0000_0000` | **Redzone Guard Region** | `PROT_NONE` (tanpa backing page) | Mencegah overflow/underflow indeks 32-bit bertanda maupun tak bertanda keluar dari arena guest. |
| `0x0001_0000_0000+` (Host ASLR High VA) | **Translator Runtime & Host Libs** | `R/W` atau `R/X` (W^X ketat) | Binary Tinydroid, pustaka native host x86_64, metadata VMA, tabel syscall. |
| Dua mapping terpisah via `memfd_create` / shared shm | **JIT Code Cache (Dual-Mapped W^X)** | Alias RW (`PROT_READ\|PROT_WRITE`) & Alias RX (`PROT_READ\|PROT_EXEC`) | Tidak pernah ada satu halaman pun yang `RWX` secara bersamaan (selaras dengan prinsip `Space { rw, rx }` di `core/src/a64/jit/mod.rs`). |

### 1.2 Pencegahan Akses Liar Guest ke Memori Host
1. **Address Masking / Bounds Enforcement pada Kode JIT**:
   - Semua instruksi `LDR`/`STR` hasil translasi dari ARM64 menggunakan register base arena (mis. `R15` atau register khusus) + validasi rentang (masking 32-bit/36-bit atau perbandingan batas terhadap `arena_size`) sebelum dereferensi.
   - Halaman di luar arena guest tidak pernah bisa dituju dengan aritmetika offset guest karena keberadaan *guard region* `PROT_NONE` berukuran besar di kedua ujung arena.
2. **Intel MPK / PKU (Opsional untuk CPU Host Mendukung)**:
   - Halaman internal translator dan alias RW JIT cache ditandai dengan *Protection Key* khusus (`pkey_mprotect`). Sebelum masuk ke blok JIT, PKRU memblokir read/write ke key translator (`WRPKRU`), dan memulihkannya saat keluar ke runtime trampoline.
3. **W^X Ketat pada JIT Cache**:
   - Alias RW JIT hanya diakses oleh thread kompilator JIT (dan idealnya di-unmap atau dikunci via MPK saat eksekusi guest).

### 1.3 Virtualisasi `/proc/self/maps` dan `/proc/self/mem`
Aplikasi Android (termasuk mesin anti-cheat modern, Crashpad/Breakpad, dan ART/Bionic) membaca `/proc/self/maps`, `/proc/self/smaps`, dan `/proc/self/mem` untuk verifikasi integritas kode, unwinding stack, serta *self-inspection*.

- **Virtual `/proc/self/maps`** (`MemoryArena::render_proc_maps()`):
  - Syscall `openat("/proc/self/maps")` atau `/proc/<guest_tid>/maps` dicegat oleh Syscall Bridge dan tidak pernah diteruskan ke kernel host.
  - Konten disintesis murni dari `GuestVmaTable` internal (hanya segmen milik guest: `[heap]`, `[stack]`, `/system/bin/linker64`, `/system/lib64/libc.so`, `/data/app/.../lib/arm64/*.so`, `[vdso]`).
  - Bit proteksi yang ditampilkan (`r-xp`, `r--p`, `rw-p`) mencerminkan izin **logis guest ARM64** (bukan izin host di mana kode ARM64 sebenarnya `PROT_READ` tanpa `PROT_EXEC`).
  - Alamat JIT cache, binary translator x86_64, pustaka host (`ld-linux-x86-64.so.2`, `libc.so.6` host), dan stack host **sama sekali tidak ada** dalam output.
- **Virtual `/proc/self/mem`** (`MemoryArena::proc_mem_pread()` / `proc_mem_pwrite()`):
  - Akses `openat("/proc/self/mem")` mengembalikan descriptor virtual internal yang ditangani langsung oleh `MemoryArena`.
  - Operasi `pread`/`pwrite` memverifikasi setiap halaman target terhadap `GuestVmaTable` dengan pemeriksaan *integer overflow* (`addr + len` aman) dan menolak alamat di luar arena guest dengan `EIO`/`EFAULT`.
  - Menutup celah klasik di mana aplikasi berbahaya menggunakan `pwrite("/proc/self/mem", ...)` untuk menimpa kode JIT host atau menembus proteksi `PROT_READ` milik runtime translator.

Implementasi modular: [`sandbox/include/td_isolation/memory_arena.hpp`](../sandbox/include/td_isolation/memory_arena.hpp) dan [`sandbox/src/memory_arena.cpp`](../sandbox/src/memory_arena.cpp).

---

## 2. Konsistensi Emulasi Arsitektur & Syscall Translation (ARM64-to-x86_64)

### 2.1 Penyelarasan Nomor Syscall & Pencegahan Memory Corruption ABI
Kernel Linux `aarch64` menggunakan tabel nomor syscall generik (`asm-generic/unistd.h`), sedangkan `x86_64` memiliki nomor syscall historis yang berbeda drastis (contoh: `openat` = 56 di ARM64 vs 257 di x86_64; `mmap` = 222 vs 9; `clone` = 220 vs 56; `futex` = 98 vs 202; `rt_sigaction` = 134 vs 13).

Lebih kritis lagi, **tata letak struktur data ABI di memori berbeda antar arsitektur**:

1. **`struct stat` (ARM64 `asm-generic/stat.h` vs x86_64 `asm/stat.h`)**:
   - Pada `x86_64`: `st_nlink` berada *sebelum* `st_mode` dan berukuran 64-bit (`unsigned long`), ukuran total struct 144 byte.
   - Pada `aarch64`: `st_mode` (32-bit) berada *sebelum* `st_nlink` (32-bit), diikuti `st_uid`, `st_gid`, `st_rdev`, padding `__pad1`, `st_size`, `st_blksize` (32-bit), `__pad2`, `st_blocks`, timestamps (`st_atim`, `st_mtim`, `st_ctim`), ukuran total 128 byte.
   - Meneruskan pointer guest langsung ke `fstatat` host x86_64 akan menyebabkan **buffer overflow 16 byte** dan korupsi field `st_mode`/`st_nlink`!
   - Solusi: Jalankan syscall ke buffer lokal host `struct stat`, lalu marshaling field-by-field ke `Arm64Stat` (128 byte) dan salin via `copy_to_guest()`.

2. **`rt_sigaction` (`struct kernel_sigaction`)**:
   - Validasi `sigsetsize == 8` (64-bit signal mask).
   - Pada ARM64, kernel menggunakan `vdso` `__kernel_rt_sigreturn` bila `SA_RESTORER` tidak disetel; sementara x86_64 mensyaratkan `SA_RESTORER` saat memanggil `rt_sigaction` mentah.
   - Solusi: Handler sinyal guest **tidak pernah** didaftarkan langsung ke kernel host. Handler disimpan di tabel sinyal virtual milik runtime, sedangkan kernel host hanya memanggil satu *unified host signal dispatcher*.

3. **`clone` / `clone3`**:
   - Urutan argumen `clone` berbeda! Pada x86_64: `(flags, stack, ptid, ctid, tls)`. Pada ARM64: `(flags, stack, ptid, tls, ctid)` — **posisi `tls` dan `ctid` terbalik!**
   - Solusi: Validasi flag melalui allowlist ketat (`CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD | CLONE_SYSVSEM | CLONE_SETTLS | CLONE_PARENT_SETTID | CLONE_CHILD_CLEARTID | CLONE_CHILD_SETTID`). Tolak flag berbahaya seperti `CLONE_NEWUSER`, `CLONE_NEWNS`, `CLONE_PTRACE`, `CLONE_UNTRACED`.

4. **`futex`**:
   - Validasi keselarasan 4-byte (`(uaddr & 3) == 0`) dan pastikan 4 byte di `uaddr` berada di VMA guest yang valid dan terbaca.
   - Filter operasi (`op & FUTEX_CMD_MASK`) hanya ke operasi standar (`WAIT`, `WAKE`, `WAIT_BITSET`, `WAKE_BITSET`, `REQUEUE`, `CMP_REQUEUE`, `LOCK_PI`, `UNLOCK_PI`).
   - Salin `struct timespec` (jika dipakai) ke buffer lokal host sebelum meneruskan ke kernel untuk mencegah TOCTOU / negative `tv_nsec` invalid.

### 2.2 Virtualisasi Informasi Perangkat Keras & Properti Android
Agar aplikasi ARM64 (termasuk library kriptografi, game engine Unity/Unreal, dan modul integritas) berjalan konsisten tanpa bocornya identitas x86_64:
- **`uname(2)`**: Mengisi `sysname="Linux"`, `machine="aarch64"`, `release="5.15.104-android13-8-g000000000000"` (konsisten dengan ABI Android yang diemulasi), `nodename="localhost"`.
- **`/proc/cpuinfo`**: Disintesis secara deterministik dengan jumlah core terkonfigurasi, `CPU architecture: 8`, dan `Features : fp asimd evtstrm aes pmull sha1 sha2 crc32 atomics fphp asimdhp cpuid asimdrdm lrcpc dcpop asimddp` — **hanya mengumumkan fitur instruksi yang benar-benar didukung oleh interpreter & JIT ARM64** (mencegah aplikasi menjalankan instruksi SVE/BTI/PAC yang belum diemulasi dan crash dengan `SIGILL`).
- **`AT_HWCAP` / `AT_HWCAP2` pada Auxiliary Vector (`auxv`)**: Harus sinkron 100% bit-per-bit dengan daftar `Features` di `/proc/cpuinfo`.
- **Android System Properties**: Menyediakan properti read-only konsisten (`ro.product.cpu.abi=arm64-v8a`, `ro.product.cpu.abilist=arm64-v8a`, `ro.product.cpu.abilist64=arm64-v8a`, `ro.product.cpu.abilist32=`).

Implementasi modular: [`sandbox/include/td_isolation/syscall_bridge.hpp`](../sandbox/include/td_isolation/syscall_bridge.hpp) dan [`sandbox/src/syscall_bridge.cpp`](../sandbox/src/syscall_bridge.cpp).

---

## 3. Penanganan Signal & Sinkronisasi Konteks CPU (ARM64 Register State)

### 3.1 Alur Signal Forwarding yang Aman (*Async-Signal-Safe*)
Ketika fault sinkron (`SIGSEGV`, `SIGILL`, `SIGTRAP`, `SIGBUS`, `SIGFPE`) terjadi saat mengeksekusi kode x86_64 hasil JIT:

```text
[Host CPU Fault di JIT RX Cache]
   │  (Kernel host melompat ke unified sigaction handler pada host sigaltstack)
   ▼
1. Identifikasi Asal RIP:
   - Apakah RIP berada di rentang JIT RX Cache?
     - Jika TIDAK (fault di kode translator host) -> fail-closed / abort aman (bukan fault guest!).
2. Lookup Lock-Free PC Metadata (`JitPcMap`):
   - Pencarian biner lock-free pada tabel terurut (`host_rip` -> `guest_pc`, register map, flags state).
   - ZERO heap allocation, ZERO mutex lock di dalam signal handler!
3. Rekonstruksi State ARM64 (`reconstruct_arm64_state`):
   - Membaca register live x86_64 dari `ucontext_t` host (`uc_mcontext.gregs[]`, `fpregs`).
   - Memetakan register host yang dipin (`RBX`, `R12`, dst.) kembali ke `Arm64CpuState::x[0..30]`, `sp`, `pc`.
   - Mengonversi bit `EFLAGS` x86_64 (`SF`, `ZF`, `CF`, `OF`) ke ARM64 `PSTATE` (`N`, `Z`, `C`, `V`) dengan penanganan pembalikan carry flag untuk instruksi `SUB`/`CMP` bila diperlukan.
   - Menyalin vektor `XMM0..XMM15` kembali ke register SIMD ARM64 `v[0..31]` yang aktif di register host.
4. Validasi & Pembangunan `rt_sigframe` ARM64 pada Stack Guest:
   - Pilih stack target: `guest_altstack` (jika `SA_ONSTACK` aktif dan belum berada di altstack) atau `guest_sp - 128` (redzone safety margin), lalu ratakan ke batas 16-byte (`sp & ~15ULL`).
   - Verifikasi seluruh rentang `[frame_sp, frame_sp + sizeof(Arm64RtSigFrame))` berada di VMA guest yang writable (`PROT_WRITE`). Jika stack overflow -> kirim fatal termination tanpa merusak memori host.
   - Tulis `Arm64SigInfo` (128B), `Arm64UContext` (termasuk `fault_address`, `regs[0..30]`, `sp`, `pc`, `pstate`), dan `Arm64FpsimdContext` (`magic = 0x46508001`) + terminator record (`0, 0`).
   - Atur `x[0] = signo`, `x[1] = guest_siginfo_ptr`, `x[2] = guest_ucontext_ptr`, `x[30] (LR) = guest_sigreturn_trampoline`, `sp = frame_sp`, `pc = guest_handler_pc`.
5. Pengalihan Kendali Host:
   - Signal handler host tidak langsung mengeksekusi kode guest; ia mengubah `host_ucontext->RIP` menuju *trampoline recovery* translator (serupa `tinydroid_land` di `core/src/a64/trap.rs`) agar eksekusi keluar secara bersih ke loop dispatcher ARM64.
6. `rt_sigreturn` Guest:
   - Saat handler guest selesai (`RET` ke `LR`), trampoline menjalankan `SVC #139` (`rt_sigreturn`).
   - Syscall Bridge membaca kembali `Arm64UContext` dari stack guest (termasuk modifikasi register oleh handler guest — penting untuk GC barrier, null-check folding, dan proteksi anti-tamper), memvalidasi ulang `pc`/`sp`/`pstate`, dan memulihkan `Arm64CpuState`.
```

### 3.2 Proteksi terhadap Nested Fault & Infinite Fault Loop
- Mencatat `(guest_pc, signo, fault_addr)` terakhir bersama penghitung fault berurutan tanpa progres instruksi.
- Jika sinyal yang sama memicu fault di dalam handler-nya sendiri sementara sinyal sedang diblokir (`sigmask`), atau terjadi *fault loop* melebihi batas ambang, thread guest dihentikan secara terkendali tanpa memicu *stack overflow* di proses host.

Implementasi modular: [`sandbox/include/td_isolation/signal_bridge.hpp`](../sandbox/include/td_isolation/signal_bridge.hpp) dan [`sandbox/src/signal_bridge.cpp`](../sandbox/src/signal_bridge.cpp).

---

## 4. Isolasi Sandbox & Hardening Keamanan Per-Aplikasi

Mekanisme *defense-in-depth* memastikan bahwa **bahkan jika penyerang menemukan bug 0-day di JIT compiler atau syscall translator**, proses tetap terkurung di dalam kotak pasir OS:

1. **Sanitasi File Descriptor (`sanitize_fds`)**:
   - Menutup seluruh FD yang tidak terdaftar secara eksplisit (`close_range(3, ~0U, 0)` dengan fallback iterasi `/proc/self/fd`) sehingga tidak ada FD milik host/broker yang bocor ke sandbox.
2. **Linux Namespaces (`unshare` / `clone`)**:
   - `CLONE_NEWUSER`: Menjalankan sandbox tanpa privilese root sejati; memetakan UID/GID internal sandbox ke UID/GID unprivileged pengguna host (dan menulis `"deny"` ke `/proc/self/setgroups`).
   - `CLONE_NEWNS`: Mount namespace privat dengan `MS_REC | MS_PRIVATE`, membangun rootfs minimal per aplikasi (`/system` read-only bind mount, `/data/data/<pkg>` read-write dengan `MS_NOSUID | MS_NODEV | MS_NOEXEC`, `/tmp` berbasis `tmpfs` terbatas ukuran), lalu melakukan `pivot_root` dan `umount2(old_root, MNT_DETACH)`.
   - `CLONE_NEWPID` & `CLONE_NEWIPC` & `CLONE_NEWUTS`: Proses guest tidak dapat melihat proses host lain, tidak dapat menempel via IPC host, dan memiliki hostname terisolasi.
3. **Privilege & Capability Hardening**:
   - Membuang seluruh Linux Capabilities (`capset` semua set = 0 dan `PR_CAPBSET_DROP`).
   - Mengaktifkan `PR_SET_DUMPABLE(0)` (mencegah ptrace dan core dump kebocoran memori).
   - Mengaktifkan `PR_SET_NO_NEW_PRIVS(1)` sebelum memasang filter seccomp (mencegah eskalasi via setuid/file capabilities).
   - Menerapkan `setrlimit` (`RLIMIT_NOFILE`, `RLIMIT_AS`, `RLIMIT_CORE = 0`, `RLIMIT_NPROC`).
4. **Seccomp-BPF Allowlist pada Proses Host x86_64**:
   - Memverifikasi `seccomp_data.arch == AUDIT_ARCH_X86_64` (memblokir serangan *syscall confusion* x32/i386 `int 0x80`).
   - Menerapkan kebijakan **default-deny (`SECCOMP_RET_KILL_PROCESS` atau `SECCOMP_RET_ERRNO(EPERM)`)**.
   - Hanya mengizinkan syscall host minimum yang dibutuhkan runtime translator (`read`, `write`, `pread64`, `pwrite64`, `close`, `fstat`, `mmap` tanpa `PROT_WRITE|PROT_EXEC` bersamaan, `mprotect` tanpa `PROT_WRITE|PROT_EXEC` bersamaan, `munmap`, `madvise`, `futex`, `clock_gettime`, `rt_sigaction`, `rt_sigprocmask`, `rt_sigreturn`, `sigaltstack`, `exit`, `exit_group`, `tgkill`, `epoll_*`, `eventfd2`, `memfd_create` jika diperlukan JIT awal, dll.).
   - Secara eksplisit **memblokir** syscall berisiko tinggi: `execve`, `execveat`, `ptrace`, `process_vm_readv`, `process_vm_writev`, `bpf`, `io_uring_setup`, `userfaultfd`, `mount`, `umount2`, `pivot_root`, `unshare`, `setns`, `kexec_load`, `init_module`, `open_by_handle_at`, `chroot`.

Implementasi modular: [`sandbox/include/td_isolation/app_sandbox.hpp`](../sandbox/include/td_isolation/app_sandbox.hpp) dan [`sandbox/src/app_sandbox.cpp`](../sandbox/src/app_sandbox.cpp).

---

## 5. Analisis Model Ancaman (Threat Model) Translasi Lintas-CPU (x86_64 <-> ARM64)

### 5.1 Aset yang Dilindungi
- Integritas dan kerahasiaan filesystem, memori, dan proses sistem Host x86_64.
- Integritas memori internal Translator Runtime (tabel VMA, JIT compiler, host stack, pointer fungsi C++/Rust).
- Isolasi antar aplikasi Android (data aplikasi A tidak boleh bocor ke aplikasi B).
- Konsistensi lingkungan emulasi ARM64 agar tidak terjadi *undefined behavior* atau crash pada aplikasi sah.

### 5.2 Matriks Ancaman & Mitigasi Defensif

| ID | Vektor Ancaman | Dampak Potensial | Mitigasi Arsitektural & Implementasi Kode |
|---|---|---|---|
| **TM-01** | **Guest-to-Host Arbitrary Read/Write (Pointer Escape)** via kode JIT atau argumen syscall tidak tervalidasi | Korupsi heap translator, pengambilalihan kendali proses x86_64 | Pemisahan VA Arena + Redzone `PROT_NONE` + seluruh akses memori guest melalui `copy_from_guest` / `copy_to_guest` dengan cek overflow 64-bit dan cek izin VMA. |
| **TM-02** | **JIT Spray & W^X Bypass** (aplikasi memicu kompilasi payload tersembunyi atau menimpa JIT cache) | Eksekusi shellcode x86_64 native di dalam proses translator | Dual-mapping terpisah (`rw` vs `rx`), seccomp-BPF memblokir `mmap`/`mprotect` dengan kombinasi `PROT_WRITE\|PROT_EXEC`, validasi target cabang tidak langsung (*indirect branch table*), serta blinding konstanta immediate pada JIT emitter. |
| **TM-03** | **TOCTOU / Double-Fetch pada Argumen Syscall** (thread guest B mengubah struct/path di memori guest saat thread A sedang memvalidasi syscall) | Bypass validasi path VFS, buffer overflow, atau flag ilegal lolos ke host | Seluruh parameter struct/string guest disalin **sekali saja** (*single-copy snapshot*) ke buffer lokal stack/heap host yang tidak dapat diakses guest sebelum divalidasi dan dieksekusi. |
| **TM-04** | **ABI Struct Layout Mismatch & Buffer Overflow** (`stat`, `sigaction`, `ucontext_t`, urutan argumen `clone`) | Stack/heap overflow 16+ byte di guest atau host, korupsi pointer | Tidak pernah meneruskan pointer struct guest mentah ke syscall host; menggunakan struct `static_assert`-verified (`sizeof(Arm64Stat) == 128`, `sizeof(Arm64SigInfo) == 128`) dengan konversi field-by-field eksplisit. |
| **TM-05** | **Bypass Proteksi Memori via `/proc/self/mem` & Kebocoran Alamat via `/proc/self/maps`** | Penimpaan halaman kode read-only translator atau pemetaan layout ASLR host | Virtualisasi penuh `/proc/self/maps` dan `/proc/self/mem` di Syscall Bridge; akses `/proc` nyata pada host diblokir di mount namespace sandbox. |
| **TM-06** | **Signal Handler Deadlock / Heap Corruption / Frame Spoofing** | Deadlock di dalam signal handler atau manipulasi `rt_sigreturn` untuk melompat ke alamat host | Lookup `JitPcMap` 100% lock-free & allocation-free; `rt_sigreturn` hanya memulihkan `Arm64CpuState` (PC divalidasi harus berada di rentang executable VMA guest & aligned 4-byte, tidak pernah mengubah RIP host secara langsung). |
| **TM-07** | **Sandbox Escape Pasca-Kompromi Translator** (melalui bug 0-day pada DBT/JIT) | Akses file host, ptrace proses host, atau eksekusi biner host | User/Mount/PID/IPC/UTS namespaces + `pivot_root` + drop all capabilities + `PR_SET_NO_NEW_PRIVS` + `seccomp-bpf` allowlist (memblokir `execve`, `ptrace`, `io_uring`, `bpf`, `arch != x86_64`). |
| **TM-08** | **Race Condition pada Mutasi VMA (`mmap`/`munmap`/`mprotect`) Multi-Thread** | Use-after-free VMA atau eksekusi kode JIT usang (*stale I-cache*) | `std::shared_mutex` pada `GuestVmaTable` (shared lock untuk baca, exclusive lock untuk mutasi) + epoch/generation counter untuk invalidasi JIT cache secara sinkron saat halaman executable di-unmap/diubah. |

---

## 6. Rencana Integrasi Bertahap ke Fork Tinydroid

Modul C/C++ di [`sandbox/`](../sandbox/) menyediakan antarmuka C ABI (`extern "C"`) agar mudah dihubungkan dengan Rust (`host/src/unix/` dan `core/src/a64/`):

1. **Tahap 1 — Sandbox Process Wrapper (`host/src/unix/mod.rs`)**:
   - Panggil `td_sandbox_enter()` tepat setelah `fork()` per aplikasi sebelum memuat image Android dan menginisialisasi JIT (`translate()`).
2. **Tahap 2 — Guest Memory Arena & Virtual ProcFS (`host/src/unix/fs.rs`, `core/src/a64/proc.rs`)**:
   - Alokasikan seluruh mapping native guest di dalam `MemoryArena`, ganti pembacaan `/proc/self/maps` dan `/proc/self/mem` di `core/src/a64/proc.rs` agar membaca dari `GuestVmaTable`.
3. **Tahap 3 — Syscall & Signal Unification (`core/src/a64/proc.rs`, `core/src/a64/signal.rs`, `core/src/a64/trap.rs`)**:
   - Gunakan konversi ABI terverifikasi (`Arm64Stat`, `clone`, `futex`) serta `SignalBridge` untuk marshaling `rt_sigframe` ARM64 dan rekonstruksi register dari `ucontext_t` host secara async-signal-safe.
