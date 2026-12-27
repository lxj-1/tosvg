//! DXF -> SVG renderer (2D, WCS planar).
//! Emits SVG in a flipped (y-down) coordinate space inside a root <g> that is
//! translated by the final bounding box, so primitives can be streamed without
//! knowing the bounds upfront.

use crate::dxf::{Dxf, Entity, Layer, Style};
use std::collections::HashSet;

const FS_FACTOR: f64 = 1.32; // cap-height -> font-size factor
const DEFAULT_LW: f64 = 0.25; // mm, when lineweight is "default"
/// 对齐/适应文字：目标比自然宽度宽时只做很小的横向拉伸（上限 1.12，避免竖笔画变粗像加粗），
/// 其余宽度用字间距补齐；目标更窄时整体压缩（笔画变细，接近原图窄字效果）。
const MAX_TEXT_STRETCH: f64 = 1.12;
const TEXT_FIT_EPS: f64 = 0.02;
/// 渲染线宽上限（mm）：图纸里有 0.35/0.5mm 等加粗线，复制到剪贴板时按屏幕显示的细线统一处理。
const MAX_STROKE_WIDTH: f64 = 0.25;

// ----------------------------------------------------------------------------
// Basic helpers
// ----------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub fn hex(&self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> Rgb {
    let c = v * s;
    let hh = (h.rem_euclid(360.0)) / 60.0;
    let x = c * (1.0 - ((hh % 2.0) - 1.0).abs());
    let (r1, g1, b1) = match hh as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    Rgb(
        ((r1 + m) * 255.0).round() as u8,
        ((g1 + m) * 255.0).round() as u8,
        ((b1 + m) * 255.0).round() as u8,
    )
}

/// AutoCAD Color Index -> RGB on a white background (7 maps to black).
/// Returns None for 0 (ByBlock) and 256 (ByLayer).
pub fn aci_rgb(idx: i32) -> Option<Rgb> {
    let c = match idx {
        1 => (255, 0, 0),
        2 => (255, 255, 0),
        3 => (0, 255, 0),
        4 => (0, 255, 255),
        5 => (0, 0, 255),
        6 => (255, 0, 255),
        7 => (0, 0, 0),
        8 => (65, 65, 65),
        9 => (128, 128, 128),
        10..=249 => {
            let k = idx - 10;
            let hue = (k / 10) as f64 * 15.0;
            let (s, v) = match k % 10 {
                0 => (1.0, 1.0),
                1 => (0.5, 1.0),
                2 => (1.0, 0.8),
                3 => (0.5, 0.8),
                4 => (1.0, 0.6),
                5 => (0.5, 0.6),
                6 => (1.0, 0.5),
                7 => (0.5, 0.5),
                8 => (1.0, 0.3),
                _ => (0.5, 0.3),
            };
            return Some(hsv_to_rgb(hue, s, v));
        }
        250..=255 => {
            let g = [51u8, 80, 105, 130, 190, 255][(idx - 250) as usize];
            (g, g, g)
        }
        _ => return None,
    };
    Some(Rgb(c.0, c.1, c.2))
}

fn fmt(v: f64) -> String {
    let r = (v * 1000.0).round() / 1000.0;
    if r == 0.0 || !r.is_finite() {
        return "0".into();
    }
    let s = format!("{:.3}", r);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_string()
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn em_width(ch: char) -> f64 {
    if (ch as u32) >= 0x2E80 {
        1.0
    } else if ch.is_ascii() {
        // Arial 常规字体的字符前进宽度（em），用于估算自然宽度
        match ch {
            ' ' => 0.278,
            '0'..='9' => 0.556,
            'A' => 0.667,
            'B' => 0.667,
            'C' => 0.722,
            'D' => 0.722,
            'E' => 0.667,
            'F' => 0.611,
            'G' => 0.778,
            'H' => 0.722,
            'I' => 0.278,
            'J' => 0.5,
            'K' => 0.667,
            'L' => 0.556,
            'M' => 0.833,
            'N' => 0.722,
            'O' => 0.778,
            'P' => 0.667,
            'Q' => 0.778,
            'R' => 0.722,
            'S' => 0.667,
            'T' => 0.611,
            'U' => 0.722,
            'V' => 0.667,
            'W' => 0.944,
            'X' => 0.667,
            'Y' => 0.667,
            'Z' => 0.611,
            'a' => 0.556,
            'b' => 0.556,
            'c' => 0.5,
            'd' => 0.556,
            'e' => 0.556,
            'f' => 0.278,
            'g' => 0.556,
            'h' => 0.556,
            'i' => 0.222,
            'j' => 0.222,
            'k' => 0.5,
            'l' => 0.222,
            'm' => 0.833,
            'n' => 0.556,
            'o' => 0.556,
            'p' => 0.556,
            'q' => 0.556,
            'r' => 0.333,
            's' => 0.5,
            't' => 0.278,
            'u' => 0.556,
            'v' => 0.5,
            'w' => 0.722,
            'x' => 0.5,
            'y' => 0.5,
            'z' => 0.5,
            '_' => 0.556,
            '-' => 0.333,
            '.' | ',' | ':' | ';' | '!' | '|' => 0.278,
            '(' | ')' | '[' | ']' => 0.333,
            '/' => 0.278,
            '+' | '=' | '<' | '>' => 0.584,
            '%' => 0.889,
            '#' | '$' | '&' | '@' => 0.7,
            _ => 0.556,
        }
    } else {
        0.6
    }
}

fn est_width(text: &str, font_size: f64) -> f64 {
    text.chars().map(|c| em_width(c) * font_size).sum()
}

fn decode_text_escapes(raw: &str) -> String {
    let cs: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        if cs[i] == '%' && i + 1 < cs.len() && cs[i + 1] == '%' {
            if i + 2 < cs.len() {
                match cs[i + 2] {
                    'd' | 'D' => {
                        out.push('°');
                        i += 3;
                        continue;
                    }
                    'p' | 'P' => {
                        out.push('±');
                        i += 3;
                        continue;
                    }
                    'c' | 'C' => {
                        out.push('⌀');
                        i += 3;
                        continue;
                    }
                    '%' => {
                        out.push('%');
                        i += 3;
                        continue;
                    }
                    'u' | 'U' | 'o' | 'O' => {
                        i += 3;
                        continue;
                    }
                    _ => {}
                }
            }
        }
        if cs[i] == '\\' && i + 6 < cs.len() && (cs[i + 1] == 'U' || cs[i + 1] == 'u') && cs[i + 2] == '+' {
            let hex: String = cs[i + 3..i + 7].iter().collect();
            if let Ok(v) = u32::from_str_radix(&hex, 16) {
                if let Some(ch) = char::from_u32(v) {
                    out.push(ch);
                    i += 7;
                    continue;
                }
            }
        }
        out.push(cs[i]);
        i += 1;
    }
    out
}

fn font_family(style: Option<&Style>) -> String {
    let f = style.map(|s| s.font.to_lowercase()).unwrap_or_default();
    // AutoCAD 的 txt/simplex/romans 等 SHX 字体是单线笔画字体，视觉上接近细体；
    // 这里用 Segoe UI 的 Light 字重（font-weight=300）更接近原图细线条，
    // 适配单元格宽度而横向拉伸时也不容易显得加粗。
    const LIGHT_SANS: &str = "'Segoe UI', 'Microsoft YaHei', 'SimSun', Arial, Helvetica, sans-serif";
    let fam = if f.contains("simsun") || f.contains("nsimsun") {
        "SimSun, NSimSun, 'Microsoft YaHei', serif"
    } else if f.contains("arial") {
        "Arial, Helvetica, sans-serif"
    } else if f.contains("swiss") {
        LIGHT_SANS
    } else if f.contains("romand") || f.contains("romant") || f.contains("times") {
        "'Times New Roman', SimSun, serif"
    } else if f.contains("txt") || f.contains("simplex") || f.contains("romans") {
        LIGHT_SANS
    } else {
        LIGHT_SANS
    };
    fam.to_string()
}

/// 选用 Segoe UI 细体的字族时，用 font-weight=300 命中 Light 字重；
/// 其它字族（Arial 等没有 Light 字重的）不加，避免被渲染成粗体。
fn font_weight_attr(family: &str) -> &'static str {
    if family.starts_with("'Segoe UI'") {
        " font-weight=\"300\""
    } else {
        ""
    }
}

fn bulge_to_arc(p1: (f64, f64), p2: (f64, f64), b: f64) -> Option<(f64, f64, f64, f64, f64)> {
    // returns (cx, cy, r, start_angle_deg, sweep_deg)
    if b.abs() < 1e-12 {
        return None;
    }
    let dx = p2.0 - p1.0;
    let dy = p2.1 - p1.1;
    let d = (dx * dx + dy * dy).sqrt();
    if d < 1e-12 {
        return None;
    }
    let theta = 4.0 * b.atan(); // radians, signed
    let k = (d / 2.0) * (1.0 - b * b) / (2.0 * b);
    let mx = (p1.0 + p2.0) / 2.0;
    let my = (p1.1 + p2.1) / 2.0;
    let cx = mx + (-dy / d) * k;
    let cy = my + (dx / d) * k;
    let r = ((p1.0 - cx).powi(2) + (p1.1 - cy).powi(2)).sqrt();
    let a1 = (p1.1 - cy).atan2(p1.0 - cx).to_degrees();
    Some((cx, cy, r, a1, theta.to_degrees()))
}

