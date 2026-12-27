//! 系统托盘图标（右下角通知区域）与消息循环。
//!
//! 托盘窗口是一个隐藏的顶层窗口，只用来接收 `Shell_NotifyIcon` 的回调消息与菜单命令：
//! - 左键单击：立即把剪切板里的 DXF 转成 SVG；
//! - 右键：弹出菜单（立即转换 / 打开输出目录 / 查看日志 / 暂停或恢复监听 / 退出）；
//! - 「退出」会销毁托盘窗口、通知监听线程停止，主线程退出消息循环并 `join` 线程后
//!   整个进程结束（不是只停掉后台线程、留一个空壳进程）。

use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::SetEvent;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, ShellExecuteW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR,
    NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, LoadCursorW, LoadIconW, PostMessageW,
    PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SetForegroundWindow,
    SetMenuDefaultItem, TrackPopupMenu, TranslateMessage, IDC_ARROW, IDI_APPLICATION, MF_CHECKED,
    MF_SEPARATOR, MF_STRING, MSG, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE,
    WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
    WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};

const WM_TRAYICON: u32 = WM_APP + 1;
const WM_APP_QUIT: u32 = WM_APP + 2;
const TRAY_ID: u32 = 1;

const CMD_CONVERT: usize = 1;
const CMD_CONVERT_LAST: usize = 2;
const CMD_OPEN_OUT: usize = 3;
const CMD_SETTINGS: usize = 4;
const CMD_OPEN_LOG: usize = 5;
const CMD_TOGGLE_PAUSE: usize = 6;
const CMD_EXIT: usize = 7;

static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static STOP_EVENT: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static PAUSED: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------------
// 供监听线程 / 主程序调用的辅助函数
// ---------------------------------------------------------------------------

pub fn is_paused() -> bool {
    PAUSED.load(Ordering::SeqCst)
}

/// 尝试占用「转换中」标志，避免托盘手动转换与后台自动转换同时写剪切板。
pub fn try_busy() -> bool {
    BUSY.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
}

pub fn clear_busy() {
    BUSY.store(false, Ordering::SeqCst);
}

/// 通知托盘主线程退出（后台线程收到停止事件后调用，或托盘菜单退出时直接调用）。
pub fn post_quit() {
    let h = TRAY_HWND.load(Ordering::SeqCst);
    if h != 0 {
        unsafe {
            PostMessageW(h as HWND, WM_APP_QUIT, 0, 0);
        }
    }
}

pub fn set_tip(tip: &str) {
    let h = TRAY_HWND.load(Ordering::SeqCst);
    if h == 0 {
        return;
    }
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        fill_base(&mut nid, h as HWND);
        nid.uFlags = NIF_TIP;
        wstr_fixed(&mut nid.szTip, tip);
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

pub fn notify_info(title: &str, body: &str, is_error: bool) {
    let h = TRAY_HWND.load(Ordering::SeqCst);
    if h == 0 {
        return;
    }
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        fill_base(&mut nid, h as HWND);
        nid.uFlags = NIF_INFO;
        wstr_fixed(&mut nid.szInfoTitle, title);
        wstr_fixed(&mut nid.szInfo, body);
        nid.dwInfoFlags = if is_error { NIIF_ERROR } else { NIIF_INFO };
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

// ---------------------------------------------------------------------------
// 托盘主循环
// ---------------------------------------------------------------------------

/// 创建托盘窗口与图标，启动后台线程 `worker`，并在当前线程运行消息循环。
///
/// 返回 `true` 表示托盘模式完整跑完（用户退出 / `--stop` 后已销毁窗口并 join 线程）；
/// 返回 `false` 表示窗口创建失败，调用方应回退为无界面模式。
pub fn run<F>(stop_event: isize, worker: F) -> bool
where
    F: FnOnce() + Send + 'static,
{
    unsafe {
        let hwnd = create_tray_window();
        if hwnd.is_null() {
            return false;
        }
        TRAY_HWND.store(hwnd as isize, Ordering::SeqCst);
        STOP_EVENT.store(stop_event, Ordering::SeqCst);
        let added = add_tray_icon(hwnd);
        crate::log_line(
            if added {
                "托盘图标已添加"
            } else {
                "托盘图标添加失败（资源管理器可能尚未就绪，稍后自动重试）"
            },
            false,
        );
        let th = std::thread::spawn(worker);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = th.join();
        true
    }
}

/// 加载 exe 内嵌的应用图标（资源 ID 1），失败时退回系统默认图标。
pub(crate) unsafe fn app_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    let h = LoadIconW(GetModuleHandleW(ptr::null()), 1 as *const u16);
    if h.is_null() {
        LoadIconW(ptr::null_mut(), IDI_APPLICATION)
    } else {
        h
    }
}

unsafe fn create_tray_window() -> HWND {
    let hinst = GetModuleHandleW(ptr::null());
    let cls = wide("TosvgTrayWindow");
    let icon = app_icon();
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(tray_wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: icon,
        hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: cls.as_ptr(),
        hIconSm: icon,
    };
    RegisterClassExW(&wc); // 已注册时会失败，忽略即可
    TASKBAR_CREATED.store(
        RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
        Ordering::SeqCst,
    );
    let title = wide("tosvg");
    CreateWindowExW(
        WS_EX_TOOLWINDOW,
        cls.as_ptr(),
        title.as_ptr(),
        WS_POPUP,
        0,
        0,
        0,
        0,
        ptr::null_mut(),
        ptr::null_mut(),
        hinst,
        ptr::null(),
    )
}

unsafe fn add_tray_icon(hwnd: HWND) -> bool {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    fill_base(&mut nid, hwnd);
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAYICON;
    nid.hIcon = app_icon();
    wstr_fixed(&mut nid.szTip, &tip_text());
    Shell_NotifyIconW(NIM_ADD, &nid) != 0
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    fill_base(&mut nid, hwnd);
    Shell_NotifyIconW(NIM_DELETE, &nid);
}

fn tip_text() -> &'static str {
    if PAUSED.load(Ordering::SeqCst) {
        "tosvg · 已暂停监听（右键可恢复）"
    } else {
        "tosvg · 正在监听剪贴板：DXF → SVG"
    }
}

