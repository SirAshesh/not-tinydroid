# Tahap Optimasi Performa Tinydroid (FPS Tinggi, Stabil, & Bebas Lag Spike)

Dokumen ini berisi rencana bertahap (fase demi fase) untuk meningkatkan **average FPS**, menstabilkan **1% low / 0.1% low FPS**, dan menghilangkan **lag spike (frame time hitch)** saat menjalankan game berat ARM64 di Tinydroid (khususnya Windows dengan GPU diskrit).

> **Target Metrik Utama:**
> - **Average FPS:** naik konsisten mendekati cap game / refresh rate monitor (60/90/120 FPS).
> - **1% Low FPS:** >= 80% dari average FPS (tidak drop drastis saat pindah scene/efek berat).
> - **P99 Frame Time:** < 20 ms (target 60 FPS) atau < 12 ms (target 120 FPS).
> - **Lag Spike (> 33 ms / > 50 ms):** turun drastis mendekati 0 saat gameplay normal.

---

## Guardrails Wajib (`AGENTS.md`)

Setiap tahap di bawah ini **WAJIB** menjaga seluruh invarian di [AGENTS.md](AGENTS.md):
1. Jangan menimpa memori `.text` `libc.so` secara langsung; fetch instruksi JIT dan interpreter tetap melalui `hle::shadow(pc)` / `hle::fetch(pc)`.
2. Jangan merusak virtualisasi `/proc`, VMA anonim, `st_ino`/`st_dev`, `DeviceProfile`, `TINYDROID_TRACE_SYSCALL`, modul `sandbox/`, maupun `one::claim()`.
3. Jangan memblokir/menekan sinyal `SIGKILL` atau memodifikasi binary game.
4. Setiap fase wajib diukur **before vs after** memakai skenario game yang sama (mis. Honkai: Star Rail atau game 3D berat lainnya) dan lolos build/test (`cargo build --profile quick -p tinydroid` dan `cargo test --profile quick -p tinydroid -- --test-threads=1`).

---

## Fase 0: Instrumentasi Frame Time & Diagnosis Sumber Spike

Sebelum mengubah banyak kode, pastikan kita bisa melihat **penyebab pasti** setiap frame yang melebihi budget (> 16.6 ms atau > 33 ms).

### Langkah Kerja
1. **Pencatat Metrik Frame Time (Avg, P95, P99, 1% Low, Spike Count)**
   - File: `host/src/prof.rs`, `host/src/win/gl.rs`, `core/src/gl/host.rs`.
   - Catat durasi tiap frame di jalur `present()` / `SwapBuffers` dan laporkan ringkasan per 5-10 detik saat mode profiling/log aktif.
2. **Tagging Penyebab Spike Otomatis (> 25 ms)**
   - Ukur kontribusi waktu per frame untuk 6 sumber stutter utama:
     1. `fault()` + `super::quiet()` di `host/src/win/mem.rs` (SuspendThread/ResumeThread).
     2. `reclaim()` & `cold.rs` (page eviction / repacking).
     3. `Alone::new()` & `Jit::translate()` / `Jit::unlink()` di `core/src/a64/jit/mod.rs`.
     4. `astc::decode_into()` di `core/src/gl/host.rs` & `core/src/gl/astc.rs`.
     5. `glCompileShader` / `glLinkProgram` / `glProgramBinary` di `core/src/gl/host.rs`.
     6. Antrian `BIG` lock (`WAITED` / `TIMES`) di `core/src/hands.rs`.
3. **Kumpulkan Profiling Hotspot Instruksi JIT (`--features trace`)**
   - Ambil daftar top `left to the interpreter` (`self.slow`) dan `hot stops` (`STOP_SAMP`) dari sesi gameplay 3-5 menit (bukan hanya menu).

### Kriteria Selesai Fase 0
- Ada baseline angka objektif (Avg FPS, 1% Low, P99 ms, jumlah spike > 33 ms & > 50 ms) beserta breakdown sumber spike terbesar.

---

## Fase 1: Eliminasi Stop-the-World Pause & Memory Stutter (Windows)

Ini biasanya penyebab nomor 1 dari lag spike tiba-tiba (5-80 ms) saat bermain di Windows.

