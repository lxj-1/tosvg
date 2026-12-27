//! tosvg 安装 / 卸载程序（单文件，内嵌 tosvg.exe）。
//!
//! 用法：
//!   tosvg-Setup-<ver>.exe                     图形安装向导（默认装到当前用户目录，无需管理员权限）
//!   tosvg-Setup-<ver>.exe --silent            静默安装（默认选项：自启、桌面与开始菜单快捷方式、安装后运行）
//!   tosvg-Setup-<ver>.exe --silent --dir=DIR  静默安装到指定目录
//!   unins.exe --uninstall [--silent]          卸载（安装时会把安装程序自身复制为 unins.exe）

#![windows_subsystem = "windows"]

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, UpdateWindow, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, FW_NORMAL, FW_SEMIBOLD, OUT_DEFAULT_PRECIS,
};
use windows_sys::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegCreateKeyExW, RegDeleteKeyW, RegDeleteValueW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, KEY_WRITE, REG_DWORD, REG_SZ,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows_sys::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetDlgItem, GetMessageW, GetSystemMetrics, GetWindowTextLengthW, GetWindowTextW,
    IsDialogMessageW, IsWindow, LoadCursorW, LoadIconW, MessageBoxW, PostQuitMessage,
    RegisterClassExW, SendMessageW, SetWindowTextW, ShowWindow, TranslateMessage, IDC_ARROW,
    MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO, SM_CXSCREEN, SM_CYSCREEN,
    SW_SHOW, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_SETFONT, WNDCLASSEXW,
};

const APP_NAME: &str = "tosvg";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const PAYLOAD: &[u8] = include_bytes!("../payload/tosvg.exe");
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const UNINSTALL_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\tosvg";

const ID_INSTALL: usize = 1;
const ID_CANCEL: usize = 2;
const ID_EDIT_DIR: usize = 101;
const ID_BROWSE: usize = 103;
const ID_CHK_AUTOSTART: usize = 104;
const ID_CHK_DESKTOP: usize = 105;
const ID_CHK_STARTMENU: usize = 106;
const ID_CHK_LAUNCH: usize = 107;
const ID_STATUS: usize = 108;

const BN_CLICKED: u32 = 0;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const BST_CHECKED: usize = 1;

const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const WS_BORDER: u32 = 0x0080_0000;
const WS_CLIPCHILDREN: u32 = 0x0200_0000;
const ES_AUTOHSCROLL: u32 = 0x0080;
const BS_PUSHBUTTON: u32 = 0x0000;
const BS_DEFPUSHBUTTON: u32 = 0x0001;
const BS_AUTOCHECKBOX: u32 = 0x0003;

const CLS: &str = "TosvgSetupWindow";
const TITLE: &str = "tosvg 安装";
const IDYES: i32 = 6;

static DLG_HWND: AtomicIsize = AtomicIsize::new(0);
static FONT_UI: AtomicIsize = AtomicIsize::new(0);
static FONT_TITLE: AtomicIsize = AtomicIsize::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------------------
// 路径 / 日志 / 进程
// ---------------------------------------------------------------------------

fn local_app_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

fn default_install_dir() -> PathBuf {
    local_app_data().join("Programs").join("tosvg")
}

fn append_log(msg: &str) {
    let dir = local_app_data().join("tosvg");
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("setup.log");
    let line = format!("[安装程序] {}\r\n", msg);
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        use std::io::Write as _;
        let _ = f.write_all(line.as_bytes());
    }
}

fn write_file_retry(path: &Path, data: &[u8]) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..25 {
        match fs::write(path, data) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = e.to_string();
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    }
    Err(format!("写入 {} 失败：{}（可能仍有 tosvg 进程占用该文件）", path.display(), last))
}

fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn powershell(script: &str) -> bool {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let ps = PathBuf::from(&root).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    let program = if ps.is_file() {
        ps
    } else {
        PathBuf::from("powershell.exe")
    };
    Command::new(program)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn create_shortcut(folder_kind: &str, exe: &Path) -> bool {
    let target = exe.to_string_lossy().to_string();
    let workdir = exe
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let icon = format!("{},0", target);
    let script = format!(
        "$ws = New-Object -ComObject WScript.Shell; $lnk = Join-Path ([Environment]::GetFolderPath('{kind}')) 'tosvg.lnk'; $s = $ws.CreateShortcut($lnk); $s.TargetPath = {target}; $s.WorkingDirectory = {workdir}; $s.IconLocation = {icon}; $s.Description = 'tosvg - CAD clipboard to SVG'; $s.Save()",
        kind = folder_kind,
        target = ps_quote(&target),
        workdir = ps_quote(&workdir),
        icon = ps_quote(&icon),
    );
    powershell(&script)
}

fn remove_shortcuts() {
    let script = "$d=[Environment]::GetFolderPath('Desktop'); $p=[Environment]::GetFolderPath('Programs'); foreach($f in @((Join-Path $d 'tosvg.lnk'),(Join-Path $p 'tosvg.lnk'))){ if(Test-Path -LiteralPath $f){ Remove-Item -LiteralPath $f -Force -ErrorAction SilentlyContinue } }";
    powershell(script);
}

// ---------------------------------------------------------------------------
// 注册表
// ---------------------------------------------------------------------------

fn reg_create(sub: &str) -> Result<HKEY, String> {
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        let sub_w = wide(sub);
        let r = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            sub_w.as_ptr(),
            0,
            ptr::null_mut(),
            0,
            KEY_WRITE,
            ptr::null(),
            &mut hkey,
            ptr::null_mut(),
        );
        if r != 0 {
            return Err(format!("打开注册表键失败（错误码 {}）", r));
        }
        Ok(hkey)
    }
}

fn reg_set_str(sub: &str, name: &str, value: &str) -> Result<(), String> {
    let hkey = reg_create(sub)?;
    unsafe {
        let name_w = wide(name);
        let val_w = wide(value);
        let r = RegSetValueExW(
            hkey,
            name_w.as_ptr(),
            0,
            REG_SZ,
            val_w.as_ptr() as *const u8,
            (val_w.len() * 2) as u32,
        );
        RegCloseKey(hkey);
        if r != 0 {
            return Err(format!("写入注册表值 {} 失败（错误码 {}）", name, r));
        }
    }
    Ok(())
}

fn reg_set_dword(sub: &str, name: &str, value: u32) -> Result<(), String> {
    let hkey = reg_create(sub)?;
    unsafe {
        let name_w = wide(name);
        let r = RegSetValueExW(
            hkey,
            name_w.as_ptr(),
            0,
            REG_DWORD,
            &value as *const u32 as *const u8,
            4,
        );
        RegCloseKey(hkey);
        if r != 0 {
            return Err(format!("写入注册表值 {} 失败（错误码 {}）", name, r));
        }
    }
    Ok(())
}

fn reg_delete_value(sub: &str, name: &str) {
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        let sub_w = wide(sub);
        if RegOpenKeyExW(HKEY_CURRENT_USER, sub_w.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) == 0 {
            let name_w = wide(name);
            RegDeleteValueW(hkey, name_w.as_ptr());
            RegCloseKey(hkey);
        }
    }
}

fn reg_delete_key(sub: &str) {
    unsafe {
        let sub_w = wide(sub);
        RegDeleteKeyW(HKEY_CURRENT_USER, sub_w.as_ptr());
    }
}

// ---------------------------------------------------------------------------
// 安装 / 卸载核心
// ---------------------------------------------------------------------------

