//! Solids are only worth showing if their numbers are right and their surfaces are closed.

use glam::{DAffine3, DMat3, DVec3};
use render::csg::*;
use std::f64::consts::PI;

fn close(got: f64, want: f64, relative: f64) {
    assert!((got - want).abs() <= relative * want.abs().max(1.0), "got {got}, want {want}");
}

fn closed(mesh: &Mesh) -> MeshMeasure {
    assert!(mesh.is_watertight_manifold(), "{:?}", mesh.topology());
    measure_mesh(mesh)
}

fn at(mesh: Mesh, x: f64, y: f64, z: f64) -> Mesh {
    mesh.placed(&DAffine3::from_translation(DVec3::new(x, y, z)))
}

#[test]
fn primitives_measure_as_their_formulas_and_improve_with_detail() {
    let cube = closed(&Mesh::cuboid(DVec3::ONE));
    close(cube.volume, 1.0, 1e-12);
    close(cube.surface_area, 6.0, 1e-12);

    type Case = (fn(usize) -> Mesh, f64, f64);
    let slant = (1.0f64 + 4.0).sqrt();
    let cases: [Case; 3] = [
        (|n| Mesh::sphere(1.5, n), 4.0 / 3.0 * PI * 1.5f64.powi(3), 4.0 * PI * 1.5 * 1.5),
        (|n| Mesh::cylinder(1.0, 2.0, n), 2.0 * PI, 6.0 * PI),
        (|n| Mesh::cone(1.0, 0.0, 2.0, n), 2.0 * PI / 3.0, PI + PI * slant),
    ];
    for (make, volume, area) in cases {
        let error = |n| {
            let m = closed(&make(n));
            ((m.volume / volume - 1.0).abs(), (m.surface_area / area - 1.0).abs())
        };
        let (coarse, fine) = (error(24), error(48));
        assert!(fine.0 < 0.015 && fine.1 < 0.015, "{fine:?}");
        assert!(fine.0 < coarse.0 / 3.0 && fine.1 < coarse.1 / 3.0, "{coarse:?} -> {fine:?}");
    }
}

#[test]
fn a_bored_box_has_the_volume_of_the_box_less_the_bore() {
    let block = Mesh::cuboid(DVec3::new(3.0, 2.0, 1.0));
    // The bore's polygon is what is really removed; the circle is its limit.
    let bore = |n: usize| 0.5 * n as f64 * 0.25 * (2.0 * PI / n as f64).sin();
    // Longer than the box, and exactly flush with it.
    for height in [2.0, 1.0] {
        for n in [16, 48, 96] {
            let part = difference(&block, &Mesh::cylinder(0.5, height, n)).unwrap();
            let m = closed(&part);
            close(m.volume, 6.0 - bore(n), 1e-7);
            close(m.volume, 6.0 - PI * 0.25, 0.021 * (16.0 / n as f64).powi(2));
            assert_eq!((part.topology().genus(), part.topology().components), (1, 1));
        }
    }
}

