//! Clay has to come off the grid as one closed skin, with its creases in shade.

use glam::{DAffine3, DVec3};
use render::csg::{measure_mesh, PreparedPlaneSlicer};
use render::sdf::ops::*;
use render::sdf::*;
use std::f64::consts::PI;

fn put(shape: Primitive, x: f64, y: f64, z: f64) -> Field {
    Field::shape(shape, &DAffine3::from_translation(DVec3::new(x, y, z)))
}

fn blend(how: Blend, k: f64, parts: Vec<Field>) -> Field {
    Field::Blend { how, k, parts }
}

fn shapes() -> Vec<(Primitive, f64)> {
    let slab = DVec3::new(2.0, 1.4, 1.0);
    vec![
        (Primitive::Sphere { radius: 1.0 }, 4.0 / 3.0 * PI),
        (Primitive::RoundedBox { size: slab, round: 0.0 }, 2.8),
        (Primitive::Capsule { radius: 0.5, height: 2.0 }, PI * 0.25 + 4.0 / 3.0 * PI * 0.125),
        (Primitive::Cylinder { radius: 0.8, height: 1.5 }, PI * 0.64 * 1.5),
        (Primitive::Torus { major: 1.0, minor: 0.4 }, 2.0 * PI * PI * 0.16),
        (Primitive::Ellipsoid { radii: DVec3::new(1.2, 0.8, 0.6) }, 4.0 / 3.0 * PI * 0.576),
        (Primitive::Cone { bottom: 1.0, top: 0.3, height: 1.5 }, PI * 0.5 * (1.0 + 0.3 + 0.09)),
        (Primitive::Prism { sides: 6, radius: 1.0, height: 1.0 }, 1.5 * 3f64.sqrt()),
    ]
}

#[test]
fn every_shape_measures_as_its_formula() {
    for (shape, volume) in shapes() {
        let turned = DAffine3::from_rotation_y(0.4) * DAffine3::from_rotation_x(0.9);
        for place in [DAffine3::IDENTITY, turned] {
            let clay = extract(&Field::shape(shape, &place), DEFAULT_RESOLUTION).unwrap();
            assert!(clay.mesh.is_watertight_manifold(), "{shape:?}");
            let got = measure_mesh(&clay.mesh).volume;
            assert!((got / volume - 1.0).abs() < 0.03, "{shape:?}: {got} for {volume}");
        }
    }
}

#[test]
fn smooth_blends_meet_the_hard_ones_and_never_cut_deeper() {
    for i in -20..=20 {
        for j in -20..=20 {
            let (a, b) = (f64::from(i) / 10.0, f64::from(j) / 10.0);
            assert_eq!(smooth_union(a, b, 0.0), union(a, b));
            assert_eq!(smooth_subtract(a, b, 0.0), subtract(a, b));
            assert_eq!(smooth_intersect(a, b, 0.0), intersect(a, b));
            let k = 0.5;
            let melted = union(a, b) - smooth_union(a, b, k);
            assert!((0.0..=k / 4.0 + 1e-12).contains(&melted));
            assert!(smooth_subtract(a, b, k) >= subtract(a, b) && smooth_intersect(a, b, k) >= intersect(a, b));
            if (a - b).abs() >= k {
                assert_eq!(melted, 0.0, "beyond k nothing changes");
            }
        }
    }
}

