//! What reaches the learner: the scene's numbers, and a surface with nothing missing.

use render::csg::{measure_mesh, Mesh};
use render::glam::{DAffine3, DVec3};
use render::sculpt::*;
use render::sdf::{Blend, Primitive};
use std::collections::HashMap;
use std::f64::consts::PI;

fn shape(shape: Primitive, at: DVec3) -> Solid {
    Solid::Shape { shape, place: DAffine3::from_translation(at), clay: false }
}

fn spec(solid: Solid, cut: Option<(DVec3, f64)>) -> SculptSpec {
    SculptSpec {
        pieces: vec![Piece { id: "it".into(), label: "It".into(), color: None, solid }],
        cut: cut.map(|(normal, offset)| Cut { normal, offset, label: None }),
        finish: None,
        units: "cm".into(),
    }
}

/// The parts as one mesh, joined where they share a place. Fails if anything is open.
fn joined(parts: &[&ScenePart]) -> Mesh {
    let mut mesh = Mesh::default();
    let mut ids: HashMap<[u64; 3], u32> = HashMap::new();
    for part in parts {
        assert_eq!(part.positions.len(), part.normals.len());
        assert_eq!(part.positions.len(), 3 * part.ao.len());
        assert!(part.ao.iter().all(|a| (0.15..=1.0).contains(a)));
        assert!(part.normals.as_chunks::<3>().0.iter().all(|n| (DVec3::from_array(*n).length() - 1.0).abs() < 0.02));
        let at: Vec<u32> = part
            .positions
            .as_chunks::<3>()
            .0
            .iter()
            .map(|p| {
                *ids.entry(p.map(f64::to_bits)).or_insert_with(|| {
                    mesh.positions.push(DVec3::from_array(*p));
                    mesh.positions.len() as u32 - 1
                })
            })
            .collect();
        for t in part.indices.as_chunks::<3>().0 {
            mesh.push_face(t.map(|i| at[i as usize]));
        }
    }
    let mut balance: HashMap<[u32; 2], i32> = HashMap::new();
    for t in &mesh.triangles {
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            *balance.entry([a.min(b), a.max(b)]).or_default() += if a < b { 1 } else { -1 };
        }
    }
    assert!(balance.values().all(|n| *n == 0), "the surface is open");
    mesh
}

#[test]
fn a_cut_scene_is_what_is_left_a_solid_face_and_the_piece_that_came_off() {
    let block = shape(Primitive::RoundedBox { size: DVec3::new(2.0, 2.0, 1.0), round: 0.0 }, DVec3::ZERO);
    let bore = shape(Primitive::Cylinder { radius: 0.5, height: 3.0 }, DVec3::ZERO);
    let part = Solid::Combined { how: Blend::Subtract, melt: 0.0, parts: vec![block, bore] };
    let made = compile(&spec(part, Some((DVec3::X, 0.0)))).unwrap();
    let scene = &made.scene;
    assert_eq!((scene.shader, made.cut_missed), ("technical-cutaway", None));
    let ids: Vec<(&str, bool)> = scene.parts.iter().map(|p| (p.id.as_str(), p.cutaway_group)).collect();
    assert_eq!(ids, [("it", false), ("it-cut", false), ("it-off", true)]);

    let kept = measure_mesh(&joined(&[&scene.parts[0], &scene.parts[1]]));
    let off = measure_mesh(&joined(&[&scene.parts[2]]));
    assert!((kept.volume - off.volume).abs() < 1e-3, "{kept:?} {off:?}");
    // The learner reads the round bore they were told about, not a polygon.
    let (m, bore) = (&scene.metrics, PI * 0.25);
    assert!((m.volume - (4.0 - bore) / 2.0).abs() < 1e-4, "{}", m.volume);
    assert!((m.surface_area - (9.0 - bore + PI / 2.0)).abs() < 1e-3, "{}", m.surface_area);
    assert!((m.cap_area.unwrap() - 1.0).abs() < 1e-9);

    // The view cuts just below the face, so none of the lifted piece is left lying on it.
    let plane = scene.slice_plane.as_ref().unwrap();
    assert!(plane.offset < 0.0 && plane.offset > -0.01 && plane.normal == [1.0, 0.0, 0.0]);
    assert!(scene.parts[2].explode_dir[0] > 0.9);
}

