# Roadmap Optimasi GPU & Rendering Berat (Tinydroid)

Panduan step-by-step untuk membuat aplikasi/game 3D berat (seperti **Genshin Impact** / Unity dan **Wuthering Waves** / Unreal Engine 4) berjalan jauh lebih smooth, minim *stutter*, dan memanfaatkan penuh GPU + CPU multi-core host.

Setiap fase disusun berdasarkan **dampak terbesar terhadap FPS & frame pacing** dibanding tingkat kesulitan implementasinya, lengkap dengan file target, detail teknis, dan cara verifikasi.

---

## Ringkasan Target & Prioritas

| Fase | Fokus Utama | Dampak ke Genshin / WuWa | Risiko | Status |
|---|---|---|---|---|
| **Fase 0** | Baseline & Profiling Setup | Mengukur bottleneck nyata (CPU vs GPU vs Lock) | Nol | `[x]` |
| **Fase 1** | Vulkan Lock-Free Dispatch + Worker Hands + `aside()` | Sangat tinggi (hilangkan lock contention & main-thread bottleneck di UE4/Unity Vulkan) | Rendah | `[x]` |
| **Fase 2** | Vulkan Direct Swapchain (Zero Readback) + Ring Staging Fallback | **Masif** (hilangkan `vkWaitForFences` & copy VRAM→RAM per frame) | Sedang | `[x]` |
| **Fase 3** | OpenGL ES Shader Cache, Parallel Compile & Fast ASTC (Persistent Pool) | Sangat tinggi (hilangkan shader stutter 132× lebih cepat di GLES) | Sedang | `[x]` |
| **Fase 4** | Vulkan Feature/Format Parity, dGPU Sorting & Pipeline Cache | Tinggi (kompatibilitas & visual/VRAM game mobile Vulkan di GPU desktop) | Sedang | `[x]` |
| **Fase 5** | ARM64→x86-64 JIT & Multi-Core Scaling untuk Game Berat | Tinggi (hardware-RSB `BL`/`RET`, 128 MB JIT cache, 8 worker hands, lockless syscall hot path) | Tinggi | `[x]` |

---

## Fase 0: Baseline & Profiling (Selesai ✅)

Tujuan: punya angka pembanding sebelum dan sesudah tiap fase agar optimasi terukur, bukan menebak.

- [x] **0.1 Build mode `quick` di Windows & verifikasi toolchain**
  - Binary `target/quick/tinydroid.exe` berhasil dibuild secara native di Windows memakai `stable-x86_64-pc-windows-gnullvm` + LLVM (`F:\Tools\Machine Learning\hip_sdk\lib\llvm\bin`) + `self-contained` libs dari rustup.
  - Perintah build & test native Windows yang terverifikasi:
    ```powershell
    $llvm = "F:\Tools\Machine Learning\hip_sdk\lib\llvm\bin"
    $gnulib = "$env:USERPROFILE\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\lib\self-contained"
    $env:PATH = "$llvm;" + $env:PATH
    $env:CC = "clang"; $env:AR = "llvm-ar"
    $env:CFLAGS = "--target=x86_64-w64-windows-gnu -mno-red-zone -IF:\Project\tinydroid\core\sqlite\include"
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER = "clang"
    $env:RUSTFLAGS = "-C target-cpu=x86-64-v2 -C no-redzone=yes -C link-self-contained=yes -C link-arg=--target=x86_64-w64-windows-gnu -C link-arg=-fuse-ld=lld -C link-arg=-nodefaultlibs -C link-arg=-L$gnulib -C link-arg=-lunwind -C link-arg=-Wl,--stack,16777216"
    cargo +stable-x86_64-pc-windows-gnullvm build --profile quick -p tinydroid
    cargo +stable-x86_64-pc-windows-gnullvm test --profile quick -p tinydroid
    cargo +stable-x86_64-pc-windows-gnullvm test --profile quick -p tinydroid gpu_baseline_bench -- --ignored --nocapture
    ```
  - Catatan: `cargo test -p tinydroid-core` hanya dirancang untuk Linux (`heap.rs` test memanggil Unix `mmap`/`madvise`), sedangkan seluruh **18 unit test host (`-p tinydroid`) lulus 100% di Windows** (termasuk `os::vk::test::vulkan_passthrough_clear_and_present`).
