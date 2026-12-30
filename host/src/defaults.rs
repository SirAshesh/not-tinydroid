//! Default APKs placed in `<image>/system/etc/defaults/` are added to `<data>/data/app/`
//! on first interactive launch when not already installed. They live in `/data/app` so users
//! can update or uninstall them; a marker file in `data/system/defaults/` keeps uninstalls sticky.
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

fn backing_exists(sys: &str, data: &str, txt_name: &str) -> bool {
    let Some(stem) = txt_name.strip_suffix(".txt") else { return false };
    if let Some(rel) = stem.strip_prefix("data-app-") {
        Path::new(data).join("data/app").join(rel).exists()
    } else if let Some(rel) = stem.strip_prefix("system-app-") {
        Path::new(sys).join("system/app").join(rel).exists()
    } else {
        false
    }
}

fn installed_pkgs(sys: &str, data: &str) -> HashSet<String> {
    let mut pkgs = HashSet::new();
    for dir in [format!("{data}/data/system/apps"), format!("{sys}/system/etc/apps")] {
        let Ok(rd) = fs::read_dir(dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("txt") { continue; }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else { continue };
            if !backing_exists(sys, data, name) { continue; }
            if let Ok(text) = fs::read_to_string(&p) {
                if let Some(pkg) = text.lines().nth(1).map(str::trim).filter(|s| !s.is_empty()) {
                    pkgs.insert(pkg.to_string());
                }
            }
        }
    }
    pkgs
}

fn place(src: &Path, dst: &Path) -> std::io::Result<()> {
    if fs::hard_link(src, dst).is_ok() { return Ok(()); }
    let tmp = dst.with_extension("apk.part");
    let r = fs::copy(src, &tmp).and_then(|_| fs::rename(&tmp, dst));
    if r.is_err() { let _ = fs::remove_file(&tmp); }
    r.map(|_| ())
}

pub fn seed(sys: &str, data: &str) {
    let from = PathBuf::from(sys).join("system/etc/defaults");
    let Ok(rd) = fs::read_dir(&from) else { return };
    let mut apks: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| {
        p.is_file() && p.extension().and_then(|x| x.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("apk"))
    }).collect();
    if apks.is_empty() { return; }
    apks.sort();
    let app_dir = PathBuf::from(data).join("data/app");
    let sys_app_dir = PathBuf::from(sys).join("system/app");
    let mark_dir = PathBuf::from(data).join("data/system/defaults");
    let _ = fs::create_dir_all(&app_dir);
    let _ = fs::create_dir_all(&mark_dir);
    let pkgs = installed_pkgs(sys, data);
    for src in apks {
        let Some(name) = src.file_name().and_then(|n| n.to_str()) else { continue };
        let Some(stem) = src.file_stem().and_then(|n| n.to_str()) else { continue };
        let mark = mark_dir.join(name);
        let dst = app_dir.join(name);
        if mark.exists() || dst.exists() || sys_app_dir.join(name).exists() || pkgs.contains(stem) { continue; }
        if place(&src, &dst).is_ok() { let _ = fs::write(&mark, b""); }
    }
}

#[cfg(test)]
mod tests {
    use super::seed;
    use std::fs;
    use std::path::PathBuf;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tinydroid-defaults-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn seeds_missing_and_respects_existing_or_removed() {
        let root = temp("main");
        let sys = root.join("image");
        let data = root.join("storage");
        let defs = sys.join("system/etc/defaults");
        fs::create_dir_all(&defs).unwrap();
        fs::create_dir_all(sys.join("system/app")).unwrap();
        fs::create_dir_all(data.join("data/system/apps")).unwrap();
        fs::write(defs.join("com.google.android.gms.apk"), b"gms").unwrap();
        fs::write(defs.join("com.aurora.store.apk"), b"aurora").unwrap();
        fs::write(defs.join("com.already.sys.apk"), b"sys").unwrap();
        fs::write(sys.join("system/app/com.already.sys.apk"), b"sys").unwrap();
        fs::write(defs.join("com.other.name.apk"), b"other").unwrap();
        fs::create_dir_all(data.join("data/app")).unwrap();
        fs::write(data.join("data/app/custom.apk"), b"other").unwrap();
        fs::write(data.join("data/system/apps/data-app-custom.apk.txt"), "3 1\ncom.other.name\nOther\n\n1.0\n1 30 0 0 0\n\n").unwrap();
        // stale cache entry from a previously lent --app file must not block seeding
        fs::write(data.join("data/system/apps/data-app-stale.apk.txt"), "3 1\ncom.aurora.store\nAurora Store\n\n1.0\n1 30 0 0 0\n\n").unwrap();

        seed(sys.to_str().unwrap(), data.to_str().unwrap());
        assert_eq!(fs::read(data.join("data/app/com.google.android.gms.apk")).unwrap(), b"gms");
        assert_eq!(fs::read(data.join("data/app/com.aurora.store.apk")).unwrap(), b"aurora");
        assert!(!data.join("data/app/com.already.sys.apk").exists());
        assert!(!data.join("data/app/com.other.name.apk").exists());

        // uninstalling a seeded default stays uninstalled on the next launch
        fs::remove_file(data.join("data/app/com.aurora.store.apk")).unwrap();
        seed(sys.to_str().unwrap(), data.to_str().unwrap());
        assert!(!data.join("data/app/com.aurora.store.apk").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_defaults_dir_is_noop() {
        let root = temp("empty");
        seed(root.join("missing").to_str().unwrap(), root.join("data").to_str().unwrap());
        assert!(!root.join("data/data/app").exists());
        let _ = fs::remove_dir_all(&root);
    }
}
