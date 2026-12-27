//! 编译安装程序资源（图标 + 版本信息）并链接进可执行文件。

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=payload/tosvg.exe");

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let assets = manifest.join("assets");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let obj = out.join("setup_res.o");

    let candidates: Vec<PathBuf> = std::env::var("WINDRES")
        .ok()
        .map(PathBuf::from)
        .into_iter()
        .chain([
            PathBuf::from(r"C:/dev-env/mingw64/bin/windres.exe"),
            PathBuf::from("windres"),
        ])
        .collect();
    for windres in candidates {
        let status = Command::new(&windres)
            .current_dir(&assets)
            .args(["-i", "app.rc", "-o"])
            .arg(&obj)
            .args(["-O", "coff"])
            .status();
        if let Ok(st) = status {
            if st.success() {
                println!("cargo:rustc-link-arg={}", obj.display());
                return;
            }
        }
    }
    println!("cargo:warning=windres 不可用，跳过安装程序资源");
}
