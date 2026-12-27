//! tosvg — 监听 Windows 剪切板，把复制的 CAD 图形自动转换为 SVG 并写回剪切板。
//!
//! 支持两种复制来源：
//! - CADCraft / 看图软件等复制的 ASCII DXF 文本；
//! - AutoCAD 原生 `Ctrl+C` 复制的 OLE 对象（经 accoreconsole.exe 从临时 DWG 导出 DXF）。
//!
//! 用法见 `--help`。无参数或 `--daemon` 时作为后台进程常驻运行。

mod autocad;
mod clip;
mod dxf;
mod raster;
mod render;
mod settings;
mod tray;

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_SZ,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject,
};
use windows_sys::Win32::System::Console::GetConsoleWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MUTEX_NAME: &str = "Local\\tosvg_watcher_mutex";
const EVENT_NAME: &str = "Local\\tosvg_stop_event";

// ---------------------------------------------------------------------------
// Paths / time / logging
// ---------------------------------------------------------------------------

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn data_dir() -> PathBuf {
    if let Ok(lad) = std::env::var("LOCALAPPDATA") {
        if !lad.is_empty() {
            return PathBuf::from(lad).join("tosvg");
        }
    }
    std::env::temp_dir().join("tosvg")
}

fn out_dir() -> PathBuf {
    settings::get().out_dir
}

fn log_path() -> PathBuf {
    data_dir().join("tosvg.log")
}

fn ensure_dirs() {
    let _ = fs::create_dir_all(out_dir());
}

fn utc_now() -> (i32, u32, u32, u32, u32, u32) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (hh, mm, ss) = ((rem / 3600) as u32, ((rem % 3600) / 60) as u32, (rem % 60) as u32);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as i64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y } as i32;
    (y, m, d, hh, mm, ss)
}

fn stamp_compact() -> String {
    let (y, m, d, hh, mm, ss) = utc_now();
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", y, m, d, hh, mm, ss)
}

fn stamp_pretty() -> String {
    let (y, m, d, hh, mm, ss) = utc_now();
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}Z", y, m, d, hh, mm, ss)
}

fn log_line(msg: &str, verbose: bool) {
    let _ = fs::create_dir_all(data_dir());
    let lp = log_path();
    let mut has_content = false;
    if let Ok(md) = fs::metadata(&lp) {
        has_content = md.len() > 0;
        if md.len() > 2 * 1024 * 1024 {
            let _ = fs::remove_file(&lp);
            has_content = false;
        }
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&lp) {
        if !has_content {
            let _ = f.write_all(&[0xEF, 0xBB, 0xBF]); // UTF-8 BOM for Notepad / older tools
        }
        let _ = writeln!(f, "[{}] {}", stamp_pretty(), msg);
    }
    if verbose {
        eprintln!("[{}] {}", stamp_pretty(), msg);
    }
}

// ---------------------------------------------------------------------------
// Conversion pipeline
// ---------------------------------------------------------------------------

struct Converted {
    svg: String,
    entities: usize,
    elapsed: Duration,
}

/// 一次转换的内容来源。
enum Source {
    /// ASCII DXF 文本（CADCraft 等软件复制，或从 DWG 导出的 DXF）
    Dxf(String),
    /// AutoCAD 原生复制：OLE 对象里指向本次复制生成的临时 DWG
    AutoCadDwg(PathBuf),
}

/// 读取当前剪切板里可转换的内容；普通文本 / 图片返回 None。
fn read_clip_source() -> Option<Source> {
    match clip::read_snapshot() {
        clip::ClipSnapshot::Dxf(t) => Some(Source::Dxf(t)),
        clip::ClipSnapshot::AutoCadDwg(p) => Some(Source::AutoCadDwg(p)),
        clip::ClipSnapshot::Other => None,
    }
}

