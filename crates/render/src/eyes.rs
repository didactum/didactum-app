//! Deterministic headless SVG rasterizer (`resvg 0.51` + `tiny-skia 0.12`) and numeric
//! visual-QA (`eyes`) checks: WCAG 2.1 contrast, bounding-box layout auditing, and shader
//! blank-frame watchdog.

use serde::{Deserialize, Serialize};

use crate::{RenderError, RenderResult, SvgAsset};

// ---------------------------------------------------------------------------
// 1. Hardened `usvg` Options & Strict Parsed-Tree XML/SVG Allowlist (`roxmltree`)
// ---------------------------------------------------------------------------

/// Verified, sanitized SVG asset returned by [`sanitize_and_validate_svg`].
pub type ValidatedSvg = SvgAsset;

/// Strictly allowlisted static SVG element local names (case-insensitive).
///
/// Explicitly excludes active/external/SMIL elements such as `script`, `foreignObject`,
/// `iframe`, `object`, `embed`, `a`, `image`, `feImage`, `set`, `animate`,
/// `animateTransform`, `animateMotion`, etc.
const ALLOWED_SVG_ELEMENTS: &[&str] = &[
    "svg",
    "g",
    "defs",
    "title",
    "desc",
    "symbol",
    "use",
    "path",
    "circle",
    "ellipse",
    "rect",
    "line",
    "polyline",
    "polygon",
    "text",
    "tspan",
    "lineargradient",
    "radialgradient",
    "stop",
    "clippath",
    "mask",
    "pattern",
    "marker",
    "style",
];

const SVG_NS: &str = "http://www.w3.org/2000/svg";

/// Returns hardened `resvg::usvg::Options` with `resources_dir` disabled (`None`) so
/// `usvg` can never resolve relative local filesystem paths.
pub fn safe_usvg_options() -> resvg::usvg::Options {
    resvg::usvg::Options {
        resources_dir: None,
        ..resvg::usvg::Options::default()
    }
}

/// Returns a hardened `resvg::usvg::ImageHrefResolver` that refuses ALL string paths/URLs
/// (`resolve_string` always returns `None` — blocking local file reads, `file://`, `http://`,
/// `https://`, and `//`) and permits ONLY `image/png` or `image/jpeg` in `resolve_data`
/// (blocking `image/svg+xml` recursive SVG data-URI bombs and `text/plain` sniffing).
pub fn safe_usvg_image_href_resolver() -> resvg::usvg::ImageHrefResolver<'static> {
    resvg::usvg::ImageHrefResolver {
        resolve_string: Box::new(|_, _, _| None),
        resolve_data: Box::new(|mime, data, _, _| match mime.to_ascii_lowercase().as_str() {
            "image/png" => Some(resvg::usvg::ImageKind::PNG(data)),
            "image/jpeg" | "image/jpg" => Some(resvg::usvg::ImageKind::JPEG(data)),
            _ => None,
        }),
    }
}

/// Returns hardened `resvg::usvg::Resolvers` using [`safe_usvg_image_href_resolver`].
pub fn safe_usvg_resolvers<'a>() -> resvg::usvg::Resolvers<'a> {
    resvg::usvg::Resolvers {
        image_href: safe_usvg_image_href_resolver(),
        ..resvg::usvg::Resolvers::default()
    }
}

/// Returns hardened `resvg::usvg::Resolvers` using [`safe_usvg_image_href_resolver`]
/// paired with a caller-supplied `FontResolver` (e.g. cached system fonts).
pub fn safe_usvg_resolvers_with_font<'a>(
    font: &'a dyn resvg::usvg::FontResolver,
) -> resvg::usvg::Resolvers<'a> {
    resvg::usvg::Resolvers {
        image_href: safe_usvg_image_href_resolver(),
        font,
    }
}