// ----------------------------------------------------------------------------
// Affine transform: x' = a x + c y + e ; y' = b x + d y + f
// ----------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub struct Xf {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Xf {
    pub const IDENTITY: Xf = Xf {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };
    fn translate(tx: f64, ty: f64) -> Xf {
        Xf {
            e: tx,
            f: ty,
            ..Xf::IDENTITY
        }
    }
    fn scale(sx: f64, sy: f64) -> Xf {
        Xf {
            a: sx,
            d: sy,
            ..Xf::IDENTITY
        }
    }
    fn rotate(deg: f64) -> Xf {
        let r = deg.to_radians();
        let (s, c) = r.sin_cos();
        Xf {
            a: c,
            b: s,
            c: -s,
            d: c,
            e: 0.0,
            f: 0.0,
        }
    }
    fn then(&self, parent: &Xf) -> Xf {
        Xf {
            a: parent.a * self.a + parent.c * self.b,
            b: parent.b * self.a + parent.d * self.b,
            c: parent.a * self.c + parent.c * self.d,
            d: parent.b * self.c + parent.d * self.d,
            e: parent.a * self.e + parent.c * self.f + parent.e,
            f: parent.b * self.e + parent.d * self.f + parent.f,
        }
    }
    fn pt(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }
    fn vec(&self, x: f64, y: f64) -> (f64, f64) {
        (self.a * x + self.c * y, self.b * x + self.d * y)
    }
    fn det(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }
    fn scale_abs(&self) -> f64 {
        self.det().abs().sqrt()
    }
    fn rot_deg(&self) -> f64 {
        self.b.atan2(self.a).to_degrees()
    }
}

// ----------------------------------------------------------------------------
// Renderer
// ----------------------------------------------------------------------------

#[derive(Clone)]
struct Props {
    layer: String,
    color: Rgb,
    lw: f64,
    dash: Option<Vec<f64>>,
}

/// 渲染开关（来自「输出设置」）。
#[derive(Clone, Copy, Debug)]
pub struct RenderOptions {
    /// 是否保留图纸粗线（按 DXF 线宽渲染）；false 时统一按细线渲染。
    pub keep_lineweight: bool,
    /// 是否保留图层/实体颜色；false 时全部输出黑色。
    pub keep_colors: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        RenderOptions {
            keep_lineweight: false,
            keep_colors: false,
        }
    }
}

/// 缓存的直线段（输出坐标，y 已翻转），用于合并共线重叠的重复线段。
#[derive(Clone)]
struct StraightSeg {
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    color: Rgb,
    lw: f64,
}

struct Renderer<'a> {
    dxf: &'a Dxf,
    opts: RenderOptions,
    straight: Vec<StraightSeg>,
    uid: usize,
    defs: Vec<String>,
    body: String,
    /// 已输出的描边路径（几何 + 颜色 + 线宽 + 虚线），用于跳过完全重复的实体：
    /// 同一路径反复描边会因抗锯齿叠加而变黑变粗。
    seen_strokes: HashSet<String>,
    // bounds in output (flipped) coordinates
    bminx: f64,
    bminy: f64,
    bmaxx: f64,
    bmaxy: f64,
    dimasz: f64,
    ltscale: f64,
}

pub fn dxf_to_svg(dxf: &Dxf, opts: RenderOptions) -> String {
    let mut r = Renderer {
        dxf,
        opts,
        straight: Vec::new(),
        uid: 0,
        defs: Vec::new(),
        body: String::new(),
        seen_strokes: HashSet::new(),
        bminx: f64::INFINITY,
        bminy: f64::INFINITY,
        bmaxx: f64::NEG_INFINITY,
        bmaxy: f64::NEG_INFINITY,
        dimasz: dxf.var_f("$DIMASZ", 2.5).max(0.1),
        ltscale: dxf.var_f("$LTSCALE", 1.0),
    };
    for e in &dxf.entities {
        r.render_entity(e, &Xf::IDENTITY, None, 0);
    }
    r.finish()
}

impl<'a> Renderer<'a> {
    // ---- bounds / primitives -------------------------------------------------
    fn add_bounds(&mut self, x: f64, y: f64) {
        // x, y are final DXF coordinates; store flipped
        let fy = -y;
        if x < self.bminx {
            self.bminx = x;
        }
        if x > self.bmaxx {
            self.bmaxx = x;
        }
        if fy < self.bminy {
            self.bminy = fy;
        }
        if fy > self.bmaxy {
            self.bmaxy = fy;
        }
    }

    /// Add point to bounds and return its "x,y" string in output (flipped) coords.
    fn op(&mut self, p: (f64, f64)) -> String {
        self.add_bounds(p.0, p.1);
        format!("{},{}", fmt(p.0), fmt(-p.1))
    }

    fn arc_bounds(&mut self, cx: f64, cy: f64, r: f64, a_start: f64, sweep: f64) {
        let rad = std::f64::consts::PI / 180.0;
        self.add_bounds(cx + r * (a_start * rad).cos(), cy + r * (a_start * rad).sin());
        let a_end = a_start + sweep;
        self.add_bounds(cx + r * (a_end * rad).cos(), cy + r * (a_end * rad).sin());
        for k in 0..4 {
            let ang = k as f64 * 90.0;
            let inside = if sweep > 0.0 {
                let d = (ang - a_start).rem_euclid(360.0);
                d > 1e-9 && d < sweep - 1e-9
            } else {
                let d = (a_start - ang).rem_euclid(360.0);
                d > 1e-9 && d < -sweep - 1e-9
            };
            if inside {
                self.add_bounds(
                    cx + r * (ang * rad).cos(),
                    cy + r * (ang * rad).sin(),
                );
            }
        }
    }

    fn dash_attr(&self, dash: &Option<Vec<f64>>) -> String {
        match dash {
            Some(v) if !v.is_empty() => {
                let vals: Vec<String> = v.iter().map(|x| fmt(*x)).collect();
                let cap = if v.iter().any(|x| *x < 1e-9) {
                    " stroke-linecap=\"round\""
                } else {
                    ""
                };
                format!(" stroke-dasharray=\"{}\"{}", vals.join(" "), cap)
            }
            _ => String::new(),
        }
    }

    fn eff_lw(&self, lw: f64) -> f64 {
        if self.opts.keep_lineweight {
            lw.clamp(0.02, 5.0)
        } else {
            lw.clamp(0.05, MAX_STROKE_WIDTH)
        }
    }