- [x] **0.2 Deteksi Hardware & Kapabilitas GPU Host**
  - **CPU**: AMD Ryzen 5 5500GT (6 physical cores / 12 logical threads)
  - **RAM**: 15.4 GB (16 GB)
  - **GPU**: Dual GPU — **AMD Radeon RX 6600** (discrete, 8 GB) + **AMD Radeon(TM) Graphics** (iGPU, 512 MB)
  - **OpenGL Host Adapter (`os::gl::open`)**:
    - Renderer: `AMD Radeon RX 6600` (`ATI Technologies Inc.`)
    - Version: `OpenGL ES 3.2.0 26.12.1.261204` (`es = true`)
    - `GL_NUM_PROGRAM_BINARY_FORMATS = 1` (driver mendukung program binary, tapi saat ini disembunyikan oleh `core/src/gl/host.rs`!)
    - Features: `compute_shader = true`, `astc_ldr = true`, `parallel_compile = false`
  - **Vulkan Physical Devices (`VK_KHR_win32_surface = true`)**:
    - `[0] AMD Radeon RX 6600` (`DISCRETE_GPU`, Vulkan `1.3.260`, `ETC2=1, ASTC_LDR=1, BC=1`)
    - `[1] AMD Radeon RX 6600` (`DISCRETE_GPU`, Vulkan `1.4.315`, `ETC2=1, ASTC_LDR=1, BC=1`)
    - `[2] AMD Radeon(TM) Graphics` (`INTEGRATED_GPU`, Vulkan `1.3.260`, `ETC2=1, ASTC_LDR=1, BC=1`)
- [x] **0.3 Pengukuran Metrik Baseline (`host/src/win/vk.rs::gpu_baseline_bench`)**

| Benchmark (AMD Radeon RX 6600 + Ryzen 5 5500GT) | Baseline Fase 0 | Target Setelah Optimasi |
|---|---|---|
| **Vulkan Hot-Path Dispatch** (`vkCmdSetLineWidth` ×200k) | **307.5 ns/call** (`3.25 M calls/s`) | **< 25 ns/call** (`> 40 M calls/s`) — Fase 1 |
| **Vulkan Present 720p RGBA8** (layar clear kosong) | **20.64 ms/frame** (p95 `24.87 ms`, max **48.5 FPS**) | **< 1 ms/frame** (direct swapchain) — Fase 2 |
| **Vulkan Present 720p BGRA8** (layar clear kosong) | **416.16 ms/frame** (p95 `424.72 ms`, max **2.4 FPS**!) | **< 1 ms/frame** (direct) / **< 5 ms** (cached fallback) — Fase 2 |
| **Vulkan Present 1080p RGBA8** (layar clear kosong) | **45.44 ms/frame** (p95 `52.91 ms`, max **22.0 FPS**) | **< 1 ms/frame** (direct swapchain) — Fase 2 |
| **Vulkan Present 1080p BGRA8** (layar clear kosong) | **938.45 ms/frame** (p95 `975.16 ms`, max **1.1 FPS**!) | **< 1 ms/frame** (direct) / **< 10 ms** (cached fallback) — Fase 2 |
| **ASTC 4×4 CPU Decode 1024×1024** (fallback GPU non-ASTC) | **7.16 ms / texture** | **< 0.3 ms** (GPU compute) / **< 4 ms** (pool) — Fase 3 |
| **ASTC 4×4 CPU Decode 2048×2048** (fallback GPU non-ASTC) | **26.47 ms / texture** | **< 0.5 ms** (GPU compute) / **< 12 ms** (pool) — Fase 3 |

