use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=assets/app_icon.ico");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let rc_path = manifest_dir.join("app.rc");
    let ico_path = manifest_dir.join("assets").join("app_icon.ico");

    if !rc_path.exists() || !ico_path.exists() {
        panic!(
            "Missing Windows icon resource files: rc={}, ico={}",
            rc_path.display(),
            ico_path.display()
        );
    }

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "gnu" {
        let obj_path = out_dir.join("app_icon.o");
        let windres_candidates = ["windres", "x86_64-w64-mingw32-windres"];
        let mut compiled = false;

        for tool in windres_candidates {
            if let Ok(status) = Command::new(tool)
                .current_dir(&manifest_dir)
                .args([
                    "-i",
                    "app.rc",
                    "-O",
                    "coff",
                    "-o",
                    obj_path.to_str().expect("valid UTF-8 OUT_DIR"),
                ])
                .status()
            {
                if status.success() {
                    compiled = true;
                    break;
                }
            }
        }

        if !compiled {
            panic!("Failed to compile app.rc using windres (x86_64-pc-windows-gnu)");
        }

        println!("cargo:rustc-link-arg={}", obj_path.display());
    } else if target_env == "msvc" {
        let res_path = out_dir.join("app_icon.res");
        let status = Command::new("rc.exe")
            .current_dir(&manifest_dir)
            .args([
                "/nologo",
                "/fo",
                res_path.to_str().expect("valid UTF-8 OUT_DIR"),
                "app.rc",
            ])
            .status()
            .expect("Failed to invoke rc.exe for app.rc");
        assert!(status.success(), "rc.exe failed to compile app.rc");
        println!("cargo:rustc-link-arg={}", res_path.display());
    }
}
