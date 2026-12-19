#!/usr/bin/env node
// Pre-release live MCP verification harness.
//
// Usage:
//   node scripts/verify-live-mcp.mjs [--attach] [--control-file <path>] [--live-cli]
//
// Default mode spawns `didactum_headless` with `DIDACTUM_MCP=1` in an isolated temp
// directory, connects `didactum_mcp` over stdio, and runs real JSON-RPC 2.0 MCP
// assertions end to end. Pass `--attach` to verify an already-running `DIDACTUM_MCP=1`
// desktop Didactum.app instance instead.

import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '..');

const EXPECTED_TOOLS = [
  'didactum_state',
  'didactum_engines',
  'didactum_select_engine',
  'didactum_chat_send',
  'didactum_settings',
  'didactum_profiles',
  'didactum_kiosk',
  'didactum_airdrop_drop',
  'didactum_update_check',
  'didactum_telemetry_peek',
  'didactum_ui_inspect',
  'didactum_command',
];

const STUDY_TOOLS = [
  'search_library',
  'get_explainer',
  'list_due_flashcards',
  'list_open_misconceptions',
  'get_syllabus_coverage',
  'get_study_stats',
  'list_conversations',
];
const ALL_TOOLS = [...EXPECTED_TOOLS, ...STUDY_TOOLS];

function parseArgs(argv) {
  const opts = { attach: false, liveCli: false, controlFile: null };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--attach') {
      opts.attach = true;
    } else if (arg === '--live-cli') {
      opts.liveCli = true;
    } else if (arg === '--control-file') {
      opts.controlFile = argv[++i] || null;
      if (!opts.controlFile) throw new Error('--control-file requires a path');
    } else if (arg === '--help' || arg === '-h') {
      console.log(
        'Usage: node scripts/verify-live-mcp.mjs [--attach] [--control-file <path>] [--live-cli]',
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return opts;
}

function readPackageVersion() {
  const tauriConf = JSON.parse(
    readFileSync(join(ROOT, 'src-tauri', 'tauri.conf.json'), 'utf8'),
  );
  return tauriConf.version;
}

function findBinary(name) {
  const candidates = [
    join(ROOT, 'target', 'debug', name),
    join(ROOT, 'target', 'release', name),
  ];
  for (const p of candidates) {
    if (existsSync(p)) return p;
  }
  throw new Error(
    `Binary '${name}' not found under target/{debug,release}. Run: CARGO_BUILD_JOBS=2 cargo build --bin ${name} --locked`,
  );
}

async function waitForFile(path, timeoutMs = 15_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (existsSync(path)) return;
    await new Promise((r) => setTimeout(r, 50));
  }
  throw new Error(`Timed out waiting for control file: ${path}`);
}

async function waitForRemoval(path, timeoutMs = 5_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (!existsSync(path)) return true;
    await new Promise((r) => setTimeout(r, 50));
  }
  return !existsSync(path);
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
        this.rejectAll(new Error(`Invalid JSON from didactum_mcp stdout: ${trimmed} (${err})`));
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
            `didactum_mcp exited prematurely (code=${code}, signal=${signal}); stderr:\n${this.stderrLines.join('\n')}`,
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
    const result = await this.request(
      'tools/call',
      { name, arguments: args },
      timeoutMs,
    );
    assert.ok(Array.isArray(result.content) && result.content.length > 0, `${name}: empty content`);
    const text = result.content[0].text;
    let parsed = null;
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = text;
    }
    return { isError: Boolean(result.isError), text, data: parsed };
  }

  async close() {
    if (!this.proc || this.proc.exitCode !== null) return;
    this.proc.stdin.end();
    await new Promise((r) => {
      const t = setTimeout(() => {
        if (this.proc.exitCode === null) this.proc.kill('SIGTERM');
        r();
      }, 2_000);
      this.proc.once('exit', () => {
        clearTimeout(t);
        r();
      });
    });
  }
}

async function stopChild(proc, label) {
  if (!proc || proc.exitCode !== null) return;
  proc.kill('SIGTERM');
  await new Promise((r) => {
    const t = setTimeout(() => {
      if (proc.exitCode === null) {
        console.warn(`[verify-mcp] ${label} did not exit on SIGTERM; sending SIGKILL`);
        proc.kill('SIGKILL');
      }
      r();
    }, 5_000);
    proc.once('exit', () => {
      clearTimeout(t);
      r();
    });
  });
}

