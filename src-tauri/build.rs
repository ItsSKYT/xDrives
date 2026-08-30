use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=icons/icon.png");
    println!("cargo:rerun-if-changed=icons/32x32.png");
    println!("cargo:rerun-if-changed=icons/128x128.png");
    println!("cargo:rerun-if-changed=explorer-cmd/src/lib.rs");
    println!("cargo:rerun-if-changed=explorer-cmd/Cargo.toml");
    match env::var("CARGO_CFG_TARGET_OS").ok().as_deref() {
        Some("windows") => {
            stage_winfsp();
            build_explorer_dll();
        }
        Some("macos") => weak_link_macos_fuse(),
        _ => {}
    }
    tauri_build::build();
}

fn weak_link_macos_fuse() {
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("vendor").join("fuse-t");
    println!("cargo:rerun-if-changed={}", dir.join("pkgconfig").join("fuse.pc").display());
    for name in ["libfuse-t.tbd", "libfuse-t-brew.tbd", "libfuse.tbd"] {
        let tbd = dir.join(name);
        println!("cargo:rerun-if-changed={}", tbd.display());
        // Only xDrives artifacts (bin / cdylib / libtest), not dep build scripts.
        // ld requires a file at link time even for -weak_library; the .tbd is that file.
        // Runtime still loads the real dylib from the TBD install-name if present.
        println!("cargo:rustc-link-arg=-Wl,-weak_library,{}", tbd.display());
    }
}

fn stage_winfsp() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let vendor = manifest.join("vendor").join("winfsp");
    let dest = vendor.join("winfsp-x64.dll");
    let _ = fs::create_dir_all(&vendor);
    println!("cargo:rerun-if-changed={}", dest.display());
    println!("cargo:rustc-check-cfg=cfg(xdrives_winfsp_bundled)");
    if !dest.exists() || dest.metadata().map(|m| m.len() < 10_000).unwrap_or(true) {
        for src in [
            r"C:\Program Files (x86)\WinFsp\bin\winfsp-x64.dll",
            r"C:\Program Files\WinFsp\bin\winfsp-x64.dll",
        ] {
            let src = PathBuf::from(src);
            if src.exists() {
                let _ = fs::copy(&src, &dest);
                break;
            }
        }
    }
    if dest.exists() {
        println!("cargo:rustc-cfg=xdrives_winfsp_bundled");
        if let Ok(profile) = env::var("PROFILE") {
            let out = manifest.join("target").join(profile);
            let _ = fs::create_dir_all(&out);
            let _ = fs::copy(&dest, out.join("winfsp-x64.dll"));
        }
    }
}

fn build_explorer_dll() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let profile = env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let explorer_target = manifest_dir.join("target-explorer");
    let mut cmd = Command::new("cargo");
    cmd.env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .args([
        "build",
        "--manifest-path",
        "explorer-cmd/Cargo.toml",
        "--target-dir",
    ])
    .arg(&explorer_target)
    .current_dir(&manifest_dir);
    if profile == "release" {
        cmd.arg("--release");
    }
    let status = cmd.status();
    if !matches!(status, Ok(s) if s.success()) {
        println!("cargo:warning=failed to build xdrives_explorer.dll");
        return;
    }
    let dll_name = "xdrives_explorer.dll";
    let src = explorer_target.join(&profile).join(dll_name);
    let dest_dir = manifest_dir.join("target").join(&profile);
    let _ = fs::create_dir_all(&dest_dir);
    if src.exists() {
        let _ = fs::copy(&src, dest_dir.join(dll_name));
    }
}
