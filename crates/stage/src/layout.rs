//! Collision-free board layout in scene pixels. `runtime/src/stageLayout.ts` mirrors it with the
//! same constants, and both are held to `tests/fixtures/layout.json`; change them together.
//! A node is placed once and stays; it moves only to make room for one that grew.
use crate::ir::{Op, Place, Rel};

/// The square that `Place::Local` coordinates are written in.
pub const STAGE_SIZE: f32 = 1000.0;
const GAP_X: f64 = 56.0;
const GAP_Y: f64 = 40.0;
const PAD: f64 = 14.0;
const HEAD: f64 = 38.0;
const STACK: f64 = 10.0;
const LINE_HEIGHT: f64 = 19.0;
const X0: f64 = 40.0;
const Y0: f64 = 40.0;
const WRAP_X: f64 = 760.0;
const CLEAR: f64 = 12.0;

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedRect {
    pub id: String,
    pub frame: String,
    /// Center X in scene pixels.
    pub x: f64,
    /// Center Y in scene pixels.
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// The parent this node is stacked `inside`.
    pub inside_of: Option<String>,
    /// Placed at coordinates the form chose, so it is held to the stage square.
    pub local: bool,
    /// A `text` node rather than a boxed one.
    text: bool,
    lines: usize,
}

impl PlacedRect {
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        (
            self.left() as f32,
            self.top() as f32,
            self.right() as f32,
            self.bottom() as f32,
        )
    }

    fn left(&self) -> f64 {
        self.x - self.w / 2.0
    }

    fn right(&self) -> f64 {
        self.x + self.w / 2.0
    }

    fn top(&self) -> f64 {
        self.y - self.h / 2.0
    }

    fn bottom(&self) -> f64 {
        self.y + self.h / 2.0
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

    /// True when any edge of `self` lies outside `parent`.
    pub(crate) fn spills(&self, parent: &Self) -> bool {
        self.left() < parent.left() - 0.01
            || self.right() > parent.right() + 0.01
            || self.top() < parent.top() - 0.01
            || self.bottom() > parent.bottom() + 0.01
    }

    /// Overlapping area divided by the smaller box's area (0.0 when disjoint or touching).
    pub fn overlap_ratio(&self, other: &Self) -> f32 {
        let ox = (self.right().min(other.right()) - self.left().max(other.left())).max(0.0);
        let oy = (self.bottom().min(other.bottom()) - self.top().max(other.top())).max(0.0);
        if ox <= 0.0 || oy <= 0.0 {
            return 0.0;
        }
        let area = (self.w * self.h).min(other.w * other.h).max(1.0);
        ((ox * oy) / area) as f32
    }
}

fn is_wide(c: char) -> bool {
    matches!(
        c,
        '\u{1100}'..='\u{11ff}'
            | '\u{2e80}'..='\u{9fff}'
            | '\u{ac00}'..='\u{d7af}'
            | '\u{f900}'..='\u{faff}'
            | '\u{ff00}'..='\u{ff60}'
    )
}

fn char_width(c: char, px: f64) -> f64 {
    if is_wide(c) {
        px
    } else {
        px * 0.56
    }
}

fn text_width(text: &str, px: f64) -> f64 {
    text.chars().fold(0.0, |width, c| width + char_width(c, px))
}

/// Greedy word wrap; a token wider than the line (CJK, a long formula) breaks between characters.
fn wrap(text: &str, px: f64, max: f64) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let next = if line.is_empty() {
            word.to_string()
        } else {
            format!("{line} {word}")
        };
        if text_width(&next, px) <= max {
            line = next;
            continue;
        }
        if !line.is_empty() {
            out.push(std::mem::take(&mut line));
        }
        for ch in word.chars() {
            if !line.is_empty() && text_width(&format!("{line}{ch}"), px) > max {
                out.push(std::mem::take(&mut line));
            }
            line.push(ch);
        }
    }
    if !line.is_empty() || out.is_empty() {
        out.push(line);
    }
    out
}

#[derive(Debug, Clone, Copy)]
struct Size {
    w: f64,
    h: f64,
    lines: usize,
}

