//! Pinned incremental layout in stage coordinates (`0..=1000` on both axes).
//! Nodes are placed once when first seen and never jump when later lines stream in.
use crate::ir::{Op, Place, Rel};
use std::collections::BTreeMap;

pub const STAGE_SIZE: f32 = 1000.0;
const MARGIN: f32 = 40.0;
const START_X: f32 = 140.0;
const START_Y: f32 = 140.0;
const GAP_X: f32 = 48.0;
const GAP_Y: f32 = 44.0;
const ROW_STRIDE: f32 = 104.0;

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedRect {
    pub id: String,
    pub frame: String,
    /// Center X in stage coordinates (`0..=1000`).
    pub x: f32,
    /// Center Y in stage coordinates (`0..=1000`).
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// When placed explicitly `inside` another element, overlap checks skip that pair.
    pub inside_of: Option<String>,
}

impl PlacedRect {
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        (
            self.x - self.w * 0.5,
            self.y - self.h * 0.5,
            self.x + self.w * 0.5,
            self.y + self.h * 0.5,
        )
    }

    pub fn clips_stage(&self) -> bool {
        let (x0, y0, x1, y1) = self.bounds();
        !x0.is_finite()
            || !y0.is_finite()
            || !x1.is_finite()
            || !y1.is_finite()
            || x0 < 0.0
            || y0 < 0.0
            || x1 > STAGE_SIZE
            || y1 > STAGE_SIZE
    }

    /// Overlapping area divided by the smaller box's area (0.0 when disjoint or touching).
    pub fn overlap_ratio(&self, other: &Self) -> f32 {
        let (ax0, ay0, ax1, ay1) = self.bounds();
        let (bx0, by0, bx1, by1) = other.bounds();
        let ox = (ax1.min(bx1) - ax0.max(bx0)).max(0.0);
        let oy = (ay1.min(by1) - ay0.max(by0)).max(0.0);
        if ox <= 0.0 || oy <= 0.0 {
            return 0.0;
        }
        let area = (self.w * self.h).min(other.w * other.h).max(1.0);
        (ox * oy) / area
    }
}

fn node_size(op: &Op) -> Option<(&str, f32, f32, Place)> {
    match op {
        Op::Put { id, label, place, .. } => {
            let w = (label.chars().count() as f32 * 8.5 + 28.0).clamp(88.0, 260.0);
            Some((id.as_str(), w, 44.0, place.clone()))
        }
        Op::Text { id, text, place, .. } => {
            let w = (text.chars().count() as f32 * 7.5 + 24.0).clamp(80.0, 320.0);
            Some((id.as_str(), w, 34.0, place.clone()))
        }
        Op::Svg { id, width, height, place, .. } => {
            let raw_w = if width.is_finite() && *width > 0.0 { *width } else { 240.0 };
            let raw_h = if height.is_finite() && *height > 0.0 { *height } else { 120.0 };
            // Scale oversized SVGs down into comfortable stage coordinates (`0..=1000`)
            // preserving aspect ratio while preventing overflow/clipping.
            let max_w = 460.0_f32;
            let max_h = 300.0_f32;
            let scale = (max_w / raw_w).min(max_h / raw_h).min(1.0);
            let w = (raw_w * scale).clamp(120.0, max_w);
            let h = (raw_h * scale).clamp(48.0, max_h);
            Some((id.as_str(), w, h, place.clone()))
        }
        Op::Handle { id, param, label, .. } => {
            let shown = if label.is_empty() { param.as_str() } else { label.as_str() };
            let w = (shown.chars().count() as f32 * 8.0 + 36.0).clamp(110.0, 240.0);
            Some((id.as_str(), w, 44.0, Place::Auto))
        }
        _ => None,
    }
}

/// Maintains pinned positions across streaming updates. Existing ids keep their `(x, y)` center
/// when new nodes arrive or when their labels update; only `Drop` / `Clear` frees a pin.
#[derive(Debug, Default, Clone)]
pub struct LayoutState {
    rects: BTreeMap<String, PlacedRect>,
    cursor_x: f32,
    cursor_y: f32,
}

impl LayoutState {
    pub fn new() -> Self {
        Self { rects: BTreeMap::new(), cursor_x: START_X, cursor_y: START_Y }
    }

    pub fn get(&self, id: &str) -> Option<&PlacedRect> {
        self.rects.get(id)
    }

    pub fn rects(&self) -> impl Iterator<Item = &PlacedRect> {
        self.rects.values()
    }

