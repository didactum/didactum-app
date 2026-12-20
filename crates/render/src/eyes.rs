//! Deterministic headless SVG rasterizer (`resvg 0.51` + `tiny-skia 0.12`) and numeric
//! visual-QA (`eyes`) checks: WCAG 2.1 contrast, bounding-box layout auditing, and shader
//! blank-frame watchdog.

use serde::{Deserialize, Serialize};

use crate::{RenderError, RenderResult, SvgAsset};

// ---------------------------------------------------------------------------
// 1. Deterministic SVG -> PNG / RGBA Rasterization (`resvg` + `tiny-skia`)
// ---------------------------------------------------------------------------

/// Validate an SVG document with `resvg::usvg` and return a normalized [`SvgAsset`]
/// carrying parsed intrinsic dimensions.
pub fn validate_svg(svg: &str) -> RenderResult<SvgAsset> {
    let trimmed = svg.trim();
    if trimmed.is_empty() {
        return Err(RenderError::InvalidInput(
            "SVG input must not be empty".to_string(),
        ));
    }
    let opt = resvg::usvg::Options::default();
    let resolvers = resvg::usvg::Resolvers::default();
    let tree = resvg::usvg::Tree::from_str(trimmed, &opt, &resolvers)
        .map_err(|e| RenderError::Raster(format!("SVG parse failed: {e}")))?;
    let mut asset = SvgAsset::from_svg(trimmed.to_string());
    let sz = tree.size();
    if asset.width <= 0.0 && sz.width().is_finite() && sz.width() > 0.0 {
        asset.width = sz.width() as f64;
    }
    if asset.height <= 0.0 && sz.height().is_finite() && sz.height() > 0.0 {
        asset.height = sz.height() as f64;
    }
    Ok(asset)
}

/// Rasterize an SVG document deterministically into RGBA8 pixels (`width * height * 4` bytes).
pub fn rasterize_svg_rgba(svg: &str, width: u32, height: u32) -> RenderResult<Vec<u8>> {
    let pixmap = rasterize_svg_pixmap(svg, width, height)?;
    Ok(pixmap.data().to_vec())
}

/// Rasterize an SVG document deterministically into encoded PNG bytes.
pub fn rasterize_svg_png(svg: &str, width: u32, height: u32) -> RenderResult<Vec<u8>> {
    let pixmap = rasterize_svg_pixmap(svg, width, height)?;
    pixmap
        .encode_png()
        .map_err(|e| RenderError::Raster(format!("PNG encoding failed: {e}")))
}

fn rasterize_svg_pixmap(svg: &str, width: u32, height: u32) -> RenderResult<tiny_skia::Pixmap> {
    if width == 0 || height == 0 {
        return Err(RenderError::InvalidInput(
            "raster width and height must be > 0".to_string(),
        ));
    }
    if svg.trim().is_empty() {
        return Err(RenderError::InvalidInput(
            "SVG input must not be empty".to_string(),
        ));
    }

    let opt = resvg::usvg::Options::default();
    let resolvers = resvg::usvg::Resolvers::default();
    let tree = resvg::usvg::Tree::from_str(svg, &opt, &resolvers)
        .map_err(|e| RenderError::Raster(format!("SVG parse failed: {e}")))?;

    let mut pixmap = tiny_skia::Pixmap::new(width, height).ok_or_else(|| {
        RenderError::Raster(format!(
            "failed to allocate tiny-skia pixmap ({width}x{height})"
        ))
    })?;

    let sz = tree.size();
    let sx = width as f32 / sz.width().max(1.0);
    let sy = height as f32 / sz.height().max(1.0);
    // Preserve aspect ratio centered within the target canvas so vector art never distorts.
    let scale = sx.min(sy);
    let tx = (width as f32 - sz.width() * scale) * 0.5;
    let ty = (height as f32 - sz.height() * scale) * 0.5;
    let transform = tiny_skia::Transform::from_scale(scale, scale).post_translate(tx, ty);

    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Ok(pixmap)
}

// ---------------------------------------------------------------------------
// 2. WCAG 2.1 Contrast Ratio
// ---------------------------------------------------------------------------

/// Minimum contrast ratio required for WCAG 2.1 AA normal text.
pub const WCAG_AA_NORMAL_TEXT: f64 = 4.5;

/// Compute the WCAG 2.1 contrast ratio (`1.0..=21.0`) between two hex colors
/// (`#RGB`, `#RRGGBB`, or `#RRGGBBAA`, with or without leading `#`).
pub fn wcag_contrast_ratio(fg_hex: &str, bg_hex: &str) -> RenderResult<f64> {
    let fg = parse_hex_rgb(fg_hex)?;
    let bg = parse_hex_rgb(bg_hex)?;

    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (lighter, darker) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };

    Ok((lighter + 0.05) / (darker + 0.05))
}