fn is_safe_fragment_ref(val: &str) -> bool {
    let Some(frag) = val.strip_prefix('#') else {
        return false;
    };
    !frag.is_empty()
        && frag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

fn strip_css_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let bytes = css.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            } else {
                break;
            }
        } else {
            let ch = css[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn validate_url_refs(lower: &str, context: &str) -> RenderResult<()> {
    let mut offset = 0;
    while let Some(rel) = lower[offset..].find("url(") {
        let start = offset + rel + 4;
        let Some(end_rel) = lower[start..].find(')') else {
            return Err(RenderError::InvalidInput(format!(
                "unterminated url(...) in {context}"
            )));
        };
        let raw_target = lower[start..start + end_rel].trim();
        let unquoted = if (raw_target.starts_with('"')
            && raw_target.ends_with('"')
            && raw_target.len() >= 2)
            || (raw_target.starts_with('\'')
                && raw_target.ends_with('\'')
                && raw_target.len() >= 2)
        {
            raw_target[1..raw_target.len() - 1].trim()
        } else {
            raw_target
        };
        if !is_safe_fragment_ref(unquoted) {
            return Err(RenderError::InvalidInput(format!(
                "forbidden non-fragment url(...) target in {context}"
            )));
        }
        offset = start + end_rel + 1;
    }
    Ok(())
}

fn check_css_text(text: &str, context: &str) -> RenderResult<()> {
    let lower = text.to_ascii_lowercase();
    let compact: String = lower
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && !c.is_ascii_control())
        .collect();

    if lower.contains("@import") || compact.contains("@import") {
        return Err(RenderError::InvalidInput(format!(
            "forbidden @import rule in {context}"
        )));
    }
    if compact.contains("expression(") {
        return Err(RenderError::InvalidInput(format!(
            "forbidden CSS expression(...) in {context}"
        )));
    }
    if compact.contains("image-set(") {
        return Err(RenderError::InvalidInput(format!(
            "forbidden CSS image-set(...) in {context}"
        )));
    }
    for scheme in ["javascript:", "vbscript:", "data:"] {
        if compact.contains(scheme) {
            return Err(RenderError::InvalidInput(format!(
                "forbidden `{scheme}` URI in {context}"
            )));
        }
    }
    validate_url_refs(&lower, context)?;
    Ok(())
}

fn validate_css_content(css: &str, context: &str) -> RenderResult<()> {
    if css.contains('\\') {
        return Err(RenderError::InvalidInput(format!(
            "forbidden CSS backslash escape in {context}"
        )));
    }
    // Check both raw CSS (defeats `"/*"` comment-in-string smuggling) and
    // comment-stripped CSS (defeats `url(/**/https://...)` comment splitting).
    check_css_text(css, context)?;
    let uncommented = strip_css_comments(css);
    check_css_text(&uncommented, context)
}

fn validate_attr_value(attr_local: &str, val: &str) -> RenderResult<()> {
    let lower = val.to_ascii_lowercase();
    let compact: String = lower
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && !c.is_ascii_control())
        .collect();
    for scheme in [
        "javascript:",
        "vbscript:",
        "data:text/html",
        "data:image/svg+xml",
    ] {
        if compact.contains(scheme) {
            return Err(RenderError::InvalidInput(format!(
                "forbidden `{scheme}` URI in attribute `{attr_local}`"
            )));
        }
    }
    validate_url_refs(&lower, &format!("attribute `{attr_local}`"))?;
    Ok(())
}