### 1.1 Kurangi Re-Fault Akibat `reclaim()` & `cold.rs` di Game Mode
- **Masalah:** `host/src/win/mem.rs` (`reclaim()`) dan `host/src/cold.rs` secara berkala membuang clean file pages dan memampatkan halaman memori. Saat game menyentuh lagi halaman `.text`/asset `libil2cpp.so` atau `libunity.so` yang dibuang, terjadi page fault baru yang memicu `ReadFile` + `super::quiet()` (membekukan semua thread).
- **Solusi:**
  - Naikkan ambang tekanan RAM di Game Mode sebelum `reclaim()` agresif berjalan (sesuaikan dengan RAM fisik host yang tersedia).
  - Prioritaskan menjaga halaman executable (`PROT_EXEC` / `.text` shared library besar) agar tidak sering dibuang saat game sedang aktif menggambar frame.
  - Pecah pekerjaan `reclaim()` ke budget mikro (mis. < 1-2 ms per panggilan) agar tidak memblokir thread terlalu lama.

### 1.2 Pangkas Pause `super::quiet()` di `host/src/win/mem.rs`
- **Masalah:** Setiap `Src::File` fault masih memanggil `super::quiet()` (menghentikan seluruh thread lain) untuk `VirtualAlloc` + `copy_nonoverlapping` + `VirtualProtect`.
- **Solusi:**
  - Untuk mapping file read-only murni (`!write` & `clean`, misalnya `.so` / asset bundle read-only) yang memenuhi alignment, evaluasi pemakaian file-mapping view Windows / double-mapped section (tulis via alias RW lalu map RO, atau lazy commit tanpa `SuspendThread` global).
  - Pre-fault / prefetch async halaman berikutnya secara bertahap untuk `.so` besar saat loading scene.

### 1.3 Hindari Hitch Verifikasi `Eye::see()` di Present Path
- **Masalah:** Di `host/src/win/gl.rs`, `Eye::see()` memanggil `DwmFlush()` + `GetPixel()` langsung di jalur `show()` pada frame ke-60 (dan setiap 120 frame jika belum terkonfirmasi), menyebabkan freeze sesaat.
- **Solusi:**
  - Pastikan pemeriksaan `Eye` selesai cepat sekali jalan, hindari pengulangan yang tidak perlu saat jendela terhalang, atau pindahkan sampling non-kritis agar tidak menambah stall DWM berulang di tengah gameplay.

### Kriteria Selesai Fase 1
- Jumlah pause `super::quiet()` selama gameplay stabil turun > 80%.
- Spike berkala tiap beberapa detik akibat memory re-fault hilang.

---

## Fase 2: Eliminasi Shader Stutter & ASTC Texture Lag Spike (GPU / OpenGL ES)

GPU diskrit desktop (AMD/NVIDIA) tidak mendukung kompresi tekstur mobile **ASTC** secara native dan sangat sensitif terhadap kompilasi shader di render thread.

### 2.1 Percepat Dekode Tekstur ASTC (`core/src/gl/astc.rs`, `core/src/gl/host.rs`)
- **Masalah:** Karena `card().astc == false`, setiap `glCompressedTexImage2D` ASTC didekode secara sinkron di CPU (render thread) menjadi RGBA8 mentah (ukuran 4x-8x lebih besar, memakan CPU 10-100 ms dan bandwidth PCIe saat karakter/efek/area baru muncul).
- **Solusi bertahap:**
  1. **Paralelisasi + SIMD (SSE4.1/AVX2) pada `astc::decode_into()`:** pecah blok/row dekode ke worker thread pool untuk tekstur besar (>= 256x256) sehingga waktu dekode turun 4x-8x.
  2. **Buffer Scratch Reusable (Zero-Allocation):** hindari `Vec::with_capacity(total)` baru dan drop tiap upload tekstur; pakai reusable thread-local staging buffer.
  3. **Transcode ASTC ke BC7 / BC3 / ETC2 (Opsional Lanjutan):** untuk GPU desktop, upload tekstur terkompresi BC7/BC3 (atau ETC2 jika native di driver) menghemat VRAM 4x dan upload PCIe 4x dibanding RGBA8 mentah.

