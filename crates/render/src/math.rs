//! Math and chemical equation rendering via RaTeX (`ratex-svg`, `ratex-parser`, `ratex-layout`).
//!
//! Emits font-independent outlined `<path>` SVGs with zero `<text>` elements and full
//! `mhchem` (`\ce{...}`, `\pu{...}`) support.

use crate::{RenderError, RenderResult, SvgAsset};

/// Options controlling math/chemical-equation SVG rendering.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MathRenderOptions {
    /// User units per em (default `40.0`, matching RaTeX's standard DPR-1 scale).
    pub font_size: f64,
    /// Padding around the rendered expression in user units (default `4.0`).
    pub padding: f64,
    /// Stroke width for unfilled paths in user units (default `1.0`).
    pub stroke_width: f64,
}

/// Room above the layout box, in ems, whatever the padding: tall fractions, radical bars and
/// raised scripts can draw past the height the layout reports.
const HEADROOM_EM: f64 = 0.1;

impl Default for MathRenderOptions {
    fn default() -> Self {
        Self {
            font_size: 40.0,
            padding: 4.0,
            stroke_width: 1.0,
        }
    }
}

/// Render a LaTeX math or `mhchem` (`\ce{...}`, `\pu{...}`) expression to a self-contained
/// outlined `<path>` SVG with zero `<text>` elements.
pub fn render_latex(tex: &str) -> RenderResult<SvgAsset> {
    render_latex_with_options(tex, &MathRenderOptions::default())
}

/// Render a LaTeX math or `mhchem` expression with custom font size, padding, and stroke width.
pub fn render_latex_with_options(tex: &str, opts: &MathRenderOptions) -> RenderResult<SvgAsset> {
    let trimmed = tex.trim();
    if trimmed.is_empty() {
        return Err(RenderError::InvalidInput(
            "LaTeX expression must not be empty".to_string(),
        ));
    }
    if !opts.font_size.is_finite() || opts.font_size <= 0.0 {
        return Err(RenderError::InvalidInput(
            "font_size must be a positive finite number".to_string(),
        ));
    }
    if !opts.padding.is_finite() || opts.padding < 0.0 {
        return Err(RenderError::InvalidInput(
            "padding must be a non-negative finite number".to_string(),
        ));
    }

    let ast = ratex_parser::parse(trimmed).map_err(|e| RenderError::Math(e.to_string()))?;
    let layout_opts = ratex_layout::LayoutOptions::default();
    let lbox = ratex_layout::layout(&ast, &layout_opts);
    let display_list = ratex_layout::to_display_list(&lbox);

    let svg_opts = ratex_svg::SvgOptions {
        font_size: opts.font_size,
        padding: opts.padding,
        stroke_width: opts.stroke_width,
        embed_glyphs: true,
        ..Default::default()
    };

    let svg = ratex_svg::render_to_svg(&display_list, &svg_opts);
    Ok(SvgAsset::from_svg(with_headroom(
        &svg,
        HEADROOM_EM * opts.font_size,
    )))
}

/// Raise the top of the root `viewBox`, growing the declared height to match.
fn with_headroom(svg: &str, headroom: f64) -> String {
    let (_, _, view_box) = crate::parse_svg_dimensions(svg);
    let parts: Vec<&str> = view_box.iter().flat_map(|v| v.split_whitespace()).collect();
    let [left, top, width, height] = parts[..] else {
        return svg.to_string();
    };
    let (Ok(top_at), Ok(tall)) = (top.parse::<f64>(), height.parse::<f64>()) else {
        return svg.to_string();
    };
    let raised = tall + headroom;
    svg.replacen(
        &format!("viewBox=\"{left} {top} {width} {height}\""),
        &format!("viewBox=\"{left} {} {width} {raised}\"", top_at - headroom),
        1,
    )
    .replacen(
        &format!("height=\"{height}pt\""),
        &format!("height=\"{raised}pt\""),
        1,
    )
}
