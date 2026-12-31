use render::chem::{render_reaction, render_smiles};
use render::diagram::{
    layout_dag, render_mermaid, DagEdgeInput, DagNodeInput, PinnedConstraintLayout,
};
use render::eyes::{
    audit_boxes, audit_boxes_in_viewport, detect_blank_frame, meets_wcag_aa, rasterize_svg_png,
    rasterize_svg_rgba, safe_usvg_options, safe_usvg_resolvers, wcag_contrast_ratio, AuditBox,
    LayoutIssue,
};
use render::ink::{
    freehand_stroke, measure_text_box, sketch_arrow, sketch_line, sketch_rect, FreehandOptions,
    SketchOptions, StrokePoint, TextDirection,
};
use render::math::{render_latex, render_latex_with_options, MathRenderOptions};
use render::music::render_abc;
use render::shader::{compile_wgsl, ShaderError};

// ---------------------------------------------------------------------------
// 1. Math & Chemical Equations (RaTeX + mhchem)
// ---------------------------------------------------------------------------

#[test]
fn math_renders_outlined_paths_with_zero_text_and_mhchem() {
    let quad = render_latex(r"\frac{-b \pm \sqrt{b^2 - 4ac}}{2a}").expect("quadratic failed");
    assert!(quad.svg.contains("<svg"), "expected root <svg>");
    assert!(quad.svg.contains("<path"), "expected outlined <path> glyphs");
    assert_eq!(quad.svg.matches("<text").count(), 0, "must have zero <text> tags");
    assert!(quad.width > 0.0 && quad.height > 0.0);

    let ce = render_latex(r"\ce{2H2 + O2 -> 2H2O}").expect("mhchem \\ce failed");
    assert!(ce.svg.contains("<path"), "expected outlined <path> in \\ce");
    assert_eq!(ce.svg.matches("<text").count(), 0, "must have zero <text> in \\ce");

    let pu = render_latex(r"\pu{9.81 m/s^2}").expect("mhchem \\pu failed");
    assert!(pu.svg.contains("<path"), "expected outlined <path> in \\pu");
    assert_eq!(pu.svg.matches("<text").count(), 0, "must have zero <text> in \\pu");
}

#[test]
fn tall_formulas_keep_their_ink_below_the_top_edge() {
    let unpadded = MathRenderOptions {
        padding: 0.0,
        ..Default::default()
    };
    for tex in [
        r"\frac{\frac{1}{x^2}}{\frac{y^3}{\sqrt{2}}}",
        r"\left(\frac{\frac{a}{b}}{\frac{c}{d}}\right)^{10}",
        r"x^{2^{2^{2}}}",
    ] {
        let math = render_latex_with_options(tex, &unpadded).unwrap();
        let resolvers = safe_usvg_resolvers();
        let tree = resvg::usvg::Tree::from_str(&math.svg, &safe_usvg_options(), &resolvers).unwrap();
        let ink = tree.root().abs_stroke_bounding_box();
        assert!(ink.is_some_and(|b| b.top() >= 0.0), "{tex}: {ink:?}");
        // The declared height grew with the viewBox, so nothing is scaled down to fit.
        let drawn = f64::from(tree.size().width() / tree.size().height());
        assert!((drawn - math.width / math.height).abs() < 1e-3, "{tex}");
    }
}

// ---------------------------------------------------------------------------
// 2. 2D Molecules & Reactions (chematic + chematic-depict)
// ---------------------------------------------------------------------------

#[test]
fn chem_renders_aspirin_smiles_and_reaction() {
    let aspirin = render_smiles("CC(=O)Oc1ccccc1C(=O)O").expect("aspirin render failed");
    assert!(aspirin.svg.contains("<svg"));
    assert!(aspirin.width > 0.0 && aspirin.height > 0.0);
    assert_eq!(aspirin.formula, "C9H8O4");
    assert!(
        (aspirin.molecular_weight - 180.159).abs() < 0.05,
        "unexpected aspirin MW: {}",
        aspirin.molecular_weight
    );
    assert!(aspirin.depiction_is_2d_only);
    assert!(aspirin.depiction_note.contains("2D"));
    // CPK oxygen coloring should appear in SVG output.
    assert!(
        aspirin.svg.contains('#') && aspirin.svg.contains('O'),
        "expected CPK-colored oxygen labels in aspirin SVG"
    );

    // Esterification reaction SMILES: acetic acid + ethanol -> ethyl acetate + water
    let rxn = render_reaction("CC(=O)O.CCO>>CC(=O)OCC.O").expect("reaction render failed");
    assert!(rxn.svg.contains("<svg"));
    assert_eq!(rxn.reactant_count, 2);
    assert_eq!(rxn.product_count, 2);
    assert!(rxn.depiction_is_2d_only);
}