fn install_to(
    dir: &Path,
    autostart: bool,
    desktop: bool,
    startmenu: bool,
    launch: bool,
) -> Result<(), String> {
    let exe = dir.join("tosvg.exe");
    let unins = dir.join("unins.exe");

    // 1) 停掉旧的后台监听（若存在），等它释放文件
    if exe.is_file() {
        let _ = Command::new(&exe)
            .arg("--stop")
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        std::thread::sleep(Duration::from_millis(600));
    }

    // 2) 创建目录并写入程序与卸载器
    fs::create_dir_all(dir).map_err(|e| format!("无法创建安装目录 {}：{}", dir.display(), e))?;
    write_file_retry(&exe, PAYLOAD)?;
    let me = std::env::current_exe().map_err(|e| format!("无法定位安装程序：{}", e))?;
    if me != unins {
        let self_bytes = fs::read(&me).map_err(|e| format!("读取安装程序失败：{}", e))?;
        write_file_retry(&unins, &self_bytes)?;
    }

    // 3) 通知可能仍在运行的后台监听退出（无论它装在哪里，命名事件是全局的）
    let _ = Command::new(&exe)
        .arg("--stop")
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    std::thread::sleep(Duration::from_millis(600));

    // 4) 快捷方式
    if desktop {
        create_shortcut("Desktop", &exe);
    }
    if startmenu {
        create_shortcut("Programs", &exe);
    }

    // 5) 开机自启 / 立即运行
    if autostart {
        let _ = Command::new(&exe)
            .arg("--install")
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    } else {
        let _ = Command::new(&exe)
            .arg("--uninstall")
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        if launch {
            Command::new(&exe)
                .arg("--daemon")
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("启动 tosvg 失败：{}", e))?;
        }
    }

    // 6) 控制面板「应用和功能」里的卸载信息
    let exe_s = exe.to_string_lossy().to_string();
    let dir_s = dir.to_string_lossy().to_string();
    let unins_s = unins.to_string_lossy().to_string();
    reg_set_str(UNINSTALL_KEY, "DisplayName", APP_NAME)?;
    reg_set_str(UNINSTALL_KEY, "DisplayVersion", APP_VERSION)?;
    reg_set_str(UNINSTALL_KEY, "Publisher", APP_NAME)?;
    reg_set_str(UNINSTALL_KEY, "DisplayIcon", &format!("{},0", exe_s))?;
    reg_set_str(UNINSTALL_KEY, "InstallLocation", &dir_s)?;
    reg_set_str(UNINSTALL_KEY, "UninstallString", &format!("\"{}\" --uninstall", unins_s))?;
    reg_set_str(UNINSTALL_KEY, "QuietUninstallString", &format!("\"{}\" --uninstall --silent", unins_s))?;
    let _ = reg_set_dword(UNINSTALL_KEY, "NoModify", 1);
    let _ = reg_set_dword(UNINSTALL_KEY, "NoRepair", 1);
    let total = PAYLOAD.len() + fs::metadata(&me).map(|m| m.len() as usize).unwrap_or(0);
    let _ = reg_set_dword(UNINSTALL_KEY, "EstimatedSize", (total / 1024) as u32);

    append_log(&format!(
        "安装完成：{}（自启 {}，桌面 {}，开始菜单 {}，立即运行 {}）",
        dir.display(),
        autostart,
        desktop,
        startmenu,
        launch
    ));
    Ok(())
}

fn uninstall_cleanup(dir: &Path) {
    let exe = dir.join("tosvg.exe");
    if exe.is_file() {
        let _ = Command::new(&exe)
            .arg("--stop")
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        std::thread::sleep(Duration::from_millis(600));
    }
    reg_delete_value(RUN_KEY, "tosvg");
    remove_shortcuts();
    reg_delete_key(UNINSTALL_KEY);
    append_log(&format!("开始卸载：{}", dir.display()));
}