/// The box a label needs: estimated from the text alone, as the runtime does.
fn measure(text: bool, label: &str) -> Size {
    let (px, max) = if text { (14.0, 260.0) } else { (15.0, 190.0) };
    let lines = wrap(label, px, max);
    let width = lines
        .iter()
        .map(|line| text_width(line, px))
        .fold(0.0, f64::max);
    let extra = LINE_HEIGHT * (lines.len() - 1) as f64;
    if text {
        Size {
            w: width + 12.0,
            h: 24.0 + extra,
            lines: lines.len(),
        }
    } else {
        Size {
            w: (width + 28.0).max(148.0),
            h: 52.0 + extra,
            lines: lines.len(),
        }
    }
}

/// SVG assets are drawn as cards outside the node canvas; this is their room in the audit.
fn svg_size(width: f32, height: f32) -> Size {
    let raw_w = if width.is_finite() && width > 0.0 {
        f64::from(width)
    } else {
        240.0
    };
    let raw_h = if height.is_finite() && height > 0.0 {
        f64::from(height)
    } else {
        120.0
    };
    let (max_w, max_h) = (460.0_f64, 300.0_f64);
    let scale = (max_w / raw_w).min(max_h / raw_h).min(1.0);
    Size {
        w: (raw_w * scale).clamp(120.0, max_w),
        h: (raw_h * scale).clamp(48.0, max_h),
        lines: 1,
    }
}

/// Maintains positions across streaming updates.
#[derive(Debug, Default, Clone)]
pub struct LayoutState {
    /// In the order they arrived: placement depends on it.
    rects: Vec<PlacedRect>,
}

