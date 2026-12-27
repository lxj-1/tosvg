//! Minimal ASCII DXF parser tailored for AutoCAD clipboard (COPYCLIP) DXF text.
//! Keeps entities as generic group-code pairs so every entity type can be
//! interpreted by the renderer without a giant typed AST.

use std::collections::HashMap;

#[derive(Clone, Debug)]
pub struct Entity {
    pub kind: String,
    pub pairs: Vec<(i32, String)>,
}

impl Entity {
    pub fn get(&self, code: i32) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(c, _)| *c == code)
            .map(|(_, v)| v.as_str())
    }

    pub fn get_f(&self, code: i32) -> Option<f64> {
        self.get(code).and_then(|v| v.trim().parse::<f64>().ok())
    }

    pub fn get_or(&self, code: i32, def: f64) -> f64 {
        self.get_f(code).unwrap_or(def)
    }

    pub fn has(&self, code: i32) -> bool {
        self.pairs.iter().any(|(c, _)| *c == code)
    }

    pub fn all(&self, code: i32) -> Vec<&str> {
        self.pairs
            .iter()
            .filter(|(c, _)| *c == code)
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Layer {
    pub name: String,
    pub color: i32,
    pub ltype: String,
    pub lw: i32,
    pub plot: bool,
}

impl Default for Layer {
    fn default() -> Self {
        Layer {
            name: "0".into(),
            color: 7,
            ltype: "Continuous".into(),
            lw: -3,
            plot: true,
        }
    }
}

#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct Style {
    pub name: String,
    pub wf: f64,
    pub font: String,
}

#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct LType {
    pub name: String,
    #[allow(dead_code)]
    pub total: f64,
    pub pattern: Vec<f64>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Block {
    pub name: String,
    pub base_x: f64,
    pub base_y: f64,
    pub entities: Vec<Entity>,
}

pub struct Dxf {
    pub layers: HashMap<String, Layer>,
    pub styles: HashMap<String, Style>,
    pub ltypes: HashMap<String, LType>,
    pub blocks: HashMap<String, Block>,
    pub entities: Vec<Entity>,
    pub vars: HashMap<String, String>,
    pub insunits: i32,
}

impl Dxf {
    pub fn var_f(&self, name: &str, def: f64) -> f64 {
        self.vars
            .get(name)
            .and_then(|v| v.trim().parse::<f64>().ok())
            .unwrap_or(def)
    }
}

/// Heuristic check: does this clipboard text look like AutoCAD DXF?
pub fn is_dxf_text(text: &str) -> bool {
    let t = text.trim_start_matches('\u{feff}').trim_start();
    if !t.starts_with('0') {
        return false;
    }
    let head: String = t.chars().take(200).collect();
    let toks: Vec<&str> = head.split_whitespace().collect();
    toks.len() >= 4
        && toks[0] == "0"
        && toks[1] == "SECTION"
        && toks[2] == "2"
        && (toks[3] == "HEADER" || toks[3] == "ENTITIES")
        && t.len() > 80
        && !t.starts_with("999")
}

fn trim_val(raw: &str) -> String {
    raw.trim().to_string()
}

/// Parse DXF text into pairs, then dispatch sections.
pub fn parse(text: &str) -> Result<Dxf, String> {
    let lines: Vec<&str> = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .collect();
    if lines.len() < 4 {
        return Err("DXF 文本过短".into());
    }
    let mut pairs: Vec<(i32, String)> = Vec::with_capacity(lines.len() / 2 + 1);
    let mut i = 0usize;
    while i + 1 < lines.len() {
        let cl = lines[i].trim();
        let code = match cl.parse::<i32>() {
            Ok(c) => c,
            Err(_) => {
                // tolerate stray blank lines by skipping them
                if cl.is_empty() {
                    i += 1;
                    continue;
                }
                return Err(format!("DXF 格式错误：第 {} 行代码组 '{}' 无法解析", i + 1, cl));
            }
        };
        let val = trim_val(lines[i + 1]);
        pairs.push((code, val));
        i += 2;
    }

    let mut dxf = Dxf {
        layers: HashMap::new(),
        styles: HashMap::new(),
        ltypes: HashMap::new(),
        blocks: HashMap::new(),
        entities: Vec::new(),
        vars: HashMap::new(),
        insunits: 0,
    };
    dxf.layers
        .insert("0".into(), Layer::default());

    // Walk sections.
    let mut idx = 0usize;
    while idx < pairs.len() {
        if pairs[idx].0 == 0 && pairs[idx].1 == "SECTION" {
            let name = pairs
                .get(idx + 1)
                .filter(|(c, _)| *c == 2)
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            let start = idx + 2;
            let mut end = start;
            while end < pairs.len() && !(pairs[end].0 == 0 && pairs[end].1 == "ENDSEC") {
                end += 1;
            }
            let sec = &pairs[start..end.min(pairs.len())];
            match name.as_str() {
                "HEADER" => parse_header(sec, &mut dxf),
                "TABLES" => parse_tables(sec, &mut dxf),
                "BLOCKS" => parse_blocks(sec, &mut dxf),
                "ENTITIES" => dxf.entities = split_entities(sec),
                _ => {}
            }
            idx = end + 1;
        } else {
            idx += 1;
        }
    }

    if dxf.entities.is_empty() && dxf.blocks.is_empty() {
        return Err("DXF 中没有任何实体".into());
    }
    if let Some(v) = dxf.vars.get("$INSUNITS") {
        dxf.insunits = v.trim().parse().unwrap_or(0);
    }
    Ok(dxf)
}

