//! Hand-drawn sketch primitives (`roughr` + `kurbo`), pressure-sensitive freehand ink
//! (`perfect_freehand`), and true shaped typography metrics (`parley` + `harfrust`).

use std::cell::RefCell;
use std::fmt::Write as _;

use kurbo::{BezPath, Point, Shape};
use roughr::core::{Drawable, OpType, OptionsBuilder};
use roughr::generator::Generator;
use serde::{Deserialize, Serialize};

use crate::{RenderError, RenderResult};

// ---------------------------------------------------------------------------
// 1. Hand-drawn Sketch Primitives (`roughr` + `kurbo`)
// ---------------------------------------------------------------------------

/// Options controlling deterministic `roughr` sketch generation.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct SketchOptions {
    /// Deterministic PRNG seed — identical inputs + seed produce identical SVG paths.
    pub seed: u64,
    /// Roughness amplitude (`0.0` = clean, `1.0` = default hand-drawn, `2.0+` = very sketchy).
    pub roughness: f32,
    /// Line bowing curvature amplitude.
    pub bowing: f32,
}

impl Default for SketchOptions {
    fn default() -> Self {
        Self {
            seed: 345,
            roughness: 1.2,
            bowing: 1.0,
        }
    }
}

/// Generated SVG path `d` string with exact `kurbo` bounding box `[min_x, min_y, max_x, max_y]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SketchPath {
    pub d: String,
    pub bounds: [f64; 4],
    pub op_count: usize,
}

fn build_roughr_options(opts: &SketchOptions) -> RenderResult<roughr::core::Options> {
    OptionsBuilder::default()
        .seed(opts.seed)
        .roughness(opts.roughness)
        .bowing(opts.bowing)
        .build()
        .map_err(|e| RenderError::Ink(format!("roughr options error: {e}")))
}

fn drawable_to_sketch_path(drawable: &Drawable<f64>) -> SketchPath {
    let mut bez = BezPath::new();
    let mut d = String::new();
    let mut op_count = 0usize;

    for set in &drawable.sets {
        for op in &set.ops {
            match op.op {
                OpType::Move => {
                    if op.data.len() >= 2 {
                        let (x, y) = (op.data[0], op.data[1]);
                        bez.move_to(Point::new(x, y));
                        let _ = write!(d, "M{x:.2} {y:.2} ");
                        op_count += 1;
                    }
                }
                OpType::LineTo => {
                    if op.data.len() >= 2 {
                        let (x, y) = (op.data[0], op.data[1]);
                        bez.line_to(Point::new(x, y));
                        let _ = write!(d, "L{x:.2} {y:.2} ");
                        op_count += 1;
                    }
                }
                OpType::BCurveTo => {
                    if op.data.len() >= 6 {
                        let (x1, y1, x2, y2, x, y) = (
                            op.data[0], op.data[1], op.data[2], op.data[3], op.data[4], op.data[5],
                        );
                        bez.curve_to(Point::new(x1, y1), Point::new(x2, y2), Point::new(x, y));
                        let _ = write!(d, "C{x1:.2} {y1:.2} {x2:.2} {y2:.2} {x:.2} {y:.2} ");
                        op_count += 1;
                    }
                }
            }
        }
    }

    let bbox = bez.bounding_box();
    let bounds = if op_count == 0 {
        [0.0, 0.0, 0.0, 0.0]
    } else {
        [bbox.x0, bbox.y0, bbox.x1, bbox.y1]
    };

    SketchPath {
        d: d.trim_end().to_string(),
        bounds,
        op_count,
    }
}

/// Generate a deterministic hand-sketched rectangle SVG path.
pub fn sketch_rect(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    opts: &SketchOptions,
) -> RenderResult<SketchPath> {
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
        return Err(RenderError::InvalidInput(
            "sketch_rect coordinates must be finite".to_string(),
        ));
    }
    let ropts = build_roughr_options(opts)?;
    let gen = Generator::default();
    let drawable = gen.rectangle(x, y, width, height, &Some(ropts));
    Ok(drawable_to_sketch_path(&drawable))
}

/// Generate a deterministic hand-sketched line SVG path from `(x1, y1)` to `(x2, y2)`.
pub fn sketch_line(
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    opts: &SketchOptions,
) -> RenderResult<SketchPath> {
    if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
        return Err(RenderError::InvalidInput(
            "sketch_line coordinates must be finite".to_string(),
        ));
    }
    let ropts = build_roughr_options(opts)?;
    let gen = Generator::default();
    let drawable = gen.line(x1, y1, x2, y2, &Some(ropts));
    Ok(drawable_to_sketch_path(&drawable))
}

