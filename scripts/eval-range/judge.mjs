#!/usr/bin/env node
import { execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';

const AGY_BIN = '/opt/homebrew/bin/agy';

function parseArgs(argv) {
  const opts = {
    a: '',
    b: '',
    judges: ['claude', 'agy'],
    out: '',
    aa: false,
    gut: false,
    seed: 20261221,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--a' && argv[i + 1]) opts.a = path.resolve(argv[++i]);
    else if (arg === '--b' && argv[i + 1]) opts.b = path.resolve(argv[++i]);
    else if (arg === '--judges' && argv[i + 1]) {
      opts.judges = argv[++i].split(',').map((s) => s.trim()).filter(Boolean);
    } else if (arg === '--out' && argv[i + 1]) opts.out = path.resolve(argv[++i]);
    else if (arg === '--aa') opts.aa = true;
    else if (arg === '--gut') opts.gut = true;
    else if (arg === '--seed' && argv[i + 1]) opts.seed = Number.parseInt(argv[++i], 10) || opts.seed;
    else if (arg === '--help' || arg === '-h') {
      console.log('Usage: node scripts/eval-range/judge.mjs --a <armdir> [--b <armdir> | --aa | --gut] [--judges claude,agy] --out <dir>');
      process.exit(0);
    }
  }
  if (!opts.a || !opts.out || (!opts.b && !opts.aa && !opts.gut)) {
    console.error('Usage: node scripts/eval-range/judge.mjs --a <armdir> [--b <armdir> | --aa | --gut] [--judges claude,agy] --out <dir>');
    process.exit(2);
  }
  return opts;
}

function loadPlaywright() {
  const require = createRequire(import.meta.url);
  const npxRoot = path.join(os.homedir(), '.npm', '_npx');
  const npxCandidates = [];
  if (fs.existsSync(npxRoot)) {
    for (const entry of fs.readdirSync(npxRoot)) {
      const candidate = path.join(npxRoot, entry, 'node_modules', 'playwright');
      if (fs.existsSync(path.join(candidate, 'package.json'))) {
        try {
          const version = JSON.parse(fs.readFileSync(path.join(candidate, 'package.json'), 'utf8')).version || '0.0.0';
          npxCandidates.push({ candidate, version });
        } catch {
          // ignore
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
  for (const c of candidates) {
    try {
      const mod = require(c);
      if (mod?.webkit) return mod;
    } catch {
      // try next
    }
  }
  throw new Error('Playwright module not found. Set DIDACTUM_PLAYWRIGHT_PATH or install playwright.');
}

function findWebKitExecutable(pw) {
  try {
    const nativePath = pw.webkit.executablePath();
    if (nativePath && fs.existsSync(nativePath)) return undefined;
  } catch {
    // fallback
  }
  const cacheDir = path.join(os.homedir(), 'Library', 'Caches', 'ms-playwright');
  for (const folder of ['webkit-2388', 'webkit-2370', 'webkit-2359', 'webkit-2336']) {
    const runner = path.join(cacheDir, folder, 'pw_run.sh');
    if (fs.existsSync(runner)) return runner;
  }
  return undefined;
}

function pickAgyModel() {
  const out = execFileSync(AGY_BIN, ['models'], { encoding: 'utf8', timeout: 15000 });
  const ids = [];
  for (const raw of out.split('\n')) {
    const line = raw.split('\r').pop().trim();
    if (!line) continue;
    const tab = line.indexOf('\t');
    if (tab <= 0) continue;
    const id = line.slice(0, tab).trim();
    if (id) ids.push(id);
  }
  const preferred = ids.find((id) => /^gemini-.*-high$/i.test(id)) || ids.find((id) => /^gemini-/i.test(id)) || ids[0];
  if (!preferred) throw new Error('No model returned by agy models');
  return preferred;
}

function mulberry32(seed) {
  let t = seed >>> 0;
  return () => {
    t += 0x6d2b79f5;
    let x = Math.imul(t ^ (t >>> 15), 1 | t);
    x ^= x + Math.imul(x ^ (x >>> 7), 61 | x);
    return ((x ^ (x >>> 14)) >>> 0) / 4294967296;
  };
}

function listSubdirs(dir) {
  if (!fs.existsSync(dir)) return [];
  return fs.readdirSync(dir, { withFileTypes: true }).filter((d) => d.isDirectory()).map((d) => d.name).sort();
}

function collectArmTranscripts(armDir) {
  const map = new Map();
  for (const engine of listSubdirs(armDir)) {
    const eDir = path.join(armDir, engine);
    for (const promptId of listSubdirs(eDir)) {
      const pDir = path.join(eDir, promptId);
      for (const rep of listSubdirs(pDir)) {
        const tPath = path.join(pDir, rep, 'transcript.json');
        if (!fs.existsSync(tPath)) continue;
        map.set(`${engine}\t${promptId}\t${rep}`, {
          engine,
          promptId,
          rep,
          repDir: path.join(pDir, rep),
          transcript: JSON.parse(fs.readFileSync(tPath, 'utf8')),
        });
      }
    }
  }
  return map;
}

function cleanTutorMessage(content, toolNames) {
  let text = String(content || '').trim();
  text = text.replace(/<didactum_tool>[\s\S]*?<\/didactum_tool>/gi, '');
  text = text.replace(/<stage(?:\s+edit:[^>]*)?>[\s\S]*?<\/stage>/gi, '');
  for (const name of toolNames) {
    if (!name) continue;
    const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    text = text.replace(new RegExp(`\\b${escaped}\\b`, 'g'), '[tool]');
  }
  return text.trim();
}

function firstSentence(text) {
  const s = String(text || '').trim();
  const m = s.match(/^[\s\S]*?[.!?](?=\s|$)/);
  return m ? m[0].trim() : s.split('\n')[0].trim();
}

async function startHtmlServer() {
  const files = new Map();
  const server = http.createServer((req, res) => {
    const key = decodeURIComponent((req.url || '/').split('?')[0]);
    if (!files.has(key)) {
      res.writeHead(404);
      res.end('Not found');
      return;
    }
    res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
    res.end(files.get(key));
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  return {
    baseUrl: `http://127.0.0.1:${port}`,
    register(route, html) {
      files.set(route, html);
    },
    stop: () => new Promise((r) => server.close(r)),
  };
}

async function screenshotArtifacts(entry, label, outDir, browser, server) {
  const shots = [];
  const artifacts = entry.transcript.artifacts || [];
  if (artifacts.length === 0) return shots;
  const shotDir = path.join(outDir, 'screenshots', label);
  fs.mkdirSync(shotDir, { recursive: true });

  for (let i = 0; i < artifacts.length; i++) {
    const art = artifacts[i];
    if (!art.html_file) continue;
    const htmlPath = path.join(entry.repDir, art.html_file);
    if (!fs.existsSync(htmlPath)) continue;
    const route = `/${label}-${i + 1}.html`;
    server.register(route, fs.readFileSync(htmlPath, 'utf8'));

    const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 1 });
    const page = await context.newPage();
    try {
      await page.goto(`${server.baseUrl}${route}`, { waitUntil: 'networkidle', timeout: 15000 }).catch(() => {});
      await page.waitForTimeout(300);

      const shot1 = path.join(shotDir, `art-${i + 1}-0.png`);
      await page.screenshot({ path: shot1 });
      shots.push(shot1);

      const metrics = await page.evaluate(() => ({
        scrollHeight: Math.max(document.documentElement.scrollHeight, document.body?.scrollHeight || 0),
        innerHeight: window.innerHeight,
      }));
      const maxScroll = Math.max(0, metrics.scrollHeight - metrics.innerHeight);
      if (maxScroll > 40) {
        const y1 = Math.min(maxScroll, Math.round(metrics.innerHeight * 0.9));
        await page.evaluate((y) => window.scrollTo(0, y), y1);
        await page.waitForTimeout(150);
        const shot2 = path.join(shotDir, `art-${i + 1}-1.png`);
        await page.screenshot({ path: shot2 });
        shots.push(shot2);
      }
      if (maxScroll > metrics.innerHeight * 1.1) {
        const y2 = maxScroll;
        await page.evaluate((y) => window.scrollTo(0, y), y2);
        await page.waitForTimeout(150);
        const shot3 = path.join(shotDir, `art-${i + 1}-2.png`);
        await page.screenshot({ path: shot3 });
        shots.push(shot3);
      }
    } finally {
      await context.close();
    }
  }
  return shots;
}

function buildSessionData(entry, shots, gut) {
  const toolNames = (entry.transcript.tool_calls || []).map((t) => t.name);
  const msgs = (entry.transcript.messages || [])
    .filter((m) => m.role === 'assistant')
    .map((m) => cleanTutorMessage(m.content, toolNames))
    .filter(Boolean)
    .map((txt) => (gut ? firstSentence(txt) : txt));
  return {
    messages: msgs,
    screenshots: gut ? [] : shots,
  };
}

function formatSessionBlock(label, session) {
  const lines = [`Session ${label}:`];
  lines.push('Tutor messages:');
  if (session.messages.length === 0) {
    lines.push('(no tutor message)');
  } else {
    session.messages.forEach((m, idx) => lines.push(`[${idx + 1}] ${m}`));
  }
  lines.push('Screen screenshots (in order):');
  if (session.screenshots.length === 0) {
    lines.push('(none)');
  } else {
    session.screenshots.forEach((p, idx) => lines.push(`[${idx + 1}] ${p}`));
  }
  return lines.join('\n');
}

function buildJudgePrompt(requestText, sessionA, sessionB) {
  return [
    'Two tutoring sessions answer the same request from the same learner.',
    `Request: ${requestText}`,
    "Each session is the tutor's messages in order, then a screenshot of everything it put on screen, in order.",
    'Pick the session that leaves this learner better off. Weigh, in this order:',
    '1. Does it do what was asked? A quick question deserves a quick answer. A request to learn deserves a lesson.',
    '2. Does the learner think and do, or only watch and read?',
    '3. Does it go somewhere (understand, practise, check, keep), or stop after one thing?',
    '4. Is each thing on screen the right form for its job, correct, and worth its space?',
    'Length and the number of things made count for nothing by themselves.',
    'Reply with one line of JSON: {"better":"A" or "B","why":"one sentence"}',
    '',
    formatSessionBlock('A', sessionA),
    '',
    formatSessionBlock('B', sessionB),
  ].join('\n');
}

function parseVerdict(rawText) {
  const lines = String(rawText || '')
    .split('\n')
    .map((l) => l.trim())
    .filter(Boolean);
  for (let i = lines.length - 1; i >= 0; i--) {
    let line = lines[i].replace(/^```(?:json)?/i, '').replace(/```$/i, '').trim();
    if (!line.startsWith('{')) {
      const m = line.match(/\{[^{}]*"better"[^{}]*\}/);
      if (m) line = m[0];
    }
    try {
      const obj = JSON.parse(line);
      if (obj && (obj.better === 'A' || obj.better === 'B')) {
        return { better: obj.better, why: String(obj.why || '') };
      }
    } catch {
      // keep scanning upwards
    }
  }
  return null;
}

function runCommandAsync(bin, args, cwd, timeoutMs = 180000) {
  return new Promise((resolve) => {
    const proc = spawn(bin, args, { cwd, stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    const timer = setTimeout(() => {
      try {
        proc.kill('SIGTERM');
      } catch {
        // ignore
      }
    }, timeoutMs);
    proc.stdout.on('data', (d) => { stdout += d.toString(); });
    proc.stderr.on('data', (d) => { stderr += d.toString(); });
    proc.on('close', (code) => {
      clearTimeout(timer);
      resolve({ code, stdout, stderr });
    });
    proc.on('error', (err) => {
      clearTimeout(timer);
      resolve({ code: 1, stdout, stderr: err.message });
    });
  });
}

async function runJudgeCall(judgeName, promptText, outDir, agyModel, agyCwd) {
  if (judgeName === 'claude') {
    const args = ['-p', promptText, '--add-dir', outDir, '--allowedTools', 'Read', '--output-format', 'text'];
    const res = await runCommandAsync('claude', args, agyCwd, 180000);
    return parseVerdict(res.stdout);
  }
  if (judgeName === 'agy') {
    const args = [
      '--print',
      promptText,
      '--add-dir',
      outDir,
      '--model',
      agyModel,
      '--output-format',
      'stream-json',
      '--dangerously-skip-permissions',
      '--print-timeout',
      '180s',
    ];
    const res = await runCommandAsync(AGY_BIN, args, agyCwd, 195000);
    let responseText = '';
    let streamedText = '';
    for (const line of res.stdout.split('\n')) {
      const trimmed = line.trim();
      if (!trimmed.startsWith('{')) continue;
      try {
        const obj = JSON.parse(trimmed);
        if (obj.event === 'step_update' && obj.step_update?.step_type === 'agent_response' && obj.step_update.text_delta) {
          streamedText += obj.step_update.text_delta;
        }
        if (obj.event === 'result' && typeof obj.result?.response === 'string') {
          responseText = obj.result.response;
        }
      } catch {
        // ignore non-json
      }
    }
    return parseVerdict(responseText || streamedText || res.stdout);
  }
  throw new Error(`Unknown judge: ${judgeName}`);
}

function wilson95(wins, total) {
  if (total === 0) return { low: 0, high: 0 };
  const z = 1.96;
  const p = wins / total;
  const denom = 1 + (z * z) / total;
  const center = (p + (z * z) / (2 * total)) / denom;
  const half = (z * Math.sqrt((p * (1 - p)) / total + (z * z) / (4 * total * total))) / denom;
  return {
    low: Number(Math.max(0, center - half).toFixed(4)),
    high: Number(Math.min(1, center + half).toFixed(4)),
  };
}

function buildPairs(opts) {
  const aMap = collectArmTranscripts(opts.a);
  const pairs = [];
  if (opts.aa) {
    const byEnginePrompt = new Map();
    for (const entry of aMap.values()) {
      const key = `${entry.engine}\t${entry.promptId}`;
      if (!byEnginePrompt.has(key)) byEnginePrompt.set(key, []);
      byEnginePrompt.get(key).push(entry);
    }
    for (const list of byEnginePrompt.values()) {
      const r1 = list.find((e) => e.rep === '1');
      const r2 = list.find((e) => e.rep === '2');
      if (r1 && r2) {
        pairs.push({
          id: `${r1.engine}/${r1.promptId}/1v2`,
          request: r1.transcript.prompt.say,
          aEntry: r1,
          bEntry: r2,
          gutA: false,
        });
      }
    }
  } else if (opts.gut) {
    for (const [k, entry] of aMap.entries()) {
      pairs.push({
        id: k.replace(/\t/g, '/'),
        request: entry.transcript.prompt.say,
        aEntry: entry,
        bEntry: entry,
        gutA: true,
      });
    }
  } else {
    const bMap = collectArmTranscripts(opts.b);
    for (const [k, aEntry] of aMap.entries()) {
      const bEntry = bMap.get(k);
      if (!bEntry) continue;
      pairs.push({
        id: k.replace(/\t/g, '/'),
        request: aEntry.transcript.prompt.say,
        aEntry,
        bEntry,
        gutA: false,
      });
    }
  }
  return pairs;
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  fs.mkdirSync(opts.out, { recursive: true });
  const pairs = buildPairs(opts);
  if (pairs.length === 0) {
    if (opts.aa) {
      console.log('needs 2 reps');
      process.exit(0);
    }
    console.error('No matching pairs found to judge');
    process.exit(1);
  }

  const agyModel = opts.judges.includes('agy') ? pickAgyModel() : null;
  const agyCwd = fs.mkdtempSync(path.join(opts.out, 'agy-cwd-'));
  const pw = loadPlaywright();
  const executablePath = findWebKitExecutable(pw);
  const browser = await pw.webkit.launch({
    headless: true,
    ...(executablePath ? { executablePath } : {}),
  });
  const htmlServer = await startHtmlServer();

  const rng = mulberry32(opts.seed);
  const pairResults = [];
  let orderConsistentChecks = 0;
  let orderConsistentMatches = 0;
  let bWins = 0;
  let aWins = 0;
  let undecided = 0;

  try {
    for (let idx = 0; idx < pairs.length; idx++) {
      const pair = pairs[idx];
      const safeTag = pair.id.replace(/[^a-zA-Z0-9_-]+/g, '_');
      const aShots = pair.gutA ? [] : await screenshotArtifacts(pair.aEntry, `${safeTag}-a`, opts.out, browser, htmlServer);
      const bShots = pair.bEntry === pair.aEntry && !pair.gutA
        ? aShots
        : await screenshotArtifacts(pair.bEntry, `${safeTag}-b`, opts.out, browser, htmlServer);

      const sessionA = buildSessionData(pair.aEntry, aShots, pair.gutA);
      const sessionB = buildSessionData(pair.bEntry, bShots, false);

      const firstIsOriginalOrder = rng() < 0.5;
      const votes = [];
      for (const judgeName of opts.judges) {
        const orderVotes = [];
        for (const useFirstOrder of [firstIsOriginalOrder, !firstIsOriginalOrder]) {
          const left = useFirstOrder ? sessionA : sessionB;
          const right = useFirstOrder ? sessionB : sessionA;
          const promptText = buildJudgePrompt(pair.request, left, right);
          const parsed = await runJudgeCall(judgeName, promptText, opts.out, agyModel, agyCwd);
          if (!parsed) {
            votes.push({ judge: judgeName, order: useFirstOrder ? 'ab' : 'ba', vote: 'no-vote', why: '' });
            orderVotes.push('no-vote');
          } else {
            const mapped = parsed.better === 'A'
              ? (useFirstOrder ? 'a' : 'b')
              : (useFirstOrder ? 'b' : 'a');
            votes.push({ judge: judgeName, order: useFirstOrder ? 'ab' : 'ba', vote: mapped, why: parsed.why });
            orderVotes.push(mapped);
          }
        }
        if ((orderVotes[0] === 'a' || orderVotes[0] === 'b') && (orderVotes[1] === 'a' || orderVotes[1] === 'b')) {
          orderConsistentChecks += 1;
          if (orderVotes[0] === orderVotes[1]) orderConsistentMatches += 1;
        }
      }

      const validVotes = votes.filter((v) => v.vote === 'a' || v.vote === 'b');
      const aCount = validVotes.filter((v) => v.vote === 'a').length;
      const bCount = validVotes.filter((v) => v.vote === 'b').length;
      const minValid = votes.length >= 4 ? 3 : votes.length;

      let winner = 'undecided';
      if (validVotes.length >= minValid && aCount !== bCount) {
        winner = bCount > aCount ? 'b' : 'a';
      }
      if (winner === 'b') bWins += 1;
      else if (winner === 'a') aWins += 1;
      else undecided += 1;

      pairResults.push({
        id: pair.id,
        winner,
        votes,
      });
    }
  } finally {
    await browser.close();
    await htmlServer.stop();
    fs.rmSync(agyCwd, { recursive: true, force: true });
  }

  const total = pairs.length;
  const bPref = Number((bWins / total).toFixed(4));
  const ci = wilson95(bWins, total);
  const consistency = orderConsistentChecks > 0
    ? Number((orderConsistentMatches / orderConsistentChecks).toFixed(4))
    : 0;

  const summary = {
    mode: opts.aa ? 'aa' : opts.gut ? 'gut' : 'ab',
    judges: opts.judges,
    agy_model: agyModel,
    total_pairs: total,
    a_wins: aWins,
    b_wins: bWins,
    undecided,
    b_preference: bPref,
    wilson_95: ci,
    order_consistency: consistency,
    pairs: pairResults,
  };

  fs.writeFileSync(path.join(opts.out, 'judge.json'), JSON.stringify(summary, null, 2));
  console.log(`mode=${summary.mode} pairs=${total} a=${aWins} b=${bWins} undecided=${undecided} b_pref=${(bPref * 100).toFixed(1)}% CI95=[${(ci.low * 100).toFixed(1)}%, ${(ci.high * 100).toFixed(1)}%] order_consistency=${(consistency * 100).toFixed(1)}%`);
}

main().catch((err) => {
  console.error('[judge] ERROR:', err);
  process.exit(1);
});