> **Temuan Kritis dari Fase 0:**
> 1. **Vulkan Present saat ini sangat parah bahkan tanpa render 3D**: 720p RGBA8 saja sudah mentok **48.5 FPS** (`20.64 ms`), 1080p RGBA8 mentok **22.0 FPS** (`45.44 ms`), dan jika game memakai format swapchain **BGRA8** (standar banyak game/UE4!), kecepatannya anjlok ke **1.1 – 2.4 FPS** (`416 – 938 ms/frame`) karena `on_create_swapchain` (`core/src/vk.rs:1143`) memilih memori **Uncached/Write-Combined (`HOST_VISIBLE | HOST_COHERENT = 6`)** alih-alih **`HOST_CACHED` (`14`)**, sehingga loop swizzle per-byte melakukan jutaan uncached PCIe read!
> 2. **Overhead dispatch Vulkan 307.5 ns/call** (`Mutex<Table>` + `String::clone()`) membuang ~4.6 ms/frame pada 15.000 draw/state call — belum termasuk ping-pong `home()` ke main thread di `hands.rs`.
> 3. **Driver AMD RX 6600 mendukung `GL_NUM_PROGRAM_BINARY_FORMATS = 1` dan `VK_KHR_win32_surface = true`**, sehingga Fase 2 (Direct Swapchain) dan Fase 3.2 (GLES Program Binary Cache) langsung bisa bekerja maksimal di PC ini.
> 4. Untuk benchmark real-game APK (Genshin/WuWa): jalankan `target\quick\tinydroid.exe --game --gl gpu` dengan `TINYDROID_HANDS=6+` (atau `8+`), lalu bandingkan default (Vulkan) vs `TINYDROID_VK=off` (GLES 3.2) dan cek output perintah `jit` di console.

---

## Fase 1: Vulkan Lock-Free Hot Path, Multi-Threaded `vkCmd*`, dan Non-Blocking Wait (Selesai ✅)

**Masalah saat ini (sebelum Fase 1):**
1. Di `core/src/vk.rs` (`vk::call`, ~baris 574–611), **setiap** panggilan Vulkan (bisa 5.000–20.000x per frame) mengunci `Mutex<Table>` dan melakukan `e.name.clone()` (alokasi heap `String`).
2. Di `core/src/hands.rs` (`turn`, ~baris 539–553 & `easy`, ~baris 583–594), `vk::FIRST..` tidak masuk jalur worker hand, sehingga setiap `vkCmd*` dari RenderThread/RHIThread/WorkerThread **ditendang balik ke main thread (`home()`)** dan antre di `BIG` lock.
3. Panggilan blocking GPU (`vkWaitForFences`, `vkDeviceWaitIdle`, `vkQueueWaitIdle`, `vkCreateGraphicsPipelines`, `vkCreateComputePipelines`) tidak melepas `BIG` lock lewat `hands::aside()`, membuat seluruh thread VM lain ikut freeze.

### Step-by-step
- [x] **1.1 Lock-free slot table di `core/src/vk.rs`** (`FAST_HOST` + `FAST_META` atomics, `fast_entry()`, `call_raw()`, zero mutex & zero `String::clone()` di `vk::call()`).
- [x] **1.2 Penandaan fungsi Vulkan blocking / berat (`is_blocking`)** + otomatis lepas `BIG` lock via `hands::aside()` (untuk `vkWaitForFences`, `vkQueueWaitIdle`, `vkDeviceWaitIdle`, `vkWaitSemaphores*`, `vkCreateGraphicsPipelines`, `vkCreateComputePipelines`, `vkCreateShaderModule`, `vkQueueSubmit*`, `vkAllocateMemory`, `vkMapMemory`, dll.).
- [x] **1.3 Eksekusi Vulkan non-intercepted langsung di worker hands (`core/src/hands.rs` + `core/src/a64/vk.rs`)**:
  - Non-blocking `vkCmd*` berjalan di dalam loop `free(vm, || ...)` **sepenuhnya tanpa mengambil `BIG` lock** (hingga 64 call beruntun per slice check, benar-benar paralel antar core!).
  - Blocking non-intercepted Vulkan berjalan di worker hand di luar `BIG` lock dengan `AWAY` tracking, tanpa `home()` ke main thread.
