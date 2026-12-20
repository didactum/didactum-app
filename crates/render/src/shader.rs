//! WGSL shader validation and cross-compilation via `naga 31.0.1`.
//!
//! - Validates WGSL and reports exact 1-indexed line/column errors (never silent black canvas).
//! - Emits `#version 300 es` WebGL2 vertex & fragment shaders (`ADJUST_COORDINATE_SPACE`).
//! - Extracts GLSL uniform block names from `ReflectionInfo::uniforms` alongside exact
//!   std140 byte offsets (safely handling `naga`'s trailing `_` mangling on digit-ending fields).
//! - Emits optional MSL for future native Apple Metal rendering.

use std::collections::BTreeMap;

use naga::back::glsl;
use naga::back::msl;
use naga::valid::{Capabilities, ValidationFlags, Validator};
use naga::{ArraySize, Handle, Module, ScalarKind, ShaderStage, Type, TypeInner, VectorSize};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Structured WGSL parse, validation, or backend emission error with exact source location.
#[derive(Debug, Clone, Error, Serialize, Deserialize, PartialEq, Eq)]
pub enum ShaderError {
    #[error("WGSL parse error at line {line:?}, column {column:?}: {message}")]
    Parse {
        message: String,
        line: Option<u32>,
        column: Option<u32>,
        snippet: Option<String>,
    },

    #[error("WGSL validation error at line {line:?}, column {column:?}: {message}")]
    Validation {
        message: String,
        line: Option<u32>,
        column: Option<u32>,
        snippet: Option<String>,
    },

    #[error("WGSL shader is missing a required @{stage} entry point")]
    MissingEntryPoint { stage: String },

    #[error("GLSL ES 3.00 emission failed for {stage} stage: {message}")]
    GlslEmit { stage: String, message: String },
}

/// Metadata for one member inside a std140 uniform buffer struct.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UniformFieldMeta {
    /// Original WGSL struct field name (e.g. `"source1"`).
    pub name: String,
    /// Corresponding GLSL identifier emitted by `naga` (e.g. `"source1_"` for digit-ending names).
    pub glsl_name: String,
    /// Human-readable WGSL type descriptor (e.g. `"vec2<f32>"`, `"f32"`).
    pub ty: String,
    /// Exact byte offset inside the std140 uniform block.
    pub offset: u32,
    /// Byte size of this field in std140 layout.
    pub size: u32,
    /// Required std140 base alignment in bytes.
    pub alignment: u32,
}

/// Reflected uniform buffer block ready for WebGL2 `gl.getUniformBlockIndex` + std140 upload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UniformBlockMeta {
    pub group: u32,
    pub binding: u32,
    pub var_name: String,
    /// Exact runtime block name from `naga::back::glsl::ReflectionInfo::uniforms`.
    pub glsl_block_name: String,
    /// Stage where this GLSL uniform block appears (`"vertex"` or `"fragment"`).
    pub stage: String,
    /// Total std140 byte size rounded up to a 16-byte multiple.
    pub byte_size: u32,
    pub fields: Vec<UniformFieldMeta>,
}

/// Validated WGSL shader plus WebGL2 GLSL ES 3.00, std140 uniform reflection, and optional MSL.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompiledShader {
    pub wgsl: String,
    pub vertex_entry: String,
    pub fragment_entry: String,
    pub vertex_glsl: String,
    pub fragment_glsl: String,
    pub uniform_blocks: Vec<UniformBlockMeta>,
    pub msl: Option<String>,
}

/// Validate WGSL source, emit WebGL2 `#version 300 es` vertex & fragment shaders, compute
/// std140 uniform reflection metadata, and emit MSL if supported.
pub fn compile_wgsl(wgsl: &str) -> Result<CompiledShader, ShaderError> {
    let module = naga::front::wgsl::parse_str(wgsl).map_err(|err| {
        let loc = err.location(wgsl);
        let line = loc.map(|l| l.line_number);
        let column = loc.map(|l| l.line_position);
        ShaderError::Parse {
            message: err.message().to_string(),
            line,
            column,
            snippet: line.and_then(|ln| source_line(wgsl, ln)),
        }
    })?;

    let info = Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .map_err(|err| {
            let loc = err.location(wgsl);
            let line = loc.map(|l| l.line_number);
            let column = loc.map(|l| l.line_position);
            ShaderError::Validation {
                message: err.as_inner().to_string(),
                line,
                column,
                snippet: line.and_then(|ln| source_line(wgsl, ln)),
            }
        })?;

    let vertex_entry = module
        .entry_points
        .iter()
        .find(|ep| ep.stage == ShaderStage::Vertex)
        .map(|ep| ep.name.clone())
        .ok_or_else(|| ShaderError::MissingEntryPoint {
            stage: "vertex".to_string(),
        })?;

    let fragment_entry = module
        .entry_points
        .iter()
        .find(|ep| ep.stage == ShaderStage::Fragment)
        .map(|ep| ep.name.clone())
        .ok_or_else(|| ShaderError::MissingEntryPoint {
            stage: "fragment".to_string(),
        })?;

    let (vertex_glsl, vs_reflection) =
        emit_glsl_es300(&module, &info, ShaderStage::Vertex, &vertex_entry)?;
    let (fragment_glsl, fs_reflection) =
        emit_glsl_es300(&module, &info, ShaderStage::Fragment, &fragment_entry)?;

    let mut uniform_blocks = Vec::new();
    collect_uniform_blocks(&module, "vertex", &vs_reflection, &mut uniform_blocks);
    collect_uniform_blocks(&module, "fragment", &fs_reflection, &mut uniform_blocks);

    // Deterministic ordering by (stage, group, binding, glsl_block_name).
    uniform_blocks.sort_by(|a, b| {
        (a.stage.as_str(), a.group, a.binding, a.glsl_block_name.as_str()).cmp(&(
            b.stage.as_str(),
            b.group,
            b.binding,
            b.glsl_block_name.as_str(),
        ))
    });

    let msl_opts = msl::Options::default();
    let msl_pipe = msl::PipelineOptions::default();
    let msl = msl::write_string(&module, &info, &msl_opts, &msl_pipe)
        .ok()
        .map(|(src, _)| src);

    Ok(CompiledShader {
        wgsl: wgsl.to_string(),
        vertex_entry,
        fragment_entry,
        vertex_glsl,
        fragment_glsl,
        uniform_blocks,
        msl,
    })
}