struct Conversion {
    path: PathBuf,
    entities: usize,
    svg_len: usize,
    elapsed: Duration,
    /// "DXF" 或 "AutoCAD 图形"
    label: &'static str,
    /// 仅 AutoCAD 来源：dwg → dxf 的耗时
    dwg_time: Option<Duration>,
    /// 剪切板位图尺寸（设置里关闭位图时为 None）
    raster: Option<(u32, u32)>,
}

impl Conversion {
    fn summary(&self) -> String {
        let extra = self
            .dwg_time
            .map(|d| format!("（其中 AutoCAD 导出 DXF 用时 {:?}）", d))
            .unwrap_or_default();
        let bmp = self
            .raster
            .map(|(w, h)| format!("，位图 {}x{}", w, h))
            .unwrap_or_default();
        format!(
            "{} -> SVG 完成：{} 个实体，{} 字节，用时 {:?}{}{}，文件 {}",
            self.label,
            self.entities,
            self.svg_len,
            self.elapsed,
            extra,
            bmp,
            self.path.display()
        )
    }
}

/// 把来源（DXF 文本或 AutoCAD 复制的图形）转成 SVG、保存并写回剪切板。
/// `seq_guard` 有值时会在写回前核对剪切板序列号，防止覆盖转换期间用户新复制的内容。
fn convert_source(
    src: Source,
    verbose: bool,
    seq_guard: Option<u32>,
) -> Result<Conversion, String> {
    let t0 = Instant::now();
    let (text, label, dwg_time) = match src {
        Source::Dxf(t) => (t, "DXF", None),
        Source::AutoCadDwg(p) => {
            log_line(
                &format!("检测到 AutoCAD 复制的图形，临时 DWG：{}", p.display()),
                verbose,
            );
            let td = Instant::now();
            let t = autocad::dwg_to_dxf(&p, verbose)?;
            let el = td.elapsed();
            log_line(
                &format!(
                    "AutoCAD 图形已导出 DXF：{} 字符，用时 {:?}",
                    t.chars().count(),
                    el
                ),
                verbose,
            );
            (t, "AutoCAD 图形", Some(el))
        }
    };
    let c = convert_text(&text)?;
    let path = save_svg(&c.svg).map_err(|e| format!("保存 SVG 失败：{}", e))?;
    let (ras, drop_path) = prepare_payload(&c.svg, &path, verbose);
    let raster = ras.as_ref().map(|r| (r.width, r.height));
    if let Some(seq) = seq_guard {
        if clip::seq_number() != seq {
            return Err("转换期间剪切板已变化，放弃写回".into());
        }
    }
    clip::write_all(&c.svg, ras.as_ref(), &drop_path)?;
    remember_dxf(&text);
    Ok(Conversion {
        path,
        entities: c.entities,
        svg_len: c.svg.len(),
        elapsed: t0.elapsed(),
        label,
        dwg_time,
        raster,
    })
}

fn convert_text(text: &str) -> Result<Converted, String> {
    let t0 = Instant::now();
    let d = dxf::parse(text)?;
    let entities = d.entities.len();
    let s = settings::get();
    let svg = render::dxf_to_svg(
        &d,
        render::RenderOptions {
            keep_lineweight: s.keep_lineweight,
            keep_colors: s.keep_colors,
        },
    );
    if svg.len() < 100 {
        return Err("转换结果为空".into());
    }
    Ok(Converted {
        svg,
        entities,
        elapsed: t0.elapsed(),
    })
}

fn save_svg(svg: &str) -> std::io::Result<PathBuf> {
    ensure_dirs();
    let dir = out_dir();
    let base = format!("clip-{}", stamp_compact());
    let mut path = dir.join(format!("{}.svg", base));
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("{}-{}.svg", base, n));
        n += 1;
    }
    fs::write(&path, svg.as_bytes())?;
    Ok(path)
}

fn save_png(png: &[u8], svg_path: &Path) -> std::io::Result<PathBuf> {
    let p = svg_path.with_extension("png");
    fs::write(&p, png)?;
    Ok(p)
}