unsafe fn fill_base(nid: &mut NOTIFYICONDATAW, hwnd: HWND) {
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ID;
}

fn wstr_fixed(dst: &mut [u16], s: &str) {
    for (i, c) in s.encode_utf16().take(dst.len().saturating_sub(1)).enumerate() {
        dst[i] = c;
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------------------
// 消息处理
// ---------------------------------------------------------------------------

unsafe extern "system" fn tray_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAYICON => {
            if crate::settings::is_dialog_open() {
                return 0; // 设置窗口是模态的，打开期间不弹托盘菜单
            }
            let ev = (lparam as u32) & 0xFFFF;
            match ev {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    std::thread::spawn(|| crate::tray_convert_now());
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                _ => {}
            }
            0
        }
        WM_COMMAND => {
            handle_command(hwnd, (wparam & 0xFFFF) as usize);
            0
        }
        WM_APP_QUIT | WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            remove_tray_icon(hwnd);
            let ev = STOP_EVENT.load(Ordering::SeqCst);
            if ev != 0 {
                SetEvent(ev as _);
            }
            TRAY_HWND.store(0, Ordering::SeqCst);
            PostQuitMessage(0);
            0
        }
        _ => {
            let tb = TASKBAR_CREATED.load(Ordering::SeqCst);
            if tb != 0 && msg == tb {
                add_tray_icon(hwnd);
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

unsafe fn show_menu(hwnd: HWND) {
    if crate::settings::is_dialog_open() {
        return;
    }
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    let paused = PAUSED.load(Ordering::SeqCst);
    let s_convert = wide("立即转换当前剪贴板");
    let s_convert_last = wide("重新转换上次的图形");
    let s_out = wide("打开输出目录");
    let s_settings = wide("输出设置…");
    let s_log = wide("查看日志");
    let s_pause = wide(if paused {
        "已暂停监听（点击恢复）"
    } else {
        "暂停监听"
    });
    let s_exit = wide("退出（结束进程）");
    AppendMenuW(menu, MF_STRING, CMD_CONVERT, s_convert.as_ptr());
    AppendMenuW(menu, MF_STRING, CMD_CONVERT_LAST, s_convert_last.as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
    AppendMenuW(menu, MF_STRING, CMD_OPEN_OUT, s_out.as_ptr());
    AppendMenuW(menu, MF_STRING, CMD_SETTINGS, s_settings.as_ptr());
    AppendMenuW(menu, MF_STRING, CMD_OPEN_LOG, s_log.as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
    let pause_flags = MF_STRING | if paused { MF_CHECKED } else { 0 };
    AppendMenuW(menu, pause_flags, CMD_TOGGLE_PAUSE, s_pause.as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
    AppendMenuW(menu, MF_STRING, CMD_EXIT, s_exit.as_ptr());
    SetMenuDefaultItem(menu, CMD_CONVERT as u32, 0);

    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
        pt.x,
        pt.y,
        0,
        hwnd,
        ptr::null(),
    );
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);
    if cmd != 0 {
        handle_command(hwnd, cmd as usize);
    }
}

unsafe fn handle_command(hwnd: HWND, cmd: usize) {
    match cmd {
        CMD_CONVERT => {
            crate::log_line("托盘菜单：立即转换当前剪贴板", false);
            std::thread::spawn(|| crate::tray_convert_now());
        }
        CMD_CONVERT_LAST => {
            crate::log_line("托盘菜单：重新转换上次的图形", false);
            std::thread::spawn(|| crate::tray_convert_last());
        }
        CMD_OPEN_OUT => {
            let dir = crate::out_dir();
            crate::log_line(&format!("托盘菜单：打开输出目录 {}", dir.display()), false);
            if let Err(e) = std::fs::create_dir_all(&dir) {
                crate::log_line(&format!("创建输出目录失败：{}", e), false);
            }
            open_dir(&dir);
        }
        CMD_SETTINGS => {
            crate::log_line("托盘菜单：打开输出设置", false);
            crate::settings::open_dialog();
        }
        CMD_OPEN_LOG => {
            crate::log_line("托盘菜单：查看日志", false);
            let lp = crate::log_path();
            if !lp.exists() {
                crate::log_line("查看日志", false);
            }
            open_text(&lp);
        }
        CMD_TOGGLE_PAUSE => {
            let now_paused = !PAUSED.load(Ordering::SeqCst);
            PAUSED.store(now_paused, Ordering::SeqCst);
            crate::log_line(
                if now_paused {
                    "已暂停监听剪贴板（托盘菜单）"
                } else {
                    "已恢复监听剪贴板（托盘菜单）"
                },
                false,
            );
            set_tip(tip_text());
            if now_paused {
                notify_info(
                    "tosvg · 已暂停监听",
                    "复制 DXF 不再自动转换；右键托盘图标勾选「已暂停监听」可恢复。",
                    false,
                );
            } else {
                notify_info(
                    "tosvg · 已恢复监听",
                    "再次复制 AutoCAD 的图形就会自动转换并写入剪贴板。",
                    false,
                );
            }
        }
        CMD_EXIT => {
            crate::log_line("托盘菜单：退出，结束进程", false);
            let ev = STOP_EVENT.load(Ordering::SeqCst);
            if ev != 0 {
                SetEvent(ev as _);
            }
            PostMessageW(hwnd, WM_APP_QUIT, 0, 0);
        }
        _ => {}
    }
}

/// 用系统默认方式打开目录；失败时回退到 explorer.exe。
unsafe fn open_dir(dir: &std::path::Path) {
    let p = dir.to_string_lossy().replace('/', "\\");
    let op = wide("open");
    let file = wide(&p);
    let r = ShellExecuteW(
        ptr::null_mut(),
        op.as_ptr(),
        file.as_ptr(),
        ptr::null(),
        ptr::null(),
        windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
    );
    if r as isize <= 32 {
        crate::log_line(
            &format!(
                "ShellExecute 打开输出目录失败（{}），改用 explorer.exe",
                r as isize
            ),
            false,
        );
        let exe = wide("explorer.exe");
        let params = wide(&format!("\"{}\"", p));
        ShellExecuteW(
            ptr::null_mut(),
            op.as_ptr(),
            exe.as_ptr(),
            params.as_ptr(),
            ptr::null(),
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        );
    }
}

/// 用记事本打开文本文件（日志）；失败时退回系统默认关联。
unsafe fn open_text(path: &std::path::Path) {
    let p = path.to_string_lossy().replace('/', "\\");
    let op = wide("open");
    let np = wide("notepad.exe");
    let params = wide(&format!("\"{}\"", p));
    let r = ShellExecuteW(
        ptr::null_mut(),
        op.as_ptr(),
        np.as_ptr(),
        params.as_ptr(),
        ptr::null(),
        windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
    );
    if r as isize <= 32 {
        let file = wide(&p);
        let r2 = ShellExecuteW(
            ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            ptr::null(),
            ptr::null(),
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        );
        crate::log_line(
            &format!(
                "用记事本打开日志失败（{}），系统关联打开结果 {}",
                r as isize, r2 as isize
            ),
            false,
        );
    }
}