    /// 收集一条直线段（DXF 最终坐标），统一做共线重叠合并后再输出。
    fn queue_line(
        &mut self,
        a: (f64, f64),
        b: (f64, f64),
        color: Rgb,
        lw: f64,
        dash: &Option<Vec<f64>>,
    ) {
        if (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9 {
            return;
        }
        self.add_bounds(a.0, a.1);
        self.add_bounds(b.0, b.1);
        let lw = self.eff_lw(lw);
        if dash.is_some() {
            // 虚线不合并（合并会改变虚线相位）
            let d = format!("M{},{} L{},{}", fmt(a.0), fmt(-a.1), fmt(b.0), fmt(-b.1));
            self.push_stroke(&d, color, lw, dash);
            return;
        }
        self.straight.push(StraightSeg {
            x1: a.0,
            y1: -a.1,
            x2: b.0,
            y2: -b.1,
            color,
            lw,
        });
    }

    /// 合并共线且重叠/相接的直线段：同一位置被重复描边（LINE 与 LWPOLYLINE 边、重复实体等）
    /// 只输出一条路径，避免抗锯齿叠加导致看起来变粗、变黑。
    fn flush_straight(&mut self) {
        use std::collections::HashMap;
        let segs = std::mem::take(&mut self.straight);
        if segs.is_empty() {
            return;
        }
        // key: 颜色 + 线宽 + 量化方向(1e-6 rad) + 量化法向偏移(0.001 mm)
        #[derive(Hash, PartialEq, Eq)]
        struct Key {
            color: (u8, u8, u8),
            lw: i64,
            ang: i64,
            off: i64,
        }
        struct Group {
            ux: f64,
            uy: f64,
            nx: f64,
            ny: f64,
            c: f64,
            color: Rgb,
            lw: f64,
            iv: Vec<(f64, f64)>,
        }
        let mut groups: HashMap<Key, Group> = HashMap::new();
        for seg in segs {
            let dx = seg.x2 - seg.x1;
            let dy = seg.y2 - seg.y1;
            let len = (dx * dx + dy * dy).sqrt();
            if len < 1e-9 {
                continue;
            }
            let (mut ux, mut uy) = (dx / len, dy / len);
            // 规范方向：x 正向，或竖直时 y 正向
            if ux < -1e-12 || (ux.abs() <= 1e-12 && uy < 0.0) {
                ux = -ux;
                uy = -uy;
            }
            let nx = -uy;
            let ny = ux;
            let c = nx * seg.x1 + ny * seg.y1;
            let ang = (uy.atan2(ux) * 1e6).round() as i64;
            let off = (c * 1000.0).round() as i64;
            let lwk = (seg.lw * 1000.0).round() as i64;
            let key = Key {
                color: (seg.color.0, seg.color.1, seg.color.2),
                lw: lwk,
                ang,
                off,
            };
            let t1 = ux * seg.x1 + uy * seg.y1;
            let t2 = ux * seg.x2 + uy * seg.y2;
            let (t0, t1) = if t1 <= t2 { (t1, t2) } else { (t2, t1) };
            groups
                .entry(key)
                .or_insert_with(|| Group {
                    ux,
                    uy,
                    nx,
                    ny,
                    c,
                    color: seg.color,
                    lw: seg.lw,
                    iv: Vec::new(),
                })
                .iv
                .push((t0, t1));
        }
        for (_, mut g) in groups {
            g.iv.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            let mut merged: Vec<(f64, f64)> = Vec::with_capacity(g.iv.len());
            for (a, b) in g.iv {
                if let Some(last) = merged.last_mut() {
                    if a <= last.1 + 1e-4 {
                        if b > last.1 {
                            last.1 = b;
                        }
                        continue;
                    }
                }
                merged.push((a, b));
            }
            for (t0, t1) in merged {
                let p0 = (g.nx * g.c + g.ux * t0, g.ny * g.c + g.uy * t0);
                let p1 = (g.nx * g.c + g.ux * t1, g.ny * g.c + g.uy * t1);
                let d = format!("M{},{} L{},{}", fmt(p0.0), fmt(p0.1), fmt(p1.0), fmt(p1.1));
                self.push_stroke(&d, g.color, g.lw, &None);
            }
        }
    }

    fn push_stroke(&mut self, d: &str, color: Rgb, lw: f64, dash: &Option<Vec<f64>>) {
        let sw = fmt(self.eff_lw(lw));
        let da = self.dash_attr(dash);
        let key = format!("{}|{}|{}|{}", d, color.hex(), sw, da);
        if !self.seen_strokes.insert(key) {
            return;
        }
        self.body.push_str(&format!(
            "<path d=\"{}\" stroke=\"{}\" stroke-width=\"{}\"{}/>\n",
            d,
            color.hex(),
            sw,
            da
        ));
    }

    /// Append an SVG arc segment " A ..." for an arc given in pre-transform
    /// coordinates (center, radius, start angle deg, signed sweep deg CCW).
    fn arc_append(
        &mut self,
        d: &mut String,
        cx: f64,
        cy: f64,
        r: f64,
        a1: f64,
        sweep: f64,
        xf: &Xf,
    ) {
        let rad = std::f64::consts::PI / 180.0;
        let c = xf.pt(cx, cy);
        let s = if xf.det() < 0.0 { -1.0 } else { 1.0 };
        let r2 = r * xf.scale_abs();
        // 全部在变换后的 DXF 坐标系里算：起点方向由变换后的半径向量决定，
        // 弧的扫掠角只按镜像（行列式符号）翻转；输出时再由 self.op 翻转 y。
        let v = xf.vec(r * (a1 * rad).cos(), r * (a1 * rad).sin());
        let a0 = v.1.atan2(v.0).to_degrees();
        let sw = s * sweep;
        let a_end = a0 + sw;
        let p2 = (
            c.0 + r2 * (a_end * rad).cos(),
            c.1 + r2 * (a_end * rad).sin(),
        );
        let large = if sw.abs() > 180.0 { 1 } else { 0 };
        // 输出坐标 y 轴向下，DXF 里逆时针（sw>0）在 SVG 中是 sweep-flag=0
        let flag = if sw > 0.0 { 0 } else { 1 };
        self.arc_bounds(c.0, c.1, r2, a0, sw);
        d.push_str(&format!(
            " A{} {} 0 {} {} {}",
            fmt(r2),
            fmt(r2),
            large,
            flag,
            self.op(p2)
        ));
    }

    // ---- style resolution ----------------------------------------------------
    fn resolve(&self, e: &Entity, parent: Option<&Props>) -> Option<Props> {
        if e.get_f(60).map(|v| v != 0.0).unwrap_or(false) {
            return None;
        }
        let raw_layer = e.get(8).unwrap_or("0").to_string();
        let layer_name = match parent {
            Some(p) if raw_layer == "0" => p.layer.clone(),
            _ => raw_layer,
        };
        let layer = self
            .dxf
            .layers
            .get(&layer_name)
            .cloned()
            .unwrap_or_else(|| Layer {
                name: layer_name.clone(),
                ..Layer::default()
            });
        if !layer.plot {
            return None;
        }
        if layer.color < 0 {
            return None;
        }
        let layer_rgb = aci_rgb(layer.color).unwrap_or(Rgb(0, 0, 0));
        let color = if let Some(tc) = e.get_f(420) {
            let v = tc as i64 as u32;
            Rgb(((v >> 16) & 0xff) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8)
        } else {
            match e.get(62).and_then(|s| s.trim().parse::<i32>().ok()) {
                Some(0) => parent.map(|p| p.color).unwrap_or(layer_rgb),
                Some(c) if c < 0 => return None,
                Some(c) => aci_rgb(c).unwrap_or(layer_rgb),
                None => layer_rgb,
            }
        };
        // lineweight
        let lw = match e.get(370).and_then(|s| s.trim().parse::<i32>().ok()) {
            Some(v) if v > 0 => v as f64 / 100.0,
            _ => {
                if layer.lw > 0 {
                    layer.lw as f64 / 100.0
                } else {
                    DEFAULT_LW
                }
            }
        };
        let lw = if let Some(v) = e.get(370).and_then(|s| s.trim().parse::<i32>().ok()) {
            if v == 0 {
                0.05
            } else {
                lw
            }
        } else {
            lw
        };
        // linetype
        let lt_raw = e.get(6).map(|s| s.to_string());
        let dash = match lt_raw.as_deref() {
            Some(x) if x.eq_ignore_ascii_case("BYBLOCK") => parent.and_then(|p| p.dash.clone()),
            Some(x) if x.eq_ignore_ascii_case("BYLAYER") => self.ltype_dash(&layer.ltype, e),
            Some(x) if !x.is_empty() => self.ltype_dash(x, e),
            _ => self.ltype_dash(&layer.ltype, e),
        };
        let color = if self.opts.keep_colors {
            color
        } else {
            Rgb(0, 0, 0)
        };
        Some(Props {
            layer: layer_name,
            color,
            lw,
            dash,
        })
    }

    fn ltype_dash(&self, name: &str, e: &Entity) -> Option<Vec<f64>> {
        let lt = self.dxf.ltypes.get(name)?;
        if lt.pattern.is_empty() {
            return None;
        }
        let s = self.ltscale * e.get_or(48, 1.0);
        let vals: Vec<f64> = lt.pattern.iter().map(|v| (v * s).abs()).collect();
        if vals.iter().all(|v| *v <= 1e-12) {
            None
        } else {
            Some(vals)
        }
    }

    // ---- entity dispatch ------------------------------------------------------
    fn render_entity(&mut self, e: &Entity, xf: &Xf, parent: Option<&Props>, depth: usize) {
        if depth > 12 {
            return;
        }
        let kind = e.kind.as_str();
        if matches!(kind, "POINT" | "ENDBLK" | "SEQEND" | "ATTDEF" | "VIEWPORT" | "IMAGE") {
            return;
        }
        let st = match self.resolve(e, parent) {
            Some(s) => s,
            None => return,
        };
        match kind {
            "LINE" => {
                let p1 = (e.get_f(10).unwrap_or(0.0), e.get_f(20).unwrap_or(0.0));
                let p2 = (e.get_f(11).unwrap_or(0.0), e.get_f(21).unwrap_or(0.0));
                let mut a = xf.pt(p1.0, p1.1);
                let mut b = xf.pt(p2.0, p2.1);
                // 规范化正反方向，使 A→B 与 B→A 的重复线段落到同一路径 key 上
                if (a.0, a.1) > (b.0, b.1) {
                    std::mem::swap(&mut a, &mut b);
                }
                self.queue_line(a, b, st.color, st.lw, &st.dash);
            }
            "CIRCLE" => {
                let cx = e.get_f(10).unwrap_or(0.0);
                let cy = e.get_f(20).unwrap_or(0.0);
                let r = e.get_f(40).unwrap_or(0.0);
                if r <= 0.0 {
                    return;
                }
                let c = xf.pt(cx, cy);
                let r2 = r * xf.scale_abs();
                self.add_bounds(c.0 - r2, c.1 - r2);
                self.add_bounds(c.0 + r2, c.1 + r2);
                let da = self.dash_attr(&st.dash);
                self.body.push_str(&format!(
                    "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" stroke=\"{}\" stroke-width=\"{}\"{}/>\n",
                    fmt(c.0),
                    fmt(-c.1),
                    fmt(r2),
                    st.color.hex(),
                    fmt(self.eff_lw(st.lw)),
                    da
                ));
            }
            "ARC" => {
                let cx = e.get_f(10).unwrap_or(0.0);
                let cy = e.get_f(20).unwrap_or(0.0);
                let r = e.get_f(40).unwrap_or(0.0);
                if r <= 0.0 {
                    return;
                }
                let a1 = e.get_f(50).unwrap_or(0.0);
                let a2 = e.get_f(51).unwrap_or(0.0);
                let mut sweep = (a2 - a1).rem_euclid(360.0);
                if sweep < 1e-9 {
                    sweep = 360.0;
                }
                let c = xf.pt(cx, cy);
                let s = if xf.det() < 0.0 { -1.0 } else { 1.0 };
                let rot = xf.rot_deg();
                let r2 = r * xf.scale_abs();
                let a_out = -rot - s * a1;
                let sw_out = -s * sweep;
                let rad = std::f64::consts::PI / 180.0;
                let p1 = (c.0 + r2 * (a_out * rad).cos(), c.1 + r2 * (a_out * rad).sin());
                let p2 = (
                    c.0 + r2 * ((a_out + sw_out) * rad).cos(),
                    c.1 + r2 * ((a_out + sw_out) * rad).sin(),
                );
                let large = if sw_out.abs() > 180.0 { 1 } else { 0 };
                let flag = if sw_out > 0.0 { 1 } else { 0 };
                let mut d = String::from("M");
                d.push_str(&self.op(p1));
                self.arc_bounds(c.0, c.1, r2, a_out, sw_out);
                if (sw_out.abs() - 360.0).abs() < 1e-6 {
                    // full circle arc: split into two halves
                    let mid = (a_out + sw_out / 2.0) * rad;
                    let pm = (c.0 + r2 * mid.cos(), c.1 + r2 * mid.sin());
                    d.push_str(&format!(" A{} {} 0 1 {} {}", fmt(r2), fmt(r2), flag, self.op(pm)));
                    d.push_str(&format!(" A{} {} 0 1 {} {}", fmt(r2), fmt(r2), flag, self.op(p1)));
                } else {
                    d.push_str(&format!(
                        " A{} {} 0 {} {} {}",
                        fmt(r2),
                        fmt(r2),
                        large,
                        flag,
                        self.op(p2)
                    ));
                }
                self.push_stroke(&d, st.color, st.lw, &st.dash);
            }
            "LWPOLYLINE" => self.emit_lwpolyline(e, xf, &st),
            "SPLINE" => self.emit_spline(e, xf, &st),
            "SOLID" | "TRACE" => self.emit_solid(e, xf, &st),
            "TEXT" => self.emit_text(e, xf, &st),
            "MTEXT" => self.emit_mtext(e, xf, &st),
            "INSERT" => {
                let bname = match e.get(2) {
                    Some(s) => s,
                    None => return,
                };
                let block = match self.dxf.blocks.get(bname) {
                    Some(b) => b.clone(),
                    None => return,
                };
                let ix = e.get_f(10).unwrap_or(0.0);
                let iy = e.get_f(20).unwrap_or(0.0);
                let sx = e.get_f(41).unwrap_or(1.0);
                let sy = e.get_f(42).unwrap_or(1.0);
                let rot = e.get_or(50, 0.0);
                let local = Xf::translate(-block.base_x, -block.base_y)
                    .then(&Xf::scale(sx, sy))
                    .then(&Xf::rotate(rot))
                    .then(&Xf::translate(ix, iy));
                let child = local.then(xf);
                for ce in &block.entities {
                    self.render_entity(ce, &child, Some(&st), depth + 1);
                }
            }
            "DIMENSION" => {
                // Geometry lives in the anonymous block referenced by group 2,
                // stored already in world coordinates.
                let bname = match e.get(2) {
                    Some(s) => s,
                    None => return,
                };
                let block = match self.dxf.blocks.get(bname) {
                    Some(b) => b.clone(),
                    None => return,
                };
                for ce in &block.entities {
                    self.render_entity(ce, xf, Some(&st), depth + 1);
                }
            }
            "LEADER" => self.emit_leader(e, xf, &st),
            "HATCH" => self.emit_hatch(e, xf, &st),
            _ => {}
        }
    }

    // ---- LWPOLYLINE -----------------------------------------------------------
    fn emit_lwpolyline(&mut self, e: &Entity, xf: &Xf, st: &Props) {
        let mut verts: Vec<[f64; 3]> = Vec::new();
        let mut max_w = 0.0f64;
        for (c, v) in &e.pairs {
            match *c {
                10 => verts.push([v.trim().parse().unwrap_or(0.0), 0.0, 0.0]),
                20 => {
                    if let Some(l) = verts.last_mut() {
                        l[1] = v.trim().parse().unwrap_or(0.0);
                    }
                }
                40 | 41 | 43 => {
                    let w = v.trim().parse::<f64>().unwrap_or(0.0);
                    if w > max_w {
                        max_w = w;
                    }
                }
                42 => {
                    if let Some(l) = verts.last_mut() {
                        l[2] = v.trim().parse().unwrap_or(0.0);
                    }
                }
                _ => {}
            }
        }
        let n = verts.len();
        if n < 2 {
            return;
        }
        let closed = (e.get_f(70).unwrap_or(0.0) as i32) & 1 != 0;
        let all_straight = max_w <= 0.0 && verts.iter().all(|v| v[2].abs() < 1e-12);
        if all_straight {
            let segs = if closed { n } else { n - 1 };
            for i in 0..segs {
                let v1 = verts[i];
                let v2 = verts[(i + 1) % n];
                let p1 = xf.pt(v1[0], v1[1]);
                let p2 = xf.pt(v2[0], v2[1]);
                self.queue_line(p1, p2, st.color, st.lw, &st.dash);
            }
            return;
        }
        let start = xf.pt(verts[0][0], verts[0][1]);
        let mut d = String::from("M");
        d.push_str(&self.op(start));
        let segs = if closed { n } else { n - 1 };
        for i in 0..segs {
            let v1 = verts[i];
            let v2 = verts[(i + 1) % n];
            let p1 = (v1[0], v1[1]);
            let p2 = (v2[0], v2[1]);
            if v1[2].abs() < 1e-12 {
                let q = xf.pt(p2.0, p2.1);
                d.push_str(" L");
                d.push_str(&self.op(q));
            } else if let Some((cx, cy, r, a1, sweep)) = bulge_to_arc(p1, p2, v1[2]) {
                self.arc_append(&mut d, cx, cy, r, a1, sweep, xf);
            } else {
                let q = xf.pt(p2.0, p2.1);
                d.push_str(" L");
                d.push_str(&self.op(q));
            }
        }
        if closed {
            d.push('Z');
        }
        let lw = if max_w > 0.0 {
            max_w * xf.scale_abs()
        } else {
            st.lw
        };
        self.push_stroke(&d, st.color, lw, &st.dash);
    }

    // ---- SPLINE ---------------------------------------------------------------
    fn emit_spline(&mut self, e: &Entity, xf: &Xf, st: &Props) {
        let degree = e.get_f(71).unwrap_or(3.0).max(1.0) as usize;
        let mut knots: Vec<f64> = Vec::new();
        for s in e.all(40) {
            if let Ok(v) = s.trim().parse::<f64>() {
                knots.push(v);
            }
        }
        let mut ctrl: Vec<(f64, f64)> = Vec::new();
        let mut fit: Vec<(f64, f64)> = Vec::new();
        for (c, v) in &e.pairs {
            let val = v.trim().parse::<f64>().unwrap_or(0.0);
            match *c {
                10 => ctrl.push((val, 0.0)),
                20 => {
                    if let Some(l) = ctrl.last_mut() {
                        l.1 = val;
                    }
                }
                11 => fit.push((val, 0.0)),
                21 => {
                    if let Some(l) = fit.last_mut() {
                        l.1 = val;
                    }
                }
                _ => {}
            }
        }
        let mut pts: Vec<(f64, f64)> = Vec::new();
        let n = ctrl.len();
        if n >= degree + 1 && knots.len() == n + degree + 1 {
            for span in degree..n {
                let t0 = knots[span];
                let t1 = knots[span + 1];
                if t1 - t0 <= 1e-12 {
                    continue;
                }
                let steps = 10usize;
                for s in 0..steps {
                    let t = t0 + (t1 - t0) * (s as f64) / (steps as f64);
                    pts.push(deboor(&ctrl, &knots, degree, t));
                }
            }
            pts.push(deboor(&ctrl, &knots, degree, knots[n]));
        } else if !ctrl.is_empty() {
            pts = ctrl;
        } else if !fit.is_empty() {
            pts = fit;
        }
        if pts.len() < 2 {
            return;
        }
        let mut d = String::from("M");
        let p0 = xf.pt(pts[0].0, pts[0].1);
        d.push_str(&self.op(p0));
        for p in &pts[1..] {
            let q = xf.pt(p.0, p.1);
            d.push_str(" L");
            d.push_str(&self.op(q));
        }
        self.push_stroke(&d, st.color, st.lw, &st.dash);
    }

    // ---- SOLID / TRACE ---------------------------------------------------------
    fn emit_solid(&mut self, e: &Entity, xf: &Xf, st: &Props) {
        let p = |cx: i32, cy: i32| {
            (
                e.get_f(cx).unwrap_or(0.0),
                e.get_f(cy).unwrap_or(0.0),
            )
        };
        let p1 = p(10, 20);
        let p2 = p(11, 21);
        let p3 = p(12, 22);
        let p4 = if e.has(13) { p(13, 23) } else { p3 };
        let raw = [p1, p2, p4, p3];
        let mut pts: Vec<(f64, f64)> = Vec::new();
        for q in raw {
            if !pts.iter().any(|z| (z.0 - q.0).abs() < 1e-9 && (z.1 - q.1).abs() < 1e-9) {
                pts.push(q);
            }
        }
        if pts.len() < 3 {
            return;
        }
        let mut d = String::new();
        for (i, q) in pts.iter().enumerate() {
            let t = xf.pt(q.0, q.1);
            if i == 0 {
                d.push('M');
                d.push_str(&self.op(t));
            } else {
                d.push_str(" L");
                d.push_str(&self.op(t));
            }
        }
        d.push('Z');
        self.body.push_str(&format!(
            "<path d=\"{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"0.01\"/>\n",
            d,
            st.color.hex(),
            st.color.hex()
        ));
    }

    // ---- TEXT -----------------------------------------------------------------
    fn emit_text(&mut self, e: &Entity, xf: &Xf, st: &Props) {
        let raw = e.get(1).unwrap_or("");
        if raw.is_empty() {
            return;
        }
        let text = decode_text_escapes(raw);
        if text.trim().is_empty() {
            return;
        }
        let h = e.get_or(40, 2.5);
        if h <= 0.0 {
            return;
        }
        let style = self.dxf.styles.get(e.get(7).unwrap_or("Standard"));
        let wf_ent = e.get_f(41).filter(|v| *v > 0.0);
        let wf = wf_ent.or_else(|| style.map(|s| s.wf)).unwrap_or(1.0);
        let font = font_family(style);
        let halign = e.get_f(72).unwrap_or(0.0) as i32;
        let valign = e.get_f(73).unwrap_or(0.0) as i32;
        let p10 = (e.get_f(10).unwrap_or(0.0), e.get_f(20).unwrap_or(0.0));
        let p11 = match (e.get_f(11), e.get_f(21)) {
            (Some(x), Some(y)) => Some((x, y)),
            _ => None,
        };
        let scale = xf.scale_abs();
        let cap = h * scale;
        let fs = cap * FS_FACTOR;
        if fs <= 0.0 {
            return;
        }
        let mut rot = e.get_or(50, 0.0) + xf.rot_deg();
        let mut anchor_pt = p10;
        let mut anchor = "start";
        let mut text_len: Option<f64> = None;
        let mut eff_wf = wf;
        let mut dy_cap = 0.0f64;
        if halign == 5 || halign == 3 {
            let mut done = false;
            if let Some(q) = p11 {
                let dx = q.0 - p10.0;
                let dy = q.1 - p10.1;
                let len = (dx * dx + dy * dy).sqrt();
                if len > 1e-9 {
                    // 基线方向 = p10 → p11 的向量方向（与组码 50 一致：从 +X 逆时针）
                    rot = dy.atan2(dx).to_degrees() + xf.rot_deg();
                    text_len = Some(len * scale);
                    eff_wf = 1.0;
                    anchor_pt = p10;
                    done = true;
                }
            }
            if !done {
                anchor = "start";
            }
        } else {
            if halign != 0 || valign != 0 {
                if let Some(q) = p11 {
                    anchor_pt = q;
                }
            }
            anchor = match halign {
                1 | 4 => "middle",
                2 => "end",
                _ => "start",
            };
            dy_cap = match valign {
                2 => 0.5,
                3 => 1.0,
                _ => 0.0,
            };
        }
        let a = xf.pt(anchor_pt.0, anchor_pt.1);
        let dy_local = dy_cap * cap;
        let mut w_attr = if text_len.is_none() {
            format!(" scale({} 1)", fmt(eff_wf))
        } else {
            String::new()
        };
        // 对齐/适应文字：需要把文字排到 p10→p11 的指定宽度内。
        // 不能用横向缩放来拉宽：SVG 轮廓字体横向拉伸会把竖笔画一起拉粗，看起来像加粗。
        // 目标更宽时只用 lengthAdjust="spacing" 拉开字间距；目标更窄时整体压缩（笔画变细）。
        let mut tl_attr = String::new();
        if let Some(l) = text_len {
            let nat = est_width(&text, fs);
            if nat > 1e-9 {
                let ratio = l / nat;
                if ratio > 1.0 + TEXT_FIT_EPS {
                    let kx = ratio.min(MAX_TEXT_STRETCH);
                    let n = text.chars().count().max(1) as f64;
                    let ls = (l / kx - nat) / n;
                    if (kx - 1.0).abs() > 1e-4 {
                        w_attr = format!(" scale({} 1)", fmt(kx));
                    }
                    if ls > 1e-6 {
                        tl_attr = format!(" letter-spacing=\"{}\"", fmt(ls));
                    }
                } else if ratio < 1.0 - TEXT_FIT_EPS {
                    tl_attr = format!(
                        " textLength=\"{}\" lengthAdjust=\"spacingAndGlyphs\"",
                        fmt(l)
                    );
                }
            }
        }
        let fw = font_weight_attr(&font);
        self.body.push_str(&format!(
            "<text transform=\"translate({} {}) rotate({}) translate(0 {}){}\" font-family=\"{}\"{} font-size=\"{}\" fill=\"{}\" text-anchor=\"{}\" xml:space=\"preserve\"{}>{}</text>\n",
            fmt(a.0),
            fmt(-a.1),
            fmt(-rot),
            fmt(dy_local),
            w_attr,
            font,
            fw,
            fmt(fs),
            st.color.hex(),
            anchor,
            tl_attr,
            esc(&text)
        ));
        // bounds estimate
        let est = match text_len {
            Some(l) => l,
            None => est_width(&text, h * FS_FACTOR) * wf * scale,
        };
        let (d0, d1) = match anchor {
            "middle" => (-est / 2.0, est / 2.0),
            "end" => (-est, 0.0),
            _ => (0.0, est),
        };
        let r = rot.to_radians();
        let ux = (r.cos(), r.sin());
        let upx = (-r.sin(), r.cos());
        for dx in [d0, d1] {
            for dyv in [-0.25 * cap - dy_local, cap - dy_local] {
                let px = a.0 + ux.0 * dx + upx.0 * dyv;
                let py = a.1 + ux.1 * dx + upx.1 * dyv;
                self.add_bounds(px, py);
            }
        }
        self.add_bounds(a.0, a.1);
    }

    // ---- MTEXT ----------------------------------------------------------------
    fn emit_mtext(&mut self, e: &Entity, xf: &Xf, st: &Props) {
        let raw: String = e
            .pairs
            .iter()
            .filter(|(c, _)| *c == 3 || *c == 1)
            .map(|(_, v)| v.as_str())
            .collect();
        if raw.is_empty() {
            return;
        }
        let h = e.get_or(40, 2.5);
        if h <= 0.0 {
            return;
        }
        let base_fs_local = h * FS_FACTOR;
        let chars = parse_mtext_chars(&raw, h);
        let width = e.get_f(41).unwrap_or(0.0);
        let lines = wrap_mchars(&chars, base_fs_local, width);
        let n = lines.len();
        let spacing = e.get_f(44).filter(|v| *v > 0.0).unwrap_or(1.0);
        let lh = h * 5.0 / 3.0 * spacing;
        let total_h = (n as f64 - 1.0) * lh + h;
        let attach_raw = e.get_f(71).unwrap_or(1.0) as i32;
        let attach = if (1..=9).contains(&attach_raw) {
            attach_raw
        } else {
            1
        };
        let vgrp = (attach - 1) / 3;
        let hgrp = (attach - 1) % 3;
        let first_base = match vgrp {
            0 => h,
            1 => -total_h / 2.0 + h,
            _ => -(n as f64 - 1.0) * lh,
        };
        let rot_deg = e.get_or(50, 0.0);
        let rr = rot_deg.to_radians();
        let u = (rr.cos(), rr.sin());
        let down = (rr.sin(), -rr.cos());
        let mx = e.get_f(10).unwrap_or(0.0);
        let my = e.get_f(20).unwrap_or(0.0);
        let style = self.dxf.styles.get(e.get(7).unwrap_or("Standard"));
        let font = font_family(style);
        let scale = xf.scale_abs();
        let fs_final = base_fs_local * scale;
        let rot_final = rot_deg + xf.rot_deg();
        for (li, line) in lines.iter().enumerate() {
            let w_local: f64 = line
                .iter()
                .map(|c| em_width(c.ch) * base_fs_local * c.hs)
                .sum();
            let lx0 = match hgrp {
                0 => 0.0,
                1 => -w_local / 2.0,
                _ => -w_local,
            };
            let ly = first_base + li as f64 * lh;
            let local_x = mx + u.0 * lx0 + down.0 * ly;
            let local_y = my + u.1 * lx0 + down.1 * ly;
            let a = xf.pt(local_x, local_y);
            // bounds: 4 corners of the line box
            for (dx, dy) in [
                (0.0, -h * 0.25),
                (0.0, h),
                (w_local, -h * 0.25),
                (w_local, h),
            ] {
                let q = xf.pt(
                    mx + u.0 * (lx0 + dx) + down.0 * (ly + dy),
                    my + u.1 * (lx0 + dx) + down.1 * (ly + dy),
                );
                self.add_bounds(q.0, q.1);
            }
            if line.is_empty() {
                continue;
            }
            let mut spans = String::new();
            let mut i = 0;
            while i < line.len() {
                let raw_col = line[i].color;
                let col = if self.opts.keep_colors { raw_col } else { None };
                let hs = line[i].hs;
                let mut j = i + 1;
                while j < line.len() && line[j].color == raw_col && (line[j].hs - hs).abs() < 1e-9 {
                    j += 1;
                }
                let txt: String = line[i..j].iter().map(|c| c.ch).collect();
                let hs_ok = (hs - 1.0).abs() < 1e-9;
                if col.is_none() && hs_ok {
                    spans.push_str(&esc(&txt));
                } else {
                    let mut attrs = String::new();
                    if let Some(c) = col {
                        attrs.push_str(&format!(" fill=\"{}\"", c.hex()));
                    }
                    if !hs_ok {
                        attrs.push_str(&format!(" font-size=\"{}\"", fmt(fs_final * hs)));
                    }
                    spans.push_str(&format!("<tspan{}>{}</tspan>", attrs, esc(&txt)));
                }
                i = j;
            }
            let fw = font_weight_attr(&font);
            self.body.push_str(&format!(
                "<text transform=\"translate({} {}) rotate({})\" font-family=\"{}\"{} font-size=\"{}\" fill=\"{}\" xml:space=\"preserve\">{}</text>\n",
                fmt(a.0),
                fmt(-a.1),
                fmt(-rot_final),
                font,
                fw,
                fmt(fs_final),
                st.color.hex(),
                spans
            ));
        }
    }

    // ---- LEADER ---------------------------------------------------------------
    fn emit_leader(&mut self, e: &Entity, xf: &Xf, st: &Props) {
        let mut verts: Vec<(f64, f64)> = Vec::new();
        let mut px: Option<f64> = None;
        for (c, v) in &e.pairs {
            match *c {
                10 => px = v.trim().parse::<f64>().ok(),
                20 => {
                    if let Some(x) = px.take() {
                        let y = v.trim().parse::<f64>().unwrap_or(0.0);
                        verts.push((x, y));
                    }
                }
                _ => {}
            }
        }
        if verts.len() < 2 {
            return;
        }
        let mut d = String::new();
        for (i, q) in verts.iter().enumerate() {
            let t = xf.pt(q.0, q.1);
            if i == 0 {
                d.push('M');
                d.push_str(&self.op(t));
            } else {
                d.push_str(" L");
                d.push_str(&self.op(t));
            }
        }
        self.push_stroke(&d, st.color, st.lw, &st.dash);
        let arrow = e.get_f(71).unwrap_or(1.0);
        if arrow != 0.0 {
            let v0 = verts[0];
            let v1 = verts[1];
            let dx = v0.0 - v1.0;
            let dy = v0.1 - v1.1;
            let len = (dx * dx + dy * dy).sqrt();
            if len > 1e-9 {
                let ux = dx / len;
                let uy = dy / len;
                let size = self.dimasz * xf.scale_abs();
                let base = (v0.0 - ux * size, v0.1 - uy * size);
                let half = size * 0.17;
                let pxv = (-uy, ux);
                let pts = [
                    v0,
                    (base.0 + pxv.0 * half, base.1 + pxv.1 * half),
                    (base.0 - pxv.0 * half, base.1 - pxv.1 * half),
                ];
                let mut ad = String::new();
                for (i, q) in pts.iter().enumerate() {
                    let t = xf.pt(q.0, q.1);
                    if i == 0 {
                        ad.push('M');
                        ad.push_str(&self.op(t));
                    } else {
                        ad.push_str(" L");
                        ad.push_str(&self.op(t));
                    }
                }
                ad.push('Z');
                self.body.push_str(&format!(
                    "<path d=\"{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"0.01\"/>\n",
                    ad,
                    st.color.hex(),
                    st.color.hex()
                ));
            }
        }
    }

    // ---- HATCH ----------------------------------------------------------------
    fn emit_hatch(&mut self, e: &Entity, xf: &Xf, st: &Props) {
        let hd = match parse_hatch(e) {
            Some(h) => h,
            None => return,
        };
        if hd.loops.is_empty() {
            return;
        }
        let mut d = String::new();
        for lp in &hd.loops {
            let start = seg_start(&lp[0]);
            let p = xf.pt(start.0, start.1);
            d.push('M');
            d.push_str(&self.op(p));
            for seg in lp {
                match *seg {
                    HSeg::Line(_, p2) => {
                        let q = xf.pt(p2.0, p2.1);
                        d.push_str(" L");
                        d.push_str(&self.op(q));
                    }
                    HSeg::Arc {
                        cx, cy, r, a1, sweep, ..
                    } => self.arc_append(&mut d, cx, cy, r, a1, sweep, xf),
                }
            }
            d.push('Z');
        }
        if hd.solid || hd.pats.is_empty() {
            self.body.push_str(&format!(
                "<path d=\"{}\" fill=\"{}\" fill-rule=\"evenodd\" stroke=\"none\"/>\n",
                d,
                st.color.hex()
            ));
            return;
        }
        self.uid += 1;
        let id = self.uid;
        let scale = xf.scale_abs();
        let col = st.color.hex();
        let rad = std::f64::consts::PI / 180.0;
        for (pi, pl) in hd.pats.iter().enumerate() {
            let u = ((pl.angle * rad).cos(), (pl.angle * rad).sin());
            let u_t = xf.vec(u.0, u.1);
            let o_t = xf.vec(pl.offset.0, pl.offset.1);
            let b_t = xf.pt(pl.base.0, pl.base.1);
            // flip to output coordinates
            let uo = (u_t.0, -u_t.1);
            let oo = (o_t.0, -o_t.1);
            let bo = (b_t.0, -b_t.1);
            let ulen = (uo.0 * uo.0 + uo.1 * uo.1).sqrt();
            if ulen < 1e-12 {
                continue;
            }
            let un = (uo.0 / ulen, uo.1 / ulen);
            let olen = (oo.0 * oo.0 + oo.1 * oo.1).sqrt();
            if olen < 1e-12 {
                continue;
            }
            let perp = (oo.0 * un.1 - oo.1 * un.0).abs();
            if perp < 1e-12 {
                continue;
            }
            let dashes: Vec<f64> = pl.dashes.iter().map(|v| v.abs() * scale).collect();
            let period = if dashes.is_empty() {
                olen
            } else {
                dashes.iter().sum::<f64>()
            };
            if period < 1e-9 {
                continue;
            }
            let ex = (un.0 * period, un.1 * period);
            let adj = (bo.0 - 0.5 * oo.0, bo.1 - 0.5 * oo.1);
            let lw = self.eff_lw(st.lw).max(0.02);
            let local_sw = lw / perp;
            let dash_attr = if dashes.is_empty() {
                String::new()
            } else {
                let vals: Vec<String> = dashes.iter().map(|v| fmt(v / period)).collect();
                format!(" stroke-dasharray=\"{}\"", vals.join(" "))
            };
            let cap_attr = if dashes.iter().any(|v| *v < 1e-9) {
                " stroke-linecap=\"round\""
            } else {
                " stroke-linecap=\"butt\""
            };
            let pid = format!("p{}_{}", id, pi);
            self.defs.push(format!(
                "<pattern id=\"{}\" patternUnits=\"userSpaceOnUse\" width=\"1\" height=\"1\" patternTransform=\"matrix({} {} {} {} {} {})\"><line x1=\"0\" y1=\"0.5\" x2=\"1\" y2=\"0.5\" stroke=\"{}\" stroke-width=\"{}\"{}{}/></pattern>",
                pid,
                fmt(ex.0),
                fmt(ex.1),
                fmt(oo.0),
                fmt(oo.1),
                fmt(adj.0),
                fmt(adj.1),
                col,
                fmt(local_sw),
                dash_attr,
                cap_attr
            ));
            let cid = format!("cp{}_{}", id, pi);
            self.defs.push(format!(
                "<clipPath id=\"{}\" clipPathUnits=\"userSpaceOnUse\"><path d=\"{}\" clip-rule=\"evenodd\"/></clipPath>",
                cid, d
            ));
            self.body.push_str(&format!(
                "<path d=\"{}\" fill=\"url(#{})\" clip-path=\"url(#{})\" fill-rule=\"evenodd\" stroke=\"none\"/>\n",
                d, pid, cid
            ));
        }
    }

    // ---- output -----------------------------------------------------------------
    fn finish(mut self) -> String {
        if !self.bminx.is_finite() || self.bmaxx < self.bminx {
            self.bminx = 0.0;
            self.bminy = 0.0;
            self.bmaxx = 100.0;
            self.bmaxy = 100.0;
        }
        let mut w = self.bmaxx - self.bminx;
        let mut h = self.bmaxy - self.bminy;
        if w < 1e-6 {
            w = 1.0;
        }
        if h < 1e-6 {
            h = 1.0;
        }
        let pad = (w.max(h) * 0.02).max(1.5);
        let minx = self.bminx - pad;
        let miny = self.bminy - pad;
        let vw = w + 2.0 * pad;
        let vh = h + 2.0 * pad;
        let unit = match self.dxf.insunits {
            1 => "in",
            2 => "ft",
            4 => "mm",
            5 => "cm",
            6 => "m",
            _ => "",
        };
        self.flush_straight();
        let count = self.dxf.entities.len();
        let mut out = String::with_capacity(self.body.len() + 1024);
        out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        out.push_str(&format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" version=\"1.1\" width=\"{}{}\" height=\"{}{}\" viewBox=\"0 0 {} {}\">\n",
            fmt(vw),
            unit,
            fmt(vh),
            unit,
            fmt(vw),
            fmt(vh)
        ));
        out.push_str("<title>AutoCAD DXF to SVG</title>\n");
        out.push_str(&format!(
            "<desc>Generated by tosvg from DXF clipboard data ({} top-level entities).</desc>\n",
            count
        ));
        if !self.defs.is_empty() {
            out.push_str("<defs>\n");
            for d in &self.defs {
                out.push_str(d);
                out.push('\n');
            }
            out.push_str("</defs>\n");
        }
        out.push_str(&format!(
            "<rect x=\"0\" y=\"0\" width=\"{}\" height=\"{}\" fill=\"#ffffff\"/>\n",
            fmt(vw),
            fmt(vh)
        ));
        out.push_str(&format!(
            "<g transform=\"translate({} {})\" fill=\"none\" stroke-linejoin=\"miter\">\n",
            fmt(-minx),
            fmt(-miny)
        ));
        out.push_str(&self.body);
        out.push_str("</g>\n</svg>\n");
        out
    }
}