fn cleanup_old(keep: usize) {
    let dir = out_dir();
    for ext in ["svg", "png"] {
        let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
        if let Ok(rd) = fs::read_dir(&dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.extension().and_then(|e| e.to_str()) == Some(ext) {
                    if let Ok(md) = ent.metadata() {
                        files.push((md.modified().unwrap_or(UNIX_EPOCH), p));
                    }
                }
            }
        }
        if files.len() > keep {
            files.sort_by(|a, b| b.0.cmp(&a.0));
            for (_, p) in files.into_iter().skip(keep) {
                let _ = fs::remove_file(p);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Modes
// ---------------------------------------------------------------------------

/// 生成剪切板用的位图预览（PNG + DIB）。失败只记日志、返回 None，仍会写入 SVG 格式。
fn make_raster(svg: &str, width: u32, verbose: bool) -> Option<raster::Raster> {
    match raster::rasterize(svg, width) {
        Ok(r) => Some(r),
        Err(e) => {
            log_line(
                &format!("栅格化 PNG/DIB 失败（{}），本次仅写入 SVG 格式", e),
                verbose,
            );
            None
        }
    }
}

/// 准备写入剪切板所需的全部内容：位图（PNG 另存一份到磁盘，用作 CF_HDROP 图片文件）。
/// 返回 (位图, 文件拖放路径)；位图失败或设置里关掉位图时文件拖放回退到 SVG 文件。
fn prepare_payload(
    svg: &str,
    svg_path: &Path,
    verbose: bool,
) -> (Option<raster::Raster>, PathBuf) {
    let cfg = settings::get();
    if !cfg.clipboard_bitmap {
        cleanup_old(cfg.keep as usize);
        return (None, svg_path.to_path_buf());
    }
    let ras = make_raster(svg, cfg.raster_width, verbose);
    let mut drop = svg_path.to_path_buf();
    if let Some(r) = &ras {
        match save_png(&r.png, svg_path) {
            Ok(p) => drop = p,
            Err(e) => log_line(
                &format!("保存 PNG 失败（{}），文件拖放改用 SVG 文件", e),
                verbose,
            ),
        }
    }
    cleanup_old(cfg.keep as usize);
    (ras, drop)
}

/// 上一次成功转换的 DXF 源文本（内存 + `last.dxf`），供「重新转换上次的图形」使用。
static LAST_DXF: Mutex<Option<String>> = Mutex::new(None);

fn last_dxf_path() -> PathBuf {
    data_dir().join("last.dxf")
}

fn remember_dxf(text: &str) {
    if let Ok(mut g) = LAST_DXF.lock() {
        *g = Some(text.to_string());
    }
    let p = last_dxf_path();
    let tmp = p.with_extension("dxf.tmp");
    if fs::write(&tmp, text.as_bytes()).is_ok() {
        let _ = fs::rename(&tmp, &p);
    }
}

fn load_last_dxf() -> Option<String> {
    if let Ok(g) = LAST_DXF.lock() {
        if let Some(t) = g.as_ref() {
            return Some(t.clone());
        }
    }
    let t = fs::read_to_string(last_dxf_path()).ok()?;
    if !dxf::is_dxf_text(&t) {
        return None;
    }
    if let Ok(mut g) = LAST_DXF.lock() {
        *g = Some(t.clone());
    }
    Some(t)
}

/// 弹出前台信息框（托盘菜单里需要明确反馈的场合用，比气泡通知更可靠）。
pub(crate) fn info_box(text: &str, title: &str) {
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MessageBoxW, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND,
        };
        let t = wide(title);
        let m = wide(text);
        MessageBoxW(
            std::ptr::null_mut(),
            m.as_ptr(),
            t.as_ptr(),
            MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
        );
    }
}

/// `--once`: 立即转换当前剪切板里的 DXF 文本或 AutoCAD 复制的图形，并写回 SVG。
fn cmd_once(verbose: bool) -> i32 {
    let src = match read_clip_source() {
        Some(s) => s,
        None => {
            eprintln!("当前剪切板里没有可转换的 DXF 文本或 AutoCAD 图形。");
            return 1;
        }
    };
    match convert_source(src, verbose, None) {
        Ok(c) => {
            let msg = c.summary();
            log_line(&msg, verbose);
            println!("{}", msg);
            println!(
                "剪切板已写入：PNG + CF_DIB 位图、image/svg+xml、图片文件；SVG 保存到：{}",
                c.path.display()
            );
            0
        }
        Err(e) => {
            eprintln!("转换失败：{}", e);
            1
        }
    }
}

fn cmd_convert(input: &str, output: Option<&str>) -> i32 {
    let in_path = Path::new(input);
    let is_dwg = in_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("dwg"))
        .unwrap_or(false);
    let text = if is_dwg {
        match autocad::dwg_to_dxf(in_path, false) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("DWG 转 DXF 失败：{}", e);
                return 1;
            }
        }
    } else {
        let bytes = match fs::read(input) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("无法读取输入文件 {}：{}", input, e);
                return 1;
            }
        };
        let text = String::from_utf8_lossy(&bytes).to_string();
        if !dxf::is_dxf_text(&text) {
            eprintln!("输入文件 {} 看起来不是 ASCII DXF 文本，也不是 DWG 文件。", input);
            return 1;
        }
        text
    };
    match convert_text(&text) {
        Ok(c) => {
            let out_path = match output {
                Some(p) => PathBuf::from(p),
                None => Path::new(input).with_extension("svg"),
            };
            if let Some(parent) = out_path.parent() {
                if !parent.as_os_str().is_empty() {
                    let _ = fs::create_dir_all(parent);
                }
            }
            if let Err(e) = fs::write(&out_path, c.svg.as_bytes()) {
                eprintln!("写入 {} 失败：{}", out_path.display(), e);
                return 1;
            }
            println!(
                "已转换：{}（{} 个实体）-> {}（{} 字节，用时 {:?}）",
                input,
                c.entities,
                out_path.display(),
                c.svg.len(),
                c.elapsed
            );
            0
        }
        Err(e) => {
            eprintln!("转换失败：{}", e);
            1
        }
    }
}

