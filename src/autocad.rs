//! AutoCAD OLE 复制的支持。
//!
//! 从 AutoCAD 2013 及以后版本里 `Ctrl+C` 复制图形时，剪切板里放的是 OLE 嵌入对象
//! （`Embed Source` / `AutoCAD.r22` 等），不是 DXF 文本，其中 `AutoCAD.rXX` 格式里
//! 以 UTF-16 文本保存了 AutoCAD 为本次复制生成的临时 DWG 路径。
//!
//! 本模块负责拿这个临时 DWG，调用 AutoCAD 自带的命令行内核 `accoreconsole.exe`
//! 导出 ASCII DXF，再交回原有的 DXF → SVG 流程。这样复制方式不同但输出仍是矢量 SVG。

use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// accoreconsole 最长等待时间：正常 2–10 秒，超大图形可能更久。
const EXPORT_TIMEOUT: Duration = Duration::from_secs(120);

/// 查找 AutoCAD 核心控制台 accoreconsole.exe：
/// 1) 环境变量 `TOSVG_ACCORE`；
/// 2) `config.ini` 里的 `accoreconsole=`；
/// 3) `%ProgramFiles%\Autodesk\AutoCAD *\accoreconsole.exe`（多版本取版本号最大者），
///    以及 `%ProgramFiles(x86)%\Autodesk`、`C:\Program Files\Autodesk`。
pub fn find_accoreconsole() -> Option<PathBuf> {
    static CACHE: OnceLock<Option<PathBuf>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            if let Ok(p) = std::env::var("TOSVG_ACCORE") {
                let p = PathBuf::from(p);
                if p.is_file() {
                    return Some(p);
                }
            }
            if let Some(p) = crate::settings::get().accoreconsole {
                if p.is_file() {
                    return Some(p);
                }
            }
            let mut bases: Vec<PathBuf> = Vec::new();
            for var in ["ProgramFiles", "ProgramFiles(x86)"] {
                if let Ok(v) = std::env::var(var) {
                    if !v.is_empty() {
                        bases.push(PathBuf::from(v));
                    }
                }
            }
            bases.push(PathBuf::from(r"C:\Program Files"));
            for base in bases {
                if let Some(p) = scan_autodesk(&base) {
                    return Some(p);
                }
            }
            None
        })
        .clone()
}

fn scan_autodesk(program_files: &Path) -> Option<PathBuf> {
    let autodesk = program_files.join("Autodesk");
    let rd = fs::read_dir(&autodesk).ok()?;
    let mut cands: Vec<(String, PathBuf)> = Vec::new();
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if !name.to_ascii_lowercase().starts_with("autocad") {
            continue;
        }
        let exe = ent.path().join("accoreconsole.exe");
        if exe.is_file() {
            cands.push((name, exe));
        }
    }
    // 目录名形如 "AutoCAD 2018" / "AutoCAD 2025 - 简体中文 (Simplified Chinese)"，倒序取最新
    cands.sort_by(|a, b| b.0.cmp(&a.0));
    cands.into_iter().next().map(|(_, p)| p)
}

fn is_dwg_file(p: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = fs::File::open(p) else {
        return false;
    };
    let mut head = [0u8; 6];
    f.read_exact(&mut head).is_ok() && &head[..4] == b"AC10"
}

/// 选一个纯 ASCII 路径的工作根目录（accoreconsole 的 .scr 脚本按系统 ANSI 码读取，
/// 路径里有中文可能失效）：优先 `%LOCALAPPDATA%\tosvg\dwgwork`，其次 `%TEMP%`、
/// `%PUBLIC%`，都不行时用 8.3 短路径。
fn ascii_work_root() -> Option<PathBuf> {
    let mut bases: Vec<PathBuf> = vec![
        crate::data_dir().join("dwgwork"),
        std::env::temp_dir().join("tosvg_dwgwork"),
    ];
    if let Ok(pubdir) = std::env::var("PUBLIC") {
        if !pubdir.is_empty() {
            bases.push(PathBuf::from(pubdir).join("tosvg_dwgwork"));
        }
    }
    for b in &bases {
        let s = b.to_string_lossy();
        if s.is_ascii() {
            if fs::create_dir_all(b).is_ok() {
                return Some(b.clone());
            }
        }
    }
    for b in &bases {
        if fs::create_dir_all(b).is_err() {
            continue;
        }
        if let Some(sp) = short_path(b) {
            if sp.to_string_lossy().is_ascii() {
                return Some(sp);
            }
        }
    }
    None
}

