//! Bundled offline starter lessons: a populated library on first launch, no model required.

use protocol::types::{Difficulty, ExplainerKind, LinkRelation};
use serde_json::json;

use crate::db::DidactumDb;
use crate::error::DbError;
use crate::explainers::CreateExplainerInput;
use crate::sm2::NewFlashcard;

/// Settings key that records the seed ran, so a deleted starter is never brought back.
pub const STARTER_SEEDED_KEY: &str = "starter_seeded";
/// Settings key holding the revision of the starter pages this library has.
pub const STARTER_REVISION_KEY: &str = "starter_revision";
const STARTER_REVISION: u64 = 3;
/// Version note on a page as bundled: a lesson still on it has not been edited.
const STARTER_NOTE: &str = "Bundled starter";
/// Slug of the lesson first-run onboarding opens.
pub const FLAGSHIP_STARTER_SLUG: &str = "waves-and-superposition";

const WAVES_SLUG: &str = FLAGSHIP_STARTER_SLUG;
const SLOPE_SLUG: &str = "slope-and-derivatives";
const ATOMS_SLUG: &str = "balancing-chemical-equations";
const BINARY_SLUG: &str = "binary-and-logic-arcade";
const PRINTING_SLUG: &str = "printing-press-revolution";
const RHETORIC_SLUG: &str = "rhetoric-and-argument";

const WAVES_HTML: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Waves and Superposition</title></head><body>
<h1>Waves and Superposition</h1>
<p>Two waves that meet add up point by point. Drag the sliders and watch the sum.</p>
<didactum-plot data-fn="a*sin(k*x)+b*sin(m*x)" data-params='{"a":{"min":0,"max":3,"value":1},"k":{"min":0.5,"max":4,"value":1},"b":{"min":0,"max":3,"value":1},"m":{"min":0.5,"max":4,"value":1.2}}' data-xmin="-12" data-xmax="12"></didactum-plot>
<p>Set both frequencies equal and the peaks line up: the sum doubles. Shift one by a little and the sum swells and fades in beats.</p>
<didactum-lab type="physics" data-concept="superposition"><script type="application/json">{"title":"Two waves, one shift","params":{"a":{"min":0,"max":3,"value":2,"label":"First amplitude"},"b":{"min":0,"max":3,"value":2,"label":"Second amplitude"},"p":{"min":0,"max":6.2832,"value":0,"label":"Shift"}},"x":"t","y":"a*sin(t)+b*sin(t+p)","duration":"12.566","view":[0,12.566,-6,6],"sabotage":[{"part":"y","with":"a*sin(t)-b*sin(t+p)","why":"Overlapping waves add their displacements."}]}</script></didactum-lab>
<didactum-solve data-answer="1" data-concept="destructive interference" data-hint="Opposite displacements subtract."><p>A wave of amplitude 3 meets a wave of amplitude 2, crest to trough. What is the amplitude of the sum?</p></didactum-solve>
<didactum-quiz><script type="application/json">[{"q":"Two equal waves line up crest to crest. What happens to the amplitude?","options":["It doubles","It cancels","It stays the same"],"answer":0,"explanation":"Aligned crests add, so the amplitudes add.","concept":"constructive interference"},{"q":"Which pair of waves cancels completely?","options":["Equal amplitude, crest meets trough","Equal amplitude, crest meets crest","Different frequencies"],"answer":0,"explanation":"Opposite displacements sum to zero at every point.","concept":"destructive interference"},{"q":"Two nearby frequencies are added. What do you hear or see?","options":["Beats","A single steady tone","Silence"],"answer":0,"explanation":"The sum swells and fades at the difference of the two frequencies.","concept":"beats"}]</script></didactum-quiz>
</body></html>"#;

const SLOPE_HTML: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Slope and Derivatives</title></head><body>
<h1>Slope and Derivatives</h1>
<p>The derivative is the slope of a curve at one point. Build it from slopes over shrinking gaps.</p>
<didactum-stepper>
<section data-title="Pick a curve">Take f(x) = x^2. At x = 3 the curve sits at height 9.</section>
<section data-title="Slope over a gap">Step ahead by h = 1: f(4) = 16, so the slope across the gap is (16 - 9) / 1 = 7.</section>
<section data-title="Shrink the gap">With h = 0.1 the slope is (3.1^2 - 9) / 0.1 = 6.1. With h = 0.01 it is 6.01.</section>
<section data-title="Read the limit">The slopes settle at 6. In general (x + h)^2 - x^2 over h is 2x + h, which tends to 2x.</section>
</didactum-stepper>
<p>Compare the curve with its slope. The slope of x^2 is a straight line through the origin.</p>
<didactum-plot data-fn="a*x^2" data-params='{"a":{"min":-2,"max":2,"value":1}}' data-xmin="-4" data-xmax="4"></didactum-plot>
<didactum-solve data-answer="10" data-concept="power rule" data-hint="The derivative of x^2 is 2x."><p>What is the slope of f(x) = x^2 at x = 5?</p></didactum-solve>
<didactum-scratchpad data-label="Working" data-prompt="Where does my working for the slope of x^2 go wrong?"></didactum-scratchpad>
<didactum-quiz><script type="application/json">[{"q":"What is the derivative of x^2?","options":["2x","x","x^3"],"answer":0,"explanation":"The slope across a gap h is 2x + h, which tends to 2x.","concept":"power rule"},{"q":"The slope of f(x) = x^2 at x = 0 is...","options":["0","1","2"],"answer":0,"explanation":"2x at x = 0 is 0: the curve is flat at the bottom.","concept":"slope at a point"},{"q":"As the gap h shrinks, the slope across it approaches...","options":["The slope at the point","Zero","Infinity"],"answer":0,"explanation":"That limit is the definition of the derivative.","concept":"limit"}]</script></didactum-quiz>
</body></html>"#;

