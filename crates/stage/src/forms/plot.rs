//! Quantitative data plot form backed by strict Vega-Lite JSON validation and SVG rendering.
use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, Op, Place};
use crate::page::escape_html;
use serde_json::Value;

const CHART_W: f64 = 420.0;
const CHART_H: f64 = 260.0;
const PAD_LEFT: f64 = 52.0;
const PAD_RIGHT: f64 = 20.0;
const PAD_TOP: f64 = 34.0;
const PAD_BOTTOM: f64 = 42.0;

fn looks_like_stage_directive(line: &str) -> bool {
    if line.starts_with('{') || line.starts_with('[') {
        return false;
    }
    let mut parts = line.split_whitespace();
    let Some(verb) = parts.next() else {
        return false;
    };
    let rest = line[verb.len()..].trim_start();
    match verb {
        "say" => rest.starts_with('"'),
        "sound" => matches!(rest.split_whitespace().next(), Some("rise" | "fall")),
        "mark" | "put" | "link" | "write" | "drop" => !rest.is_empty(),
        "set" => rest.contains(':'),
        _ => false,
    }
}

#[derive(Debug, Clone)]
struct DataPoint {
    x_num: f64,
    x_label: String,
    y_num: f64,
    series: String,
}

fn value_as_f64(v: &Value) -> Option<f64> {
    v.as_f64()
        .filter(|n| n.is_finite())
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()).filter(|n| n.is_finite()))
}

fn value_as_label(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn extract_mark(spec: &Value) -> Option<String> {
    if let Some(m) = spec.get("mark") {
        if let Some(s) = m.as_str() {
            return Some(s.trim().to_ascii_lowercase());
        }
        if let Some(s) = m.get("type").and_then(Value::as_str) {
            return Some(s.trim().to_ascii_lowercase());
        }
    }
    if let Some(first_layer) = spec.get("layer").and_then(Value::as_array).and_then(|a| a.first()) {
        return extract_mark(first_layer);
    }
    None
}

fn extract_title(spec: &Value) -> Option<String> {
    let t = spec.get("title")?;
    if let Some(s) = t.as_str() {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_string());
    }
    t.get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_values(spec: &Value) -> Option<&Vec<Value>> {
    if let Some(arr) = spec.get("data").and_then(|d| d.get("values")).and_then(Value::as_array) {
        return Some(arr);
    }
    if let Some(arr) = spec.get("values").and_then(Value::as_array) {
        return Some(arr);
    }
    if let Some(layers) = spec.get("layer").and_then(Value::as_array) {
        for layer in layers {
            if let Some(arr) = layer
                .get("data")
                .and_then(|d| d.get("values"))
                .and_then(Value::as_array)
            {
                return Some(arr);
            }
        }
    }
    None
}

fn extract_encoding(spec: &Value) -> Option<&serde_json::Map<String, Value>> {
    if let Some(enc) = spec.get("encoding").and_then(Value::as_object) {
        return Some(enc);
    }
    spec.get("layer")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|l| l.get("encoding"))
        .and_then(Value::as_object)
}