- [x] **1.4 Bungkus fungsi blocking OpenGL ES dengan `hands::aside()`** di `core/src/gl/host.rs` (`glCompileShader`, `glLinkProgram`, `glFinish`, `glClientWaitSync`, `Shot::px` `glReadPixels`/`glMapBufferRange`).
- [x] **1.5 Verifikasi Fase 1 (`host/src/win/vk.rs::vk_dispatch_bench` + 18/18 host unit tests)**
  - **Single-thread `vk::call` (`vkCmdSetLineWidth` ×200k)**: turun dari **307.5 ns/call (`3.25 M calls/s`)** → **39.3 ns/call (`25.43 M calls/s`)** (**7.8× lebih cepat**).
  - **4-thread parallel `fast_entry` (×800k)**: **12.6 ns/call agregat (`79.16 M calls/s`)** (**24.4× throughput** dibanding baseline!).

---

## Fase 2: Vulkan Direct Swapchain (Zero Readback, Zero Frame Stall) (Selesai ✅)

**Masalah saat ini (sebelum Fase 2):**
- `on_queue_present` di `core/src/vk.rs` selalu menyalin frame ke RAM via 1 staging buffer *uncached*, memanggil `vkWaitForFences` secara sinkron, mengalokasi `Bmp::new`, dan melakukan swizzle BGRA→RGBA per-byte. Di AMD Radeon RX 6600, layar kosong 1080p saja mentok **22.0 FPS (RGBA8)** dan **1.1 FPS (BGRA8)**.

### Step-by-step
- [x] **2.1 Perluas trait `vk::Driver` (`core/src/vk.rs`)** dengan `surface_ext()`, `create_surface()`, `destroy_surface()`, `present_sync()`, dan `hide()`.
- [x] **2.2 Implementasi child HWND Vulkan di Windows (`host/src/win/vk.rs` + `host/src/win/window.rs` + `host/src/main.rs`)**:
  - Child HWND khusus `"Tinydroid Vulkan"` (`WM_NCHITTEST -> HTTRANSPARENT`, `WM_ERASEBKGND -> 1`) yang langsung diikat ke `vkCreateWin32SurfaceKHR`.
  - Otomatis disembunyikan (`super::vk::hide()`) setiap kali UI Android / compositor menggambar (`kept()` / `show()` di `host/src/win/window.rs`).
  - Export simbol `NvOptimusEnablement` & `AmdPowerXpressRequestHighPerformance` di `host/src/main.rs` agar PC dual-GPU memilih discrete GPU.
- [x] **2.3 Integrasi Direct Swapchain di `core/src/vk.rs`**:
  - `on_create_instance` mengganti `VK_KHR_android_surface` → `VK_KHR_win32_surface` jika host mendukung.
  - `on_create_android_surface` & seluruh query surface (`support`, `caps(2)`, `formats(2)`, `present_modes`) di-forward langsung ke host `VkSurfaceKHR`.
  - `on_create_swapchain` melakukan clamping aman (`composite_alpha` Android `INHERIT` → Win32 `OPAQUE`, `pre_transform`, `extent`, `present_mode`) lalu membuat real host `VkSwapchainKHR`.
  - `on_get_swapchain_images`, `on_acquire_next_image(2)`, `on_queue_present`, dan `on_destroy_swapchain` langsung forward ke driver host di luar `state()` lock & lewat `hands::aside()` (zero staging copy, zero `vkWaitForFences`).
