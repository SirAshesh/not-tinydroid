#include "td_isolation/c_api.h"
#include "td_isolation/app_sandbox.hpp"

extern "C" int32_t td_sandbox_enter(const TdSandboxConfigC* cfg) {
    if (cfg == nullptr || cfg->app_package_id == nullptr) {
        return static_cast<int32_t>(td::isolation::Status::ErrInval);
    }

    td::isolation::SandboxConfig cpp_cfg{};
    cpp_cfg.app_package_id     = cfg->app_package_id;
    cpp_cfg.rootfs_staging_dir = cfg->rootfs_staging_dir ? cfg->rootfs_staging_dir : "";
    cpp_cfg.system_image_dir   = cfg->system_image_dir ? cfg->system_image_dir : "";
    cpp_cfg.app_data_dir       = cfg->app_data_dir ? cfg->app_data_dir : "";
    cpp_cfg.sandbox_uid        = cfg->sandbox_uid;
    cpp_cfg.sandbox_gid        = cfg->sandbox_gid;
    cpp_cfg.enable_user_ns     = cfg->enable_user_ns != 0;
    cpp_cfg.enable_mount_ns    = cfg->enable_mount_ns != 0;
    cpp_cfg.enable_ipc_ns      = cfg->enable_ipc_ns != 0;
    cpp_cfg.enable_uts_ns      = cfg->enable_uts_ns != 0;
    cpp_cfg.enable_net_ns      = cfg->enable_net_ns != 0;
    cpp_cfg.allow_memfd_jit    = cfg->allow_memfd_jit != 0;
    cpp_cfg.soft_errno_deny    = cfg->soft_errno_deny != 0;
    if (cfg->rlimit_nofile > 0)      cpp_cfg.rlimit_nofile      = cfg->rlimit_nofile;
    if (cfg->rlimit_as_bytes > 0)    cpp_cfg.rlimit_as_bytes    = cfg->rlimit_as_bytes;
    if (cfg->rlimit_fsize_bytes > 0) cpp_cfg.rlimit_fsize_bytes = cfg->rlimit_fsize_bytes;

    return static_cast<int32_t>(td::isolation::AppSandbox::enter(cpp_cfg));
}
