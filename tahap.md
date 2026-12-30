# Tahap Perbaikan Kompatibilitas & Diagnostik Tinydroid

Dokumen ini mencatat hasil audit, desain arsitektur, dan tahapan implementasi untuk meningkatkan kompatibilitas lingkungan ARM64 Android 11 pada **Tinydroid** (khususnya saat menjalankan aplikasi dengan pengecekan lingkungan ketat seperti `libanogs.so`) tanpa memodifikasi binary aplikasi/game atau memblokir/mengabaikan syscall `SIGKILL`.

---

## Ringkasan Masalah

Saat aplikasi dijalankan di Tinydroid, thread internal aplikasi (`tid 84`) memanggil direct syscall `kill(pid, SIGKILL)` (`x0=pid, x1=9`) dari `libanogs.so` setelah mendeteksi identitas lingkungan Tinydroid (misalnya `device_model` dan `device_name` terbaca `"Tinydroid"`, `/system/build.prop` berasal dari image emulator AOSP `emulator_arm64`/`test-keys`, `/proc/version` dan `uname` mengandung `5.4.0-tinydroid`, serta beberapa inkonsistensi `/proc`).

---

## Tahap 0 — Audit Codebase

### File Relevan
- **System Properties & `build.prop`**:
  - `core/src/machine.rs` — hardcode `"Tinydroid"` / `"tinydroid"` / `"TINYDROID"` pada `ro.product.*`, `ro.build.*`, `ro.hardware`, `ro.board.platform`, `gsm.*.operator.alpha`, serta `qemu.sf.lcd_density`.
  - `core/src/a64/hle.rs` — implementasi HLE `__system_property_get`, `__system_property_find`, `__system_property_read`, `__system_property_read_callback`.
  - `core/src/fw/os.rs` — `SystemProperties.native_get*`, `set_prop`, `cores(vm)`.
  - `host/src/main.rs` — parsing CLI/env dan pengisian `Config`.
  - `target/quick/image/system/build.prop` — file image AOSP emulator (`emulator_arm64`, `sdk_slim_arm64`, `userdebug`, `test-keys`) yang sebelumnya terbaca mentah oleh guest saat membuka `/system/build.prop`.
- **Identitas Kernel, GL/EGL, & Java Framework**:
  - `core/src/a64/proc.rs` (`/proc/version`, syscall `uname` nr `160`), `core/src/natives/io.rs` (`Os.uname`), `core/src/adb/cmds.rs` (`uname`, `hostname`).
  - `core/src/a64/gl.rs` (`eglQueryString`), `core/src/gl/api.rs` (`glGetString` software), `core/src/gl/host.rs` (`glGetString` hardware).
  - `java/tinydroid/Settings.java` (`global/device_name`, `secure/bluetooth_name`), `Egl.java`, `Misc.java`, `Small.java`.
- **Virtualisasi `/proc` & CPU ARM64**:
  - `core/src/a64/proc.rs` (`made`, `folder`, `own`, `proc_link`, `stat_path`, `proc_file`, `guest_vma_range_ok`, `guest_mem_access`).
  - `core/src/a64/cpu.rs` (`MRS` — `MIDR_EL1`, `CTR_EL0`, `DCZID_EL0`, `CNTFRQ_EL0`).
  - `host/src/unix/fs.rs` & `host/src/win/fs.rs` (`readlink` dan mapping path).
- **Syscall Dispatcher ARM64 & Sinyal**:
  - `core/src/a64/proc.rs` (`Ctx`, `Stop::Svc`, `kernel`, `syscall`: `openat`/`56`, `faccessat`/`48`, `faccessat2`/`439`, `readlinkat`/`78`, `newfstatat`/`79`, `statx`/`291`, `kill`/`129`, `tkill`/`130`, `tgkill`/`131`, `rt_tgsigqueueinfo`/`240`).

---

## Tahap 1 — Modul Profil Perangkat & Kustomisasi Properties (`build.prop`)