- [x] **2.4 Optimasi Fallback Readback Path (`core/src/vk.rs`)**:
  - Memilih memori staging **`HOST_VISIBLE | HOST_COHERENT | HOST_CACHED` (flag `14`)** sebelum `10` (dengan `vkInvalidateMappedMemoryRanges`) atau `6`.
  - Triple-buffered pipelined staging ring (`RING = 3`): frame 0 sinkron (kompatibel test single-frame/splash), frame ≥ 1 pipelined penuh (submit frame `N` non-blocking sambil membaca frame `N-1` yang sudah selesai di GPU).
  - `build_bmp()` memakai `Vec::with_capacity` + `set_len` (tanpa zero-fill 8 MB) + swizzle 32-bit BGRA→RGBA auto-vectorized.
- [x] **2.5 Verifikasi Fase 2 (18/18 unit test lulus + `gpu_baseline_bench` + `vulkan_direct_win32_bench` di AMD Radeon RX 6600)**:

| Benchmark Vulkan Present (RX 6600) | Fase 0 (Baseline) | Fase 2 (Fallback `HOST_CACHED` Ring) | Fase 2 (Direct Win32 Swapchain) | Peningkatan |
|---|---|---|---|---|
| **720p RGBA8** | `20.64 ms` (`48.5 FPS`) | **`0.73 ms`** (`1,371.5 FPS`) | **`~0.26 ms`** (`>3,800 FPS`) | **28× – 79×** |
| **720p BGRA8** | `416.16 ms` (`2.4 FPS`) | **`0.70 ms`** (`1,426.3 FPS`) | **`~0.26 ms`** (`>3,800 FPS`) | **594× – 1,600×** |
| **1080p RGBA8** | `45.44 ms` (`22.0 FPS`) | **`1.41 ms`** (`710.2 FPS`) | **`0.26 ms`** (`3,801.5 FPS`) | **32× – 175×** |
| **1080p BGRA8** | `938.45 ms` (`1.1 FPS`) | **`1.41 ms`** (`709.3 FPS`) | **`0.26 ms`** (`3,801.5 FPS`) | **665× – 3,609×** |

---

## Fase 3: Optimasi OpenGL ES (Shader Cache, Parallel Compile, dan Fast ASTC) (Selesai ✅)

**Masalah saat ini (sebelum Fase 3):**
1. `core/src/gl/host.rs` mematikan `GL_NUM_PROGRAM_BINARY_FORMATS` (`0`) dan `glGetProgramBinary`, serta mengabaikan `glMaxShaderCompilerThreadsKHR`. Game Unity/UE4 GLES mengalami *shader compilation stutter* parah setiap masuk area/efek baru.
2. `core/src/gl/astc.rs` men-spawn OS thread baru lewat `std::thread::scope` di setiap upload tekstur ASTC pada GPU non-ASTC, plus zero-fill & copy ulang di `core/src/gl/host.rs`.
3. `Eye` di `host/src/win/gl.rs` memanggil `DwmFlush()` 2× setiap 40 frame saat verifikasi direct-to-window.

### Step-by-step
- [x] **3.1 Aktifkan `GL_KHR_parallel_shader_compile` di `core/src/gl/host.rs`**
  - Mendeteksi `GL_KHR_parallel_shader_compile` / `GL_ARB_parallel_shader_compile`, mengaktifkan multi-threaded driver compile (`u32::MAX`) secara default bila tersedia, dan mem-forward `glMaxShaderCompilerThreadsKHR`.
- [x] **3.2 Aktifkan Program Binary Cache yang aman per-driver (`core/src/gl/host.rs`)**
  - Meng-query `GL_NUM_PROGRAM_BINARY_FORMATS` & `GL_PROGRAM_BINARY_FORMATS` asli dari driver host, meng-advertise `GL_OES_get_program_binary`, dan mem-forward `glProgramParameteri(GL_PROGRAM_BINARY_RETRIEVABLE_HINT)`.
  - Membungkus binary dengan header 16-byte `[BIN_MAGIC, fnv1a64(Card.name)]` di `glGetProgramBinary` / `glProgramBinary` sehingga jika GPU atau versi driver berubah, binary lama ditolak aman (`GL_INVALID_VALUE`, `GL_LINK_STATUS = 0`) dan app otomatis re-compile.
  - Program video `samplerExternalOES` tetap dikecualikan agar tracking sampler video tidak rusak.