#[test]
fn readings_are_those_of_the_smooth_solid() {
    let ball = |r: f64| shape(Primitive::Sphere { radius: r }, DVec3::new(0.3, 0.0, 0.0));
    let close = |got: f64, want: f64| assert!((got / want - 1.0).abs() < 1e-4, "{got} for {want}");
    let whole = compile(&spec(ball(1.5), None)).unwrap().scene.metrics;
    close(whole.volume, 4.5 * PI);
    close(whole.surface_area, 9.0 * PI);
    assert_eq!(whole.cap_area, None);
    let half = compile(&spec(ball(1.5), Some((DVec3::Z, 0.0)))).unwrap().scene.metrics;
    close(half.volume, 2.25 * PI);
    close(half.surface_area, 4.5 * PI + 2.25 * PI);
    close(half.cap_area.unwrap(), 2.25 * PI);
    // A crowd is drawn plainer to stay light, and reads the same.
    let mut crowd = spec(ball(0.5), None);
    crowd.pieces = (0..24)
        .map(|i| Piece { id: format!("b{i}"), solid: shape(Primitive::Sphere { radius: 0.5 }, DVec3::X * f64::from(i)), ..crowd.pieces[0].clone() })
        .collect();
    close(compile(&crowd).unwrap().scene.metrics.volume, 4.0 * PI);
    let cube = shape(Primitive::RoundedBox { size: DVec3::ONE, round: 0.0 }, DVec3::splat(0.5));
    let cube = compile(&spec(cube, Some((DVec3::Z, 0.3)))).unwrap().scene.metrics;
    assert!((cube.volume - 0.3).abs() < 1e-9 && (cube.cap_area.unwrap() - 1.0).abs() < 1e-9);
}

#[test]
fn clay_is_closed_shaded_and_light_enough_to_send() {
    let ball = |x: f64| shape(Primitive::Sphere { radius: 1.0 }, DVec3::new(x, 0.0, 0.0));
    let pair = Solid::Combined { how: Blend::Union, melt: 0.3, parts: vec![ball(-0.8), ball(0.8)] };
    for cut in [None, Some((DVec3::Z, 0.0))] {
        let scene = compile(&spec(pair.clone(), cut)).unwrap().scene;
        assert_eq!(scene.shader, "tactile-clay");
        joined(&scene.parts.iter().filter(|p| !p.cutaway_group).collect::<Vec<_>>());
        let ao = || scene.parts[0].ao.iter().copied();
        assert!(ao().fold(1.0, f64::min) < 0.75 && ao().fold(0.0, f64::max) == 1.0);
    }
    // Read as the smooth solid too: a pill is a cylinder and a ball.
    let pill = Solid::Shape { shape: Primitive::Capsule { radius: 0.3, height: 2.0 }, place: DAffine3::IDENTITY, clay: true };
    let volume = compile(&spec(pill, None)).unwrap().scene.metrics.volume;
    assert!((volume / (PI * 0.09 * 1.4 + PI * 0.036) - 1.0).abs() < 2e-3, "{volume}");
    // Eight blobs at once still fit.
    let many = SculptSpec {
        pieces: (0..8)
            .map(|i| Piece {
                id: format!("p{i}"),
                label: format!("p{i}"),
                color: None,
                solid: Solid::Combined {
                    how: Blend::Union,
                    melt: 0.2,
                    parts: [0.0, 0.5].map(|d| shape(Primitive::Sphere { radius: 0.5 }, DVec3::new(f64::from(i) * 2.0, d, 0.0))).to_vec(),
                },
            })
            .collect(),
        ..Default::default()
    };
    let scene = compile(&many).unwrap().scene;
    assert!(scene.parts.iter().map(|p| p.ao.len()).sum::<usize>() <= MAX_VERTICES);
}

#[test]
fn what_cannot_be_shown_says_how_to_fix_it() {
    let ball = |x: f64| shape(Primitive::Sphere { radius: 1.0 }, DVec3::new(x, 0.0, 0.0));
    let apart = Solid::Combined { how: Blend::Intersect, melt: 0.0, parts: vec![ball(0.0), ball(5.0)] };
    for bad in [SculptSpec::default(), spec(apart, None), spec(ball(0.0), Some((DVec3::ZERO, 0.0)))] {
        assert!(compile(&bad).unwrap_err().to_string().contains("fix:"));
    }
    let missed = compile(&spec(ball(0.0), Some((DVec3::X, 7.0)))).unwrap();
    assert_eq!(missed.cut_missed, Some((-1.0, 1.0)));
    assert!(missed.scene.slice_plane.is_none());
}
