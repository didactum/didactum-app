//! The guarantees a described scene rests on: nothing overlaps, there is time to read it, and
//! 3D lands where it should on the canvas.

use glam::{dvec3, DVec2, DVec3};
use render::motion::{
    project_scene, reading_secs, schedule, solve, Beat, Camera3D, Facet, FacetShape, Flow, Item, Model, Prim3D, Rect,
    Zone,
};

#[test]
fn placed_boxes_never_overlap_or_leave_the_canvas() {
    let zones = [Zone::Title, Zone::Top, Zone::Left, Zone::Center, Zone::Right, Zone::Bottom];
    let canvas = Rect { x: 0.0, y: 0.0, w: 640.0, h: 360.0 };
    for flow in [Flow::Row, Flow::Column, Flow::Grid] {
        for count in 1..=24 {
            // Sizes from tiny to wider than the canvas, spread over every zone.
            let items: Vec<Item> = (0..count)
                .map(|i| Item {
                    zone: zones[(i * 5 + count) % zones.len()],
                    size: [40.0 + (i * 97 % 800) as f64, 24.0 + (i * 41 % 160) as f64],
                })
                .collect();
            let placed = solve([canvas.w, canvas.h], 24.0, [24.0, 20.0], flow, &items).rects;
            for (i, a) in placed.iter().enumerate() {
                assert!(a.x >= -0.5 && a.y >= -0.5 && a.x + a.w <= canvas.w + 0.5 && a.y + a.h <= canvas.h + 0.5,
                    "{flow:?} {count}: {a:?} leaves the canvas");
                for b in &placed[i + 1..] {
                    assert!(!a.overlaps(b), "{flow:?} {count}: {a:?} over {b:?}");
                }
            }
        }
    }
}

#[test]
fn more_words_take_longer_and_beats_stay_in_order_within_the_budget() {
    assert!(reading_secs("one two three four five six seven eight") > reading_secs("one two"));
    let beats: Vec<Beat> = (0..30)
        .map(|i| Beat { motion: 0.6, hold: 1.0 + (i % 4) as f64, after: Vec::new() })
        .collect();
    let line = schedule(&beats, 29.5);
    assert!(line.secs <= 29.5 + 1e-9 && line.squeeze < 1.0);
    for pair in line.slots.windows(2) {
        assert!(pair[1].start >= pair[0].end - 1e-9, "{pair:?} overlap");
    }
    assert!(line.slots.iter().all(|s| s.end > s.start));
}

#[test]
fn the_camera_keeps_up_up_and_paints_far_before_near() {
    let front = Camera3D { yaw: 0.0, pitch: 0.0, zoom: 1.0, perspective: false };
    let (x, _) = front.project(DVec3::X, 4.0);
    let (z, _) = front.project(DVec3::Z, 4.0);
    assert!(x.x > 0.9 && x.y.abs() < 1e-9, "+x is to the right: {x:?}");
    assert!(z.y < -0.9 && z.x.abs() < 1e-9, "+z is up the screen: {z:?}");
    let lens = Camera3D { perspective: true, ..front };
    let near = lens.project(dvec3(1.0, -2.0, 0.0), 4.0);
    let far = lens.project(dvec3(1.0, 2.0, 0.0), 4.0);
    assert!(near.1 > far.1 && near.0.x > far.0.x, "nearer is in front and larger");

    let ball = |y: f64| Model { prim: Prim3D::Sphere3D { center: dvec3(0.0, y, 0.0), radius: 1.0 }, label: None };
    let into = Rect { x: 100.0, y: 50.0, w: 200.0, h: 120.0 };
    let facets = project_scene(&[ball(-3.0), ball(3.0)], Camera3D::default(), into);
    assert!(facets.windows(2).all(|f| f[0].depth <= f[1].depth), "painted far to near");
    assert_eq!(facets.first().map(|f| f.owner), Some(1), "the far ball goes down first");
    for facet in &facets {
        if let FacetShape::Polygon(points) = &facet.shape {
            assert!(points.iter().all(|p| (into.x..=into.x + into.w).contains(&p.x) && (into.y..=into.y + into.h).contains(&p.y)));
        }
    }
}

const INTO: Rect = Rect { x: 100.0, y: 50.0, w: 280.0, h: 230.0 };

fn model(prim: Prim3D) -> Model {
    Model { prim, label: Some("name".into()) }
}

