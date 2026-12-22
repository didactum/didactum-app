//! One streaming tag splitter for model text. Replaces `ThinkSplitter` (client.rs),
//! `ExternalActionFilter` / `ExplainerTagFilter` (engine.rs), and carries the `<stage>` route.
//!
//! Handles arbitrary chunk splits (even 1 byte at a time), paired tags with optional attributes
//! (like `<stage id="orbit">`), exact delimiter tags (like `<|thought|>`), same-route nested
//! tags, cross-route literals inside an open block, stray close swallowing, and clean EOF flush.

const MAX_PENDING_OPEN_ATTRS: usize = 96;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route<K: Copy> {
    pub key: K,
    /// Opening tags: prefix form without `>` (e.g. `<think`, `<stage`, allowing attributes up to
    /// `>`), or exact delimiter form ending with `>` (e.g. `<|thought|>`).
    pub open: &'static [&'static str],
    pub close: &'static [&'static str],
    /// `true`: body streams out via `Piece::Inner` as it arrives. `false`: held and delivered whole.
    pub stream: bool,
    /// A closing tag met outside a block is dropped instead of shown in chat text.
    pub swallow_stray_close: bool,
    /// `true`: same-route opening tags nest and track depth. `false`: close on the first close tag.
    pub nestable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece<K> {
    /// Text for the learner.
    Text(String),
    /// A block opened; `attrs` is whatever followed the tag name before `>`.
    Open(K, String),
    /// More of a streamed block.
    Inner(K, String),
    /// A block closed. Held blocks deliver their whole body here; streamed ones an empty string.
    Close(K, String),
    /// The stream ended inside a block. Held blocks deliver what they had.
    Unclosed(K, String),
}

pub struct TagRouter<K: Copy + 'static> {
    routes: &'static [Route<K>],
    held: String,
    inside: Option<(usize, usize, String)>,
}

/// Length of the longest suffix of `buf` that is a proper prefix of `tag`.
fn partial_suffix(buf: &str, tag: &str) -> usize {
    (1..tag.len())
        .rev()
        .find(|&n| {
            n <= buf.len() && buf.is_char_boundary(buf.len() - n) && buf.ends_with(&tag[..n])
        })
        .unwrap_or(0)
}

/// Locate the earliest complete opening match for `tag` in `buf`.
/// Returns `(start, end, attrs)`.
fn find_open_tag(buf: &str, tag: &str) -> Option<(usize, usize, String)> {
    if tag.ends_with('>') {
        let i = buf.find(tag)?;
        return Some((i, i + tag.len(), String::new()));
    }
    let mut from = 0;
    while let Some(rel) = buf[from..].find(tag) {
        let i = from + rel;
        let after = &buf[i + tag.len()..];
        let boundary = after
            .chars()
            .next()
            .is_none_or(|c| c == '>' || c.is_whitespace());
        if boundary {
            if let Some(end) = after.find('>') {
                return Some((i, i + tag.len() + end + 1, after[..end].trim().to_string()));
            }
            return None;
        }
        from = i + tag.len();
    }
    None
}

/// Bytes at the tail of `buf` that must be held back because they could still complete `tag`.
fn pending_open_len(buf: &str, tag: &str) -> usize {
    let mut keep = partial_suffix(buf, tag);
    if !tag.ends_with('>') {
        let mut from = 0;
        while let Some(rel) = buf[from..].find(tag) {
            let i = from + rel;
            let after = &buf[i + tag.len()..];
            let pending = !after.contains('>')
                && after.chars().next().is_none_or(char::is_whitespace)
                && after.len() < MAX_PENDING_OPEN_ATTRS;
            if pending {
                keep = keep.max(buf.len() - i);
                break;
            }
            from = i + tag.len();
        }
    }
    keep
}

