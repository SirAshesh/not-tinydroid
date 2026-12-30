//! Configurable ARM64 Android 11 device identity profile.
//!
//! Replaces hardcoded `"Tinydroid"` system properties, `/system/build.prop`, kernel version,
//! CPU identification (`/proc/cpuinfo` & `MIDR_EL1`), and GL/EGL vendor/renderer strings with
//! a coherent physical ARM64 Android 11 device profile.
//!
//! Selection & overrides (applied in order):
//! 1. Built-in preset: default `mi11` (Xiaomi Mi 11, Snapdragon 888), or `pixel5`
//!    (Google Pixel 5, Snapdragon 765G) via `TINYDROID_DEVICE_PROFILE` or `Config::device_profile`.
//! 2. Optional `key=value` config file via `--device-config <file>`, `TINYDROID_DEVICE_CONFIG`,
//!    or `<data>/data/system/device.prop`.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceProfile {
    pub preset: String,
    pub brand: String,
    pub manufacturer: String,
    pub model: String,
    pub name: String,
    pub device: String,
    pub board: String,
    pub platform: String,
    pub hardware: String,
    pub bootloader: String,
    pub serialno: String,
    pub build_id: String,
    pub display_id: String,
    pub incremental: String,
    pub security_patch: String,
    pub date: String,
    pub date_utc: String,
    pub build_user: String,
    pub build_host: String,
    pub fingerprint: String,
    pub description: String,
    pub flavor: String,
    pub carrier_alpha: String,
    pub kernel_release: String,
    pub kernel_version: String,
    pub proc_version: String,
    pub cpu_hardware: String,
    pub cpu_implementer: u8,
    pub cpu_variant: u8,
    pub cpu_part: u16,
    pub cpu_revision: u8,
    pub cpu_bogomips: String,
    pub gl_vendor: String,
    pub gl_renderer: String,
    pub gl_version_suffix: String,
    pub egl_vendor: String,
    pub egl_version: String,
    pub extra_props: Vec<(String, String)>,
}

impl Default for DeviceProfile {
    fn default() -> Self {
        Self::mi11()
    }
}

impl DeviceProfile {
    /// Xiaomi Mi 11 (`venus`, Snapdragon 888 / `lahaina`, Adreno 660, Android 11).
    pub fn mi11() -> Self {
        Self {
            preset: "mi11".into(),
            brand: "Xiaomi".into(),
            manufacturer: "Xiaomi".into(),
            model: "M2011K2G".into(),
            name: "venus_global".into(),
            device: "venus".into(),
            board: "lahaina".into(),
            platform: "lahaina".into(),
            hardware: "qcom".into(),
            bootloader: "unknown".into(),
            serialno: "8f4a21c9".into(),
            build_id: "RKQ1.201112.002".into(),
            display_id: "RKQ1.201112.002 test-keys".replace(" test-keys", ""),
            incremental: "V12.5.7.0.RKBMIXM".into(),
            security_patch: "2021-10-01".into(),
            date: "Fri Oct  1 08:14:22 CST 2021".into(),
            date_utc: "1633047262".into(),
            build_user: "builder".into(),
            build_host: "miui-ota-bd094.bj".into(),
            fingerprint: "Xiaomi/venus_global/venus:11/RKQ1.201112.002/V12.5.7.0.RKBMIXM:user/release-keys".into(),
            description: "venus_global-user 11 RKQ1.201112.002 V12.5.7.0.RKBMIXM release-keys".into(),
            flavor: "venus_global-user".into(),
            carrier_alpha: "Mobile".into(),
            kernel_release: "5.4.86-qgki-g5b6e2f8c9a12".into(),
            kernel_version: "#1 SMP PREEMPT Fri Oct 1 08:14:22 CST 2021".into(),
            proc_version: "Linux version 5.4.86-qgki-g5b6e2f8c9a12 (builder@miui-ota-bd094.bj) (Android (6877366 based on r383902b1) clang version 10.0.7) #1 SMP PREEMPT Fri Oct 1 08:14:22 CST 2021".into(),
            cpu_hardware: "Qualcomm Technologies, Inc LAHAINA".into(),
            cpu_implementer: 0x41,
            cpu_variant: 0x2,
            cpu_part: 0xd05, // ARM Cortex-A55 (r2p0)
            cpu_revision: 0x0,
            cpu_bogomips: "38.40".into(),
            gl_vendor: "Qualcomm".into(),
            gl_renderer: "Adreno (TM) 660".into(),
            gl_version_suffix: "V@0530.0 (GIT@8b95c42, I4f2a8c1d7e, 1633047262)".into(),
            egl_vendor: "Android".into(),
            egl_version: "1.4 Android META-EGL".into(),
            extra_props: vec![],
        }
    }

