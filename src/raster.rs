//! 把生成的 SVG 栅格化为 PNG / DIB，写入剪切板，
//! 让 WPS、Word、微信等只认「图片」格式的程序按图片粘贴，而不是粘贴成一堆 SVG 源码文字。

use std::sync::OnceLock;

use resvg::tiny_skia;
use resvg::usvg;

pub struct Raster {
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
    /// CF_DIB：BITMAPINFOHEADER(40 字节) + 32 位 BGRA 像素（bottom-up）
    pub dib: Vec<u8>,
}

/// 栅格化 SVG 为 PNG / DIB。
/// `target_width` 为输出位图长边的像素数（默认 2400，约等于 600 mm 宽图纸的 100 DPI）。
const MAX_SCALE: f32 = 8.0;
const MIN_SCALE: f32 = 0.05;

static FONT_RESOLVER: OnceLock<usvg::FontdbResolver> = OnceLock::new();

fn font_resolver() -> &'static usvg::FontdbResolver {
    FONT_RESOLVER.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        // 只加载 render.rs 里用到的几种字体，避免每次进程启动扫描整个字体目录（实测可省 4 秒以上）
        let font_dir = std::env::var_os("SYSTEMROOT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
            .join("Fonts");
        for name in [
            "simsun.ttc",
            "msyh.ttc",
            "msyhbd.ttc",
            "simhei.ttf",
            "arial.ttf",
            "arialbd.ttf",
            "times.ttf",
            "timesbd.ttf",
            "segoeuil.ttf",
            "segoeui.ttf",
        ] {
            let _ = db.load_font_file(font_dir.join(name));
        }
        if db.faces().next().is_none() {
            db.load_system_fonts(); // 理论上不会走到，兜底
        }
        db.set_serif_family("SimSun");
        db.set_sans_serif_family("Arial");
        db.set_monospace_family("Consolas");
        usvg::FontdbResolver::new(move || db)
    })
}

pub fn rasterize(svg: &str, target_width: u32) -> Result<Raster, String> {
    let opt = usvg::Options {
        font_family: "SimSun".to_string(),
        ..Default::default()
    };
    let resolvers = usvg::Resolvers {
        font: font_resolver(),
        ..Default::default()
    };
    let tree =
        usvg::Tree::from_str(svg, &opt, &resolvers).map_err(|e| format!("SVG 解析失败：{e}"))?;
    let size = tree.size();
    let (w0, h0) = (size.width(), size.height());
    if !(w0.is_finite() && h0.is_finite()) || w0 <= 0.0 || h0 <= 0.0 {
        return Err("SVG 尺寸无效".into());
    }
    let want = target_width.max(1) as f32;
    let scale = (want / w0.max(h0)).clamp(MIN_SCALE, MAX_SCALE);
    let w = ((w0 * scale).round() as u32).max(1);
    let h = ((h0 * scale).round() as u32).max(1);
    let mut pixmap =
        tiny_skia::Pixmap::new(w, h).ok_or_else(|| "创建位图缓冲区失败".to_string())?;
    pixmap.fill(tiny_skia::Color::WHITE);
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let png = pixmap
        .encode_png()
        .map_err(|e| format!("PNG 编码失败：{e}"))?;
    let dib = encode_dib(&pixmap);
    Ok(Raster {
        width: w,
        height: h,
        png,
        dib,
    })
}

fn encode_dib(pix: &tiny_skia::Pixmap) -> Vec<u8> {
    let w = pix.width();
    let h = pix.height();
    let row = w as usize * 4;
    let img_size = row * h as usize;
    let mut out = Vec::with_capacity(40 + img_size);
    // BITMAPINFOHEADER（40 字节）
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes()); // 正数：bottom-up
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // 32 bpp
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(img_size as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes()); // 72 DPI
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // clrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // clrImportant
    let data = pix.data(); // RGBA（预乘，白底不透明）
    for y in (0..h as usize).rev() {
        let src = &data[y * row..(y + 1) * row];
        for px in src.chunks_exact(4) {
            out.push(px[2]); // B
            out.push(px[1]); // G
            out.push(px[0]); // R
            out.push(255); // A
        }
    }
    out
}