fn parse_header(sec: &[(i32, String)], dxf: &mut Dxf) {
    let mut i = 0;
    while i < sec.len() {
        if sec[i].0 == 9 {
            let name = sec[i].1.clone();
            i += 1;
            let mut first: Option<String> = None;
            while i < sec.len() && sec[i].0 != 9 {
                if first.is_none() {
                    first = Some(sec[i].1.clone());
                }
                i += 1;
            }
            if let Some(v) = first {
                dxf.vars.insert(name, v);
            }
        } else {
            i += 1;
        }
    }
}

fn split_entities(sec: &[(i32, String)]) -> Vec<Entity> {
    let mut out = Vec::new();
    let mut cur: Option<Entity> = None;
    for (c, v) in sec {
        if *c == 0 {
            if let Some(e) = cur.take() {
                out.push(e);
            }
            cur = Some(Entity {
                kind: v.clone(),
                pairs: vec![(*c, v.clone())],
            });
        } else if let Some(e) = cur.as_mut() {
            e.pairs.push((*c, v.clone()));
        }
    }
    if let Some(e) = cur.take() {
        out.push(e);
    }
    out
}

fn parse_tables(sec: &[(i32, String)], dxf: &mut Dxf) {
    let mut i = 0usize;
    while i < sec.len() {
        if sec[i].0 == 0
            && matches!(
                sec[i].1.as_str(),
                "LAYER" | "STYLE" | "LTYPE"
            )
        {
            let kind = sec[i].1.clone();
            let start = i + 1;
            let mut end = start;
            while end < sec.len() && sec[end].0 != 0 {
                end += 1;
            }
            let rec = &sec[start..end];
            match kind.as_str() {
                "LAYER" => {
                    let name = rec
                        .iter()
                        .find(|(c, _)| *c == 2)
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default();
                    if !name.is_empty() {
                        let color = rec
                            .iter()
                            .find(|(c, _)| *c == 62)
                            .and_then(|(_, v)| v.parse::<i32>().ok())
                            .unwrap_or(7);
                        let ltype = rec
                            .iter()
                            .find(|(c, _)| *c == 6)
                            .map(|(_, v)| v.clone())
                            .unwrap_or_else(|| "Continuous".into());
                        let lw = rec
                            .iter()
                            .find(|(c, _)| *c == 370)
                            .and_then(|(_, v)| v.parse::<i32>().ok())
                            .unwrap_or(-3);
                        // 290: plot flag (1/absent = plot, 0 = don't plot)
                        let plot = rec
                            .iter()
                            .find(|(c, _)| *c == 290)
                            .map(|(_, v)| v.trim() != "0")
                            .unwrap_or(true);
                        dxf.layers.insert(
                            name.clone(),
                            Layer {
                                name,
                                color,
                                ltype,
                                lw,
                                plot,
                            },
                        );
                    }
                }
                "STYLE" => {
                    let name = rec
                        .iter()
                        .find(|(c, _)| *c == 2)
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default();
                    if !name.is_empty() {
                        let wf = rec
                            .iter()
                            .find(|(c, _)| *c == 41)
                            .and_then(|(_, v)| v.parse::<f64>().ok())
                            .filter(|v| *v > 0.0)
                            .unwrap_or(1.0);
                        let font = rec
                            .iter()
                            .find(|(c, _)| *c == 3)
                            .map(|(_, v)| v.clone())
                            .unwrap_or_default();
                        dxf.styles.insert(
                            name.clone(),
                            Style { name, wf, font },
                        );
                    }
                }
                "LTYPE" => {
                    let name = rec
                        .iter()
                        .find(|(c, _)| *c == 2)
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default();
                    if !name.is_empty() {
                        let total = rec
                            .iter()
                            .find(|(c, _)| *c == 40)
                            .and_then(|(_, v)| v.parse::<f64>().ok())
                            .unwrap_or(0.0);
                        let pattern: Vec<f64> = rec
                            .iter()
                            .filter(|(c, _)| *c == 49)
                            .filter_map(|(_, v)| v.parse::<f64>().ok())
                            .collect();
                        dxf.ltypes.insert(
                            name.clone(),
                            LType {
                                name,
                                total,
                                pattern,
                            },
                        );
                    }
                }
                _ => {}
            }
            i = end;
        } else {
            i += 1;
        }
    }
}

fn parse_blocks(sec: &[(i32, String)], dxf: &mut Dxf) {
    let mut i = 0usize;
    while i < sec.len() {
        if sec[i].0 == 0 && sec[i].1 == "BLOCK" {
            // header pairs until next code 0
            let mut j = i + 1;
            let mut name = String::new();
            let mut base_x = 0.0;
            let mut base_y = 0.0;
            while j < sec.len() && sec[j].0 != 0 {
                match sec[j].0 {
                    2 => name = sec[j].1.clone(),
                    10 => base_x = sec[j].1.parse().unwrap_or(0.0),
                    20 => base_y = sec[j].1.parse().unwrap_or(0.0),
                    _ => {}
                }
                j += 1;
            }
            // entities until ENDBLK
            let ents_start = j;
            let mut k = j;
            while k < sec.len() && !(sec[k].0 == 0 && sec[k].1 == "ENDBLK") {
                k += 1;
            }
            let entities = split_entities(&sec[ents_start..k.min(sec.len())]);
            if !name.is_empty() {
                dxf.blocks.insert(
                    name.clone(),
                    Block {
                        name,
                        base_x,
                        base_y,
                        entities,
                    },
                );
            }
            i = k + 1;
        } else {
            i += 1;
        }
    }
}