    /// Google Pixel 5 (`redfin`, Snapdragon 765G / `lito`, Adreno 620, Android 11).
    pub fn pixel5() -> Self {
        Self {
            preset: "pixel5".into(),
            brand: "google".into(),
            manufacturer: "Google".into(),
            model: "Pixel 5".into(),
            name: "redfin".into(),
            device: "redfin".into(),
            board: "redfin".into(),
            platform: "lito".into(),
            hardware: "redfin".into(),
            bootloader: "r3-0.3-7269221".into(),
            serialno: "09241FDD4003K8".into(),
            build_id: "RQ3A.211001.001".into(),
            display_id: "RQ3A.211001.001".into(),
            incremental: "7641976".into(),
            security_patch: "2021-10-01".into(),
            date: "Thu Sep 23 11:20:05 UTC 2021".into(),
            date_utc: "1632396005".into(),
            build_user: "android-build".into(),
            build_host: "abfarm-release-rbe-64-00051".into(),
            fingerprint: "google/redfin/redfin:11/RQ3A.211001.001/7641976:user/release-keys".into(),
            description: "redfin-user 11 RQ3A.211001.001 7641976 release-keys".into(),
            flavor: "redfin-user".into(),
            carrier_alpha: "Mobile".into(),
            kernel_release: "4.19.160-g9c4e2f1a8b34-ab7641976".into(),
            kernel_version: "#1 SMP PREEMPT Thu Sep 23 11:20:05 UTC 2021".into(),
            proc_version: "Linux version 4.19.160-g9c4e2f1a8b34-ab7641976 (android-build@abfarm-release-rbe-64-00051) (Android (6443078 based on r383902) clang version 11.0.1) #1 SMP PREEMPT Thu Sep 23 11:20:05 UTC 2021".into(),
            cpu_hardware: "Qualcomm Technologies, Inc LITO".into(),
            cpu_implementer: 0x41,
            cpu_variant: 0x1,
            cpu_part: 0xd05, // ARM Cortex-A55 (r1p0)
            cpu_revision: 0x0,
            cpu_bogomips: "38.40".into(),
            gl_vendor: "Qualcomm".into(),
            gl_renderer: "Adreno (TM) 620".into(),
            gl_version_suffix: "V@0502.0 (GIT@4c98e11, I9d3b7e2a0c, 1632396005)".into(),
            egl_vendor: "Android".into(),
            egl_version: "1.4 Android META-EGL".into(),
            extra_props: vec![],
        }
    }

