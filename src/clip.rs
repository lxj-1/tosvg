//! Windows clipboard helpers (image/svg+xml + PNG + CF_DIB + CF_HDROP).

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardFormatNameW, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows_sys::Win32::Foundation::GlobalFree;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};

const CF_UNICODETEXT: u32 = 13;
const CF_DIB: u32 = 8;
const CF_HDROP: u32 = 15;
const GMEM_MOVEABLE: u32 = 0x0002;
const GMEM_ZEROINIT: u32 = 0x0040;

/// 剪切板里当前可供转换的内容。
pub enum ClipSnapshot {
    /// AutoCAD / CAD 软件复制的 ASCII DXF 文本。
    Dxf(String),
    /// AutoCAD 原生复制：OLE 对象里指向本次复制生成的临时 DWG。
    AutoCadDwg(PathBuf),
    /// 其他内容（普通文本、图片、已经转换后的结果等）。
    Other,
}

/// 一次打开剪切板，判定内容类型：先看 DXF 文本，再看 AutoCAD 的 OLE 格式。
pub fn read_snapshot() -> ClipSnapshot {
    unsafe {
        if !open_retry() {
            return ClipSnapshot::Other;
        }
        // 1) DXF 文本（CADCraft 等软件复制出来的格式）
        if let Some(text) = read_unicode_text_raw() {
            if crate::dxf::is_dxf_text(&text) {
                CloseClipboard();
                return ClipSnapshot::Dxf(text);
            }
        }
        // 2) AutoCAD 原生复制：枚举格式，找 "AutoCAD.rXX"（如 AutoCAD.r22）
        let mut dwg: Option<PathBuf> = None;
        let mut fmt = 0u32;
        loop {
            fmt = EnumClipboardFormats(fmt);
            if fmt == 0 {
                break;
            }
            if format_name(fmt).starts_with("AutoCAD.r") {
                if let Some(path) = read_utf16_paths_from_format(fmt) {
                    dwg = Some(path);
                    break;
                }
            }
        }
        CloseClipboard();
        match dwg {
            Some(p) => ClipSnapshot::AutoCadDwg(p),
            None => ClipSnapshot::Other,
        }
    }
}

