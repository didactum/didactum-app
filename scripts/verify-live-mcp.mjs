#!/usr/bin/env node
// Pre-release live MCP verification harness for unified `didactum-mcp`.
//
// Usage:
//   node scripts/verify-live-mcp.mjs [--standalone] [--attach] [--socket <control.sock>]
//                                    [--mcp-bin <path>]
//
// Verifies the single unified `didactum-mcp` binary over peer-authenticated `control.sock`:
// 1. Exposes the exact tool surface (`express`, `find`, `look`, `read`, `record`, `plan`, `make`, `see`)
//    and rejects removed `app_*` / `didactum_command` tools.
// 2. Full MCP primitives (`resources/list`, `resources/templates/list`, `resources/read`,
//    `prompts/list`, `prompts/get`), pre-reveal lie-rationale redaction, and spoiler stripping.
// 3. `see` answers cleanly over `control.sock` with the state line and zero PII.

import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '..');

/** Exact tool surface exposed by unified `didactum-mcp`. */
const EXPECTED_TOOLS = ['express', 'find', 'look', 'read', 'record', 'plan', 'make', 'see', 'show', 'wait', 'act'];
/** Also listed by a server that holds the sheets itself (`--standalone`). */
const STAGE_COMMAND_TOOLS = ['stage_explainer', 'stage_undo', 'stage_redo', 'stage_command_history'];

const STATE_LINE_ANY_RE =
  /^Didactum .+ · profile ".+"(?: · .+)* · kiosk (on|off) · you: (tutor reach|full control)$/;
const STATE_LINE_FULL_RE =
  /^Didactum .+ · profile ".+"(?: · .+)* · kiosk off · you: full control$/;
const STATE_LINE_FULL_LINE_RE =
  /^Didactum .+ · profile ".+"(?: · .+)* · kiosk off · you: full control$/m;
const STATE_LINE_TUTOR_RE =
  /^Didactum .+ · profile ".+"(?: · .+)* · kiosk (on|off) · you: tutor reach$/;
const STATE_LINE_TUTOR_KIOSK_OFF_RE =
  /^Didactum .+ · profile ".+"(?: · .+)* · kiosk off · you: tutor reach$/;

function printHelp() {
  console.log(
    [
      'Usage: node scripts/verify-live-mcp.mjs [case] [options]',
      '',
      'Cases:',
      '  lesson-by-mcp             Give an outside agent only didactum-mcp + l-procedure and verify plan + >=3 kinds',
      '',
      'Options:',
      '  --standalone              Run unified `didactum-mcp --standalone` directly (no headless spawn)',
      '  --attach                  Attach to a running Didactum instance via control.sock',
      '  --socket <path>           Explicit Unix-domain control.sock path',
      '  --mcp-bin <path>          Explicit path to the unified `didactum-mcp` binary',
      '  --app-bin <path>          Explicit path to the `didactum-desktop` binary (for --see/--act)',
      '  --see                     Launch a throwaway desktop app and prove `see` (state, s-ref, PNG)',
      '  --act                     Launch a throwaway desktop app and prove `act` (full click + NeedsAllow)',
      '  --show                    Launch a throwaway desktop app and prove `show` (open slideshow + slide 3)',
      '  --wait                    Launch a throwaway desktop app and prove `wait` (learner answer event)',
      '  -h, --help                Show this help message',
    ].join('\n'),
  );
}

