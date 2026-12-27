//! 运行设置：读写 `%LOCALAPPDATA%\tosvg\config.ini`，以及「输出设置」窗口。
//!
//! 可配置项：
//! - `out_dir`：输出目录（转换结果保存位置，默认 `%LOCALAPPDATA%\tosvg\out`）
//! - `raster_width`：剪切板位图的宽度（像素），默认 2400
//! - `keep`：输出目录里 svg / png 各自保留最近多少份，默认 60
//! - `clipboard_bitmap`：是否把位图（PNG + CF_DIB）写入剪切板，默认关（只写矢量 SVG）
//! - `keep_lineweight`：是否保留图纸粗线（按原线宽渲染），默认关（统一细线）
//! - `keep_colors`：是否保留图层/实体颜色，默认关（全部输出黑色）

use std::fs;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{OnceLock, RwLock};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, UpdateWindow, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, FW_NORMAL, OUT_DEFAULT_PRECIS,
};
use windows_sys::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetDlgItem, GetMessageW, GetSystemMetrics, GetWindowTextLengthW, GetWindowTextW, IsDialogMessageW,
    IsWindow, LoadCursorW, MessageBoxW, PostQuitMessage, RegisterClassExW,
    SendMessageW, SetWindowTextW, ShowWindow, TranslateMessage, IDC_ARROW,
    MB_ICONWARNING, MB_OK,
    SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_SETFONT, WNDCLASSEXW,
};

pub const DEFAULT_RASTER_WIDTH: u32 = 2400;
pub const MIN_RASTER_WIDTH: u32 = 400;
pub const MAX_RASTER_WIDTH: u32 = 12000;
pub const DEFAULT_KEEP: u32 = 60;
pub const MIN_KEEP: u32 = 1;
pub const MAX_KEEP: u32 = 999;

#[derive(Clone, Debug)]
pub struct Settings {
    pub out_dir: PathBuf,
    pub raster_width: u32,
    pub keep: u32,
    /// 是否把位图（PNG + CF_DIB）写入剪切板；默认关，只写矢量 SVG
    pub clipboard_bitmap: bool,
    /// 是否保留图纸粗线（按 DXF 线宽渲染）；默认关，统一细线
    pub keep_lineweight: bool,
    /// 是否保留图层/实体颜色；默认关，全部输出黑色
    pub keep_colors: bool,
    /// 可选：accoreconsole.exe 路径（AutoCAD 原生复制时需要）；留空则自动查找。
    pub accoreconsole: Option<PathBuf>,
}

pub fn default_out_dir() -> PathBuf {
    crate::data_dir().join("out")
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            out_dir: default_out_dir(),
            raster_width: DEFAULT_RASTER_WIDTH,
            keep: DEFAULT_KEEP,
            clipboard_bitmap: false,
            keep_lineweight: false,
            keep_colors: false,
            accoreconsole: None,
        }
    }
}

fn config_path() -> PathBuf {
    crate::data_dir().join("config.ini")
}

static SETTINGS: OnceLock<RwLock<Settings>> = OnceLock::new();

fn cell() -> &'static RwLock<Settings> {
    SETTINGS.get_or_init(|| RwLock::new(load()))
}

pub fn get() -> Settings {
    cell().read().map(|g| g.clone()).unwrap_or_default()
}

fn parse_bool(s: &str) -> bool {
    matches!(s.trim(), "1" | "true" | "yes" | "on")
}

fn load() -> Settings {
    let mut s = Settings::default();
    if let Ok(text) = fs::read_to_string(config_path()) {
        let text = text.trim_start_matches('\u{feff}');
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "out_dir" if !v.is_empty() => {
                    let p = PathBuf::from(v);
                    if p.is_absolute() {
                        s.out_dir = p;
                    }
                }
                "raster_width" => {
                    s.raster_width = v
                        .parse::<u32>()
                        .map(|w| w.clamp(MIN_RASTER_WIDTH, MAX_RASTER_WIDTH))
                        .unwrap_or(DEFAULT_RASTER_WIDTH);
                }
                "keep" => {
                    s.keep = v
                        .parse::<u32>()
                        .map(|k| k.clamp(MIN_KEEP, MAX_KEEP))
                        .unwrap_or(DEFAULT_KEEP);
                }
                "clipboard_bitmap" => s.clipboard_bitmap = parse_bool(v),
                "keep_lineweight" => s.keep_lineweight = parse_bool(v),
                "keep_colors" => s.keep_colors = parse_bool(v),
                "accoreconsole" if !v.is_empty() => {
                    let p = PathBuf::from(v.trim_matches('"'));
                    if p.is_file() {
                        s.accoreconsole = Some(p);
                    }
                }
                _ => {}
            }
        }
    }
    s
}

