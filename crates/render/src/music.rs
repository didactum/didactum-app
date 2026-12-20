//! Music notation engraving via `acorde` & `acorde-render-svg`.
//!
//! Supports SMuFL Bravura engraving mode (emitting standard SMuFL code points like `&#xE050;`)
//! and a font-independent vector fallback, while preserving interactive `data-note-addr` hit
//! targets in both modes.

use crate::{RenderError, RenderResult, SvgAsset};

/// Default SMuFL music font family used for publication-grade engraving.
pub const DEFAULT_SMUFL_FONT: &str = "Bravura";

/// Render an ABC notation score to SVG.
///
/// - When `smufl` is `true`, renders in SMuFL engraved mode targeting `"Bravura"` (emitting
///   standard SMuFL glyphs such as `&#xE050;` treble clef and `&#xE0A4;` noteheads).
/// - When `smufl` is `false`, renders in clean vector fallback mode requiring no external music font.
///
/// Both modes preserve `data-note-addr` attributes for note-level hit testing and playback sync.
pub fn render_abc(abc: &str, smufl: bool) -> RenderResult<SvgAsset> {
    render_abc_with_font(abc, smufl, DEFAULT_SMUFL_FONT)
}

/// Render an ABC notation score with an explicit SMuFL font family name, falling back cleanly
/// to vector mode if `smufl` is `false` or the font name is blank.
pub fn render_abc_with_font(
    abc: &str,
    smufl: bool,
    smufl_font_family: &str,
) -> RenderResult<SvgAsset> {
    let trimmed = abc.trim();
    if trimmed.is_empty() {
        return Err(RenderError::InvalidInput(
            "ABC score must not be empty".to_string(),
        ));
    }

    let score = acorde::io::abc::parse_abc(trimmed)
        .map_err(|e| RenderError::Music(format!("ABC parse failed: {e}")))?;

    let opts = acorde_render_svg::SvgRenderOptions::default();
    let use_smufl = smufl && !smufl_font_family.trim().is_empty();

    let svg = if use_smufl {
        let cfg = acorde_render_svg::SvgRenderConfig::new(opts)
            .with_smufl_font(smufl_font_family.trim());
        match acorde_render_svg::render_svg_with_config(&score, &cfg) {
            Ok(rendered) => rendered,
            Err(_) => {
                // Clean vector fallback if SMuFL config fails for any reason.
                acorde_render_svg::render_svg(
                    &score,
                    &acorde_render_svg::SvgRenderOptions::default(),
                )
                .map_err(|e| RenderError::Music(format!("SVG music render failed: {e}")))?
            }
        }
    } else {
        acorde_render_svg::render_svg(&score, &opts)
            .map_err(|e| RenderError::Music(format!("SVG vector music render failed: {e}")))?
    };

    Ok(SvgAsset::from_svg(svg))
}