const ATOMS_HTML: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Balancing Chemical Equations</title></head><body>
<h1>Balancing Chemical Equations</h1>
<p>Atoms are never made or lost. Both sides of an arrow hold the same count of each element.</p>
<didactum-lab type="reaction" data-concept="balancing"><script type="application/json">{"reactants":["H2","O2"],"products":["H2O"],"available":{"H2":6,"O2":2},"sabotage":[{"part":"H2O","with":"H2O2","why":"Water has one oxygen atom."}]}</script></didactum-lab>
<didactum-stepper>
<section data-title="Count each side">H2 + O2 gives H2O. Left: 2 H and 2 O. Right: 2 H and 1 O.</section>
<section data-title="Fix the odd element">Oxygen is short on the right. Use 2 H2O: now 4 H and 2 O on the right.</section>
<section data-title="Rebalance the rest">Hydrogen is short on the left. Use 2 H2. Both sides hold 4 H and 2 O.</section>
</didactum-stepper>
<didactum-quiz><script type="application/json">[{"q":"Which coefficients balance H2 + O2 -> H2O?","options":["2, 1, 2","1, 1, 1","2, 2, 1"],"answer":0,"explanation":"2 H2 + O2 -> 2 H2O holds 4 H and 2 O on each side.","concept":"balancing"},{"q":"Changing a subscript, such as H2O to H2O2, balances an equation.","options":["False: it changes the substance","True: it adds atoms"],"answer":0,"explanation":"Only coefficients change the amount; subscripts change what the substance is.","concept":"coefficients"},{"q":"Atoms on the left of a balanced equation compared with the right:","options":["Equal in every element","More on the left","More on the right"],"answer":0,"explanation":"Mass is conserved in a chemical reaction.","concept":"conservation of mass"}]</script></didactum-quiz>
</body></html>"#;