fn run_daemon(verbose: bool) {
    ensure_dirs();
    unsafe {
        let mtx = CreateMutexW(std::ptr::null(), 1, wide(MUTEX_NAME).as_ptr());
        if mtx.is_null() {
            log_line("创建互斥体失败，退出", verbose);
            return;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            log_line("已有实例在后台运行，本次启动忽略", verbose);
            CloseHandle(mtx);
            return;
        }
        if !verbose {
            let hwnd = GetConsoleWindow();
            if !hwnd.is_null() {
                ShowWindow(hwnd, 0); // SW_HIDE
            }
        }
        let ev = CreateEventW(std::ptr::null(), 0, 0, wide(EVENT_NAME).as_ptr());
        let cfg = settings::get();
        log_line(
            &format!(
                "后台监听已启动（pid {}），输出目录 {}，位图宽度 {} px，保留 {} 份，剪切板位图 {}",
                std::process::id(),
                cfg.out_dir.display(),
                cfg.raster_width,
                cfg.keep,
                if cfg.clipboard_bitmap { "开" } else { "关" }
            ),
            verbose,
        );
        let ev_raw = ev as isize;
        // 托盘模式：消息循环在当前（主）线程，监听逻辑在后台线程。
        // 托盘窗口创建失败时回退为无界面轮询。
        let with_tray = tray::run(ev_raw, move || watch_loop(ev_raw, verbose));
        if !with_tray {
            log_line("创建托盘窗口失败，回退为无界面后台模式", verbose);
            watch_loop(ev_raw, verbose);
        }
        if !ev.is_null() {
            CloseHandle(ev);
        }
        CloseHandle(mtx);
    }
}

