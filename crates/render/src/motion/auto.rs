//! Placing and timing a scene that was described in words: zones that never overlap, and beats
//! long enough to read. Nothing here knows any syntax; a form hands in sizes and word counts.
use super::easing::Easing;

/// Where on the canvas something was asked to go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Zone {
    Title,
    Top,
    Left,
    #[default]
    Center,
    Right,
    Bottom,
}

/// How the middle of the canvas is arranged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Flow {
    #[default]
    Row,
    Column,
    Grid,
}

/// A box by its top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn center(&self) -> [f64; 2] {
        [self.x + self.w * 0.5, self.y + self.h * 0.5]
    }

    pub fn overlaps(&self, other: &Rect) -> bool {
        self.x < other.x + other.w - 1e-6
            && other.x < self.x + self.w - 1e-6
            && self.y < other.y + other.h - 1e-6
            && other.y < self.y + self.h - 1e-6
    }

    /// Where the ray from the centre towards `to` leaves the box, `pad` further out.
    pub fn exit(&self, to: [f64; 2], pad: f64) -> [f64; 2] {
        let [cx, cy] = self.center();
        let (dx, dy) = (to[0] - cx, to[1] - cy);
        let len = dx.hypot(dy);
        if len < 1e-9 {
            return [cx, cy];
        }
        let tx = if dx.abs() > 1e-9 { (self.w * 0.5) / dx.abs() } else { f64::INFINITY };
        let ty = if dy.abs() > 1e-9 { (self.h * 0.5) / dy.abs() } else { f64::INFINITY };
        let t = tx.min(ty) + pad / len;
        [cx + dx * t, cy + dy * t]
    }
}

/// Something to place: its natural `[width, height]` and the zone it asked for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Item {
    pub zone: Zone,
    pub size: [f64; 2],
}

/// Where everything went. `scale` is how much every size and gap was shrunk to fit.
#[derive(Debug, Clone, PartialEq)]
pub struct Solved {
    pub rects: Vec<Rect>,
    pub scale: f64,
}

/// Items packed into lines, in natural units.
struct Block {
    lines: Vec<Vec<usize>>,
    w: f64,
    h: f64,
}

fn block(items: &[Item], ids: &[usize], per_line: usize, [gx, gy]: [f64; 2]) -> Block {
    let lines: Vec<Vec<usize>> = ids.chunks(per_line.max(1)).map(<[usize]>::to_vec).collect();
    let line_w = |l: &Vec<usize>| {
        l.iter().map(|i| items[*i].size[0]).sum::<f64>() + gx * l.len().saturating_sub(1) as f64
    };
    let line_h = |l: &Vec<usize>| l.iter().map(|i| items[*i].size[1]).fold(0.0, f64::max);
    Block {
        w: lines.iter().map(line_w).fold(0.0, f64::max),
        h: lines.iter().map(line_h).sum::<f64>() + gy * lines.len().saturating_sub(1) as f64,
        lines,
    }
}

/// The line length that lets the block be shown largest in `w` by `h`. The wanted arrangement
/// wins ties, so a row stays a row until wrapping makes it clearly bigger.
fn arrange(items: &[Item], ids: &[usize], flow: Flow, gap: [f64; 2], w: f64, h: f64) -> Block {
    let n = ids.len().max(1);
    let wanted = match flow {
        Flow::Row => n,
        Flow::Column => 1,
        Flow::Grid => (n as f64).sqrt().ceil() as usize,
    };
    let fit = |b: &Block| (w / b.w.max(1.0)).min(h / b.h.max(1.0)).min(1.0);
    let mut best = block(items, ids, wanted, gap);
    // Longest lines first, so of two that show equally large the flatter one stays.
    for per_line in (1..=n).rev() {
        let next = block(items, ids, per_line, gap);
        if fit(&next) > fit(&best) * 1.15 {
            best = next;
        }
    }
    best
}

/// Centres a block in `area`, scaled by `s`.
fn put(items: &[Item], block: &Block, [gx, gy]: [f64; 2], s: f64, area: Rect, out: &mut [Rect]) {
    let mut y = area.y + (area.h - block.h * s) * 0.5;
    for line in &block.lines {
        let tall = line.iter().map(|i| items[*i].size[1]).fold(0.0, f64::max) * s;
        let wide = (line.iter().map(|i| items[*i].size[0]).sum::<f64>()
            + gx * line.len().saturating_sub(1) as f64)
            * s;
        let mut x = area.x + (area.w - wide) * 0.5;
        for &i in line {
            let [w, h] = items[i].size.map(|v| v * s);
            out[i] = Rect { x, y: y + (tall - h) * 0.5, w, h };
            x += w + gx * s;
        }
        y += tall + gy * s;
    }
}