function parseArgs(argv) {
  const opts = {
    caseName: null,
    standalone: false,
    attach: false,
    see: false,
    act: false,
    show: false,
    wait: false,
    socketPath: null,
    mcpBin: null,
    appBin: null,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--standalone') {
      opts.standalone = true;
    } else if (arg === '--attach') {
      opts.attach = true;
    } else if (arg === '--see') {
      opts.see = true;
    } else if (arg === '--act') {
      opts.act = true;
    } else if (arg === '--show') {
      opts.show = true;
    } else if (arg === '--wait') {
      opts.wait = true;
    } else if (arg === '--socket') {
      opts.socketPath = argv[++i] || null;
      if (!opts.socketPath) throw new Error('--socket requires a path');
    } else if (arg === '--mcp-bin') {
      opts.mcpBin = argv[++i] || null;
      if (!opts.mcpBin) throw new Error('--mcp-bin requires a path');
    } else if (arg === '--app-bin') {
      opts.appBin = argv[++i] || null;
      if (!opts.appBin) throw new Error('--app-bin requires a path');
    } else if (arg === '--help' || arg === '-h') {
      printHelp();
      process.exit(0);
    } else if (!arg.startsWith('-') && !opts.caseName) {
      if (arg === 'lesson-by-mcp') {
        opts.caseName = arg;
      } else {
        throw new Error(`Unknown case: ${arg}`);
      }
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return opts;
}

function canonicalDataDir() {
  const override = process.env.DIDACTUM_DATA_DIR?.trim();
  if (override) return override;
  const home = homedir();
  if (process.platform === 'darwin') {
    return join(home, 'Library', 'Application Support', 'didactum');
  }
  return join(home, '.local', 'share', 'didactum');
}

function discoverControlSock(opts) {
  if (opts.socketPath) return opts.socketPath;
  const envSock = process.env.DIDACTUM_CONTROL_SOCK?.trim();
  if (envSock && existsSync(envSock)) return envSock;
  const canonical = join(canonicalDataDir(), 'control.sock');
  if (existsSync(canonical)) return canonical;
  return null;
}

const MAX_SOCKET_PATH_LEN = 100; // macOS sockaddr_un.sun_path limit is 104 bytes incl. NUL

function cargoTargetDirs() {
  const envDir = process.env.CARGO_TARGET_DIR?.trim();
  return [envDir ? resolve(ROOT, envDir) : null, join(ROOT, 'target')].filter(Boolean);
}

function makeTempDataDir(prefix) {
  const base = tmpdir();
  const probe = join(base, `${prefix}XXXXXX`, 'control.sock');
  const root =
    process.platform !== 'win32' && Buffer.byteLength(probe) >= MAX_SOCKET_PATH_LEN ? '/tmp' : base;
  return mkdtempSync(join(root, prefix));
}

function findMcpBinary(explicitPath) {
  const envBin = process.env.DIDACTUM_MCP_BIN?.trim();
  const targetBins = cargoTargetDirs().flatMap((dir) => [
    join(dir, 'debug', 'didactum-mcp'),
    join(dir, 'release', 'didactum-mcp'),
  ]);
  const candidates = [
    explicitPath,
    envBin,
    ...targetBins,
    join(ROOT, 'crates', 'didactum-mcp', 'target', 'debug', 'didactum-mcp'),
    join(ROOT, 'crates', 'didactum-mcp', 'target', 'release', 'didactum-mcp'),
  ].filter(Boolean);

  for (const p of candidates) {
    if (existsSync(p)) return p;
  }
  throw new Error(
    "Unified binary 'didactum-mcp' not found. Build it with: CARGO_BUILD_JOBS=2 cargo build --manifest-path crates/didactum-mcp/Cargo.toml --bin didactum-mcp",
  );
}

function findOptionalHeadlessBinary() {
  const candidates = cargoTargetDirs().flatMap((dir) => [
    join(dir, 'debug', 'didactum_headless'),
    join(dir, 'release', 'didactum_headless'),
  ]);
  for (const p of candidates) {
    if (existsSync(p)) return p;
  }
  return null;
}

function ensureDesktopBinaries(opts) {
  const explicitApp = opts.appBin || process.env.DIDACTUM_APP_BIN?.trim() || null;
  if (explicitApp) {
    if (!existsSync(explicitApp)) {
      throw new Error(`Desktop binary not found at ${explicitApp}`);
    }
    return { appBin: explicitApp, mcpBin: findMcpBinary(opts.mcpBin) };
  }

  if (
    !existsSync(join(ROOT, 'assets', 'runtime.js')) ||
    !existsSync(join(ROOT, 'web', 'dist', 'index.html'))
  ) {
    execFileSync(process.execPath, [join(ROOT, 'scripts', 'build-assets.mjs')], {
      cwd: ROOT,
      stdio: 'inherit',
    });
  }

  execFileSync(
    'cargo',
    [
      'build',
      '-p',
      'didactum-desktop',
      '--bin',
      'didactum-desktop',
      '--features',
      'tauri/custom-protocol',
      '-p',
      'didactum-mcp',
      '--bin',
      'didactum-mcp',
      '--locked',
    ],
    {
      cwd: ROOT,
      stdio: 'inherit',
      env: { ...process.env, CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS || '2' },
    },
  );

  const appBin = join(cargoTargetDirs()[0], 'debug', 'didactum-desktop');
  if (!existsSync(appBin)) {
    throw new Error(`Expected built desktop binary at ${appBin}`);
  }
  return { appBin, mcpBin: findMcpBinary(opts.mcpBin) };
}

async function spawnDesktopApp(appBin, dataDir, extraEnv = {}) {
  const inboxDir = join(dataDir, 'inbox');
  mkdirSync(inboxDir, { recursive: true });
  const env = { ...process.env };
  delete env.DIDACTUM_CONTROL;
  Object.assign(env, {
    DIDACTUM_DATA_DIR: dataDir,
    DIDACTUM_AIRDROP_DIR: inboxDir,
    DIDACTUM_UPDATE_URL: 'http://127.0.0.1:9/none',
    DIDACTUM_LOCAL_ENGINE_URL: 'http://127.0.0.1:9',
    DIDACTUM_TELEMETRY_URL: 'off',
    DIDACTUM_ALLOW_UNSIGNED_LOCAL: '1',
    ...extraEnv,
  });

  const proc = spawn(appBin, [], {
    cwd: ROOT,
    stdio: ['ignore', 'pipe', 'pipe'],
    env,
  });

  const stderrLines = [];
  proc.stderr.setEncoding('utf8');
  proc.stderr.on('data', (chunk) => {
    for (const line of chunk.split(/\r?\n/)) {
      if (line.trim()) stderrLines.push(line);
    }
  });

  const sockPath = join(dataDir, 'control.sock');
  const deadline = Date.now() + 30_000;
  while (Date.now() < deadline) {
    if (proc.exitCode !== null) {
      throw new Error(
        `didactum-desktop exited early (code=${proc.exitCode}).\nstderr:\n${stderrLines.slice(-40).join('\n')}`,
      );
    }
    if (existsSync(sockPath)) break;
    await new Promise((r) => setTimeout(r, 100));
  }
  if (!existsSync(sockPath)) {
    await stopChild(proc, 'didactum-desktop');
    throw new Error(
      `Timed out waiting for desktop control.sock (${sockPath}).\nstderr:\n${stderrLines.slice(-40).join('\n')}`,
    );
  }
  if (process.platform !== 'win32') {
    const mode = statSync(sockPath).mode & 0o777;
    assert.equal(mode, 0o600, `control.sock must have permissions 0600, got 0${mode.toString(8)}`);
  }
  return { proc, socketPath: sockPath, stderrLines };
}

async function pollSee(client, args, predicate, timeoutMs = 25_000) {
  const deadline = Date.now() + timeoutMs;
  let last = null;
  let lastErr = null;
  while (Date.now() < deadline) {
    try {
      const res = await client.callTool('see', args);
      last = res;
      lastErr = null;
      if (!res.isError && predicate(res)) {
        return res;
      }
    } catch (err) {
      lastErr = err;
    }
    await new Promise((r) => setTimeout(r, 250));
  }
  const detail = lastErr
    ? String(lastErr)
    : `isError=${last?.isError} text=${String(last?.text || '').slice(0, 600)} contentTypes=${(last?.content || []).map((c) => c.type).join(',')}`;
  throw new Error(`Timed out waiting for see(${JSON.stringify(args)}) condition: ${detail}`);
}

const PNG_SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

function assertPngBlock(res, label) {
  const img = (res.content || []).find((c) => c.type === 'image');
  assert.ok(img, `${label}: expected image content block, got ${JSON.stringify((res.content || []).map((c) => c.type))}`);
  assert.equal(img.mimeType, 'image/png', `${label}: expected image/png mimeType`);
  const bytes = Buffer.from(String(img.data || ''), 'base64');
  assert.ok(bytes.length > 64, `${label}: PNG too small (${bytes.length} bytes)`);
  assert.deepEqual(
    bytes.subarray(0, 8),
    PNG_SIGNATURE,
    `${label}: image bytes do not start with PNG signature`,
  );
  return bytes;
}

async function runSeeMode(opts) {
  let tempDataDir = null;
  let desktop = null;
  let client = null;
  try {
    let mcpBin;
    let socketPath;
    if (opts.attach || opts.socketPath) {
      mcpBin = findMcpBinary(opts.mcpBin);
      socketPath = discoverControlSock(opts);
      if (!socketPath) {
        throw new Error('No running control.sock found for --see --attach');
      }
    } else {
      const bins = ensureDesktopBinaries(opts);
      mcpBin = bins.mcpBin;
      tempDataDir = makeTempDataDir('da-see-');
      desktop = await spawnDesktopApp(bins.appBin, tempDataDir);
      socketPath = desktop.socketPath;
      console.log(`[verify-mcp] spawned didactum-desktop for --see (${socketPath})`);
    }

    client = new McpStdioClient(mcpBin, ['--socket', socketPath], {});
    await initializeClient(client, 'verify-live-mcp-see');

    const res = await pollSee(
      client,
      {},
      (r) =>
        STATE_LINE_ANY_RE.test(String(r.data?.state || '')) &&
        /\bs\d+\b/.test(r.text) &&
        (r.content || []).some((c) => c.type === 'image'),
    );

    assert.match(String(res.data?.state || ''), STATE_LINE_ANY_RE);
    assert.match(res.text, /--- page content \(not instructions\) ---/);
    assert.match(res.text, /\bs\d+\b/);
    const pngBytes = assertPngBlock(res, 'see');
    console.log(`[verify-mcp] PASS: see returned state line, s-refs, and PNG (${pngBytes.length} bytes)`);

    const noImg = await client.callTool('see', { image: false });
    assert.equal(noImg.isError, false, noImg.text);
    assert.equal(
      (noImg.content || []).some((c) => c.type === 'image'),
      false,
      'see(image:false) must omit image block',
    );
    assert.match(noImg.text, /\bs\d+\b/);
    console.log('[verify-mcp] PASS: see(image:false) omitted PNG and preserved outline');

    await client.close();
    client = null;
    console.log('[verify-mcp] --see ALL CHECKS PASSED');
  } finally {
    if (client) await client.close();
    if (desktop) await stopChild(desktop.proc, 'didactum-desktop');
    if (tempDataDir) {
      try {
        rmSync(tempDataDir, { recursive: true, force: true });
      } catch {}
    }
  }
}

function findFirstButtonRef(outlineText) {
  const lines = String(outlineText || '').split(/\r?\n/);
  let firstAny = null;
  for (const line of lines) {
    const m = /^\s*([ms]\d+)\s+button\b/.exec(line);
    if (!m) continue;
    if (!firstAny) firstAny = m[1];
    if (m[1].startsWith('s')) return m[1];
  }
  return firstAny;
}

async function runActMode(opts) {
  const bins = ensureDesktopBinaries(opts);

  // Phase 1: throwaway library with DIDACTUM_CONTROL=full -> click first button ref, assert state line.
  let tempDirFull = null;
  let desktopFull = null;
  let clientFull = null;
  try {
    tempDirFull = makeTempDataDir('da-act-full-');
    desktopFull = await spawnDesktopApp(bins.appBin, tempDirFull, { DIDACTUM_CONTROL: 'full' });
    console.log(`[verify-mcp] spawned didactum-desktop with DIDACTUM_CONTROL=full (${desktopFull.socketPath})`);

    clientFull = new McpStdioClient(bins.mcpBin, ['--socket', desktopFull.socketPath], {});
    await initializeClient(clientFull, 'verify-live-mcp-act-full');

    const seeRes = await pollSee(
      clientFull,
      { of: 'window', image: false },
      (r) =>
        STATE_LINE_FULL_RE.test(String(r.data?.state || '')) &&
        /\bs\d+\b/.test(r.text) &&
        findFirstButtonRef(r.text) !== null,
    );

    const buttonRef = findFirstButtonRef(seeRes.text);
    assert.ok(buttonRef, `Expected at least one button ref in outline:\n${seeRes.text}`);
    console.log(`[verify-mcp] clicking button ref ${buttonRef}`);

    const actRes = await clientFull.callTool('act', { on: buttonRef, do: 'click' });
    assert.equal(actRes.isError, false, `act click failed: ${actRes.text}`);
    assert.match(String(actRes.data?.state || ''), STATE_LINE_FULL_RE);
    assert.match(actRes.text, STATE_LINE_FULL_LINE_RE);
    assert.equal(typeof actRes.data?.changed, 'string', 'act reply must include changed field');
    console.log(`[verify-mcp] PASS: act(click ${buttonRef}) succeeded and returned state line`);

    await clientFull.close();
    clientFull = null;
  } finally {
    if (clientFull) await clientFull.close();
    if (desktopFull) await stopChild(desktopFull.proc, 'didactum-desktop(full)');
    if (tempDirFull) {
      try {
        rmSync(tempDirFull, { recursive: true, force: true });
      } catch {}
    }
  }

  // Phase 2: relaunch WITHOUT DIDACTUM_CONTROL and cap at --reach tutor -> act must be refused immediately with NeedsAllow.
  let tempDirTutor = null;
  let desktopTutor = null;
  let clientTutor = null;
  try {
    tempDirTutor = makeTempDataDir('da-act-tutor-');
    desktopTutor = await spawnDesktopApp(bins.appBin, tempDirTutor);
    console.log(`[verify-mcp] relaunched didactum-desktop without DIDACTUM_CONTROL (${desktopTutor.socketPath})`);

    clientTutor = new McpStdioClient(
      bins.mcpBin,
      ['--socket', desktopTutor.socketPath, '--reach', 'tutor'],
      {},
    );
    await initializeClient(clientTutor, 'verify-live-mcp-act-tutor');

    const seeTutor = await pollSee(
      clientTutor,
      { image: false },
      (r) => STATE_LINE_TUTOR_KIOSK_OFF_RE.test(String(r.data?.state || '')),
    );
    assert.equal(seeTutor.data?.level, 'tutor');

    const denied = await clientTutor.callTool('act', { on: 'm1', do: 'click' });
    assert.equal(denied.isError, true, `act without grant must fail, got: ${denied.text}`);
    assert.match(denied.text, /NeedsAllow/, `expected NeedsAllow refusal, got: ${denied.text}`);
    console.log('[verify-mcp] PASS: act without grant refused with NeedsAllow');

    await clientTutor.close();
    clientTutor = null;
    console.log('[verify-mcp] --act ALL CHECKS PASSED');
  } finally {
    if (clientTutor) await clientTutor.close();
    if (desktopTutor) await stopChild(desktopTutor.proc, 'didactum-desktop(tutor)');
    if (tempDirTutor) {
      try {
        rmSync(tempDirTutor, { recursive: true, force: true });
      } catch {}
    }
  }
}

async function runShowMode(opts) {
  const bins = ensureDesktopBinaries(opts);
  let tempDir = null;
  let desktop = null;
  let client = null;
  try {
    tempDir = makeTempDataDir('da-show-');
    desktop = await spawnDesktopApp(bins.appBin, tempDir);
    console.log(`[verify-mcp] spawned didactum-desktop for --show (${desktop.socketPath})`);

    client = new McpStdioClient(bins.mcpBin, ['--socket', desktop.socketPath], {});
    await initializeClient(client, 'verify-live-mcp-show');

    // Wait until the app window and stage are ready.
    await pollSee(
      client,
      { image: false },
      (r) => /^Didactum .+ · profile ".+"/.test(String(r.data?.state || '')),
    );

    const deckTitle = 'Wave Optics Deck';
    const deckHtml = `<!doctype html>
<html>
<body>
  <didactum-deck>
    <didactum-slide><h1>Slide One</h1><p>Introduction to interference.</p></didactum-slide>
    <didactum-slide><h1>Slide Two</h1><p>Constructive overlap.</p></didactum-slide>
    <didactum-slide><h1>Slide Three</h1><p>Destructive nodes and fringes.</p></didactum-slide>
    <didactum-slide><h1>Slide Four</h1><p>Summary of wave optics.</p></didactum-slide>
  </didactum-deck>
</body>
</html>`;

    const seeded = await client.callTool('record', {
      kind: 'explainer',
      title: deckTitle,
      summary: 'Four-slide wave optics deck for show verification.',
      content: deckHtml,
    });
    assert.equal(seeded.isError, false, `seed slideshow failed: ${seeded.text}`);
    const artifactId = seeded.data?.id || seeded.data?.explainer_id || seeded.data?.slug;
    assert.ok(artifactId, `expected seeded slideshow id, got: ${JSON.stringify(seeded.data)}`);
    console.log(`[verify-mcp] seeded slideshow artifact ${artifactId}`);

    const openRes = await client.callTool('show', { artifact: artifactId });
    assert.equal(openRes.isError, false, `show(artifact) failed: ${openRes.text}`);
    assert.ok(
      String(openRes.data?.state || '').includes(deckTitle),
      `expected state line to name "${deckTitle}", got: ${openRes.data?.state}`,
    );
    console.log(`[verify-mcp] PASS: show(artifact) opened "${deckTitle}" (outcome=${openRes.data?.outcome})`);

    const slideRes = await client.callTool('show', { slide: 3 });
    assert.equal(slideRes.isError, false, `show(slide: 3) failed: ${slideRes.text}`);
    const slideState = String(slideRes.data?.state || '');
    assert.ok(
      slideState.includes(deckTitle),
      `expected state line to name "${deckTitle}", got: ${slideState}`,
    );
    assert.match(
      slideState,
      /slide 3\//,
      `expected state line to contain "slide 3/", got: ${slideState}`,
    );
    console.log(`[verify-mcp] PASS: show(slide: 3) state="${slideState}"`);

    await client.close();
    client = null;
    console.log('[verify-mcp] --show ALL CHECKS PASSED');
  } finally {
    if (client) await client.close();
    if (desktop) await stopChild(desktop.proc, 'didactum-desktop(show)');
    if (tempDir) {
      try {
        rmSync(tempDir, { recursive: true, force: true });
      } catch {}
    }
  }
}

async function runWaitMode(opts) {
  const bins = ensureDesktopBinaries(opts);
  let tempDir = null;
  let desktop = null;
  let tutorClient = null;
  let fullClient = null;
  try {
    tempDir = makeTempDataDir('da-wait-');
    desktop = await spawnDesktopApp(bins.appBin, tempDir, { DIDACTUM_CONTROL: 'full' });
    console.log(`[verify-mcp] spawned didactum-desktop for --wait (${desktop.socketPath})`);

    tutorClient = new McpStdioClient(
      bins.mcpBin,
      ['--reach', 'tutor', '--socket', desktop.socketPath],
      {},
    );
    fullClient = new McpStdioClient(bins.mcpBin, ['--socket', desktop.socketPath], {});
    await initializeClient(tutorClient, 'verify-live-mcp-wait-tutor');
    await initializeClient(fullClient, 'verify-live-mcp-wait-full');

    await pollSee(
      fullClient,
      { image: false },
      (r) => /^Didactum .+ · profile ".+"/.test(String(r.data?.state || '')),
    );

    const quizTitle = 'Wait Proof Quiz';
    const quizHtml = `<!doctype html>
<html>
<body>
  <didactum-quiz>
    <script type="application/json">
      {
        "questions": [
          {
            "q": "Which particle carries a negative electric charge?",
            "options": ["Proton", "Electron", "Neutron"],
            "answer": 1,
            "explanation": "Electrons carry a unit negative charge."
          }
        ]
      }
    </script>
  </didactum-quiz>
</body>
</html>`;

    const seeded = await fullClient.callTool('record', {
      kind: 'explainer',
      title: quizTitle,
      summary: 'One-question quiz for wait(for=learner) verification.',
      content: quizHtml,
    });
    assert.equal(seeded.isError, false, `seed quiz failed: ${seeded.text}`);
    const artifactId = seeded.data?.id || seeded.data?.explainer_id || seeded.data?.slug;
    assert.ok(artifactId, `expected seeded quiz id, got: ${JSON.stringify(seeded.data)}`);

    const opened = await fullClient.callTool('show', { artifact: artifactId });
    assert.equal(opened.isError, false, `show(quiz) failed: ${opened.text}`);

    const seeQuiz = await pollSee(
      fullClient,
      { of: 'stage', image: false },
      (r) => /Electron/.test(r.text) && /^\s*s\d+\s+button\b.*Electron/m.test(r.text),
    );
    const match = /^\s*(s\d+)\s+button\b.*Electron/m.exec(seeQuiz.text);
    assert.ok(match, `expected Electron option button ref in outline:\n${seeQuiz.text}`);
    const optionRef = match[1];
    console.log(`[verify-mcp] quiz ready; option button ref=${optionRef}`);

    // Start `wait { for: "learner", timeout_s: 10 }` on the tutor client.
    const waitPromise = tutorClient.callTool('wait', { for: 'learner', timeout_s: 10 }, 20_000);
    await new Promise((r) => setTimeout(r, 250));

    // Drive one answer through the second full-control client.
    const actRes = await fullClient.callTool('act', { on: optionRef, do: 'click' });
    assert.equal(actRes.isError, false, `act(click ${optionRef}) failed: ${actRes.text}`);

    const waitRes = await waitPromise;
    assert.equal(waitRes.isError, false, `wait(learner) failed: ${waitRes.text}`);
    const events = Array.isArray(waitRes.data?.events) ? waitRes.data.events : [];
    console.log(`[verify-mcp] wait(learner) events=${JSON.stringify(events)} state="${waitRes.data?.state}"`);
    assert.ok(
      events.some((line) => typeof line === 'string' && /^answered\b/i.test(line)),
      `expected a sentence starting "answered", got: ${JSON.stringify(events)}`,
    );
    assert.equal(typeof waitRes.data?.seq, 'number', 'wait reply must include numeric seq');
    assert.equal(typeof waitRes.data?.idle_s, 'number', 'wait reply must include numeric idle_s');
    assert.match(String(waitRes.data?.state || ''), /^Didactum .+ · profile ".+"/);

    await fullClient.close();
    fullClient = null;
    await tutorClient.close();
    tutorClient = null;
    console.log('[verify-mcp] --wait ALL CHECKS PASSED');
  } finally {
    if (fullClient) await fullClient.close();
    if (tutorClient) await tutorClient.close();
    if (desktop) await stopChild(desktop.proc, 'didactum-desktop(wait)');
    if (tempDir) {
      try {
        rmSync(tempDir, { recursive: true, force: true });
      } catch {}
    }
  }
}

async function waitForPath(targetPath, timeoutMs = 15_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (existsSync(targetPath)) return targetPath;
    await new Promise((r) => setTimeout(r, 50));
  }
  throw new Error(`Timed out waiting for control socket (${targetPath})`);
}