**Tujuan**: Menghilangkan seluruh string `"Tinydroid"` / `"qemu."` dari identitas perangkat dan menyediakan mekanisme konfigurasi yang konsisten untuk perangkat fisik ARM64 Android 11.

1. **Membuat `core/src/profile.rs`** (diekspor lewat `core/src/lib.rs`):
   - Struct `DeviceProfile` dengan 2 preset ARM64 Android 11 realistis:
     - `mi11` (default): **Xiaomi Mi 11 (`M2011K2G` / `venus`, Snapdragon 888 `lahaina`, Adreno 660, Android 11 `RKQ1.201112.002`)**.
     - `pixel5`: **Google Pixel 5 (`Pixel 5` / `redfin`, Snapdragon 765G `lito`, Adreno 620, Android 11 `RQ3A.211001.001`)**.
   - Memuat konfigurasi dari:
     - Env var `TINYDROID_DEVICE_PROFILE=mi11|pixel5`
     - File config `key=value` lewat `--device-config <file>`, env var `TINYDROID_DEVICE_CONFIG=<file>`, atau otomatis dari `<data>/data/system/device.prop` bila ada.
   - Menyimpan profil aktif global (`profile::active()`) agar semua subsistem (`machine`, `a64/proc`, `a64/cpu`, `a64/gl`, `gl/api`, `gl/host`, `natives/io`, `adb/cmds`) membaca sumber kebenaran tunggal.
2. **Integrasi ke `core/src/machine.rs` & `host/src/main.rs`**:
   - Menyetel semua properti Android 11 secara konsisten (`ro.product.*`, `ro.product.system.*`, `ro.product.vendor.*`, `ro.build.*`, `ro.system.build.*`, `ro.vendor.build.*`, `ro.hardware`, `ro.board.platform`, `ro.bootloader`, `ro.serialno`, `ro.zygote=zygote64`, `ro.boot.hardware`, `ro.boot.verifiedbootstate=green`, `ro.boot.flash.locked=1`, `gsm.*.operator.alpha`, dll.) tanpa `Tinydroid` dan tanpa `qemu.sf.lcd_density`.
   - Mensintesis `/system/build.prop` dan `/vendor/build.prop` langsung ke `vm.ext.files.synth` dari `vm.props` sehingga `openat("/system/build.prop")` selalu sinkron dengan `SystemProperties` (tidak lagi membocorkan `emulator_arm64` / `test-keys` dari image disk).
   - Menyelaraskan default `global/device_name` dan `secure/bluetooth_name` ke `ro.product.model` di `<data>/data/system/settings` (sebagai fallback langsung jika `tinydroid.dex` belum di-rebuild) sekaligus memperbarui source Java (`java/tinydroid/Settings.java`, `Egl.java`, `Misc.java`, `Small.java`).

---

## Tahap 2 — Penyelarasan Identitas Kernel & GL/EGL

**Tujuan**: Memastikan tidak ada string `"Tinydroid"` maupun nama GPU desktop host yang bocor lewat `uname`, `/proc/version`, `eglQueryString`, atau `glGetString`.

1. **Kernel & Hostname**:
   - `core/src/a64/proc.rs`: `/proc/version` dan syscall `uname` (`160`) menggunakan `profile.kernel_release` dan `profile.kernel_version`.
   - `core/src/natives/io.rs`: `Os.uname()` memakai `DeviceProfile`.
   - `core/src/adb/cmds.rs`: `uname` dan `hostname` memakai `DeviceProfile` (`localhost`).
2. **OpenGL ES & EGL**:
   - `core/src/a64/gl.rs`: `eglQueryString(EGL_VENDOR/EGL_VERSION)` menggunakan `Android` / `1.4 Android META-EGL`.
   - `core/src/gl/api.rs`: `glGetString(GL_VENDOR/GL_RENDERER/GL_VERSION)` software path memakai `profile.gl_vendor` dan `profile.gl_renderer`.
   - `core/src/gl/host.rs`: `glGetString(GL_VENDOR/GL_RENDERER/GL_VERSION)` hardware path memakai `profile.gl_vendor` dan `profile.gl_renderer` (tetap mempertahankan deteksi GPU host asli secara internal untuk workaround driver seperti `amd_sw_astc` dan `bin_sig`; dapat dinonaktifkan dengan `TINYDROID_GL_PASSTHROUGH_STRINGS=1`).