/// One of each of the nine primitives.
fn every_primitive() -> Vec<Model> {
    let (o, up) = (DVec3::ZERO, DVec3::Z * 2.0);
    [
        Prim3D::Axes3D { len: 2.0 },
        Prim3D::Vector3D { from: o, to: dvec3(2.0, 1.0, 1.0) },
        Prim3D::Sphere3D { center: dvec3(1.0, -1.0, 0.5), radius: 1.0 },
        Prim3D::Cone3D { base: o, apex: up, radius: 1.0 },
        Prim3D::Cylinder3D { from: o, to: up, radius: 0.6 },
        Prim3D::Plane3D { center: o, normal: DVec3::Z, half: 1.5 },
        Prim3D::curve(|t| dvec3(t.cos(), t.sin(), t / 8.0), 0.0, 12.0, 60),
        Prim3D::surface(|x, y| dvec3(x, y, x * y), (-1.0, 1.0), (-1.0, 1.0), 4),
        Prim3D::Grid3D { half: 2.0, step: 0.5 },
    ]
    .map(model)
    .to_vec()
}

fn points(shape: &FacetShape) -> Vec<DVec2> {
    match shape {
        FacetShape::Polygon(p) => p.clone(),
        FacetShape::Strokes(s) => s.concat(),
        FacetShape::Arrow(a, b) => vec![*a, *b],
        FacetShape::Label(_, p) => vec![*p],
    }
}

fn assert_inside(facets: &[Facet], into: Rect) {
    for facet in facets {
        for p in points(&facet.shape) {
            assert!(
                p.x >= into.x - 1e-6 && p.x <= into.x + into.w + 1e-6 && p.y >= into.y - 1e-6 && p.y <= into.y + into.h + 1e-6,
                "{p:?} of {facet:?} leaves {into:?}"
            );
        }
    }
}

fn cameras() -> Vec<Camera3D> {
    let mut out = vec![Camera3D::default(), Camera3D { yaw: 0.0, pitch: 45.0, ..Default::default() }];
    out.extend(out.clone().iter().map(|c| Camera3D { perspective: true, ..*c }));
    out
}

#[test]
fn all_nine_primitives_stay_in_their_box_at_every_zoom() {
    for camera in cameras() {
        let whole = project_scene(&every_primitive(), camera, INTO);
        assert!((0..9).all(|owner| whole.iter().any(|f| f.owner == owner)), "each primitive is drawn");
        for zoom in [0.3, 1.0, 1.7, 3.0] {
            let facets = project_scene(&every_primitive(), Camera3D { zoom, ..camera }, INTO);
            assert!(!facets.is_empty());
            assert_inside(&facets, INTO);
        }
    }
}

