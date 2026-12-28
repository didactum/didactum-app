//! The four looks a 3D scene can have. Each is WGSL, validated and cross-compiled by `naga` to
//! WebGL2 GLSL ES 3.00 for the Stage viewport and to MSL.

use std::sync::OnceLock;

use crate::shader::{compile_wgsl, CompiledShader, ShaderError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Look {
    #[default]
    TechnicalCutaway,
    EditorialCel,
    WhitePaperInk,
    TactileClay,
}

impl Look {
    pub const ALL: [Self; 4] =
        [Self::TechnicalCutaway, Self::EditorialCel, Self::WhitePaperInk, Self::TactileClay];

    /// The name a scene carries.
    pub fn id(self) -> &'static str {
        match self {
            Self::TechnicalCutaway => "technical-cutaway",
            Self::EditorialCel => "editorial-cel",
            Self::WhitePaperInk => "white-paper-ink",
            Self::TactileClay => "tactile-clay",
        }
    }

    /// Reads a full name or its last word: `ink`, `clay`, `cel`; `technical` too.
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|l| l.id() == raw || l.id().split('-').any(|word| word == raw))
    }

    fn wgsl(self) -> String {
        let shade = match self {
            Self::TechnicalCutaway => TECHNICAL,
            Self::EditorialCel => CEL,
            Self::WhitePaperInk => INK,
            Self::TactileClay => CLAY,
        };
        format!("{SHARED}\n{shade}")
    }

    /// The compiled look. Compiled once, since a board recompiles with every line it receives.
    pub fn compiled(self) -> Result<&'static CompiledShader, ShaderError> {
        static CACHE: [OnceLock<Result<CompiledShader, ShaderError>>; 4] = [const { OnceLock::new() }; 4];
        CACHE[self as usize].get_or_init(|| compile_wgsl(&self.wgsl())).as_ref().map_err(Clone::clone)
    }
}

/// The uniform block both stages read, in floats from its start. The viewport writes by these.
pub struct Uniform;

impl Uniform {
    pub const VIEW_PROJ: usize = 0;
    pub const MODEL: usize = 16;
    /// `xyz` normal, `w` offset.
    pub const CLIP_PLANE: usize = 32;
    pub const EYE: usize = 36;
    pub const COLOR: usize = 40;
    pub const INK: usize = 44;
    pub const PAPER: usize = 48;
    /// Is this part cut; hatch lines per unit; is it in focus; is the page dark.
    pub const FLAGS: usize = 52;
    pub const FLOATS: usize = 56;
}

const SHARED: &str = r"
struct Scene3D {
    u_view_proj: mat4x4<f32>,
    u_model: mat4x4<f32>,
    u_clip_plane: vec4<f32>,
    u_eye: vec4<f32>,
    u_color: vec4<f32>,
    u_ink: vec4<f32>,
    u_paper: vec4<f32>,
    u_flags: vec4<f32>,
}
@group(0) @binding(0) var<uniform> scene: Scene3D;

struct Varying {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) ao: f32,
}

@vertex
fn vs_main(
    @location(0) a_position: vec3<f32>,
    @location(1) a_normal: vec3<f32>,
    @location(2) a_ao: f32,
) -> Varying {
    var out: Varying;
    let world = scene.u_model * vec4<f32>(a_position, 1.0);
    out.clip = scene.u_view_proj * world;
    out.world = world.xyz;
    out.normal = (scene.u_model * vec4<f32>(a_normal, 0.0)).xyz;
    out.ao = a_ao;
    return out;
}

const KEY = vec3<f32>(0.42, 0.78, 0.46);
const FILL = vec3<f32>(-0.77, 0.15, 0.62);

fn is_cut_away(world: vec3<f32>) -> bool {
    return scene.u_flags.x > 0.5 && dot(scene.u_clip_plane.xyz, world) > scene.u_clip_plane.w;
}

// The far wall seen through the cut stands in for the solid. Its hatch is laid on the cutting
// plane, where the line of sight crosses it, so the section reads as one flat face.
fn section_hatch(world: vec3<f32>) -> f32 {
    let n = scene.u_clip_plane.xyz;
    let ray = world - scene.u_eye.xyz;
    let along = dot(n, ray);
    let t = (scene.u_clip_plane.w - dot(n, scene.u_eye.xyz)) / select(along, -0.0001, abs(along) < 0.0001);
    let p = scene.u_eye.xyz + ray * t;
    let across = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 0.0, 1.0), abs(n.x) > 0.7);
    let u = normalize(cross(n, across));
    let v = cross(n, u);
    let at = (dot(p, u) + dot(p, v)) * scene.u_flags.y;
    let line = abs(fract(at) - 0.5);
    let soft = max(fwidth(at), 0.001);
    // Too fine to draw: settle on the average instead of shimmering.
    return mix(1.0 - smoothstep(0.08, 0.08 + soft, line), 0.16, smoothstep(0.3, 0.8, soft));
}