### 2.2 Persistent Disk Shader / Program Binary Cache (`core/src/gl/host.rs`)
- **Masalah:** Tidak semua game memanggil `glGetProgramBinary` / `glProgramBinary` sendiri. Saat efek skill/map baru pertama kali muncul, `glCompileShader` + `glLinkProgram` memicu micro-stutter.
- **Solusi:**
  - Aktifkan `glMaxShaderCompilerThreadsKHR` secara otomatis saat inisialisasi context GPU (mis. setengah jumlah core host, default 4-6 thread), tidak menunggu game memanggilnya.
  - Tambahkan **disk cache transparan di level Tinydroid** (di bawah folder cache storage): kunci pakai hash sumber vertex+fragment shader + `d.bin_sig`. Saat `glLinkProgram` dipanggil dan cache cocok, muat langsung via `glProgramBinary` tanpa kompilasi ulang.
  - Pastikan invalidasi otomatis jika `d.bin_sig` (driver/GPU) berubah (mengikuti mekanisme `BIN_MAGIC`/`bin_sig` yang sudah ada).

### 2.3 State Shadowing & Pengurangan Overhead Panggilan GL (`core/src/gl/host.rs`)
- **Solusi:**
  - Cache state GL ringan di `Context`/`Gpu` untuk skip panggilan driver redundan (`glUseProgram`, `glBindFramebuffer`, `glActiveTexture`, `glBindTexture`, `glViewport`, `glScissor` jika nilainya sama dengan state aktif).
  - Pastikan jalur **direct window presentation** (`direct()`) tetap aktif stabil dan tidak jatuh ke fallback `glReadPixels`/PBO copy yang memaksa sinkronisasi CPU-GPU.

### Kriteria Selesai Fase 2
- Stutter saat efek skill baru / transisi kamera / load tekstur area baru berkurang signifikan (P99 frame time saat traversal jauh lebih rata).
- Upload tekstur ASTC besar turun dari puluhan ms menjadi < 3-5 ms.

---

## Fase 3: Tingkatkan Average FPS & Stabilitas via Optimasi ARM64 JIT

Setelah stutter memori dan GPU bersih, batas utama average FPS pada game berat adalah throughput eksekusi CPU ARM64->x86_64 di `core/src/a64/jit/`.

### 3.1 Perbesar Code Cache & Cegah Mid-Game Eviction Spike (`core/src/a64/jit/mod.rs`)
- **Masalah:** Saat buffer kode JIT penuh, `Jit::unlink()` memanggil `Alone::new()` (stop-the-world semua hand) dan membuang `PART = 384 KiB` kode lama. Kode yang masih panas lalu dikompilasi ulang (JIT thrashing -> FPS drop + lag spike berulang).
- **Solusi:**
  - Naikkan kapasitas ruang kode JIT (`Space.len`) di Game Mode (mis. 128-256 MiB di host 64-bit) agar seluruh working set game (`libil2cpp.so` + `libunity.so` + `libanogs.so`) muat tanpa eviction berkala.
  - Sesuaikan threshold `STEP`/`MOST`/`press` di Game Mode supaya tidak cepat menaikkan `enough()` saat working set game memang besar.

### 3.2 Return Address Prediction (Inline RAS) untuk `BL`/`BLR` -> `RET` (`core/src/a64/jit/gen.rs`)
- **Masalah:** Setiap `RET` saat ini melompat lewat `goal()` (lookup tabel `NEAR` + potensi fallback `LOOKUP` ke Rust). Pada kode C++/IL2CPP yang penuh panggilan fungsi kecil, `RET` adalah sumber besar `LOOKUP` miss dan branch misprediction x86_64.
- **Solusi:**
  - Terapkan **software Return Address Stack (RAS)** kecil (mis. ring 8-16 entri pasangan `(guest_ret_pc, host_ret_ip)` di struct `Cpu`) yang di-push saat `BL`/`BLR` dan dicek inline 1 perbandingan saat `RET` (seperti teknik Rosetta 2 / Berberis). Jika cocok, langsung `jmp host_ret_ip` tanpa sentuh tabel `NEAR` atau `LOOKUP`.

### 3.3 Turunkan Instruksi Hot `slow` / `INTP` ke Native x86_64 (`core/src/a64/jit/gen.rs`, `vec.rs`)
- **Masalah:** Instruksi yang jatuh ke `slow()` atau `INTP` menanggung biaya keluar dari JIT, sinkronisasi flags/register, penalti `c.left -= 30`, dan eksekusi interpreter.
- **Solusi:**
  - Berdasarkan hasil profiling Fase 0 (`self.slow` dan `STOP_SAMP`), implementasikan lowering native untuk instruksi paling panas:
    - Instruksi NEON/SIMD vektor yang sering dipakai Unity/IL2CPP/physics/skinning (mis. horizontal add/pairwise, permute/TBL, FP convert/round, FMA).
    - Instruksi atomic LSE (`LDADD`, `SWP`, `CAS`, `LDXR`/`STXR` fast path) memakai x86 `LOCK XADD` / `LOCK CMPXCHG`.
    - Instruksi kripto ARM64 (`AES`, `SHA1`/`SHA256`, `CRC32`, `PMULL`) jika CPU host mendukung AES-NI / SHA-NI / SSE4.2 / PCLMULQDQ (deteksi via CPUID).