// ----------------------------------------------------------------------------
// B-spline evaluation (de Boor)
// ----------------------------------------------------------------------------

fn deboor(ctrl: &[(f64, f64)], knots: &[f64], degree: usize, t: f64) -> (f64, f64) {
    let n = ctrl.len();
    if n == 0 {
        return (0.0, 0.0);
    }
    if n <= degree {
        return ctrl[n - 1];
    }
    let mut k = degree;
    while k + 1 < n && knots[k + 1] <= t {
        k += 1;
    }
    let mut d: Vec<(f64, f64)> = (0..=degree).map(|j| ctrl[k - degree + j]).collect();
    for r in 1..=degree {
        for j in (r..=degree).rev() {
            let i = k - degree + j;
            let den = knots[i + degree - r + 1] - knots[i];
            let a = if den.abs() < 1e-12 {
                0.0
            } else {
                (t - knots[i]) / den
            };
            d[j] = (
                (1.0 - a) * d[j - 1].0 + a * d[j].0,
                (1.0 - a) * d[j - 1].1 + a * d[j].1,
            );
        }
    }
    d[degree]
}

// ----------------------------------------------------------------------------
// MTEXT rich text parsing
// ----------------------------------------------------------------------------

#[derive(Clone)]
struct MChar {
    ch: char,
    color: Option<Rgb>,
    hs: f64,
}

