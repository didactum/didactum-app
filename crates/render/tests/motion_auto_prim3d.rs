//! The guarantees a described scene rests on: nothing overlaps, there is time to read it, and
//! 3D lands where it should on the canvas.

use glam::{dvec3, DVec3};
use render::motion::{
    project_scene, reading_secs, schedule, solve, Beat, Camera3D, FacetShape, Flow, Item, Model, Prim3D, Rect, Zone,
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