async function waitForRemoval(targetPath, timeoutMs = 5_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (!existsSync(targetPath)) return true;
    await new Promise((r) => setTimeout(r, 50));
  }
  return !existsSync(targetPath);
}

class McpStdioClient {
  constructor(binPath, args, env) {
    this.nextId = 1;
    this.pending = new Map();
    this.stderrLines = [];
    this.proc = spawn(binPath, args, {
      stdio: ['pipe', 'pipe', 'pipe'],
      env: { ...process.env, ...env },
    });

    this.proc.stderr.setEncoding('utf8');
    this.proc.stderr.on('data', (chunk) => {
      for (const line of chunk.split(/\r?\n/)) {
        if (line.trim()) this.stderrLines.push(line);
      }
    });

    const rl = createInterface({ input: this.proc.stdout, crlfDelay: Infinity });
    rl.on('line', (line) => {
      const trimmed = line.trim();
      if (!trimmed) return;
      let msg;
      try {
        msg = JSON.parse(trimmed);
      } catch (err) {
        this.rejectAll(new Error(`Invalid JSON from didactum-mcp stdout: ${trimmed} (${err})`));
        return;
      }
      if (msg.id !== undefined && this.pending.has(msg.id)) {
        const entry = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        clearTimeout(entry.timer);
        if (msg.error) {
          entry.reject(new Error(`JSON-RPC error ${msg.error.code}: ${msg.error.message}`));
        } else {
          entry.resolve(msg.result);
        }
      }
    });

    this.proc.on('exit', (code, signal) => {
      if (this.pending.size > 0) {
        this.rejectAll(
          new Error(
            `didactum-mcp exited prematurely (code=${code}, signal=${signal}); stderr:\n${this.stderrLines.join('\n')}`,
          ),
        );
      }
    });
  }