---

## Tahap 3 — Audit & Perbaikan Virtualisasi `/proc` dan CPU ARM64

**Tujuan**: Menjamin output `/proc/*` konsisten sebagai perangkat ARM64 fisik tanpa kebocoran host x86_64/Windows.

1. **`/proc/cpuinfo` & `MIDR_EL1`**:
   - `/proc/cpuinfo` di `core/src/a64/proc.rs` menampilkan blok per core yang konsisten (`processor`, `BogoMIPS`, `Features` sinkron dengan `GUEST_HWCAP`, `CPU implementer`, `CPU architecture: 8`, `CPU variant`, `CPU part`, `CPU revision`) serta baris `Hardware\t: <cpu_hardware>` di bagian akhir.
   - `MIDR_EL1` pada `core/src/a64/cpu.rs` dihitung langsung dari `DeviceProfile` agar identik dengan field `CPU implementer/variant/part/revision` di `/proc/cpuinfo`.
   - `/proc/stat` menghasilkan baris `cpu0..cpu{N-1}` sesuai jumlah core `cores(vm)`.
2. **`/proc/self/status`, `/proc/self/comm`, & `/proc/self/task/<tid>/*`**:
   - Memperbaiki `own()` dan `proc_file()` di `core/src/a64/proc.rs` agar akses `/proc/self/task/<tid>/status` dan `/proc/self/task/<tid>/comm` mengembalikan `Pid: <tid>` dan `Name: <thread_name>` milik thread tersebut (bukan menimpa dengan PID/nama proses utama).
   - Menggunakan nama proses aplikasi (15 karakter terakhir nama package) alih-alih `"main"`, `vm.uid()` untuk `Uid`/`Gid`, serta menambahkan field Linux standar (`Seccomp: 0`, `NoNewPrivs: 0`, `CapInh/Prm/Eff/Bnd/Amb`, `SigBlk/Ign/Cgt`).
   - `/proc/self/cgroup` memakai `vm.uid()` dan PID aktual `me`.