// ---------------------------------------------------------------------------
// 3. Music Notation (acorde SMuFL Bravura + Vector Fallback)
// ---------------------------------------------------------------------------

#[test]
fn music_renders_abc_smufl_and_vector_preserving_note_targets() {
    let abc = "X:1\nT:C Major Scale\nM:4/4\nL:1/4\nK:C\nC D E F | G A B c |\n";

    let smufl = render_abc(abc, true).expect("SMuFL render failed");
    assert!(smufl.svg.contains("<svg"));
    assert!(
        smufl.svg.contains("&#xE050;"),
        "expected SMuFL treble clef code point &#xE050;"
    );
    assert!(
        smufl.svg.contains("data-note-addr="),
        "expected preserved data-note-addr hit targets in SMuFL mode"
    );

    let vec_fallback = render_abc(abc, false).expect("vector fallback render failed");
    assert!(vec_fallback.svg.contains("<svg"));
    assert!(vec_fallback.svg.contains("<path"));
    assert!(
        vec_fallback.svg.contains("data-note-addr="),
        "expected preserved data-note-addr hit targets in vector fallback mode"
    );
    assert!(
        !vec_fallback.svg.contains("&#xE050;"),
        "vector fallback must not depend on SMuFL font code points"
    );
}

// ---------------------------------------------------------------------------
// 4. Diagrams, Layered DAG & Pinned Constraint Layout
// ---------------------------------------------------------------------------

#[test]
fn diagram_mermaid_sugiyama_dag_and_kasuari_pinned_layout() {
    // 4A. Mermaid Flowchart via merman
    let mermaid = render_mermaid(
        "flowchart LR\n  A[Oscillator] --> B{Filter}\n  B -->|LPF| C[Speaker]\n  B -->|Bypass| D[Scope]\n",
    )
    .expect("merman render failed");
    assert!(mermaid.svg.contains("<svg"));
    assert!(mermaid.width > 0.0 && mermaid.height > 0.0);

    // 4B. Sugiyama layered DAG via petgraph + rust-sugiyama
    let nodes = vec![
        DagNodeInput { id: "root".into(), width: 120.0, height: 48.0 },
        DagNodeInput { id: "left".into(), width: 120.0, height: 48.0 },
        DagNodeInput { id: "right".into(), width: 120.0, height: 48.0 },
        DagNodeInput { id: "merge".into(), width: 120.0, height: 48.0 },
        DagNodeInput { id: "sink".into(), width: 120.0, height: 48.0 },
    ];
    let edges = vec![
        DagEdgeInput { from: "root".into(), to: "left".into() },
        DagEdgeInput { from: "root".into(), to: "right".into() },
        DagEdgeInput { from: "left".into(), to: "merge".into() },
        DagEdgeInput { from: "right".into(), to: "merge".into() },
        DagEdgeInput { from: "merge".into(), to: "sink".into() },
    ];
    let dag = layout_dag(&nodes, &edges).expect("DAG layout failed");
    assert_eq!(dag.nodes.len(), 5);
    assert_eq!(dag.edges.len(), 5);
    let pos = |id: &str| dag.nodes.iter().find(|n| n.id == id).unwrap();
    assert!(pos("root").y < pos("left").y);
    assert!(pos("left").y < pos("merge").y);
    assert!(pos("merge").y < pos("sink").y);
    assert_eq!(pos("left").layer, pos("right").layer);
    assert!((pos("left").x - pos("right").x).abs() > 10.0);

    // 4C. Kasuari PinnedConstraintLayout: midpoint pin + zero jump mid-stream + beat tween
    let mut layout = PinnedConstraintLayout::new();
    layout.add_node("left", 100.0, 50.0).unwrap();
    layout.add_node("mid", 100.0, 50.0).unwrap();
    layout.add_node("right", 100.0, 50.0).unwrap();
    layout.pin_node("left", 0.0, 100.0).unwrap();
    layout.pin_node("right", 800.0, 100.0).unwrap();
    layout.constrain_midpoint_x("mid", "left", "right").unwrap();
    layout.constrain_align_y("mid", "left").unwrap();

    let solved_1 = layout.solve().unwrap();
    assert!((solved_1["mid"].x - 400.0).abs() < 1e-6);
    assert!((solved_1["left"].x - 0.0).abs() < 1e-6);
    assert!((solved_1["right"].x - 800.0).abs() < 1e-6);

    // Stream beat 2: commit baseline, add a new unpinned node constrained below `mid`,
    // and move `mid` target via suggestion while pinned anchors stay strictly locked.
    layout.commit_beat();
    layout.add_node("stream_card", 160.0, 60.0).unwrap();
    layout.constrain_vertical_gap("mid", "stream_card", 40.0).unwrap();
    layout.suggest_position("stream_card", 420.0, 220.0).unwrap();
    // Even if we move `right` by re-pinning, `left` (pinned) must never jump!
    layout.pin_node("right", 1000.0, 100.0).unwrap();

    let solved_2 = layout.solve().unwrap();
    assert!((solved_2["left"].x - 0.0).abs() < 1e-6, "pinned left must not jump");
    assert!((solved_2["left"].y - 100.0).abs() < 1e-6);
    assert!((solved_2["mid"].x - 500.0).abs() < 1e-6, "mid updates cleanly to new midpoint");
    assert!(solved_2["stream_card"].y >= solved_2["mid"].y + 50.0 + 40.0 - 1e-6);

    // Tween smoothly across beat 0.0 -> 0.5 -> 1.0
    let b0 = layout.tween_at(0.0);
    let b_half = layout.tween_at(0.5);
    let b1 = layout.tween_at(1.0);
    assert!((b0["mid"].x - 400.0).abs() < 1e-6);
    assert!((b_half["mid"].x - 450.0).abs() < 1e-6);
    assert!((b1["mid"].x - 500.0).abs() < 1e-6);
    assert!((b_half["left"].x - 0.0).abs() < 1e-6, "pinned node stays invariant at every beat");
}