fn schedule_remove_dir(dir: &Path) {
    let dir_s = dir.to_string_lossy().replace('"', "");
    // 等本进程退出后再删整个安装目录；删不掉时间隔重试一次
    let cmdline = format!(
        "ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{d}\" & ping -n 2 127.0.0.1 >nul & rmdir /s /q \"{d}\"",
        d = dir_s
    );
    let _ = Command::new("cmd")
        .arg("/C")
        .raw_arg(&cmdline)
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

// ---------------------------------------------------------------------------
// 图形界面
// ---------------------------------------------------------------------------

unsafe fn ctrl(hwnd: HWND, id: usize) -> Option<HWND> {
    let h = GetDlgItem(hwnd, id as i32);
    if h.is_null() {
        None
    } else {
        Some(h)
    }
}

unsafe fn add_ctrl(
    parent: HWND,
    class: &str,
    text: &str,
    id: usize,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    style: u32,
    font: isize,
) -> HWND {
    let cls = wide(class);
    let txt = wide(text);
    let hwnd = CreateWindowExW(
        0,
        cls.as_ptr(),
        txt.as_ptr(),
        style,
        x,
        y,
        w,
        h,
        parent,
        id as *mut core::ffi::c_void,
        GetModuleHandleW(ptr::null()),
        ptr::null(),
    );
    if !hwnd.is_null() && font != 0 {
        SendMessageW(hwnd, WM_SETFONT, font as usize, 1);
    }
    hwnd
}

unsafe fn get_text(hwnd: HWND, id: usize) -> String {
    let Some(h) = ctrl(hwnd, id) else {
        return String::new();
    };
    let len = GetWindowTextLengthW(h);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let n = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32) as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

unsafe fn set_status(hwnd: HWND, text: &str) {
    if let Some(h) = ctrl(hwnd, ID_STATUS) {
        let v = wide(text);
        SetWindowTextW(h, v.as_ptr());
    }
}

unsafe fn checked(hwnd: HWND, id: usize) -> bool {
    ctrl(hwnd, id)
        .map(|h| SendMessageW(h, BM_GETCHECK, 0, 0) == BST_CHECKED as isize)
        .unwrap_or(false)
}

unsafe fn error_box(hwnd: HWND, msg: &str, title: &str, icon: u32) {
    let m = wide(msg);
    let t = wide(title);
    MessageBoxW(hwnd, m.as_ptr(), t.as_ptr(), MB_OK | icon);
}

unsafe fn make_font(height: i32, weight: i32) -> isize {
    let face = wide("Microsoft YaHei UI");
    CreateFontW(
        -height,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        OUT_DEFAULT_PRECIS as u32,
        CLIP_DEFAULT_PRECIS as u32,
        CLEARTYPE_QUALITY as u32,
        DEFAULT_PITCH as u32,
        face.as_ptr(),
    ) as isize
}

unsafe fn create_window() -> HWND {
    const CLIENT_W: i32 = 520;
    const CLIENT_H: i32 = 332;

    let hinst = GetModuleHandleW(ptr::null());
    let cls = wide(CLS);
    let icon = LoadIconW(hinst, 1 as *const u16);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(dlg_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: icon,
        hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
        hbrBackground: (15 + 1) as *mut core::ffi::c_void,
        lpszMenuName: ptr::null(),
        lpszClassName: cls.as_ptr(),
        hIconSm: icon,
    };
    RegisterClassExW(&wc);

    let style = 0x00C0_0000u32 | 0x0008_0000 | WS_CLIPCHILDREN;
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: CLIENT_W,
        bottom: CLIENT_H,
    };
    AdjustWindowRectEx(&mut rc, style, 0, 0);
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
    let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
    let (x, y) = ((sw - w) / 2, (sh - h) / 2 - 40);
    let title = wide(TITLE);
    let hwnd = CreateWindowExW(
        0,
        cls.as_ptr(),
        title.as_ptr(),
        style,
        x,
        y,
        w,
        h,
        ptr::null_mut(),
        ptr::null_mut(),
        hinst,
        ptr::null(),
    );
    if hwnd.is_null() {
        return hwnd;
    }

    let ui = make_font(14, FW_NORMAL as i32);
    let title_font = make_font(21, FW_SEMIBOLD as i32);
    FONT_UI.store(ui, Ordering::SeqCst);
    FONT_TITLE.store(title_font, Ordering::SeqCst);

    let st = WS_CHILD | WS_VISIBLE;
    let ed = WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL;
    let bt = WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON;
    let bt_def = WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON;
    let chk = WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTOCHECKBOX;

    add_ctrl(hwnd, "STATIC", "tosvg — CAD 剪贴板自动转 SVG", 0, 20, 16, 470, 30, st, title_font);
    add_ctrl(
        hwnd,
        "STATIC",
        "后台监听剪贴板：在 CAD / AutoCAD 里复制图形后自动生成 SVG 并写回剪贴板。",
        0,
        20,
        52,
        480,
        20,
        st,
        ui,
    );

    add_ctrl(hwnd, "STATIC", "安装位置", 0, 20, 86, 62, 20, st, ui);
    add_ctrl(hwnd, "EDIT", "", ID_EDIT_DIR, 86, 82, 334, 24, ed, ui);
    add_ctrl(hwnd, "BUTTON", "浏览…", ID_BROWSE, 428, 81, 70, 26, bt, ui);
    add_ctrl(
        hwnd,
        "STATIC",
        "装到当前用户目录，无需管理员权限；重复安装会覆盖升级。",
        0,
        86,
        112,
        420,
        20,
        st,
        ui,
    );

    add_ctrl(
        hwnd,
        "BUTTON",
        "开机自动启动（登录 Windows 后自动在后台运行）",
        ID_CHK_AUTOSTART,
        22,
        142,
        460,
        22,
        chk,
        ui,
    );
    add_ctrl(hwnd, "BUTTON", "创建桌面快捷方式", ID_CHK_DESKTOP, 22, 168, 460, 22, chk, ui);
    add_ctrl(hwnd, "BUTTON", "创建开始菜单快捷方式", ID_CHK_STARTMENU, 22, 194, 460, 22, chk, ui);
    add_ctrl(hwnd, "BUTTON", "安装完成后立即运行", ID_CHK_LAUNCH, 22, 220, 460, 22, chk, ui);

    add_ctrl(hwnd, "STATIC", "准备就绪", ID_STATUS, 20, 254, 480, 22, st, ui);
    add_ctrl(hwnd, "BUTTON", "安装", ID_INSTALL, 318, 288, 84, 28, bt_def, ui);
    add_ctrl(hwnd, "BUTTON", "取消", ID_CANCEL, 412, 288, 84, 28, bt, ui);

    if let Some(h) = ctrl(hwnd, ID_EDIT_DIR) {
        let d = wide(&default_install_dir().to_string_lossy());
        SetWindowTextW(h, d.as_ptr());
    }
    for id in [ID_CHK_AUTOSTART, ID_CHK_DESKTOP, ID_CHK_STARTMENU, ID_CHK_LAUNCH] {
        if let Some(h) = ctrl(hwnd, id) {
            SendMessageW(h, BM_SETCHECK, BST_CHECKED, 0);
        }
    }
    hwnd
}