/// Strictly parse, allowlist-sanitize (via `roxmltree`), and `usvg`-validate an SVG document.
///
/// Defeats entity-encoding bypasses (`&#106;`, `&#x6A;`, `&#58;`, `&#9;`), arbitrary XML
/// namespace prefix bypasses (`xl:href`), DTD/ENTITY declarations, processing instructions,
/// forbidden active/SMIL/external tags (`script`, `foreignObject`, `a`, `image`, `set`,
/// `animate*`), `on*` event handlers, and CSS `@import` / escape / external `url(...)` vectors.
pub fn sanitize_and_validate_svg(raw: &str) -> Result<ValidatedSvg, RenderError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RenderError::InvalidInput(
            "SVG input must not be empty".to_string(),
        ));
    }

    let raw_lower = trimmed.to_ascii_lowercase();
    if raw_lower.contains("<!doctype") {
        return Err(RenderError::InvalidInput(
            "forbidden <!DOCTYPE declaration in SVG".to_string(),
        ));
    }
    if raw_lower.contains("<!entity") {
        return Err(RenderError::InvalidInput(
            "forbidden <!ENTITY declaration in SVG".to_string(),
        ));
    }

    let doc = roxmltree::Document::parse_with_options(
        trimmed,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: 50_000,
            ..roxmltree::ParsingOptions::default()
        },
    )
    .map_err(|e| RenderError::InvalidInput(format!("XML parse failed: {e}")))?;

    let root_el = doc.root_element();
    if !root_el.tag_name().name().eq_ignore_ascii_case("svg") {
        return Err(RenderError::InvalidInput(format!(
            "SVG root element must be <svg>, found <{}>",
            root_el.tag_name().name()
        )));
    }

    for node in doc.descendants() {
        if node.is_pi() {
            return Err(RenderError::InvalidInput(
                "forbidden XML processing instruction in SVG".to_string(),
            ));
        }
        if !node.is_element() {
            continue;
        }

        let tag_local = node.tag_name().name().to_ascii_lowercase();
        if !ALLOWED_SVG_ELEMENTS.contains(&tag_local.as_str()) {
            return Err(RenderError::InvalidInput(format!(
                "forbidden <{}> element in SVG",
                node.tag_name().name()
            )));
        }
        if let Some(ns) = node.tag_name().namespace() {
            if ns != SVG_NS {
                return Err(RenderError::InvalidInput(format!(
                    "forbidden non-SVG element namespace `{ns}` on <{}>",
                    node.tag_name().name()
                )));
            }
        }

        for attr in node.attributes() {
            let attr_local = attr.name().to_ascii_lowercase();
            let val = attr.value();

            if attr_local.starts_with("on") {
                return Err(RenderError::InvalidInput(format!(
                    "forbidden inline event handler `{}` in SVG",
                    attr.name()
                )));
            }

            if attr_local == "href" || attr_local == "src" {
                if !is_safe_fragment_ref(val) {
                    return Err(RenderError::InvalidInput(format!(
                        "forbidden non-fragment `{}` reference in SVG (only `#id` fragment references are permitted)",
                        attr.name()
                    )));
                }
                continue;
            }

            if attr_local == "style" {
                validate_css_content(val, "style attribute")?;
                continue;
            }

            validate_attr_value(&attr_local, val)?;
        }

        if tag_local == "style" {
            let mut combined_css = String::new();
            for child in node.descendants() {
                if let Some(text) = child.text() {
                    combined_css.push_str(text);
                }
            }
            validate_css_content(&combined_css, "<style> element")?;
        }
    }

    let opt = safe_usvg_options();
    let resolvers = safe_usvg_resolvers();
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

/// Validate an SVG document with strict allowlist sanitization (`roxmltree`) and hardened
/// `resvg::usvg`, returning a normalized [`SvgAsset`] carrying parsed intrinsic dimensions.
pub fn validate_svg(svg: &str) -> RenderResult<SvgAsset> {
    sanitize_and_validate_svg(svg)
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

    let opt = safe_usvg_options();
    let resolvers = safe_usvg_resolvers();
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

// ---------------------------------------------------------------------------
// 5. Deterministic Visual-Tells Linter (Quiet Zone, Edge Crowd, Palette, Jump)
// ---------------------------------------------------------------------------

/// Max occupied viewport area ratio before flagging `NO_QUIET_ZONE` (leave >= 28% breathing space).
pub const QUIET_ZONE_MAX_OCCUPIED_RATIO: f64 = 0.72;
/// Margin ratio from each viewport edge for `EDGE_CROWD` (3% => `< 30` or `> 970` on `0..1000`).
pub const EDGE_CROWD_MARGIN_RATIO: f64 = 0.03;
/// Max distinct saturated hex accent colors per sheet before flagging `PALETTE_SPRAWL`.
pub const PALETTE_SPRAWL_MAX_ACCENTS: usize = 7;
/// Max persistent ID center jump (as a fraction of stage width or height) between adjacent beats.
pub const ID_JUMP_MAX_RATIO: f64 = 0.35;

/// Machine-readable code for a mechanical educational-visual quality tell.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum VisualTellCode {
    #[serde(rename = "NO_QUIET_ZONE")]
    NoQuietZone,
    #[serde(rename = "EDGE_CROWD")]
    EdgeCrowd,
    #[serde(rename = "PALETTE_SPRAWL")]
    PaletteSprawl,
    #[serde(rename = "ID_JUMP")]
    IdJump,
}

impl VisualTellCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoQuietZone => "NO_QUIET_ZONE",
            Self::EdgeCrowd => "EDGE_CROWD",
            Self::PaletteSprawl => "PALETTE_SPRAWL",
            Self::IdJump => "ID_JUMP",
        }
    }
}

/// One deterministic visual-craft tell with a concise repair hint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VisualTell {
    pub code: VisualTellCode,
    pub detail: String,
    pub repair_hint: String,
}

impl VisualTell {
    /// Formats this tell as a single compact diagnostic line.
    pub fn format_line(&self) -> String {
        format!(
            "[{}] {} -> {}",
            self.code.as_str(),
            self.detail,
            self.repair_hint
        )
    }
}