- [x] **3.3 Percepat Dekode ASTC di CPU (`core/src/gl/astc.rs` + `core/src/gl/host.rs`)**
  - Menambahkan `astc::decode_into()` memakai persistent worker pool `gl::pool::shared()` (tanpa spawn OS thread per tekstur) dan alokasi buffer tanpa zero-fill / tanpa `px.extend()` ekstra.
- [ ] **3.4 *(Opsional — khusus GPU non-ASTC seperti NVIDIA/Intel)* Dekode ASTC di GPU via Compute Shader**
  - Ditunda karena **AMD Radeon RX 6600** sudah memiliki `GL_KHR_texture_compression_astc_ldr = true` secara native di driver.
- [x] **3.5 Kurangi overhead `Eye` check di `host/src/win/gl.rs`**
  - Mengurangi `DwmFlush()` dari 2× menjadi 1× dan memperlebar interval cek ke frame ke-60 lalu tiap 120 frame.
- [x] **3.6 Verifikasi Fase 3 (`host/src/win/gl.rs::gles_program_binary_cache_and_driver_sig` + `astc_pool_bench` + 19/19 unit test lulus)**:
  - **GLES Program Binary (×30 shader melalui `core/src/gl/host.rs`)**: GLSL `175.99 ms` → Binary **`1.33 ms`** (**132.1× lebih cepat!**), dan verifikasi penolakan binary driver lama lulus.
  - **ASTC 4×4 CPU fallback (persistent pool)**: `7.16 ms → 6.80 ms` (1024²) dan `26.47 ms → 24.18 ms` (2048²), tanpa OS thread churn.

---

## Fase 4: Vulkan Feature Parity, Pipeline Cache & Mobile Compatibility (Selesai ✅)

**Masalah saat ini (sebelum Fase 4):**
- Game mobile Vulkan (UE4 di WuWa & Unity di Genshin) sering memilih `pdevs[0]` secara membabi buta (rawan memilih iGPU/ICD lama di PC dual-GPU), meminta ekstensi Android/vendor mobile (`VK_ANDROID_external_memory_android_hardware_buffer`, `VK_GOOGLE_display_timing`, `VK_QCOM_*`) atau validation layer yang tidak ada di PC sehingga `vkCreateInstance`/`vkCreateDevice` gagal.

### Step-by-step
- [x] **4.1 Sorting `vkEnumeratePhysicalDevices` (`core/src/vk.rs`)**
  - Mengurutkan physical device berdasarkan prioritas `DISCRETE_GPU > INTEGRATED_GPU > VIRTUAL_GPU > OTHER > CPU`, lalu tie-breaker **API version tertinggi lebih dulu** (di PC ini otomatis mempromosikan `AMD Radeon RX 6600 Vulkan 1.4.315` ke `pdevs[0]`!).
- [x] **4.2 Filtering ekstensi & layer Android-only (`core/src/vk.rs`)**
  - `on_create_instance` & `on_create_device` menyaring seluruh ekstensi yang tidak didukung driver host (mencegah `VK_ERROR_EXTENSION_NOT_PRESENT`) dan membersihkan layer Android yang tidak ada di PC (kecuali `TINYDROID_VK=layers`).
  - Memperbaiki index `pAllocator` untuk `vkCreateRayTracingPipelinesKHR` (arg 5) di `alloc_arg()`.