unsafe fn set_controls_enabled(hwnd: HWND, enabled: bool) {
    let flag = if enabled { 1 } else { 0 };
    for id in [
        ID_EDIT_DIR,
        ID_BROWSE,
        ID_CHK_AUTOSTART,
        ID_CHK_DESKTOP,
        ID_CHK_STARTMENU,
        ID_CHK_LAUNCH,
        ID_INSTALL,
        ID_CANCEL,
    ] {
        if let Some(h) = ctrl(hwnd, id) {
            EnableWindow(h, flag);
        }
    }
}

unsafe fn do_install(hwnd: HWND) {
    let mut dir = get_text(hwnd, ID_EDIT_DIR).trim().trim_matches('"').to_string();
    if dir.is_empty() {
        dir = default_install_dir().to_string_lossy().to_string();
    }
    let dirp = PathBuf::from(&dir);
    if let Err(e) = fs::create_dir_all(&dirp) {
        error_box(
            hwnd,
            &format!("无法创建安装目录：\n{}\n\n{}", dirp.display(), e),
            TITLE,
            MB_ICONERROR,
        );
        return;
    }
    let autostart = checked(hwnd, ID_CHK_AUTOSTART);
    let desktop = checked(hwnd, ID_CHK_DESKTOP);
    let startmenu = checked(hwnd, ID_CHK_STARTMENU);
    let launch = checked(hwnd, ID_CHK_LAUNCH);

    set_status(hwnd, "正在安装，请稍候…");
    set_controls_enabled(hwnd, false);
    UpdateWindow(hwnd);

    match install_to(&dirp, autostart, desktop, startmenu, launch) {
        Ok(()) => {
            INSTALLED.store(true, Ordering::SeqCst);
            if let Some(b) = ctrl(hwnd, ID_INSTALL) {
                let t = wide("完成");
                SetWindowTextW(b, t.as_ptr());
                EnableWindow(b, 1);
                SetFocus(b);
            }
            set_status(hwnd, "安装完成，后台监听已启动（托盘图标在右下角通知区域）。");
        }
        Err(e) => {
            set_controls_enabled(hwnd, true);
            set_status(hwnd, "安装失败。");
            error_box(hwnd, &format!("安装失败：\n{}", e), TITLE, MB_ICONERROR);
        }
    }
}