fn is_full_bleed_box(b: &AuditBox, viewport_w: f64, viewport_h: f64) -> bool {
    b.x <= 1.0
        && b.y <= 1.0
        && (b.x + b.width) >= viewport_w - 1.0
        && (b.y + b.height) >= viewport_h - 1.0
}

/// Computes the union occupied area ratio (`0.0..=1.0`) of `boxes` inside `[0, vw] x [0, vh]`
/// using a fixed 50x50 occupancy grid so overlapping boxes are never double-counted.
pub fn occupied_area_ratio(boxes: &[AuditBox], viewport_w: f64, viewport_h: f64) -> f64 {
    if boxes.is_empty() || !viewport_w.is_finite() || !viewport_h.is_finite() {
        return 0.0;
    }
    if viewport_w <= 0.0 || viewport_h <= 0.0 {
        return 0.0;
    }
    const GRID: usize = 50;
    let mut covered = [false; GRID * GRID];
    for b in boxes {
        if !b.x.is_finite() || !b.y.is_finite() || !b.width.is_finite() || !b.height.is_finite() {
            continue;
        }
        if b.width <= 0.0 || b.height <= 0.0 || is_full_bleed_box(b, viewport_w, viewport_h) {
            continue;
        }
        let x0 = (b.x / viewport_w).clamp(0.0, 1.0);
        let y0 = (b.y / viewport_h).clamp(0.0, 1.0);
        let x1 = ((b.x + b.width) / viewport_w).clamp(0.0, 1.0);
        let y1 = ((b.y + b.height) / viewport_h).clamp(0.0, 1.0);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let c0 = (x0 * GRID as f64).floor().clamp(0.0, (GRID - 1) as f64) as usize;
        let c1 = (x1 * GRID as f64).ceil().clamp(0.0, GRID as f64) as usize;
        let r0 = (y0 * GRID as f64).floor().clamp(0.0, (GRID - 1) as f64) as usize;
        let r1 = (y1 * GRID as f64).ceil().clamp(0.0, GRID as f64) as usize;
        for row in r0..r1.max(r0 + 1).min(GRID) {
            for col in c0..c1.max(c0 + 1).min(GRID) {
                covered[row * GRID + col] = true;
            }
        }
    }
    let count = covered.iter().filter(|&&c| c).count();
    count as f64 / (GRID * GRID) as f64
}

/// Returns IDs of non-full-bleed boxes lying within `margin_ratio` of any viewport edge.
pub fn edge_crowded_ids(
    boxes: &[AuditBox],
    viewport_w: f64,
    viewport_h: f64,
    margin_ratio: f64,
) -> Vec<String> {
    if viewport_w <= 0.0 || viewport_h <= 0.0 || !margin_ratio.is_finite() {
        return Vec::new();
    }
    let mx = viewport_w * margin_ratio.clamp(0.0, 0.45);
    let my = viewport_h * margin_ratio.clamp(0.0, 0.45);
    let mut out = Vec::new();
    for b in boxes {
        if !b.x.is_finite() || !b.y.is_finite() || !b.width.is_finite() || !b.height.is_finite() {
            continue;
        }
        if is_full_bleed_box(b, viewport_w, viewport_h) {
            continue;
        }
        if b.x < mx
            || b.y < my
            || (b.x + b.width) > viewport_w - mx
            || (b.y + b.height) > viewport_h - my
        {
            out.push(b.id.clone());
        }
    }
    out
}

fn is_saturated_accent_rgb((r, g, b): (u8, u8, u8)) -> bool {
    let rf = f64::from(r) / 255.0;
    let gf = f64::from(g) / 255.0;
    let bf = f64::from(b) / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    let sat = if max > 1e-6 { delta / max } else { 0.0 };
    let lum = 0.5 * (max + min);
    sat >= 0.30 && max >= 0.20 && (0.12..=0.88).contains(&lum)
}

fn is_svg_ref_prefix(prefix: &str) -> bool {
    let lower = prefix.to_ascii_lowercase();
    lower.ends_with("url(")
        || lower.ends_with("href=\"")
        || lower.ends_with("href='")
        || lower.ends_with("id=\"")
        || lower.ends_with("id='")
}