- [x] **4.3 Dukungan Android Frame Pacing / Swappy (`VK_GOOGLE_display_timing`) & Pipeline Cache**
  - Meng-advertise `VK_GOOGLE_display_timing` dan mengimplementasikan `vkGetRefreshCycleDurationGOOGLE` & `vkGetPastPresentationTimingGOOGLE` di `intercept()`.
  - Memverifikasi `vkCreatePipelineCache` → `vkGetPipelineCacheData` → `vkDestroyPipelineCache` berjalan mulus dengan sanitasi `pAllocator` agar PSO cache UE4/Unity aktif.
- [x] **4.4 Verifikasi Fase 4 (`host/src/win/vk.rs::vulkan_parity_and_pipeline_cache` + 20/20 unit test lulus)**:
  - `Sorted pdevs[0]: AMD Radeon RX 6600 (type=2, api=1.4.315)`.
  - `vkCreateInstance` & `vkCreateDevice` dengan ekstensi Android-only + layer palsu + `VK_GOOGLE_display_timing` + Pipeline Cache round-trip semuanya **lulus**.

---

## Fase 5: Optimasi CPU Engine (ARM64→x86-64 JIT & Multi-Core Scaling) (Selesai ✅)

Setelah GPU bottleneck (Fase 1–4) beres, bottleneck berikutnya di game 3D open-world adalah **CPU emulation** (skinning animasi, physics, AI, culling, dan submit draw call dari `libil2cpp.so` / `libUE4.so`).

### Step-by-step
- [x] **5.1 Perbesar Code Cache JIT & Cap Worker Hands di Game Mode**
  - Menaikkan ruang virtual JIT dari 64 MiB menjadi **128 MiB** di `host/src/win/mod.rs` & `host/src/unix/mod.rs` (hanya dipakai penuh saat Game Mode; aplikasi biasa tetap dibatasi `USUAL = 3 MiB` dan RAM fisik hanya terpakai untuk halaman yang ditulis).
  - Menaikkan batas default worker hands di `host/src/main.rs` (`stress()`) dari `.min(6)` menjadi `.min(8)` (menyesuaikan `jit::HANDS - HELPERS = 8` agar CPU 6C/12T dan 8C/16T termanfaatkan optimal).
- [x] **5.2 Hardware-RSB Return Address Prediction (`BL` / `BLR` / `RET`) di ARM64 JIT (`core/src/a64/jit/gen.rs`, `mod.rs`, `vec.rs`, `cpu.rs`)**
  - Memindahkan spill slot 16-byte `Gen::lend` (`core/src/a64/jit/vec.rs`) dari `[RSP+0]` ke `Cpu::scratch` (`core/src/a64/cpu.rs`) agar x86 `RSP` bebas dipakai untuk hardware `CALL`/`RET`.
  - Menyimpan `Cpu::floor = land - 2048` (maks 256 nested call) sekali di stub `enter()`, serta memindahkan dynamic 16-byte stack alignment ke stub dingin `slow` (`core/src/a64/jit/mod.rs`) sehingga hot-path `BL`/`RET` bebas `sub/add rsp, 8`.
  - Di `K::Call` (`core/src/a64/jit/gen.rs`): guard kedalaman stack satu operasi (`cmp rsp, [rbp+floor]; jbe .do_call`), `call .do_call` (mendorong alamat `ret_stub` ke Return Stack Buffer CPU x86-64), melewati `bl +4` (idiom get-PC), dan saat `RET` kembali ke `ret_stub`, verifikasi `cmp rax, next; jne self.s.disp` lalu **fallthrough langsung** ke blok `k+1` (zero extra jump) bila `next` adalah blok berikutnya!
  - Di `K::Ind` (`RET`): `away_ret()` memeriksa `cmp rsp, [rbp+land]; jae fall; ret` sehingga `RET` mengeksekusi instruksi x86 `RET` asli dan memanfaatkan hardware RSB CPU (~100% akurat bahkan saat 1 fungsi C++ dipanggil dari puluhan call-site berbeda!).
