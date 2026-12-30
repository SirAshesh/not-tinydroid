#pragma once

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// C ABI bridge for integrating the C++ isolation & hardening layer into
// Tinydroid's Rust host (`host/src/unix/`) and ARM64 core (`core/src/a64/`).

typedef struct TdSandboxConfigC {
    const char* app_package_id;
    const char* rootfs_staging_dir;
    const char* system_image_dir;
    const char* app_data_dir;
    uint32_t sandbox_uid;
    uint32_t sandbox_gid;
    uint8_t enable_user_ns;
    uint8_t enable_mount_ns;
    uint8_t enable_ipc_ns;
    uint8_t enable_uts_ns;
    uint8_t enable_net_ns;
    uint8_t allow_memfd_jit;
    uint8_t soft_errno_deny;
    uint8_t _reserved;
    uint64_t rlimit_nofile;
    uint64_t rlimit_as_bytes;
    uint64_t rlimit_fsize_bytes;
} TdSandboxConfigC;

// Enters the per-application Linux namespace + capability drop + seccomp-BPF sandbox.
// Returns 0 on success, or negative Linux errno on failure.
int32_t td_sandbox_enter(const TdSandboxConfigC* cfg);

#ifdef __cplusplus
}
#endif