#[test]
fn two_balls_melt_into_one_skin_with_a_dark_crease() {
    let ball = |x| put(Primitive::Sphere { radius: 1.0 }, x, 0.0, 0.0);
    let pair = blend(Blend::Union, 0.25, vec![ball(-0.8), ball(0.8)]);
    let clay = extract(&pair, DEFAULT_RESOLUTION).unwrap();
    let t = clay.mesh.topology();
    assert!(clay.mesh.is_watertight_manifold());
    assert_eq!((t.components, t.genus()), (1, 0));
    assert!(clay.normals.iter().all(|n| n.is_finite() && (n.length() - 1.0).abs() < 1e-9));
    // The seam fills by a quarter of the melt: 0.7 across where a hard join would leave 0.6.
    let seam = clay.mesh.positions.iter().filter(|p| p.x.abs() < 0.1).map(|p| p.y.hypot(p.z)).fold(f64::MAX, f64::min);
    assert!((seam - (1.0625f64.powi(2) - 0.64).sqrt()).abs() < 0.01, "{seam}");

    let shade = |field: &Field, clay: &ClayMesh| -> Vec<(f64, f64)> {
        clay.mesh
            .positions
            .iter()
            .zip(&clay.normals)
            .map(|(p, n)| (p.x.abs(), ambient_occlusion(field, *p, *n, 0.6)))
            .collect()
    };
    let ao = shade(&pair, &clay);
    assert!(ao.iter().all(|(_, a)| (AO_FLOOR..=1.0).contains(a)));
    let mean = |near: &dyn Fn(f64) -> bool| {
        let some: Vec<f64> = ao.iter().filter(|(x, _)| near(*x)).map(|(_, a)| *a).collect();
        some.iter().sum::<f64>() / some.len() as f64
    };
    let (crease, outside) = (mean(&|x| x < 0.1), mean(&|x| x > 1.2));
    assert!(crease < outside - 0.2, "crease {crease}, outside {outside}");
    assert!(outside > 0.98, "a rounded outside sees the whole sky: {outside}");
}

#[test]
fn carved_and_cut_clay_stays_closed() {
    let ball = put(Primitive::Sphere { radius: 1.0 }, 0.0, 0.0, 0.0);
    let bite = put(Primitive::Sphere { radius: 0.6 }, 0.9, 0.0, 0.3);
    for how in [Blend::Subtract, Blend::Intersect] {
        for k in [0.0, 0.2] {
            let clay = extract(&blend(how, k, vec![ball.clone(), bite.clone()]), 40).unwrap();
            let knife = PreparedPlaneSlicer::new(&clay.mesh, DVec3::new(0.2, 1.0, 0.1)).unwrap();
            let (low, high) = knife.range();
            for part in 1..8 {
                let cut = knife.slice(low + (high - low) * f64::from(part) / 8.0).unwrap();
                assert!(cut.solid.is_watertight_manifold() && cut.cap_area > 0.0);
            }
        }
    }
}

#[test]
fn any_field_at_all_comes_out_closed() {
    // Noise at the scale of the grid: every cell pattern, with sheets that nearly touch everywhere.
    for seed in 0..12 {
        let balls = (0..40).map(|i| {
            let r = |n: i32| (f64::from(i * 7 + n * 131 + seed * 977).sin() * 43_758.545).fract();
            put(Primitive::Sphere { radius: 0.12 + 0.1 * r(4).abs() }, r(1), r(2), r(3))
        });
        for (how, k) in [(Blend::Union, 0.0), (Blend::Union, 0.08)] {
            let clay = extract(&blend(how, k, balls.clone().collect()), 12).unwrap();
            assert!(clay.mesh.is_watertight_manifold(), "{seed} {k}: {:?}", clay.mesh.topology());
        }
    }
}

#[test]
fn a_request_for_too_much_detail_is_held_to_the_limit() {
    let ball = put(Primitive::Sphere { radius: 1.0 }, 0.0, 0.0, 0.0);
    let most = extract(&ball, usize::MAX).unwrap();
    assert!(most.mesh.triangles.len() < 25_000);
    assert_eq!(most.mesh, extract(&ball, MAX_RESOLUTION).unwrap().mesh);
    let nothing = blend(Blend::Intersect, 0.0, vec![ball, put(Primitive::Sphere { radius: 1.0 }, 5.0, 0.0, 0.0)]);
    assert_eq!(extract(&nothing, 32).unwrap_err(), SdfError::Empty);
}