const BINARY_HTML: &str = r##"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Binary &amp; Logic Arcade</title></head><body>
<h1>Binary &amp; Logic Arcade</h1>
<p>Computers store every number and decision in 4-bit words. Toggle bits <code>8 · 4 · 2 · 1</code> to zap incoming targets before they reach the bus.</p>
<section class="dk-wide dk-lab dk-game">
<div class="dk-game-hud">
<span class="dk-stat">Score <b id="g-score">0</b></span>
<span class="dk-stat">Wave <b id="g-wave">1</b>/3</span>
<span class="dk-stat">Lives <b id="g-lives">3</b></span>
<span class="dk-stat">Streak <b id="g-streak">0</b></span>
<span id="g-diag" class="dk-stat" hidden></span>
<button type="button" id="g-fire" class="dk-button">Fire (Space)</button>
<button type="button" id="g-mute" class="dk-button dk-quiet">Mute</button>
<button type="button" id="g-restart" class="dk-button dk-quiet">Restart</button>
</div>
<canvas id="g-canvas" class="dk-canvas" tabindex="0" aria-label="Binary and Logic Arcade"></canvas>
<p class="dk-caption">Keys <b>1–4</b> or tap bit pads (8, 4, 2, 1). <b>Space</b> fires · <b>R</b> restarts.</p>
</section>
<didactum-quiz><script type="application/json">[{"q":"What decimal number does 4-bit binary 1011 represent?","options":["11 (8 + 2 + 1)","13 (8 + 4 + 1)","9 (8 + 1)"],"answer":0,"explanation":"Bits from left to right stand for 8, 4, 2, 1: 8 + 0 + 2 + 1 = 11.","concept":"binary place values"},{"q":"What is 1010 AND 1100?","options":["1000","1110","0110"],"answer":0,"explanation":"Bitwise AND outputs 1 only where both input bits are 1 (the 8s column).","concept":"bitwise and"},{"q":"What does shifting 0011 left by one bit (0011 << 1) produce?","options":["0110 (6)","0001 (1)","1100 (12)"],"answer":0,"explanation":"Shifting left by one place doubles the value: 3 becomes 6.","concept":"bit shift"}]</script></didactum-quiz>
<script>
(() => {
  const cv = document.getElementById('g-canvas');
  const ctx = cv.getContext('2d');
  if (!ctx) return;
  const elScore = document.getElementById('g-score');
  const elWave = document.getElementById('g-wave');
  const elLives = document.getElementById('g-lives');
  const elStreak = document.getElementById('g-streak');
  const elDiag = document.getElementById('g-diag');
  const btnFire = document.getElementById('g-fire');
  const btnMute = document.getElementById('g-mute');
  const btnRestart = document.getElementById('g-restart');

  const WEIGHTS = [8, 4, 2, 1];
  const bin4 = (n) => (n & 15).toString(2).padStart(4, '0');
  const tok = () => {
    const cs = getComputedStyle(document.documentElement);
    const get = (k, d) => cs.getPropertyValue(k).trim() || d;
    return {
      bg: get('--dk-bg', '#15251f'),
      surface: get('--dk-surface', '#1d312a'),
      fg: get('--dk-fg', '#f5f1e8'),
      muted: get('--dk-muted', '#bcc7bd'),
      accent: get('--dk-accent', '#f7d16c'),
      onAccent: get('--dk-on-accent', '#15251f'),
      good: get('--dk-good', '#9bd9a4'),
      bad: get('--dk-bad', '#f7b3a2'),
      line: get('--dk-line', '#3a4f46'),
    };
  };

  let ac = null, muted = false;
  const beep = (freq, dur, type = 'triangle') => {
    if (muted) return;
    try {
      ac = ac || new (window.AudioContext || window.webkitAudioContext)();
      if (ac.state === 'suspended') ac.resume();
      const o = ac.createOscillator(), g = ac.createGain();
      o.type = type; o.frequency.value = freq;
      g.gain.setValueAtTime(0.08, ac.currentTime);
      g.gain.exponentialRampToValueAtTime(0.001, ac.currentTime + dur);
      o.connect(g); g.connect(ac.destination);
      o.start(); o.stop(ac.currentTime + dur);
    } catch {}
  };

  let w = 640, h = 340, dpr = 1;
  const size = () => {
    const pw = cv.parentElement ? cv.parentElement.clientWidth - 24 : 640;
    w = Math.max(320, Math.round(pw));
    h = Math.round(Math.min(420, Math.max(280, w * 0.5)));
    dpr = Math.min(window.devicePixelRatio || 1, 2);
    cv.width = Math.round(w * dpr);
    cv.height = Math.round(h * dpr);
    cv.style.height = h + 'px';
  };
  if (typeof ResizeObserver === 'function') new ResizeObserver(size).observe(cv.parentElement || cv);
  size();

  const makeWave = (wv) => {
    if (wv === 1) {
      return [5, 10, 12, 7].map((val) => ({
        label: 'Decimal ' + val,
        ans: val,
        why: val + ' = ' + WEIGHTS.filter((p) => val & p).join(' + ') + ' -> ' + bin4(val),
      }));
    }
    if (wv === 2) {
      return [
        { a: 10, op: 'AND', b: 12, ans: 8, why: '1010 AND 1100 = 1000 (both bits 1)' },
        { a: 5, op: 'OR', b: 3, ans: 7, why: '0101 OR 0011 = 0111 (either bit 1)' },
        { a: 12, op: 'XOR', b: 10, ans: 6, why: '1100 XOR 1010 = 0110 (bits differ)' },
        { a: 14, op: 'AND', b: 5, ans: 4, why: '1110 AND 0101 = 0100 (only 4s bit matches)' },
      ].map((q) => ({ label: bin4(q.a) + ' ' + q.op + ' ' + bin4(q.b), ans: q.ans, why: q.why }));
    }
    return [
      { a: 3, sh: '<< 1', ans: 6, why: '0011 << 1 = 0110 (3 x 2 = 6)' },
      { a: 12, sh: '>> 2', ans: 3, why: '1100 >> 2 = 0011 (12 / 4 = 3)' },
      { a: 5, sh: '<< 1', ans: 10, why: '0101 << 1 = 1010 (5 x 2 = 10)' },
      { a: 14, sh: '>> 1', ans: 7, why: '1110 >> 1 = 0111 (14 / 2 = 7)' },
    ].map((q) => ({ label: bin4(q.a) + ' ' + q.sh, ans: q.ans, why: q.why }));
  };

  let bits = [0, 0, 0, 0], score = 0, wave = 1, lives = 3, streak = 0;
  let queue = [], target = null, ty = 52, flash = 0, note = '', noteTimer = 0, state = 'play';
  let particles = [];

  const val = () => bits[0] * 8 + bits[1] * 4 + bits[2] * 2 + bits[3];
  const syncHud = () => {
    elScore.textContent = String(score);
    elWave.textContent = String(wave);
    elLives.textContent = String(lives);
    elStreak.textContent = String(streak);
    if (note && noteTimer > 0) {
      elDiag.textContent = note;
      elDiag.hidden = false;
    } else {
      elDiag.hidden = true;
    }
  };
  const spawn = () => {
    if (!queue.length) {
      if (wave < 3) {
        wave++;
        queue = makeWave(wave);
        window.Didactum?.reportProgress?.({ kind: 'step_complete', step: wave - 1, total: 3 })?.catch?.(() => {});
      } else {
        state = 'won';
        window.Didactum?.reportProgress?.({ kind: 'step_complete', step: 3, total: 3 })?.catch?.(() => {});
        beep(660, 0.2);
        target = null;
        syncHud();
        return;
      }
    }
    target = queue.shift();
    ty = 48;
    syncHud();
  };
  const reset = () => {
    bits = [0, 0, 0, 0]; score = 0; wave = 1; lives = 3; streak = 0;
    queue = makeWave(1); particles = []; flash = 0; note = ''; noteTimer = 0; state = 'play';
    spawn();
  };
  const burst = (x, y, color) => {
    for (let i = 0; i < 14; i++) {
      const ang = (Math.PI * 2 * i) / 14;
      particles.push({ x, y, vx: Math.cos(ang) * 90, vy: Math.sin(ang) * 90, life: 0.45, color });
    }
  };
  const miss = (why) => {
    lives--; streak = 0; flash = 0.28; note = why; noteTimer = 3.5;
    beep(170, 0.18, 'sawtooth');
    if (lives <= 0) { state = 'lost'; target = null; }
    else spawn();
    syncHud();
  };
  const fire = () => {
    if (state !== 'play' || !target) return;
    const got = val();
    if (got === target.ans) {
      streak++;
      score += 100 + streak * 25;
      note = 'Hit: ' + bin4(got) + ' = ' + got;
      noteTimer = 1.6;
      burst(w / 2, ty, tok().good);
      beep(520 + streak * 30, 0.12);
      spawn();
    } else {
      miss(target.why + ' (got ' + bin4(got) + ')');
    }
    syncHud();
  };
  const toggleBit = (i) => {
    if (state !== 'play') return;
    bits[i] = bits[i] ? 0 : 1;
    beep(bits[i] ? 420 : 300, 0.05);
  };

  btnFire.addEventListener('click', fire);
  btnRestart.addEventListener('click', reset);
  btnMute.addEventListener('click', () => {
    muted = !muted;
    btnMute.textContent = muted ? 'Unmute' : 'Mute';
  });

  const padRects = () => {
    const padW = Math.min(82, Math.floor((w - 80) / 4));
    const gap = 12;
    const totalW = padW * 4 + gap * 3;
    const x0 = (w - totalW) / 2;
    const y0 = h - 78;
    return [0, 1, 2, 3].map((i) => ({ i, x: x0 + i * (padW + gap), y: y0, w: padW, h: 58 }));
  };

  cv.addEventListener('pointerdown', (e) => {
    const r = cv.getBoundingClientRect();
    const px = e.clientX - r.left, py = e.clientY - r.top;
    if (state !== 'play') { reset(); return; }
    const hitPad = padRects().find((p) => px >= p.x && px <= p.x + p.w && py >= p.y && py <= p.y + p.h);
    if (hitPad) toggleBit(hitPad.i);
    else if (py < h - 90) fire();
  });

  cv.addEventListener('keydown', (e) => {
    const k = e.key.toLowerCase();
    if (k === 'r') { e.preventDefault(); reset(); return; }
    if (state !== 'play') {
      if (k === ' ' || k === 'enter') { e.preventDefault(); reset(); }
      return;
    }
    if (k >= '1' && k <= '4') { e.preventDefault(); toggleBit(Number(k) - 1); }
    else if (k === ' ' || k === 'enter') { e.preventDefault(); fire(); }
  });

  let last = performance.now();
  const loop = (now) => {
    const dt = Math.min((now - last) / 1000, 0.05);
    last = now;
    if (!document.hidden && state === 'play' && target) {
      ty += (24 + wave * 9) * dt;
      if (ty >= h - 102) miss(target.why);
    }
    if (flash > 0) flash = Math.max(0, flash - dt);
    if (noteTimer > 0) {
      noteTimer = Math.max(0, noteTimer - dt);
      if (noteTimer === 0) syncHud();
    }
    particles = particles.filter((p) => { p.x += p.vx * dt; p.y += p.vy * dt; p.life -= dt; return p.life > 0; });

    const c = tok();
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.fillStyle = c.bg;
    ctx.fillRect(0, 0, w, h);
    if (flash > 0) {
      ctx.fillStyle = c.bad;
      ctx.globalAlpha = flash * 0.6;
      ctx.fillRect(0, 0, w, h);
      ctx.globalAlpha = 1;
    }
    ctx.strokeStyle = c.line;
    ctx.beginPath(); ctx.moveTo(20, h - 94); ctx.lineTo(w - 20, h - 94); ctx.stroke();

    if (target) {
      ctx.font = '700 20px ui-monospace, monospace';
      const tw = Math.max(190, ctx.measureText(target.label).width + 44);
      const bx = (w - tw) / 2;
      ctx.fillStyle = c.surface;
      ctx.strokeStyle = c.accent;
      ctx.lineWidth = 2;
      ctx.beginPath(); ctx.roundRect(bx, ty - 22, tw, 44, 10); ctx.fill(); ctx.stroke();
      ctx.fillStyle = c.fg;
      ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
      ctx.fillText(target.label, w / 2, ty);
    }

    for (const p of particles) {
      ctx.fillStyle = p.color;
      ctx.globalAlpha = Math.max(0, p.life * 2);
      ctx.beginPath(); ctx.arc(p.x, p.y, 4, 0, Math.PI * 2); ctx.fill();
      ctx.globalAlpha = 1;
    }

    const pads = padRects();
    pads.forEach((p, idx) => {
      const on = bits[idx] === 1;
      ctx.fillStyle = on ? c.accent : c.surface;
      ctx.strokeStyle = on ? c.accent : c.line;
      ctx.lineWidth = 2;
      ctx.beginPath(); ctx.roundRect(p.x, p.y, p.w, p.h, 8); ctx.fill(); ctx.stroke();
      ctx.fillStyle = on ? c.onAccent : c.fg;
      ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
      ctx.font = '700 22px ui-monospace, monospace';
      ctx.fillText(String(bits[idx]), p.x + p.w / 2, p.y + 22);
      ctx.font = '600 11px system-ui, sans-serif';
      ctx.fillStyle = on ? c.onAccent : c.muted;
      ctx.fillText(WEIGHTS[idx] + ' [' + (idx + 1) + ']', p.x + p.w / 2, p.y + 44);
    });

    ctx.fillStyle = c.muted;
    ctx.font = '600 13px ui-monospace, monospace';
    ctx.textAlign = 'right'; ctx.textBaseline = 'bottom';
    ctx.fillText('Bus: ' + bin4(val()) + ' (' + val() + ')', w - 24, h - 100);

    if (state !== 'play') {
      ctx.fillStyle = c.surface;
      ctx.strokeStyle = state === 'won' ? c.good : c.bad;
      ctx.lineWidth = 2;
      const bw = Math.min(340, w - 40), bh = 112;
      const bx = (w - bw) / 2, by = (h - bh) / 2 - 20;
      ctx.beginPath(); ctx.roundRect(bx, by, bw, bh, 12); ctx.fill(); ctx.stroke();
      ctx.fillStyle = c.fg;
      ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
      ctx.font = '700 22px system-ui, sans-serif';
      ctx.fillText(state === 'won' ? 'All 3 Waves Cleared!' : 'Bus Overloaded', w / 2, by + 34);
      ctx.fillStyle = c.muted;
      ctx.font = '500 15px system-ui, sans-serif';
      ctx.fillText('Score: ' + score + ' · Press R or Tap to Play Again', w / 2, by + 76);
    }
    requestAnimationFrame(loop);
  };
  reset();
  requestAnimationFrame(loop);
})();
</script>
</body></html>"##;