fn emit_glsl_es300(
    module: &Module,
    info: &naga::valid::ModuleInfo,
    stage: ShaderStage,
    entry_point: &str,
) -> Result<(String, glsl::ReflectionInfo), ShaderError> {
    let stage_name = match stage {
        ShaderStage::Vertex => "vertex",
        ShaderStage::Fragment => "fragment",
        _ => "other",
    };

    let mut out = String::new();
    let options = glsl::Options {
        version: glsl::Version::Embedded {
            version: 300,
            is_webgl: true,
        },
        writer_flags: glsl::WriterFlags::ADJUST_COORDINATE_SPACE,
        binding_map: BTreeMap::new(),
        zero_initialize_workgroup_memory: true,
    };
    let pipeline_options = glsl::PipelineOptions {
        shader_stage: stage,
        entry_point: entry_point.to_string(),
        multiview: None,
    };

    let mut writer = glsl::Writer::new(
        &mut out,
        module,
        info,
        &options,
        &pipeline_options,
        naga::proc::BoundsCheckPolicies::default(),
    )
    .map_err(|e| ShaderError::GlslEmit {
        stage: stage_name.to_string(),
        message: e.to_string(),
    })?;

    let reflection = writer.write().map_err(|e| ShaderError::GlslEmit {
        stage: stage_name.to_string(),
        message: e.to_string(),
    })?;

    Ok((out, reflection))
}

fn collect_uniform_blocks(
    module: &Module,
    stage: &str,
    reflection: &glsl::ReflectionInfo,
    out: &mut Vec<UniformBlockMeta>,
) {
    for (&var_handle, glsl_block_name) in &reflection.uniforms {
        let gv = &module.global_variables[var_handle];
        let (group, binding) = gv
            .binding
            .as_ref()
            .map(|b| (b.group, b.binding))
            .unwrap_or((0, 0));
        let var_name = gv.name.clone().unwrap_or_else(|| "uniform_var".to_string());

        let (byte_size, fields) = compute_std140_block(module, gv.ty);
        out.push(UniformBlockMeta {
            group,
            binding,
            var_name,
            glsl_block_name: glsl_block_name.clone(),
            stage: stage.to_string(),
            byte_size,
            fields,
        });
    }
}

/// Compute GLSL std140 byte size and member offsets for a uniform global variable type.
fn compute_std140_block(module: &Module, ty_handle: Handle<Type>) -> (u32, Vec<UniformFieldMeta>) {
    let ty = &module.types[ty_handle];
    match &ty.inner {
        TypeInner::Struct { members, .. } => {
            let mut offset = 0u32;
            let mut fields = Vec::with_capacity(members.len());
            for (idx, m) in members.iter().enumerate() {
                let (align, size) = std140_align_and_size(module, m.ty);
                offset = round_up(offset, align);
                let name = m.name.clone().unwrap_or_else(|| format!("field_{idx}"));
                let glsl_name = naga_glsl_mangle_field(&name);
                fields.push(UniformFieldMeta {
                    name,
                    glsl_name,
                    ty: format_type_name(module, m.ty),
                    offset,
                    size,
                    alignment: align,
                });
                offset += size;
            }
            let total_size = round_up(offset, 16);
            (total_size, fields)
        }
        _ => {
            let (align, size) = std140_align_and_size(module, ty_handle);
            let total_size = round_up(size, 16);
            let field = UniformFieldMeta {
                name: "value".to_string(),
                glsl_name: "value".to_string(),
                ty: format_type_name(module, ty_handle),
                offset: 0,
                size,
                alignment: align,
            };
            (total_size, vec![field])
        }
    }
}

