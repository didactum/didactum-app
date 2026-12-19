//! Self-contained MCP Apps resource view (`ui://didactum/stage/live`).
//!
//! Produces a standalone HTML5 shell with inline CSS and a tiny zero-dependency Stage delta
//! micro-player. Strictly ZERO external `http://` or `https://` URLs anywhere in the output.

use stage::page::{escape_script, shell, transcript, Shell};
use stage::{Op, Session, IR_VERSION};

pub const LIVE_STAGE_URI: &str = "ui://didactum/stage/live";

const STAGE_CSS: &str = r#"
:root{color-scheme:dark light;--bg:#0f1419;--panel:#182028;--node:#22303e;--stroke:#5b7896;--hi:#f5b74f;--fg:#e8eef5;--muted:#90a4b8;--accent:#6ea8fe}
@media(prefers-color-scheme:light){:root{--bg:#f6f8fa;--panel:#ffffff;--node:#edf3f9;--stroke:#5b7896;--hi:#d97706;--fg:#111827;--muted:#4b5563;--accent:#2563eb}}
*{box-sizing:border-box}
html,body{height:100%;margin:0;background:var(--bg);color:var(--fg);font:14px/1.45 system-ui,-apple-system,sans-serif}
didactum-stage{display:grid;grid-template-rows:auto 1fr auto;height:100%;gap:8px;padding:12px}
#stage-hud{display:flex;align-items:center;justify-content:space-between;padding:8px 12px;border-radius:10px;background:var(--panel);border:1px solid color-mix(in srgb,var(--stroke) 35%,transparent)}
#stage-title{font-weight:600;margin:0;font-size:15px}
#stage-meta{color:var(--muted);font-size:12px}
#stage-canvas-wrap{display:flex;align-items:center;justify-content:center;border-radius:12px;background:var(--panel);border:1px solid color-mix(in srgb,var(--stroke) 35%,transparent);overflow:hidden;min-height:280px}
#stage-svg{width:100%;height:100%;max-height:76vh;display:block}
#stage-caption{padding:8px 12px;border-radius:10px;background:var(--panel);color:var(--muted);min-height:36px;font-size:13px}
"#;

/// Compact inline micro-player. Uses `svg.namespaceURI` so zero `http://` or `https://` strings
/// appear anywhere in the HTML document.
const STAGE_PLAYER_JS: &str = r#"
(function(){
  const host = document.querySelector('didactum-stage');
  const svg = document.getElementById('stage-svg');
  const titleEl = document.getElementById('stage-title');
  const metaEl = document.getElementById('stage-meta');
  const captionEl = document.getElementById('stage-caption');
  if (!host || !svg) return;
  const ns = svg.namespaceURI;
  const state = { title: 'Didactum Stage', beats: 0, frames: new Map(), pos: new Map(), marks: new Set(), revealed: new Set(), captions: [] };

  function el(tag, attrs, text){
    const n = document.createElementNS(ns, tag);
    for (const [k, v] of Object.entries(attrs || {})) n.setAttribute(k, String(v));
    if (text != null) n.textContent = String(text);
    return n;
  }

  function resolvePos(id, place, idx){
    if (state.pos.has(id)) return state.pos.get(id);
    let p = { x: 180 + (idx % 4) * 210, y: 180 + Math.floor(idx / 4) * 150 };
    if (place && place.at === 'local') {
      p = { x: Number(place.x) || 500, y: Number(place.y) || 500 };
    } else if (place && place.at === 'rel' && state.pos.has(place.of)) {
      const a = state.pos.get(place.of);
      const dx = place.rel === 'right-of' ? 210 : place.rel === 'left-of' ? -210 : 0;
      const dy = place.rel === 'below' ? 140 : place.rel === 'above' ? -140 : 0;
      p = { x: a.x + dx, y: a.y + dy };
    }
    state.pos.set(id, p);
    return p;
  }

  function applyDelta(delta){
    if (!delta || !Array.isArray(delta.ops)) return;
    const frame = delta.frame || '';
    if (!state.frames.has(frame)) state.frames.set(frame, []);
    const list = state.frames.get(frame);
    for (const op of delta.ops) {
      if (op.op === 'clear') { list.length = 0; continue; }
      if (op.op === 'drop') {
        const idx = list.findIndex(o => o.id === op.id);
        if (idx >= 0) list.splice(idx, 1);
        continue;
      }
      if (op.op === 'scene') { state.title = op.title || state.title; continue; }
      if (op.op === 'beat' || op.op === 'gate') { state.beats = Math.max(state.beats, op.n || 0); continue; }
      if (op.op === 'say') { state.captions.push(op.text || ''); continue; }
      if (op.op === 'mark') {
        if (op.mark === 'reveal') state.revealed.add(op.target);
        if (!op.hidden || state.revealed.has(op.target)) state.marks.add(op.target);
        continue;
      }
      if (op.id) {
        const idx = list.findIndex(o => o.id === op.id);
        if (idx >= 0) list[idx] = op; else list.push(op);
      } else {
        list.push(op);
      }
    }
  }

  function render(){
    titleEl.textContent = state.title;
    metaEl.textContent = state.beats > 0 ? ('beats: ' + state.beats) : 'live';
    captionEl.textContent = state.captions.length ? state.captions[state.captions.length - 1] : '';
    while (svg.firstChild) svg.removeChild(svg.firstChild);
    const ops = [];
    for (const list of state.frames.values()) ops.push(...list);
    let idx = 0;
    for (const op of ops) {
      if (op.op === 'put' || op.op === 'text' || op.op === 'handle') {
        resolvePos(op.id, op.place, idx++);
      }
    }
    for (const op of ops) {
      if (op.op === 'link') {
        const a = state.pos.get(op.from), b = state.pos.get(op.to);
        if (a && b) {
          svg.appendChild(el('line', { x1: a.x, y1: a.y, x2: b.x, y2: b.y, stroke: 'var(--accent)', 'stroke-width': 3 }));
          if (op.label) {
            svg.appendChild(el('text', { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 - 8, fill: 'var(--muted)', 'font-size': 16, 'text-anchor': 'middle' }, op.label));
          }
        }
      }
    }
    for (const op of ops) {
      if (op.op === 'put' || op.op === 'text' || op.op === 'handle') {
        const p = state.pos.get(op.id);
        const hi = state.marks.has(op.id);
        const w = 150, h = 64;
        svg.appendChild(el('rect', {
          x: p.x - w / 2, y: p.y - h / 2, width: w, height: h, rx: 10,
          fill: 'var(--node)', stroke: hi ? 'var(--hi)' : 'var(--stroke)', 'stroke-width': hi ? 3.5 : 2
        }));
        const label = op.op === 'text' ? op.text : (op.label || op.id);
        svg.appendChild(el('text', {
          x: p.x, y: p.y + 5, fill: 'var(--fg)', 'font-size': 17, 'text-anchor': 'middle'
        }, label));
      }
    }
  }

  const logScript = host.querySelector('script[type="application/json"]');
  if (logScript) {
    try {
      const deltas = JSON.parse(logScript.textContent || '[]');
      if (Array.isArray(deltas)) deltas.forEach(applyDelta);
    } catch (_) {}
  }
  render();

  window.addEventListener('message', function(ev){
    const msg = ev && ev.data;
    if (!msg || typeof msg !== 'object') return;
    if (msg.type === 'stage_ops' && msg.delta) {
      applyDelta(msg.delta);
      render();
    } else if (msg.method === 'ui/notifications/tool-result' && msg.params && Array.isArray(msg.params.deltas)) {
      msg.params.deltas.forEach(applyDelta);
      render();
    }
  });
})();
"#;

/// Renders the self-contained Stage HTML shell for `ui://didactum/stage/live`.
/// When `session` is `Some`, embeds its source script, delta log, and leak-free transcript.
/// When `session` is `None`, returns a ready empty live Stage shell.
pub fn render_live_html(session: Option<&Session>) -> String {
    let title = session
        .and_then(|s| {
            s.scene().iter().rev().find_map(|(_, op)| match op {
                Op::Scene { title } if !title.trim().is_empty() => Some(title.as_str()),
                _ => None,
            })
        })
        .unwrap_or("Didactum Live Stage");

    let source = session.map(Session::source).unwrap_or("");
    let ops_json = session
        .map(|s| serde_json::to_string(s.log()).unwrap_or_else(|_| "[]".into()))
        .unwrap_or_else(|| "[]".into());
    let noscript_body = session
        .map(|s| transcript(s.scene()))
        .unwrap_or_else(|| "<p>Didactum Stage ready.</p>\n".into());

    let body = format!(
        "<didactum-stage data-ir=\"{IR_VERSION}\">\n\
         <header id=\"stage-hud\"><h1 id=\"stage-title\">{}</h1><span id=\"stage-meta\">live</span></header>\n\
         <main id=\"stage-canvas-wrap\"><svg id=\"stage-svg\" viewBox=\"0 0 1000 1000\" role=\"img\" aria-label=\"Didactum Stage\"></svg></main>\n\
         <footer id=\"stage-caption\"></footer>\n\
         <script type=\"text/x-didactum-stage\">\n{}</script>\n\
         <script type=\"application/json\">{}</script>\n\
         <noscript>\n{}</noscript>\n\
         <script>{}</script>\n\
         </didactum-stage>",
        stage::page::escape_html(title),
        escape_script(source),
        escape_script(&ops_json),
        noscript_body,
        escape_script(STAGE_PLAYER_JS),
    );

    shell(&Shell {
        title,
        lang: "en",
        dir: "ltr",
        css: STAGE_CSS,
        body: &body,
    })
}