/// Generate a deterministic hand-sketched arrow SVG path from `(x1, y1)` to `(x2, y2)` with
/// two sketched arrowhead barbs of length `head_len`.
pub fn sketch_arrow(
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    head_len: f64,
    opts: &SketchOptions,
) -> RenderResult<SketchPath> {
    if !x1.is_finite()
        || !y1.is_finite()
        || !x2.is_finite()
        || !y2.is_finite()
        || !head_len.is_finite()
        || head_len <= 0.0
    {
        return Err(RenderError::InvalidInput(
            "sketch_arrow coordinates must be finite and head_len positive".to_string(),
        ));
    }

    let dx = x2 - x1;
    let dy = y2 - y1;
    let angle = dy.atan2(dx);
    let spread = std::f64::consts::FRAC_PI_6; // 30 degrees

    let barb1_x = x2 - head_len * (angle - spread).cos();
    let barb1_y = y2 - head_len * (angle - spread).sin();
    let barb2_x = x2 - head_len * (angle + spread).cos();
    let barb2_y = y2 - head_len * (angle + spread).sin();

    let shaft = sketch_line(x1, y1, x2, y2, opts)?;
    let barb1_opts = SketchOptions {
        seed: opts.seed.wrapping_add(1),
        ..*opts
    };
    let barb2_opts = SketchOptions {
        seed: opts.seed.wrapping_add(2),
        ..*opts
    };
    let barb1 = sketch_line(x2, y2, barb1_x, barb1_y, &barb1_opts)?;
    let barb2 = sketch_line(x2, y2, barb2_x, barb2_y, &barb2_opts)?;

    let mut d = String::with_capacity(shaft.d.len() + barb1.d.len() + barb2.d.len() + 2);
    d.push_str(&shaft.d);
    if !barb1.d.is_empty() {
        d.push(' ');
        d.push_str(&barb1.d);
    }
    if !barb2.d.is_empty() {
        d.push(' ');
        d.push_str(&barb2.d);
    }

    let bounds = [
        shaft.bounds[0].min(barb1.bounds[0]).min(barb2.bounds[0]),
        shaft.bounds[1].min(barb1.bounds[1]).min(barb2.bounds[1]),
        shaft.bounds[2].max(barb1.bounds[2]).max(barb2.bounds[2]),
        shaft.bounds[3].max(barb1.bounds[3]).max(barb2.bounds[3]),
    ];

    Ok(SketchPath {
        d,
        bounds,
        op_count: shaft.op_count + barb1.op_count + barb2.op_count,
    })
}

// ---------------------------------------------------------------------------
// 2. Pressure-Sensitive Freehand Ink (`perfect_freehand`)
// ---------------------------------------------------------------------------

/// Input sample for a learner or tutor freehand ink stroke.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct StrokePoint {
    pub x: f64,
    pub y: f64,
    /// Optional stylus pressure in `0.0..=1.0`.
    pub pressure: Option<f64>,
}

/// Options controlling `perfect_freehand` stroke synthesis.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct FreehandOptions {
    pub size: f64,
    pub thinning: f64,
    pub smoothing: f64,
    pub streamline: f64,
    pub simulate_pressure: bool,
}

impl Default for FreehandOptions {
    fn default() -> Self {
        Self {
            size: 8.0,
            thinning: 0.5,
            smoothing: 0.5,
            streamline: 0.5,
            simulate_pressure: false,
        }
    }
}

/// Closed pressure-sensitive outline polygon and SVG path `d`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FreehandStroke {
    pub d: String,
    pub outline: Vec<(f64, f64)>,
    pub bounds: [f64; 4],
}