#[derive(Clone)]
struct MState {
    hs: f64,
    color: Option<Rgb>,
}

fn push_ch(out: &mut Vec<MChar>, ch: char, st: &MState) {
    out.push(MChar {
        ch,
        color: st.color,
        hs: st.hs,
    });
}

fn parse_mtext_chars(raw: &str, base_cap: f64) -> Vec<MChar> {
    let cs: Vec<char> = raw.chars().collect();
    let mut out: Vec<MChar> = Vec::new();
    let mut st = MState {
        hs: 1.0,
        color: None,
    };
    let mut stack: Vec<MState> = Vec::new();
    let mut i = 0usize;
    while i < cs.len() {
        let c = cs[i];
        if c == '{' {
            stack.push(st.clone());
            i += 1;
            continue;
        }
        if c == '}' {
            if let Some(s) = stack.pop() {
                st = s;
            }
            i += 1;
            continue;
        }
        if c == '\\' {
            i += 1;
            if i >= cs.len() {
                break;
            }
            let cmd = cs[i];
            match cmd {
                'P' | 'X' => {
                    out.push(MChar {
                        ch: '\n',
                        color: None,
                        hs: 1.0,
                    });
                    i += 1;
                }
                '~' => {
                    push_ch(&mut out, ' ', &st);
                    i += 1;
                }
                '\\' | '{' | '}' => {
                    push_ch(&mut out, cmd, &st);
                    i += 1;
                }
                'L' | 'l' | 'O' | 'o' | 'K' | 'k' => {
                    i += 1;
                }
                'U' => {
                    if i + 6 < cs.len() && cs[i + 1] == '+' {
                        let hex: String = cs[i + 2..i + 6].iter().collect();
                        if let Ok(v) = u32::from_str_radix(&hex, 16) {
                            if let Some(ch) = char::from_u32(v) {
                                push_ch(&mut out, ch, &st);
                                i += 7;
                                continue;
                            }
                        }
                    }
                    i += 1;
                }
                'f' | 'F' | 'A' | 'Q' | 'W' | 'T' | 'p' | 'H' | 'C' | 'c' | 'S' => {
                    let start = i + 1;
                    let mut j = start;
                    while j < cs.len() && cs[j] != ';' {
                        j += 1;
                    }
                    let param: String = cs[start..j.min(cs.len())].iter().collect();
                    match cmd {
                        'H' => {
                            let p = param.trim();
                            let (num, rel) = if let Some(x) =
                                p.strip_suffix('x').or_else(|| p.strip_suffix('X'))
                            {
                                (x.trim().parse::<f64>().ok(), true)
                            } else {
                                (p.parse::<f64>().ok(), false)
                            };
                            if let Some(v) = num {
                                if v > 0.0 {
                                    if rel {
                                        st.hs *= v;
                                    } else if base_cap > 0.0 {
                                        st.hs = v / base_cap;
                                    }
                                }
                            }
                        }
                        'C' => {
                            if let Ok(ci) = param.trim().parse::<i32>() {
                                st.color = if ci <= 0 || ci == 256 {
                                    None
                                } else {
                                    aci_rgb(ci)
                                };
                            }
                        }
                        'c' => {
                            if let Ok(tc) = param.trim().parse::<i64>() {
                                let v = tc as i64 as u32;
                                st.color = Some(Rgb(
                                    ((v >> 16) & 0xff) as u8,
                                    ((v >> 8) & 0xff) as u8,
                                    (v & 0xff) as u8,
                                ));
                            }
                        }
                        'S' => {
                            for ch in param.chars() {
                                let ch2 = if ch == '^' || ch == '#' { '/' } else { ch };
                                push_ch(&mut out, ch2, &st);
                            }
                        }
                        _ => {}
                    }
                    i = if j < cs.len() { j + 1 } else { j };
                }
                other => {
                    push_ch(&mut out, other, &st);
                    i += 1;
                }
            }
            continue;
        }
        if c == '\r' {
            i += 1;
            continue;
        }
        if c == '\n' {
            out.push(MChar {
                ch: '\n',
                color: None,
                hs: 1.0,
            });
            i += 1;
            continue;
        }
        push_ch(&mut out, c, &st);
        i += 1;
    }
    decode_mchars(out)
}