/// 后台监听线程主体：每 200 ms 检查一次剪切板序列号，发现 DXF 文本或 AutoCAD 复制的图形
/// 就转成 SVG 并写回。收到停止事件（`--stop` 或托盘「退出」）后退出循环并通知托盘窗口销毁。
fn watch_loop(stop_event: isize, verbose: bool) {
    let ev = stop_event as HANDLE;
    let mut last_seq = clip::seq_number();
    loop {
        if !ev.is_null() && unsafe { WaitForSingleObject(ev, 0) } == 0 {
            log_line("收到停止信号，后台监听退出", verbose);
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
        let seq = clip::seq_number();
        if seq == last_seq {
            continue;
        }
        last_seq = seq;
        if tray::is_paused() {
            continue;
        }
        if !tray::try_busy() {
            continue; // 托盘手动转换正在进行
        }
        let src = match read_clip_source() {
            Some(s) => s,
            None => {
                tray::clear_busy();
                continue;
            }
        };
        let res = convert_source(src, verbose, Some(seq));
        tray::clear_busy();
        match res {
            Ok(c) => {
                last_seq = clip::seq_number();
                log_line(&c.summary(), verbose);
                tray::notify_info(
                    "tosvg · 图形已转为 SVG",
                    &format!(
                        "{} 个实体，{} 字节，用时 {:?}\n已写入剪贴板：{}",
                        c.entities,
                        c.svg_len,
                        c.elapsed,
                        c.path.display()
                    ),
                    false,
                );
            }
            Err(e) => {
                // 不更新 last_seq：若失败原因是转换期间剪切板又变了，下一轮会继续处理新内容
                log_line(&format!("处理剪切板内容失败：{}", e), verbose);
                tray::notify_info("tosvg · 转换失败", &e, true);
            }
        }
    }
    // 通知主线程的消息循环退出窗口（托盘「退出」与 --stop 都走这里/或直接走这里）
    tray::post_quit();
}

/// 托盘「立即转换当前剪贴板」：DXF 文本或 AutoCAD 复制的图形都能转；否则弹窗说明原因。
pub(crate) fn tray_convert_now() {
    run_manual_convert("托盘手动转换", || {
        let src = read_clip_source().ok_or_else(|| "NO_CLIP".to_string())?;
        convert_source(src, false, None)
    });
}

/// 托盘「重新转换上次的图形」：用上一次成功转换的 DXF 原文，按当前输出设置重新生成。
pub(crate) fn tray_convert_last() {
    run_manual_convert("重新转换上次的图形", || {
        let text = load_last_dxf().ok_or_else(|| "NO_LAST".to_string())?;
        convert_source(Source::Dxf(text), false, None)
    });
}

fn run_manual_convert<F>(tag: &str, job: F)
where
    F: FnOnce() -> Result<Conversion, String>,
{
    if !tray::try_busy() {
        info_box("正在转换上一次的图形，请稍候再试。", "tosvg");
        return;
    }
    let res = job();
    tray::clear_busy();
    match res {
        Ok(c) => {
            log_line(&format!("{}：{}", tag, c.summary()), false);
            tray::notify_info(
                "tosvg · 转换完成",
                &format!(
                    "{} 个实体，用时 {:?}\n已写入剪贴板：{}",
                    c.entities,
                    c.elapsed,
                    c.path.display()
                ),
                false,
            );
        }
        Err(e) if e == "NO_CLIP" => {
            log_line(&format!("{}：当前剪切板里没有可转换的图形", tag), false);
            info_box(
                "当前剪切板里没有可转换的内容。\n\n                 剪贴板里可能是普通文本、图片或已经转换后的结果；\n                 若是 AutoCAD 里复制的图形，请确认 AutoCAD 安装完整（需要 accoreconsole.exe）。\n                 若要重新输出上一次的图形，请用右键菜单「重新转换上次的图形」，\n                 或回到 AutoCAD 重新复制图形。",
                "tosvg · 无法转换当前剪贴板",
            );
        }
        Err(e) if e == "NO_LAST" => {
            log_line(&format!("{}：还没有上次的图形", tag), false);
            info_box(
                "还没有可以重新转换的图形。\n\n请先到 AutoCAD 里复制一份图形，转换一次之后就能在这里重新输出。",
                "tosvg · 没有上次的图形",
            );
        }
        Err(e) => {
            log_line(&format!("{}失败：{}", tag, e), false);
            info_box(&format!("转换失败：\n{}", e), "tosvg · 转换失败");
        }
    }
}

fn cmd_stop() -> i32 {
    unsafe {
        let h = OpenEventW(0x0002 /* EVENT_MODIFY_STATE */, 0, wide(EVENT_NAME).as_ptr());
        if h.is_null() {
            println!("后台进程未在运行。");
            return 0;
        }
        SetEvent(h);
        CloseHandle(h);
        println!("已通知后台进程退出。");
        0
    }
}

fn autostart_set() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let cmd = format!("\"{}\" --daemon", exe.to_string_lossy());
    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        let sub = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        let r = RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_SET_VALUE, &mut hkey);
        if r != 0 {
            return Err(format!("打开注册表键失败（错误码 {}）", r));
        }
        let val = wide(&cmd);
        let name = wide("tosvg");
        let r = RegSetValueExW(
            hkey,
            name.as_ptr(),
            0,
            REG_SZ,
            val.as_ptr() as *const u8,
            (val.len() * 2) as u32,
        );
        RegCloseKey(hkey);
        if r != 0 {
            return Err(format!("写入注册表失败（错误码 {}）", r));
        }
    }
    Ok(())
}