### 3.4 Pengurangan Biaya Boundary & Register Allocation (`core/src/a64/jit/gen.rs`)
- **Solusi:**
  - Perbesar batas blok/instruksi per unit (`MOST = 384` -> uji 512-768 untuk hot loop) dan izinkan inlining fungsi leaf super-kecil (<= 8 instruksi) saat target `BL` konstan dan sudah dikenal.
  - Kurangi spill/reload register antar unit yang sering tersambung (*hot trace / superblock*), dan jaga lazy condition flags agar `jf` hanya ditulis bila benar-benar keluar unit atau dibaca lintas blok.

### 3.5 Persistent Hot-PC Profile Cache (Opsional untuk Boot + Gameplay Awal)
- Simpan daftar PC panas per library (keyed by build-id/file hash) agar saat game dibuka kembali, blok panas langsung dikompilasi begitu tersentuh pertama kali (`enough = 1` untuk PC terdaftar) tanpa periode lag warmup di 1-2 menit pertama gameplay.

### Kriteria Selesai Fase 3
- `LOOKUP searches`, `slow()` calls, dan `INTP` exits turun > 50%.
- `flushes` / `thrown out in parts` selama 15 menit gameplay = 0.
- Average FPS pada scene CPU-bound naik 15-40% dan 1% low meningkat tajam.

---

## Fase 4: Multi-Core Native Scaling & Pengurangan Contention `BIG` Lock

Game modern (Unity Job System, Wwise audio, physics, rendering worker) menjalankan banyak thread paralel secara bersamaan.

### 4.1 Keluarkan Syscall Ringan dari `BIG` Lock (`core/src/hands.rs`, `core/src/a64/proc.rs`)
- **Masalah:** Semua worker hand harus mengambil `BIG: Mutex<()>` setiap kali keluar dari kode native ke syscall, sehingga ketika Hand 0 sedang sibuk di Java/Binder/OpenGL, thread worker native ikut antre di `take()`.
- **Solusi:**
  - Evaluasi jalur lock-free atau lock terpisah (fine-grained) untuk syscall berfrekuensi sangat tinggi yang tidak menyentuh state Java/UI:
    - `clock_gettime` / `gettimeofday` (pakai monotonic clock host langsung tanpa `BIG` lock).
    - `getpid` / `gettid` / `sched_yield`.
    - `futex` (`FUTEX_WAIT` / `FUTEX_WAKE`) dengan tabel futex ber-lock ringan sendiri (terpisah dari `BIG`), karena Unity Job System & IL2CPP memakai futex ribuan kali per detik.

### 4.2 Tuning Penjadwalan Worker Hand (`core/src/hands.rs`)
- **Solusi:**
  - Pastikan jumlah worker hand adaptif terhadap core fisik host (hindari oversubscription di CPU 6C/12T agar tidak berebut core dengan driver OpenGL/AMD/NVIDIA dan DWM Windows).
  - Kurangi thrashing `crowd` on/off (`QUIET` window di Game Mode diperpanjang) agar worker hand tidak bolak-balik tidur dan bangun saat frame rate tinggi.
  - Uji penyesuaian `AWAKE` spin window dan prioritas thread render/main (`THREAD_PRIORITY_ABOVE_NORMAL` khusus thread utama game jika membantu kestabilan frame time).

### 4.3 Kurangi Pause Java GC & Pengalihan Thread (`core/src/moves.rs`, `core/src/visits.rs`)
- Sesuai `docs/roadmap.md`, hindari membuka halaman terkompresi (`cold.rs`) saat GC Java mencari referensi pada region yang sedang dikosongkan, agar micro-pause GC di background SDK/Java tidak mengganggu render thread game.

### Kriteria Selesai Fase 4
- Waktu tunggu `BIG` lock (`WAITED` bucket > 100 us) turun signifikan saat gameplay multi-thread berat.
- Frame time lebih stabil di area ramai (banyak NPC, partikel, audio, dan job thread).

---

## Fase 5: Frame Pacing, High Refresh Rate, & Jalur Vulkan Desktop