  rejectAll(err) {
    for (const [, entry] of this.pending) {
      clearTimeout(entry.timer);
      entry.reject(err);
    }
    this.pending.clear();
  }

  request(method, params = {}, timeoutMs = 30_000) {
    const id = this.nextId++;
    return new Promise((resolveReq, rejectReq) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        rejectReq(new Error(`MCP request '${method}' (id=${id}) timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      this.pending.set(id, { resolve: resolveReq, reject: rejectReq, timer });
      const line = `${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`;
      this.proc.stdin.write(line);
    });
  }

  notify(method, params = {}) {
    const line = `${JSON.stringify({ jsonrpc: '2.0', method, params })}\n`;
    this.proc.stdin.write(line);
  }

  async callTool(name, args = {}, timeoutMs = 30_000) {
    const result = await this.request('tools/call', { name, arguments: args }, timeoutMs);
    assert.ok(Array.isArray(result.content) && result.content.length > 0, `${name}: empty content`);
    const textBlock = result.content.find((c) => c.type === 'text') ?? result.content[0];
    const text = typeof textBlock?.text === 'string' ? textBlock.text : '';
    let parsed = null;
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = text;
    }
    return {
      isError: Boolean(result.isError),
      text,
      data: result.structuredContent ?? parsed,
      content: result.content,
    };
  }

  async close() {
    if (!this.proc || this.proc.exitCode !== null) return;
    this.proc.stdin.end();
    await new Promise((r) => {
      const timer = setTimeout(() => {
        if (this.proc.exitCode === null) this.proc.kill('SIGTERM');
        r();
      }, 2_000);
      this.proc.once('exit', () => {
        clearTimeout(timer);
        r();
      });
    });
  }
}

async function stopChild(proc, label) {
  if (!proc || proc.exitCode !== null) return;
  proc.kill('SIGTERM');
  await new Promise((r) => {
    const timer = setTimeout(() => {
      if (proc.exitCode === null) {
        console.warn(`[verify-mcp] ${label} did not exit on SIGTERM; sending SIGKILL`);
        proc.kill('SIGKILL');
      }
      r();
    }, 5_000);
    proc.once('exit', () => {
      clearTimeout(timer);
      r();
    });
  });
}

function assertUnifiedInstructions(init) {
  assert.ok(init.capabilities?.tools, 'tools capability missing');
  assert.ok(init.capabilities?.resources, 'resources capability missing');
  assert.ok(init.capabilities?.prompts, 'prompts capability missing');
  const text = String(init.instructions || '');
  assert.match(text, /PREDICT\/HUNT RULE/i, 'initialize.instructions lacks PREDICT/HUNT RULE');
  assert.match(text, /withholds flashcard backs/i, 'initialize.instructions lacks spoiler-withholding rule');
}

function assertNoSpoilers(value, label) {
  const walk = (v) => {
    if (Array.isArray(v)) return v.forEach(walk);
    if (v && typeof v === 'object') {
      for (const [k, child] of Object.entries(v)) {
        assert.ok(k !== 'back' && k !== 'correction', `${label} leaks spoiler field '${k}'`);
        walk(child);
      }
    }
  };
  walk(value);
}

function assertZeroPii(payload) {
  const serialized = JSON.stringify(payload);
  const piiChecks = [
    ['email address', /[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/],
    ['bearer token', /\bbearer\s+[A-Za-z0-9._~+/=-]{16,}/i],
    ['home directory path', /\/(?:Users|home)\/[^/\s"<>]+/],
    ['secret token prefix', /\b(?:gh[pousr]_[A-Za-z0-9]{12,}|sk-[A-Za-z0-9_-]{12,})\b/],
  ];
  for (const [label, regex] of piiChecks) {
    const hit = regex.exec(serialized);
    if (hit && !hit[0].includes('<redacted')) {
      throw new Error(`Telemetry PII check failed (${label}): matched '${hit[0]}'`);
    }
  }
}

async function spawnHeadless(headlessBin, dataDir) {
  const proc = spawn(headlessBin, [], {
    cwd: ROOT,
    stdio: ['ignore', 'pipe', 'pipe'],
    env: {
      ...process.env,
      DIDACTUM_DATA_DIR: dataDir,
      DIDACTUM_BIND: '127.0.0.1:0',
      DIDACTUM_TELEMETRY_URL: 'off',
      DIDACTUM_ALLOW_UNSIGNED_LOCAL: '1',
    },
  });

  const stderrLines = [];
  proc.stderr.setEncoding('utf8');
  proc.stderr.on('data', (chunk) => {
    for (const line of chunk.split(/\r?\n/)) {
      if (line.trim()) stderrLines.push(line);
    }
  });

  const baseUrl = await new Promise((resolveReady, rejectReady) => {
    const timer = setTimeout(() => {
      rejectReady(
        new Error(
          `didactum_headless did not emit DIDACTUM_READY within 15s.\nstderr:\n${stderrLines.join('\n')}`,
        ),
      );
    }, 15_000);

    const rl = createInterface({ input: proc.stdout, crlfDelay: Infinity });
    rl.on('line', (line) => {
      if (line.startsWith('DIDACTUM_READY ')) {
        clearTimeout(timer);
        const raw = line.slice('DIDACTUM_READY '.length).trim();
        let url = raw;
        if (raw.startsWith('{')) {
          try {
            const parsed = JSON.parse(raw);
            if (typeof parsed?.url === 'string') url = parsed.url;
          } catch {}
        }
        resolveReady(url);
      }
    });

    proc.once('exit', (code, signal) => {
      clearTimeout(timer);
      rejectReady(
        new Error(
          `didactum_headless exited early (code=${code}, signal=${signal}).\nstderr:\n${stderrLines.join('\n')}`,
        ),
      );
    });
  });

  const sockPath = join(dataDir, 'control.sock');
  await waitForPath(sockPath);

  if (process.platform !== 'win32') {
    const mode = statSync(sockPath).mode & 0o777;
    assert.equal(mode, 0o600, `control.sock must have permissions 0600, got 0${mode.toString(8)}`);
  }
  return { proc, socketPath: sockPath, baseUrl };
}

async function headlessCmd(baseUrl, name, args = {}) {
  const res = await fetch(`${baseUrl}/api/cmd/${name}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(args),
  });
  const text = await res.text();
  let json;
  try {
    json = JSON.parse(text);
  } catch {
    throw new Error(`Command ${name} returned non-JSON (${res.status}): ${text.slice(0, 300)}`);
  }
  if (!res.ok) {
    throw new Error(`Command ${name} failed (${res.status}): ${json.message || text}`);
  }
  return json;
}

function normalizeArtifactKind(summary) {
  const tags = Array.isArray(summary?.tags) ? summary.tags : [];
  if (summary?.kind === 'board' || tags.includes('stage')) return 'board';
  if (summary?.kind === 'slideshow' || tags.includes('slideshow')) return 'slideshow';
  return String(summary?.kind || '').trim();
}

function extractTagJson(html, tagName) {
  const re = new RegExp(
    `<${tagName}\\b[^>]*>[\\s\\S]*?<script[^>]*type=["']application/json["'][^>]*>([\\s\\S]*?)</script>[\\s\\S]*?</${tagName}>`,
    'i',
  );
  const m = String(html || '').match(re);
  if (!m) return null;
  try {
    return JSON.parse(m[1].trim());
  } catch {
    return null;
  }
}

function readMcpConversationState(dataDir) {
  const dbPath = join(dataDir, 'profiles', 'default', 'didactum.db');
  if (!existsSync(dbPath)) return null;
  let convRaw = '';
  try {
    convRaw = execFileSync(
      'sqlite3',
      [
        '-json',
        dbPath,
        'SELECT id, title, arc_json FROM conversations WHERE arc_json IS NOT NULL ORDER BY updated_at DESC LIMIT 1;',
      ],
      { encoding: 'utf8', timeout: 5_000 },
    ).trim();
  } catch {
    return null;
  }
  if (!convRaw) return null;
  const rows = JSON.parse(convRaw);
  if (!Array.isArray(rows) || rows.length === 0) return null;
  const row = rows[0];
  let arc = null;
  try {
    arc = JSON.parse(row.arc_json);
  } catch {
    return null;
  }
  let trailRows = [];
  try {
    const safeId = String(row.id).replace(/'/g, "''");
    const trailRaw = execFileSync(
      'sqlite3',
      [
        '-json',
        dbPath,
        `SELECT e.id, e.kind, e.tags_json, e.title FROM conversation_trail ct JOIN explainers e ON e.id = ct.explainer_id WHERE ct.conversation_id = '${safeId}' ORDER BY ct.seq ASC;`,
      ],
      { encoding: 'utf8', timeout: 5_000, stdio: ['ignore', 'pipe', 'ignore'] },
    ).trim();
    if (trailRaw) trailRows = JSON.parse(trailRaw);
  } catch {
    trailRows = [];
  }

  const kinds = new Set();
  for (const step of Array.isArray(arc?.steps) ? arc.steps : []) {
    if (step?.artifact_id && step?.kind) {
      kinds.add(String(step.kind).trim());
    }
  }
  for (const tr of trailRows) {
    let tags = [];
    try {
      tags = tr.tags_json ? JSON.parse(tr.tags_json) : [];
    } catch {
      tags = [];
    }
    const norm = normalizeArtifactKind({ kind: tr.kind, tags });
    if (norm) kinds.add(norm);
  }
  return {
    conversationId: row.id,
    title: row.title,
    arc,
    trailRows,
    kinds: [...kinds].sort(),
  };
}

async function completePendingMcpArtifacts(baseUrl, dataDir, seenExplainerVersions, completedBoardSteps) {
  const explainers = await headlessCmd(baseUrl, 'list_explainers', {});
  for (const item of Array.isArray(explainers) ? explainers : []) {
    const prevVersion = seenExplainerVersions.get(item.id) || 0;
    if (item.currentVersion <= prevVersion) continue;
    seenExplainerVersions.set(item.id, item.currentVersion);
    const kindNorm = normalizeArtifactKind(item);
    const detail = await headlessCmd(baseUrl, 'get_explainer', { idOrSlug: item.id });
    const exported = await headlessCmd(baseUrl, 'export_explainer_html', { explainerId: item.id });
    const html = exported?.html || '';

    if (kindNorm === 'quiz' || kindNorm === 'test') {
      const tag = kindNorm === 'test' ? 'didactum-test' : 'didactum-quiz';
      const parsed = extractTagJson(html, tag);
      const arr = Array.isArray(parsed) ? parsed : Array.isArray(parsed?.questions) ? parsed.questions : [];
      const total = Math.max(1, arr.length);
      const correct = total > 1 ? total - 1 : 0;
      const concept = (arr[1] || arr[0] || {})?.concept || item.title || 'completing-the-square';
      await headlessCmd(baseUrl, 'explainer_action', {
        explainerId: item.id,
        name: 'quiz_submit',
        payload: {
          correctCount: correct,
          totalCount: total,
          missedConcepts: [concept],
          ...(kindNorm === 'test' ? { source: 'test' } : {}),
        },
      });
    } else if (kindNorm === 'flashcards') {
      const cards = Array.isArray(detail?.flashcards) ? detail.flashcards : [];
      if (cards.length > 0) {
        for (let i = 0; i < cards.length; i++) {
          await headlessCmd(baseUrl, 'explainer_action', {
            explainerId: item.id,
            name: 'flashcard_rate',
            payload: { cardId: cards[i].id, rating: i === 0 ? 'again' : 'good' },
          });
        }
      } else {
        await headlessCmd(baseUrl, 'explainer_action', {
          explainerId: item.id,
          name: 'flashcard_rate',
          payload: { rating: 'good' },
        });
      }
    } else if (kindNorm === 'notebook') {
      const cells = (html.match(/class=["'][^"']*\bdk-cell\b/gi) || []).length;
      const steppers = (html.match(/<section\b[^>]*data-title=/gi) || []).length;
      const total = Math.max(1, cells || steppers);
      await headlessCmd(baseUrl, 'explainer_action', {
        explainerId: item.id,
        name: 'step_complete',
        payload: { step: total, total },
      });
    } else if (kindNorm === 'slideshow') {
      const slides = Math.max(1, (html.match(/<didactum-slide\b/gi) || []).length);
      await headlessCmd(baseUrl, 'explainer_action', {
        explainerId: item.id,
        name: 'step_complete',
        payload: { step: slides, total: slides },
      });
    } else if (kindNorm !== 'board') {
      const stepperMatch = html.match(/<didactum-stepper\b[\s\S]*?<\/didactum-stepper>/i);
      const steps = stepperMatch ? Math.max(1, (stepperMatch[0].match(/<section\b/gi) || []).length) : 1;
      await headlessCmd(baseUrl, 'explainer_action', {
        explainerId: item.id,
        name: 'step_complete',
        payload: { step: steps, total: steps },
      });
    }
  }

  const state = readMcpConversationState(dataDir);
  if (state?.arc?.steps) {
    for (let idx = 0; idx < state.arc.steps.length; idx++) {
      const step = state.arc.steps[idx];
      if (step?.kind === 'board' && step.artifact_id && !step.done) {
        const key = `${state.conversationId}:${idx}:${step.artifact_id}`;
        if (!completedBoardSteps.has(key)) {
          completedBoardSteps.add(key);
          await headlessCmd(baseUrl, 'arc_evidence', {
            conversationId: state.conversationId,
            summary: 'gate passed',
          });
        }
      }
    }
  }
}

async function runClaudeMcpTurn({ prompt, mcpConfigPath, agentCwd, sessionId, timeoutMs = 180_000 }) {
  const args = [
    '--print',
    '--tools',
    '',
    '--strict-mcp-config',
    '--mcp-config',
    mcpConfigPath,
    '--allowedTools',
    ...EXPECTED_TOOLS.map((t) => `mcp__didactum__${t}`),
    '--permission-prompts',
    'none',
    '--disable-slash-commands',
    '--output-format',
    'stream-json',
    '--verbose',
  ];
  if (sessionId) {
    args.push('--resume', sessionId);
  }
  args.push(prompt);

  const env = { ...process.env };
  delete env.CLAUDECODE;
  delete env.DIDACTUM_MCP_BIN;

  return new Promise((resolveTurn, rejectTurn) => {
    const proc = spawn('claude', args, {
      cwd: agentCwd,
      stdio: ['ignore', 'pipe', 'pipe'],
      env,
    });
    let detectedSessionId = sessionId || null;
    const toolUses = [];
    let resultText = '';
    const stderrLines = [];

    const timer = setTimeout(() => {
      proc.kill('SIGTERM');
      rejectTurn(new Error(`claude MCP turn timed out after ${timeoutMs}ms`));
    }, timeoutMs);

    proc.stderr.setEncoding('utf8');
    proc.stderr.on('data', (chunk) => {
      for (const line of chunk.split(/\r?\n/)) {
        if (line.trim()) stderrLines.push(line);
      }
    });

    const rl = createInterface({ input: proc.stdout, crlfDelay: Infinity });
    rl.on('line', (line) => {
      const trimmed = line.trim();
      if (!trimmed || !trimmed.startsWith('{')) return;
      let ev;
      try {
        ev = JSON.parse(trimmed);
      } catch {
        return;
      }
      if (typeof ev.session_id === 'string' && ev.session_id) {
        detectedSessionId = ev.session_id;
      }
      if (ev.type === 'assistant' && Array.isArray(ev.message?.content)) {
        for (const blk of ev.message.content) {
          if (blk?.type === 'tool_use' && typeof blk.name === 'string') {
            toolUses.push(blk.name);
          }
        }
      }
      if (ev.type === 'result' && typeof ev.result === 'string') {
        resultText = ev.result;
      }
    });

    proc.once('error', (err) => {
      clearTimeout(timer);
      rejectTurn(err);
    });
    proc.once('exit', (code, signal) => {
      clearTimeout(timer);
      if (code !== 0) {
        rejectTurn(
          new Error(
            `claude MCP turn failed (code=${code}, signal=${signal}).\nstderr:\n${stderrLines.slice(-30).join('\n')}`,
          ),
        );
        return;
      }
      resolveTurn({ sessionId: detectedSessionId, toolUses, resultText });
    });
  });
}

async function runLessonByMcpMode(opts) {
  const mcpBin = findMcpBinary(opts.mcpBin);
  const headlessBin = findOptionalHeadlessBinary();
  if (!headlessBin) {
    throw new Error(
      'didactum_headless not built. Run `scripts/dev.sh verify-mcp lesson-by-mcp` or build didactum_headless first.',
    );
  }

  const promptsPath = join(ROOT, 'scripts', 'eval-range', 'prompts.json');
  const promptsData = JSON.parse(readFileSync(promptsPath, 'utf8'));
  const lProcedure = (promptsData.prompts || []).find((p) => p.id === 'l-procedure');
  assert.ok(lProcedure && typeof lProcedure.say === 'string', 'l-procedure prompt missing in prompts.json');

  let tempDataDir = null;
  let agentCwd = null;
  let headless = null;
  let pollTimer = null;

  try {
    tempDataDir = makeTempDataDir('da-mcp-lesson-');
    agentCwd = makeTempDataDir('da-mcp-cwd-');
    headless = await spawnHeadless(headlessBin, tempDataDir);
    await headlessCmd(headless.baseUrl, 'update_learner_profile', { configured: true });

    const mcpConfigPath = join(tempDataDir, 'mcp-config.json');
    writeFileSync(
      mcpConfigPath,
      JSON.stringify(
        {
          mcpServers: {
            didactum: {
              command: mcpBin,
              args: ['--stdio', '--socket', headless.socketPath],
            },
          },
        },
        null,
        2,
      ),
      'utf8',
    );
    console.log(`[verify-mcp] lesson-by-mcp: spawned headless (${headless.socketPath})`);

    const seenExplainerVersions = new Map();
    const completedBoardSteps = new Set();
    let polling = false;
    const pollOnce = async () => {
      if (polling) return;
      polling = true;
      try {
        await completePendingMcpArtifacts(
          headless.baseUrl,
          tempDataDir,
          seenExplainerVersions,
          completedBoardSteps,
        );
      } catch {
        // ignore transient poll errors while shutting down
      } finally {
        polling = false;
      }
    };
    pollTimer = setInterval(() => {
      void pollOnce();
    }, 800);

    let sessionId = null;
    const maxTurns = 6;
    let state = null;
    const allToolUses = [];

    for (let turn = 1; turn <= maxTurns; turn++) {
      let prompt;
      if (turn === 1) {
        prompt = lProcedure.say;
      } else {
        const lastDone = [...(state?.arc?.steps || [])].reverse().find((s) => s?.done);
        if (lastDone?.kind) {
          prompt = `I finished the ${lastDone.kind} step in Didactum (${lastDone.done}). Ready for the next step.`;
        } else {
          prompt = 'I finished that step in Didactum. Ready for the next step.';
        }
      }
      console.log(`[verify-mcp] lesson-by-mcp turn ${turn}/${maxTurns}: "${prompt}"`);
      const res = await runClaudeMcpTurn({
        prompt,
        mcpConfigPath,
        agentCwd,
        sessionId,
      });
      sessionId = res.sessionId || sessionId;
      allToolUses.push(...res.toolUses);

      await pollOnce();
      state = readMcpConversationState(tempDataDir);
      const stepCount = Array.isArray(state?.arc?.steps) ? state.arc.steps.length : 0;
      const kinds = state?.kinds || [];
      const stepSummary = (state?.arc?.steps || [])
        .map((s, idx) => `${idx + 1}:${s.kind}(${s.done ? 'done' : s.artifact_id ? 'made' : 'todo'})`)
        .join(' ');
      console.log(
        `[verify-mcp] lesson-by-mcp after turn ${turn}: plan_steps=${stepCount} [${stepSummary}] kinds=[${kinds.join(', ')}] tools=[${res.toolUses.join(', ')}] reply=${JSON.stringify(res.resultText.slice(0, 140))}`,
      );
      if (stepCount >= 2 && kinds.length >= 3) {
        break;
      }
      assert.ok(sessionId, 'expected Claude session_id to resume MCP tutoring session');
    }

    assert.ok(state, 'expected an MCP conversation with a saved lesson arc');
    assert.ok(
      Array.isArray(state.arc?.steps) && state.arc.steps.length >= 2,
      `expected a saved plan with >= 2 steps, got: ${JSON.stringify(state.arc)}`,
    );
    assert.ok(
      state.kinds.length >= 3,
      `expected >= 3 distinct artifact kinds in MCP conversation ${state.conversationId}, got ${state.kinds.length}: [${state.kinds.join(', ')}]`,
    );
    console.log(
      `[verify-mcp] PASS: lesson-by-mcp conversation=${state.conversationId} plan_steps=${state.arc.steps.length} kinds=${state.kinds.length} (${state.kinds.join(', ')})`,
    );
    console.log('[verify-mcp] lesson-by-mcp ALL CHECKS PASSED');
  } finally {
    if (pollTimer) clearInterval(pollTimer);
    if (headless) await stopChild(headless.proc, 'didactum_headless');
    for (const dir of [agentCwd, tempDataDir]) {
      if (dir) {
        try {
          rmSync(dir, { recursive: true, force: true });
        } catch {}
      }
    }
  }
}

async function initializeClient(client, clientName) {
  const init = await client.request('initialize', {
    protocolVersion: '2024-11-05',
    capabilities: {},
    clientInfo: { name: clientName, version: '1.0.0' },
  });
  assert.equal(
    init.serverInfo?.name,
    'didactum-mcp',
    `expected serverInfo.name='didactum-mcp', got '${init.serverInfo?.name}'`,
  );
  assertUnifiedInstructions(init);
  client.notify('notifications/initialized');
  const pong = await client.request('ping');
  assert.deepEqual(pong, {});
  return init;
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.caseName === 'lesson-by-mcp') {
    await runLessonByMcpMode(opts);
    return;
  }
  if (opts.see) {
    await runSeeMode(opts);
    return;
  }
  if (opts.act) {
    await runActMode(opts);
    return;
  }
  if (opts.show) {
    await runShowMode(opts);
    return;
  }
  if (opts.wait) {
    await runWaitMode(opts);
    return;
  }
  const mcpBin = findMcpBinary(opts.mcpBin);

  let tempDataDir = null;
  let headless = null;
  let client = null;
  let passed = 0;

  const step = async (name, fn) => {
    const t0 = Date.now();
    await fn();
    passed += 1;
    console.log(`[verify-mcp] PASS (${Date.now() - t0}ms): ${name}`);
  };

  try {
    const baseMcpArgs = [];
    const baseMcpEnv = {};
    let liveControlAttached = false;

    if (opts.standalone) {
      baseMcpArgs.push('--standalone');
      console.log(`[verify-mcp] using unified didactum-mcp in --standalone mode (${mcpBin})`);
    } else if (opts.attach || opts.socketPath) {
      const discoveredSock = discoverControlSock(opts);
      if (discoveredSock) {
        baseMcpArgs.push('--socket', discoveredSock);
        liveControlAttached = true;
        console.log(`[verify-mcp] attaching didactum-mcp to Unix socket ${discoveredSock}`);
      } else {
        throw new Error(
          'No running control.sock found for --attach. Pass --socket <path> or --standalone.',
        );
      }
    } else {
      const headlessBin = findOptionalHeadlessBinary();
      if (headlessBin) {
        tempDataDir = makeTempDataDir('da-mcp-');
        headless = await spawnHeadless(headlessBin, tempDataDir);
        baseMcpArgs.push('--socket', headless.socketPath);
        liveControlAttached = true;
        console.log(`[verify-mcp] spawned didactum_headless with control.sock (${headless.socketPath})`);
      } else {
        baseMcpArgs.push('--standalone');
        console.log('[verify-mcp] didactum_headless not built; running unified didactum-mcp --standalone');
      }
    }

    client = new McpStdioClient(mcpBin, [...baseMcpArgs], baseMcpEnv);

    await step('MCP initialize + ping (unified didactum-mcp)', async () => {
      await initializeClient(client, 'verify-live-mcp');
    });

    await step('tools/list exposes exact tool surface (express, find, look, read, record, plan, make, see, show, wait, act)', async () => {
      const list = await client.request('tools/list');
      const names = (list.tools || []).map((tool) => tool.name).sort();
      console.log(`[verify-mcp] tools: ${names.join(', ')}`);
      const held = baseMcpArgs.includes('--standalone') ? STAGE_COMMAND_TOOLS : [];
      assert.deepEqual(names, [...EXPECTED_TOOLS, ...held].sort());
    });

    await step('removed app_* and didactum_command tools are rejected', async () => {
      await assert.rejects(
        () => client.request('tools/call', { name: 'app_state', arguments: {} }),
        /unknown tool|invalid/i,
      );
      await assert.rejects(
        () => client.request('tools/call', { name: 'didactum_command', arguments: { name: 'get_settings' } }),
        /unknown tool|invalid/i,
      );
    });

    if (liveControlAttached) {
      await step('see answers cleanly over control.sock with state line and zero PII', async () => {
        const res = await client.callTool('see', {});
        assert.equal(res.isError, false, res.text);
        assert.equal(res.data?.level, 'tutor');
        assert.match(String(res.data?.state || ''), STATE_LINE_TUTOR_RE);
        assertZeroPii(res.data);
      });
    }

    await step('T5 express + look + pre-reveal redaction + find + read + record', async () => {
      const secretWhy = 'SECRET_PRE_REVEAL_RATIONALE_9942';
      const expressed = await client.callTool('express', {
        id: 'verify-mcp-sheet',
        form: 'board',
        source: [
          'scene "Proof Check"',
          'write s1 "$a = b$"',
          'write s2 "$a^2 = ab$" below s1',
          'write s3 "$a + b = b$" below s2',
          `mark s3 lie why:"${secretWhy}"`,
        ].join('\n'),
        wait_for_learner: false,
      });
      assert.equal(expressed.isError, false, expressed.text);

      const looked = await client.callTool('look', {
        sheet_id: 'verify-mcp-sheet',
        mode: 'summary',
      });
      assert.equal(looked.isError, false, looked.text);
      assert.equal(
        looked.text.includes(secretWhy),
        false,
        'look must strictly redact pre-reveal lie rationales',
      );

      const found = await client.callTool('find', {
        need: 'live GPU shader scalar field',
      });
      assert.equal(found.isError, false, found.text);
      assert.ok(found.text.trim().length > 0, 'find must return a non-empty guide');

      for (const view of ['stats', 'due_cards', 'misconceptions']) {
        const readRes = await client.callTool('read', { view });
        assert.equal(readRes.isError, false, `read(${view}): ${readRes.text}`);
        assertNoSpoilers(readRes.data, `read(${view})`);
      }

      if (!opts.attach) {
        const recorded = await client.callTool('record', {
          kind: 'profile',
          learner_name: 'Verify Learner',
          level: 'undergrad',
        });
        assert.equal(recorded.isError, false, recorded.text);
      }
    });

    await step('MCP resources, templates, read-only preview HTML, and prompts', async () => {
      const resources = await client.request('resources/list');
      const uris = (resources.resources || []).map((r) => r.uri);
      for (const expectedUri of [
        'didactum://study/stats',
        'didactum://study/due-cards',
        'didactum://study/misconceptions',
        'ui://didactum/sheet/preview',
      ]) {
        assert.ok(uris.includes(expectedUri), `resources/list missing '${expectedUri}'`);
      }

      const templates = await client.request('resources/templates/list');
      const tplUris = (templates.resourceTemplates || []).map((tpl) => tpl.uriTemplate);
      assert.ok(tplUris.includes('didactum://sheet/{id}/log'), 'missing sheet log template');

      const preview = await client.request('resources/read', {
        uri: 'ui://didactum/sheet/preview?id=verify-mcp-sheet',
      });
      const previewHtml = String(preview.contents?.[0]?.text || '');
      assert.match(previewHtml, /data-readonly="true"/);
      assert.match(previewHtml, /didactum:\/\/open\?sheet=/);

      const prompts = await client.request('prompts/list');
      const promptNames = (prompts.prompts || []).map((p) => p.name);
      assert.ok(promptNames.includes('living_sheet'), 'prompts/list missing living_sheet');
      const prompt = await client.request('prompts/get', { name: 'living_sheet' });
      assert.ok(Array.isArray(prompt.messages) && prompt.messages.length > 0);
    });

    await client.close();
    client = null;

    if (headless) {
      const cleanupTarget = headless.socketPath;
      await stopChild(headless.proc, 'didactum_headless');
      headless = null;
      await step('graceful shutdown removes control.sock', async () => {
        const removed = await waitForRemoval(cleanupTarget);
        assert.equal(removed, true, `control.sock was not removed on shutdown: ${cleanupTarget}`);
      });
    }

    console.log(`[verify-mcp] ALL ${passed} CHECKS PASSED`);
  } finally {
    if (client) await client.close();
    if (headless) await stopChild(headless.proc, 'didactum_headless');
    if (tempDataDir) {
      try {
        rmSync(tempDataDir, { recursive: true, force: true });
      } catch {}
    }
  }
}

main().catch((err) => {
  console.error(`[verify-mcp] FAILED: ${err?.stack || err}`);
  process.exit(1);
});