unsafe fn format_name(fmt: u32) -> String {
    let mut buf = [0u16; 128];
    let n = GetClipboardFormatNameW(fmt, buf.as_mut_ptr(), buf.len() as i32);
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

/// 读取 "AutoCAD.rXX" 格式的数据：里面是若干个以 NUL 分隔的 UTF-16 路径，
/// 返回第一个真实存在的文件（通常是 `%TEMP%\A$Cxxxx.DWG`）。
unsafe fn read_utf16_paths_from_format(fmt: u32) -> Option<PathBuf> {
    let h = GetClipboardData(fmt);
    if h.is_null() {
        return None;
    }
    let size = GlobalSize(h);
    if size == 0 || size > 64 * 1024 {
        return None;
    }
    let p = GlobalLock(h) as *const u16;
    if p.is_null() {
        return None;
    }
    let units = size / 2;
    let slice = std::slice::from_raw_parts(p, units);
    let text = String::from_utf16_lossy(slice);
    GlobalUnlock(h);

    let mut fallback: Option<PathBuf> = None;
    for part in text.split('\0') {
        let s = part.trim().trim_matches('"').trim();
        if s.is_empty() {
            continue;
        }
        let cand = PathBuf::from(s);
        if cand.is_file() {
            return Some(cand);
        }
        // 路径存在性不重要：即使临时文件已失效也返回它，让上层给出明确提示
        if fallback.is_none()
            && s.len() >= 4
            && s.to_ascii_lowercase().ends_with(".dwg")
            && (s.contains(":\\") || s.contains(":/") || s.starts_with("\\\\"))
        {
            fallback = Some(cand);
        }
    }
    fallback
}

/// 读取 CF_UNICODETEXT（调用方已经打开剪切板）。
unsafe fn read_unicode_text_raw() -> Option<String> {
    let h = GetClipboardData(CF_UNICODETEXT);
    if h.is_null() {
        return None;
    }
    let p = GlobalLock(h) as *const u16;
    if p.is_null() {
        return None;
    }
    let mut len = 0usize;
    // guard against absurd sizes
    while len < 64 * 1024 * 1024 && *p.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(p, len);
    let out = String::from_utf16_lossy(slice);
    GlobalUnlock(h);
    Some(out)
}

pub fn seq_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

fn open_retry() -> bool {
    for _ in 0..25 {
        let ok = unsafe { OpenClipboard(std::ptr::null_mut()) };
        if ok != 0 {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn alloc_global(bytes: &[u8]) -> *mut core::ffi::c_void {
    let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len().max(1));
    if h.is_null() {
        return std::ptr::null_mut();
    }
    let p = GlobalLock(h);
    if p.is_null() {
        GlobalFree(h);
        return std::ptr::null_mut();
    }
    if !bytes.is_empty() {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p as *mut u8, bytes.len());
    }
    GlobalUnlock(h);
    h
}

/// 把转换结果写入剪切板（一次事务内）：
/// - `image/svg+xml`：SVG 源码（交给支持 SVG 的程序，矢量）；
/// - `PNG`：栅格化图片（支持 PNG 的程序，如浏览器、Office）；
/// - `CF_DIB`：32 位位图（WPS / Word / 画图等按「图片」粘贴）；
/// - `CF_HDROP`：指向保存的图片文件（优先 PNG，失败时回退 SVG 文件）。
///
/// 注意：**不再写入 `CF_UNICODETEXT`**。WPS 文字/表格在剪切板里同时存在文字和图片时
/// 默认优先粘贴文字，之前把 SVG 源码当文字写进去，导致粘到 WPS 里是一大段 XML；
/// 去掉文本格式后 WPS 会把它当图片粘贴。
pub fn write_all(
    svg: &str,
    raster: Option<&crate::raster::Raster>,
    drop_path: &Path,
) -> Result<(), String> {
    unsafe {
        if !open_retry() {
            return Err("无法打开剪切板".into());
        }
        EmptyClipboard();

        // 1) Registered custom format "image/svg+xml"（放最前，支持 SVG 的程序可直接取矢量图）
        let fmt = RegisterClipboardFormatW(wide("image/svg+xml").as_ptr());
        if fmt != 0 {
            let mut data = svg.as_bytes().to_vec();
            data.push(0);
            let hs = alloc_global(&data);
            if !hs.is_null() {
                if SetClipboardData(fmt, hs).is_null() {
                    GlobalFree(hs);
                }
            }
        }

        // 2) PNG 与 CF_DIB：给 WPS / Word 等只认位图的程序按图片粘贴
        if let Some(r) = raster {
            let png_fmt = RegisterClipboardFormatW(wide("PNG").as_ptr());
            if png_fmt != 0 {
                let hp = alloc_global(&r.png);
                if !hp.is_null() {
                    if SetClipboardData(png_fmt, hp).is_null() {
                        GlobalFree(hp);
                    }
                }
            }
            let hd = alloc_global(&r.dib);
            if !hd.is_null() {
                if SetClipboardData(CF_DIB, hd).is_null() {
                    GlobalFree(hd);
                }
            }
        }

        // 3) CF_HDROP with the saved image file (PNG when available, so that apps which
        //    handle file-drop paste—Explorer / WPS / Word—also get a picture, never text)
        let mut list: Vec<u16> = drop_path.as_os_str().encode_wide().collect();
        list.push(0);
        list.push(0);
        let header = 20usize;
        let total = header + list.len() * 2;
        let hd = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total);
        if !hd.is_null() {
            let p = GlobalLock(hd) as *mut u8;
            if !p.is_null() {
                // DROPFILES { pFiles: DWORD, pt: POINT, fNC: BOOL, fWide: BOOL }
                let mut hdr = [0u8; 20];
                hdr[0..4].copy_from_slice(&(20u32).to_le_bytes());
                hdr[16..20].copy_from_slice(&(1u32).to_le_bytes());
                std::ptr::copy_nonoverlapping(hdr.as_ptr(), p, 20);
                std::ptr::copy_nonoverlapping(list.as_ptr() as *const u8, p.add(20), list.len() * 2);
            }
            GlobalUnlock(hd);
            if SetClipboardData(CF_HDROP, hd).is_null() {
                GlobalFree(hd);
            }
        }

        CloseClipboard();
        Ok(())
    }
}

#[allow(dead_code)]
pub fn path_to_wide(p: &Path) -> Vec<u16> {
    OsStr::new(p).encode_wide().collect()
}