/// Decode %%d / %%p / %%c / %%nnn sequences inside MTEXT runs.
fn decode_mchars(input: Vec<MChar>) -> Vec<MChar> {
    let mut out: Vec<MChar> = Vec::with_capacity(input.len());
    let mut i = 0usize;
    while i < input.len() {
        let c = &input[i];
        if c.ch == '%' && i + 2 < input.len() && input[i + 1].ch == '%' {
            let k = input[i + 2].ch;
            let rep: Option<char> = match k {
                'd' | 'D' => Some('°'),
                'p' | 'P' => Some('±'),
                'c' | 'C' => Some('⌀'),
                '%' => Some('%'),
                'u' | 'U' | 'o' | 'O' => Some('\0'),
                _ => None,
            };
            if let Some(ch) = rep {
                if ch != '\0' {
                    out.push(MChar {
                        ch,
                        color: c.color,
                        hs: c.hs,
                    });
                }
                i += 3;
                continue;
            }
            // %%nnn decimal code
            if k.is_ascii_digit() {
                let mut j = i + 2;
                let mut num = String::new();
                while j < input.len() && input[j].ch.is_ascii_digit() && num.len() < 3 {
                    num.push(input[j].ch);
                    j += 1;
                }
                if let Ok(v) = num.parse::<u32>() {
                    if let Some(ch) = char::from_u32(v) {
                        out.push(MChar {
                            ch,
                            color: c.color,
                            hs: c.hs,
                        });
                        i = j;
                        continue;
                    }
                }
            }
        }
        out.push(c.clone());
        i += 1;
    }
    out
}