### 5.1 Frame Pacing & VSync Halus di Windows (`host/src/win/gl.rs`, `host/src/win/window.rs`)
- **Masalah:** `wglSwapIntervalEXT(0)` mencegah blocking di `SwapBuffers`, namun tanpa pacing yang rapi terhadap VBlank/Choreographer dapat menghasilkan micro-stutter (frame delivery tidak merata 8ms-25ms-8ms).
- **Solusi:**
  - Sinkronkan interval `Choreographer` / `Display` Android dengan refresh rate aktual monitor host (60 / 90 / 120 / 144 Hz), bukan hardcoded 60 Hz saja.
  - Tambahkan opsi pacing mode (mis. `vsync` / `mailbox` / `unlocked` / frame limiter akurat berbasis `QueryPerformanceCounter` + spin-tail 0.5 ms terakhir) agar frame time rata (flat frame-time graph).

### 5.2 Akselerasi & Pematangan Jalur Vulkan (`core/src/a64/vk.rs`, `core/src/vk.rs`, `host/src/win/vk.rs`)
- **Alasan:** Di Windows, driver OpenGL (terutama AMD/Intel) memiliki overhead single-thread driver lebih tinggi dibanding Vulkan. Game Unity/Unreal modern yang mendukung Vulkan bisa mendapatkan lonjakan FPS dan stabilitas jauh lebih baik dengan Vulkan passthrough + pipeline cache disk.
- **Langkah:**
  - Audit kelengkapan ekstensi Vulkan mobile vs desktop (swapchain, pipeline cache, descriptor, sync2, ASTC fallback/emulation bila perlu).
  - Uji coba langsung di 2-3 game Unity/Unreal dengan mode Vulkan vs OpenGL ES dan bandingkan 1% low FPS.

### Kriteria Selesai Fase 5
- Grafik frame time rata tanpa pola zig-zag (judder).
- Game yang mendukung 60/90/120 FPS berjalan mulus mengikuti refresh rate monitor.

---

## Fase 6: Validasi Kompatibilitas, Regresi, & Benchmark Final

1. **Audit `AGENTS.md`:**
   - Pastikan tidak ada perubahan yang merusak `hle::shadow`, `/proc`, VMA, `DeviceProfile`, `TINYDROID_TRACE_SYSCALL`, atau `sandbox/`.
2. **Build & Test:**
   - `cargo build --profile quick -p tinydroid`
   - `cargo test --profile quick -p tinydroid -- --test-threads=1`
   - `cargo build --release -p tinydroid` (LTO untuk benchmark final)
3. **Matrix Benchmark Final (Before vs After per Fase):**
   - Uji minimal 3 skenario di build `--release`:
     - **Game 3D berat (Honkai: Star Rail):** boot time, idle town FPS, combat/skill heavy 1% low FPS, jumlah spike > 33 ms dalam 3 menit.
     - **Game 2D/action cepat (Geometry Dash Lite / Soul Knight):** konsistensi frame pacing & input latency.
     - **App non-game (Aurora Store / microG):** pastikan tidak ada regresi konsumsi RAM atau stabilitas.

---

## Ringkasan Urutan Eksekusi Rekomendasi (ROI Tertinggi ke Lanjutan)

| Urutan | Fokus | Dampak Utama |
|---|---|---|
| **1** | **Fase 0** (Frame time profiler + spike tagger + trace `slow`/`STOP_SAMP`) | Menemukan bottleneck nyata dengan data, bukan tebak-tebakan |
| **2** | **Fase 1.1 & 1.3** (Throttle `reclaim()`/`cold.rs` di Game Mode + rapikan `Eye::see()`) | Hilangkan lag spike mendadak akibat `quiet()` re-fault |
| **3** | **Fase 2.1 & 2.2** (ASTC SIMD/paralel + auto `glMaxShaderCompilerThreadsKHR` + disk shader cache) | Hilangkan stutter saat load map, karakter, dan efek skill baru |
| **4** | **Fase 3.1, 3.2, 3.3** (Code cache lebih besar + inline RAS untuk `RET` + lowering hot `slow` opcodes) | Naikkan Average FPS & 1% Low FPS secara drastis |
| **5** | **Fase 4.1 & 4.2** (Lock-free `clock_gettime`/fine-grained `futex` + tuning worker hand) | Stabilkan FPS di scene ramai multi-thread |
| **6** | **Fase 5** (High refresh rate pacing + pematangan Vulkan desktop) | Frame time super rata & lonjakan performa game modern |
