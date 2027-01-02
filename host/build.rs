//! Icon, version and manifest of the Windows program. host/win/tinydroid.o is made from tinydroid.rc by
//! `zig rc /:auto-includes none /:output-format coff /:target x64 tinydroid.rc tinydroid.o`.
//! And with TINYDROID_OWN=<file.zip> those parts of the image that belong to this very version: see `own.rs`.
fn main() {
    println!("cargo:rustc-check-cfg=cfg(tinydroid_host)");
    println!("cargo:rustc-cfg=tinydroid_host");
    println!("cargo:rerun-if-changed=win/tinydroid.o");
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        let win = format!("{}/win", std::env::var("CARGO_MANIFEST_DIR").unwrap());
        // On Windows itself gcc links a manifest of its own, puts it in front, and Windows sees nothing else: no icon and no version. It joins the two only
        // if ours comes from windres, which every gcc there has beside it.
        let own = format!("{}/tinydroid.o", std::env::var("OUT_DIR").unwrap());
        let here = std::env::var("HOST").is_ok_and(|h| h.contains("windows")) && std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "gnu");
        let made = here && std::process::Command::new("windres").args(["tinydroid.rc", "-O", "coff", "-o", &own]).current_dir(&win).status().is_ok_and(|s| s.success());
        for f in ["rc", "ico", "manifest"] { println!("cargo:rerun-if-changed=win/tinydroid.{f}"); }
        println!("cargo:rustc-link-arg-bins={}", if made { own } else { format!("{win}/tinydroid.o") });
    }
    println!("cargo:rerun-if-env-changed=TINYDROID_OWN");
    let own = std::env::var("TINYDROID_OWN").unwrap_or_default();
    if !own.is_empty() { println!("cargo:rerun-if-changed={own}"); }
    let b = if own.is_empty() { vec![] } else { std::fs::read(&own).expect("TINYDROID_OWN") };
    std::fs::write(format!("{}/own.zip", std::env::var("OUT_DIR").unwrap()), b).unwrap();

    // Optional C++20 sandbox FFI compilation on Linux (`cargo build --features sandbox-ffi`).
    if std::env::var("CARGO_FEATURE_SANDBOX_FFI").is_ok()
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
    {
        build_sandbox_ffi();
    }
}

fn build_sandbox_ffi() {
    let manifest_dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let sandbox_dir = manifest_dir.parent().unwrap().join("sandbox");
    let include_dir = sandbox_dir.join("include");
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());

    let sources = [
        "src/memory_arena.cpp",
        "src/syscall_bridge.cpp",
        "src/signal_bridge.cpp",
        "src/app_sandbox.cpp",
        "src/c_api.cpp",
    ];
    for h in [
        "include/td_isolation/types.hpp",
        "include/td_isolation/memory_arena.hpp",
        "include/td_isolation/syscall_bridge.hpp",
        "include/td_isolation/signal_bridge.hpp",
        "include/td_isolation/app_sandbox.hpp",
        "include/td_isolation/c_api.h",
    ] {
        println!("cargo:rerun-if-changed={}", sandbox_dir.join(h).display());
    }

    let cxx = std::env::var("CXX").unwrap_or_else(|_| "g++".into());
    let mut objs = Vec::with_capacity(sources.len());
    for src in sources {
        let src_path = sandbox_dir.join(src);
        println!("cargo:rerun-if-changed={}", src_path.display());
        let stem = src_path.file_stem().unwrap().to_string_lossy();
        let obj_path = out_dir.join(format!("td_iso_{stem}.o"));
        let status = std::process::Command::new(&cxx)
            .args([
                "-std=c++20",
                "-O2",
                "-D_GNU_SOURCE",
                "-Wall",
                "-Wextra",
                "-fstack-protector-strong",
                "-D_FORTIFY_SOURCE=2",
                "-fPIC",
                "-I",
            ])
            .arg(&include_dir)
            .arg("-c")
            .arg(&src_path)
            .arg("-o")
            .arg(&obj_path)
            .status()
            .unwrap_or_else(|e| panic!("failed to invoke C++ compiler `{cxx}` for sandbox-ffi: {e}"));
        assert!(status.success(), "C++ compilation failed for {}", src_path.display());
        objs.push(obj_path);
    }

    let lib_path = out_dir.join("libtd_isolation.a");
    let status = std::process::Command::new("ar")
        .arg("rcs")
        .arg(&lib_path)
        .args(&objs)
        .status()
        .expect("failed to invoke `ar` to archive libtd_isolation.a");
    assert!(status.success(), "failed to create {}", lib_path.display());

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=td_isolation");
    println!("cargo:rustc-link-lib=stdc++");
}