// ---------------------------------------------------------------------------
// 5. Ink, Sketch & Shaped Typography (roughr, perfect_freehand, parley+harfrust)
// ---------------------------------------------------------------------------

#[test]
fn ink_roughr_freehand_and_parley_multilingual_bounds() {
    let opts = SketchOptions {
        seed: 42,
        roughness: 1.4,
        bowing: 1.0,
    };
    let r1 = sketch_rect(10.0, 20.0, 140.0, 80.0, &opts).unwrap();
    let r2 = sketch_rect(10.0, 20.0, 140.0, 80.0, &opts).unwrap();
    assert_eq!(r1.d, r2.d, "same seed must yield deterministic SVG path");
    assert!(r1.d.starts_with('M') && r1.op_count >= 4);

    let line = sketch_line(0.0, 0.0, 120.0, 40.0, &opts).unwrap();
    assert!(line.d.starts_with('M') && line.op_count >= 2);

    let arrow = sketch_arrow(0.0, 0.0, 150.0, 0.0, 16.0, &opts).unwrap();
    assert!(arrow.op_count > line.op_count);
    assert!(arrow.bounds[2] >= 140.0);

    let stroke = freehand_stroke(
        &[
            StrokePoint { x: 0.0, y: 0.0, pressure: Some(0.4) },
            StrokePoint { x: 25.0, y: 12.0, pressure: Some(0.8) },
            StrokePoint { x: 60.0, y: 8.0, pressure: Some(0.95) },
            StrokePoint { x: 95.0, y: 28.0, pressure: Some(0.3) },
        ],
        &FreehandOptions::default(),
    )
    .unwrap();
    assert!(stroke.d.starts_with('M') && stroke.d.ends_with('Z'));
    assert!(stroke.outline.len() >= 10);

    // Shaped typography via parley + harfrust across Latin, CJK, Arabic RTL, and emoji
    let latin = measure_text_box("Didactum Living Sheet — f(x) = sin(kx - ωt)", 180.0, 16.0).unwrap();
    assert!(latin.width > 0.0 && latin.height > 0.0 && latin.line_count >= 2);
    assert_eq!(latin.direction, TextDirection::Ltr);

    let cjk = measure_text_box("量子力学と波動関数の干渉パターンを観察する", 160.0, 16.0).unwrap();
    assert!(cjk.width > 0.0 && cjk.height > 0.0 && cjk.line_count >= 2);

    let arabic = measure_text_box("مرحبا بكم في ديداكتوم لتعلم الفيزياء", 240.0, 16.0).unwrap();
    assert!(arabic.width > 0.0 && arabic.height > 0.0 && arabic.line_count >= 1);
    assert!(arabic.has_rtl, "expected Arabic text to be shaped as RTL");
    assert_eq!(arabic.direction, TextDirection::Rtl);

    let emoji = measure_text_box("Waves 🎵 Chemistry ⚗️ Optics 🔬 Geometry 📐", 220.0, 18.0).unwrap();
    assert!(emoji.width > 0.0 && emoji.height > 0.0 && emoji.line_count >= 1);
}