// Outlines follow surfaces that turn away. A flat face seen at a slant has no outline of its own,
// and would go dark all over.
fn turning(n: vec3<f32>) -> f32 {
    return smoothstep(0.0002, 0.001, length(fwidth(n)));
}

fn focus_tint(color: vec3<f32>, rim: f32) -> vec3<f32> {
    return mix(color, scene.u_ink.rgb, scene.u_flags.z * (0.08 + 0.35 * rim));
}
";

const TECHNICAL: &str = r"
@fragment
fn fs_main(in: Varying, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let hatch = section_hatch(in.world);
    if (is_cut_away(in.world)) { discard; }
    let base = scene.u_color.rgb;
    if (!front) {
        let face = mix(base, scene.u_paper.rgb, 0.22);
        return vec4<f32>(mix(face, scene.u_ink.rgb, hatch * 0.45), scene.u_color.a);
    }
    let n = normalize(in.normal);
    let v = normalize(scene.u_eye.xyz - in.world);
    let key = max(dot(n, KEY), 0.0);
    let fill = max(dot(n, FILL), 0.0);
    let rim = pow(1.0 - max(dot(n, v), 0.0), 3.0);
    let gloss = pow(max(dot(n, normalize(v + KEY)), 0.0), 40.0);
    let lit = base * (0.36 + 0.58 * key + 0.2 * fill) * mix(0.6, 1.0, in.ao) + gloss * 0.14;
    let edged = mix(lit, mix(base, scene.u_ink.rgb, 0.6), rim * 0.55);
    return vec4<f32>(focus_tint(edged, rim), scene.u_color.a);
}
";

const CEL: &str = r"
@fragment
fn fs_main(in: Varying, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let hatch = section_hatch(in.world);
    let n = normalize(in.normal);
    let curve = turning(n);
    if (is_cut_away(in.world)) { discard; }
    let base = scene.u_color.rgb;
    if (!front) {
        let face = mix(base, vec3<f32>(1.0, 0.93, 0.8), 0.35);
        return vec4<f32>(mix(face, scene.u_ink.rgb, hatch * 0.3), scene.u_color.a);
    }
    let facing = max(dot(n, normalize(scene.u_eye.xyz - in.world)), 0.0);
    let light = dot(n, KEY) * 0.5 + 0.5;
    let soft = max(fwidth(light), 0.004);
    let mid = smoothstep(0.42 - soft, 0.42 + soft, light);
    let high = smoothstep(0.78 - soft, 0.78 + soft, light);
    let shadow = base * vec3<f32>(0.56, 0.5, 0.56);
    let body = mix(shadow, base * vec3<f32>(0.9, 0.86, 0.82), mid);
    let band = mix(body, mix(base, vec3<f32>(1.0, 0.95, 0.84), 0.28), high) * mix(0.65, 1.0, in.ao);
    let edge = (1.0 - smoothstep(0.16, 0.26, facing)) * curve;
    // Dark ink is lost on a dark page, so the outline turns light there.
    let outline = mix(base * 0.22, mix(base, vec3<f32>(1.0, 0.95, 0.84), 0.7), scene.u_flags.w);
    return vec4<f32>(focus_tint(mix(band, outline, edge * 0.9), edge), scene.u_color.a);
}
";

const INK: &str = r"
fn strokes(at: f32, width: f32) -> f32 {
    let soft = max(fwidth(at), 0.001);
    let line = abs(fract(at) - 0.5);
    return mix(1.0 - smoothstep(width, width + soft, line), width * 2.0, smoothstep(0.3, 0.8, soft));
}