impl<K: Copy + 'static> TagRouter<K> {
    pub fn new(routes: &'static [Route<K>]) -> Self {
        Self { routes, held: String::new(), inside: None }
    }

    pub fn is_inside(&self) -> bool {
        self.inside.is_some()
    }

    pub fn active_key(&self) -> Option<K> {
        self.inside.as_ref().map(|(at, _, _)| self.routes[*at].key)
    }

    /// Key and accumulated body of an open held (`stream: false`) block.
    pub fn open_body(&self) -> Option<(K, &str)> {
        let (at, _, body) = self.inside.as_ref()?;
        let route = &self.routes[*at];
        (!route.stream).then_some((route.key, body.as_str()))
    }

    pub fn push(&mut self, chunk: &str, out: &mut Vec<Piece<K>>) {
        let mut buf = std::mem::take(&mut self.held);
        buf.push_str(chunk);
        loop {
            match self.inside.take() {
                Some((at, mut depth, mut body)) => {
                    let route = &self.routes[at];
                    let next_close = route
                        .close
                        .iter()
                        .filter_map(|tag| buf.find(tag).map(|i| (i, i + tag.len())))
                        .min_by_key(|(start, _)| *start);
                    let next_open = if route.nestable {
                        route
                            .open
                            .iter()
                            .filter_map(|tag| find_open_tag(&buf, tag))
                            .min_by_key(|(start, _, _)| *start)
                    } else {
                        None
                    };

                    enum InsideHit {
                        Open(usize),
                        Close(usize, usize),
                    }
                    let hit = match (next_open, next_close) {
                        (Some((_, open_end, _)), Some((cs, _))) if open_end <= cs => {
                            Some(InsideHit::Open(open_end))
                        }
                        (Some((os, open_end, _)), Some((cs, _))) if os < cs => {
                            Some(InsideHit::Open(open_end))
                        }
                        (_, Some((cs, ce))) => Some(InsideHit::Close(cs, ce)),
                        (Some((_, open_end, _)), None) => Some(InsideHit::Open(open_end)),
                        (None, None) => None,
                    };

                    if let Some(hit) = hit {
                        match hit {
                            InsideHit::Open(open_end) => {
                                depth += 1;
                                if route.stream {
                                    out.push(Piece::Inner(route.key, buf[..open_end].to_string()));
                                } else {
                                    body.push_str(&buf[..open_end]);
                                }
                                buf.drain(..open_end);
                                self.inside = Some((at, depth, body));
                                continue;
                            }
                            InsideHit::Close(cs, ce) => {
                                depth = depth.saturating_sub(1);
                                if depth > 0 {
                                    if route.stream {
                                        out.push(Piece::Inner(route.key, buf[..ce].to_string()));
                                    } else {
                                        body.push_str(&buf[..ce]);
                                    }
                                    buf.drain(..ce);
                                    self.inside = Some((at, depth, body));
                                    continue;
                                }
                                if route.stream {
                                    if cs > 0 {
                                        out.push(Piece::Inner(route.key, buf[..cs].to_string()));
                                    }
                                    out.push(Piece::Close(route.key, String::new()));
                                } else {
                                    body.push_str(&buf[..cs]);
                                    out.push(Piece::Close(route.key, body));
                                }
                                buf.drain(..ce);
                                continue;
                            }
                        }
                    }

                    let mut keep = route
                        .close
                        .iter()
                        .map(|tag| partial_suffix(&buf, tag))
                        .max()
                        .unwrap_or(0);
                    if route.nestable {
                        for tag in route.open {
                            keep = keep.max(pending_open_len(&buf, tag));
                        }
                    }
                    let ready = buf.len().saturating_sub(keep);
                    if ready > 0 {
                        if route.stream {
                            out.push(Piece::Inner(route.key, buf[..ready].to_string()));
                        } else {
                            body.push_str(&buf[..ready]);
                        }
                    }
                    self.held = buf[ready..].to_string();
                    self.inside = Some((at, depth, body));
                    return;
                }
                None => {
                    // Earliest complete opening tag (name, then attributes up to `>`), or stray close.
                    struct TagHit {
                        start: usize,
                        end: usize,
                        opened: Option<(usize, String)>,
                    }
                    let mut first: Option<TagHit> = None;
                    for (at, route) in self.routes.iter().enumerate() {
                        for tag in route.open {
                            if let Some((start, end, attrs)) = find_open_tag(&buf, tag) {
                                if first.as_ref().is_none_or(|f| start < f.start) {
                                    first = Some(TagHit { start, end, opened: Some((at, attrs)) });
                                }
                            }
                        }
                        if route.swallow_stray_close {
                            for tag in route.close {
                                if let Some(start) = buf.find(tag) {
                                    if first.as_ref().is_none_or(|f| start < f.start) {
                                        first = Some(TagHit {
                                            start,
                                            end: start + tag.len(),
                                            opened: None,
                                        });
                                    }
                                }
                            }
                        }
                    }
                    if let Some(hit) = first {
                        if hit.start > 0 {
                            out.push(Piece::Text(buf[..hit.start].to_string()));
                        }
                        if let Some((at, attrs)) = hit.opened {
                            out.push(Piece::Open(self.routes[at].key, attrs));
                            self.inside = Some((at, 1, String::new()));
                        }
                        buf.drain(..hit.end);
                        continue;
                    }
                    // Hold back anything that could still become a tag: a partial name, or a
                    // whole name still waiting for its `>`.
                    let mut keep = 0;
                    for route in self.routes {
                        for tag in route.open {
                            keep = keep.max(pending_open_len(&buf, tag));
                        }
                        if route.swallow_stray_close {
                            for tag in route.close {
                                keep = keep.max(partial_suffix(&buf, tag));
                            }
                        }
                    }
                    let ready = buf.len().saturating_sub(keep);
                    if ready > 0 {
                        out.push(Piece::Text(buf[..ready].to_string()));
                    }
                    self.held = buf[ready..].to_string();
                    return;
                }
            }
        }
    }

    /// The stream ended: flush trailing plain text, or signal an unclosed block without leaking
    /// raw tag text into chat.
    pub fn finish(mut self, out: &mut Vec<Piece<K>>) {
        let rest = std::mem::take(&mut self.held);
        match self.inside.take() {
            Some((at, _, mut body)) => {
                let route = &self.routes[at];
                if route.stream {
                    let is_partial_close = !rest.is_empty()
                        && route
                            .close
                            .iter()
                            .any(|tag| partial_suffix(&rest, tag) == rest.len());
                    if !rest.is_empty() && !is_partial_close {
                        out.push(Piece::Inner(route.key, rest));
                    }
                    out.push(Piece::Unclosed(route.key, String::new()));
                } else {
                    body.push_str(&rest);
                    out.push(Piece::Unclosed(route.key, body));
                }
            }
            None if !rest.is_empty() => {
                // Drop incomplete trailing tag fragments for streamed routes (e.g. `<stag`,
                // `<stage id="x"`, `</sta`, `<thi`) while preserving short prose/math tails
                // like `a <`, `c <d`, `a <e`, `r <s`, or `<di`.
                let is_partial_tag = rest.len() >= 3
                    && self.routes.iter().filter(|r| r.stream).any(|route| {
                        route.open.iter().any(|tag| pending_open_len(&rest, tag) == rest.len())
                            || (route.swallow_stray_close
                                && route
                                    .close
                                    .iter()
                                    .any(|tag| partial_suffix(&rest, tag) == rest.len()))
                    });
                if !is_partial_tag {
                    out.push(Piece::Text(rest));
                }
            }
            None => {}
        }
    }
}