fn render_chart_svg(
    title: &str,
    mark: &str,
    x_title: &str,
    y_title: &str,
    points: &[DataPoint],
    numeric_x: bool,
) -> String {
    let plot_w = CHART_W - PAD_LEFT - PAD_RIGHT;
    let plot_h = CHART_H - PAD_TOP - PAD_BOTTOM;

    let mut min_x = points.iter().map(|p| p.x_num).fold(f64::INFINITY, f64::min);
    let mut max_x = points.iter().map(|p| p.x_num).fold(f64::NEG_INFINITY, f64::max);
    let mut min_y = points.iter().map(|p| p.y_num).fold(f64::INFINITY, f64::min);
    let mut max_y = points.iter().map(|p| p.y_num).fold(f64::NEG_INFINITY, f64::max);

    if mark == "bar" {
        min_y = min_y.min(0.0);
        max_y = max_y.max(0.0);
    }
    if !min_x.is_finite() || !max_x.is_finite() {
        min_x = 0.0;
        max_x = 1.0;
    }
    if !min_y.is_finite() || !max_y.is_finite() {
        min_y = 0.0;
        max_y = 1.0;
    }
    if (max_x - min_x).abs() < f64::EPSILON {
        min_x -= 1.0;
        max_x += 1.0;
    }
    if (max_y - min_y).abs() < f64::EPSILON {
        min_y -= 1.0;
        max_y += 1.0;
    }

    let map_x = |x: f64| -> f64 { PAD_LEFT + ((x - min_x) / (max_x - min_x)) * plot_w };
    let map_y = |y: f64| -> f64 { PAD_TOP + plot_h - ((y - min_y) / (max_y - min_y)) * plot_h };

    let mut out = String::with_capacity(2048);
    out.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{CHART_W:.0}\" height=\"{CHART_H:.0}\" viewBox=\"0 0 {CHART_W:.0} {CHART_H:.0}\">"
    ));
    out.push_str(&format!(
        "<rect x=\"0\" y=\"0\" width=\"{CHART_W:.0}\" height=\"{CHART_H:.0}\" rx=\"8\" fill=\"#f8fafc\"/>"
    ));

    // Title
    out.push_str(&format!(
        "<text x=\"{:.1}\" y=\"21\" text-anchor=\"middle\" fill=\"#0f172a\" font-size=\"13\" font-weight=\"bold\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
        CHART_W * 0.5,
        escape_html(title)
    ));

    // Horizontal gridlines & Y ticks (4 intervals)
    for step in 0..=4 {
        let frac = step as f64 / 4.0;
        let y_val = min_y + (max_y - min_y) * frac;
        let py = map_y(y_val);
        out.push_str(&format!(
            "<line x1=\"{PAD_LEFT:.1}\" y1=\"{py:.1}\" x2=\"{:.1}\" y2=\"{py:.1}\" stroke=\"#cbd5e1\" stroke-width=\"1\"/>",
            PAD_LEFT + plot_w
        ));
        out.push_str(&format!(
            "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\" fill=\"#334155\" font-size=\"9.5\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
            PAD_LEFT - 6.0,
            py + 3.0,
            format_tick(y_val)
        ));
    }

    // Axes
    let axis_bottom = PAD_TOP + plot_h;
    out.push_str(&format!(
        "<line x1=\"{PAD_LEFT:.1}\" y1=\"{PAD_TOP:.1}\" x2=\"{PAD_LEFT:.1}\" y2=\"{axis_bottom:.1}\" stroke=\"#334155\" stroke-width=\"1.5\"/>"
    ));
    out.push_str(&format!(
        "<line x1=\"{PAD_LEFT:.1}\" y1=\"{axis_bottom:.1}\" x2=\"{:.1}\" y2=\"{axis_bottom:.1}\" stroke=\"#334155\" stroke-width=\"1.5\"/>",
        PAD_LEFT + plot_w
    ));

    // Group points by series
    let mut series_names: Vec<&str> = Vec::new();
    for p in points {
        if !series_names.contains(&p.series.as_str()) {
            series_names.push(p.series.as_str());
        }
    }
    const PALETTE: &[&str] = &["#2563eb", "#0d9488", "#ea580c", "#7c3aed", "#dc2626"];

    if mark == "bar" {
        let count = points.len().max(1);
        let slot_w = plot_w / count as f64;
        let bar_w = (slot_w * 0.65).clamp(8.0, 48.0);
        let zero_y = map_y(0.0).clamp(PAD_TOP, axis_bottom);
        for (idx, p) in points.iter().enumerate() {
            let color = PALETTE[series_names.iter().position(|&s| s == p.series).unwrap_or(0) % PALETTE.len()];
            let cx = PAD_LEFT + (idx as f64 + 0.5) * slot_w;
            let py = map_y(p.y_num);
            let top = py.min(zero_y);
            let h = (py - zero_y).abs().max(2.0);
            out.push_str(&format!(
                "<rect x=\"{:.1}\" y=\"{top:.1}\" width=\"{bar_w:.1}\" height=\"{h:.1}\" rx=\"2\" fill=\"{color}\"/>",
                cx - bar_w * 0.5
            ));
            if count <= 8 || idx == 0 || idx == count - 1 || idx % ((count / 6).max(1)) == 0 {
                let lbl: String = p.x_label.chars().take(10).collect();
                out.push_str(&format!(
                    "<text x=\"{cx:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#334155\" font-size=\"9\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
                    axis_bottom + 14.0,
                    escape_html(&lbl)
                ));
            }
        }
    } else {
        for (s_idx, s_name) in series_names.iter().enumerate() {
            let color = PALETTE[s_idx % PALETTE.len()];
            let series_pts: Vec<&DataPoint> =
                points.iter().filter(|p| p.series == *s_name).collect();
            if series_pts.is_empty() {
                continue;
            }
            if mark == "area" && series_pts.len() >= 2 {
                let mut d = String::new();
                for (i, p) in series_pts.iter().enumerate() {
                    let px = map_x(p.x_num);
                    let py = map_y(p.y_num);
                    if i == 0 {
                        d.push_str(&format!("M {px:.1} {axis_bottom:.1} L {px:.1} {py:.1}"));
                    } else {
                        d.push_str(&format!(" L {px:.1} {py:.1}"));
                    }
                }
                let last_x = map_x(series_pts.last().unwrap().x_num);
                d.push_str(&format!(" L {last_x:.1} {axis_bottom:.1} Z"));
                out.push_str(&format!(
                    "<path d=\"{d}\" fill=\"{color}\" fill-opacity=\"0.22\" stroke=\"none\"/>"
                ));
            }
            if matches!(mark, "line" | "area") && series_pts.len() >= 2 {
                let coords: Vec<String> = series_pts
                    .iter()
                    .map(|p| format!("{:.1},{:.1}", map_x(p.x_num), map_y(p.y_num)))
                    .collect();
                out.push_str(&format!(
                    "<polyline points=\"{}\" fill=\"none\" stroke=\"{color}\" stroke-width=\"2.4\" stroke-linejoin=\"round\" stroke-linecap=\"round\"/>",
                    coords.join(" ")
                ));
            }
            let r = if matches!(mark, "point" | "circle" | "scatter") { 4.2 } else { 3.2 };
            for p in &series_pts {
                let px = map_x(p.x_num);
                let py = map_y(p.y_num);
                out.push_str(&format!(
                    "<circle cx=\"{px:.1}\" cy=\"{py:.1}\" r=\"{r:.1}\" fill=\"{color}\" stroke=\"#f8fafc\" stroke-width=\"1\"/>"
                ));
            }
        }

        // X ticks
        if numeric_x {
            for step in 0..=4 {
                let frac = step as f64 / 4.0;
                let x_val = min_x + (max_x - min_x) * frac;
                let px = map_x(x_val);
                out.push_str(&format!(
                    "<text x=\"{px:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#334155\" font-size=\"9.5\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
                    axis_bottom + 14.0,
                    format_tick(x_val)
                ));
            }
        } else {
            let count = points.len();
            for (idx, p) in points.iter().enumerate() {
                if count <= 8 || idx == 0 || idx == count - 1 || idx % ((count / 6).max(1)) == 0 {
                    let px = map_x(p.x_num);
                    let lbl: String = p.x_label.chars().take(10).collect();
                    out.push_str(&format!(
                        "<text x=\"{px:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#334155\" font-size=\"9\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
                        axis_bottom + 14.0,
                        escape_html(&lbl)
                    ));
                }
            }
        }
    }

    // Axis titles
    out.push_str(&format!(
        "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#0f172a\" font-size=\"10.5\" font-weight=\"bold\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
        PAD_LEFT + plot_w * 0.5,
        CHART_H - 8.0,
        escape_html(x_title)
    ));
    out.push_str(&format!(
        "<text x=\"14\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#0f172a\" font-size=\"10.5\" font-weight=\"bold\" font-family=\"Helvetica, Arial, sans-serif\" transform=\"rotate(-90 14 {:.1})\">{}</text>",
        PAD_TOP + plot_h * 0.5,
        PAD_TOP + plot_h * 0.5,
        escape_html(y_title)
    ));

    out.push_str("</svg>");
    out
}