    pub fn len(&self) -> usize {
        self.rects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// Incrementally apply one op, pinning new nodes without shifting any existing node.
    pub fn apply(&mut self, frame: &str, op: &Op) {
        match op {
            Op::Clear => {
                self.rects.retain(|_, r| r.frame != frame);
                if self.rects.is_empty() {
                    self.cursor_x = START_X;
                    self.cursor_y = START_Y;
                }
            }
            Op::Drop { id } => {
                self.rects.remove(id);
            }
            _ => {
                let Some((id, w, h, place)) = node_size(op) else {
                    return;
                };
                if let Some(existing) = self.rects.get_mut(id) {
                    // Keep the pinned center unless the op explicitly supplies new Local coords.
                    existing.frame = frame.to_string();
                    existing.w = w;
                    existing.h = h;
                    if let Place::Local { x, y } = place {
                        existing.x = x;
                        existing.y = y;
                        existing.inside_of = None;
                    }
                    return;
                }
                let (x, y, inside_of) = self.resolve_place(w, h, &place);
                self.rects.insert(
                    id.to_string(),
                    PlacedRect { id: id.to_string(), frame: frame.to_string(), x, y, w, h, inside_of },
                );
            }
        }
    }

    fn resolve_place(&mut self, w: f32, h: f32, place: &Place) -> (f32, f32, Option<String>) {
        match place {
            Place::Local { x, y } => (*x, *y, None),
            Place::Rel { rel, of } => {
                if let Some(anchor) = self.rects.get(of) {
                    let clamp_x = |x: f32| {
                        let min_cx = MARGIN + w * 0.5;
                        let max_cx = (STAGE_SIZE - MARGIN - w * 0.5).max(min_cx);
                        x.clamp(min_cx, max_cx)
                    };
                    match rel {
                        Rel::RightOf => (anchor.x + anchor.w * 0.5 + GAP_X + w * 0.5, anchor.y, None),
                        Rel::LeftOf => (anchor.x - anchor.w * 0.5 - GAP_X - w * 0.5, anchor.y, None),
                        Rel::Below => (clamp_x(anchor.x), anchor.y + anchor.h * 0.5 + GAP_Y + h * 0.5, None),
                        Rel::Above => (clamp_x(anchor.x), anchor.y - anchor.h * 0.5 - GAP_Y - h * 0.5, None),
                        Rel::BelowRightOf => (
                            anchor.x + anchor.w * 0.5 + GAP_X + w * 0.5,
                            anchor.y + anchor.h * 0.5 + GAP_Y + h * 0.5,
                            None,
                        ),
                        Rel::BelowLeftOf => (
                            anchor.x - anchor.w * 0.5 - GAP_X - w * 0.5,
                            anchor.y + anchor.h * 0.5 + GAP_Y + h * 0.5,
                            None,
                        ),
                        Rel::AboveRightOf => (
                            anchor.x + anchor.w * 0.5 + GAP_X + w * 0.5,
                            anchor.y - anchor.h * 0.5 - GAP_Y - h * 0.5,
                            None,
                        ),
                        Rel::AboveLeftOf => (
                            anchor.x - anchor.w * 0.5 - GAP_X - w * 0.5,
                            anchor.y - anchor.h * 0.5 - GAP_Y - h * 0.5,
                            None,
                        ),
                        Rel::Inside => (anchor.x, anchor.y, Some(of.clone())),
                    }
                } else {
                    let (x, y) = self.next_auto(w, h);
                    (x, y, None)
                }
            }
            Place::Auto => {
                let (x, y) = self.next_auto(w, h);
                (x, y, None)
            }
        }
    }

    fn next_auto(&mut self, w: f32, h: f32) -> (f32, f32) {
        let min_x = START_X.max(MARGIN + w * 0.5);
        let min_y = START_Y.max(MARGIN + h * 0.5);
        if self.cursor_x < min_x {
            self.cursor_x = min_x;
        }
        if self.cursor_y < min_y {
            self.cursor_y = min_y;
        }
        // Try to avoid stepping on any already-pinned node (e.g., from Rel/Local placement).
        for _ in 0..64 {
            if self.cursor_x + w * 0.5 > STAGE_SIZE - MARGIN {
                self.cursor_x = min_x;
                self.cursor_y += ROW_STRIDE.max(h + GAP_Y);
            }
            let cx = self.cursor_x.max(min_x);
            let cy = self.cursor_y.max(min_y);
            let candidate = PlacedRect {
                id: String::new(),
                frame: String::new(),
                x: cx,
                y: cy,
                w,
                h,
                inside_of: None,
            };
            self.cursor_x = cx + w + GAP_X;
            if self.rects.values().all(|r| candidate.overlap_ratio(r) == 0.0) {
                return (cx, cy);
            }
        }
        (self.cursor_x.max(min_x), self.cursor_y.max(min_y))
    }

    /// Compute a fresh layout snapshot from a reduced scene.
    pub fn from_scene(scene: &[(String, Op)]) -> Self {
        let mut state = Self::new();
        for (frame, op) in scene {
            state.apply(frame, op);
        }
        state
    }
}
