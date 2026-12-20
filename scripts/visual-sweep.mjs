#!/usr/bin/env node
/**
 * Didactum Visual Sweep & Real-WebKit Inspection Harness.
 *
 * Serves the built `web/dist` app over `http://127.0.0.1:<port>` (SecureContext, matching
 * WKWebView), drives real Playwright WebKit across responsive viewport sizes, resize
 * transitions, themes (`light` / `dark`), skins (`classic` / `modern` / `minimalist`),
 * and realistic Living Sheet + App Shell scenarios, captures full-page PNG screenshots
 * for visual inspection, and runs strict geometry + pixel + readability + leak checks.
 *
 * Usage:
 *   node scripts/visual-sweep.mjs [--out /tmp/didactum-visual-sweep/r0] [--strict] [--skip-build]
 */

import { execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { homedir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '..');
const WEB_DIR = join(ROOT, 'web');
const DIST_DIR = join(WEB_DIR, 'dist');

const MIME_TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.woff2': 'font/woff2',
  '.json': 'application/json; charset=utf-8',
};

function parseArgs(argv) {
  const opts = {
    outDir: '/tmp/didactum-visual-sweep/latest',
    strict: false,
    skipBuild: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--out' && argv[i + 1]) {
      opts.outDir = resolve(argv[++i]);
    } else if (arg === '--strict') {
      opts.strict = true;
    } else if (arg === '--skip-build') {
      opts.skipBuild = true;
    } else if (arg === '--help' || arg === '-h') {
      console.log('Usage: node scripts/visual-sweep.mjs [--out <dir>] [--strict] [--skip-build]');
      process.exit(0);
    }
  }
  return opts;
}

function loadPlaywright() {
  const require = createRequire(import.meta.url);
  const npxRoot = join(homedir(), '.npm', '_npx');
  const npxCandidates = [];
  if (existsSync(npxRoot)) {
    for (const entry of readdirSync(npxRoot)) {
      const candidate = join(npxRoot, entry, 'node_modules', 'playwright');
      if (existsSync(join(candidate, 'package.json'))) {
        try {
          const version = JSON.parse(readFileSync(join(candidate, 'package.json'), 'utf8')).version || '0.0.0';
          npxCandidates.push({ candidate, version });
        } catch {
          // ignore unreadable cache entry
        }
      }
    }
  }
  npxCandidates.sort((a, b) => b.version.localeCompare(a.version, undefined, { numeric: true }));

  const candidates = [
    process.env.DIDACTUM_PLAYWRIGHT_PATH,
    'playwright',
    'playwright-core',
    ...npxCandidates.map((c) => c.candidate),
  ].filter(Boolean);

  for (const candidate of candidates) {
    try {
      const mod = require(candidate);
      if (mod?.webkit) return mod;
    } catch {
      // try next candidate
    }
  }
  throw new Error(
    'Playwright module not found. Set DIDACTUM_PLAYWRIGHT_PATH or install playwright.',
  );
}

function findWebKitExecutable(pw) {
  try {
    const nativePath = pw.webkit.executablePath();
    if (nativePath && existsSync(nativePath)) return undefined;
  } catch {
    // fall back to cache scan
  }
  const cacheDir = join(homedir(), 'Library', 'Caches', 'ms-playwright');
  const preferred = ['webkit-2388', 'webkit-2370', 'webkit-2359', 'webkit-2336'];
  for (const folder of preferred) {
    const runner = join(cacheDir, folder, 'pw_run.sh');
    if (existsSync(runner)) return runner;
  }
  return undefined;
}

// Representative realistic SVGs (matching crates/render math, mermaid, plot, and user SVG).
const SAMPLE_MATH_SVG = `<svg xmlns="http://www.w3.org/2000/svg" width="320" height="84" viewBox="0 0 320 84">
  <g fill="#111827" font-family="Georgia, serif" font-style="italic">
    <text x="16" y="48" font-size="24">x =</text>
    <text x="72" y="34" font-size="22">−b ± √(b² − 4ac)</text>
    <line x1="66" y1="44" x2="296" y2="44" stroke="#111827" stroke-width="2"/>
    <text x="162" y="70" font-size="22">2a</text>
  </g>
</svg>`;

