use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(raisin_slab_native)");
    println!("cargo:rerun-if-env-changed=RAISIN_SLAB_KERNEL_OBJ");

    if env::var_os("CARGO_FEATURE_RAISIN_SLAB").is_none() {
        return;
    }

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let default_name = match (target_os.as_str(), target_arch.as_str()) {
        ("linux", "x86_64") => "raisin_slab_kernel_x86_64.o",
        ("linux", "aarch64") => "raisin_slab_kernel_linux_arm64.o",
        ("macos", "aarch64") => "raisin_slab_kernel_arm64.o",
        _ => return,
    };

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let obj_path = env::var_os("RAISIN_SLAB_KERNEL_OBJ")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            manifest_dir
                .join("../raisin/verify/artifacts")
                .join(default_name)
        });

    println!("cargo:rerun-if-changed={}", obj_path.display());
    if !obj_path.is_file() {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR set by cargo"));
    let archive_path = out_dir.join("libraisin_slab_kernel.a");
    let _ = std::fs::remove_file(&archive_path);

    let status = archive_object(&archive_path, &obj_path);
    if status {
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=raisin_slab_kernel");
        println!("cargo:rustc-cfg=raisin_slab_native");
    }
}

fn archive_object(archive: &Path, obj: &Path) -> bool {
    let ar = env::var("AR").unwrap_or_else(|_| "ar".to_owned());
    Command::new(ar)
        .args(["crs"])
        .arg(archive)
        .arg(obj)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}
