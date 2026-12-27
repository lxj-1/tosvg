//! 构建脚本：把 assets/app.ico 编译为 Windows 资源并链接进 tosvg.exe，
//! 让资源管理器 / 任务栏 / 托盘 / 窗口都显示应用图标。

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app.rc");

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let assets = manifest.join("assets");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let obj = out.join("app_res.o");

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
    println!("cargo:warning=windres 不可用，跳过应用图标资源");
}