const SAMPLE_MERMAID_SVG = `<svg xmlns="http://www.w3.org/2000/svg" width="440" height="110" viewBox="0 0 440 110">
  <defs>
    <marker id="arr" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
      <path d="M 0 0 L 10 5 L 0 10 z" fill="#475569"/>
    </marker>
  </defs>
  <rect x="14" y="25" width="120" height="58" rx="10" fill="#eef2ff" stroke="#6366f1" stroke-width="1.5"/>
  <text x="74" y="59" text-anchor="middle" font-family="sans-serif" font-size="14" fill="#1e293b">Predict</text>
  <line x1="134" y1="54" x2="174" y2="54" stroke="#475569" stroke-width="2" marker-end="url(#arr)"/>
  <rect x="178" y="25" width="120" height="58" rx="10" fill="#ecfdf5" stroke="#10b981" stroke-width="1.5"/>
  <text x="238" y="59" text-anchor="middle" font-family="sans-serif" font-size="14" fill="#064e3b">Test Wave</text>
  <line x1="298" y1="54" x2="338" y2="54" stroke="#475569" stroke-width="2" marker-end="url(#arr)"/>
  <rect x="342" y="25" width="84" height="58" rx="10" fill="#fef3c7" stroke="#d97706" stroke-width="1.5"/>
  <text x="384" y="59" text-anchor="middle" font-family="sans-serif" font-size="14" fill="#78350f">Reveal</text>
</svg>`;

const SAMPLE_CIRCLE_SVG = `<svg xmlns="http://www.w3.org/2000/svg" width="180" height="180" viewBox="0 0 180 180">
  <circle cx="90" cy="90" r="68" fill="none" stroke="#2563eb" stroke-width="2.5"/>
  <line x1="90" y1="90" x2="148" y2="56" stroke="#dc2626" stroke-width="2.5"/>
  <circle cx="90" cy="90" r="4.5" fill="#1e293b"/>
  <circle cx="148" cy="56" r="5" fill="#dc2626"/>
  <text x="122" y="64" font-family="Georgia, serif" font-style="italic" font-size="15" fill="#dc2626">r</text>
</svg>`;