3. **Sanitasi Path Host**:
   - Memastikan `/proc/self/maps` dan `readlinkat` tidak pernah membocorkan path Windows (`C:\`, `\\?\`) atau path absolut host.

---

## Tahap 4 — Diagnostic Syscall Logger (Toggleable, Ring Buffer per Thread)

**Tujuan**: Menangkap 30–50 syscall & akses properti terakhir sebelum `kill(pid, SIGKILL)` tanpa membuat aplikasi lag saat berjalan normal, dan tanpa memblokir `SIGKILL`.

1. **Kontrol via Environment Variable (`TINYDROID_TRACE_SYSCALL`)**:
   - Unset / `0`: nonaktif (zero overhead, cek `OnceLock<u8>`).
   - `1`: **Ring buffer per thread** (kapasitas 64 entri di dalam `Ctx`), zero log spam saat runtime, otomatis di-dump (hingga 50 entri terakhir) ketika thread memicu sinyal fatal (`SIGKILL` / `9`, `SIGABRT` / `6`, `SIGTERM` / `15`).
   - `2` / `live`: ring buffer + live log per syscall.
2. **Syscall & Event yang Dicatat**:
   - File & metadata: `openat` (`56`), `faccessat` (`48`), `faccessat2` (`439`), `readlinkat` (`78`), `newfstatat` (`79`), `statx` (`291`) — lengkap dengan path, flags/mode, return value (fd/errno), dan lokasi pemanggil (`lib+offset`).
   - Sinyal: `kill` (`129`), `tkill` (`130`), `tgkill` (`131`), `rt_tgsigqueueinfo` (`240`) — lengkap dengan `tid`, nama thread, target `pid`/`tid`, nomor sinyal, dan lokasi pemanggil.
   - Akses properti native (HLE): `__system_property_get` & `__system_property_find` di `core/src/a64/hle.rs` — mencatat key dan nilai yang dibaca ke ring buffer thread yang sama.
3. **Kepatuhan Batasan**:
   - `SIGKILL` tetap diteruskan dan mengakhiri proses secara normal (`Trap::Exit(128 + 9)`).

---

## Tahap 5 — Pengujian & Verifikasi

- Menambahkan unit test untuk:
  1. `DeviceProfile` preset, parsing file config override, bebas string `"tinydroid"`/`"qemu."`, sintesis `/system/build.prop`.
  2. Konsistensi `/proc/cpuinfo` vs `MIDR_EL1` dan `/proc/self/task/<tid>/status`.
  3. Ring buffer `TINYDROID_TRACE_SYSCALL` (wrap-around 64 entri & dump 50 entri terakhir saat `SIGKILL`).
- Menjalankan `cargo test --profile quick -p tinydroid-core -p tinydroid` dan memastikan build bersih tanpa error.

---

## Status Progres
- [x] Tahap 0: Audit Codebase selesai
- [x] Tahap 1: Modul Profil Perangkat & Kustomisasi Properties (`build.prop`) selesai
- [x] Tahap 2: Penyelarasan Identitas Kernel & GL/EGL selesai
- [x] Tahap 3: Perbaikan Virtualisasi `/proc` dan CPU ARM64 selesai
- [x] Tahap 4: Diagnostic Syscall Logger (Toggleable, Ring Buffer per Thread) selesai
- [x] Tahap 5: Pengujian & Verifikasi selesai

---

## Panduan Penggunaan Cepat

### 1. Memilih atau Mengkustomisasi Profil Perangkat
- Default: `mi11` (**Xiaomi Mi 11 / `M2011K2G` / Snapdragon 888 / Adreno 660 / Android 11**).
- Ganti preset lewat environment variable atau CLI:
  - `TINYDROID_DEVICE_PROFILE=pixel5` atau `--device-profile pixel5`
- Override key=value bebas (format `build.prop`):
  - Letakkan file `storage/data/system/device.prop`, atau set `TINYDROID_DEVICE_CONFIG=path/ke/device.prop`, atau `--device-config path/ke/device.prop`.
  - Contoh isi `device.prop`:
    ```properties
    profile=mi11
    ro.product.model=M2011K2G
    ro.product.brand=Xiaomi
    ro.build.fingerprint=Xiaomi/venus_global/venus:11/RKQ1.201112.002/V12.5.7.0.RKBMIXM:user/release-keys
    cpu.hardware=Qualcomm Technologies, Inc LAHAINA
    gl.vendor=Qualcomm
    gl.renderer=Adreno (TM) 660
    ```
- Jika ingin mengembalikan string `GL_VENDOR`/`GL_RENDERER` asli GPU host saat debugging driver:
  - Set `TINYDROID_GL_PASSTHROUGH_STRINGS=1`.

### 2. Mengaktifkan Diagnostic Syscall Logger
- **Mode Ring Buffer (direkomendasikan — tanpa lag)**:
  ```powershell
  $env:TINYDROID_TRACE_SYSCALL = "1"
  .\target\quick\tinydroid.exe ...
  ```
  Menyimpan 256 event terakhir per thread (`openat`, `faccessat`, `faccessat2`, `readlinkat`, `newfstatat`, `statx`, `getdents64`, `uname`, `ptrace`, `kill`, `tkill`, `tgkill`, `rt_tgsigqueueinfo`, serta `__system_property_get`/`__system_property_find`) dan otomatis men-dump 100 event terakhir (+ snapshot `/proc/self/status`, `/proc/self/fd`, `/proc/self/maps`) tepat sebelum `SIGKILL` / `SIGABRT` / `SIGTERM` dieksekusi (tanpa memblokir sinyal).
- **Mode Live + Ring Buffer (semua thread)**:
  ```powershell
  $env:TINYDROID_TRACE_SYSCALL = "2"
  ```
- **Mode Live Terfilter Anti-Cheat / Direct-Syscall (`anogs`)**:
  ```powershell
  $env:TINYDROID_TRACE_SYSCALL = "anogs"
  ```
  Mencatat secara live khusus thread yang melakukan direct syscall / panggilan dari `libanogs.so` & `libanort.so` (termasuk `connect`, `mprotect`, `prctl`, `prop_get`) sambil menyaring noise asset `.pck`/`.block`/`.bytes`.

---

## Tahap 6 — Uji Langsung Honkai: Star Rail & Perbaikan Akar Masalah `libanogs.so`

Melalui pengujian langsung `target/quick/tinydroid.exe` menggunakan mode `TINYDROID_TRACE_SYSCALL=anogs`, teridentifikasi beberapa ketidaksesuaian lingkungan kritis yang langsung diperiksa oleh thread pemindai `libanogs.so` (`tid=6`):

1. **Integritas segmen `.text` `libc.so` (Temuan Utama)**:
   - Trace membuktikan `tid=6` membuka `/proc/self/maps` lalu membuka `/system/lib64/libc.so` dari disk untuk membandingkan isi `.text` `libc.so` di memori dengan file asli di disk.
   - Sebelumnya, `hle::mapped()` menimpa langsung 51 fungsi `libc.so` di memori guest dengan `hlt #k; ret`, sehingga terlihat seperti 51 inline-hook.
   - **Perbaikan**: Mengimplementasikan **shadow instruction overlay** lock-free di [hle.rs](file:///F:/Project/tinydroid/core/src/a64/hle.rs), [cpu.rs](file:///F:/Project/tinydroid/core/src/a64/cpu.rs), dan [mod.rs](file:///F:/Project/tinydroid/core/src/a64/jit/mod.rs). Memori `.text` `libc.so` tetap 100% identik bit-per-bit dengan file disk, sementara fetch instruksi (interpreter + JIT) tetap mengeksekusi HLE stub secara transparan. Halaman stub juga ditandai `r-xp` di `/proc/self/maps`.
2. **Pemetaan VMA Anonim & `PR_SET_VMA` di `/proc/self/maps`**:
   - Sebelumnya `/proc/self/maps` hanya memuat file-backed mappings + `[stack]`, sehingga pemetaan anonim (termasuk halaman kode/heap dinamis `libanogs.so` sendiri) hilang sama sekali dan `guest_vma_range_ok` menolak akses `/proc/self/mem` / `process_vm_readv` ke area anonim.
   - **Perbaikan**: Mencatat semua `mmap` anonim di `vm.proc().maps` ([proc.rs](file:///F:/Project/tinydroid/core/src/a64/proc.rs)) serta mendukung `prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME)` (`0x53564d41`) agar label `[anon:...]` muncul akurat di `/proc/self/maps`.
3. **Link `/proc/self/fd/0..2`, `/proc/self/cwd`, dan Inode Socket**:
   - Sebelumnya `readlinkat("/proc/self/fd/0..2")` mengembalikan `anon_inode:[eventpoll]`, `readlinkat("/proc/self/cwd")` mengembalikan `-EINVAL` (`-22`), dan semua socket berbagi inode `socket:[9]`.
   - **Perbaikan**: Memperbaiki `proc_link` ([proc.rs](file:///F:/Project/tinydroid/core/src/a64/proc.rs)) agar `FKind::Null`/`Log` -> `/dev/null`, `Zero` -> `/dev/zero`, `Random` -> `/dev/urandom`, `Event` -> `anon_inode:[eventfd]`, `Timer` -> `anon_inode:[timerfd]`, `Ear` -> `anon_inode:inotify`, menambahkan `/proc/self/cwd`, serta memberi inode unik untuk setiap socket di [vfs.rs](file:///F:/Project/tinydroid/core/src/vfs.rs).
4. **Kebocoran `"tinydroid/.Ime"` di `Settings.Secure`**:
   - Memperbarui `sync_device_settings()` di [machine.rs](file:///F:/Project/tinydroid/core/src/machine.rs) agar `secure/default_input_method` dan `secure/enabled_input_methods` menggunakan identifier IME standar Android (`com.google.android.inputmethod.latin/...`) saat masih berisi `"tinydroid"`.
5. **Verifikasi**:
   - Build `target/quick/tinydroid.exe` sukses dan seluruh unit test (`30 passed, 0 failed`).
   - Uji langsung Honkai: Star Rail (55s & 95s dengan `TINYDROID_TRACE_SYSCALL=anogs`) berjalan lancar tanpa fault, melewati pemindaian awal `tid=6` dengan `readlinkat("/proc/self/cwd") = 1`, `/proc/self/fd/0..2 -> /dev/null`, inode socket unik, dan `.text` `libc.so` identik dengan disk.

---

## Tahap 7 — Analisis Trace In-Game (`tinydroid-old.log`) & Perbaikan Konsistensi `/proc` + `stat`

Dari log in-game (`ConfirmEnterGame` -> `LoadMap` -> `kill(4321, 9)` di `tid=114`, `libanogs.so+0x2e2c18` setelah respons `<cp-ret>response:0`), teridentifikasi 6 ketidaksesuaian baru yang langsung terjadi pada pemindaian in-game `tid=6`:

1. **`newfstatat("/proc/self/fd/380") = -2` (`-ENOENT`) gagal 3 kali berturut-turut** saat `libanogs.so` memverifikasi FD hasil `openat("/proc/self/maps")` melalui dirfd `/proc/self/fd`.
   - **Perbaikan**: Di `stat_path()` ([proc.rs](file:///F:/Project/tinydroid/core/src/a64/proc.rs)) menangani `numbered(&p)` sebelum `behind(&p)` serta menyamakan `st_ino` & `size=0` antara `stat("/proc/...")`, `fstat(fd)`, dan `newfstatat("/proc/self/fd/N")` di [vfs.rs](file:///F:/Project/tinydroid/core/src/vfs.rs).
2. **Inode & `st_dev` `/proc/self/maps` tidak cocok dengan `stat(path)`**:
   - Sebelumnya `/proc/self/maps` menghasilkan inode palsu (`hash(path) % 99999`) dan `dev = fd:00`, sementara `newfstatat("/system/lib64/libc.so")` & `newfstatat(".../libanogs.so")` mengembalikan inode asli host dengan `st_dev = 1`.
   - **Perbaikan**: `/proc/self/maps` kini memakai `st_ino` asli dari `stat_path(vm, &n, true)` (dengan cache per-panggilan), dan `stat_out`/`statx_out` melaporkan `st_dev = 0xfd00` (`major=0xfd, minor=0`) agar cocok 100% dengan `fd:00`.
3. **Segmen kode `/system/bin/linker64` di `/proc/self/maps` berizin `rw-p` (bukan `r-xp`)**:
   - **Perbaikan**: `load_elf()` di [proc.rs](file:///F:/Project/tinydroid/core/src/a64/proc.rs) kini menerapkan izin segmen ELF `p_flags` (`PF_R`/`PF_W`/`PF_X`) lewat `protect_maps()`.
4. **Fragmentasi `/proc/self/maps` hingga 13.631 baris**:
   - **Perbaikan**: Menggabungkan (coalesce) VMA anonim bersebelahan dengan `(name, prot)` yang sama seperti kernel Linux.
5. **Kebocoran string internal `tcp 0.0.0.0 1221` di `/proc/self/fd/6`**:
   - **Perbaikan**: `proc_link()` mengabaikan string `behind()` yang tidak diawali `/` sehingga FD socket loopback tetap melaporkan `socket:[ino]`.
6. **`FDSize: 256` di `/proc/self/status` saat FD ke-380 terbuka**:
   - **Perbaikan**: `FDSize` kini dihitung dinamis (`fds.len().next_power_of_two().max(256)`).
7. **Verifikasi Akhir In-Game**:
   - Honkai: Star Rail berhasil melewati seluruh alur `app -> loading -> login -> start -> ingame` (`ConfirmEnterGame` + `LoadMap`) dan berjalan normal di dalam game tanpa terpicu `kill(pid, 9)` dari `libanogs.so`.