/// Returns `true` if `fg_hex` on `bg_hex` meets WCAG 2.1 AA normal-text contrast (`>= 4.5`).
pub fn meets_wcag_aa(fg_hex: &str, bg_hex: &str) -> RenderResult<bool> {
    Ok(wcag_contrast_ratio(fg_hex, bg_hex)? >= WCAG_AA_NORMAL_TEXT)
}

fn parse_hex_rgb(hex: &str) -> RenderResult<(u8, u8, u8)> {
    let s = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    match s.len() {
        3 => {
            let r = u8::from_str_radix(&s[0..1], 16)
                .map_err(|_| RenderError::InvalidInput(format!("invalid hex color '{hex}'")))?;
            let g = u8::from_str_radix(&s[1..2], 16)
                .map_err(|_| RenderError::InvalidInput(format!("invalid hex color '{hex}'")))?;
            let b = u8::from_str_radix(&s[2..3], 16)
                .map_err(|_| RenderError::InvalidInput(format!("invalid hex color '{hex}'")))?;
            Ok((r * 17, g * 17, b * 17))
        }
        6 | 8 => {
            let r = u8::from_str_radix(&s[0..2], 16)
                .map_err(|_| RenderError::InvalidInput(format!("invalid hex color '{hex}'")))?;
            let g = u8::from_str_radix(&s[2..4], 16)
                .map_err(|_| RenderError::InvalidInput(format!("invalid hex color '{hex}'")))?;
            let b = u8::from_str_radix(&s[4..6], 16)
                .map_err(|_| RenderError::InvalidInput(format!("invalid hex color '{hex}'")))?;
            Ok((r, g, b))
        }
        _ => Err(RenderError::InvalidInput(format!(
            "invalid hex color '{hex}': expected #RGB, #RRGGBB, or #RRGGBBAA"
        ))),
    }
}

fn relative_luminance((r, g, b): (u8, u8, u8)) -> f64 {
    let lin = |c: u8| {
        let s = f64::from(c) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

// ---------------------------------------------------------------------------
// 3. Bounding-Box Layout Auditor (Overlap %, Clipping, Density/Clutter)
// ---------------------------------------------------------------------------

/// Axis-aligned scene box passed to [`audit_boxes`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AuditBox {
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Optional container/viewport bounds `[min_x, min_y, max_x, max_y]` for clipping detection.
    pub clip_bounds: Option<[f64; 4]>,
}

impl AuditBox {
    pub fn new(id: impl Into<String>, x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            id: id.into(),
            x,
            y,
            width,
            height,
            clip_bounds: None,
        }
    }

    pub fn with_viewport(mut self, width: f64, height: f64) -> Self {
        self.clip_bounds = Some([0.0, 0.0, width, height]);
        self
    }

    fn area(&self) -> f64 {
        self.width.max(0.0) * self.height.max(0.0)
    }
}

/// Numeric layout defect emitted by [`audit_boxes`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum LayoutIssue {
    /// Two boxes intersect by `overlap_pct` percent of the smaller box's area.
    Overlap {
        a: String,
        b: String,
        overlap_pct: f64,
    },
    /// A box extends outside its viewport/container bounds (or negative canvas coordinates).
    OutOfBounds {
        id: String,
        overflow_px: f64,
    },
    /// Excess visual density / clutter (`item_count` items covering `coverage_pct`%).
    Clutter {
        item_count: usize,
        coverage_pct: f64,
    },
}

/// Default clutter threshold: more than 16 concurrent items or > 80% viewport area coverage.
pub const CLUTTER_ITEM_THRESHOLD: usize = 16;
pub const CLUTTER_COVERAGE_PCT_THRESHOLD: f64 = 80.0;

/// Audit a slice of scene boxes for overlaps, out-of-bounds clipping, and clutter density.
pub fn audit_boxes(items: &[AuditBox]) -> Vec<LayoutIssue> {
    audit_boxes_impl(items, None)
}

/// Audit scene boxes against an explicit viewport `(viewport_width, viewport_height)`.
pub fn audit_boxes_in_viewport(
    items: &[AuditBox],
    viewport_width: f64,
    viewport_height: f64,
) -> Vec<LayoutIssue> {
    audit_boxes_impl(items, Some([0.0, 0.0, viewport_width, viewport_height]))
}