/// Extracts deduplicated lowercase `#rrggbb` saturated accent colors across arbitrary SVG,
/// `@kinetic`, or `@stack` specification strings, ignoring neutrals and fragment IDs.
pub fn extract_saturated_hex_accents(texts: &[&str]) -> Vec<String> {
    use std::collections::BTreeSet;
    let mut set = BTreeSet::new();
    for &text in texts {
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'#' {
                let prefix_start = i.saturating_sub(12);
                if i > 0 && is_svg_ref_prefix(&text[prefix_start..i]) {
                    i += 1;
                    continue;
                }
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                    end += 1;
                }
                let len = end - start;
                let trailing_word = end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
                if !trailing_word && matches!(len, 3 | 6 | 8) {
                    let hex_slice = &text[start..end];
                    // Skip fully transparent #RRGGBBAA colors.
                    let transparent = len == 8
                        && u8::from_str_radix(&hex_slice[6..8], 16).ok() == Some(0);
                    if !transparent {
                        if let Ok(rgb) = parse_hex_rgb(hex_slice) {
                            if is_saturated_accent_rgb(rgb) {
                                set.insert(format!("#{:02x}{:02x}{:02x}", rgb.0, rgb.1, rgb.2));
                            }
                        }
                    }
                }
                i = end.max(i + 1);
            } else {
                i += 1;
            }
        }
    }
    set.into_iter().collect()
}

/// Returns `(id, dx_ratio, dy_ratio)` for every persistent ID whose center jumps more than
/// `max_jump_ratio` of viewport width or height between `prev_boxes` and `curr_boxes`.
pub fn find_id_jumps(
    prev_boxes: &[AuditBox],
    curr_boxes: &[AuditBox],
    viewport_w: f64,
    viewport_h: f64,
    max_jump_ratio: f64,
) -> Vec<(String, f64, f64)> {
    use std::collections::BTreeMap;
    if viewport_w <= 0.0 || viewport_h <= 0.0 || !max_jump_ratio.is_finite() {
        return Vec::new();
    }
    let prev_centers: BTreeMap<&str, (f64, f64)> = prev_boxes
        .iter()
        .map(|b| (b.id.as_str(), (b.x + b.width * 0.5, b.y + b.height * 0.5)))
        .collect();
    let mut jumps = Vec::new();
    for b in curr_boxes {
        if let Some(&(px, py)) = prev_centers.get(b.id.as_str()) {
            let cx = b.x + b.width * 0.5;
            let cy = b.y + b.height * 0.5;
            let dx_ratio = (cx - px).abs() / viewport_w;
            let dy_ratio = (cy - py).abs() / viewport_h;
            if dx_ratio > max_jump_ratio || dy_ratio > max_jump_ratio {
                jumps.push((b.id.clone(), dx_ratio, dy_ratio));
            }
        }
    }
    jumps
}