// ---------------------------------------------------------------------------
// 6. WGSL Shader Validation & Cross-Compile (naga 31.0.1)
// ---------------------------------------------------------------------------

#[test]
fn shader_compiles_wgsl_to_glsl_es300_with_std140_reflection_and_exact_errors() {
    let wgsl = r#"
struct WaveUniforms {
    resolution: vec2<f32>,
    time: f32,
    k_wave: f32,
    source1: vec2<f32>,
    source2: vec2<f32>,
};

@group(0) @binding(0)
var<uniform> u: WaveUniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    let p = positions[idx];
    var out: VsOut;
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = p * 0.5 + vec2<f32>(0.5, 0.5);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let px = in.uv * u.resolution;
    let d1 = distance(px, u.source1 * u.resolution);
    let d2 = distance(px, u.source2 * u.resolution);
    let amp = 0.5 * (sin(u.k_wave * d1 - u.time * 4.0) + sin(u.k_wave * d2 - u.time * 4.0));
    let intensity = clamp(amp * 0.5 + 0.5, 0.0, 1.0);
    return vec4<f32>(intensity, intensity * 0.65, 1.0 - intensity * 0.8, 1.0);
}
"#;

    let compiled = compile_wgsl(wgsl).expect("valid WGSL failed to compile");
    assert_eq!(compiled.wgsl, wgsl);
    assert_eq!(compiled.vertex_entry, "vs_main");
    assert_eq!(compiled.fragment_entry, "fs_main");
    assert!(compiled.vertex_glsl.starts_with("#version 300 es"));
    assert!(compiled.fragment_glsl.starts_with("#version 300 es"));
    assert!(
        compiled.vertex_glsl.contains("gl_Position.yz"),
        "expected ADJUST_COORDINATE_SPACE transform in vertex GLSL"
    );
    assert!(
        compiled.msl.as_deref().is_some_and(|s| s.contains("metal")),
        "expected emitted MSL source"
    );

    // Verify std140 uniform reflection and digit-ending field mangling (source1 -> source1_)
    let fs_block = compiled
        .uniform_blocks
        .iter()
        .find(|b| b.stage == "fragment" && b.group == 0 && b.binding == 0)
        .expect("expected fragment UBO at group 0 binding 0");
    assert!(fs_block.glsl_block_name.contains("WaveUniforms"));
    assert_eq!(fs_block.byte_size, 32);

    let by_name = |name: &str| fs_block.fields.iter().find(|f| f.name == name).unwrap();
    assert_eq!(by_name("resolution").offset, 0);
    assert_eq!(by_name("time").offset, 8);
    assert_eq!(by_name("k_wave").offset, 12);
    assert_eq!(by_name("source1").offset, 16);
    assert_eq!(by_name("source1").glsl_name, "source1_");
    assert_eq!(by_name("source2").offset, 24);
    assert_eq!(by_name("source2").glsl_name, "source2_");

    // Verify invalid WGSL returns exact 1-indexed line & column error (never black canvas!)
    let broken_wgsl = "@fragment\nfn fs_main() -> @location(0) vec4<f32> {\n    let bad = vec2<f32>(1.0) + 42u;\n    return vec4<f32>(bad, 0.0, 1.0);\n}\n";
    let err = compile_wgsl(broken_wgsl).expect_err("broken WGSL must fail");
    match err {
        ShaderError::Parse { line, column, .. } | ShaderError::Validation { line, column, .. } => {
            assert_eq!(line, Some(3), "expected error on line 3");
            assert!(column.is_some_and(|c| c >= 1), "expected 1-indexed column");
        }
        other => panic!("expected Parse/Validation error with line/column, got: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 7. Deterministic Rasterizer & Numeric Eyes (resvg 0.51 + tiny-skia 0.12)
// ---------------------------------------------------------------------------

#[test]
fn eyes_rasterizes_png_checks_wcag_audits_boxes_and_detects_blank_frames() {
    // 7A. Rasterize real rendered RaTeX math SVG -> valid PNG magic header + non-blank RGBA
    let math = render_latex(r"\int_0^\infty e^{-x^2}\,dx = \frac{\sqrt{\pi}}{2}").unwrap();
    let png = rasterize_svg_png(&math.svg, 256, 128).expect("PNG raster failed");
    assert!(png.len() > 64);
    assert_eq!(
        &png[..8],
        &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
        "expected PNG magic header"
    );

    let rgba = rasterize_svg_rgba(&math.svg, 256, 128).expect("RGBA raster failed");
    assert!(!detect_blank_frame(&rgba, 256, 128), "rendered math must not be blank");

    // 7B. Blank-frame watchdog catches transparent & solid black frames
    let transparent = vec![0u8; 64 * 64 * 4];
    assert!(detect_blank_frame(&transparent, 64, 64));

    let mut solid_black = vec![0u8; 64 * 64 * 4];
    for px in solid_black.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    assert!(detect_blank_frame(&solid_black, 64, 64));

    // Also verify chemistry, music vector fallback, and Mermaid SVGs rasterize cleanly
    let aspirin = render_smiles("CC(=O)Oc1ccccc1C(=O)O").unwrap();
    let chem_rgba = rasterize_svg_rgba(&aspirin.svg, 200, 160).unwrap();
    assert!(!detect_blank_frame(&chem_rgba, 200, 160));

    let music_vec = render_abc("X:1\nM:4/4\nL:1/4\nK:C\nC D E F |\n", false).unwrap();
    let music_rgba = rasterize_svg_rgba(&music_vec.svg, 256, 128).unwrap();
    assert!(!detect_blank_frame(&music_rgba, 256, 128));

    let mermaid = render_mermaid("flowchart TD\n  A[Start] --> B[End]\n").unwrap();
    let mermaid_rgba = rasterize_svg_rgba(&mermaid.svg, 200, 200).unwrap();
    assert!(!detect_blank_frame(&mermaid_rgba, 200, 200));

    // 7C. WCAG 2.1 contrast ratio
    let bw = wcag_contrast_ratio("#000000", "#FFFFFF").unwrap();
    assert!((bw - 21.0).abs() < 1e-6);
    assert!(meets_wcag_aa("#1A1A1A", "#FFFFFF").unwrap());
    assert!(!meets_wcag_aa("#999999", "#FFFFFF").unwrap());

    // 7D. Overlap, out-of-bounds clipping, and clutter audit
    let boxes = vec![
        AuditBox::new("card_a", 10.0, 10.0, 100.0, 100.0),
        AuditBox::new("card_b", 60.0, 10.0, 100.0, 100.0), // 50% overlap with card_a
        AuditBox::new("clipped", 750.0, 20.0, 100.0, 50.0), // overflows 800px viewport by 50px
    ];
    let issues = audit_boxes_in_viewport(&boxes, 800.0, 600.0);
    assert!(issues.iter().any(|i| matches!(
        i,
        LayoutIssue::Overlap { a, b, overlap_pct }
        if a == "card_a" && b == "card_b" && (*overlap_pct - 50.0).abs() < 1e-6
    )));
    assert!(issues.iter().any(|i| matches!(
        i,
        LayoutIssue::OutOfBounds { id, overflow_px }
        if id == "clipped" && (*overflow_px - 50.0).abs() < 1e-6
    )));

    // Verify `audit_boxes` (no viewport arg) catches negative clipping + high item-count clutter
    let many: Vec<AuditBox> = (0..18)
        .map(|i| AuditBox::new(format!("n{i}"), (i as f64) * 30.0 - 5.0, 0.0, 20.0, 20.0))
        .collect();
    let many_issues = audit_boxes(&many);
    assert!(many_issues
        .iter()
        .any(|i| matches!(i, LayoutIssue::OutOfBounds { id, .. } if id == "n0")));
    assert!(many_issues
        .iter()
        .any(|i| matches!(i, LayoutIssue::Clutter { item_count: 18, .. })));
}
