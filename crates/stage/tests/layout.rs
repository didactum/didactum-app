//! The board layout the runtime draws (`runtime/src/stageLayout.ts`) and the one the audit reads
//! must agree. Both are held to the same boards and boxes.
use stage::{LayoutState, Op};

#[derive(serde::Deserialize)]
struct Fixture {
    boards: Vec<Board>,
}

#[derive(serde::Deserialize)]
struct Board {
    name: String,
    ops: Vec<Op>,
    boxes: std::collections::BTreeMap<String, [f64; 4]>,
}

#[test]
fn layout_matches_the_runtime_on_the_shared_boards() {
    let fixture: Fixture = serde_json::from_str(include_str!("fixtures/layout.json")).unwrap();
    for board in fixture.boards {
        let mut layout = LayoutState::new();
        for op in &board.ops {
            layout.apply("", op);
        }
        assert_eq!(layout.len(), board.boxes.len(), "{}", board.name);
        for (id, want) in &board.boxes {
            let r = layout.get(id).unwrap_or_else(|| panic!("{}: {id} missing", board.name));
            let got = [r.x, r.y, r.w, r.h];
            assert!(
                got.iter().zip(want).all(|(a, b)| (a - b).abs() <= 0.5),
                "{}: {id} is at {got:?}, the runtime has it at {want:?}",
                board.name
            );
        }
    }
}