fn format_tick(v: f64) -> String {
    if (v - v.round()).abs() < 1e-6 && v.abs() < 1e9 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.2}")
    }
}

crate::form!(
    Plot,
    FormCard {
        id: "plot",
        senses: Senses::VISUAL,
        renderer: RendererKind::Scene,
        when_to_use: "Plot quantitative data, functions, bar charts, scatter plots, and trends from Vega-Lite JSON specs.",
        keywords: &[
            "plot",
            "chart",
            "graph",
            "data",
            "vega",
            "vegalite",
            "line",
            "bar",
            "scatter",
            "histogram",
            "trend",
            "axis",
            "axes",
            "series",
        ],
        syntax_hint: "Vega-Lite JSON with `mark` (line|bar|point|area), `data.values` array, optional `title` and `encoding` (`x`, `y`, `color`).",
        example: "{\"title\":\"Linear Growth\",\"mark\":\"line\",\"data\":{\"values\":[{\"x\":0,\"y\":0},{\"x\":1,\"y\":2},{\"x\":2,\"y\":4}]}}",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        let trimmed = block.body.trim();
        if trimmed.is_empty() {
            return;
        }

        if trimmed.lines().count() == 1 && looks_like_stage_directive(trimmed) {
            ir.warn(
                1,
                format!("Skipped \"{trimmed}\". Plot blocks expect a Vega-Lite JSON specification."),
            );
            return;
        }

        let spec: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                ir.error(
                    e.line() as u32,
                    format!(
                        "Invalid plot JSON at line {}, column {}: {e}",
                        e.line(),
                        e.column()
                    ),
                );
                return;
            }
        };

        if !spec.is_object() {
            ir.error(1, "Plot specification must be a JSON object with `mark` and `data.values`.");
            return;
        }

        let mark_opt = extract_mark(&spec);
        let values_opt = extract_values(&spec);
        let encoding = extract_encoding(&spec);

        if mark_opt.is_none() && values_opt.is_none() && encoding.is_none() {
            ir.error(
                1,
                "Plot JSON must include `data.values` (or `layer`) and `mark` or `encoding`.",
            );
            return;
        }

        let mark = mark_opt.unwrap_or_else(|| "line".to_string());
        let values = values_opt.map(Vec::as_slice).unwrap_or(&[]);

        let mut x_field = encoding
            .and_then(|e| e.get("x"))
            .and_then(|c| c.get("field"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut y_field = encoding
            .and_then(|e| e.get("y"))
            .and_then(|c| c.get("field"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let color_field = encoding
            .and_then(|e| e.get("color"))
            .and_then(|c| c.get("field"))
            .and_then(Value::as_str)
            .map(str::to_string);

        // Auto-infer x/y field names when encoding is omitted.
        if x_field.is_none() || y_field.is_none() {
            if let Some(first_obj) = values.iter().find_map(Value::as_object) {
                if x_field.is_none() {
                    x_field = if first_obj.contains_key("x") {
                        Some("x".to_string())
                    } else {
                        first_obj.keys().next().cloned()
                    };
                }
                if y_field.is_none() {
                    y_field = if first_obj.contains_key("y") {
                        Some("y".to_string())
                    } else {
                        first_obj
                            .keys()
                            .find(|k| Some(k.as_str()) != x_field.as_deref())
                            .cloned()
                    };
                }
            }
        }

        let x_key = x_field.as_deref().unwrap_or("x");
        let y_key = y_field.as_deref().unwrap_or("y");
        let x_title = encoding
            .and_then(|e| e.get("x"))
            .and_then(|c| c.get("title"))
            .and_then(Value::as_str)
            .unwrap_or(x_key);
        let y_title = encoding
            .and_then(|e| e.get("y"))
            .and_then(|c| c.get("title"))
            .and_then(Value::as_str)
            .unwrap_or(y_key);

        let mut points = Vec::new();
        let mut all_x_numeric = true;

        for (idx, row) in values.iter().enumerate() {
            if let Some(obj) = row.as_object() {
                let Some(y_val) = obj.get(y_key).and_then(value_as_f64) else {
                    continue;
                };
                let (x_num, x_label) = match obj.get(x_key) {
                    Some(xv) => match value_as_f64(xv) {
                        Some(n) => (n, format_tick(n)),
                        None => {
                            all_x_numeric = false;
                            (idx as f64, value_as_label(xv))
                        }
                    },
                    None => (idx as f64, idx.to_string()),
                };
                let series = color_field
                    .as_deref()
                    .and_then(|cf| obj.get(cf))
                    .map(value_as_label)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "series".to_string());
                points.push(DataPoint {
                    x_num,
                    x_label,
                    y_num: y_val,
                    series,
                });
            } else if let Some(y_val) = value_as_f64(row) {
                points.push(DataPoint {
                    x_num: idx as f64,
                    x_label: idx.to_string(),
                    y_num: y_val,
                    series: "series".to_string(),
                });
            }
        }

        if points.is_empty() {
            ir.error(
                1,
                format!(
                    "Plot `data.values` contains no plottable numeric points for y-field \"{y_key}\"."
                ),
            );
            return;
        }

        let title = extract_title(&spec)
            .unwrap_or_else(|| format!("{y_title} vs {x_title}"));
        let chart_svg = render_chart_svg(&title, &mark, x_title, y_title, &points, all_x_numeric);

        match render::eyes::validate_svg(&chart_svg) {
            Ok(asset) => {
                let label = format!("{title} ({mark}, {} pts)", points.len());
                ir.push(Op::Svg {
                    id: ir.id("chart"),
                    label,
                    svg: asset.svg,
                    width: CHART_W as f32,
                    height: CHART_H as f32,
                    place: Place::Auto,
                    at: None,
                });
            }
            Err(err) => {
                ir.error(1, format!("Failed to build plot SVG: {err}"));
            }
        }
    }
);
