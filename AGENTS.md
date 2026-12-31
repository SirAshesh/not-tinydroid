# AGENTS.md — Aturan Pengembangan, Proteksi VM `libanogs.so`, & Git Sync

Dokumen ini adalah panduan wajib bagi semua AI agent dan kontributor yang bekerja di repository ini.

> **Catatan penamaan:** Anti-cheat yang dimaksud dalam catatan repo adalah **`libanogs.so`** (serta companion **`libanort.so`**; sering disebut juga sebagai *agnos*/*libagnos* dalam diskusi). Seluruh aturan di bawah berlaku untuk `libanogs.so`, `libanort.so`, maupun anti-cheat lain yang memeriksa integritas runtime ARM64.

---

## 1. Prinsip Utama — Jangan Ubah Susunan VM / Lapisan Translasi & Sandbox

Perubahan di repo ini (terutama dari commit `f5c68de` dan `25027eb`, terdokumentasi di [tahap.md](tahap.md) dan [docs/isolation-blueprint.md](docs/isolation-blueprint.md)) menjaga susunan VM ARM64 agar kompatibel dengan `libanogs.so` dan anti-cheat lainnya.

**DILARANG** menghapus, menonaktifkan, menyederhanakan, atau mengembalikan (*revert*) komponen berikut tanpa permintaan eksplisit dan persetujuan user:

### 1.1 Integritas `libc.so` & Shadow Instruction Overlay (Kritis untuk `libanogs.so`)
- `libanogs.so` membandingkan segmen `.text` `libc.so` di memori dengan file `/system/lib64/libc.so` di disk.
- **Wajib dipertahankan:** shadow instruction overlay lock-free di:
  - `core/src/a64/hle.rs` (`shadow()`, `shadow_slow()`, `install_shadow()`)
  - `core/src/a64/cpu.rs` (fetch instruksi interpreter lewat overlay)
  - `core/src/a64/jit/mod.rs` (fetch instruksi JIT lewat `super::hle::shadow(pc)`)
- **Dilarang:** menimpa memori `.text` `libc.so` guest secara langsung (*in-place patching* `hlt #k; ret`).

### 1.2 Virtualisasi `/proc`, VMA, Inode & Metadata File
Wajib dipertahankan utuh di `core/src/a64/proc.rs`, `core/src/vfs.rs`, dan `host/src/unix/fs.rs`:
- Pelacakan dan penggabungan (*coalescing*) **VMA anonim** di `vm.proc().maps` serta dukungan `prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME)` (`0x53564d41`).
- Validasi akses `/proc/self/mem` & `process_vm_readv` terhadap rentang VMA (termasuk area anonim).
- Kecocokan `st_ino` asli dan `st_dev = 0xfd00` (`fd:00`) antara `/proc/self/maps`, `stat_path()`, `stat_out`, dan `statx_out`.
- Penanganan `numbered(&p)` sebelum `behind(&p)` di `stat_path()` agar `newfstatat("/proc/self/fd/N")` tidak gagal `-ENOENT`.
- Penerapan izin segmen ELF `p_flags` (`PF_R`/`PF_W`/`PF_X`) lewat `protect_maps()` di `load_elf()` (agar kode `/system/bin/linker64` berizin `r-xp`, bukan `rw-p`).
- Akurasi `proc_link()`: `/proc/self/fd/0..2` -> `/dev/null` (dan mapping `Zero`, `Random`, `Event`, `Timer`, `Ear`), `/proc/self/cwd`, `/proc/self/root`, dan tidak membocorkan string internal (mis. `tcp 0.0.0.0 ...`) sehingga FD socket tetap `socket:[ino]` dengan inode unik per socket.
- Perhitungan dinamis `FDSize` (`fds.len().next_power_of_two().max(256)`).
- Akurasi `/proc/self/status`, `/proc/self/comm`, `/proc/self/task/<tid>/*`, `/proc/self/cgroup`, `/proc/stat`, dan `/proc/cpuinfo` (sinkron dengan `MIDR_EL1` dan `GUEST_HWCAP`).
- Sanitasi agar tidak ada path host Windows (`C:\`, `\\?\`) atau identitas x86_64 yang bocor ke guest.

### 1.3 Profil Perangkat (`DeviceProfile`) & Penyelarasan Identitas ARM64
Wajib dipertahankan di:
- `core/src/profile.rs` (`DeviceProfile`, preset `mi11` & `pixel5`, override `device.prop`)
- `core/src/machine.rs` (sintesis `/system/build.prop` & `/vendor/build.prop` ke `vm.ext.files.synth`, `sync_device_settings()` termasuk IME non-`tinydroid`)
- `core/src/a64/cpu.rs` (`MIDR_EL1` sinkron dengan `DeviceProfile` dan `/proc/cpuinfo`)
- `core/src/a64/gl.rs`, `core/src/gl/api.rs`, `core/src/gl/host.rs` (`eglQueryString` & `glGetString` mengikuti `DeviceProfile`, kecuali `TINYDROID_GL_PASSTHROUGH_STRINGS=1`)
- `core/src/natives/io.rs` (`Os.uname`), `core/src/adb/cmds.rs` (`uname`, `hostname`)
- `host/src/main.rs` (opsi `--device-profile`, `--device-config`, env var)
- `java/tinydroid/Settings.java`, `java/tinydroid/Egl.java`, `java/tinydroid/Misc.java`, `java/tinydroid/Small.java`
- **Dilarang:** mengembalikan hardcode `"Tinydroid"` / `"tinydroid"` / `"TINYDROID"` / `"qemu."` / `emulator_arm64` / `test-keys` ke properti, `/proc/version`, `uname`, `Settings`, atau GL/EGL yang terbaca oleh guest.

### 1.4 Diagnostic Syscall Logger (`TINYDROID_TRACE_SYSCALL`)
Wajib dipertahankan di `core/src/a64/trace.rs` dan integrasinya di `core/src/a64/proc.rs`, `core/src/a64/hle.rs`:
- Mode `0` (off), `1` (ring buffer), `2` (live), `3` / `anogs` / `probe` (live terfilter untuk thread `libanogs.so` / `libanort.so` / direct syscall).
- Dump ring buffer sebelum sinyal fatal tanpa memblokir atau menekan `SIGKILL`.

### 1.5 Modul Sandbox & Lapisan Isolasi
Wajib dipertahankan utuh (baik kode Rust maupun C++20):
- `host/src/sandbox.rs`
- `host/build.rs` (bagian `build_sandbox_ffi()`) dan feature `sandbox-ffi` di `host/Cargo.toml`
- `host/src/main.rs` (hook pemanggilan sandbox — selalu dijalankan **setelah** `one::claim()`, bukan sebelumnya, agar namespace sandbox tidak bentrok dengan pemeriksaan `real::not()` upstream)
- Seluruh direktori `sandbox/` (`CMakeLists.txt`, `Makefile`, `include/td_isolation/*.hpp`, `include/td_isolation/c_api.h`, `src/*.cpp`, `tests/test_isolation.cpp`)
- `docs/isolation-blueprint.md`

### 1.6 Lapisan Translasi ARM64-ke-x86_64
Perubahan pada jalur translasi harus mempertahankan kompatibilitas anti-cheat dan konsistensi ABI:
- `core/src/a64/child.rs`
- `core/src/a64/cpu.rs`
- `core/src/a64/hle.rs`
- `core/src/a64/jit/` (terutama `mod.rs`, `gen.rs`, `vec.rs`)
- `core/src/a64/proc.rs`
- `core/src/hands.rs`
- `core/src/lib.rs` (ekspor modul `profile`, `a64::trace`, dll.)

> **Aturan emas:** Jangan pernah memodifikasi binary aplikasi/game atau memblokir/menghapus syscall `kill`/`SIGKILL`. Perbaikan kompatibilitas anti-cheat harus selalu dilakukan di tingkat fidelitas lingkungan VM/runtime.

---

## 2. Daftar File Terlindungi (Protected Paths)

Saat melakukan review diff, merge, rebase, cherry-pick, atau git sync, beri perhatian ekstra jika commit masuk menyentuh salah satu path berikut:

- `sandbox/**`
- `host/src/sandbox.rs`
- `host/src/main.rs`
- `host/src/unix/fs.rs`
- `host/build.rs`
- `host/Cargo.toml`
- `core/src/profile.rs`
- `core/src/machine.rs`
- `core/src/vfs.rs`
- `core/src/lib.rs`
- `core/src/a64/proc.rs`
- `core/src/a64/hle.rs`
- `core/src/a64/trace.rs`
- `core/src/a64/cpu.rs`
- `core/src/a64/child.rs`
- `core/src/a64/gl.rs`
- `core/src/a64/jit/**`
- `core/src/gl/api.rs`
- `core/src/gl/host.rs`
- `core/src/natives/io.rs`
- `core/src/adb/cmds.rs`
- `core/src/hands.rs`
- `java/tinydroid/Settings.java`
- `java/tinydroid/Egl.java`
- `java/tinydroid/Misc.java`
- `java/tinydroid/Small.java`
- `docs/isolation-blueprint.md`
- `tahap.md`

---

## 3. Prosedur Wajib Saat `git sync` / `fetch` / `pull` / `merge` / `rebase` dan `push`

Setiap kali diminta melakukan sinkronisasi repository (`git pull`, `git fetch` + `merge`/`rebase`, sinkron dengan upstream) dan `git push`:

### Langkah 1 — Inspeksi Sebelum Menggabungkan
1. Pastikan working tree bersih atau ketahui semua perubahan lokal (`git status -sb`).
2. Fetch remote tanpa langsung menimpa: `git fetch --all --prune`.
3. Cek file mana saja yang berubah di commit masuk dan apakah menyentuh **Daftar File Terlindungi**:
   ```powershell
   git diff --stat HEAD..@{u}
   ```
   (Ganti `@{u}` dengan branch remote/upstream yang disinkronkan.)

### Langkah 2 — Resolve Konflik Secara Selektif (Bukan Timpa Massal)
- **DILARANG** memakai `git checkout --theirs`, `git merge -X theirs`, atau force-overwrite pada file terlindungi.
- **DILARANG** menghapus atau mengganti fungsi sandbox (`sandbox/`, `host/src/sandbox.rs`), lapisan translasi ARM64 (`core/src/a64/`), shadow overlay `libc.so`, virtualisasi `/proc`, `DeviceProfile`, maupun tracer `TINYDROID_TRACE_SYSCALL`.
- Jika terjadi konflik di file terlindungi:
  1. Baca konteks kedua sisi (`HEAD` vs incoming commit) secara lengkap.
  2. Pertahankan struktur dan invarian VM/sandbox/translation layer dari repo ini.
  3. Integrasikan hanya perubahan/perbaikan dari remote yang tidak merusak invarian di Bagian 1 (mis. optimasi JIT, perbaikan Vulkan/GL, bugfix Android framework).
  4. Jika sebuah commit remote bertentangan langsung dengan susunan VM `libanogs.so` atau menghapus sandbox/translation layer, **hentikan dan tanyakan user** sebelum melanjutkan.

### Langkah 3 — Audit Pasca-Merge Sebelum `git push`
Sebelum commit final atau `git push`, wajib cek:
1. Tidak ada file terlindungi yang terhapus atau dikosongkan (`git diff --diff-filter=D` dan inspeksi `git diff --stat`).
2. Fitur-fitur kritis masih utuh:
   - `hle::shadow` masih dipanggil di `core/src/a64/cpu.rs` dan `core/src/a64/jit/mod.rs`.
   - `core/src/profile.rs`, `core/src/a64/trace.rs`, `host/src/sandbox.rs`, dan `sandbox/` masih ada dan terhubung (`mod profile`, `mod trace`, `sandbox-ffi`).
   - Tidak ada kebocoran string `"Tinydroid"` / `"qemu."` baru di jalur identitas perangkat (`core/src/machine.rs`, `core/src/profile.rs`, `core/src/a64/proc.rs`, `core/src/gl/`).
   - Tidak ada penekanan/pemblokiran `SIGKILL` yang disisipkan.
3. Build dan unit test lulus:
   ```powershell
   cargo build --profile quick -p tinydroid
   cargo test --profile quick -p tinydroid-core -p tinydroid
   ```
   (Jika ada perubahan pada `sandbox/` atau `host/src/sandbox.rs` dan berada di Linux, verifikasi juga build `--features sandbox-ffi` dan test C++ di `sandbox/`.)

### Langkah 4 — Push
- Baru jalankan `git push` setelah seluruh audit dan build/test di Langkah 3 lolos.
- Jangan gunakan `--force` / `--force-with-lease` tanpa persetujuan eksplisit user.

---

## 4. Referensi Umum dari Upstream Tinydroid

- [CONTRIBUTING.md](CONTRIBUTING.md): konvensi kode, cara berkontribusi, dan aturan umum upstream.
- [docs/README.md](docs/README.md) & [docs/architecture.md](docs/architecture.md#where-things-are): navigasi dokumentasi dan letak file.
- `make help`: daftar perintah build dan test.
- [website/AGENTS.md](website/AGENTS.md): aturan tambahan untuk direktori `website/`.
- Satu komputer menjalankan satu instance Tinydroid; jangan men-disable atau mem-bypass mekanisme `one::claim()`.
- `tools/dev/setup.sh` meminta persetujuan lisensi Android SDK; menerima lisensi (termasuk `-y`) adalah keputusan user.
- Selalu laporkan apa yang sudah dijalankan dan apa yang belum dijalankan.