fn wrap_mchars(chars: &[MChar], base_fs: f64, width: f64) -> Vec<Vec<MChar>> {
    let mut paras: Vec<Vec<MChar>> = vec![Vec::new()];
    for c in chars {
        if c.ch == '\n' {
            paras.push(Vec::new());
        } else if let Some(p) = paras.last_mut() {
            p.push(c.clone());
        }
    }
    let mut lines: Vec<Vec<MChar>> = Vec::new();
    for para in paras {
        if width <= 0.0 || para.is_empty() {
            lines.push(para);
            continue;
        }
        let mut cur: Vec<MChar> = Vec::new();
        let mut cur_w = 0.0f64;
        let mut last_space: Option<usize> = None;
        for c in para {
            let w = em_width(c.ch) * base_fs * c.hs;
            if !cur.is_empty() && cur_w + w > width * 1.001 {
                if let Some(sp) = last_space {
                    if sp > 0 {
                        let tail: Vec<MChar> = cur.split_off(sp + 1);
                        cur.truncate(sp);
                        lines.push(std::mem::take(&mut cur));
                        cur = tail;
                    }
                }
                if !cur.is_empty() {
                    lines.push(std::mem::take(&mut cur));
                }
                cur_w = cur
                    .iter()
                    .map(|z| em_width(z.ch) * base_fs * z.hs)
                    .sum();
                last_space = cur.iter().rposition(|z| z.ch == ' ');
                if c.ch == ' ' && cur.is_empty() {
                    continue;
                }
            }
            if c.ch == ' ' {
                last_space = Some(cur.len());
            }
            cur_w += w;
            cur.push(c);
        }
        lines.push(cur);
    }
    if lines.is_empty() {
        lines.push(Vec::new());
    }
    lines
}