    pub fn by_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "pixel5" | "pixel" | "redfin" => Self::pixel5(),
            _ => Self::mi11(),
        }
    }

    /// Resolve a profile from optional preset name, optional config text, and environment variables.
    pub fn resolve(preset: Option<&str>, config_text: Option<&str>) -> Self {
        let env_preset = std::env::var("TINYDROID_DEVICE_PROFILE").ok();
        let mut p = Self::by_name(preset.or(env_preset.as_deref()).unwrap_or("mi11"));
        if let Some(txt) = config_text {
            p.apply_config(txt);
        } else if let Ok(path) = std::env::var("TINYDROID_DEVICE_CONFIG") {
            if !path.is_empty() {
                if let Ok(txt) = std::fs::read_to_string(&path) {
                    p.apply_config(&txt);
                }
            }
        }
        p
    }

    /// Apply `key=value` overrides (build.prop format; `#` comments and blank lines are ignored).
    pub fn apply_config(&mut self, text: &str) {
        // First pass: check if the config explicitly selects a base preset.
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') { continue; }
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == "profile" {
                    *self = Self::by_name(v.trim());
                }
            }
        }
        // Second pass: apply individual key overrides.
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') { continue; }
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            if k.is_empty() || k == "profile" { continue; }
            match k {
                "ro.product.brand" => self.brand = v.into(),
                "ro.product.manufacturer" => self.manufacturer = v.into(),
                "ro.product.model" => self.model = v.into(),
                "ro.product.name" => self.name = v.into(),
                "ro.product.device" => self.device = v.into(),
                "ro.product.board" => self.board = v.into(),
                "ro.board.platform" => self.platform = v.into(),
                "ro.hardware" => self.hardware = v.into(),
                "ro.bootloader" => self.bootloader = v.into(),
                "ro.serialno" => self.serialno = v.into(),
                "ro.build.id" => self.build_id = v.into(),
                "ro.build.display.id" => self.display_id = v.into(),
                "ro.build.version.incremental" => self.incremental = v.into(),
                "ro.build.version.security_patch" => self.security_patch = v.into(),
                "ro.build.date" => self.date = v.into(),
                "ro.build.date.utc" => self.date_utc = v.into(),
                "ro.build.user" => self.build_user = v.into(),
                "ro.build.host" => self.build_host = v.into(),
                "ro.build.fingerprint" => self.fingerprint = v.into(),
                "ro.build.description" => self.description = v.into(),
                "ro.build.flavor" => self.flavor = v.into(),
                "gsm.operator.alpha" | "gsm.sim.operator.alpha" => self.carrier_alpha = v.into(),
                "kernel.release" => {
                    self.kernel_release = v.into();
                    self.proc_version = format!("Linux version {} ({}@{}) {}", self.kernel_release, self.build_user, self.build_host, self.kernel_version);
                }
                "kernel.version" => {
                    self.kernel_version = v.into();
                    self.proc_version = format!("Linux version {} ({}@{}) {}", self.kernel_release, self.build_user, self.build_host, self.kernel_version);
                }
                "proc.version" => self.proc_version = v.into(),
                "cpu.hardware" => self.cpu_hardware = v.into(),
                "cpu.implementer" => if let Some(n) = parse_u64(v) { self.cpu_implementer = n as u8; },
                "cpu.variant" => if let Some(n) = parse_u64(v) { self.cpu_variant = n as u8; },
                "cpu.part" => if let Some(n) = parse_u64(v) { self.cpu_part = n as u16; },
                "cpu.revision" => if let Some(n) = parse_u64(v) { self.cpu_revision = n as u8; },
                "cpu.bogomips" => self.cpu_bogomips = v.into(),
                "gl.vendor" => self.gl_vendor = v.into(),
                "gl.renderer" => self.gl_renderer = v.into(),
                "gl.version_suffix" => self.gl_version_suffix = v.into(),
                "egl.vendor" => self.egl_vendor = v.into(),
                "egl.version" => self.egl_version = v.into(),
                _ => {
                    if let Some(existing) = self.extra_props.iter_mut().find(|p| p.0 == k) {
                        existing.1 = v.into();
                    } else {
                        self.extra_props.push((k.into(), v.into()));
                    }
                }
            }
        }
    }

    /// ARM64 `MIDR_EL1` register value consistent with `/proc/cpuinfo`.
    pub fn midr_el1(&self) -> u64 {
        ((self.cpu_implementer as u64 & 0xff) << 24)
            | ((self.cpu_variant as u64 & 0xf) << 20)
            | (0xfu64 << 16)
            | ((self.cpu_part as u64 & 0xfff) << 4)
            | (self.cpu_revision as u64 & 0xf)
    }

    /// Coherent Android 11 system properties derived from this device profile.
    pub fn system_props(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = vec![
            ("ro.build.version.sdk".into(), "30".into()),
            ("ro.build.version.release".into(), "11".into()),
            ("ro.build.version.release_or_codename".into(), "11".into()),
            ("ro.build.version.codename".into(), "REL".into()),
            ("ro.build.version.all_codenames".into(), "REL".into()),
            ("ro.build.version.incremental".into(), self.incremental.clone()),
            ("ro.build.version.security_patch".into(), self.security_patch.clone()),
            ("ro.build.version.preview_sdk".into(), "0".into()),
            ("ro.build.version.preview_sdk_fingerprint".into(), "REL".into()),
            ("ro.build.version.min_supported_target_sdk".into(), "23".into()),
            ("ro.product.first_api_level".into(), "30".into()),
            ("ro.build.id".into(), self.build_id.clone()),
            ("ro.build.display.id".into(), self.display_id.clone()),
            ("ro.build.type".into(), "user".into()),
            ("ro.build.tags".into(), "release-keys".into()),
            ("ro.build.user".into(), self.build_user.clone()),
            ("ro.build.host".into(), self.build_host.clone()),
            ("ro.build.date".into(), self.date.clone()),
            ("ro.build.date.utc".into(), self.date_utc.clone()),
            ("ro.build.fingerprint".into(), self.fingerprint.clone()),
            ("ro.build.description".into(), self.description.clone()),
            ("ro.build.flavor".into(), self.flavor.clone()),
            ("ro.build.product".into(), self.device.clone()),
            ("ro.build.characteristics".into(), "nosdcard".into()),
            // Partition-scoped Android 11 properties kept consistent with ro.build / ro.product.
            ("ro.system.build.id".into(), self.build_id.clone()),
            ("ro.system.build.type".into(), "user".into()),
            ("ro.system.build.tags".into(), "release-keys".into()),
            ("ro.system.build.date".into(), self.date.clone()),
            ("ro.system.build.date.utc".into(), self.date_utc.clone()),
            ("ro.system.build.fingerprint".into(), self.fingerprint.clone()),
            ("ro.system.build.version.incremental".into(), self.incremental.clone()),
            ("ro.system.build.version.release".into(), "11".into()),
            ("ro.system.build.version.release_or_codename".into(), "11".into()),
            ("ro.system.build.version.sdk".into(), "30".into()),
            ("ro.vendor.build.id".into(), self.build_id.clone()),
            ("ro.vendor.build.type".into(), "user".into()),
            ("ro.vendor.build.tags".into(), "release-keys".into()),
            ("ro.vendor.build.fingerprint".into(), self.fingerprint.clone()),
            ("ro.vendor.build.security_patch".into(), self.security_patch.clone()),
            ("ro.odm.build.fingerprint".into(), self.fingerprint.clone()),
            // Device / SoC identity
            ("ro.product.brand".into(), self.brand.clone()),
            ("ro.product.manufacturer".into(), self.manufacturer.clone()),
            ("ro.product.model".into(), self.model.clone()),
            ("ro.product.name".into(), self.name.clone()),
            ("ro.product.device".into(), self.device.clone()),
            ("ro.product.board".into(), self.board.clone()),
            ("ro.product.system.brand".into(), self.brand.clone()),
            ("ro.product.system.manufacturer".into(), self.manufacturer.clone()),
            ("ro.product.system.model".into(), self.model.clone()),
            ("ro.product.system.name".into(), self.name.clone()),
            ("ro.product.system.device".into(), self.device.clone()),
            ("ro.product.vendor.brand".into(), self.brand.clone()),
            ("ro.product.vendor.manufacturer".into(), self.manufacturer.clone()),
            ("ro.product.vendor.model".into(), self.model.clone()),
            ("ro.product.vendor.name".into(), self.name.clone()),
            ("ro.product.vendor.device".into(), self.device.clone()),
            ("ro.product.odm.brand".into(), self.brand.clone()),
            ("ro.product.odm.manufacturer".into(), self.manufacturer.clone()),
            ("ro.product.odm.model".into(), self.model.clone()),
            ("ro.product.odm.name".into(), self.name.clone()),
            ("ro.product.odm.device".into(), self.device.clone()),
            ("ro.board.platform".into(), self.platform.clone()),
            ("ro.hardware".into(), self.hardware.clone()),
            ("ro.boot.hardware".into(), self.hardware.clone()),
            ("ro.hardware.egl".into(), "adreno".into()),
            ("ro.hardware.vulkan".into(), "adreno".into()),
            ("ro.bootloader".into(), self.bootloader.clone()),
            ("ro.serialno".into(), self.serialno.clone()),
            ("ro.boot.serialno".into(), self.serialno.clone()),
            ("ro.boot.verifiedbootstate".into(), "green".into()),
            ("ro.boot.flash.locked".into(), "1".into()),
            ("ro.boot.vbmeta.device_state".into(), "locked".into()),
            // ABI / Runtime
            ("ro.product.cpu.abi".into(), "arm64-v8a".into()),
            ("ro.product.cpu.abilist".into(), "arm64-v8a".into()),
            ("ro.product.cpu.abilist64".into(), "arm64-v8a".into()),
            ("ro.product.cpu.abilist32".into(), String::new()),
            ("ro.arch".into(), "arm64".into()),
            ("ro.treble.enabled".into(), "true".into()),
            ("ro.config.low_ram".into(), "false".into()),
            ("ro.debuggable".into(), "0".into()),
            ("ro.secure".into(), "1".into()),
            ("ro.adb.secure".into(), "1".into()),
            ("ro.opengles.version".into(), "196610".into()), // OpenGL ES 3.2
            ("ro.zygote".into(), "zygote64".into()),
            ("net.bt.name".into(), self.model.clone()),
        ];
        for (k, val) in &self.extra_props {
            if let Some(existing) = v.iter_mut().find(|p| &p.0 == k) {
                existing.1 = val.clone();
            } else {
                v.push((k.clone(), val.clone()));
            }
        }
        v
    }

    /// Generate a consistent `/system/build.prop` file from active system properties,
    /// omitting internal runtime-only properties (`tinydroid.*`, `debug.*`).
    pub fn format_build_prop(props: &[(String, String)]) -> Vec<u8> {
        let mut out = String::from("# begin build properties\n# autogenerated by buildinfo.sh\n");
        for (k, v) in props {
            if k.starts_with("tinydroid.") || k.starts_with("debug.") || k.starts_with("fw.") {
                continue;
            }
            if k.starts_with("ro.") || k.starts_with("dalvik.") || k.starts_with("persist.sys.") || k == "net.bt.name" {
                out.push_str(k);
                out.push('=');
                out.push_str(v);
                out.push('\n');
            }
        }
        out.push_str("# end build properties\n");
        out.into_bytes()
    }
}