/// Zero-latency streaming deduplicator for identical consecutive `<stage>` blocks in one turn.
///
/// Block 1 streams immediately. If block 2 opens with only whitespace since block 1 closed,
/// chunks are held only while they remain a prefix of block 1; the instant block 2 diverges,
/// buffered text flushes and streams live. If block 2 closes equal to block 1, it is dropped.
#[derive(Debug, Default)]
pub struct StageBlockDeduper {
    prev_block: Option<String>,
    only_ws_since_prev: bool,
    comparing: bool,
    current: String,
}

impl StageBlockDeduper {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record visible prose emitted outside `<stage>` so intentionally repeated blocks separated
    /// by explanation text are not collapsed.
    pub fn note_text(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.only_ws_since_prev = false;
        }
    }

    pub fn open(&mut self) {
        self.current.clear();
        self.comparing = self.only_ws_since_prev && self.prev_block.is_some();
    }

    pub fn push(&mut self, chunk: &str, mut emit: impl FnMut(&str)) {
        if chunk.is_empty() {
            return;
        }
        self.current.push_str(chunk);
        if !self.comparing {
            emit(chunk);
            return;
        }
        let prev = self.prev_block.as_deref().unwrap_or("").trim();
        let cur_trimmed = self.current.trim_start();
        if prev.starts_with(cur_trimmed.trim_end()) {
            return;
        }
        self.comparing = false;
        emit(&self.current);
    }

    /// Close the current block. Returns `true` when the block was an exact consecutive duplicate
    /// and was suppressed.
    pub fn close(&mut self, mut emit: impl FnMut(&str)) -> bool {
        let raw = std::mem::take(&mut self.current);
        let trimmed = raw.trim();
        if self.comparing {
            self.comparing = false;
            let prev = self.prev_block.as_deref().unwrap_or("").trim();
            if trimmed == prev {
                self.only_ws_since_prev = true;
                return true;
            }
            if !raw.is_empty() {
                emit(&raw);
            }
        }
        if !trimmed.is_empty() {
            self.prev_block = Some(trimmed.to_string());
            self.only_ws_since_prev = true;
        }
        false
    }

    /// Stream ended or cancelled mid-block. Suppresses an in-flight exact prefix of the previous
    /// consecutive block so partial duplicates never re-emit.
    pub fn finish_unclosed(&mut self) -> bool {
        let raw = std::mem::take(&mut self.current);
        let was_dup_prefix = self.comparing;
        self.comparing = false;
        if !was_dup_prefix && !raw.trim().is_empty() {
            self.prev_block = Some(raw.trim().to_string());
            self.only_ws_since_prev = true;
        }
        was_dup_prefix
    }
}