fn short_path(p: &Path) -> Option<PathBuf> {
    unsafe {
        let w: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let n = GetShortPathNameW(w.as_ptr(), std::ptr::null_mut(), 0);
        if n == 0 {
            return None;
        }
        let mut buf = vec![0u16; n as usize];
        let n2 = GetShortPathNameW(w.as_ptr(), buf.as_mut_ptr(), n);
        if n2 == 0 {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..n2 as usize])))
    }
}

fn fwd(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn unique_work_dir(root: &Path) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    root.join(format!("w{}-{}", std::process::id(), nanos % 1_000_000_000))
}

/// 把 DWG 文件导出为 ASCII DXF 文本。
///
/// 会先把源 DWG 复制到临时工作目录（避免 AutoCAD 正在写临时文件、也避免 accoreconsole
/// 在源目录留下 .bak/.log），再生成脚本运行 `accoreconsole`。
pub fn dwg_to_dxf(dwg: &Path, verbose: bool) -> Result<String, String> {
    if !dwg.is_file() {
        return Err(format!(
            "AutoCAD 的临时图形文件不存在或已被清理：\n{}\n若这是从 AutoCAD 复制的图形，请回到 AutoCAD 重新复制一次；\n若是命令行指定的文件，请检查路径是否正确。",
            dwg.display()
        ));
    }
    if !is_dwg_file(dwg) {
        return Err(format!("不是有效的 DWG 文件：{}", dwg.display()));
    }
    let accore = find_accoreconsole().ok_or_else(|| {
        "未找到 AutoCAD 核心控制台 accoreconsole.exe。\n\n\
         请在 AutoCAD 中确认安装完整，或在 %LOCALAPPDATA%\\tosvg\\config.ini 里加一行\n\
         accoreconsole=完整路径，或设置环境变量 TOSVG_ACCORE。"
            .to_string()
    })?;
    let root = ascii_work_root()
        .ok_or_else(|| "找不到纯英文的临时目录，无法调用 accoreconsole。".to_string())?;
    let work = unique_work_dir(&root);
    fs::create_dir_all(&work).map_err(|e| format!("创建临时目录失败：{}", e))?;

    let res = (|| -> Result<String, String> {
        let work_dwg = work.join("in.dwg");
        let work_dxf = work.join("out.dxf");
        let scr = work.join("export.scr");

        // AutoCAD 可能还在写临时 DWG，复制失败时重试几次
        let mut last_err = String::new();
        for _ in 0..10 {
            match fs::copy(dwg, &work_dwg) {
                Ok(n) if n > 0 => {
                    last_err.clear();
                    break;
                }
                Ok(_) => last_err = "复制得到 0 字节".into(),
                Err(e) => last_err = e.to_string(),
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        if !last_err.is_empty() {
            return Err(format!("读取 AutoCAD 临时 DWG 失败：{}", last_err));
        }

        // 脚本内容只用 ASCII；路径统一用正斜杠（AutoCAD 会自己转换）
        let script = format!(
            "(setvar \"FILEDIA\" 0)\r\n(command \"_.DXFOUT\" \"{}\" \"16\")\r\nQUIT\r\n",
            fwd(&work_dxf)
        );
        if !script.is_ascii() {
            return Err("临时目录路径含非 ASCII 字符，无法生成 accoreconsole 脚本。".into());
        }
        fs::write(&scr, script.as_bytes()).map_err(|e| format!("写入脚本失败：{}", e))?;

        if verbose {
            eprintln!(
                "[accoreconsole] {} /i {} /s {}",
                accore.display(),
                fwd(&work_dwg),
                fwd(&scr)
            );
        }
        let t0 = Instant::now();
        let mut child = Command::new(&accore)
            .arg("/i")
            .arg(fwd(&work_dwg))
            .arg("/s")
            .arg(fwd(&scr))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("启动 accoreconsole 失败：{}", e))?;

        let mut timed_out = false;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if t0.elapsed() > EXPORT_TIMEOUT {
                        timed_out = true;
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(60));
                }
                Err(e) => return Err(format!("等待 accoreconsole 失败：{}", e)),
            }
        }
        if timed_out {
            return Err(format!(
                "AutoCAD 导出 DXF 超时（{} 秒），请确认 AutoCAD 能正常打开该图形。",
                EXPORT_TIMEOUT.as_secs()
            ));
        }

        let bytes = fs::read(&work_dxf).map_err(|e| {
            format!(
                "accoreconsole 没有生成 DXF（{}）。该图形可能来自不兼容的 AutoCAD 版本或正在被占用，请回到 AutoCAD 重新复制。",
                e
            )
        })?;
        let text = String::from_utf8_lossy(&bytes).to_string();
        if !crate::dxf::is_dxf_text(&text) {
            return Err("accoreconsole 输出的文件不是有效的 ASCII DXF。".into());
        }
        Ok(text)
    })();

    let _ = fs::remove_dir_all(&work);
    res
}