const PRINTING_HTML: &str = r#"<!doctype html><html lang="en" dir="ltr"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta name="color-scheme" content="dark light"><title>The Printing Press &amp; Information Revolutions</title><style>
  :root { color-scheme: dark light; }
  html, html body { height: 100%; }
  html body { max-width: none; margin: 0; padding: 0; background: var(--dk-bg, #15251f); }
  body > didactum-deck { height: 100vh; max-height: none; margin: 0; border-radius: 0; aspect-ratio: auto; }
</style></head><body>
<didactum-deck ratio="16:9" theme="chalk" data-title="The Printing Press &amp; Information Revolutions">
<didactum-slide data-slide-id="hook" data-title="One workshop, a continent of readers" data-layout="hero">
<header><p class="dk-eyebrow">History · c. 1450</p><h1>One workshop, a continent of readers</h1></header>
<div class="dk-body"><p>Copying one manuscript by hand took months. Movable metal type turned months into days — and made every copy identical.</p></div>
<aside data-notes><p>Picture a medieval university library where books were chained to desks because replacing one took half a year.</p><p>Use Right arrow, Space, or click to advance.</p></aside>
</didactum-slide>
<didactum-slide data-slide-id="mechanism" data-title="How movable type scaled" data-layout="diagram">
<header><h2>How movable type scaled</h2></header>
<figure class="dk-visual"><svg viewBox="0 0 640 420" role="img" aria-label="Three stages of movable type printing"><rect x="64" y="130" width="144" height="140" rx="12" fill="var(--dk-surface)" stroke="var(--dk-accent)" stroke-width="3"/><text x="136" y="192" text-anchor="middle" fill="var(--dk-fg)" font-size="22" font-weight="700">1. Cast</text><text x="136" y="226" text-anchor="middle" fill="var(--dk-muted)" font-size="20">Alloy letters</text><line data-build="1" x1="214" y1="200" x2="246" y2="200" stroke="var(--dk-accent)" stroke-width="3"/><g data-build="1"><rect x="250" y="130" width="144" height="140" rx="12" fill="var(--dk-surface)" stroke="var(--dk-fg)" stroke-width="3"/><text x="322" y="192" text-anchor="middle" fill="var(--dk-fg)" font-size="22" font-weight="700">2. Set</text><text x="322" y="226" text-anchor="middle" fill="var(--dk-muted)" font-size="20">Compose tray</text></g><line data-build="2" x1="400" y1="200" x2="432" y2="200" stroke="var(--dk-accent)" stroke-width="3"/><g data-build="2"><rect x="436" y="130" width="144" height="140" rx="12" fill="var(--dk-surface)" stroke="var(--dk-good)" stroke-width="3"/><text x="508" y="192" text-anchor="middle" fill="var(--dk-fg)" font-size="22" font-weight="700">3. Press</text><text x="508" y="226" text-anchor="middle" fill="var(--dk-muted)" font-size="20">Reuse type</text></g></svg></figure>
<div class="dk-body"><p>Durable letter punches were cast once, locked into frames, printed in hundreds, and sorted back into cases.</p></div>
<aside data-notes><p>Unlike woodblock carving for a whole page, alloy sorts survived thousands of impressions and rearranged into the next book.</p></aside>
</didactum-slide>
<didactum-slide data-slide-id="before-after" data-title="Manuscripts vs. printed editions" data-layout="compare">
<header><h2>Manuscripts vs. printed editions</h2></header>
<div class="dk-body"><p data-build="1"><strong>Scribal copying:</strong> months per book; each copy introduced new transcription drift and unique layouts.</p><p data-build="2"><strong>Printed editions:</strong> hundreds of matching copies; scholars cited exact page numbers and published shared errata.</p></div>
<aside data-notes><p>Standardized pagination meant astronomers and anatomists in different cities could check the exact same table or diagram.</p></aside>
</didactum-slide>
<didactum-slide data-slide-id="verification" data-title="Why verification sped up" data-layout="split">
<header><h2>Why verification sped up</h2></header>
<div class="dk-body"><ul class="dk-builds"><li data-build="1">Star charts and botanical drawings stayed exact across editions</li><li data-build="2">Vernacular pamphlets brought non-Latin readers into public debate</li><li data-build="3">Rival cities reprinted licensed and banned texts across borders</li></ul></div>
<figure class="dk-visual"><svg viewBox="0 0 640 420" role="img" aria-label="Presses spreading from one city to many"><circle cx="140" cy="210" r="42" fill="var(--dk-accent)"/><text x="140" y="216" text-anchor="middle" fill="var(--dk-on-accent)" font-size="20" font-weight="700">Mainz</text><g data-build="1"><line x1="184" y1="196" x2="356" y2="110" stroke="var(--dk-line)" stroke-width="3"/><circle cx="400" cy="100" r="34" fill="var(--dk-surface)" stroke="var(--dk-fg)" stroke-width="3"/><text x="400" y="107" text-anchor="middle" fill="var(--dk-fg)" font-size="20">Venice</text></g><g data-build="2"><line x1="184" y1="210" x2="356" y2="210" stroke="var(--dk-line)" stroke-width="3"/><circle cx="400" cy="210" r="34" fill="var(--dk-surface)" stroke="var(--dk-fg)" stroke-width="3"/><text x="400" y="217" text-anchor="middle" fill="var(--dk-fg)" font-size="20">Paris</text></g><g data-build="3"><line x1="184" y1="224" x2="356" y2="310" stroke="var(--dk-line)" stroke-width="3"/><circle cx="400" cy="320" r="34" fill="var(--dk-surface)" stroke="var(--dk-fg)" stroke-width="3"/><text x="400" y="327" text-anchor="middle" fill="var(--dk-fg)" font-size="20">Basel</text></g></svg></figure>
<aside data-notes><p>Within 50 years of 1450, printing presses operated in over 250 European cities. Press G for overview grid, N for notes.</p></aside>
</didactum-slide>
<didactum-slide data-slide-id="check" data-title="Check your grasp" data-layout="quiz">
<header><h2>Check your grasp</h2></header>
<didactum-quiz><script type="application/json">[{"q":"Why was Gutenberg's alloy movable type faster to iterate than carved woodblocks?","options":["Individual letters could be rearranged for new pages","Woodblocks could not hold ink","Paper did not exist before 1450"],"answer":0,"explanation":"Reusable cast letters eliminated re-carving an entire page block for each text.","concept":"movable type"},{"q":"How did identical printed editions directly accelerate science?","options":["Scholars across cities could verify exact figures and publish errata","Printers censored flawed hypotheses automatically","Books no longer needed peer review"],"answer":0,"explanation":"Matching pagination and diagrams let researchers build on and correct one shared record.","concept":"scientific verification"},{"q":"Why did printing in local vernaculars expand public debate?","options":["Readers outside Latin-educated elites could read and respond directly","Vernacular ink dried faster","Governments banned Latin books"],"answer":0,"explanation":"Everyday languages opened pamphlets, manuals, and civic arguments to broad urban audiences.","concept":"vernacular print"}]</script></didactum-quiz>
<aside data-notes><p>Review the flashcards for this deck in Review mode to lock in the dates and mechanisms.</p></aside>
</didactum-slide>
</didactum-deck>
</body></html>"#;

const RHETORIC_HTML: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Rhetoric &amp; Structured Argument</title></head><body>
<h1>Rhetoric &amp; Structured Argument</h1>
<p>A strong argument pairs credible reasoning with awareness of its audience. Switch lenses on the same proposal—extending campus library hours to midnight—to compare how each appeal works.</p>
<didactum-perspectives>
<section data-label="Logos (Evidence)">
<p><strong>Appeal to logic and evidence.</strong> Gate logs show 340 students enter between 8 PM and 10 PM during exam weeks, while night-shift staffing adds only two part-time desk hours.</p>
</section>
<section data-label="Ethos (Credibility)">
<p><strong>Appeal to trust and standing.</strong> A joint proposal signed by three peer-university library directors and the student senate demonstrates tested safety protocols and budget discipline.</p>
</section>
<section data-label="Pathos (Values)">
<p><strong>Appeal to lived stakes.</strong> Students sharing crowded apartments or working evening shifts need one quiet, well-lit table where they can finish lab reports without rushing before closing.</p>
</section>
</didactum-perspectives>
<h2>Build the argument in order</h2>
<p>Arrange these four moves into a persuasive arc from opening claim to resolution.</p>
<didactum-stepper data-mode="order">
<section data-title="1. Claim: Keep the main library open until midnight during term weeks"></section>
<section data-title="2. Evidence: Gate counts show peak study demand after 8 PM"></section>
<section data-title="3. Counterargument: Address staffing cost with student-worker shifts"></section>
<section data-title="4. Synthesis: Propose a one-term pilot measured by hourly attendance"></section>
</didactum-stepper>
<didactum-quiz><script type="application/json">[{"q":"Which rhetorical appeal relies on gate counts and budget data?","options":["Logos","Pathos","Ethos"],"answer":0,"explanation":"Logos builds persuasion from verifiable evidence and logical structure.","concept":"logos"},{"q":"Why include a counterargument inside a persuasive essay?","options":["To show you tested objections rather than ignoring them","To weaken your own thesis","To replace the need for evidence"],"answer":0,"explanation":"Addressing the strongest objection builds credibility and sharpens your synthesis.","concept":"counterargument"},{"q":"What makes a claim falsifiable rather than vague?","options":["Evidence could prove it right or wrong","Everyone already agrees with it","It uses emotional adjectives"],"answer":0,"explanation":"A testable claim names a specific outcome or condition that data can check.","concept":"falsifiable claim"}]</script></didactum-quiz>
</body></html>"#;

struct Starter {
    slug: &'static str,
    title: &'static str,
    summary: &'static str,
    subject: &'static str,
    topic: &'static str,
    tags: &'static [&'static str],
    difficulty: Difficulty,
    html: &'static str,
    cards: &'static [(&'static str, &'static str, &'static str)],
}