#[test]
fn axes_carry_their_names_inside_the_box_and_a_mark_per_unit() {
    let axes = Model { prim: Prim3D::Axes3D { len: 3.0 }, label: None };
    for camera in cameras() {
        let facets = project_scene(std::slice::from_ref(&axes), camera, INTO);
        assert_inside(&facets, INTO);
        let mut names: Vec<&str> = facets
            .iter()
            .filter_map(|f| match &f.shape {
                FacetShape::Label(text, _) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["x", "y", "z"]);
        let arrows: Vec<(DVec2, DVec2)> = facets
            .iter()
            .filter_map(|f| match f.shape {
                FacetShape::Arrow(a, b) => Some((a, b)),
                _ => None,
            })
            .collect();
        let marks: Vec<&Vec<DVec2>> = facets
            .iter()
            .filter_map(|f| match &f.shape {
                FacetShape::Strokes(runs) => Some(runs),
                _ => None,
            })
            .flatten()
            .collect();
        // At 1 and 2 on each axis, centred on it and square to it.
        assert_eq!(marks.len(), 6, "{camera:?}");
        for mark in marks {
            let middle = (mark[0] + mark[1]) * 0.5;
            let across = (mark[1] - mark[0]).normalize();
            assert!(
                arrows.iter().any(|&(a, b)| {
                    let along = (b - a).normalize();
                    along.perp_dot(middle - a).abs() < 1e-6 && along.dot(across).abs() < 1e-6
                }),
                "{camera:?}: {mark:?}"
            );
        }
    }
}

#[test]
fn a_vector_of_no_length_and_a_zero_normal_still_project() {
    let p = dvec3(1.0, 1.0, 1.0);
    let flat = [
        Prim3D::Vector3D { from: p, to: p },
        Prim3D::Cylinder3D { from: p, to: p, radius: 0.5 },
        Prim3D::Cone3D { base: p, apex: p, radius: 0.5 },
        Prim3D::Plane3D { center: p, normal: DVec3::ZERO, half: 1.0 },
    ];
    for camera in cameras() {
        for prim in &flat {
            let facets = project_scene(&[model(prim.clone())], camera, INTO);
            assert!(!facets.is_empty(), "{prim:?}");
            assert_inside(&facets, INTO);
        }
    }
}

#[test]
fn a_balls_outline_holds_its_equator_from_every_angle() {
    for camera in cameras() {
        for center in [DVec3::ZERO, dvec3(1.5, -1.0, 0.5)] {
            let ball = Model { prim: Prim3D::Sphere3D { center, radius: 1.0 }, label: None };
            let facets = project_scene(&[ball], camera, INTO);
            let disc = facets.iter().find(|f| matches!(f.shape, FacetShape::Polygon(_))).map(|f| points(&f.shape));
            let disc = disc.expect("a disc");
            let middle = disc.iter().sum::<DVec2>() / disc.len() as f64;
            let outline = disc[0].distance(middle);
            let equator = facets.iter().filter(|f| matches!(f.shape, FacetShape::Strokes(_)));
            let reach = equator.flat_map(|f| points(&f.shape)).map(|p| p.distance(middle)).fold(0.0, f64::max);
            assert!(outline >= reach - 1e-6, "{camera:?} {center:?}: equator {reach} past outline {outline}");
            if !camera.perspective {
                // The equator is widest across the screen, where it meets the outline.
                assert!(outline <= reach * 1.01, "{camera:?}: outline {outline}, equator {reach}");
            }
        }
    }
}

#[test]
fn zooming_in_enlarges_and_cuts_at_the_edge() {
    let ball = model(Prim3D::Sphere3D { center: DVec3::ZERO, radius: 0.3 });
    let long = model(Prim3D::Vector3D { from: DVec3::X * -3.0, to: DVec3::X * 3.0 });
    let front = Camera3D { yaw: 0.0, pitch: 0.0, ..Default::default() };
    let seen = |zoom: f64| {
        let ball = Model { label: None, ..ball.clone() };
        let long = Model { label: None, ..long.clone() };
        let facets = project_scene(&[ball, long], Camera3D { zoom, ..front }, INTO);
        assert_inside(&facets, INTO);
        let disc = facets.iter().find(|f| matches!(f.shape, FacetShape::Polygon(_))).map(|f| points(&f.shape));
        let xs: Vec<f64> = disc.expect("a disc").iter().map(|p| p.x).collect();
        let width = xs.iter().copied().fold(f64::MIN, f64::max) - xs.iter().copied().fold(f64::MAX, f64::min);
        let head = facets.iter().any(|f| matches!(f.shape, FacetShape::Arrow(..)));
        (width, head)
    };
    let (near, far) = (seen(2.0), seen(1.0));
    assert!((near.0 - 2.0 * far.0).abs() < 1e-6, "{near:?} against {far:?}");
    assert!(far.1 && !near.1, "an arrow whose tip is out of view shows no head");
}

#[test]
fn orbit_turns_the_view_and_stays_in_range() {
    let start = Camera3D { yaw: 0.0, pitch: 0.0, ..Default::default() };
    let turned = start.orbit(90.0, 0.0);
    assert!(start.view(DVec3::X).x > 0.99 && turned.view(DVec3::X).x.abs() < 1e-9);
    let far = start.orbit(-30.0, 500.0);
    assert!((far.yaw - 330.0).abs() < 1e-9 && far.pitch == 89.0, "{far:?}");
}

#[test]
fn crowded_labels_part_without_leaving_the_box() {
    let tip = model(Prim3D::Vector3D { from: DVec3::ZERO, to: DVec3::Z });
    let facets = project_scene(&vec![tip; 5], Camera3D::default(), INTO);
    assert_inside(&facets, INTO);
    let rows: Vec<f64> = facets.iter().filter(|f| matches!(f.shape, FacetShape::Label(..))).map(|f| points(&f.shape)[0].y).collect();
    assert_eq!(rows.len(), 5);
    for (i, a) in rows.iter().enumerate() {
        assert!(rows[i + 1..].iter().all(|b| (a - b).abs() > 10.0), "{rows:?}");
    }
}

#[test]
fn a_budget_of_nothing_still_gives_a_forward_timeline() {
    let beats = [Beat { motion: 0.5, hold: 1.0, after: Vec::new() }];
    let line = schedule(&beats, -4.0);
    assert!(line.secs > 0.0 && line.slots[0].end > line.slots[0].start, "{line:?}");
}
