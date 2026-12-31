# AGENTS.md: Development Rules, `libanogs.so` VM Protection, and Git Sync

This document is a mandatory guide for all AI agents and contributors working in this repository.

> **Naming note:** The anti-cheat referenced in repository notes is **`libanogs.so`** (along with its companion **`libanort.so`**, also referred to as *agnos*/*libagnos* in discussions). All rules below apply to `libanogs.so`, `libanort.so`, and any other anti-cheat that inspects ARM64 runtime integrity.

---

## 1. Core Principle: Do Not Alter the VM Architecture, Translation Layer, or Sandbox

Changes in this repository (especially from commits `f5c68de` and `25027eb`, documented in [tahap.md](tahap.md) and [docs/isolation-blueprint.md](docs/isolation-blueprint.md)) preserve the ARM64 VM architecture required for compatibility with `libanogs.so` and other anti-cheat systems.

**DO NOT** remove, disable, simplify, or revert any of the following components without an explicit user request and approval:

### 1.1 `libc.so` Integrity and Shadow Instruction Overlay (Critical for `libanogs.so`)
- `libanogs.so` compares the in-memory `.text` segment of `libc.so` against `/system/lib64/libc.so` on disk.
- **Must preserve:** the lock-free shadow instruction overlay in:
  - `core/src/a64/hle.rs` (`shadow()`, `shadow_slow()`, `install_shadow()`)
  - `core/src/a64/cpu.rs` (interpreter instruction fetch through the overlay)
  - `core/src/a64/jit/mod.rs` (JIT instruction fetch through `super::hle::shadow(pc)`)
- **Forbidden:** overwriting guest `libc.so` `.text` memory directly (in-place patching with `hlt #k; ret`).

### 1.2 `/proc`, VMA, Inode, and File Metadata Virtualization
Must be preserved intact in `core/src/a64/proc.rs`, `core/src/vfs.rs`, and `host/src/unix/fs.rs`:
- Tracking and coalescing of **anonymous VMAs** in `vm.proc().maps` and support for `prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME)` (`0x53564d41`).
- Validation of `/proc/self/mem` and `process_vm_readv` accesses against VMA ranges (including anonymous regions).
- Matching real `st_ino` and `st_dev = 0xfd00` (`fd:00`) across `/proc/self/maps`, `stat_path()`, `stat_out`, and `statx_out`.
- Handling `numbered(&p)` before `behind(&p)` in `stat_path()` so `newfstatat("/proc/self/fd/N")` does not fail with `-ENOENT`.
- Applying ELF segment `p_flags` permissions (`PF_R`/`PF_W`/`PF_X`) via `protect_maps()` in `load_elf()` (so `/system/bin/linker64` code has `r-xp` permissions instead of `rw-p`).
- `proc_link()` accuracy: `/proc/self/fd/0..2` -> `/dev/null` (plus `Zero`, `Random`, `Event`, `Timer`, `Ear` mappings), `/proc/self/cwd`, `/proc/self/root`, and no leaking of internal strings (such as `tcp 0.0.0.0 ...`), keeping socket FDs as `socket:[ino]` with a unique inode per socket.
- Dynamic `FDSize` calculation (`fds.len().next_power_of_two().max(256)`).
- Accuracy of `/proc/self/status`, `/proc/self/comm`, `/proc/self/task/<tid>/*`, `/proc/self/cgroup`, `/proc/stat`, and `/proc/cpuinfo` (synchronized with `MIDR_EL1` and `GUEST_HWCAP`).
- Sanitization so no Windows host paths (`C:\`, `\\?\`) or x86_64 host identities leak to the guest.

### 1.3 Device Profile (`DeviceProfile`) and ARM64 Identity Alignment
Must be preserved in:
- `core/src/profile.rs` (`DeviceProfile`, `mi11` and `pixel5` presets, `device.prop` overrides)
- `core/src/machine.rs` (synthesis of `/system/build.prop` and `/vendor/build.prop` into `vm.ext.files.synth`, `sync_device_settings()` including non-`tinydroid` IME)
- `core/src/a64/cpu.rs` (`MIDR_EL1` synchronized with `DeviceProfile` and `/proc/cpuinfo`)
- `core/src/a64/gl.rs`, `core/src/gl/api.rs`, `core/src/gl/host.rs` (`eglQueryString` and `glGetString` follow `DeviceProfile`, unless `TINYDROID_GL_PASSTHROUGH_STRINGS=1`)
- `core/src/natives/io.rs` (`Os.uname`), `core/src/adb/cmds.rs` (`uname`, `hostname`)
- `host/src/main.rs` (`--device-profile`, `--device-config`, and environment variable options)
- `java/tinydroid/Settings.java`, `java/tinydroid/Egl.java`, `java/tinydroid/Misc.java`, `java/tinydroid/Small.java`
- **Forbidden:** reintroducing hardcoded `"Tinydroid"` / `"tinydroid"` / `"TINYDROID"` / `"qemu."` / `emulator_arm64` / `test-keys` strings into properties, `/proc/version`, `uname`, `Settings`, or GL/EGL strings visible to the guest.

### 1.4 Diagnostic Syscall Logger (`TINYDROID_TRACE_SYSCALL`)
Must be preserved in `core/src/a64/trace.rs` and its integrations in `core/src/a64/proc.rs` and `core/src/a64/hle.rs`:
- Modes `0` (off), `1` (ring buffer), `2` (live), `3` / `anogs` / `probe` (filtered live mode for `libanogs.so` / `libanort.so` threads and direct syscalls).
- Ring buffer dump before fatal signals without blocking or suppressing `SIGKILL`.

### 1.5 Sandbox Module and Isolation Layer
Must be preserved intact (both Rust and C++20 code):
- `host/src/sandbox.rs`
- `host/build.rs` (`build_sandbox_ffi()`) and the `sandbox-ffi` feature in `host/Cargo.toml`
- `host/src/main.rs` (sandbox invocation hook, always run **after** `one::claim()`, never before, so the sandbox namespace does not conflict with upstream's `real::not()` check)
- The entire `sandbox/` directory (`CMakeLists.txt`, `Makefile`, `include/td_isolation/*.hpp`, `include/td_isolation/c_api.h`, `src/*.cpp`, `tests/test_isolation.cpp`)
- `docs/isolation-blueprint.md`

### 1.6 ARM64-to-x86_64 Translation Layer
Changes in the translation path must preserve anti-cheat compatibility and ABI consistency:
- `core/src/a64/child.rs`
- `core/src/a64/cpu.rs`
- `core/src/a64/hle.rs`
- `core/src/a64/jit/` (especially `mod.rs`, `gen.rs`, `vec.rs`)
- `core/src/a64/proc.rs`
- `core/src/hands.rs`
- `core/src/lib.rs` (module exports for `profile`, `a64::trace`, etc.)

> **Golden rule:** Never modify application/game binaries or block/suppress `kill`/`SIGKILL` syscalls. Anti-cheat compatibility fixes must always be made at the VM/runtime fidelity level.

---

## 2. Protected Paths

When reviewing diffs, merging, rebasing, cherry-picking, or running git sync, pay special attention if incoming commits touch any of the following paths:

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

## 3. Mandatory Procedure for `git sync` / `fetch` / `pull` / `merge` / `rebase` and `push`

Whenever asked to synchronize the repository (`git pull`, `git fetch` + `merge`/`rebase`, sync with upstream) and `git push`:

### Step 1: Inspect Before Merging
1. Make sure the working tree is clean or account for all local changes (`git status -sb`).
2. Fetch remotes without overwriting: `git fetch --all --prune`.
3. Check which files changed in incoming commits and whether they touch any **Protected Paths**:
   ```powershell
   git diff --stat HEAD..'@{u}'
   ```
   (Replace `@{u}` with the remote/upstream branch being synced.)

### Step 2: Resolve Conflicts Selectively (No Bulk Overwrites)
- **DO NOT** use `git checkout --theirs`, `git merge -X theirs`, or force-overwrite on protected files.
- **DO NOT** remove or replace sandbox functionality (`sandbox/`, `host/src/sandbox.rs`), the ARM64 translation layer (`core/src/a64/`), the `libc.so` shadow overlay, `/proc` virtualization, `DeviceProfile`, or the `TINYDROID_TRACE_SYSCALL` tracer.
- If conflicts occur in protected files:
  1. Read the full context of both sides (`HEAD` vs. incoming commit).
  2. Preserve the VM, sandbox, and translation-layer invariants of this repository.
  3. Integrate only upstream/remote changes and fixes that do not violate the invariants in Section 1 (for example, JIT optimizations, Vulkan/GL fixes, or Android framework bugfixes).
  4. If a remote commit directly conflicts with the `libanogs.so` VM architecture or removes the sandbox/translation layer, **stop and ask the user** before proceeding.

### Step 3: Post-Merge Audit Before `git push`
Before making the final commit or running `git push`, verify all of the following:
1. No protected file was deleted or emptied (`git diff --diff-filter=D` and inspect `git diff --stat`).
2. Critical features remain intact:
   - `hle::shadow` is still called in `core/src/a64/cpu.rs` and `core/src/a64/jit/mod.rs`.
   - `core/src/profile.rs`, `core/src/a64/trace.rs`, `host/src/sandbox.rs`, and `sandbox/` still exist and remain wired up (`mod profile`, `mod trace`, `sandbox-ffi`).
   - No new `"Tinydroid"` / `"qemu."` string leaks were introduced in device identity paths (`core/src/machine.rs`, `core/src/profile.rs`, `core/src/a64/proc.rs`, `core/src/gl/`).
   - No `SIGKILL` suppression or blocking was added.
3. Build and unit tests pass:
   ```powershell
   cargo build --profile quick -p tinydroid
   cargo test --profile quick -p tinydroid-core -p tinydroid
   ```
   (On Windows, if `tinydroid-core` unit tests fail to link due to Unix-only `mmap`/`madvise`, run `cargo test --profile quick -p tinydroid -- --test-threads=1`. If `sandbox/` or `host/src/sandbox.rs` changed on Linux, also verify `--features sandbox-ffi` and the C++ tests in `sandbox/`.)

### Step 4: Push
- Run `git push` only after the full audit and build/test checks in Step 3 pass.
- Never use `--force` or `--force-with-lease` without explicit user approval.

---

## 4. General Upstream Tinydroid References

- [CONTRIBUTING.md](CONTRIBUTING.md): code conventions, contribution workflow, and general upstream rules.
- [docs/README.md](docs/README.md) and [docs/architecture.md](docs/architecture.md#where-things-are): documentation index and file locations.
- `make help`: list of build and test commands.
- [website/AGENTS.md](website/AGENTS.md): additional rules for the `website/` directory.
- One computer runs one Tinydroid instance; do not disable or bypass `one::claim()`.
- `tools/dev/setup.sh` prompts for Android SDK license acceptance; accepting the license (including `-y`) is always the user's decision.
- Always report what was run and what was not run.