/// GLSL ES 3.00 std140 `(base_alignment, byte_size)` rules (OpenGL ES 3.0 spec §2.12.6.4).
fn std140_align_and_size(module: &Module, ty_handle: Handle<Type>) -> (u32, u32) {
    match &module.types[ty_handle].inner {
        TypeInner::Scalar(scalar) => {
            let w = u32::from(scalar.width).max(4);
            (w, w)
        }
        TypeInner::Vector { size, scalar } => {
            let comp = u32::from(scalar.width).max(4);
            match size {
                VectorSize::Bi => (comp * 2, comp * 2),
                VectorSize::Tri => (comp * 4, comp * 3),
                VectorSize::Quad => (comp * 4, comp * 4),
            }
        }
        TypeInner::Matrix {
            columns,
            rows,
            scalar,
        } => {
            // Column-major matrix: array of `columns` column vectors, each aligned to 16 bytes in std140.
            let comp = u32::from(scalar.width).max(4);
            let row_bytes = match rows {
                VectorSize::Bi => comp * 2,
                VectorSize::Tri | VectorSize::Quad => comp * 4,
            };
            let col_stride = round_up(row_bytes, 16);
            let col_count = match columns {
                VectorSize::Bi => 2,
                VectorSize::Tri => 3,
                VectorSize::Quad => 4,
            };
            (16, col_stride * col_count)
        }
        TypeInner::Array { base, size, .. } => {
            let (_base_align, base_size) = std140_align_and_size(module, *base);
            let elem_stride = round_up(base_size, 16);
            let count = match size {
                ArraySize::Constant(n) => n.get(),
                ArraySize::Pending(_) | ArraySize::Dynamic => 1,
            };
            (16, elem_stride * count)
        }
        TypeInner::Struct { members, .. } => {
            let mut offset = 0u32;
            let mut max_align = 16u32;
            for m in members {
                let (align, size) = std140_align_and_size(module, m.ty);
                max_align = max_align.max(align);
                offset = round_up(offset, align);
                offset += size;
            }
            let total = round_up(offset, max_align);
            (max_align, total)
        }
        _ => (16, 16),
    }
}

/// Mirror `naga`'s GLSL backend identifier escaping: fields ending in an ASCII digit get a
/// trailing `_` (e.g., `source1` -> `source1_`) to avoid colliding with internal SSA names.
fn naga_glsl_mangle_field(name: &str) -> String {
    if name.chars().last().is_some_and(|c| c.is_ascii_digit()) {
        format!("{name}_")
    } else {
        name.to_string()
    }
}

fn format_type_name(module: &Module, ty_handle: Handle<Type>) -> String {
    let ty = &module.types[ty_handle];
    if let Some(name) = &ty.name {
        return name.clone();
    }
    match &ty.inner {
        TypeInner::Scalar(s) => format_scalar(s.kind, s.width),
        TypeInner::Vector { size, scalar } => {
            let n = match size {
                VectorSize::Bi => 2,
                VectorSize::Tri => 3,
                VectorSize::Quad => 4,
            };
            format!("vec{n}<{}>", format_scalar(scalar.kind, scalar.width))
        }
        TypeInner::Matrix {
            columns,
            rows,
            scalar,
        } => {
            let c = match columns {
                VectorSize::Bi => 2,
                VectorSize::Tri => 3,
                VectorSize::Quad => 4,
            };
            let r = match rows {
                VectorSize::Bi => 2,
                VectorSize::Tri => 3,
                VectorSize::Quad => 4,
            };
            format!("mat{c}x{r}<{}>", format_scalar(scalar.kind, scalar.width))
        }
        TypeInner::Array { base, size, .. } => {
            let base_name = format_type_name(module, *base);
            match size {
                ArraySize::Constant(n) => format!("array<{base_name}, {}>", n.get()),
                _ => format!("array<{base_name}>"),
            }
        }
        TypeInner::Struct { .. } => "struct".to_string(),
        _ => "opaque".to_string(),
    }
}

fn format_scalar(kind: ScalarKind, width: u8) -> String {
    match (kind, width) {
        (ScalarKind::Float, 4) => "f32".to_string(),
        (ScalarKind::Float, 8) => "f64".to_string(),
        (ScalarKind::Sint, 4) => "i32".to_string(),
        (ScalarKind::Uint, 4) => "u32".to_string(),
        (ScalarKind::Bool, _) => "bool".to_string(),
        _ => format!("{kind:?}({width})"),
    }
}

const fn round_up(val: u32, align: u32) -> u32 {
    if align <= 1 {
        val
    } else {
        (val + align - 1) & !(align - 1)
    }
}

fn source_line(src: &str, line_1_indexed: u32) -> Option<String> {
    let idx = line_1_indexed.checked_sub(1)? as usize;
    src.lines().nth(idx).map(|s| s.trim_end().to_string())
}