- [x] **5.3 Audit Syscall Panas (`core/src/a64/cpu.rs`)**
  - Memverifikasi bahwa `clock_gettime` (nr 113), `gettimeofday` (nr 169), `gettid` (nr 178), dan `sched_yield` (nr 124) sudah berjalan **sepenuhnya lockless** di `core/src/a64/cpu.rs` tanpa mengambil `BIG` lock.
- [x] **5.4 Verifikasi Fase 5 (`host/src/win/vk.rs::a64_jit_rsb_edge_cases` + `full_perf_benchmark` + 21/21 unit test lulus)**:
  - Unit test `a64_jit_rsb_edge_cases` lulus penuh: multi-site `BL` → shared callee, rekursi dalam 320 level (melampaui batas RSB 256 frame → `too_deep` fallback mulus), `BLR` + `bl +4`, serta modifikasi `x30` sebelum `RET` (mismatch fallback ke `self.s.disp`).
  - Hasil benchmark `full_perf_benchmark` pada **AMD Ryzen 5 5500GT + AMD Radeon RX 6600**:

| Benchmark ARM64→x86-64 JIT & Full Stack (Post-Fase 5) | Hasil Terukur | Catatan |
|---|---|---|
| **Tight ALU Loop (80M insns)** | **`5.00 ms`** (`16,017.1 MIPS`) | Naik dari baseline `5.63 ms` (`14,205 MIPS`) |
| **Single-Site `BL`/`RET` (5M calls)** | **`8.10 ms`** (`4,323.8 MIPS`, **`1.6 ns/call`**) | Zero regression vs baseline `8.05 ms` |
| **Multi-Site `BL`/`RET` (4 call-site → 1 callee, 5M calls)** | **`7.41 ms`** (`3,204.9 MIPS`, **`1.5 ns/call`**) | Hardware RSB + direct fallthrough |
| **Wide-Site `BL`/`RET` (16 call-site → 1 callee, 5M calls)** | **`7.39 ms`** (`2,836.1 MIPS`, **`1.5 ns/call`**) | Flat `1.5 ns/call` tanpa BTB mispredict penalty |
| **Vulkan 20k `vkCmd*`/frame (4 threads)** | **`0.40 ms/frame`** | Lock-free worker hands |
| **Vulkan 1080p Direct Present** | **`0.26 ms/frame`** (`3,801.5 FPS`) | Zero readback (`VK_KHR_win32_surface`) |
| **GLES3 Program Binary Reload (×50 shaders)** | **`2.09 ms`** (`0.04 ms/shader`) | `14.4×` (warm) – `132.1×` (cold) lebih cepat |

---

## Checklist Kemajuan Singkat

- [x] **Fase 0**: Baseline FPS, frame time, hardware specs, dan benchmark `gpu_baseline_bench` sudah dicatat
- [x] **Fase 1**: Vulkan lock-free dispatch + worker hands + `hands::aside()` (7.8× single-thread, 24.4× 4-thread throughput)
- [x] **Fase 2**: Vulkan Direct Swapchain (Windows child HWND: `0.26 ms` / `3,801 FPS` @ 1080p) + `HOST_CACHED` ring staging fallback (`0.70–1.41 ms`)
- [x] **Fase 3**: GLES parallel shader compile + driver-keyed program binary cache (**132.1×** lebih cepat) + persistent pool ASTC + lighter `Eye` check
- [x] **Fase 4**: Vulkan dGPU/API sorting (`RX 6600 1.4.315`), Android ext/layer filtering, `VK_GOOGLE_display_timing`, & PSO cache terverifikasi
- [x] **Fase 5**: ARM64 JIT hardware-RSB `BL`/`BLR`/`RET` (`1.5 ns/call` flat hingga 16 call-site) + 128 MB game code cache + 8 worker hands + lockless `clock_gettime` terverifikasi (21/21 test lulus, binary `target/quick/tinydroid.exe` siap pakai)