#[test]
fn flush_touching_and_tilted_solids_stay_closed() {
    let cube = Mesh::cuboid(DVec3::ONE);
    // (offset, union, difference, intersection)
    for (offset, u, d, i) in [
        (DVec3::X, 2.0, 1.0, 0.0),                       // face to face
        (DVec3::new(1.0, 0.5, 0.0), 2.0, 1.0, 0.0),      // part of a face
        (DVec3::new(1.0, 1.0, 0.0), 2.0, 1.0, 0.0),      // along an edge
        (DVec3::ONE, 2.0, 1.0, 0.0),                     // at a corner
        (DVec3::new(0.5, 0.0, 0.0), 1.5, 0.5, 0.5),      // four faces flush
        (DVec3::new(0.25, 0.25, 0.25), 2.0 - 0.421875, 1.0 - 0.421875, 0.421875),
        (DVec3::ZERO, 1.0, 0.0, 1.0),                    // the same solid
    ] {
        let other = at(cube.clone(), offset.x, offset.y, offset.z);
        for (op, want) in [(BoolOp::Union, u), (BoolOp::Difference, d), (BoolOp::Intersection, i)] {
            let got = boolean(&cube, &other, op).unwrap_or_else(|e| panic!("{offset} {op:?}: {e}"));
            assert!(got.is_empty() || got.is_watertight_manifold(), "{offset} {op:?}: {:?}", got.topology());
            close(measure_mesh(&got).volume, want, 1e-6);
        }
    }
    // The same contacts turned to angles no coordinate can hold exactly.
    let turn = DAffine3::from_mat3(DMat3::from_rotation_z(0.7) * DMat3::from_rotation_x(0.3));
    for offset in [DVec3::X, DVec3::new(1.0, 0.5, 0.0), DVec3::new(0.5, 0.0, 0.0)] {
        let (a, b) = (cube.clone().placed(&turn), at(cube.clone(), offset.x, offset.y, offset.z).placed(&turn));
        let both = closed(&union(&a, &b).unwrap()).volume;
        let shared = measure_mesh(&intersection(&a, &b).unwrap()).volume;
        close(both + shared, 2.0, 1e-5);
    }
}

#[test]
fn round_solids_that_graze_or_share_a_surface_stay_closed() {
    let ball = Mesh::sphere(1.0, 32);
    let can = Mesh::cylinder(1.0, 2.0, 32);
    let block = Mesh::cuboid(DVec3::splat(2.0));
    let half = Mesh::sphere(0.5, 24);
    for (name, a, b) in [
        ("ball in its can", &can, &ball),
        ("can in its box", &block, &can),
        ("ball in its box", &block, &ball),
        ("two balls", &ball, &at(ball.clone(), 0.9, 0.2, 0.1)),
        ("balls that kiss", &ball, &at(ball.clone(), 2.0, 0.0, 0.0)),
        ("ball on a corner", &block, &at(half, 1.0, 1.0, 1.0)),
        ("crossed cans", &can, &can.clone().placed(&DAffine3::from_rotation_x(PI / 2.0))),
        ("the same ball", &ball, &ball),
        ("a hair apart", &ball, &at(ball.clone(), 1e-7, 0.0, 0.0)),
    ] {
        let volume = |m: &Mesh| measure_mesh(m).volume;
        let run = |a, b, op| boolean(a, b, op).unwrap_or_else(|e| panic!("{name} {op:?}: {e}"));
        let (u, i) = (run(a, b, BoolOp::Union), run(a, b, BoolOp::Intersection));
        let (d, r) = (run(a, b, BoolOp::Difference), run(b, a, BoolOp::Difference));
        for m in [&u, &i, &d, &r] {
            assert!(m.is_empty() || m.is_watertight_manifold(), "{name}: {:?}", m.topology());
        }
        close(volume(&u), volume(a) + volume(b) - volume(&i), 1e-4);
        close(volume(&d), volume(a) - volume(&i), 1e-4);
        close(volume(&r), volume(b) - volume(&i), 1e-4);
    }
}

#[test]
fn a_chain_of_cuts_keeps_its_holes_and_its_volume() {
    // Three bores through a cube, then a sphere around it: the part every CSG primer shows.
    let mut part = intersection(&Mesh::cuboid(DVec3::splat(2.0)), &Mesh::sphere(1.35, 48)).unwrap();
    for turn in [DAffine3::IDENTITY, DAffine3::from_rotation_x(PI / 2.0), DAffine3::from_rotation_y(PI / 2.0)] {
        let before = closed(&part).volume;
        part = difference(&part, &Mesh::cylinder(0.55, 3.0, 48).placed(&turn)).unwrap();
        assert!(closed(&part).volume < before);
    }
    let t = part.topology();
    assert_eq!((t.components, t.genus()), (1, 5), "six openings meeting in the middle");
}