function createMockServer() {
  let theme = 'light';
  let skin = 'modern';
  const sseClients = new Set();

  function sendSse(eventName, payload) {
    const chunk = `event: ${eventName}\ndata: ${JSON.stringify(payload)}\n\n`;
    for (const res of sseClients) {
      try {
        res.write(chunk);
      } catch {
        sseClients.delete(res);
      }
    }
  }

  function handleCmd(cmd, body) {
    switch (cmd) {
      case 'profiles_list':
        return {
          activeProfileId: 'p1',
          profiles: [{ id: 'p1', name: 'Learner 1', color: '#4f46e5', createdAt: 1, lastUsedAt: 1 }],
        };
      case 'get_settings':
        return {
          theme,
          skin,
          onboardingCompleted: true,
          locale: 'en',
        };
      case 'update_settings':
        if (body?.theme) theme = body.theme;
        if (body?.skin) skin = body.skin;
        return { theme, skin, onboardingCompleted: true, locale: 'en' };
      case 'omlx_status':
        return { installed: true, running: true, loadedModels: ['Qwen4-35B-A3B'], activeModel: 'Qwen4-35B-A3B', offlineMode: true };
      case 'engines_status':
        return {
          provider: 'agy',
          omlx: { installed: true, running: true, loadedModels: ['Qwen4-35B-A3B'], activeModel: 'Qwen4-35B-A3B' },
          agy: { installed: true, authenticated: true, model: 'gemini-4-helium-xhigh', models: ['gemini-4-helium-xhigh', 'gemini-4-neon-high'] },
          claude: { installed: true, authenticated: true, model: 'claude-fable-5-2', models: ['claude-fable-5-2'] },
        };
      case 'agy_status':
        return { installed: true, authenticated: true, model: 'gemini-4-helium-xhigh', models: ['gemini-4-helium-xhigh', 'gemini-4-neon-high'] };
      case 'claude_status':
        return { installed: true, authenticated: true, model: 'claude-fable-5-2', models: ['claude-fable-5-2'] };
      case 'kiosk_status':
        return { active: false, configured: false };
      case 'get_learner_profile':
        return { language: 'English', who: 'Student', location: '', configured: true };
      case 'cast_status':
        return { running: false };
      case 'cast_send_status':
        return { running: false };
      case 'cast_sight_status':
        return { enabled: false, paused: false };
      case 'list_conversations':
        return [
          { id: 'c1', title: 'Wave interference & superposition', updatedAt: Date.now() - 60_000 },
          { id: 'c2', title: 'Quadratic roots intuition', updatedAt: Date.now() - 3600_000 },
        ];
      case 'list_messages':
        return [];
      case 'list_subjects_tree':
        return [
          {
            id: 'sub-math',
            slug: 'mathematics',
            name: 'Mathematics',
            color: '#eab308',
            count: 8,
            topics: [
              { id: 'top-alg', slug: 'algebra', name: 'Algebra', count: 3, mastery: 0.72 },
              { id: 'top-fourier', slug: 'fourier', name: 'Fourier Analysis', count: 5, mastery: 0.44 },
            ],
          },
          {
            id: 'sub-phys',
            slug: 'physics',
            name: 'Physics',
            color: '#22c55e',
            count: 4,
            topics: [{ id: 'top-waves', slug: 'waves', name: 'Standing Waves', count: 4, mastery: 0.65 }],
          },
        ];
      case 'list_subjects':
        return [
          { id: 'sub-math', slug: 'mathematics', name: 'Mathematics', color: '#eab308' },
          { id: 'sub-phys', slug: 'physics', name: 'Physics', color: '#22c55e' },
        ];
      case 'list_explainers':
        return [
          {
            id: 'exp-waves',
            slug: 'standing-waves',
            title: 'Standing Waves & Harmonics',
            kind: 'lesson',
            summary: 'Interactive visual guide to nodes, antinodes, and frequency ratios.',
            subjectId: 'sub-phys',
            subjectName: 'Physics',
            topicId: 'top-waves',
            topicName: 'Standing Waves',
            masteryScore: 0.65,
            dueCards: 3,
            pinned: true,
            updatedAt: Date.now() - 120_000,
          },
        ];
      case 'list_due_flashcards':
        return [];
      case 'get_study_stats':
        return { totalExplainers: 12, dueFlashcards: 3, streakDays: 5 };
      case 'list_pending_arrivals':
      case 'list_checkpoints':
      case 'search_library':
        return [];
      case 'app_update_resume':
        return { conversationId: null };
      case 'syllabus_list':
        return { syllabi: [], pendingUndoBatchId: null };
      case 'syllabus_get_active':
        return null;
      case 'get_explainer':
        return {
          id: 'exp-waves',
          slug: 'standing-waves',
          title: 'Standing Waves & Harmonics',
          kind: 'lesson',
          summary: 'Nodes and antinodes on a vibrating string.',
          masteryScore: 0.65,
          dueCards: 3,
          currentVersion: 1,
          versions: [{ version: 1, note: 'Initial' }],
          links: [],
          store: {},
          pinned: true,
          subjectId: 'sub-phys',
          subjectName: 'Physics',
          topicId: 'top-waves',
          topicName: 'Standing Waves',
        };
      case 'open_explainer_showing':
        return {
          url: 'about:blank',
          token: 'tok',
          sources: [],
          explainer: handleCmd('get_explainer', body),
        };
      case 'stage_pulse':
      case 'export_sheet_mp4':
        return { ok: true };
      default:
        return {};
    }
  }

  const server = createServer((req, res) => {
    const url = new URL(req.url || '/', 'http://127.0.0.1');
    if (url.pathname === '/api/events') {
      res.writeHead(200, {
        'Content-Type': 'text/event-stream',
        'Cache-Control': 'no-cache',
        Connection: 'keep-alive',
      });
      res.write(': connected\n\n');
      sseClients.add(res);
      req.on('close', () => sseClients.delete(res));
      return;
    }

    if (url.pathname.startsWith('/api/cmd/')) {
      const cmd = decodeURIComponent(url.pathname.slice('/api/cmd/'.length));
      const chunks = [];
      req.on('data', (c) => chunks.push(c));
      req.on('end', () => {
        let body = {};
        try {
          body = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
        } catch {
          body = {};
        }
        const out = handleCmd(cmd, body);
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify(out));
      });
      return;
    }

    // Static files from web/dist
    let relPath = url.pathname === '/' ? '/index.html' : url.pathname;
    if (relPath.includes('..')) {
      res.writeHead(400);
      res.end('Bad path');
      return;
    }
    let fullPath = join(DIST_DIR, relPath);
    if (!existsSync(fullPath)) {
      fullPath = join(DIST_DIR, 'index.html');
    }
    const ext = extname(fullPath).toLowerCase();
    res.writeHead(200, { 'Content-Type': MIME_TYPES[ext] || 'application/octet-stream' });
    res.end(readFileSync(fullPath));
  });

  return {
    server,
    sendSse,
    setAppearance(nextTheme, nextSkin) {
      theme = nextTheme;
      skin = nextSkin;
    },
    async start() {
      await new Promise((r) => server.listen(0, '127.0.0.1', r));
      const addr = server.address();
      return `http://127.0.0.1:${addr.port}`;
    },
    async stop() {
      for (const res of sseClients) res.end();
      sseClients.clear();
      await new Promise((r) => server.close(r));
    },
  };
}

/**
 * Runs comprehensive DOM geometry, canvas pixel variance, image decode, wrap,
 * and developer-jargon leak checks inside the real WebKit page.
 */