/// Places every item inside `view`, `gap` apart as `[across, down]`. Zones are disjoint bands and columns, and everything shrinks
/// by the same factor until they all fit, so no two boxes can overlap.
pub fn solve(view: [f64; 2], margin: f64, gap: [f64; 2], flow: Flow, items: &[Item]) -> Solved {
    let [gx, gy] = gap;
    let (width, height) = ((view[0] - 2.0 * margin).max(1.0), (view[1] - 2.0 * margin).max(1.0));
    let of = |zone: Zone| -> Vec<usize> { (0..items.len()).filter(|i| items[*i].zone == zone).collect() };

    // Full-width bands, top to bottom: title, top, the middle, bottom.
    let bands: Vec<(Zone, Block)> = [(Zone::Title, Flow::Column), (Zone::Top, Flow::Row), (Zone::Bottom, Flow::Row)]
        .into_iter()
        .filter_map(|(zone, f)| {
            let ids = of(zone);
            (!ids.is_empty()).then(|| (zone, arrange(items, &ids, f, gap, width, height * 0.3)))
        })
        .collect();
    let used_h: f64 = bands.iter().map(|(_, b)| b.h + gy).sum();

    let columns: Vec<(Zone, Block)> = [Zone::Left, Zone::Center, Zone::Right]
        .into_iter()
        .filter_map(|zone| {
            let ids = of(zone);
            if ids.is_empty() {
                return None;
            }
            let room_h = (height - used_h).max(height * 0.4);
            let room_w = if zone == Zone::Center { width * 0.66 } else { width * 0.33 };
            let lone = items.iter().all(|i| !matches!(i.zone, Zone::Left | Zone::Right));
            let f = if zone == Zone::Center { flow } else { Flow::Column };
            let w = if zone == Zone::Center && lone { width } else { room_w };
            Some((zone, arrange(items, &ids, f, gap, w, room_h)))
        })
        .collect();

    let mid_w: f64 = columns.iter().map(|(_, b)| b.w).sum::<f64>() + gx * columns.len().saturating_sub(1) as f64;
    let mid_h = columns.iter().map(|(_, b)| b.h).fold(0.0, f64::max);
    let need_w = bands.iter().map(|(_, b)| b.w).fold(mid_w, f64::max).max(1.0);
    let need_h = (used_h + mid_h).max(1.0);
    let s = (width / need_w).min(height / need_h).min(1.0);

    let mut rects = vec![Rect::default(); items.len()];
    let band = |zone: Zone| bands.iter().find(|(z, _)| *z == zone).map(|(_, b)| b);
    let mut top = margin;
    for zone in [Zone::Title, Zone::Top] {
        if let Some(b) = band(zone) {
            put(items, b, gap, s, Rect { x: margin, y: top, w: width, h: b.h * s }, &mut rects);
            top += (b.h + gy) * s;
        }
    }
    let mut bottom = margin + height;
    if let Some(b) = band(Zone::Bottom) {
        bottom -= b.h * s;
        put(items, b, gap, s, Rect { x: margin, y: bottom, w: width, h: b.h * s }, &mut rects);
        bottom -= gy * s;
    }
    // Spare width is shared out evenly, so a lone column sits in the middle.
    let spare = (width - mid_w * s).max(0.0) / columns.len().max(1) as f64;
    let mut x = margin;
    for (_, b) in &columns {
        let w = b.w * s + spare;
        put(items, b, gap, s, Rect { x, y: top, w, h: (bottom - top).max(b.h * s) }, &mut rects);
        x += w + gx * s;
    }
    Solved { rects, scale: s }
}

/// The curves a described scene moves with.
pub mod presets {
    use super::Easing;

    /// Arriving: fast, then settling.
    pub const ENTER: Easing = Easing::CubicBezier(0.0, 0.0, 0.2, 1.0);
    /// Changing in place.
    pub const SETTLE: Easing = Easing::CubicBezier(0.42, 0.0, 0.58, 1.0);
    /// A small overshoot that asks to be looked at.
    pub const POP: Easing = Easing::Spring { stiffness: 170.0, damping: 16.0 };
}

/// Seconds a learner needs for `text`: by its words, or by its length where the words are long or
/// are symbols.
pub fn reading_secs(text: &str) -> f64 {
    let words = text.split_whitespace().count().max(text.chars().count() / 6);
    if words == 0 {
        0.0
    } else {
        (words as f64 * 0.32).max(1.3)
    }
}

/// One thing that happens: how long it takes to arrive and how long it rests.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Beat {
    /// Seconds of movement.
    pub motion: f64,
    /// Seconds of rest after it, before the next beat.
    pub hold: f64,
    /// `(earlier beat, seconds)`: this one starts no sooner than that long after it.
    pub after: Vec<(usize, f64)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slot {
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Timeline {
    pub slots: Vec<Slot>,
    pub secs: f64,
    /// What every time was multiplied by to stay within the budget; 1 when nothing was squeezed.
    pub squeeze: f64,
}

/// Rest on the finished picture.
const TAIL_SECS: f64 = 1.2;

/// Runs the beats one after another. The result is in order and never longer than `budget`.
pub fn schedule(beats: &[Beat], budget: f64) -> Timeline {
    let budget = budget.max(0.1);
    let mut slots: Vec<Slot> = Vec::with_capacity(beats.len());
    let mut now = 0.0f64;
    for beat in beats {
        let start = beat
            .after
            .iter()
            .filter_map(|(i, gap)| slots.get(*i).map(|s| s.start + gap))
            .fold(now, f64::max);
        let end = start + beat.motion.max(0.05) + beat.hold.max(0.0);
        slots.push(Slot { start, end });
        now = end;
    }
    let whole = now + TAIL_SECS;
    let squeeze = if whole > budget && whole > 0.0 { budget / whole } else { 1.0 };
    for slot in &mut slots {
        slot.start *= squeeze;
        slot.end *= squeeze;
    }
    Timeline { slots, secs: whole * squeeze, squeeze }
}