#[test]
fn a_cut_closes_with_an_exact_solid_face() {
    let cube = at(Mesh::cuboid(DVec3::ONE), 0.5, 0.5, 0.5);
    let knife = PreparedPlaneSlicer::new(&cube, DVec3::Z).unwrap();
    let cut = knife.slice(0.3).unwrap();
    close(closed(&cut.solid).volume, 0.3, 1e-12);
    close(cut.cap_area, 1.0, 1e-12);
    close(measure_mesh(&cut.cap_part()).surface_area, 1.0, 1e-12);
    assert!(cut.cap_part().corners().all(|[a, b, c]| (b - a).cross(c - a).z > 0.0), "it faces the learner");

    // Exactly on a face, and past either end.
    assert!(knife.slice(0.0).unwrap().solid.is_empty());
    for (offset, cap) in [(1.0, 1.0), (1.5, 0.0)] {
        let whole = knife.slice(offset).unwrap();
        close(closed(&whole.solid).volume, 1.0, 1e-12);
        close(whole.cap_area, cap, 1e-12);
    }

    // On the ledge of a step the section is the wide part below, with no loose skin above.
    let tower = union(&cube, &at(Mesh::cuboid(DVec3::new(0.5, 1.0, 1.0)), 0.25, 0.5, 1.5)).unwrap();
    let step = PreparedPlaneSlicer::new(&tower, DVec3::Z).unwrap().slice(1.0).unwrap();
    close(closed(&step.solid).volume, 1.0, 1e-9);
    close(step.cap_area, 1.0, 1e-9);

    // Through the middle of a ball, where a whole ring of vertices lies on the plane.
    let cut = PreparedPlaneSlicer::new(&Mesh::sphere(2.0, 96), DVec3::Z).unwrap().slice(0.0).unwrap();
    close(cut.cap_area, 4.0 * PI, 0.002);
    close(closed(&cut.solid).volume, 16.0 / 3.0 * PI, 0.005);
}

#[test]
fn scrubbing_a_cut_never_opens_the_solid() {
    let ring = difference(&Mesh::cylinder(1.0, 1.0, 40), &Mesh::cylinder(0.6, 2.0, 40)).unwrap();
    for normal in [DVec3::X, DVec3::Z, DVec3::new(1.0, 2.0, -0.5), DVec3::new(0.3, -1.0, 4.0)] {
        let knife = PreparedPlaneSlicer::new(&ring, normal).unwrap();
        let (low, high) = knife.range();
        let whole = measure_mesh(&ring).volume;
        let mut last = 0.0;
        for step in 1..=40 {
            let offset = low + (high - low) * f64::from(step) / 40.0;
            let cut = knife.slice(offset).unwrap_or_else(|e| panic!("{normal} at {offset}: {e}"));
            let volume = closed(&cut.solid).volume;
            assert!(volume >= last - 1e-9 && volume <= whole + 1e-9);
            last = volume;
            let quick = knife.measure(offset);
            close(quick.volume, volume, 1e-6);
            close(quick.cap_area, cut.cap_area, 1e-6);
        }
        close(last, whole, 1e-9);
    }
}

#[test]
fn an_open_or_broken_surface_is_refused() {
    let cube = Mesh::cuboid(DVec3::ONE);
    let mut open = cube.clone();
    open.triangles.pop();
    let mut inverted = cube.clone();
    inverted.triangles[0].swap(0, 1);
    let mut nan = cube.clone();
    nan.positions[0].x = f64::NAN;
    for bad in [open, inverted, nan] {
        assert!(!bad.is_watertight_manifold());
        assert!(union(&bad, &cube).is_err() && PreparedPlaneSlicer::new(&bad, DVec3::Z).is_err());
    }
    assert_eq!(PreparedPlaneSlicer::new(&cube, DVec3::ZERO).unwrap_err(), CsgError::NoDirection);
}