const STARTERS: [Starter; 6] = [
    Starter {
        slug: WAVES_SLUG,
        title: "Waves and Superposition",
        summary: "Add two waves with live sliders and see interference and beats.",
        subject: "Physics",
        topic: "Waves",
        tags: &["waves", "interference"],
        difficulty: Difficulty::Introductory,
        html: WAVES_HTML,
        cards: &[
            ("What is the superposition principle?", "Overlapping waves add their displacements point by point.", "Add, do not replace."),
            ("What does constructive interference do to amplitude?", "It adds the amplitudes: aligned crests make a larger wave.", "Crest meets crest."),
            ("What does destructive interference do?", "Crest meets trough and the displacements cancel.", "Opposite signs."),
            ("What are beats?", "A slow swell and fade heard when two nearby frequencies are added.", "Rate is the frequency difference."),
        ],
    },
    Starter {
        slug: SLOPE_SLUG,
        title: "Slope and Derivatives",
        summary: "Step from the slope over a gap to the slope at a point.",
        subject: "Mathematics",
        topic: "Calculus",
        tags: &["calculus", "derivative"],
        difficulty: Difficulty::Introductory,
        html: SLOPE_HTML,
        cards: &[
            ("What is a derivative?", "The slope of a curve at one point.", "Shrink the gap."),
            ("Derivative of x^2?", "2x", "Power rule: bring the exponent down."),
            ("Slope across a gap h for f(x)?", "(f(x + h) - f(x)) / h", "Rise over run."),
            ("Slope of f(x) = x^2 at x = 0?", "0: the curve is flat at its lowest point.", "Evaluate 2x."),
        ],
    },
    Starter {
        slug: ATOMS_SLUG,
        title: "Balancing Chemical Equations",
        summary: "Tune coefficients until atoms match on both sides.",
        subject: "Chemistry",
        topic: "Reactions",
        tags: &["chemistry", "conservation"],
        difficulty: Difficulty::Introductory,
        html: ATOMS_HTML,
        cards: &[
            ("Why must an equation balance?", "Atoms are conserved: none appear or vanish in a reaction.", "Conservation of mass."),
            ("What changes when you balance an equation?", "Only the coefficients in front of each formula.", "Never the subscripts."),
            ("Balance H2 + O2 -> H2O.", "2 H2 + O2 -> 2 H2O", "Fix oxygen first."),
            ("What does a subscript tell you?", "How many atoms of that element sit in one molecule.", "H2O has two H."),
        ],
    },
    Starter {
        slug: BINARY_SLUG,
        title: "Binary & Logic Arcade",
        summary: "Toggle 4-bit words, bitwise gates, and bit shifts in a three-wave arcade.",
        subject: "Computer Science",
        topic: "Binary & Logic",
        tags: &["computer-science", "binary", "game"],
        difficulty: Difficulty::Introductory,
        html: BINARY_HTML,
        cards: &[
            ("What decimal value is 4-bit binary 1010?", "10 (8 + 2)", "Place values from left to right are 8, 4, 2, 1."),
            ("When does a bitwise AND return 1?", "Only when both input bits are 1.", "Both conditions must hold."),
            ("When does a bitwise XOR return 1?", "When the two input bits differ (one 1, one 0).", "Exclusive OR."),
            ("What does shifting binary left by 1 (<< 1) do?", "Doubles the value as each bit moves up one power of two.", "Binary equivalent of x2."),
        ],
    },
    Starter {
        slug: PRINTING_SLUG,
        title: "The Printing Press & Information Revolutions",
        summary: "Step through an interactive 16:9 deck on movable type and scientific verification.",
        subject: "History",
        topic: "Early Modern Europe",
        tags: &["history", "humanities", "slideshow"],
        difficulty: Difficulty::Introductory,
        html: PRINTING_HTML,
        cards: &[
            ("Why did Gutenberg's metal type outpace woodblocks?", "Cast alloy letters could be rearranged for new pages instead of re-carving whole boards.", "Reuse individual sorts."),
            ("How did identical printed editions help early modern science?", "Scholars across cities could cite exact tables and figures and publish errata.", "One shared reference."),
            ("Why did vernacular printing matter?", "Readers outside Latin-educated elites could examine ideas and debate directly.", "Expanded readership."),
            ("Why did early print censorship often fail?", "Competing cities and states reprinted banned works across borders.", "Decentralized presses."),
        ],
    },
    Starter {
        slug: RHETORIC_SLUG,
        title: "Rhetoric & Structured Argument",
        summary: "Compare ethos, pathos, and logos on one claim and sequence a persuasive arc.",
        subject: "Humanities",
        topic: "Rhetoric",
        tags: &["humanities", "rhetoric", "writing"],
        difficulty: Difficulty::Introductory,
        html: RHETORIC_HTML,
        cards: &[
            ("What is Logos in rhetoric?", "Persuasion built on evidence, data, and logical inference.", "Think logic."),
            ("What is Ethos in rhetoric?", "Persuasion grounded in credibility, competence, and good faith.", "Earned trust."),
            ("What is Pathos in rhetoric?", "Persuasion that connects an argument to shared human stakes and values.", "Lived impact."),
            ("Why address a counterargument directly?", "It shows you tested objections and refines your claim instead of hiding flaws.", "Stronger synthesis."),
        ],
    },
];