fn save(s: &Settings) -> Result<(), String> {
    let body = format!(
        "# tosvg 配置文件（可用托盘右键菜单「输出设置…」修改）\r\nout_dir={}\r\nraster_width={}\r\nkeep={}\r\nclipboard_bitmap={}\r\nkeep_lineweight={}\r\nkeep_colors={}\r\naccoreconsole={}\r\n",
        s.out_dir.to_string_lossy(),
        s.raster_width,
        s.keep,
        if s.clipboard_bitmap { 1 } else { 0 },
        if s.keep_lineweight { 1 } else { 0 },
        if s.keep_colors { 1 } else { 0 },
        s.accoreconsole
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default()
    );
    fs::write(config_path(), body.as_bytes()).map_err(|e| {
        format!(
            "写入配置文件 {} 失败：{}",
            config_path().display(),
            e
        )
    })
}

fn store(s: Settings) -> Result<(), String> {
    save(&s)?;
    if let Ok(mut g) = cell().write() {
        *g = s;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 「输出设置」窗口
// ---------------------------------------------------------------------------

const DLG_CLASS: &str = "TosvgSettingsWindow";
const DLG_TITLE: &str = "tosvg 输出设置";

// 按钮 ID：1 / 2 与 IDOK / IDCANCEL 对齐，方便 IsDialogMessage 处理回车与 Esc
const ID_SAVE: usize = 1;
const ID_CANCEL: usize = 2;
const ID_EDIT_DIR: usize = 101;
const ID_BROWSE: usize = 102;
const ID_EDIT_WIDTH: usize = 103;
const ID_EDIT_KEEP: usize = 104;
const ID_CHK_BITMAP: usize = 105;
const ID_DEFAULTS: usize = 106;
const ID_CHK_LINEWEIGHT: usize = 107;
const ID_CHK_COLORS: usize = 108;

const BN_CLICKED: u32 = 0;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const BST_UNCHECKED: usize = 0;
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

static DLG_HWND: AtomicIsize = AtomicIsize::new(0);
static DLG_FONT: AtomicIsize = AtomicIsize::new(0);

pub fn is_dialog_open() -> bool {
    DLG_HWND.load(Ordering::SeqCst) != 0
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 打开「输出设置」窗口（模态：会阻塞到窗口关闭）。已打开时只把它提到前台。
pub fn open_dialog() {
    unsafe {
        if is_dialog_open() {
            return;
        }
        CoInitializeEx(ptr::null(), (2 | 4) as u32); // COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE
        let hwnd = create_window();
        if hwnd.is_null() {
            crate::log_line("创建输出设置窗口失败", false);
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
                if r == 0 && IsWindow(hwnd) != 0 {
                    // 整个程序正在退出（托盘退出 / --stop）：关掉设置窗口并把退出消息还回去
                    DestroyWindow(hwnd);
                    PostQuitMessage(0);
                }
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

fn ctrl(hwnd: HWND, id: usize) -> Option<HWND> {
    let h = unsafe { GetDlgItem(hwnd, id as i32) };
    if h.is_null() {
        None
    } else {
        Some(h)
    }
}

unsafe fn create_window() -> HWND {
    const CLIENT_W: i32 = 580;
    const CLIENT_H: i32 = 276;

    let hinst = GetModuleHandleW(ptr::null());
    let cls = wide(DLG_CLASS);
    let icon = crate::tray::app_icon();
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(dlg_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: icon,
        hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
        // COLOR_BTNFACE(15) 的系统画刷，窗口背景与对话框一致
        hbrBackground: (15 + 1) as *mut core::ffi::c_void,
        lpszMenuName: ptr::null(),
        lpszClassName: cls.as_ptr(),
        hIconSm: icon,
    };
    RegisterClassExW(&wc);

    // WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN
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
    let title = wide(DLG_TITLE);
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

    let face = wide("Microsoft YaHei UI");
    let font = CreateFontW(
        -13,
        0,
        0,
        0,
        FW_NORMAL as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        OUT_DEFAULT_PRECIS as u32,
        CLIP_DEFAULT_PRECIS as u32,
        CLEARTYPE_QUALITY as u32,
        DEFAULT_PITCH as u32 | 0,
        face.as_ptr(),
    );
    DLG_FONT.store(font as isize, Ordering::SeqCst);

    let st = WS_CHILD | WS_VISIBLE;
    let ed = WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL;
    let bt = WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON;
    let bt_def = WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON;
    let chk = WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTOCHECKBOX;

    // 第一行：输出目录
    add_ctrl(hwnd, "STATIC", "输出目录", 0, 16, 20, 62, 20, st);
    add_ctrl(hwnd, "EDIT", "", ID_EDIT_DIR, 82, 16, 398, 24, ed);
    add_ctrl(hwnd, "BUTTON", "浏览…", ID_BROWSE, 488, 15, 78, 26, bt);
    // 第二行：位图宽度
    add_ctrl(hwnd, "STATIC", "位图宽度", 0, 16, 62, 62, 20, st);
    add_ctrl(hwnd, "EDIT", "", ID_EDIT_WIDTH, 82, 58, 80, 24, ed);
    add_ctrl(
        hwnd,
        "STATIC",
        &format!(
            "像素（长边），默认 {}，范围 {} – {}",
            DEFAULT_RASTER_WIDTH, MIN_RASTER_WIDTH, MAX_RASTER_WIDTH
        ),
        0,
        172,
        62,
        360,
        20,
        st,
    );
    // 第三行：保留数量
    add_ctrl(hwnd, "STATIC", "保留文件", 0, 16, 104, 62, 20, st);
    add_ctrl(hwnd, "EDIT", "", ID_EDIT_KEEP, 82, 100, 80, 24, ed);
    add_ctrl(
        hwnd,
        "STATIC",
        &format!(
            "份，默认 {}，范围 {} – {}；超出后自动清理最早的 svg / png",
            DEFAULT_KEEP, MIN_KEEP, MAX_KEEP
        ),
        0,
        172,
        104,
        390,
        20,
        st,
    );
    // 位图开关
    add_ctrl(
        hwnd,
        "BUTTON",
        "写入剪切板位图（PNG + CF_DIB），WPS / Word 等可直接粘贴为图片",
        ID_CHK_BITMAP,
        16,
        142,
        548,
        22,
        chk,
    );
    // 粗线开关
    add_ctrl(
        hwnd,
        "BUTTON",
        "保留图纸粗线（按原线宽显示；不勾选则所有线条统一为细线）",
        ID_CHK_LINEWEIGHT,
        16,
        170,
        548,
        22,
        chk,
    );
    // 图层颜色开关
    add_ctrl(
        hwnd,
        "BUTTON",
        "保留图层颜色（按图纸颜色显示；不勾选则全部显示为黑色）",
        ID_CHK_COLORS,
        16,
        198,
        548,
        22,
        chk,
    );
    // 按钮行
    add_ctrl(hwnd, "BUTTON", "保存", ID_SAVE, 310, 234, 82, 28, bt_def);
    add_ctrl(hwnd, "BUTTON", "恢复默认", ID_DEFAULTS, 400, 234, 82, 28, bt);
    add_ctrl(hwnd, "BUTTON", "取消", ID_CANCEL, 490, 234, 74, 28, bt);

    fill_values(hwnd, &get());
    hwnd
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
    let f = DLG_FONT.load(Ordering::SeqCst);
    if !hwnd.is_null() && f != 0 {
        SendMessageW(hwnd, WM_SETFONT, f as usize, 1);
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

unsafe fn fill_values(hwnd: HWND, s: &Settings) {
    if let Some(h) = ctrl(hwnd, ID_EDIT_DIR) {
        let v = wide(&s.out_dir.to_string_lossy());
        SetWindowTextW(h, v.as_ptr());
    }
    if let Some(h) = ctrl(hwnd, ID_EDIT_WIDTH) {
        let v = wide(&s.raster_width.to_string());
        SetWindowTextW(h, v.as_ptr());
    }
    if let Some(h) = ctrl(hwnd, ID_EDIT_KEEP) {
        let v = wide(&s.keep.to_string());
        SetWindowTextW(h, v.as_ptr());
    }
    if let Some(h) = ctrl(hwnd, ID_CHK_BITMAP) {
        SendMessageW(
            h,
            BM_SETCHECK,
            if s.clipboard_bitmap { BST_CHECKED } else { BST_UNCHECKED },
            0,
        );
    }
    if let Some(h) = ctrl(hwnd, ID_CHK_LINEWEIGHT) {
        SendMessageW(
            h,
            BM_SETCHECK,
            if s.keep_lineweight { BST_CHECKED } else { BST_UNCHECKED },
            0,
        );
    }
    if let Some(h) = ctrl(hwnd, ID_CHK_COLORS) {
        SendMessageW(
            h,
            BM_SETCHECK,
            if s.keep_colors { BST_CHECKED } else { BST_UNCHECKED },
            0,
        );
    }
}

unsafe fn error_box(hwnd: HWND, msg: &str) {
    let t = wide(DLG_TITLE);
    let m = wide(msg);
    MessageBoxW(hwnd, m.as_ptr(), t.as_ptr(), MB_OK | MB_ICONWARNING);
}

struct BrowseState {
    buf: [u16; 260],
    title: Vec<u16>,
    bi: BROWSEINFOW,
}

unsafe fn browse(hwnd: HWND) {
    let mut st = BrowseState {
        buf: [0u16; 260],
        title: wide("选择输出目录"),
        bi: std::mem::zeroed(),
    };
    st.bi.hwndOwner = hwnd;
    st.bi.pszDisplayName = st.buf.as_mut_ptr();
    st.bi.lpszTitle = st.title.as_ptr();
    st.bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
    let pidl = SHBrowseForFolderW(&st.bi);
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

unsafe fn parse_range(hwnd: HWND, id: usize, label: &str, min: u32, max: u32) -> Option<u32> {
    let raw = get_text(hwnd, id);
    let raw = raw.trim();
    match raw.parse::<u32>() {
        Ok(v) if (min..=max).contains(&v) => Some(v),
        _ => {
            error_box(
                hwnd,
                &format!("{}需要填 {} – {} 之间的整数（当前：{:?}）。", label, min, max, raw),
            );
            None
        }
    }
}

/// 校验并保存设置；成功返回 true（调用方随后关闭窗口）。
unsafe fn commit(hwnd: HWND) -> bool {
    let mut dir = get_text(hwnd, ID_EDIT_DIR).trim().to_string();
    if dir.len() >= 2 && dir.starts_with('"') && dir.ends_with('"') {
        dir = dir[1..dir.len() - 1].to_string();
    }
    let dir = dir.replace('/', "\\");
    if dir.is_empty() {
        error_box(hwnd, "输出目录不能为空。");
        return false;
    }
    let mut p = PathBuf::from(&dir);
    if p.is_relative() {
        p = std::env::current_dir().unwrap_or_default().join(p);
    }
    if let Err(e) = fs::create_dir_all(&p) {
        error_box(hwnd, &format!("无法创建输出目录：\n{}\n\n{}", p.display(), e));
        return false;
    }
    if !p.is_dir() {
        error_box(hwnd, &format!("输出路径不是文件夹：\n{}", p.display()));
        return false;
    }
    let Some(width) = parse_range(hwnd, ID_EDIT_WIDTH, "位图宽度", MIN_RASTER_WIDTH, MAX_RASTER_WIDTH)
    else {
        return false;
    };
    let Some(keep) = parse_range(hwnd, ID_EDIT_KEEP, "保留文件数", MIN_KEEP, MAX_KEEP) else {
        return false;
    };
    let bitmap = ctrl(hwnd, ID_CHK_BITMAP)
        .map(|h| SendMessageW(h, BM_GETCHECK, 0, 0) == BST_CHECKED as isize)
        .unwrap_or(false);
    let keep_lineweight = ctrl(hwnd, ID_CHK_LINEWEIGHT)
        .map(|h| SendMessageW(h, BM_GETCHECK, 0, 0) == BST_CHECKED as isize)
        .unwrap_or(false);
    let keep_colors = ctrl(hwnd, ID_CHK_COLORS)
        .map(|h| SendMessageW(h, BM_GETCHECK, 0, 0) == BST_CHECKED as isize)
        .unwrap_or(false);
    let s = Settings {
        out_dir: p,
        raster_width: width,
        keep,
        clipboard_bitmap: bitmap,
        keep_lineweight,
        keep_colors,
        accoreconsole: get().accoreconsole,
    };
    match store(s.clone()) {
        Ok(()) => {
            crate::log_line(
                &format!(
                    "输出设置已保存：输出目录 {}，位图宽度 {} px，保留 {} 份，剪切板位图 {}，粗线 {}，颜色 {}",
                    s.out_dir.display(),
                    s.raster_width,
                    s.keep,
                    if s.clipboard_bitmap { "开" } else { "关" },
                    if s.keep_lineweight { "保留" } else { "统一细线" },
                    if s.keep_colors { "保留" } else { "全黑" }
                ),
                false,
            );
            crate::tray::notify_info(
                "tosvg · 输出设置已保存",
                &format!(
                    "输出目录：{}\n位图宽度：{} px，保留 {} 份，位图：{}，粗线：{}，颜色：{}",
                    s.out_dir.display(),
                    s.raster_width,
                    s.keep,
                    if s.clipboard_bitmap { "开" } else { "关" },
                    if s.keep_lineweight { "保留" } else { "统一细线" },
                    if s.keep_colors { "保留" } else { "全黑" }
                ),
                false,
            );
            true
        }
        Err(e) => {
            error_box(hwnd, &e);
            false
        }
    }
}

unsafe extern "system" fn dlg_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as usize;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            if code == BN_CLICKED {
                match id {
                    ID_SAVE => {
                        if commit(hwnd) {
                            DestroyWindow(hwnd);
                        }
                    }
                    ID_CANCEL => {
                        DestroyWindow(hwnd);
                    }
                    ID_DEFAULTS => fill_values(hwnd, &Settings::default()),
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
            let f = DLG_FONT.swap(0, Ordering::SeqCst);
            if f != 0 {
                DeleteObject(f as _);
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