function assertZeroPii(telemetryPayload) {
  const serialized = JSON.stringify(telemetryPayload);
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
      DIDACTUM_MCP: '1',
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

  const readyInfo = await new Promise((resolveReady, rejectReady) => {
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
        try {
          resolveReady(JSON.parse(line.slice('DIDACTUM_READY '.length)));
        } catch {
          resolveReady({ url: null, contentOrigin: null });
        }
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

  const controlFile = join(dataDir, 'mcp-control.json');
  await waitForFile(controlFile);

  if (process.platform !== 'win32') {
    const mode = statSync(controlFile).mode & 0o777;
    assert.equal(
      mode,
      0o600,
      `mcp-control.json must have permissions 0600, got 0${mode.toString(8)}`,
    );
  }

  return { proc, controlFile, url: readyInfo.url, contentOrigin: readyInfo.contentOrigin };
}

function sha256Hex(bufOrStr) {
  return createHash('sha256').update(bufOrStr).digest('hex');
}

function synthesizeLocalHotUpdateDist({ version, kitMarker, webMarker }) {
  const distDir = mkdtempSync(join(tmpdir(), 'didactum-mcp-hot-dist-'));
  const stageDir = join(distDir, 'stage');
  mkdirSync(join(stageDir, 'web', 'assets'), { recursive: true });
  mkdirSync(join(stageDir, 'runtime'), { recursive: true });
  mkdirSync(join(stageDir, 'skills'), { recursive: true });
  mkdirSync(join(stageDir, 'cast'), { recursive: true });

  const entryJs = 'assets/index-hot-mcp.js';
  const entryCss = 'assets/index-hot-mcp.css';
  const entryJsBody = `console.log(${JSON.stringify(webMarker)});\n`;
  const entryCssBody = ':root { --mcp-hot-e2e: 1; }\n';
  const runtimeJsBody = '/* MCP_HOT_RUNTIME */\nwindow.__DIDACTUM_HOT_RT = true;\n';
  const kitJsBody = `/* ${kitMarker} */\nwindow.__DIDACTUM_HOT_KIT = ${JSON.stringify(kitMarker)};\n`;
  const kitCssBody = '/* MCP_HOT_KIT_CSS */ body { --hot-kit: 1; }\n';
  const skillBody = '# Live Hot Skill\nVerify hot skill extraction end to end.\n';
  const castHtmlBody = '<!doctype html><html><body>MCP_HOT_CAST_SENDER</body></html>\n';

  writeFileSync(join(stageDir, 'web', entryJs), entryJsBody);
  writeFileSync(join(stageDir, 'web', entryCss), entryCssBody);
  writeFileSync(join(stageDir, 'runtime', 'runtime.js'), runtimeJsBody);
  writeFileSync(join(stageDir, 'runtime', 'kit.js'), kitJsBody);
  writeFileSync(join(stageDir, 'runtime', 'kit.css'), kitCssBody);
  writeFileSync(join(stageDir, 'skills', 'live-check.md'), skillBody);
  writeFileSync(join(stageDir, 'cast', 'cast_web.html'), castHtmlBody);

  const hotManifest = {
    version,
    buildSha: 'mcpverify0001',
    minNativeVersion: '0.1.0',
    entryJs,
    entryCss,
    skills: ['skills/live-check.md'],
    castWebHtml: 'cast/cast_web.html',
    files: {
      [`web/${entryJs}`]: sha256Hex(entryJsBody),
      [`web/${entryCss}`]: sha256Hex(entryCssBody),
      'runtime/runtime.js': sha256Hex(runtimeJsBody),
      'runtime/kit.js': sha256Hex(kitJsBody),
      'runtime/kit.css': sha256Hex(kitCssBody),
      'skills/live-check.md': sha256Hex(skillBody),
      'cast/cast_web.html': sha256Hex(castHtmlBody),
    },
  };
  writeFileSync(join(stageDir, 'manifest.json'), `${JSON.stringify(hotManifest, null, 2)}\n`);

  const bundlePath = join(distDir, 'hot-bundle.tar.gz');
  execFileSync(
    'tar',
    ['-czf', bundlePath, '-C', stageDir, 'manifest.json', 'web', 'runtime', 'skills', 'cast'],
    { env: { ...process.env, COPYFILE_DISABLE: '1' } },
  );
  const bundleBuf = readFileSync(bundlePath);
  const hotSha256 = sha256Hex(bundleBuf);

  const latestJson = {
    version,
    buildSha: 'mcpverify0001',
    sha256: '0'.repeat(64),
    size: 10_000_000,
    url: 'Didactum.app.tar.gz',
    hotUrl: 'hot-bundle.tar.gz',
    hotSha256,
    hotSize: bundleBuf.length,
    minNativeVersion: '0.1.0',
    notes: 'Live MCP zero-restart hot-swap verification',
  };
  writeFileSync(join(distDir, 'latest.json'), `${JSON.stringify(latestJson, null, 2)}\n`);
  rmSync(stageDir, { recursive: true, force: true });
  return { distDir, entryJs };
}

function assertAntiSpoilerInstructions(init) {
  assert.ok(init.capabilities?.resources, 'resources capability missing');
  assert.ok(init.capabilities?.prompts, 'prompts capability missing');
  const text = String(init.instructions || '');
  assert.match(text, /never to hand over answers/i, 'initialize.instructions lacks the anti-spoiler rule');
  assert.match(text, /one question at a time/i, 'initialize.instructions lacks the Socratic rule');
}

function assertNoSpoilers(value, label) {
  const walk = (v) => {
    if (Array.isArray(v)) return v.forEach(walk);
    if (v && typeof v === 'object') {
      for (const [k, child] of Object.entries(v)) {
        assert.ok(k !== 'back' && k !== 'correction', `${label} leaks '${k}'`);
        walk(child);
      }
    }
  };
  walk(value);
}

async function assertStudyMemory(client) {
  const stats = await client.callTool('get_study_stats');
  assert.equal(stats.isError, false, stats.text);
  assert.equal(typeof stats.data.totalExplainers, 'number');
  assert.ok(stats.data.totalExplainers > 0, 'starter lessons should be in the library');

  const hits = await client.callTool('search_library', { query: 'a', limit: 5 });
  assert.equal(hits.isError, false, hits.text);
  assert.ok(Array.isArray(hits.data));

  const resources = await client.request('resources/list');
  const uris = resources.resources.map((r) => r.uri);
  for (const u of ['didactum://study/stats', 'didactum://study/due-flashcards', 'didactum://study/misconceptions']) {
    assert.ok(uris.includes(u), `resources/list missing ${u}`);
  }
  const lessonUri = uris.find((u) => u.startsWith('didactum://explainer/'));
  assert.ok(lessonUri, 'resources/list lists no lessons');
  const lesson = await client.request('resources/read', { uri: lessonUri });
  const lessonJson = JSON.parse(lesson.contents[0].text);
  assert.ok(lessonJson.title, 'explainer resource has no title');
  const direct = await client.callTool('get_explainer', { id: lessonUri.split('/').pop() });
  assert.equal(direct.isError, false, direct.text);
  assertNoSpoilers(direct.data, 'get_explainer');

  for (const name of ['list_due_flashcards', 'list_open_misconceptions', 'list_conversations']) {
    const r = await client.callTool(name, {});
    assert.equal(r.isError, false, `${name}: ${r.text}`);
    assert.ok(Array.isArray(r.data), `${name} should return a list`);
    assertNoSpoilers(r.data, name);
  }
  const cov = await client.callTool('get_syllabus_coverage');
  assert.equal(cov.isError, false, cov.text);

  const prompts = await client.request('prompts/list');
  assert.ok(prompts.prompts.some((p) => p.name === 'socratic_tutor'), 'prompts/list lacks socratic_tutor');
  const prompt = await client.request('prompts/get', { name: 'quiz_me' });
  assert.match(prompt.messages[0].content.text, /never to hand over answers/i);
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const expectedVersion = readPackageVersion();
  const mcpBin = findBinary('didactum_mcp');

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
    const mcpArgs = [];
    if (opts.attach) {
      if (opts.controlFile) {
        mcpArgs.push('--control-file', opts.controlFile);
      }
      console.log(
        `[verify-mcp] attaching to running Didactum instance${
          opts.controlFile ? ` (${opts.controlFile})` : ' (auto-discovered)'
        }`,
      );
    } else {
      const headlessBin = findBinary('didactum_headless');
      tempDataDir = mkdtempSync(join(tmpdir(), 'didactum-verify-mcp-'));
      headless = await spawnHeadless(headlessBin, tempDataDir);
      mcpArgs.push('--control-file', headless.controlFile);
      console.log(`[verify-mcp] spawned isolated didactum_headless (dataDir=${tempDataDir})`);
    }

    client = new McpStdioClient(mcpBin, mcpArgs, {});

    await step('MCP initialize + ping', async () => {
      const init = await client.request('initialize', {
        protocolVersion: '2024-11-05',
        capabilities: {},
        clientInfo: { name: 'verify-live-mcp', version: '1.0.0' },
      });
      assert.equal(init.protocolVersion, '2024-11-05');
      assert.equal(init.serverInfo?.name, 'didactum');
      assert.equal(init.serverInfo?.version, expectedVersion);
      assert.ok(init.capabilities?.tools, 'tools capability missing');
      assertAntiSpoilerInstructions(init);
      client.notify('notifications/initialized');
      const pong = await client.request('ping');
      assert.deepEqual(pong, {});
    });

    await step('tools/list exposes all 19 Didactum MCP tools', async () => {
      const list = await client.request('tools/list');
      const names = (list.tools || []).map((t) => t.name);
      for (const expected of ALL_TOOLS) {
        assert.ok(names.includes(expected), `missing tool '${expected}' in tools/list`);
      }
      assert.equal(names.length, ALL_TOOLS.length);
    });

    await step('study-history tools, resources and prompts answer from the active profile', async () => {
      await assertStudyMemory(client);
    });

    let initialState;
    await step('didactum_state matches package version & clean state', async () => {
      const res = await client.callTool('didactum_state');
      assert.equal(res.isError, false, res.text);
      initialState = res.data;
      assert.equal(initialState.version, expectedVersion);
      assert.ok(initialState.activeProfileId, 'activeProfileId missing');
      assert.equal(typeof initialState.offlineMode, 'boolean');
      assert.equal(typeof initialState.telemetryEnabled, 'boolean');
      assert.equal(typeof initialState.conversationsCount, 'number');
      assert.equal(typeof initialState.explainersCount, 'number');
      if (!opts.attach) {
        assert.equal(initialState.mode, 'headless');
        assert.equal(initialState.kiosk?.active, false);
        assert.equal(initialState.window, null);
      }
    });

    let enginesData;
    await step('didactum_engines discovers local & CLI engines cleanly', async () => {
      const res = await client.callTool('didactum_engines');
      assert.equal(res.isError, false, res.text);
      enginesData = res.data;
      assert.ok(enginesData.active, 'engines.active missing');
      assert.ok(enginesData.omlx?.status, 'engines.omlx.status missing');
      assert.ok(Array.isArray(enginesData.omlx?.models), 'engines.omlx.models must be array');
      assert.equal(typeof enginesData.agy?.installed, 'boolean');
      assert.equal(typeof enginesData.claude?.installed, 'boolean');
    });

    await step('didactum_profiles creates 2nd learner, verifies isolation, cleans up', async () => {
      const originalProfileId = initialState.activeProfileId;

      const created = await client.callTool('didactum_profiles', {
        action: 'create',
        name: 'MCP Verify Learner',
        switchTo: true,
      });
      assert.equal(created.isError, false, created.text);
      const secondId = created.data.profile?.id;
      assert.ok(secondId && secondId !== originalProfileId, 'expected distinct 2nd profile id');
      assert.equal(created.data.activeProfileId, secondId);

      // Create a conversation inside learner #2.
      const conv = await client.callTool('didactum_command', {
        name: 'create_conversation',
        args: { title: 'Learner Two Isolated Session' },
      });
      assert.equal(conv.isError, false, conv.text);
      const secondConvId = conv.data.id;
      assert.ok(secondConvId, 'expected conversation id');

      // Switch back to learner #1 and assert learner #2's conversation does NOT leak across profiles.
      const switchedBack = await client.callTool('didactum_profiles', {
        action: 'switch',
        id: originalProfileId,
      });
      assert.equal(switchedBack.isError, false, switchedBack.text);
      assert.equal(switchedBack.data.activeProfileId, originalProfileId);

      const learnerOneConvs = await client.callTool('didactum_command', {
        name: 'list_conversations',
        args: {},
      });
      assert.equal(learnerOneConvs.isError, false, learnerOneConvs.text);
      const leaked = (learnerOneConvs.data || []).some((c) => c.id === secondConvId);
      assert.equal(leaked, false, 'learner #2 conversation leaked into learner #1!');

      // Clean up temporary 2nd learner profile.
      const deleted = await client.callTool('didactum_profiles', {
        action: 'delete',
        id: secondId,
      });
      assert.equal(deleted.isError, false, deleted.text);
      assert.equal(deleted.data.activeProfileId, originalProfileId);
    });

    await step('didactum_settings toggles offlineMode & update_check respects Strict Offline Mode', async () => {
      const before = await client.callTool('didactum_settings');
      assert.equal(before.isError, false, before.text);
      const origOffline = before.data.offlineMode;
      const origUpdateUrl = before.data.updateUrl ?? null;

      try {
        // Toggle offlineMode ON and point updateSource at a synthetic HTTPS manifest URL.
        const onRes = await client.callTool('didactum_settings', {
          offlineMode: true,
          updateSource: 'https://updates.didactum.invalid/manifest.json',
        });
        assert.equal(onRes.isError, false, onRes.text);
        assert.equal(onRes.data.offlineMode, true);

        // Update check MUST block locally on Strict Offline Mode without touching the network.
        const upd = await client.callTool('didactum_update_check');
        assert.equal(upd.isError, false, upd.text);
        assert.equal(upd.data.state, 'blocked');
        assert.equal(upd.data.blocked, 'offline_mode');

        // Toggle offlineMode OFF and verify persistence.
        const offRes = await client.callTool('didactum_settings', { offlineMode: false });
        assert.equal(offRes.isError, false, offRes.text);
        assert.equal(offRes.data.offlineMode, false);
      } finally {
        const restore = await client.callTool('didactum_settings', {
          offlineMode: origOffline,
          updateSource: origUpdateUrl,
        });
        assert.equal(restore.isError, false, restore.text);
      }
    });

    await step('didactum_telemetry_peek confirms clean structure & zero PII', async () => {
      const peek = await client.callTool('didactum_telemetry_peek', { limit: 100 });
      assert.equal(peek.isError, false, peek.text);
      assert.ok(peek.data.consent, 'telemetry consent missing');
      assert.ok(Array.isArray(peek.data.events), 'telemetry events must be array');
      assert.ok(Array.isArray(peek.data.diagnostics), 'telemetry diagnostics must be array');
      assertZeroPii(peek.data);
    });

    await step('didactum_ui_inspect behaves accurately for mode', async () => {
      const ui = await client.callTool('didactum_ui_inspect');
      if (opts.attach && initialState.mode === 'desktop') {
        assert.equal(ui.isError, false, ui.text);
        assert.equal(ui.data.ok, true, ui.text);
        assert.ok(ui.data.value?.viewport?.width > 0, 'viewport width missing');
      } else {
        assert.equal(ui.isError, true, 'expected 501 error in headless mode');
        assert.match(ui.text, /501/);
      }
    });

    if (!opts.attach) {
      await step('live zero-restart hot-swap + same-PID + automatic rollback end-to-end', async () => {
        const beforeSettings = await client.callTool('didactum_settings');
        assert.equal(beforeSettings.isError, false, beforeSettings.text);
        const origUpdateUrl = beforeSettings.data.updateUrl ?? null;

        const beforeState = await client.callTool('didactum_state');
        assert.equal(beforeState.isError, false, beforeState.text);
        const pidBefore = beforeState.data.pid;
        assert.ok(typeof pidBefore === 'number' && pidBefore > 0, 'expected valid OS PID');

        const beforeInfo = await client.callTool('didactum_command', {
          name: 'get_app_info',
          args: {},
        });
        assert.equal(beforeInfo.isError, false, beforeInfo.text);
        const contentOrigin = beforeInfo.data.contentOrigin;
        const compiledRuntimeVersion = beforeInfo.data.runtimeVersion;
        assert.ok(contentOrigin, 'expected contentOrigin from get_app_info');
        assert.ok(compiledRuntimeVersion, 'expected compiled runtimeVersion');

        const kitMarker = 'MCP_LIVE_HOT_KIT_MARKER_99_0_1';
        const webMarker = 'MCP_LIVE_HOT_WEB_MARKER_99_0_1';
        const { distDir, entryJs } = synthesizeLocalHotUpdateDist({
          version: '99.0.1',
          kitMarker,
          webMarker,
        });

        try {
          // Point updateUrl at the synthesized local folder (zero external network!).
          const setSource = await client.callTool('didactum_settings', {
            updateSource: distDir,
          });
          assert.equal(setSource.isError, false, setSource.text);
          assert.equal(setSource.data.updateUrl, distDir);

          // Stage live hot bundle -> assert liveReady === true.
          const staged = await client.callTool('didactum_command', {
            name: 'app_update_stage',
            args: {},
          });
          assert.equal(staged.isError, false, staged.text);
          assert.equal(staged.data.state, 'ready');
          assert.equal(staged.data.mode, 'live');
          assert.equal(staged.data.liveReady, true);
          assert.equal(staged.data.latestVersion, '99.0.1');

          // Apply live hot bundle -> assert liveApplied === true, relaunching === false, SAME OS PID!
          const applied = await client.callTool('didactum_command', {
            name: 'app_update_apply',
            args: {},
          });
          assert.equal(applied.isError, false, applied.text);
          assert.equal(applied.data.liveApplied, true);
          assert.equal(applied.data.relaunching, false);
          assert.equal(applied.data.version, '99.0.1');
          const hotRuntimeVersion = applied.data.runtimeVersion;
          assert.ok(
            typeof hotRuntimeVersion === 'string' && hotRuntimeVersion.startsWith('hot-99.0.1-'),
            `expected hot runtimeVersion, got ${hotRuntimeVersion}`,
          );

          const afterApplyState = await client.callTool('didactum_state');
          assert.equal(afterApplyState.isError, false, afterApplyState.text);
          assert.equal(
            afterApplyState.data.pid,
            pidBefore,
            'live hot update must preserve the exact same OS PID',
          );

          // ContentServer MUST immediately serve the new hot kit.js marker!
          const hotKitRes = await fetch(`${contentOrigin}/__didactum/kit.${hotRuntimeVersion}.js`);
          assert.equal(hotKitRes.status, 200, `expected 200 for hot kit.js, got ${hotKitRes.status}`);
          const hotKitBody = await hotKitRes.text();
          assert.ok(
            hotKitBody.includes(kitMarker),
            'ContentServer did not serve the hot-swapped kit.js marker',
          );

          // Headless /__hot mirror MUST serve manifest + web asset & survive a duplicate manifest fetch.
          if (headless?.url) {
            const m1 = await fetch(`${headless.url}/__hot/manifest.json`);
            assert.equal(m1.status, 200);
            const m1Json = await m1.json();
            assert.equal(m1Json.entryJs, entryJs);

            const m2 = await fetch(`${headless.url}/__hot/manifest.json`);
            assert.equal(m2.status, 200, 'duplicate manifest fetch must not trigger false rollback');

            const webRes = await fetch(`${headless.url}/__hot/web/${entryJs}`);
            assert.equal(webRes.status, 200);
            const webBody = await webRes.text();
            assert.ok(webBody.includes(webMarker), 'headless /__hot/web did not serve hot entryJs');
          }

          // Trigger automatic rollback via app_hot_boot_failed -> compiled-in runtime MUST be restored!
          const rollback = await client.callTool('didactum_command', {
            name: 'app_hot_boot_failed',
            args: { reason: 'mcp_e2e_rollback_verification' },
          });
          assert.equal(rollback.isError, false, rollback.text);
          assert.equal(rollback.data.rolledBack, true);
          assert.equal(rollback.data.version, '99.0.1');

          const afterRollbackInfo = await client.callTool('didactum_command', {
            name: 'get_app_info',
            args: {},
          });
          assert.equal(afterRollbackInfo.isError, false, afterRollbackInfo.text);
          assert.equal(
            afterRollbackInfo.data.runtimeVersion,
            compiledRuntimeVersion,
            'rollback must restore compiled-in runtimeVersion',
          );

          const restoredKitRes = await fetch(
            `${contentOrigin}/__didactum/kit.${compiledRuntimeVersion}.js`,
          );
          assert.equal(restoredKitRes.status, 200);
          const restoredKitBody = await restoredKitRes.text();
          assert.equal(
            restoredKitBody.includes(kitMarker),
            false,
            'compiled-in kit.js must not contain hot marker after rollback',
          );

          if (headless?.url) {
            const afterHotManifest = await fetch(`${headless.url}/__hot/manifest.json`);
            assert.equal(afterHotManifest.status, 404, '/__hot/manifest.json must 404 after rollback');
          }

          const afterRollbackState = await client.callTool('didactum_state');
          assert.equal(afterRollbackState.data.pid, pidBefore, 'rollback must keep same OS PID');
        } finally {
          const restore = await client.callTool('didactum_settings', {
            updateSource: origUpdateUrl,
          });
          assert.equal(restore.isError, false, restore.text);
          rmSync(distDir, { recursive: true, force: true });
        }
      });
    }

    if (opts.liveCli) {
      await step('--live-cli sends real tutor turns via every detected CLI engine', async () => {
        const agyReady = Boolean(enginesData?.agy?.installed);
        const claudeReady = Boolean(
          enginesData?.claude?.installed && enginesData?.claude?.backendIntegrated !== false,
        );
        const targets = [];
        if (agyReady) {
          // Prefer gemini-4-hydrogen + medium when present to regress-test the effort-suffix conflict fix.
          const agyModels = Array.isArray(enginesData?.agy?.models) ? enginesData.agy.models : [];
          const hydrogen = agyModels.find((m) => typeof m?.id === 'string' && m.id.includes('hydrogen'));
          targets.push({
            provider: 'agy',
            model: hydrogen?.id || undefined,
            effort: hydrogen ? 'medium' : 'low',
          });
        }
        if (claudeReady) {
          targets.push({
            provider: 'claude',
            model: 'sonnet',
            effort: 'low',
          });
        }
        assert.ok(
          targets.length > 0,
          'No supported CLI engine (agy/claude) detected for --live-cli verification',
        );

        const prevSettings = (await client.callTool('didactum_settings')).data;
        try {
          const online = await client.callTool('didactum_settings', { offlineMode: false });
          assert.equal(online.isError, false, online.text);

          for (const target of targets) {
            const selArgs = { provider: target.provider, effort: target.effort };
            if (target.model) selArgs.model = target.model;
            const sel = await client.callTool('didactum_select_engine', selArgs);
            assert.equal(sel.isError, false, `[${target.provider}] select failed: ${sel.text}`);

            const turn = await client.callTool(
              'didactum_chat_send',
              { message: 'Reply with OK', timeoutSecs: 90 },
              100_000,
            );
            assert.equal(turn.isError, false, `[${target.provider}] chat failed: ${turn.text}`);
            assert.equal(turn.data.ok, true, `[${target.provider}] CLI chat turn failed: ${turn.text}`);
            assert.equal(
              turn.data.error,
              null,
              `[${target.provider}] unexpected CLI error: ${turn.data.error}`,
            );
            assert.ok(
              typeof turn.data.text === 'string' && turn.data.text.trim().length > 0,
              `[${target.provider}] empty CLI reply text`,
            );
            console.log(
              `  [live-cli] ${target.provider}${target.model ? ` (${target.model} / ${target.effort})` : ` (${target.effort})`} OK in ${turn.data.elapsedMs}ms`,
            );
          }
        } finally {
          await client.callTool('didactum_select_engine', {
            provider: prevSettings.engineProvider || 'omlx',
          });
          await client.callTool('didactum_settings', {
            offlineMode: prevSettings.offlineMode ?? true,
          });
        }
      });
    }

    await client.close();
    client = null;

    if (headless) {
      const controlFile = headless.controlFile;
      await stopChild(headless.proc, 'didactum_headless');
      headless = null;
      await step('graceful shutdown removes mcp-control.json', async () => {
        const removed = await waitForRemoval(controlFile);
        assert.equal(removed, true, `mcp-control.json was not removed on shutdown: ${controlFile}`);
      });

      await step('offline: study history answers from SQLite with the app closed', async () => {
        const offline = new McpStdioClient(mcpBin, ['--control-file', controlFile], {});
        try {
          const init = await offline.request('initialize', {
            protocolVersion: '2024-11-05',
            capabilities: {},
            clientInfo: { name: 'verify-live-mcp-offline', version: '1.0.0' },
          });
          assertAntiSpoilerInstructions(init);
          await assertStudyMemory(offline);
          const live = await offline.callTool('didactum_state');
          assert.equal(live.isError, true, 'live tools must report the app as closed');
        } finally {
          await offline.close();
        }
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
