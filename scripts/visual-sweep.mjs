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
  let originUrl = 'http://127.0.0.1';
  let arcHandoverMode = false;
  let arcMessages = [];
  const sseClients = new Set();

  const arcExplainers = {
    'exp-arc-quiz': {
      id: 'exp-arc-quiz',
      slug: 'quadratic-roots-check',
      title: 'Quadratic Roots Check',
      kind: 'quiz',
      summary: 'Check roots and the discriminant.',
      masteryScore: 0.5,
      dueCards: 0,
      currentVersion: 1,
      versions: [{ version: 1, note: 'Initial' }],
      links: [],
      store: {},
      pinned: false,
      subjectId: 'sub-math',
      subjectName: 'Mathematics',
      topicId: 'top-alg',
      topicName: 'Algebra',
    },
    'exp-arc-cards': {
      id: 'exp-arc-cards',
      slug: 'quadratic-formulas',
      title: 'Quadratic Formulas',
      kind: 'flashcards',
      summary: 'Focused cards on the discriminant.',
      masteryScore: 0.5,
      dueCards: 2,
      currentVersion: 1,
      versions: [{ version: 1, note: 'Initial' }],
      links: [],
      store: {},
      pinned: false,
      subjectId: 'sub-math',
      subjectName: 'Mathematics',
      topicId: 'top-alg',
      topicName: 'Algebra',
    },
  };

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
      case 'local_engine_status':
        return {
          installed: true,
          running: true,
          loadedModels: ['Qwen4-35B-A3B'],
          activeModel: 'Qwen4-35B-A3B',
          offlineMode: !arcHandoverMode,
        };
      case 'engines_status':
        return {
          provider: 'agy',
          localEngine: { installed: true, running: true, loadedModels: ['Qwen4-35B-A3B'], activeModel: 'Qwen4-35B-A3B' },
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
        if (arcHandoverMode) {
          return [
            {
              id: 'c1',
              title: 'Quadratic roots intuition',
              activeExplainerId: 'exp-arc-quiz',
              updatedAt: Date.now() - 60_000,
            },
          ];
        }
        return [
          { id: 'c1', title: 'Wave interference & superposition', updatedAt: Date.now() - 60_000 },
          { id: 'c2', title: 'Quadratic roots intuition', updatedAt: Date.now() - 3600_000 },
        ];
      case 'list_conversation_trail': {
        const nowSec = Math.floor(Date.now() / 1000);
        const convId = body?.conversationId || 'c1';
        return [
          {
            id: 'tr-1',
            conversationId: convId,
            seq: 1,
            explainerId: 'exp-waves',
            slug: 'standing-waves',
            title: 'Standing Waves & Harmonics',
            kind: 'lesson',
            version: 1,
            currentVersion: 1,
            origin: 'made',
            messageId: 'm1',
            deleted: false,
            createdAt: nowSec - 300,
          },
          {
            id: 'tr-2',
            conversationId: convId,
            seq: 2,
            explainerId: 'exp-quiz',
            slug: 'harmonics-quiz',
            title: 'Harmonics Quiz',
            kind: 'quiz',
            version: 1,
            currentVersion: 2,
            origin: 'made',
            messageId: 'm2',
            deleted: false,
            createdAt: nowSec - 200,
          },
          {
            id: 'tr-3',
            conversationId: convId,
            seq: 3,
            explainerId: 'exp-quiz',
            slug: 'harmonics-quiz',
            title: 'Harmonics Quiz',
            kind: 'quiz',
            version: 2,
            currentVersion: 2,
            origin: 'made',
            messageId: 'm3',
            deleted: false,
            createdAt: nowSec - 120,
          },
          {
            id: 'tr-4',
            conversationId: convId,
            seq: 4,
            explainerId: 'exp-cards',
            slug: 'waves-flashcards',
            title: 'Wave Equations Cards',
            kind: 'flashcards',
            version: 1,
            currentVersion: 1,
            origin: 'made',
            messageId: 'm3',
            deleted: false,
            createdAt: nowSec - 60,
          },
        ];
      }
      case 'trail_visit':
        return { ok: true };
      case 'list_messages':
        return arcHandoverMode ? [...arcMessages] : [];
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
        if (arcHandoverMode) {
          return [arcExplainers['exp-arc-quiz'], arcExplainers['exp-arc-cards']];
        }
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
      case 'get_explainer': {
        const key = body?.idOrSlug;
        if (arcHandoverMode && key && arcExplainers[key]) {
          return arcExplainers[key];
        }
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
      }
      case 'open_explainer_showing': {
        const exp = handleCmd('get_explainer', body);
        const url =
          exp.id === 'exp-arc-quiz'
            ? `${originUrl}/__fixture/arc-quiz.html`
            : exp.id === 'exp-arc-cards'
              ? `${originUrl}/__fixture/arc-cards.html`
              : 'about:blank';
        return {
          url,
          token: `tok-${exp.id}`,
          sources: [],
          explainer: exp,
        };
      }
      case 'explainer_action':
        if (arcHandoverMode && body?.name === 'quiz_submit' && body?.explainerId === 'exp-arc-quiz') {
          return {
            ok: true,
            result: {
              attempt: {
                id: 'att-arc-1',
                explainerId: 'exp-arc-quiz',
                score: 0.5,
                missedConcepts: ['discriminant'],
              },
              masteryScore: 0.5,
            },
            arc: { conversationId: 'c1', continue: true },
          };
        }
        return { ok: true, result: {} };
      case 'send_chat_message':
        if (arcHandoverMode && body?.continueArc === true) {
          const replyText =
            'You missed the discriminant question — here are flashcards focused on how b² − 4ac governs the roots.';
          arcMessages = [
            ...arcMessages,
            {
              id: 'm-arc-3',
              conversationId: 'c1',
              role: 'assistant',
              content: replyText,
              reasoning: null,
              toolCalls: [
                {
                  id: 'tc-make-cards',
                  name: 'make',
                  summary: 'Created flashcards Quadratic Formulas',
                  explainerId: 'exp-arc-cards',
                  ok: true,
                },
              ],
              attachments: [],
              createdAt: 103,
            },
          ];
          setTimeout(() => {
            sendSse('didactum:tutor-event', {
              type: 'tool_started',
              conversation_id: 'c1',
              tool_id: 'tc-make-cards',
              name: 'make',
              kind: 'flashcards',
            });
            sendSse('didactum:tutor-event', {
              type: 'text_delta',
              conversation_id: 'c1',
              delta: replyText,
            });
            sendSse('didactum:tutor-event', {
              type: 'tool_finished',
              conversation_id: 'c1',
              record: {
                id: 'tc-make-cards',
                name: 'make',
                summary: 'Created flashcards Quadratic Formulas',
                explainerId: 'exp-arc-cards',
                ok: true,
              },
            });
            sendSse('didactum:library-changed', {
              explainerId: 'exp-arc-cards',
              slug: 'quadratic-formulas',
              version: 1,
              fresh: true,
              title: 'Quadratic Formulas',
              kind: 'flashcards',
            });
            sendSse('didactum:tutor-event', {
              type: 'done',
              conversation_id: 'c1',
              message_id: 'm-arc-3',
            });
          }, 40);
          return { continued: true };
        }
        return {};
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

    // Static files from assets/ (kit.css, stage.css, stage.js) for real iframe explainer verification
    if (url.pathname.startsWith('/__assets/')) {
      const assetName = url.pathname.slice('/__assets/'.length);
      if (assetName.includes('..') || assetName.includes('/')) {
        res.writeHead(400);
        res.end('Bad asset');
        return;
      }
      const assetPath = join(ROOT, 'assets', assetName);
      if (!existsSync(assetPath)) {
        res.writeHead(404);
        res.end('Asset not found');
        return;
      }
      const ext = extname(assetPath).toLowerCase();
      res.writeHead(200, {
        'Content-Type': MIME_TYPES[ext] || 'application/octet-stream',
        'Access-Control-Allow-Origin': '*',
      });
      res.end(readFileSync(assetPath));
      return;
    }

    // Compiled-kind and real-lesson HTML fixtures with the page assets injected
    const fixture = url.pathname.match(/^\/__fixture\/(kinds|solar)\/([^/]+)$/);
    if (fixture) {
      const [, folder, name] = fixture;
      if (!/^[a-z0-9-]+\.html$/.test(name)) {
        res.writeHead(400);
        res.end('Bad fixture');
        return;
      }
      const fixturePath = join(ROOT, 'scripts', 'fixtures', folder, name);
      if (!existsSync(fixturePath)) {
        res.writeHead(404);
        res.end('Fixture not found');
        return;
      }
      const reqTheme = url.searchParams.get('theme') === 'dark' ? 'dark' : 'light';
      const reqSkin = ['classic', 'modern', 'minimalist'].includes(url.searchParams.get('skin') || '')
        ? url.searchParams.get('skin')
        : 'classic';
      const boot = JSON.stringify({
        protocol: 2,
        offline: true,
        appOrigins: [],
        explainerId: `fixture-${name}`,
        slug: name.replace(/\.html$/, ''),
        version: 1,
        theme: reqTheme,
        skin: reqSkin,
        state: {},
        store: {},
      });
      const inject = [
        '<link rel="stylesheet" href="/__assets/kit.css">',
        `<script>window.__DIDACTUM__=${boot};</script>`,
        '<script src="/__assets/runtime.js"></script>',
        '<script src="/__assets/kit.js"></script>',
        '<script src="/__assets/solve.js"></script>',
      ];
      let html = readFileSync(fixturePath, 'utf8');
      if (html.includes('<didactum-stage')) {
        inject.push('<link rel="stylesheet" href="/__assets/stage.css">', '<script defer src="/__assets/stage.js"></script>');
      }
      html = html.replace(/<html\b([^>]*)>/i, `<html$1 data-theme="${reqTheme}" data-skin="${reqSkin}">`);
      html = html.replace(/<\/head>/i, `${inject.join('\n')}\n</head>`);
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(html);
      return;
    }

    if (url.pathname === '/__fixture/arc-quiz.html' || url.pathname === '/__fixture/arc-cards.html') {
      const isQuiz = url.pathname === '/__fixture/arc-quiz.html';
      const kitCss = readFileSync(join(ROOT, 'assets', 'kit.css'), 'utf8');
      const runtimeJs = readFileSync(join(ROOT, 'assets', 'runtime.js'), 'utf8').replaceAll('</script', '<\\/script');
      const kitJs = readFileSync(join(ROOT, 'assets', 'kit.js'), 'utf8').replaceAll('</script', '<\\/script');
      const boot = JSON.stringify({
        protocol: 2,
        offline: false,
        appOrigins: [originUrl],
        explainerId: isQuiz ? 'exp-arc-quiz' : 'exp-arc-cards',
        slug: isQuiz ? 'quadratic-roots-check' : 'quadratic-formulas',
        version: 1,
        theme,
        skin,
        state: {},
        store: {},
      });
      const bodyMarkup = isQuiz
        ? `<header class="dk-hero"><h1>Quadratic Roots Check</h1><p>Intermediate · Check your grasp of roots and the discriminant.</p></header>
<didactum-quiz data-title="Quadratic Roots Check"><script type="application/json">${JSON.stringify([
            {
              concept: 'roots',
              q: 'If (x − 2)(x + 5) = 0, what are the roots?',
              options: ['x = 2 and x = -5', 'x = -2 and x = 5'],
              answer: 0,
              explanation: 'Set each linear factor to zero.',
            },
            {
              concept: 'discriminant',
              q: 'What does b² − 4ac < 0 tell you about real roots?',
              options: ['Two distinct real roots', 'No real roots'],
              answer: 1,
              explanation: 'A negative discriminant leaves no real square root.',
            },
          ])}</script></didactum-quiz>`
        : `<header class="dk-hero"><h1>Quadratic Formulas</h1><p>2 cards · Tap a card to flip.</p></header>
<didactum-flashcards data-title="Quadratic Formulas"><script type="application/json">${JSON.stringify([
            { front: 'Discriminant formula', back: 'Δ = b² − 4ac', hint: 'Under the square root' },
            { front: 'When Δ < 0', back: 'Zero real roots (two complex conjugates)', hint: 'Think about √Δ' },
          ])}</script></didactum-flashcards>`;
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(`<!doctype html>
<html lang="en" dir="ltr" data-theme="${theme}" data-skin="${skin}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>${kitCss}</style>
<script>window.__DIDACTUM__=${boot};</script>
<script>${runtimeJs}</script>
<script>${kitJs}</script>
<title>${isQuiz ? 'Quadratic Roots Check' : 'Quadratic Formulas'}</title>
</head>
<body><main class="dk-page">${bodyMarkup}</main></body>
</html>`);
      return;
    }

    // Real full-bleed HTML explainer page (reproduces Balancing Organic Chemistry Equations with kit.css)
    if (url.pathname === '/__fixture/chemistry.html') {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(`<!doctype html>
<html lang="en" data-theme="light" data-skin="modern">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="stylesheet" href="/__assets/kit.css">
<title>Balancing Organic Chemistry Equations</title>
<style>
  body { margin: 0; padding: 0; background: #F5F1E8; color: #15251F; font-family: -apple-system, system-ui, sans-serif; line-height: 1.55; }
  header { background: #15251F; color: #F5F1E8; padding: 2rem 1.25rem 1.5rem; text-align: center; }
  header h1 { margin: 0 0 .35rem; font-size: 1.9rem; color: #60a5fa; }
  header .kicker { color: #F7D16C; text-transform: uppercase; letter-spacing: .18em; font-size: .72rem; font-weight: 700; }
  main { max-width: 60rem; margin: 0 auto; padding: 1.5rem 1.25rem 3rem; }
  .card { background: #fffdf7; border: 1px solid #d8d0bf; border-radius: 12px; padding: 1.25rem; margin: 1rem 0; }
</style>
</head>
<body>
<header>
  <div class="kicker">ORGANIC CHEMISTRY</div>
  <h1>Balancing Equations</h1>
  <p>Atoms are never created or destroyed — only rearranged.</p>
</header>
<main>
  <div class="card"><strong>1. Never touch subscripts.</strong> Changing H<sub>2</sub>O to H<sub>3</sub>O changes the substance.</div>
  <div class="card"><strong>2. Only change coefficients.</strong> 2H<sub>2</sub>O is two water molecules.</div>
</main>
</body>
</html>`);
      return;
    }

    // Real saved <didactum-stage> HTML page (reproduces Band to car radio with sync <script> in <head>!)
    if (url.pathname === '/__fixture/band-radio-stage.html') {
      const stageOps = [
        { stageId: 's-band', seq: 1, ir: 1, frame: '', ops: [{ op: 'scene', title: 'Band to car radio' }] },
        { stageId: 's-band', seq: 2, ir: 1, frame: '', ops: [{ op: 'put', id: 'band', label: 'Musician', place: { at: 'auto' } }] },
        { stageId: 's-band', seq: 3, ir: 1, frame: '', ops: [{ op: 'text', id: 't1', text: 'Chemical → Kinetic', place: { at: 'rel', rel: 'below', of: 'band' } }, { op: 'link', id: 'band>t1', from: 'band', to: 't1', label: '' }, { op: 'beat', n: 1 }] },
        { stageId: 's-band', seq: 4, ir: 1, frame: '', ops: [{ op: 'put', id: 'inst', label: 'Instrument', place: { at: 'rel', rel: 'right-of', of: 'band' } }, { op: 'link', id: 'band>inst', from: 'band', to: 'inst', label: 'motion' }, { op: 'beat', n: 2 }] },
        { stageId: 's-band', seq: 5, ir: 1, frame: '', ops: [{ op: 'put', id: 'mic', label: 'Microphone', place: { at: 'rel', rel: 'right-of', of: 'inst' } }, { op: 'link', id: 'inst>mic', from: 'inst', to: 'mic', label: 'sound' }, { op: 'beat', n: 3 }] },
        { stageId: 's-band', seq: 6, ir: 1, frame: '', ops: [{ op: 'put', id: 'tower', label: 'Radio tower', place: { at: 'rel', rel: 'right-of', of: 'mic' } }, { op: 'link', id: 'mic>tower', from: 'mic', to: 'tower', label: 'signal' }, { op: 'beat', n: 4 }] },
        { stageId: 's-band', seq: 7, ir: 1, frame: '', ops: [{ op: 'put', id: 'ant', label: 'Car antenna', place: { at: 'rel', rel: 'below', of: 't1' } }, { op: 'link', id: 'tower>ant', from: 'tower', to: 'ant', label: 'EM wave' }, { op: 'beat', n: 5 }] },
        { stageId: 's-band', seq: 8, ir: 1, frame: '', ops: [{ op: 'put', id: 'radio', label: 'Car radio', place: { at: 'rel', rel: 'right-of', of: 'ant' } }, { op: 'link', id: 'ant>radio', from: 'ant', to: 'radio', label: 'weak signal' }, { op: 'beat', n: 6 }] },
        { stageId: 's-band', seq: 9, ir: 1, frame: '', ops: [{ op: 'put', id: 'spk', label: 'Car speaker', place: { at: 'rel', rel: 'right-of', of: 'radio' } }, { op: 'link', id: 'radio>spk', from: 'radio', to: 'spk', label: 'current' }, { op: 'beat', n: 7 }] },
        { stageId: 's-band', seq: 10, ir: 1, frame: '', ops: [{ op: 'put', id: 'ear', label: 'Your ear', place: { at: 'rel', rel: 'right-of', of: 'spk' } }, { op: 'link', id: 'spk>ear', from: 'spk', to: 'ear', label: 'air wave' }, { op: 'beat', n: 8 }] },
      ];
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(`<!doctype html>
<html lang="en" dir="ltr" data-theme="light" data-skin="modern">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="stylesheet" href="/__assets/kit.css">
<link rel="stylesheet" href="/__assets/stage.css">
<script src="/__assets/stage.js"></script>
<title>Band to car radio</title>
<style>html,body{height:100%;margin:0;padding:0}</style>
</head>
<body>
<didactum-stage data-ir="1">
<script type="application/json">${JSON.stringify(stageOps)}</script>
</didactum-stage>
</body>
</html>`);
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
    setArcHandover(enabled) {
      arcHandoverMode = enabled;
      arcMessages = enabled
        ? [
            {
              id: 'm-arc-1',
              conversationId: 'c1',
              role: 'user',
              content: 'Teach me quadratic roots and the discriminant.',
              reasoning: null,
              toolCalls: [],
              attachments: [],
              createdAt: 100,
            },
            {
              id: 'm-arc-2',
              conversationId: 'c1',
              role: 'assistant',
              content: 'We checked the parabola on the board. Try this quick check next.',
              reasoning: null,
              toolCalls: [
                {
                  id: 'tc-make-quiz',
                  name: 'make',
                  summary: 'Created quiz Quadratic Roots Check',
                  explainerId: 'exp-arc-quiz',
                  ok: true,
                },
              ],
              attachments: [],
              createdAt: 101,
            },
          ]
        : [];
    },
    async start() {
      await new Promise((r) => server.listen(0, '127.0.0.1', r));
      const addr = server.address();
      originUrl = `http://127.0.0.1:${addr.port}`;
      return originUrl;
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
      const header = sheet.querySelector('.ls-head');
      const dock = sheet.querySelector('.ls-bottom-dock');
      if (vp.right > window.innerWidth + 1) {
        issues.push(`Sheet viewport overflows window right edge (vp.right=${Math.round(vp.right)} > innerWidth=${window.innerWidth})`);
      }
      if (header) {
        const hr = header.getBoundingClientRect();
        if (minTop < hr.bottom - vp.top - 4) {
          issues.push(`Content overlaps top header bar (content top=${minTop}px < header bottom=${Math.round(hr.bottom - vp.top)}px)`);
        }
        const actions = header.querySelector('.stage-actions');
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

/** Boxes piled on each other, and link labels on a box or an arrowhead. Runs in the page. */
function boardCollisions() {
  const found = [];
  const rect = (el) => el.getBoundingClientRect();
  const hit = (a, b) => a.left < b.right - 0.5 && b.left < a.right - 0.5 && a.top < b.bottom - 0.5 && b.top < a.bottom - 0.5;
  const within = (a, b) => a.left >= b.left && a.right <= b.right && a.top >= b.top && a.bottom <= b.bottom;
  const boxes = [...document.querySelectorAll('.ds-node .ds-box')].map(rect);
  if (boxes.some((a, i) => boxes.slice(i + 1).some((b) => hit(a, b) && !within(a, b) && !within(b, a)))) {
    found.push('boxes overlap');
  }
  // 14x14 scene px, centred 5 px back from where each route ends.
  const heads = [...document.querySelectorAll('.ds-link polyline')].map((line) => {
    const points = [...line.points];
    const end = points[points.length - 1];
    const from = points[points.length - 2];
    const back = 5 / (Math.hypot(end.x - from.x, end.y - from.y) || 1);
    const to = line.getScreenCTM();
    const at = new DOMPoint(end.x - (end.x - from.x) * back, end.y - (end.y - from.y) * back).matrixTransform(to);
    const half = 7 * to.a;
    return { left: at.x - half, right: at.x + half, top: at.y - half, bottom: at.y + half };
  });
  for (const label of document.querySelectorAll('.ds-link text')) {
    if (!label.textContent.trim()) continue;
    const words = rect(label);
    // A label may sit wholly inside a container, never on a leaf box or across an edge.
    const onBox = boxes.some(
      (box) => hit(words, box) && !(within(words, box) && boxes.some((kid) => kid !== box && within(kid, box))),
    );
    if (onBox) found.push(`label "${label.textContent}" sits on a box`);
    if (heads.some((head) => hit(words, head))) found.push(`label "${label.textContent}" sits on an arrowhead`);
  }
  return found;
}

/** The board as it opens, then as it stands once the bet is locked and every held beat is out. */
async function checkBet(page, shotPath) {
  const found = await page.evaluate(boardCollisions);
  const lock = page.locator('.ds-handle-lock');
  const box = await lock.boundingBox().catch(() => null);
  if (!box || box.y + box.height > page.viewportSize().height) found.push('Lock in is not above the fold');
  if (!box) return found;
  await lock.click();
  const settled = await page
    .waitForFunction(
      () => {
        const [now, total] = (document.querySelector('.ds-beat')?.textContent || '').split('/').map(Number);
        const drawn = document.querySelector('didactum-stage')?.innerHTML;
        const seen = (window.__settle ??= { drawn: null, since: 0 });
        if (seen.drawn !== drawn) Object.assign(seen, { drawn, since: performance.now() });
        return total > 0 && now === total && performance.now() - seen.since > 1500;
      },
      null,
      { timeout: 30000, polling: 100 },
    )
    .then(() => true, () => false);
  if (!settled) found.push('the beats after the bet never settled');
  await page.screenshot({ path: shotPath, fullPage: true });
  return [...found, ...(await page.evaluate(boardCollisions)).map((issue) => `after the bet: ${issue}`)];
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
      // A board with no shader is drawn by the lesson runtime, not the Living Sheet.
      const boardIssues = await page.evaluate(() => {
        const found = [];
        const cards = [...document.querySelectorAll('didactum-stage .ds-svg-card svg')];
        if (cards.length !== 2) found.push(`Live board shows ${cards.length} of 2 drawings`);
        const surface = document.querySelector('[data-stage-live="true"]')?.getBoundingClientRect();
        if (cards.some((c) => surface && c.getBoundingClientRect().right > surface.right + 1)) {
          found.push('A drawing overflows the live board');
        }
        if (document.documentElement.scrollWidth > window.innerWidth + 2) found.push('Live board page scrolls sideways');
        return found;
      });
      results.push({
        label: '08_dark_classic_coexist_1280x800',
        present: true,
        viewport: { width: 1280, height: 800 },
        itemCount: 2,
        canvases: [],
        issues: boardIssues,
      });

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

    // ---- Scenario 6: Real Full-Bleed HTML Lesson (`kit.css` + `body { margin: 0 }` — ZERO right dead space!) ----
    {
      const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 2 });
      const page = await context.newPage();
      page.on('pageerror', (err) => consoleErrors.push(`pageerror: ${err.message}`));
      await page.goto(`${baseUrl}/__fixture/chemistry.html`, { waitUntil: 'networkidle' });
      await page.waitForTimeout(250);
      await page.screenshot({ path: join(opts.outDir, '11_real_iframe_chemistry_fullbleed_1280x800.png') });
      const chemCheck = await page.evaluate(() => {
        const bodyR = document.body.getBoundingClientRect();
        const headR = document.querySelector('header')?.getBoundingClientRect();
        const issues = [];
        if (bodyR.width < window.innerWidth - 2) {
          issues.push(`Right deadspace on HTML lesson body: width=${Math.round(bodyR.width)} < innerWidth=${window.innerWidth}`);
        }
        if (!headR || headR.width < window.innerWidth - 2) {
          issues.push(`Right deadspace on full-bleed header: width=${Math.round(headR?.width || 0)} < innerWidth=${window.innerWidth}`);
        }
        return { bodyW: Math.round(bodyR.width), headerW: Math.round(headR?.width || 0), issues };
      });
      results.push({
        label: '11_real_iframe_chemistry_fullbleed_1280x800',
        present: true,
        viewport: { width: 1280, height: 800 },
        itemCount: 2,
        canvases: [],
        issues: chemCheck.issues,
      });
      await context.close();
    }

    // ---- Scenario 7: Real Saved <didactum-stage> (`Band to car radio` with sync <script> in <head>!) ----
    {
      const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 2 });
      const page = await context.newPage();
      page.on('pageerror', (err) => consoleErrors.push(`pageerror: ${err.message}`));
      await page.goto(`${baseUrl}/__fixture/band-radio-stage.html`, { waitUntil: 'networkidle' });
      await page.waitForTimeout(350);
      await page.screenshot({ path: join(opts.outDir, '12_real_iframe_stage_band_radio_1280x800.png') });
      const stageCheck = await page.evaluate(() => {
        const issues = [];
        const stage = document.querySelector('didactum-stage');
        if (!stage) return { nodes: 0, issues: ['didactum-stage missing'] };
        const nodes = stage.querySelectorAll('g.ds-node').length;
        const beat = stage.querySelector('.ds-beat')?.textContent?.trim() || '';
        const shellR = stage.querySelector('.ds-shell')?.getBoundingClientRect();
        const waitEl = stage.querySelector('.ds-wait');
        const huntEl = stage.querySelector('.ds-hunt');
        const statusEl = stage.querySelector('.ds-status');
        if (nodes < 8) issues.push(`Stage failed to hydrate nodes (got ${nodes}, expected >= 8)`);
        if (beat !== '8/8') issues.push(`Stage beat readout wrong: "${beat}" (expected "8/8")`);
        if (!shellR || shellR.width < window.innerWidth - 4) {
          issues.push(`Stage has right deadspace: shellW=${Math.round(shellR?.width || 0)} < innerWidth=${window.innerWidth}`);
        }
        if (waitEl && waitEl.getBoundingClientRect().height > 0) issues.push('Hidden .ds-wait bar rendered visibly!');
        if (huntEl && huntEl.getBoundingClientRect().height > 0) issues.push('Hidden .ds-hunt bar rendered visibly!');
        if (statusEl && statusEl.getBoundingClientRect().height > 0 && statusEl.textContent?.trim() === 'Live') {
          issues.push('Misleading "Live" pill rendered on saved stage!');
        }
        return { nodes, beat, issues };
      });
      results.push({
        label: '12_real_iframe_stage_band_radio_1280x800',
        present: true,
        viewport: { width: 1280, height: 800 },
        itemCount: stageCheck.nodes,
        canvases: [],
        issues: stageCheck.issues,
      });
      await context.close();
    }

    // ---- Scenarios 8-11: Compiled Kinds (notebook, test before/after, cheatsheet, slideshow) x 4 modes (16 screenshots) ----
    const kindVariants = [
      { suffix: 'light', fileSuffix: '', theme: 'light', skin: 'classic', reducedMotion: 'no-preference', rtl: false },
      { suffix: 'dark', fileSuffix: '', theme: 'dark', skin: 'classic', reducedMotion: 'no-preference', rtl: false },
      { suffix: 'ar_rtl', fileSuffix: '-ar', theme: 'light', skin: 'modern', reducedMotion: 'no-preference', rtl: true },
      { suffix: 'reduced_motion', fileSuffix: '', theme: 'dark', skin: 'modern', reducedMotion: 'reduce', rtl: false },
    ];

    async function runKindCheck(kind, seqBase, verifyFn) {
      for (let idx = 0; idx < kindVariants.length; idx++) {
        const v = kindVariants[idx];
        const seq = String(seqBase + idx).padStart(2, '0');
        const label = `${seq}_kind_${kind}_${v.suffix}_1280x800`;
        const context = await browser.newContext({
          viewport: { width: 1280, height: 800 },
          deviceScaleFactor: 2,
          reducedMotion: v.reducedMotion,
        });
        const page = await context.newPage();
        page.on('pageerror', (err) => consoleErrors.push(`${label} pageerror: ${err.message}`));
        await page.goto(
          `${baseUrl}/__fixture/kinds/${kind}${v.fileSuffix}.html?theme=${v.theme}&skin=${v.skin}`,
          { waitUntil: 'networkidle' },
        );
        await page.waitForTimeout(300);
        const check = await verifyFn(page, v, join(opts.outDir, `${label}.png`));
        results.push({
          label,
          present: true,
          viewport: { width: 1280, height: 800 },
          itemCount: check.itemCount,
          canvases: [],
          issues: check.issues,
        });
        await context.close();
      }
    }

    await runKindCheck('notebook', 13, async (page, v, shotPath) => {
      await page.screenshot({ path: shotPath });
      return page.evaluate((expectRtl) => {
        const issues = [];
        const cells = document.querySelectorAll('section.dk-cell').length;
        if (cells < 3) issues.push(`Notebook missing cells (got ${cells})`);
        if (!document.querySelector('didactum-stepper button')) issues.push('Notebook stepper did not hydrate');
        if (!document.querySelector('didactum-solve input')) issues.push('Notebook solve did not hydrate');
        if (document.documentElement.scrollWidth > window.innerWidth + 2) {
          issues.push(`Notebook horizontal overflow: ${document.documentElement.scrollWidth} > ${window.innerWidth}`);
        }
        if (expectRtl && document.documentElement.getAttribute('dir') !== 'rtl') {
          issues.push('Arabic notebook missing dir="rtl"');
        }
        return { itemCount: cells, issues };
      }, v.rtl);
    });

    await runKindCheck('test', 17, async (page, v, shotPath) => {
      const preIssues = await page.evaluate((expectRtl) => {
        const issues = [];
        const exam = document.querySelector('didactum-test');
        if (!exam) return ['didactum-test missing'];
        if (exam.querySelector('.dkx-right') || exam.querySelector('.dkx-wrong')) {
          issues.push('Test revealed correctness before submit');
        }
        if (!exam.querySelector('input[type="radio"]')) issues.push('Test choice radio missing');
        if (document.documentElement.scrollWidth > window.innerWidth + 2) {
          issues.push(`Test pre-submit overflow: ${document.documentElement.scrollWidth} > ${window.innerWidth}`);
        }
        if (expectRtl && document.documentElement.getAttribute('dir') !== 'rtl') {
          issues.push('Arabic test missing dir="rtl"');
        }
        return issues;
      }, v.rtl);

      // Answer first question; capture pre-submit on light and reduced_motion, post-submit on dark and ar_rtl.
      const firstRadio = page.locator('didactum-test input[type="radio"]').first();
      if (await firstRadio.count()) await firstRadio.check();
      const captureBefore = v.suffix === 'light' || v.suffix === 'reduced_motion';
      if (captureBefore) {
        await page.waitForTimeout(150);
        await page.screenshot({ path: shotPath });
      }
      const submitBtn = page.locator('didactum-test .dkx-test-foot > button').last();
      await submitBtn.click();
      await page.waitForTimeout(200);
      if (!captureBefore) {
        await page.screenshot({ path: shotPath });
      }
      const post = await page.evaluate(() => {
        const issues = [];
        const exam = document.querySelector('didactum-test');
        const score = exam?.querySelector('.dkx-test-score')?.textContent?.trim() || '';
        const concepts = exam?.querySelectorAll('.dkx-test-concepts li').length || 0;
        if (!score) issues.push('Test score missing after submit');
        if (concepts < 1) issues.push('Test concept breakdown missing after submit');
        if (document.documentElement.scrollWidth > window.innerWidth + 2) {
          issues.push(`Test post-submit overflow: ${document.documentElement.scrollWidth} > ${window.innerWidth}`);
        }
        return { itemCount: concepts, issues };
      });
      return { itemCount: post.itemCount, issues: [...preIssues, ...post.issues] };
    });

    await runKindCheck('cheatsheet', 21, async (page, v, shotPath) => {
      await page.screenshot({ path: shotPath });
      return page.evaluate((expectRtl) => {
        const issues = [];
        const sheet = document.querySelector('section.dk-sheet');
        const sections = document.querySelectorAll('.dk-sheet-section').length;
        if (!sheet || sections < 2) issues.push(`Cheatsheet missing sections (got ${sections})`);
        if (sheet) {
          const cols = getComputedStyle(sheet).gridTemplateColumns.split(' ').filter(Boolean).length;
          if (cols < 2) issues.push(`Cheatsheet did not lay out in 2 columns (got ${cols})`);
        }
        if (document.querySelectorAll('.dk-trap').length < 1) issues.push('Cheatsheet trap callout missing');
        if (document.documentElement.scrollWidth > window.innerWidth + 2) {
          issues.push(`Cheatsheet horizontal overflow: ${document.documentElement.scrollWidth} > ${window.innerWidth}`);
        }
        if (expectRtl && document.documentElement.getAttribute('dir') !== 'rtl') {
          issues.push('Arabic cheatsheet missing dir="rtl"');
        }
        return { itemCount: sections, issues };
      }, v.rtl);
    });

    await runKindCheck('slideshow', 25, async (page, v, shotPath) => {
      await page.screenshot({ path: shotPath });
      return page.evaluate((expectRtl) => {
        const issues = [];
        const deck = document.querySelector('didactum-deck');
        const active = deck?.querySelector('didactum-slide.is-active');
        const hud = deck?.querySelector('.dkx-hud');
        if (!deck || !active || !hud) issues.push('Slideshow deck did not hydrate');
        if (document.documentElement.scrollWidth > window.innerWidth + 2) {
          issues.push(`Slideshow horizontal overflow: ${document.documentElement.scrollWidth} > ${window.innerWidth}`);
        }
        if (expectRtl && document.documentElement.getAttribute('dir') !== 'rtl') {
          issues.push('Arabic slideshow missing dir="rtl"');
        }
        return { itemCount: deck?.querySelectorAll('didactum-slide').length || 0, issues };
      }, v.rtl);
    });

    // ---- Scenario 12: arc-handover (quiz submitted, continuation arrives while result is on screen) ----
    {
      mock.setArcHandover(true);
      const { context, page } = await openApp('light', 'modern', 1280, 800);
      await page.locator('.rail-section.chats button.rail-item', { hasText: 'Quadratic roots intuition' }).click({ timeout: 8000 });
      await page.locator('iframe.is-ready').waitFor({ state: 'attached', timeout: 8000 });
      const quizFrame = page.frameLocator('iframe');
      const questions = quizFrame.locator('.dkx-question');
      await questions.nth(0).locator('.dkx-option').nth(0).waitFor({ state: 'visible', timeout: 8000 });
      await questions.nth(0).locator('.dkx-option').nth(0).click({ timeout: 8000 });
      await questions.nth(1).locator('.dkx-option').nth(0).click({ timeout: 8000 });
      await questions.nth(1).locator('.dkx-option').nth(1).click({ timeout: 8000 });

      await page.locator('.pane-line').waitFor({ state: 'visible', timeout: 8000 });
      await page.locator('.stage-quiz-next').waitFor({ state: 'visible', timeout: 8000 });
      await page.waitForTimeout(300);

      await page.screenshot({ path: join(opts.outDir, '29_arc_handover_announced_1280x800.png') });
      const announcedIssues = await page.evaluate(() => {
        const issues = [];
        const paneLine = document.querySelector('.pane-line');
        const quizBar = document.querySelector('.stage-quiz-next');
        const userMsgs = document.querySelectorAll('.msg.msg-user').length;
        if (!paneLine || !paneLine.textContent?.includes('Quadratic Formulas')) {
          issues.push('PaneLine announcement for Quadratic Formulas missing');
        }
        if (!quizBar) issues.push('Quiz result bar disappeared during continuation handover');
        if (paneLine) {
          const r = paneLine.getBoundingClientRect();
          if (r.right > window.innerWidth + 2 || r.left < -2) {
            issues.push(`PaneLine clipped horizontally (${Math.round(r.left)}..${Math.round(r.right)})`);
          }
        }
        if (document.documentElement.scrollWidth > window.innerWidth + 2) {
          issues.push(`arc-handover announced overflow: ${document.documentElement.scrollWidth} > ${window.innerWidth}`);
        }
        if (!document.body.innerText.includes('discriminant')) {
          issues.push('Continuation reply missing in chat');
        }
        if (userMsgs > 1) issues.push(`Unexpected extra learner message (${userMsgs})`);
        return issues;
      });
      const frameSummaryOk = await quizFrame.locator('.dkx-summary').isVisible();
      if (!frameSummaryOk) announcedIssues.push('Quiz summary inside iframe no longer visible');

      results.push({
        label: '29_arc_handover_announced_1280x800',
        present: true,
        viewport: { width: 1280, height: 800 },
        itemCount: 2,
        canvases: [],
        issues: announcedIssues,
      });

      await page.locator('.pane-line button', { hasText: 'Open' }).click();
      await page.waitForTimeout(350);
      await page.screenshot({ path: join(opts.outDir, '30_arc_handover_opened_1280x800.png') });
      const openedIssues = await page.evaluate(() => {
        const issues = [];
        if (document.querySelector('.pane-line')) issues.push('PaneLine remained visible after clicking Open');
        const headingEl = document.querySelector('.stage-title h1');
        const heading = headingEl?.textContent?.trim() || '';
        if (!heading.includes('Quadratic Formulas')) {
          issues.push(`Expected Quadratic Formulas on Stage after Open, got "${heading}"`);
        }
        if (headingEl) {
          const range = document.createRange();
          range.selectNodeContents(headingEl);
          const textW = range.getBoundingClientRect().width;
          const boxW = headingEl.getBoundingClientRect().width;
          if (textW > boxW + 1 || headingEl.scrollWidth > headingEl.clientWidth + 1) {
            issues.push(`Stage title "${heading}" truncated (text=${Math.round(textW)}, box=${Math.round(boxW)}, scroll=${headingEl.scrollWidth}, client=${headingEl.clientWidth})`);
          }
        }
        if (document.documentElement.scrollWidth > window.innerWidth + 2) {
          issues.push(`arc-handover opened overflow: ${document.documentElement.scrollWidth} > ${window.innerWidth}`);
        }
        return issues;
      });
      results.push({
        label: '30_arc_handover_opened_1280x800',
        present: true,
        viewport: { width: 1280, height: 800 },
        itemCount: 1,
        canvases: [],
        issues: openedIssues,
      });

      await context.close();
      mock.setArcHandover(false);
    }

    // Real lessons and boards in the 520px pane: nothing squeezed, clipped or piled up.
    for (const [index, theme] of ['light', 'dark'].entries()) {
      for (const name of ['lesson', 'board-faculae', 'board-energy']) {
        const label = `${31 + index}_solar_${name}_${theme}_520x800`;
        // Reduced motion releases every held beat on the lock, so the finished board can be measured.
        const context = await browser.newContext({ viewport: { width: 520, height: 800 }, deviceScaleFactor: 2, reducedMotion: 'reduce' });
        const page = await context.newPage();
        page.on('pageerror', (err) => consoleErrors.push(`${label} pageerror: ${err.message}`));
        await page.goto(`${baseUrl}/__fixture/solar/${name}.html?theme=${theme}`, { waitUntil: 'networkidle' });
        await page.waitForTimeout(500);
        await page.screenshot({ path: join(opts.outDir, `${label}.png`), fullPage: true });
        const issues =
          name === 'lesson'
            ? await page.evaluate(() => {
                const width = (el) => el.getBoundingClientRect().width;
                const narrow = [...document.querySelectorAll('h1,h2,h3,p,li')].filter(
                  (el) => el.textContent.trim().length > 12 && width(el) > 0 && width(el) < 90,
                ).length;
                const tallest = Math.max(...[...document.querySelectorAll('section,.dk-card')].map((el) => el.getBoundingClientRect().height));
                const found = [];
                if (narrow) found.push(`${narrow} text blocks narrower than 90px`);
                if (tallest >= 2500) found.push(`a section is ${Math.round(tallest)}px tall`);
                if (document.documentElement.scrollWidth > window.innerWidth) found.push('page scrolls sideways');
                return found;
              })
            : await checkBet(page, join(opts.outDir, `${label}_after_bet.png`));
        results.push({ label, present: true, viewport: { width: 520, height: 800 }, itemCount: 1, canvases: [], issues });
        await context.close();
      }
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
