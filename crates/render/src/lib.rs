#![forbid(unsafe_code)]

//! Pure-Rust multi-sensory rendering, layout, shader cross-compilation, and numeric
//! visual-QA (`eyes`) engine for Didactum Living Sheet v1.

pub mod chem;
pub mod cutaway;
pub mod csg;
pub mod diagram;
pub mod eyes;
pub mod eyes_temporal;
pub mod geom3d;
pub mod ink;
pub mod math;
pub mod motion;
pub mod music;
pub mod sculpt;
pub mod sdf;
pub mod shader;
pub mod shader3d;

/// The vector types the 3D modules take.
pub use glam;

pub use glam;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Unified error type returned by `crates/render` operations.
#[derive(Debug, Error)]
pub enum RenderError {
    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("math rendering failed: {0}")]
    Math(String),

    #[error("chemistry rendering failed: {0}")]
    Chem(String),

    #[error("music rendering failed: {0}")]
    Music(String),

    #[error("diagram rendering failed: {0}")]
    Diagram(String),

    #[error("layout solving failed: {0}")]
    Layout(String),

    #[error("ink/text rendering failed: {0}")]
    Ink(String),

    #[error("shader compilation failed: {0}")]
    Shader(#[from] shader::ShaderError),

    #[error("rasterization failed: {0}")]
    Raster(String),
}

pub type RenderResult<T> = Result<T, RenderError>;

/// Rendered self-contained SVG asset with parsed intrinsic geometry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SvgAsset {
    pub svg: String,
    pub width: f64,
    pub height: f64,
    pub view_box: Option<String>,
}

impl SvgAsset {
    /// Construct an [`SvgAsset`] by extracting intrinsic dimensions from the root `<svg>` tag.
    pub(crate) fn from_svg(svg: String) -> Self {
        let (width, height, view_box) = parse_svg_dimensions(&svg);
        Self {
            svg,
            width,
            height,
            view_box,
        }
    }
}

/// Extract `(width, height, viewBox)` from the root `<svg ...>` opening tag.
pub(crate) fn parse_svg_dimensions(svg: &str) -> (f64, f64, Option<String>) {
    let Some(svg_start) = svg.find("<svg") else {
        return (0.0, 0.0, None);
    };
    let rest = &svg[svg_start..];
    let Some(tag_end) = rest.find('>') else {
        return (0.0, 0.0, None);
    };
    let tag = &rest[..tag_end];

    let view_box = extract_xml_attr(tag, "viewBox");
    let mut width = extract_xml_attr(tag, "width")
        .as_deref()
        .and_then(parse_svg_number);
    let mut height = extract_xml_attr(tag, "height")
        .as_deref()
        .and_then(parse_svg_number);

    if (width.is_none() || height.is_none()) && view_box.is_some() {
        if let Some(vb) = view_box.as_deref() {
            let nums: Vec<f64> = vb
                .split(|c: char| c.is_ascii_whitespace() || c == ',')
                .filter(|s| !s.is_empty())
                .filter_map(|s| s.parse::<f64>().ok())
                .collect();
            if nums.len() == 4 {
                if width.is_none() {
                    width = Some(nums[2]);
                }
                if height.is_none() {
                    height = Some(nums[3]);
                }
            }
        }
    }

    (width.unwrap_or(0.0), height.unwrap_or(0.0), view_box)
}

fn extract_xml_attr(tag: &str, attr_name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let needle = attr_name.as_bytes();
    let mut i = 0;
    while i + needle.len() < bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let prev_ok = i == 0 || bytes[i - 1].is_ascii_whitespace();
            if prev_ok {
                let mut j = i + needle.len();
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'=' {
                    j += 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                        let quote = bytes[j];
                        let val_start = j + 1;
                        if let Some(rel_end) = bytes[val_start..].iter().position(|&b| b == quote) {
                            return Some(tag[val_start..val_start + rel_end].to_string());
                        }
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn parse_svg_number(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.ends_with('%') {
        return None;
    }
    let numeric: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-' || *c == '+' || *c == 'e' || *c == 'E')
        .collect();
    numeric.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}