async function inspectLivingSheet(page, label, { expectAnimated = false, expectTimeline = false } = {}) {
  return page.evaluate(({ label, expectAnimated, expectTimeline }) => {
    const sheet = document.querySelector('section.living-sheet');
    const viewport = document.querySelector('[data-role="sheet-viewport"]');
    if (!sheet || !viewport) {
      return { label, present: false, issues: ['LivingSheet not mounted'] };
    }
    const vp = viewport.getBoundingClientRect();
    const issues = [];

    // 1. Inspect rendered visual items & bounds relative to viewport
    const items = [...viewport.querySelectorAll('[data-op-id], [data-field-id], .ls-control')];
    const itemRects = items.map((el) => {
      const r = el.getBoundingClientRect();
      return {
        id: el.getAttribute('data-op-id') || el.getAttribute('data-field-id') || el.getAttribute('data-control-id') || el.className,
        left: Math.round(r.left - vp.left),
        right: Math.round(r.right - vp.left),
        top: Math.round(r.top - vp.top),
        bottom: Math.round(r.bottom - vp.top),
        width: Math.round(r.width),
        height: Math.round(r.height),
      };
    });

    if (itemRects.length > 0) {
      const minLeft = Math.min(...itemRects.map((r) => r.left));
      const maxRight = Math.max(...itemRects.map((r) => r.right));
      const minTop = Math.min(...itemRects.map((r) => r.top));
      const maxBottom = Math.max(...itemRects.map((r) => r.bottom));
      const spanW = maxRight - minLeft;
      const fillRatio = vp.width > 0 ? spanW / vp.width : 0;
      const leftMargin = minLeft;
      const rightMargin = vp.width - maxRight;

      if (maxRight > vp.width + 6) {
        issues.push(`Right-edge clipping: content maxRight=${maxRight}px > viewport width=${Math.round(vp.width)}px`);
      }
      if (minLeft < -6) {
        issues.push(`Left-edge clipping: content minLeft=${minLeft}px < 0`);
      }
      if (leftMargin > vp.width * 0.35 && rightMargin < 20) {
        issues.push(`Severe right-shift: leftMargin=${Math.round(leftMargin)}px (${Math.round((leftMargin / vp.width) * 100)}%) while rightMargin=${Math.round(rightMargin)}px`);
      }
      if (fillRatio < 0.45 && vp.width >= 480) {
        issues.push(`Underfilled viewer: content spans ${Math.round(spanW)}px of ${Math.round(vp.width)}px (${Math.round(fillRatio * 100)}%)`);
      }
      if (Math.abs(leftMargin - rightMargin) > Math.max(80, vp.width * 0.25)) {
        issues.push(`Off-center layout: leftMargin=${Math.round(leftMargin)}px vs rightMargin=${Math.round(rightMargin)}px`);
      }
      if (minTop < 12) {
        issues.push(`Top clipping/header collision: content minTop=${minTop}px`);
      }

      // Check chrome overlap with top bar / bottom dock & window right edge
      const header = sheet.querySelector('.ls-whisper-bar');
      const dock = sheet.querySelector('.ls-bottom-dock');
      if (vp.right > window.innerWidth + 1) {
        issues.push(`Sheet viewport overflows window right edge (vp.right=${Math.round(vp.right)} > innerWidth=${window.innerWidth})`);
      }
      if (header) {
        const hr = header.getBoundingClientRect();
        if (minTop < hr.bottom - vp.top - 4) {
          issues.push(`Content overlaps top header bar (content top=${minTop}px < header bottom=${Math.round(hr.bottom - vp.top)}px)`);
        }
        const actions = header.querySelector('.ls-whisper-actions');
        if (actions) {
          const ar = actions.getBoundingClientRect();
          if (ar.right > Math.min(vp.right, window.innerWidth) - 4) {
            issues.push(`Header actions clip right edge (right=${Math.round(ar.right)} > visibleRight=${Math.round(Math.min(vp.right, window.innerWidth))})`);
          }
        }
      }
      if (dock) {
        const dr = dock.getBoundingClientRect();
        // Check header/dock buttons don't clip horizontally
        for (const bar of [header, dock].filter(Boolean)) {
          const br = bar.getBoundingClientRect();
          if (br.right > vp.right + 4) {
            issues.push(`Floating chrome overflows right edge (${bar.className})`);
          }
        }
        // Check non-overflowing stage does not collide with bottom dock
        const stageEl = sheet.querySelector('.ls-sheet-stage');
        const overflows = stageEl?.classList.contains('has-dock-clearance');
        if (!overflows && maxBottom > dr.top - vp.top - 2) {
          issues.push(`Content collides with bottom dock (maxBottom=${maxBottom}px > dockTop=${Math.round(dr.top - vp.top)}px)`);
        }
        // Check single-line readout text (no ugly 3-line wrap!)
        for (const el of dock.querySelectorAll('.ls-timeline-meta, .ls-fork-rev, button')) {
          const r = el.getBoundingClientRect();
          if (r.height > 40) {
            issues.push(`Wrapped dock control/readout: "${el.textContent?.trim()}" height=${Math.round(r.height)}px`);
          }
        }
        if (dr.height > 72) {
          issues.push(`Bottom dock wrapped onto multiple rows (height=${Math.round(dr.height)}px)`);
        }
      }
    }

    // 2. Canvas pixel inspection — catch black screens & flat uniform frames!
    const canvases = [...sheet.querySelectorAll('canvas.ls-field-canvas')];
    const canvasMetrics = [];
    for (const c of canvases) {
      const id = c.closest('[data-field-id]')?.getAttribute('data-field-id') || 'canvas';
      const rect = c.getBoundingClientRect();
      let meanLum = -1;
      let variance = -1;
      let nonDarkPct = -1;
      let sampleErr = null;
      try {
        // Draw canvas onto a temporary 2D canvas so we can read pixels from 2D, WebGL2, OR WebGPU!
        const probe = document.createElement('canvas');
        probe.width = Math.max(16, Math.min(128, c.width || 128));
        probe.height = Math.max(16, Math.min(128, c.height || 64));
        const pctx = probe.getContext('2d');
        pctx.drawImage(c, 0, 0, probe.width, probe.height);
        const data = pctx.getImageData(0, 0, probe.width, probe.height).data;
        let sum = 0;
        let sumSq = 0;
        let nonDark = 0;
        const n = data.length / 4;
        for (let i = 0; i < data.length; i += 4) {
          const lum = 0.2126 * data[i] + 0.7152 * data[i + 1] + 0.0722 * data[i + 2];
          sum += lum;
          sumSq += lum * lum;
          if (lum > 40) nonDark += 1;
        }
        meanLum = +(sum / n).toFixed(1);
        variance = +Math.max(0, sumSq / n - (sum / n) ** 2).toFixed(1);
        nonDarkPct = +((nonDark / n) * 100).toFixed(1);
      } catch (e) {
        sampleErr = String(e);
      }
      canvasMetrics.push({ id, width: Math.round(rect.width), height: Math.round(rect.height), meanLum, variance, nonDarkPct, sampleErr });
      if (variance >= 0 && (variance < 25 || (meanLum < 38 && nonDarkPct < 15))) {
        issues.push(`Black/flat canvas "${id}": meanLum=${meanLum}, variance=${variance}, nonDark=${nonDarkPct}%`);
      }
      if (rect.width > 0 && rect.height > 0 && c.width > 0 && c.height > 0) {
        const displayAspect = rect.width / rect.height;
        const bufferAspect = c.width / c.height;
        if (Math.abs(displayAspect - bufferAspect) / bufferAspect > 0.08) {
          issues.push(
            `Stretched canvas "${id}": display ${Math.round(rect.width)}x${Math.round(rect.height)} (${displayAspect.toFixed(2)}) != buffer ${c.width}x${c.height} (${bufferAspect.toFixed(2)})`,
          );
        }
      }
    }

    // 3. SVG image decode checks
    const imgs = [...sheet.querySelectorAll('img.ls-op-svg')];
    const imgMetrics = imgs.map((img) => ({
      alt: img.alt,
      complete: img.complete,
      naturalWidth: img.naturalWidth,
      naturalHeight: img.naturalHeight,
      renderW: Math.round(img.getBoundingClientRect().width),
      renderH: Math.round(img.getBoundingClientRect().height),
    }));
    for (const m of imgMetrics) {
      if (!m.complete || m.naturalWidth === 0) {
        issues.push(`Broken SVG image "${m.alt}"`);
      }
    }

    // 4. Developer jargon / structural bleed checks
    const visibleText = sheet.innerText || '';
    const forbiddenTokens = [
      { re: /\brev:\d+\b/i, msg: 'Leaks internal git rev ("rev:0") into learner UI' },
      { re: /\bfield-\d+\b/, msg: 'Leaks internal fallback id ("field-1")' },
      { re: /\bwave\.field\b/, msg: 'Leaks internal form path ("wave.field")' },
      { re: /\bSVG\s*\(\d+x\d+\)/i, msg: 'Leaks raw "SVG (WxH)" developer label' },
      { re: /\bMermaid:\s*flowchart\b/i, msg: 'Leaks raw "Mermaid: flowchart" developer label' },
    ];
    for (const { re, msg } of forbiddenTokens) {
      if (re.test(visibleText)) {
        issues.push(msg);
      }
    }
    const rawBracketBtns = [...sheet.querySelectorAll('button')].filter((b) => {
      const t = (b.textContent || '').trim();
      return t === '[' || t === ']';
    });
    if (rawBracketBtns.length > 0) {
      issues.push('Unintuitive raw "[" / "]" bracket buttons in player controls');
    }

    // 5. Duplicate field check
    if (canvases.length > 1 && items.filter((e) => e.hasAttribute('data-field-id')).length > 1 && expectAnimated) {
      const ids = canvases.map((c) => c.closest('[data-field-id]')?.getAttribute('data-field-id'));
      if (ids.some((id) => id && /^field-\d+$/.test(id))) {
        issues.push(`Duplicate fallback shader field detected: [${ids.join(', ')}]`);
      }
    }

    // 6. Card-stack check: detect heavy card borders/boxes wrapping every single visual
    const boxedCards = [...sheet.querySelectorAll('.ls-op-card, .ls-field-card')].filter((el) => {
      const cs = getComputedStyle(el);
      const hasBorder = cs.borderStyle !== 'none' && parseFloat(cs.borderWidth) >= 1 && cs.borderColor !== 'rgba(0, 0, 0, 0)';
      const hasBg = cs.backgroundColor !== 'rgba(0, 0, 0, 0)' && cs.backgroundColor !== getComputedStyle(sheet).backgroundColor;
      return hasBorder && hasBg;
    });
    if (boxedCards.length >= 3) {
      issues.push(`Presents as stacked boxed cards (${boxedCards.length} heavy bordered card boxes)`);
    }

    // 7. Timeline visibility check when not needed
    const dockPresent = Boolean(sheet.querySelector('.ls-timeline-bar'));
    if (!expectTimeline && dockPresent) {
      // Informational unless explicitly static
    }

    return {
      label,
      present: true,
      viewport: { width: Math.round(vp.width), height: Math.round(vp.height) },
      itemCount: itemRects.length,
      itemRects,
      canvases: canvasMetrics,
      imgs: imgMetrics,
      boxedCardCount: boxedCards.length,
      issues,
    };
  }, { label, expectAnimated, expectTimeline });
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  mkdirSync(opts.outDir, { recursive: true });

  if (!opts.skipBuild) {
    console.log('[visual-sweep] Building web/dist...');
    execFileSync('npm', ['run', 'build'], { cwd: WEB_DIR, stdio: 'inherit' });
  }

  const pw = loadPlaywright();
  const executablePath = findWebKitExecutable(pw);
  const mock = createMockServer();
  const baseUrl = await mock.start();
  console.log(`[visual-sweep] Serving web/dist at ${baseUrl} (WebKit=${executablePath || 'default'})`);

  const browser = await pw.webkit.launch(executablePath ? { executablePath } : {});
  const results = [];
  const consoleErrors = [];

  try {
    // Helper to open a fresh page with given theme/skin/viewport
    async function openApp(theme, skin, width, height) {
      mock.setAppearance(theme, skin);
      const context = await browser.newContext({ viewport: { width, height }, deviceScaleFactor: 2 });
      const page = await context.newPage();
      page.on('pageerror', (err) => consoleErrors.push(`pageerror: ${err.message}`));
      page.on('console', (msg) => {
        if (msg.type() === 'error') consoleErrors.push(`console.error: ${msg.text()}`);
      });
      await page.goto(baseUrl, { waitUntil: 'networkidle' });
      await page.waitForTimeout(450);
      return { context, page };
    }

    // ---- Scenario 1: Exact Repro of User Screenshot (Light Modern, multi-form + shader.wave) ----
    {
      const { context, page } = await openApp('light', 'modern', 1280, 800);
      // Emit realistic stage deltas matching real `didactum-mcp` express calls (including form-switch op!)
      mock.sendSse('didactum:stage-rpc-ops', {
        delta: {
          stageId: 'sheet-waves-demo',
          seq: 1,
          ops: [
            { op: 'scene', title: 'Wave Superposition & Roots' },
            { op: 'svg', id: 'math.eq1', label: '\\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}', svg: SAMPLE_MATH_SVG, width: 320, height: 84 },
            { op: 'svg', id: 'mermaid.diagram', label: 'Mermaid: flowchart LR', svg: SAMPLE_MERMAID_SVG, width: 440, height: 110 },
            { op: 'svg', id: 'svg.graphic', label: 'SVG (180x180)', svg: SAMPLE_CIRCLE_SVG, width: 180, height: 180 },
            { op: 'form', form: 'shader.wave' },
            { op: 'field', id: 'wave.field', expr: 'sin(k*x - w*t) + sin(k*y - w*t)', params: { k: 6, w: 2 } },
            { op: 'handle', id: 'k', label: 'Wave number k', min: 1, max: 12, start: 6, step: 0.5 },
          ],
        },
      });
      await page.waitForTimeout(600);
      await page.screenshot({ path: join(opts.outDir, '01_light_modern_1280x800.png') });
      results.push(await inspectLivingSheet(page, '01_light_modern_1280x800', { expectAnimated: true }));

      // Live resize -> Compact 900x620 (tests responsiveness!)
      await page.setViewportSize({ width: 900, height: 620 });
      await page.waitForTimeout(450);
      await page.screenshot({ path: join(opts.outDir, '02_resize_compact_900x620.png') });
      results.push(await inspectLivingSheet(page, '02_resize_compact_900x620', { expectAnimated: true }));

      // Live resize -> Wide 1600x980 (tests expanding back to wide!)
      await page.setViewportSize({ width: 1600, height: 980 });
      await page.waitForTimeout(450);
      await page.screenshot({ path: join(opts.outDir, '03_resize_wide_1600x980.png') });
      results.push(await inspectLivingSheet(page, '03_resize_wide_1600x980', { expectAnimated: true }));

      // Expanded focus mode
      const expandBtn = page.locator('[data-action="toggle-expand"]');
      if (await expandBtn.count()) {
        await expandBtn.click();
        await page.waitForTimeout(400);
        await page.screenshot({ path: join(opts.outDir, '04_expanded_focus_1600x980.png') });
        results.push(await inspectLivingSheet(page, '04_expanded_focus_1600x980', { expectAnimated: true }));
      }
      await context.close();
    }

    // ---- Scenario 2: Dark Classic (Chalkboard Studio) — catches dark-mode contrast & SVG visibility ----
    {
      const { context, page } = await openApp('dark', 'classic', 1280, 800);
      mock.sendSse('didactum:stage-rpc-ops', {
        delta: {
          stageId: 'sheet-dark-classic',
          seq: 1,
          ops: [
            { op: 'scene', title: 'Standing Wave Interference' },
            { op: 'svg', id: 'math.eq1', label: 'Quadratic Formula', svg: SAMPLE_MATH_SVG, width: 320, height: 84 },
            { op: 'field', id: 'wave.field', expr: 'sin(k*x - w*t) * cos(k*y)', params: { k: 5, w: 2.5 } },
            { op: 'handle', id: 'k', label: 'Frequency', min: 1, max: 10, start: 5, step: 0.5 },
            { op: 'bet_gate', betId: 'bet-1', targetControlId: 'k', prompt: 'Predict the resonant frequency before revealing', hiddenTruth: 6.5 },
          ],
        },
        betGate: true,
      });
      await page.waitForTimeout(600);
      await page.screenshot({ path: join(opts.outDir, '05_dark_classic_1280x800.png') });
      results.push(await inspectLivingSheet(page, '05_dark_classic_1280x800', { expectAnimated: true }));
      await context.close();
    }

    // ---- Scenario 3: Light Minimalist + Multi-Beat Narrated Sheet ----
    {
      const { context, page } = await openApp('light', 'minimalist', 1280, 800);
      mock.sendSse('didactum:stage-rpc-ops', {
        delta: {
          stageId: 'sheet-minimalist-beats',
          seq: 1,
          durationMs: 16000,
          maxBeat: 4,
          ops: [
            { op: 'scene', title: 'How Superposition Builds Beats' },
            { op: 'svg', id: 'mermaid.diagram', label: 'Signal Flow', svg: SAMPLE_MERMAID_SVG, width: 440, height: 110 },
            { op: 'field', id: 'wave.field', expr: 'sin(4*x - t) + sin(4.6*x - t)', params: { a: 4 } },
            { op: 'toggle', id: 'phase', label: 'Phase mode', states: ['In phase', 'Out of phase'], value: 'In phase' },
          ],
        },
      });
      await page.waitForTimeout(600);
      await page.screenshot({ path: join(opts.outDir, '06_light_minimalist_beats_1280x800.png') });
      results.push(await inspectLivingSheet(page, '06_light_minimalist_beats_1280x800', { expectAnimated: true, expectTimeline: true }));
      await context.close();
    }

    // ---- Scenario 4: Dark Modern + Single Hero Wave (tests generous fill & zero bloat) ----
    {
      const { context, page } = await openApp('dark', 'modern', 1280, 800);
      mock.sendSse('didactum:stage-rpc-ops', {
        delta: {
          stageId: 'sheet-hero-wave',
          seq: 1,
          ops: [
            { op: 'scene', title: 'Ripple Interference' },
            { op: 'field', id: 'wave.field', expr: 'sin(6*sqrt((x-1)*(x-1)+y*y) - 2*t) + sin(6*sqrt((x+1)*(x+1)+y*y) - 2*t)', params: { k: 6 } },
          ],
        },
      });
      await page.waitForTimeout(700);
      await page.screenshot({ path: join(opts.outDir, '07_dark_modern_hero_1280x800.png') });
      results.push(await inspectLivingSheet(page, '07_dark_modern_hero_1280x800', { expectAnimated: true }));
      await context.close();
    }

    // ---- Scenario 5: Dark Classic + Pinned Study Kit Coexistence + Cmd+K Spotlight ----
    {
      const { context, page } = await openApp('dark', 'classic', 1280, 800);
      // Open a legacy lesson first so it becomes pinned alongside live ops
      const lessonCard = page.locator('.library-card, [data-explainer-id], .card-title').first();
      if (await lessonCard.count()) {
        await lessonCard.click().catch(() => {});
        await page.waitForTimeout(300);
      }
      mock.sendSse('didactum:stage-rpc-ops', {
        delta: {
          stageId: 'sheet-coexist',
          seq: 1,
          ops: [
            { op: 'scene', title: 'Superposition & Pinned Lesson' },
            { op: 'svg', id: 'mermaid.diagram', label: 'Mermaid: flowchart LR', svg: SAMPLE_MERMAID_SVG, width: 440, height: 110 },
            { op: 'svg', id: 'math.eq1', label: '\\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}', svg: SAMPLE_MATH_SVG, width: 320, height: 84 },
          ],
        },
      });
      await page.waitForTimeout(500);
      await page.screenshot({ path: join(opts.outDir, '08_dark_classic_coexist_1280x800.png') });
      results.push(await inspectLivingSheet(page, '08_dark_classic_coexist_1280x800'));

      // Open Cmd+K Spotlight Launcher & verify crisp contrast + zero overflow
      await page.keyboard.press('Meta+k');
      await page.waitForTimeout(300);
      await page.screenshot({ path: join(opts.outDir, '09_spotlight_cmdk_dark_1280x800.png') });
      const paletteOk = await page.evaluate(() => {
        const pal = document.querySelector('.palette');
        if (!pal) return { ok: false, reason: 'Spotlight .palette did not open on Meta+K' };
        const r = pal.getBoundingClientRect();
        const cs = getComputedStyle(pal);
        const bgOpaque = cs.backgroundColor !== 'rgba(0, 0, 0, 0)' && cs.backgroundColor !== 'transparent';
        const actions = pal.querySelectorAll('.palette-action').length;
        return { ok: bgOpaque && r.width > 200 && actions >= 3, bg: cs.backgroundColor, width: Math.round(r.width), actions };
      });
      results.push({
        label: '09_spotlight_cmdk_dark_1280x800',
        present: true,
        viewport: { width: 1280, height: 800 },
        itemCount: paletteOk.actions || 0,
        canvases: [],
        issues: paletteOk.ok ? [] : [`Spotlight issue: ${JSON.stringify(paletteOk)}`],
      });
      await page.keyboard.press('Escape');
      await page.waitForTimeout(200);

      // Open Attach popover & verify opaque surface + crisp legibility
      const attachBtn = page.locator('.attach-anchor button').first();
      if (await attachBtn.count()) {
        await attachBtn.click();
        await page.waitForTimeout(250);
        await page.screenshot({ path: join(opts.outDir, '10_attach_popover_dark_classic_1280x800.png') });
        const attachOk = await page.evaluate(() => {
          const pop = document.querySelector('.attach-popover');
          if (!pop) return { ok: false, reason: 'Attach popover did not open' };
          const r = pop.getBoundingClientRect();
          const cs = getComputedStyle(pop);
          const bgOpaque = cs.backgroundColor !== 'rgba(0, 0, 0, 0)' && cs.backgroundColor !== 'transparent';
          return { ok: bgOpaque && r.width >= 150 && r.left >= 0 && r.right <= window.innerWidth, bg: cs.backgroundColor, width: Math.round(r.width) };
        });
        results.push({
          label: '10_attach_popover_dark_classic_1280x800',
          present: true,
          viewport: { width: 1280, height: 800 },
          itemCount: 1,
          canvases: [],
          issues: attachOk.ok ? [] : [`Attach popover issue: ${JSON.stringify(attachOk)}`],
        });
      }
      await context.close();
    }
  } finally {
    await browser.close();
    await mock.stop();
  }

  const totalIssues = results.reduce((sum, r) => sum + (r.issues?.length || 0), 0) + consoleErrors.length;
  const report = {
    timestamp: new Date().toISOString(),
    outDir: opts.outDir,
    totalIssues,
    consoleErrors,
    scenarios: results,
  };
  const reportPath = join(opts.outDir, 'report.json');
  writeFileSync(reportPath, JSON.stringify(report, null, 2));

  console.log(`\n=== VISUAL SWEEP SUMMARY (${totalIssues} issue(s)) ===`);
  for (const r of results) {
    const status = r.issues.length === 0 ? 'PASS' : `FAIL (${r.issues.length})`;
    console.log(`  [${status}] ${r.label} (vp=${r.viewport?.width}x${r.viewport?.height}, items=${r.itemCount}, canvases=${r.canvases?.length || 0})`);
    for (const iss of r.issues) {
      console.log(`      - ${iss}`);
    }
  }
  if (consoleErrors.length > 0) {
    console.log('  [CONSOLE ERRORS]');
    for (const e of consoleErrors) console.log(`      - ${e}`);
  }
  console.log(`Report & screenshots saved to: ${opts.outDir}`);

  if (opts.strict && totalIssues > 0) {
    process.exit(1);
  }
}

main().catch((err) => {
  console.error('[visual-sweep] FATAL:', err);
  process.exit(1);
});