impl DidactumDb {
    /// Brings starter pages the learner never edited up to the bundled revision. A page that
    /// cannot be stored is left as it was and tried again at the next launch.
    fn upgrade_starter_lessons(
        &self,
        persist: &mut impl FnMut(&str, i64, &str) -> Result<(), String>,
    ) -> Result<(), DbError> {
        let revision = self.get_setting(STARTER_REVISION_KEY)?.and_then(|v| v.as_u64());
        if revision >= Some(STARTER_REVISION) {
            return Ok(());
        }
        for s in &STARTERS {
            let Ok(lesson) = self.get_explainer(s.slug) else {
                continue;
            };
            let untouched = lesson.summary.current_version == 1
                && lesson.versions.iter().any(|v| v.note == STARTER_NOTE);
            if untouched {
                persist(&lesson.summary.id, 2, s.html)
                    .map_err(|e| DbError::InvalidInput(format!("starter page not stored: {e}")))?;
                self.record_explainer_version(s.slug, s.html, STARTER_NOTE, None, None)?;
            }
        }
        self.set_setting(STARTER_REVISION_KEY, &json!(STARTER_REVISION))
    }

    /// Seeds the six starter lessons with flashcards and concept graph links once per database.
    /// An existing library is left alone, and a deleted starter is never recreated. Returns
    /// whether lessons were added. `persist(id, version, html)` stores each lesson's page, which
    /// lives outside the database; a lesson whose page cannot be stored is removed again.
    pub fn seed_starter_lessons(
        &self,
        mut persist: impl FnMut(&str, i64, &str) -> Result<(), String>,
    ) -> Result<bool, DbError> {
        if self.get_setting(STARTER_SEEDED_KEY)?.is_some() {
            self.upgrade_starter_lessons(&mut persist)?;
            return Ok(false);
        }
        let library_has_lessons = self.get_study_stats()?.total_explainers > 0;
        let mut seeded = false;
        if !library_has_lessons {
            for s in &STARTERS {
                if self.get_explainer(s.slug).is_ok() {
                    continue;
                }
                let made = self.create_explainer(CreateExplainerInput {
                    title: s.title.to_string(),
                    slug: Some(s.slug.to_string()),
                    kind: ExplainerKind::Lesson,
                    difficulty: s.difficulty,
                    summary: s.summary.to_string(),
                    subject: Some(s.subject.to_string()),
                    topic: Some(s.topic.to_string()),
                    tags: s.tags.iter().map(|t| t.to_string()).collect(),
                    html_body: s.html.to_string(),
                    version_note: Some(STARTER_NOTE.to_string()),
                    ..Default::default()
                })?;
                let (id, version) = (made.summary.id, made.summary.current_version);
                if let Err(e) = persist(&id, version, s.html) {
                    let _ = self.purge_explainer(&id);
                    return Err(DbError::InvalidInput(format!("starter page not stored: {e}")));
                }
                self.add_flashcards(
                    s.slug,
                    s.cards
                        .iter()
                        .map(|(front, back, hint)| NewFlashcard {
                            front: front.to_string(),
                            back: back.to_string(),
                            hint: Some(hint.to_string()),
                        })
                        .collect(),
                )?;
            }
            self.link_explainers(SLOPE_SLUG, WAVES_SLUG, LinkRelation::Prerequisite)?;
            self.link_explainers(WAVES_SLUG, ATOMS_SLUG, LinkRelation::Related)?;
            self.link_explainers(BINARY_SLUG, WAVES_SLUG, LinkRelation::Related)?;
            self.link_explainers(PRINTING_SLUG, RHETORIC_SLUG, LinkRelation::Related)?;
            self.link_explainers(PRINTING_SLUG, BINARY_SLUG, LinkRelation::Related)?;
            seeded = true;
        }
        self.set_setting(STARTER_SEEDED_KEY, &json!(true))?;
        self.set_setting(STARTER_REVISION_KEY, &json!(STARTER_REVISION))?;
        Ok(seeded)
    }
}