fn audit_boxes_impl(items: &[AuditBox], global_bounds: Option<[f64; 4]>) -> Vec<LayoutIssue> {
    let mut issues = Vec::new();

    // 1. Pairwise overlap %
    for i in 0..items.len() {
        for j in (i + 1)..items.len() {
            let a = &items[i];
            let b = &items[j];
            let ix0 = a.x.max(b.x);
            let iy0 = a.y.max(b.y);
            let ix1 = (a.x + a.width).min(b.x + b.width);
            let iy1 = (a.y + a.height).min(b.y + b.height);
            let iw = ix1 - ix0;
            let ih = iy1 - iy0;
            if iw > 0.0 && ih > 0.0 {
                let min_area = a.area().min(b.area());
                if min_area > 0.0 {
                    let overlap_pct = ((iw * ih) / min_area * 100.0).min(100.0);
                    issues.push(LayoutIssue::Overlap {
                        a: a.id.clone(),
                        b: b.id.clone(),
                        overlap_pct,
                    });
                }
            }
        }
    }

    // 2. Out-of-bounds clipping
    let mut inferred_bounds = global_bounds;
    for item in items {
        let bounds = item.clip_bounds.or(global_bounds);
        if inferred_bounds.is_none() {
            inferred_bounds = item.clip_bounds;
        }

        let overflow = if let Some([bx0, by0, bx1, by1]) = bounds {
            let left = (bx0 - item.x).max(0.0);
            let top = (by0 - item.y).max(0.0);
            let right = ((item.x + item.width) - bx1).max(0.0);
            let bottom = ((item.y + item.height) - by1).max(0.0);
            left.max(top).max(right).max(bottom)
        } else {
            let left = (-item.x).max(0.0);
            let top = (-item.y).max(0.0);
            left.max(top)
        };

        if overflow > 0.0 {
            issues.push(LayoutIssue::OutOfBounds {
                id: item.id.clone(),
                overflow_px: overflow,
            });
        }
    }

    // 3. Density / clutter check
    if !items.is_empty() {
        let total_item_area: f64 = items.iter().map(AuditBox::area).sum();
        let ref_area = if let Some([bx0, by0, bx1, by1]) = inferred_bounds {
            ((bx1 - bx0).max(1.0)) * ((by1 - by0).max(1.0))
        } else {
            let min_x = items.iter().map(|b| b.x).fold(f64::INFINITY, f64::min);
            let min_y = items.iter().map(|b| b.y).fold(f64::INFINITY, f64::min);
            let max_x = items
                .iter()
                .map(|b| b.x + b.width)
                .fold(f64::NEG_INFINITY, f64::max);
            let max_y = items
                .iter()
                .map(|b| b.y + b.height)
                .fold(f64::NEG_INFINITY, f64::max);
            ((max_x - min_x).max(1.0)) * ((max_y - min_y).max(1.0))
        };

        let coverage_pct = (total_item_area / ref_area) * 100.0;
        let exceeds_count = items.len() > CLUTTER_ITEM_THRESHOLD;
        let exceeds_coverage = inferred_bounds.is_some()
            && items.len() >= 2
            && coverage_pct > CLUTTER_COVERAGE_PCT_THRESHOLD;

        if exceeds_count || exceeds_coverage {
            issues.push(LayoutIssue::Clutter {
                item_count: items.len(),
                coverage_pct,
            });
        }
    }

    issues
}

// ---------------------------------------------------------------------------
// 4. Shader / Canvas Readback Watchdog (`detect_blank_frame`)
// ---------------------------------------------------------------------------

/// Detect whether an RGBA8 framebuffer is blank (empty, fully transparent, solid black, or
/// a uniform flat clear color with no rendered detail).
pub fn detect_blank_frame(rgba: &[u8], width: u32, height: u32) -> bool {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if expected == 0 || rgba.len() < expected {
        return true;
    }

    let pixels = &rgba[..expected];
    let mut visible_count = 0usize;
    let mut min_r = 255u8;
    let mut max_r = 0u8;
    let mut min_g = 255u8;
    let mut max_g = 0u8;
    let mut min_b = 255u8;
    let mut max_b = 0u8;
    let mut min_a = 255u8;
    let mut max_a = 0u8;

    for &[r, g, b, a] in pixels.as_chunks::<4>().0 {
        min_a = min_a.min(a);
        max_a = max_a.max(a);
        if a > 0 {
            visible_count += 1;
            min_r = min_r.min(r);
            max_r = max_r.max(r);
            min_g = min_g.min(g);
            max_g = max_g.max(g);
            min_b = min_b.min(b);
            max_b = max_b.max(b);
        }
    }

    // All pixels fully transparent -> blank.
    if visible_count == 0 {
        return true;
    }

    // If pixels exist on a transparent background (e.g. rasterized vector SVG with alpha
    // contrast between ink and transparent background), that's a non-blank frame!
    let has_alpha_contrast = max_a.saturating_sub(min_a) > 8;
    let has_rgb_contrast = max_r.saturating_sub(min_r) > 2
        || max_g.saturating_sub(min_g) > 2
        || max_b.saturating_sub(min_b) > 2;

    !(has_rgb_contrast || has_alpha_contrast)
}