/// Generate a closed pressure-sensitive ink stroke outline via `perfect_freehand`.
pub fn freehand_stroke(
    points: &[StrokePoint],
    opts: &FreehandOptions,
) -> RenderResult<FreehandStroke> {
    if points.is_empty() {
        return Err(RenderError::InvalidInput(
            "freehand_stroke requires at least one point".to_string(),
        ));
    }

    let input: Vec<perfect_freehand::InputPoint> = points
        .iter()
        .map(|p| perfect_freehand::InputPoint::Array([p.x, p.y], p.pressure))
        .collect();

    let pf_opts = perfect_freehand::StrokeOptions {
        size: Some(opts.size),
        thinning: Some(opts.thinning),
        smoothing: Some(opts.smoothing),
        streamline: Some(opts.streamline),
        simulate_pressure: Some(opts.simulate_pressure),
        ..Default::default()
    };

    let outline_pts = perfect_freehand::get_stroke(&input, &pf_opts);
    let d = perfect_freehand::get_svg_path_from_stroke(&outline_pts, true);

    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut outline = Vec::with_capacity(outline_pts.len());

    for pt in &outline_pts {
        let (x, y) = (pt[0], pt[1]);
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
        outline.push((x, y));
    }

    let bounds = if outline.is_empty() {
        [0.0, 0.0, 0.0, 0.0]
    } else {
        [min_x, min_y, max_x, max_y]
    };

    Ok(FreehandStroke { d, outline, bounds })
}

// ---------------------------------------------------------------------------
// 3. Shaped Typography Metrics (`parley` + `harfrust`)
// ---------------------------------------------------------------------------

/// Dominant script direction inferred from shaped runs.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum TextDirection {
    Ltr,
    Rtl,
    Mixed,
}

/// True shaped bounding box and line metrics produced by `parley` + `harfrust`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TextMetrics {
    pub width: f64,
    pub height: f64,
    pub line_count: usize,
    pub max_line_width: f64,
    pub direction: TextDirection,
    pub has_rtl: bool,
    pub shaper_direction: String,
}

thread_local! {
    static FONT_CX: RefCell<parley::FontContext> = RefCell::new(parley::FontContext::new());
    static LAYOUT_CX: RefCell<parley::LayoutContext<[u8; 4]>> = RefCell::new(parley::LayoutContext::new());
}

/// Shape and wrap `text` inside `max_width` at `font_size` using `parley` + `harfrust`,
/// returning exact shaped bounding metrics across Latin, CJK, Arabic RTL, and emoji scripts.
pub fn measure_text_box(text: &str, max_width: f32, font_size: f32) -> RenderResult<TextMetrics> {
    if !font_size.is_finite() || font_size <= 0.0 {
        return Err(RenderError::InvalidInput(
            "font_size must be positive and finite".to_string(),
        ));
    }
    if !max_width.is_finite() || max_width <= 0.0 {
        return Err(RenderError::InvalidInput(
            "max_width must be positive and finite".to_string(),
        ));
    }
    if text.is_empty() {
        return Ok(TextMetrics {
            width: 0.0,
            height: 0.0,
            line_count: 0,
            max_line_width: 0.0,
            direction: TextDirection::Ltr,
            has_rtl: false,
            shaper_direction: format!("{:?}", harfrust::Direction::LeftToRight),
        });
    }

    let metrics = FONT_CX.with(|font_cell| {
        LAYOUT_CX.with(|layout_cell| {
            let mut font_cx = font_cell.borrow_mut();
            let mut layout_cx = layout_cell.borrow_mut();

            let mut builder = layout_cx.ranged_builder(&mut font_cx, text, 1.0, true);
            builder.push_default(parley::StyleProperty::FontSize(font_size));
            let mut layout = builder.build(text);
            layout.break_all_lines(Some(max_width));

            let mut saw_ltr = false;
            let mut saw_rtl = false;
            let mut max_line_width = 0.0_f64;

            for line in layout.lines() {
                let lm = line.metrics();
                max_line_width = max_line_width.max(f64::from(lm.advance));
                for item in line.items() {
                    if let parley::PositionedLayoutItem::GlyphRun(gr) = item {
                        if gr.run().is_rtl() {
                            saw_rtl = true;
                        } else {
                            saw_ltr = true;
                        }
                    }
                }
            }

            let dominant_rtl = layout.is_rtl();
            let has_rtl = saw_rtl || dominant_rtl;
            let direction = match (saw_ltr, saw_rtl) {
                (true, true) => TextDirection::Mixed,
                (false, true) => TextDirection::Rtl,
                (true, false) => TextDirection::Ltr,
                (false, false) => {
                    if dominant_rtl {
                        TextDirection::Rtl
                    } else {
                        TextDirection::Ltr
                    }
                }
            };

            let hf_dir = if dominant_rtl {
                harfrust::Direction::RightToLeft
            } else {
                harfrust::Direction::LeftToRight
            };

            TextMetrics {
                width: f64::from(layout.width()),
                height: f64::from(layout.height()),
                line_count: layout.len(),
                max_line_width,
                direction,
                has_rtl,
                shaper_direction: format!("{hf_dir:?}"),
            }
        })
    });

    Ok(metrics)
}