@fragment
fn fs_main(in: Varying, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let hatch = section_hatch(in.world);
    let n = normalize(in.normal);
    let bend = length(fwidth(n));
    let curve = turning(n);
    let shade_lines = strokes((in.world.x + in.world.y - in.world.z) * scene.u_flags.y * 1.4, 0.13);
    if (is_cut_away(in.world)) { discard; }
    let paper = mix(scene.u_paper.rgb, scene.u_color.rgb, 0.26);
    let ink = scene.u_ink.rgb;
    if (!front) {
        return vec4<f32>(mix(mix(paper, scene.u_color.rgb, 0.2), ink, hatch * 0.7), scene.u_color.a);
    }
    let facing = max(dot(n, normalize(scene.u_eye.xyz - in.world)), 0.0);
    let light = (dot(n, KEY) * 0.5 + 0.5) * mix(0.5, 1.0, in.ao);
    let outline = (1.0 - smoothstep(0.14, 0.24, facing)) * curve;
    let crease = smoothstep(0.35, 0.8, bend);
    let shaded = (1.0 - smoothstep(0.3, 0.46, light)) * shade_lines * 0.65;
    let mark = max(max(outline, crease), shaded);
    return vec4<f32>(mix(mix(paper, scene.u_color.rgb, 0.4 * scene.u_flags.z), ink, mark), scene.u_color.a);
}
";

const CLAY: &str = r"
@fragment
fn fs_main(in: Varying, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let hatch = section_hatch(in.world);
    if (is_cut_away(in.world)) { discard; }
    let base = scene.u_color.rgb;
    if (!front) {
        let face = mix(base, vec3<f32>(1.0, 0.9, 0.8), 0.16) * 0.92;
        return vec4<f32>(mix(face, base * 0.5, hatch * 0.25), scene.u_color.a);
    }
    let n = normalize(in.normal);
    let facing = max(dot(n, normalize(scene.u_eye.xyz - in.world)), 0.0);
    // Light wraps past the edge of the shadow, as it does in something soft.
    let wrap = clamp((dot(n, KEY) + 0.45) / 1.45, 0.0, 1.0);
    let fill = max(dot(n, FILL), 0.0) * 0.16;
    let ground = max(-n.y, 0.0) * 0.12;
    let ao = in.ao * in.ao;
    let warm = vec3<f32>(1.0, 0.72, 0.56);
    let bleed = warm * base * smoothstep(0.0, 0.35, wrap) * (1.0 - smoothstep(0.35, 0.75, wrap)) * 0.2;
    let lit = base * (0.3 + 0.74 * wrap * wrap + fill) * mix(0.42, 1.0, ao) + bleed * ao + base * warm * ground;
    let sheen = pow(1.0 - facing, 4.0) * 0.1;
    return vec4<f32>(focus_tint(lit + sheen, sheen * 6.0), scene.u_color.a);
}
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_look_compiles_for_webgl_and_metal_with_the_layout_the_viewport_writes() {
        let offsets = [
            ("u_view_proj", Uniform::VIEW_PROJ),
            ("u_model", Uniform::MODEL),
            ("u_clip_plane", Uniform::CLIP_PLANE),
            ("u_eye", Uniform::EYE),
            ("u_color", Uniform::COLOR),
            ("u_ink", Uniform::INK),
            ("u_paper", Uniform::PAPER),
            ("u_flags", Uniform::FLAGS),
        ];
        for look in Look::ALL {
            let shader = look.compiled().unwrap_or_else(|e| panic!("{}: {e}", look.id()));
            for glsl in [&shader.vertex_glsl, &shader.fragment_glsl] {
                assert!(glsl.starts_with("#version 300 es"), "{}", look.id());
            }
            for at in 0..3 {
                assert!(shader.vertex_glsl.contains(&format!("layout(location = {at}) in ")), "{}", look.id());
            }
            assert!(shader.fragment_glsl.contains("discard") && shader.fragment_glsl.contains("gl_FrontFacing"));
            let msl = shader.msl.as_deref().unwrap_or_else(|| panic!("{}: no Metal", look.id()));
            assert!(msl.contains("vertex ") && msl.contains("fragment ") && msl.contains("discard_fragment()"));
            for stage in ["vertex", "fragment"] {
                let block = shader.uniform_blocks.iter().find(|b| b.stage == stage).expect(stage);
                assert_eq!(block.byte_size as usize, Uniform::FLOATS * 4);
                let got: Vec<_> = block.fields.iter().map(|f| (f.name.as_str(), f.offset as usize / 4)).collect();
                assert_eq!(got, offsets, "{}", look.id());
            }
            assert_eq!(Look::parse(look.id()), Some(look));
        }
        assert_eq!((Look::parse("Ink"), Look::parse("technical")), (Some(Look::WhitePaperInk), Some(Look::TechnicalCutaway)));
        assert_eq!(Look::parse("neon"), None);
    }
}