impl LayoutState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, id: &str) -> Option<&PlacedRect> {
        self.rects.iter().find(|r| r.id == id)
    }

    pub fn rects(&self) -> impl Iterator<Item = &PlacedRect> {
        self.rects.iter()
    }

    pub fn len(&self) -> usize {
        self.rects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// Whether `ancestor` holds `id`, at any depth.
    pub(crate) fn is_inside(&self, id: &str, ancestor: &str) -> bool {
        let mut at = self.get(id).and_then(|r| r.inside_of.as_deref());
        while let Some(parent) = at {
            if parent == ancestor {
                return true;
            }
            at = self.get(parent).and_then(|r| r.inside_of.as_deref());
        }
        false
    }

    /// Incrementally apply one op.
    pub fn apply(&mut self, frame: &str, op: &Op) {
        match op {
            Op::Clear => {
                let gone: Vec<String> = self
                    .rects
                    .iter()
                    .filter(|r| r.frame == frame)
                    .map(|r| r.id.clone())
                    .collect();
                for id in gone {
                    self.remove(&id);
                }
            }
            Op::Drop { id } => self.remove(id),
            Op::Put {
                id, label, place, ..
            } => self.put(frame, id, false, |text| measure(text, label), place),
            Op::Text {
                id,
                text: words,
                place,
                ..
            } => self.put(frame, id, true, |text| measure(text, words), place),
            Op::Svg {
                id,
                width,
                height,
                place,
                ..
            } => self.put(frame, id, false, |_| svg_size(*width, *height), place),
            // A handle is a control under the canvas, not a node on it.
            _ => {}
        }
    }

    fn index(&self, id: &str) -> Option<usize> {
        self.rects.iter().position(|r| r.id == id)
    }

    fn has_kids(&self, id: &str) -> bool {
        self.rects.iter().any(|r| r.inside_of.as_deref() == Some(id))
    }

    /// Places a new node, or gives a known one the room its new text needs. A known node keeps the
    /// kind it was first drawn as.
    fn put(
        &mut self,
        frame: &str,
        id: &str,
        text: bool,
        size_of: impl Fn(bool) -> Size,
        place: &Place,
    ) {
        if let Some(i) = self.index(id) {
            let size = size_of(self.rects[i].text);
            self.rects[i].frame = frame.to_string();
            self.rects[i].lines = size.lines;
            if let Place::Local { x, y } = place {
                self.move_to(id, f64::from(*x), f64::from(*y));
            }
            let (w, h) = (self.rects[i].w, self.rects[i].h);
            if size.w > w || size.h > h {
                self.resize(id, size.w.max(w), size.h.max(h));
            }
            self.pack(id, false);
            return;
        }
        let size = size_of(text);
        let mut b = PlacedRect {
            id: id.to_string(),
            frame: frame.to_string(),
            x: 0.0,
            y: 0.0,
            w: size.w,
            h: size.h,
            inside_of: None,
            local: false,
            text,
            lines: size.lines,
        };
        match place {
            Place::Rel { rel, of } => match self.index(of) {
                Some(anchor) if *rel == Rel::Inside => {
                    b.inside_of = Some(of.clone());
                    let parent = self.rects[anchor].id.clone();
                    self.rects.push(b);
                    self.pack(&parent, false);
                    return;
                }
                Some(anchor) => {
                    let near = &self.rects[anchor];
                    let a = &self.rects[self.root(anchor)];
                    let dx: i8 = match rel {
                        Rel::RightOf | Rel::BelowRightOf | Rel::AboveRightOf => 1,
                        Rel::LeftOf | Rel::BelowLeftOf | Rel::AboveLeftOf => -1,
                        _ => 0,
                    };
                    let dy: i8 = match rel {
                        Rel::Below | Rel::BelowRightOf | Rel::BelowLeftOf => 1,
                        Rel::Above | Rel::AboveRightOf | Rel::AboveLeftOf => -1,
                        _ => 0,
                    };
                    b.x = match dx {
                        1 => a.right() + GAP_X + b.w / 2.0,
                        -1 => a.left() - GAP_X - b.w / 2.0,
                        _ => a.x,
                    };
                    b.y = match dy {
                        1 => a.bottom() + GAP_Y + b.h / 2.0,
                        -1 => a.top() - GAP_Y - b.h / 2.0,
                        _ if near.inside_of.is_some() => near.y,
                        _ => a.y,
                    };
                    self.free(&mut b, dx, dy);
                }
                // A slider, or an id not drawn yet: the row nearest the controls.
                None => {
                    b.x = X0 + b.w / 2.0;
                    b.y = self.lowest() + GAP_Y + b.h / 2.0;
                }
            },
            Place::Local { x, y } => {
                b.x = f64::from(*x);
                b.y = f64::from(*y);
                b.local = true;
            }
            Place::Auto => self.auto(&mut b),
        }
        self.rects.push(b);
    }

    /// Removes a node. Its children move up one level, and its parent closes the gap.
    fn remove(&mut self, id: &str) {
        let Some(i) = self.index(id) else {
            return;
        };
        let gone = self.rects.remove(i);
        for r in &mut self.rects {
            if r.inside_of.as_deref() == Some(id) {
                r.inside_of.clone_from(&gone.inside_of);
            }
        }
        if let Some(parent) = gone.inside_of {
            self.pack(&parent, false);
        }
    }

    fn move_to(&mut self, id: &str, x: f64, y: f64) {
        let Some(i) = self.index(id) else {
            return;
        };
        let parent = self.rects[i].inside_of.take();
        self.rects[i].x = x;
        self.rects[i].y = y;
        self.rects[i].local = true;
        if let Some(parent) = parent {
            self.pack(&parent, false);
        }
        self.pack(id, true);
    }

    fn root(&self, mut i: usize) -> usize {
        while let Some(parent) = self.rects[i].inside_of.as_deref().and_then(|p| self.index(p)) {
            i = parent;
        }
        i
    }

    fn lowest(&self) -> f64 {
        self.rects
            .iter()
            .fold(Y0 - GAP_Y, |y, r| y.max(r.bottom()))
    }

    fn hit(&self, b: &PlacedRect) -> Option<&PlacedRect> {
        self.rects.iter().find(|o| {
            if o.id == b.id || o.inside_of.is_some() {
                return false;
            }
            let ox = b.right().min(o.right()) - b.left().max(o.left());
            let oy = b.bottom().min(o.bottom()) - b.top().max(o.top());
            ox > -CLEAR + 1e-6 && oy > -CLEAR + 1e-6
        })
    }

    /// A blocked box keeps moving the way it was asked to go.
    fn free(&self, b: &mut PlacedRect, dx: i8, dy: i8) {
        for _ in 0..32 {
            let Some(o) = self.hit(b) else {
                return;
            };
            if dy > 0 {
                b.y = o.bottom() + GAP_Y + b.h / 2.0;
            } else if dy < 0 {
                b.y = o.top() - GAP_Y - b.h / 2.0;
            } else if dx > 0 {
                b.x = o.right() + GAP_X + b.w / 2.0;
            } else {
                b.x = o.left() - GAP_X - b.w / 2.0;
            }
        }
        b.y = self.lowest() + GAP_Y + b.h / 2.0; // Below everything is always free.
    }

    /// The last row, if there is room on it; else a new one.
    fn auto(&self, b: &mut PlacedRect) {
        if let Some(last) = self.rects.iter().rev().find(|r| r.inside_of.is_none()) {
            b.x = last.right() + GAP_X + b.w / 2.0;
            b.y = last.y;
            if b.right() <= WRAP_X && self.hit(b).is_none() {
                return;
            }
        }
        b.x = X0 + b.w / 2.0;
        b.y = self.lowest() + GAP_Y + b.h / 2.0;
    }

    /// Left and top stay put; whatever is right of or below the box moves away.
    fn resize(&mut self, id: &str, w: f64, h: f64) {
        let Some(i) = self.index(id) else {
            return;
        };
        if let Some(parent) = self.rects[i].inside_of.clone() {
            self.rects[i].w = self.rects[i].w.max(w);
            self.rects[i].h = self.rects[i].h.max(h);
            self.pack(&parent, false);
            return;
        }
        let b = self.rects[i].clone();
        let (l, t, r, bt) = (b.left(), b.top(), b.right(), b.bottom());
        let (dw, dh) = ((w - b.w).max(0.0), (h - b.h).max(0.0));
        // Roots are resolved before any of them moves.
        let moves: Vec<(bool, bool)> = (0..self.rects.len())
            .map(|k| {
                let root = &self.rects[self.root(k)];
                if root.id == id {
                    (false, false)
                } else {
                    (root.left() >= r, root.top() >= bt)
                }
            })
            .collect();
        for (rect, (right, below)) in self.rects.iter_mut().zip(moves) {
            if right {
                rect.x += dw;
            }
            if below {
                rect.y += dh;
            }
        }
        let b = &mut self.rects[i];
        b.w = b.w.max(w);
        b.h = b.h.max(h);
        b.x = l + b.w / 2.0;
        b.y = t + b.h / 2.0;
        self.pack(id, true);
    }

    /// Stacks a parent's children under its label, growing it first when they need more room.
    fn pack(&mut self, id: &str, grown: bool) {
        if !self.has_kids(id) {
            return;
        }
        let Some(i) = self.index(id) else {
            return;
        };
        let (mut w, mut sum) = (self.rects[i].w, 0.0);
        for kid in self
            .rects
            .iter()
            .filter(|r| r.inside_of.as_deref() == Some(id))
        {
            w = w.max(kid.w + PAD * 2.0);
            sum += kid.h + STACK;
        }
        let p = &self.rects[i];
        let head = HEAD + LINE_HEIGHT * (p.lines - 1) as f64;
        let h = head + sum + PAD - STACK;
        if !grown && (w > p.w || h > p.h) {
            let h = h.max(p.h);
            self.resize(id, w, h);
            return;
        }
        let (x, mut y) = (p.x, p.top() + head);
        let mut kids = Vec::new();
        for kid in self
            .rects
            .iter_mut()
            .filter(|r| r.inside_of.as_deref() == Some(id))
        {
            kid.x = x;
            kid.y = y + kid.h / 2.0;
            y += kid.h + STACK;
            kids.push(kid.id.clone());
        }
        for kid in kids {
            self.pack(&kid, true);
        }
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