unsafe fn browse(hwnd: HWND) {
    let mut buf = [0u16; 260];
    let title = wide("选择安装目录");
    let mut bi: BROWSEINFOW = std::mem::zeroed();
    bi.hwndOwner = hwnd;
    bi.pszDisplayName = buf.as_mut_ptr();
    bi.lpszTitle = title.as_ptr();
    bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
    let pidl = SHBrowseForFolderW(&bi);
    if pidl.is_null() {
        return;
    }
    let mut path = [0u16; 1024];
    if SHGetPathFromIDListW(pidl, path.as_mut_ptr()) != 0 {
        let n = path.iter().position(|&c| c == 0).unwrap_or(path.len());
        let s = String::from_utf16_lossy(&path[..n]);
        if !s.is_empty() {
            if let Some(h) = ctrl(hwnd, ID_EDIT_DIR) {
                let v = wide(&s);
                SetWindowTextW(h, v.as_ptr());
            }
        }
    }
    CoTaskMemFree(pidl as *const core::ffi::c_void);
}

unsafe extern "system" fn dlg_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as usize;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            if code == BN_CLICKED {
                match id {
                    ID_INSTALL => {
                        if INSTALLED.load(Ordering::SeqCst) {
                            DestroyWindow(hwnd);
                        } else {
                            do_install(hwnd);
                        }
                    }
                    ID_CANCEL => {
                        DestroyWindow(hwnd);
                    }
                    ID_BROWSE => browse(hwnd),
                    _ => {}
                }
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            DLG_HWND.store(0, Ordering::SeqCst);
            let f = FONT_UI.swap(0, Ordering::SeqCst);
            if f != 0 {
                DeleteObject(f as _);
            }
            let f = FONT_TITLE.swap(0, Ordering::SeqCst);
            if f != 0 {
                DeleteObject(f as _);
            }
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn run_gui() {
    unsafe {
        CoInitializeEx(ptr::null(), (2 | 4) as u32);
        let hwnd = create_window();
        if hwnd.is_null() {
            CoUninitialize();
            return;
        }
        DLG_HWND.store(hwnd as isize, Ordering::SeqCst);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        if let Some(edit) = ctrl(hwnd, ID_EDIT_DIR) {
            SetFocus(edit);
            SendMessageW(edit, 0x00B1 /* EM_SETSEL */, 0, usize::MAX as isize);
        }

        let mut msg: windows_sys::Win32::UI::WindowsAndMessaging::MSG = std::mem::zeroed();
        while IsWindow(hwnd) != 0 {
            let r = GetMessageW(&mut msg, ptr::null_mut(), 0, 0);
            if r <= 0 {
                break;
            }
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        CoUninitialize();
    }
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

fn arg_dir(args: &[String]) -> Option<PathBuf> {
    args.iter()
        .find_map(|a| a.strip_prefix("--dir=").map(PathBuf::from))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let silent = args.iter().any(|a| a == "--silent" || a == "/S");

    if args.iter().any(|a| a == "--uninstall") {
        let dir = arg_dir(&args).unwrap_or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                .filter(|d| !d.as_os_str().is_empty())
                .unwrap_or_else(default_install_dir)
        });
        if !silent {
            let msg = wide(
                "确定要卸载 tosvg 吗？\n\n将停止后台监听，并删除：\n· 程序文件与卸载程序\n· 桌面 / 开始菜单快捷方式\n· 开机自启动项\n\n配置、日志和已转换的 SVG 会保留在 %LOCALAPPDATA%\\tosvg。",
            );
            let title = wide("卸载 tosvg");
            let r = unsafe {
                MessageBoxW(ptr::null_mut(), msg.as_ptr(), title.as_ptr(), MB_YESNO | MB_ICONQUESTION)
            };
            if r != IDYES {
                return;
            }
        }
        uninstall_cleanup(&dir);
        if !silent {
            let done = wide("tosvg 已卸载。\n\n配置、日志和已转换的 SVG 仍保存在 %LOCALAPPDATA%\\tosvg，如不需要可手动删除。");
            let title = wide("卸载 tosvg");
            unsafe {
                MessageBoxW(ptr::null_mut(), done.as_ptr(), title.as_ptr(), MB_OK | MB_ICONINFORMATION);
            }
        }
        schedule_remove_dir(&dir);
        return;
    }

    if silent {
        let dir = arg_dir(&args).unwrap_or_else(default_install_dir);
        match install_to(&dir, true, true, true, true) {
            Ok(()) => std::process::exit(0),
            Err(e) => {
                append_log(&format!("静默安装失败：{}", e));
                std::process::exit(1);
            }
        }
    }

    run_gui();
}