/// Runs all 4 deterministic visual-tells checks (`NO_QUIET_ZONE`, `EDGE_CROWD`, `PALETTE_SPRAWL`,
/// `ID_JUMP`) and returns concise findings with actionable repair hints.
pub fn audit_visual_tells(
    boxes: &[AuditBox],
    viewport_w: f64,
    viewport_h: f64,
    color_sources: &[&str],
    adjacent_beat_pairs: &[(&[AuditBox], &[AuditBox])],
) -> Vec<VisualTell> {
    let mut tells = Vec::new();

    let occupied = occupied_area_ratio(boxes, viewport_w, viewport_h);
    if occupied > QUIET_ZONE_MAX_OCCUPIED_RATIO {
        tells.push(VisualTell {
            code: VisualTellCode::NoQuietZone,
            detail: format!("occupied {:.0}% of stage (>72%)", occupied * 100.0),
            repair_hint: "Remove or group elements; leave >=28% breathing space.".to_string(),
        });
    }

    let crowded = edge_crowded_ids(boxes, viewport_w, viewport_h, EDGE_CROWD_MARGIN_RATIO);
    if !crowded.is_empty() {
        let preview = if crowded.len() > 4 {
            format!("{} (+{} more)", crowded[..4].join(", "), crowded.len() - 4)
        } else {
            crowded.join(", ")
        };
        tells.push(VisualTell {
            code: VisualTellCode::EdgeCrowd,
            detail: format!("{preview} within 3% of stage edge"),
            repair_hint: "Add margin or switch to full-bleed layout.".to_string(),
        });
    }

    let accents = extract_saturated_hex_accents(color_sources);
    if accents.len() > PALETTE_SPRAWL_MAX_ACCENTS {
        tells.push(VisualTell {
            code: VisualTellCode::PaletteSprawl,
            detail: format!(
                "{} saturated accent colors (>{PALETTE_SPRAWL_MAX_ACCENTS})",
                accents.len()
            ),
            repair_hint: "Constrain to 2-4 deliberate role colors.".to_string(),
        });
    }

    let mut seen_jump_ids = std::collections::BTreeSet::new();
    for (prev, curr) in adjacent_beat_pairs {
        for (id, dx, dy) in find_id_jumps(prev, curr, viewport_w, viewport_h, ID_JUMP_MAX_RATIO) {
            if seen_jump_ids.insert(id.clone()) {
                let pct = dx.max(dy) * 100.0;
                tells.push(VisualTell {
                    code: VisualTellCode::IdJump,
                    detail: format!("{id} jumped {pct:.0}% across beats (>35%)"),
                    repair_hint: "Keep persistent IDs anchored across beats (<=35% shift).".to_string(),
                });
            }
        }
    }

    tells
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visual_tells_catches_no_quiet_zone_and_ignores_sparse_layouts() {
        let sparse = vec![
            AuditBox::new("a", 100.0, 100.0, 180.0, 100.0),
            AuditBox::new("b", 400.0, 100.0, 180.0, 100.0),
        ];
        assert!(occupied_area_ratio(&sparse, 1000.0, 1000.0) < 0.10);
        assert!(audit_visual_tells(&sparse, 1000.0, 1000.0, &[], &[]).is_empty());

        let crowded_sheet = vec![
            AuditBox::new("p1", 50.0, 50.0, 440.0, 440.0),
            AuditBox::new("p2", 510.0, 50.0, 440.0, 440.0),
            AuditBox::new("p3", 50.0, 510.0, 440.0, 440.0),
            AuditBox::new("p4", 510.0, 510.0, 440.0, 440.0),
        ];
        let tells = audit_visual_tells(&crowded_sheet, 1000.0, 1000.0, &[], &[]);
        assert!(
            tells.iter().any(|t| t.code == VisualTellCode::NoQuietZone),
            "expected NO_QUIET_ZONE, got {tells:?}"
        );
    }

    #[test]
    fn visual_tells_catches_edge_crowd_and_skips_full_bleed() {
        let boxes = vec![
            AuditBox::new("bg", 0.0, 0.0, 1000.0, 1000.0),
            AuditBox::new("left_hug", 12.0, 200.0, 120.0, 60.0),
            AuditBox::new("right_hug", 880.0, 200.0, 100.0, 60.0),
            AuditBox::new("safe", 200.0, 200.0, 140.0, 80.0),
        ];
        let crowded = edge_crowded_ids(&boxes, 1000.0, 1000.0, EDGE_CROWD_MARGIN_RATIO);
        assert_eq!(crowded, vec!["left_hug".to_string(), "right_hug".to_string()]);
    }

    #[test]
    fn visual_tells_catches_palette_sprawl_and_ignores_neutrals_and_refs() {
        let clean = [
            r##"<svg><rect fill="#0b1118" stroke="#f1f5f9"/><circle fill="#38bdf8" stroke="#a78bfa"/><use href="#abc"/></svg>"##,
        ];
        assert_eq!(extract_saturated_hex_accents(&clean).len(), 2);

        let sprawl = [
            r##"{"bg":"#080a14","a":"#ef4444","b":"#f97316","c":"#eab308","d":"#22c55e","e":"#06b6d4","f":"#3b82f6","g":"#a855f7","h":"#ec4899"}"##,
        ];
        let tells = audit_visual_tells(&[], 1000.0, 1000.0, &sprawl, &[]);
        assert!(
            tells.iter().any(|t| t.code == VisualTellCode::PaletteSprawl),
            "expected PALETTE_SPRAWL, got {tells:?}"
        );
    }

    #[test]
    fn visual_tells_catches_id_jump_across_adjacent_beats() {
        let prev = vec![AuditBox::new("orb", 100.0, 200.0, 100.0, 60.0)];
        let curr_small = vec![AuditBox::new("orb", 300.0, 200.0, 100.0, 60.0)];
        let curr_big = vec![AuditBox::new("orb", 620.0, 200.0, 100.0, 60.0)];

        assert!(find_id_jumps(&prev, &curr_small, 1000.0, 1000.0, ID_JUMP_MAX_RATIO).is_empty());
        let tells = audit_visual_tells(
            &curr_big,
            1000.0,
            1000.0,
            &[],
            &[(&prev[..], &curr_big[..])],
        );
        assert!(
            tells.iter().any(|t| t.code == VisualTellCode::IdJump),
            "expected ID_JUMP, got {tells:?}"
        );
    }
}