fn autostart_unset() -> Result<(), String> {
    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        let sub = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        let r = RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_SET_VALUE, &mut hkey);
        if r != 0 {
            return Err(format!("打开注册表键失败（错误码 {}）", r));
        }
        let name = wide("tosvg");
        let r = RegDeleteValueW(hkey, name.as_ptr());
        RegCloseKey(hkey);
        if r != 0 && r != 2 {
            return Err(format!("删除注册表值失败（错误码 {}）", r));
        }
    }
    Ok(())
}

fn spawn_daemon() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(exe)
        .arg("--daemon")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn print_help() {
    println!(
        r#"tosvg — 把复制到剪切板的 CAD 图形自动转换为 SVG

支持两种复制方式：
  · CADCraft / 看图软件等复制出的 ASCII DXF 文本；
  · AutoCAD 原生 Ctrl+C 复制出的 OLE 对象：自动调用 AutoCAD 自带的
    accoreconsole.exe 把临时 DWG 导出为 DXF 再转换（需本机安装 AutoCAD 2013+）。

用法：
  tosvg                       后台常驻监听（等同于 --daemon），右下角显示托盘图标
  tosvg --daemon [--verbose]  后台监听剪切板；检测到 DXF 文本或 AutoCAD 图形时
                              自动转换为 SVG 并写回剪切板
  tosvg --once                立即转换当前剪切板（DXF 文本或 AutoCAD 图形，测试用）
  tosvg --convert <in.dxf|in.dwg> [-o out.svg]
                              转换本地 DXF 或 DWG 文件为 SVG（不经过剪切板）
  tosvg --stop                停止正在运行的后台监听进程（托盘图标随之消失，进程退出）
  tosvg --install             开机自启动：写入 HKCU\...\Run 并立即启动后台监听
  tosvg --uninstall           取消开机自启动
  tosvg --help / --version

托盘图标（任务栏右下角通知区域，若没直接显示请点「^」展开）：
  左键单击   立即转换当前剪贴板里的 DXF / AutoCAD 图形
  右键菜单   立即转换当前剪贴板 / 重新转换上次的图形 / 打开输出目录 /
             输出设置… / 查看日志 / 暂停监听 / 退出（结束进程）
             菜单里的暂停项带勾表示当前处于暂停状态
  鼠标悬停   显示监听状态；转换完成或失败时弹出气泡提示

输出设置（托盘右键 →「输出设置…」，也可直接编辑 %LOCALAPPDATA%\tosvg\config.ini）：
  输出目录       转换出的 svg / png 保存位置（默认 %LOCALAPPDATA%\tosvg\out）
  位图宽度       剪切板位图长边像素数（默认 2400，约 100 DPI；按需开启位图时生效）
  保留文件       输出目录中 svg / png 各自保留最近多少份（默认 60）
  剪切板位图     是否写入 PNG + CF_DIB 位图（默认关，只写矢量 image/svg+xml 与文件；
                 开启后 WPS / Word 等可按图片粘贴）
  保留图纸粗线   是否按原线宽显示粗线（默认关，所有线条统一细线）
  保留图层颜色   是否按图纸颜色显示（默认关，全部显示为黑色）
  另可直接在 config.ini 写 accoreconsole=<路径>（或设环境变量 TOSVG_ACCORE）
  指定 AutoCAD 核心控制台；留空时自动在 Program Files\Autodesk\AutoCAD * 中查找。

转换结果写入剪切板（不会写入纯文本，避免 WPS 等贴出一大段 SVG 代码）：
  1) image/svg+xml 自定义格式（SVG 源码，矢量，交给支持 SVG 的程序）；
  2) 同时保存为 %LOCALAPPDATA%\tosvg\out\clip-<UTC时间>.svg，并以「文件」形式放在剪切板；
  3) 若在输出设置里勾选了「写入剪切板位图」（默认关）：额外写 PNG 自定义格式 + CF_DIB 位图
     （白底栅格图，宽 2400 px）并另存同名 .png，文件形式改为 PNG，供 WPS / Word 按图片粘贴。