// ----------------------------------------------------------------------------
// HATCH parsing
// ----------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum HSeg {
    Line((f64, f64), (f64, f64)),
    Arc {
        cx: f64,
        cy: f64,
        r: f64,
        a1: f64,
        sweep: f64,
        start: (f64, f64),
        #[allow(dead_code)]
        end: (f64, f64),
    },
}

struct PatLine {
    angle: f64,
    base: (f64, f64),
    offset: (f64, f64),
    dashes: Vec<f64>,
}

struct HatchDef {
    solid: bool,
    loops: Vec<Vec<HSeg>>,
    pats: Vec<PatLine>,
}

fn seg_start(s: &HSeg) -> (f64, f64) {
    match *s {
        HSeg::Line(p1, _) => p1,
        HSeg::Arc { start, .. } => start,
    }
}

struct Cur<'a> {
    s: &'a [(i32, String)],
    i: usize,
}

impl<'a> Cur<'a> {
    fn peek(&self) -> Option<i32> {
        self.s.get(self.i).map(|(c, _)| *c)
    }
    fn next(&mut self) -> Option<(i32, &'a str)> {
        let p = self.s.get(self.i)?;
        self.i += 1;
        Some((p.0, p.1.as_str()))
    }
    fn expect(&mut self, code: i32) -> Option<&'a str> {
        match self.next() {
            Some((c, v)) if c == code => Some(v),
            _ => None,
        }
    }
    fn expect_f(&mut self, code: i32) -> Option<f64> {
        self.expect(code)?.trim().parse::<f64>().ok()
    }
    fn skip_330(&mut self) {
        while self.peek() == Some(330) {
            self.i += 1;
        }
    }
}

fn parse_hatch(e: &Entity) -> Option<HatchDef> {
    let pos = e
        .pairs
        .iter()
        .position(|(c, v)| *c == 100 && v == "AcDbHatch")
        .unwrap_or(0);
    let mut cur = Cur {
        s: &e.pairs[pos + 1..],
        i: 0,
    };
    cur.expect_f(10)?;
    cur.expect_f(20)?;
    cur.expect_f(30)?;
    if cur.peek() == Some(210) {
        cur.expect_f(210)?;
        cur.expect_f(220)?;
        cur.expect_f(230)?;
    }
    cur.expect(2)?; // pattern name
    let solid = cur.expect_f(70)? != 0.0;
    cur.expect_f(71)?; // associativity
    let nloops: usize = cur.expect_f(91)? as usize;
    let mut loops: Vec<Vec<HSeg>> = Vec::new();
    for _ in 0..nloops {
        let flags: i32 = cur.expect_f(92)? as i32;
        let mut segs: Vec<HSeg> = Vec::new();
        if flags & 2 != 0 {
            let has_bulge = cur.expect_f(72)? != 0.0;
            let closed = cur.expect_f(73)? != 0.0;
            let n: usize = cur.expect_f(93)? as usize;
            let mut verts: Vec<(f64, f64, f64)> = Vec::with_capacity(n);
            for _ in 0..n {
                let x = cur.expect_f(10)?;
                let y = cur.expect_f(20)?;
                let mut b = 0.0;
                if has_bulge && cur.peek() == Some(42) {
                    b = cur.expect_f(42).unwrap_or(0.0);
                }
                verts.push((x, y, b));
            }
            if cur.peek() == Some(97) {
                cur.next();
                cur.skip_330();
            }
            let m = verts.len();
            if m >= 2 {
                let seg_count = if closed { m } else { m - 1 };
                for i in 0..seg_count {
                    let (x1, y1, b) = verts[i];
                    let (x2, y2, _) = verts[(i + 1) % m];
                    if b.abs() < 1e-12 {
                        segs.push(HSeg::Line((x1, y1), (x2, y2)));
                    } else if let Some((cx, cy, r, a1, sweep)) =
                        bulge_to_arc((x1, y1), (x2, y2), b)
                    {
                        segs.push(HSeg::Arc {
                            cx,
                            cy,
                            r,
                            a1,
                            sweep,
                            start: (x1, y1),
                            end: (x2, y2),
                        });
                    } else {
                        segs.push(HSeg::Line((x1, y1), (x2, y2)));
                    }
                }
            }
        } else {
            let n: usize = cur.expect_f(93)? as usize;
            for _ in 0..n {
                let et = cur.expect(72)?.trim().to_string();
                match et.as_str() {
                    "1" => {
                        let x1 = cur.expect_f(10)?;
                        let y1 = cur.expect_f(20)?;
                        let x2 = cur.expect_f(11)?;
                        let y2 = cur.expect_f(21)?;
                        segs.push(HSeg::Line((x1, y1), (x2, y2)));
                    }
                    "2" => {
                        let cx = cur.expect_f(10)?;
                        let cy = cur.expect_f(20)?;
                        let r = cur.expect_f(40)?;
                        let a1 = cur.expect_f(50)?;
                        let a2 = cur.expect_f(51)?;
                        let ccw = cur.expect_f(73)? != 0.0;
                        let sweep = if ccw {
                            (a2 - a1).rem_euclid(360.0)
                        } else {
                            -(a1 - a2).rem_euclid(360.0)
                        };
                        let rad = std::f64::consts::PI / 180.0;
                        let p1 = (cx + r * (a1 * rad).cos(), cy + r * (a1 * rad).sin());
                        let p2 = (
                            cx + r * ((a1 + sweep) * rad).cos(),
                            cy + r * ((a1 + sweep) * rad).sin(),
                        );
                        segs.push(HSeg::Arc {
                            cx,
                            cy,
                            r,
                            a1,
                            sweep,
                            start: p1,
                            end: p2,
                        });
                    }
                    "3" => {
                        // elliptic arc: consume fields, skip drawing
                        for code in [10, 20, 11, 21, 40, 50, 51, 73] {
                            cur.expect_f(code)?;
                        }
                    }
                    "4" => {
                        // spline edge: consume and skip
                        let deg = cur.expect_f(94)?;
                        let rat = cur.expect_f(73)?;
                        let _periodic = cur.expect_f(74)?;
                        let nk = cur.expect_f(95)? as usize;
                        let nc = cur.expect_f(96)? as usize;
                        for _ in 0..nk {
                            cur.expect_f(40)?;
                        }
                        for _ in 0..nc {
                            cur.expect_f(10)?;
                            cur.expect_f(20)?;
                        }
                        if rat != 0.0 {
                            for _ in 0..nc {
                                cur.expect_f(42)?;
                            }
                        }
                        let nf = cur.expect_f(97)? as usize;
                        for _ in 0..nf {
                            cur.expect_f(11)?;
                            cur.expect_f(21)?;
                        }
                        let _ = deg;
                    }
                    _ => break,
                }
            }
            if cur.peek() == Some(97) {
                cur.next();
                cur.skip_330();
            }
        }
        if !segs.is_empty() {
            loops.push(segs);
        }
    }
    if solid {
        return Some(HatchDef {
            solid: true,
            loops,
            pats: Vec::new(),
        });
    }
    let mut pats: Vec<PatLine> = Vec::new();
    if cur.peek() == Some(75) {
        cur.next();
    }
    if cur.peek() == Some(76) {
        cur.next();
    }
    if cur.peek() == Some(52) {
        cur.expect_f(52);
        if cur.peek() == Some(41) {
            cur.expect_f(41);
        }
        if cur.peek() == Some(77) {
            cur.expect_f(77);
        }
        if let Some((code, nv)) = cur.next() {
            if code == 78 {
                let npl: usize = nv.trim().parse().unwrap_or(0);
                for _ in 0..npl {
                    let angle = cur.expect_f(53).unwrap_or(0.0);
                    let bx = cur.expect_f(43).unwrap_or(0.0);
                    let by = cur.expect_f(44).unwrap_or(0.0);
                    let ox = cur.expect_f(45).unwrap_or(0.0);
                    let oy = cur.expect_f(46).unwrap_or(0.0);
                    let nd: usize = cur.expect_f(79).unwrap_or(0.0) as usize;
                    let mut dashes = Vec::with_capacity(nd);
                    for _ in 0..nd {
                        dashes.push(cur.expect_f(49).unwrap_or(0.0));
                    }
                    pats.push(PatLine {
                        angle,
                        base: (bx, by),
                        offset: (ox, oy),
                        dashes,
                    });
                }
            }
        }
    }
    Some(HatchDef {
        solid: false,
        loops,
        pats,
    })
}