fn parse_u64(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

static ACTIVE: RwLock<Option<DeviceProfile>> = RwLock::new(None);
static CACHED_MIDR: AtomicU64 = AtomicU64::new(0);

/// Install the active device profile for this process.
pub fn install(p: DeviceProfile) {
    CACHED_MIDR.store(p.midr_el1(), Ordering::Relaxed);
    if let Ok(mut g) = ACTIVE.write() {
        *g = Some(p);
    }
}

/// Lock-free ARM64 `MIDR_EL1` matching the active device profile and `/proc/cpuinfo`.
#[inline]
pub fn midr_el1() -> u64 {
    let v = CACHED_MIDR.load(Ordering::Relaxed);
    if v != 0 { return v; }
    active().midr_el1()
}

/// Read the active device profile (lazily resolves from environment if not yet installed).
pub fn active() -> DeviceProfile {
    if let Ok(g) = ACTIVE.read() {
        if let Some(p) = g.as_ref() {
            return p.clone();
        }
    }
    let p = DeviceProfile::resolve(None, None);
    install(p.clone());
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_profiles_have_no_tinydroid_or_qemu_strings() {
        for p in [DeviceProfile::mi11(), DeviceProfile::pixel5()] {
            let props = p.system_props();
            for (k, v) in &props {
                assert!(!k.to_ascii_lowercase().contains("qemu"), "unexpected qemu key: {k}");
                assert!(!v.to_ascii_lowercase().contains("tinydroid"), "unexpected tinydroid value in {k}={v}");
                assert!(!v.to_ascii_lowercase().contains("emulator"), "unexpected emulator value in {k}={v}");
            }
            assert!(!p.kernel_release.to_ascii_lowercase().contains("tinydroid"));
            assert!(!p.proc_version.to_ascii_lowercase().contains("tinydroid"));
            assert!(!p.gl_vendor.to_ascii_lowercase().contains("tinydroid"));
            assert!(!p.gl_renderer.to_ascii_lowercase().contains("tinydroid"));
            let bp = String::from_utf8(DeviceProfile::format_build_prop(&props)).unwrap();
            assert!(bp.contains(&format!("ro.product.model={}\n", p.model)));
            assert!(bp.contains(&format!("ro.build.fingerprint={}\n", p.fingerprint)));
            assert!(!bp.to_ascii_lowercase().contains("tinydroid"));
            assert!(!bp.contains("test-keys"));
        }
    }

    #[test]
    fn config_override_updates_profile_and_midr() {
        let mut p = DeviceProfile::mi11();
        p.apply_config(
            "# Custom profile\n\
             profile=pixel5\n\
             ro.product.model=CustomPhone\n\
             ro.product.brand=CustomBrand\n\
             cpu.implementer=0x41\n\
             cpu.variant=0x2\n\
             cpu.part=0xd41\n\
             cpu.revision=0x1\n\
             ro.custom.flag=enabled\n",
        );
        assert_eq!(p.preset, "pixel5");
        assert_eq!(p.model, "CustomPhone");
        assert_eq!(p.brand, "CustomBrand");
        assert_eq!(p.midr_el1(), 0x412f_d411);
        let props = p.system_props();
        assert!(props.iter().any(|(k, v)| k == "ro.product.model" && v == "CustomPhone"));
        assert!(props.iter().any(|(k, v)| k == "ro.custom.flag" && v == "enabled"));
    }
}