日志：%LOCALAPPDATA%\tosvg\tosvg.log"#
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        run_daemon(false);
        return;
    }
    let mut verbose = false;
    let mut i = 0usize;
    let mut mode: Option<&str> = None;
    let mut input: Option<String> = None;
    let mut output: Option<String> = None;
    while i < args.len() {
        match args[i].as_str() {
            "--verbose" | "-v" => verbose = true,
            "--daemon" | "--watch" | "--bg" => mode = Some("daemon"),
            "--once" => mode = Some("once"),
            "--stop" => mode = Some("stop"),
            "--install" => mode = Some("install"),
            "--uninstall" => mode = Some("uninstall"),
            "--convert" => {
                mode = Some("convert");
                i += 1;
                if i >= args.len() {
                    eprintln!("--convert 需要一个输入文件参数");
                    std::process::exit(2);
                }
                input = Some(args[i].clone());
            }
            "-o" | "--output" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("-o 需要一个输出文件参数");
                    std::process::exit(2);
                }
                output = Some(args[i].clone());
            }
            "--help" | "-h" => {
                print_help();
                return;
            }
            "--version" | "-V" => {
                println!("tosvg {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            other => {
                eprintln!("未知参数：{}\n", other);
                print_help();
                std::process::exit(2);
            }
        }
        i += 1;
    }
    let code = match mode {
        None | Some("daemon") => {
            run_daemon(verbose);
            0
        }
        Some("once") => cmd_once(verbose),
        Some("stop") => cmd_stop(),
        Some("convert") => cmd_convert(input.as_deref().unwrap_or(""), output.as_deref()),
        Some("install") => {
            match autostart_set() {
                Ok(()) => println!(
                    "已设置开机自启动（HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run\\tosvg）。"
                ),
                Err(e) => {
                    eprintln!("设置开机自启动失败：{}", e);
                    std::process::exit(1);
                }
            }
            match spawn_daemon() {
                Ok(()) => println!("后台监听已启动（无窗口运行），日志见 {}", log_path().display()),
                Err(e) => eprintln!("启动后台监听失败：{}", e),
            }
            0
        }
        Some("uninstall") => {
            match autostart_unset() {
                Ok(()) => println!("已取消开机自启动。"),
                Err(e) => eprintln!("取消开机自启动失败：{}", e),
            }
            0
        }
        _ => 0,
    };
    std::process::exit(code);
}
