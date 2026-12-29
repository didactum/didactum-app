#!/usr/bin/env node
// Acceptance harness: drives a complete lesson through Didactum's MCP surface
// (`didactum-mcp --stdio`) and nothing else.
//
// Usage:
//   node scripts/lesson-through-mcp.mjs                  # fresh `scripts/dev.sh app` + mock local engine
//   node scripts/lesson-through-mcp.mjs --live           # fresh `scripts/dev.sh app` + configured engine
//   node scripts/lesson-through-mcp.mjs --installed      # attach to installed app (waits for owner Allow)
//   node scripts/lesson-through-mcp.mjs --socket <path>  # attach to explicit control.sock
//   node scripts/lesson-through-mcp.mjs --mcp-bin <path> # explicit didactum-mcp binary

import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync, statSync } from 'node:fs';
import http from 'node:http';
import { homedir, tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { performance } from 'node:perf_hooks';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '..');

const PNG_SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

// Latency budgets (p50, ms) from CONTROL.md.
const BUDGET_SEE_TEXT_MS = 150;
const BUDGET_SEE_IMAGE_MS = 400;
const BUDGET_ACT_MS = 600;

// Fixture strings that must never leak through tutor-reach `see` before answering.
const SECRET_EXPLANATION = 'EXPLANATION_SECRET_PHASE_PI_9182';
const SECRET_CONCEPT = 'CONCEPT_SECRET_INTERFERENCE_7341';

const DECK_TITLE = 'Wave Interference Slides';
const QUIZ_TITLE = 'Wave Interference Check';
const CARDS_TITLE = 'Wave Interference Flashcards';
const POINT_TERM = 'Fringe Spacing';

function printHelp() {
  console.log(
    [
      'Usage: node scripts/lesson-through-mcp.mjs [options]',
      '',
      'Options:',
      '  --live             Launch a fresh dev app using the configured engine (no mock local engine)',
      '  --installed        Attach to the installed Didactum app (waits for owner Allow)',
      '  --socket <path>    Attach to an explicit control.sock path',
      '  --mcp-bin <path>   Explicit path to the didactum-mcp binary',
      '  -h, --help         Show this help message',
    ].join('\n'),
  );
}

function parseArgs(argv) {
  const opts = {
    live: false,
    installed: false,
    socketPath: null,
    mcpBin: null,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--live') {
      opts.live = true;
    } else if (arg === '--installed') {
      opts.installed = true;
    } else if (arg === '--socket') {
      opts.socketPath = argv[++i] || null;
      if (!opts.socketPath) throw new Error('--socket requires a path');
    } else if (arg === '--mcp-bin') {
      opts.mcpBin = argv[++i] || null;
      if (!opts.mcpBin) throw new Error('--mcp-bin requires a path');
    } else if (arg === '--help' || arg === '-h') {
      printHelp();
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return opts;
}

function installedControlSock() {
  if (process.platform === 'darwin') {
    return join(homedir(), 'Library', 'Application Support', 'didactum', 'control.sock');
  }
  return join(
    process.env.XDG_DATA_HOME || join(homedir(), '.local', 'share'),
    'didactum',
    'control.sock',
  );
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
  const candidates = [explicitPath, envBin, ...targetBins].filter(Boolean);
  for (const p of candidates) {
    if (existsSync(p)) return p;
  }
  throw new Error('didactum-mcp binary not found; build it with `scripts/dev.sh app` or `cargo build -p didactum-mcp`');
}

function startMockLocalEngine(expectedKey) {
  let reqIndex = 0;
  const seenRequests = [];
  const continuePrompts = [];
  const makeResults = new Map();
  let typedTurns = 0;

  const extractText = (content) => {
    if (typeof content === 'string') return content;
    if (Array.isArray(content)) {
      return content
        .map((part) => (typeof part === 'string' ? part : typeof part?.text === 'string' ? part.text : ''))
        .join('\n');
    }
    return '';
  };

  const sendSse = (res, id, chunks) => {
    res.writeHead(200, {
      'content-type': 'text/event-stream',
      'cache-control': 'no-cache',
      connection: 'keep-alive',
    });
    for (const [delta, finish = null] of chunks) {
      res.write(
        `data: ${JSON.stringify({
          id,
          object: 'chat.completion.chunk',
          choices: [{ index: 0, delta, finish_reason: finish }],
        })}\n\n`,
      );
    }
    res.write('data: [DONE]\n\n');
    res.end();
  };

  const server = http.createServer((req, res) => {
    if (req.url === '/health') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ status: 'ok' }));
      return;
    }
    if (req.url === '/v1/models') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ data: [{ id: 'inkling-mock-4b', object: 'model' }] }));
      return;
    }
    if (req.url === '/v1/chat/completions' && req.method === 'POST') {
      if (expectedKey) {
        assert.equal(req.headers.authorization, `Bearer ${expectedKey}`, 'mock local engine API key mismatch');
      }
      let body = '';
      req.on('data', (chunk) => {
        body += chunk;
      });
      req.on('end', () => {
        const parsed = JSON.parse(body);
        seenRequests.push(parsed);
        reqIndex += 1;
        const id = `chatcmpl-control-e-${reqIndex}`;
        const messages = Array.isArray(parsed.messages) ? parsed.messages : [];
        const lastMsg = messages[messages.length - 1];
        const userMsgs = messages.filter((m) => m.role === 'user');
        const lastUserText = extractText(userMsgs[userMsgs.length - 1]?.content);

        // Second half of any turn (after tool results come back).
        if (lastMsg?.role === 'tool') {
          const turnToolMsgs = [];
          for (let i = messages.length - 1; i >= 0 && messages[i]?.role === 'tool'; i--) {
            turnToolMsgs.unshift(messages[i]);
          }
          for (const tm of turnToolMsgs) {
            const callId = String(tm.tool_call_id || '');
            if (callId.startsWith('call_deck_') || callId.startsWith('call_quiz_') || callId.startsWith('call_cards_')) {
              const raw = extractText(tm.content);
              let data = null;
              try {
                data = JSON.parse(raw);
              } catch {}
              makeResults.set(callId, { raw, parsed: data });
            }
          }
          const ids = new Set(turnToolMsgs.map((tm) => String(tm.tool_call_id || '')));
          if (ids.has('call_deck_1')) {
            sendSse(res, id, [
              [{ content: `I planned our arc and built **${DECK_TITLE}**. Click through to the last slide when ready.` }],
              [{}, 'stop'],
            ]);
          } else if (ids.has('call_quiz_2')) {
            sendSse(res, id, [
              [{ content: `Step 1 is done — I added **${QUIZ_TITLE}** for you.` }],
              [{}, 'stop'],
            ]);
          } else if (ids.has('call_cards_3')) {
            sendSse(res, id, [
              [{ content: `Step 2 is done — I added **${CARDS_TITLE}** for review.` }],
              [{}, 'stop'],
            ]);
          } else {
            sendSse(res, id, [
              [{ content: 'All steps in the arc are complete.' }],
              [{}, 'stop'],
            ]);
          }
          return;
        }

        if (!lastUserText.includes('[CONTINUE]')) {
          typedTurns += 1;
          // Turn 1: plan a 3-step arc and build step 1 (a 4-slide deck).
          sendSse(res, id, [
            [{}],
            [
              {
                tool_calls: [
                  {
                    index: 0,
                    id: 'call_plan_1',
                    type: 'function',
                    function: {
                      name: 'plan',
                      arguments: JSON.stringify({
                        goal: 'Understand wave interference, check recall, and lock in the key equations.',
                        steps: [
                          { purpose: 'explain', kind: 'slideshow', title: DECK_TITLE },
                          { purpose: 'check', kind: 'quiz', title: QUIZ_TITLE },
                          { purpose: 'keep', kind: 'flashcards', title: CARDS_TITLE },
                        ],
                      }),
                    },
                  },
                  {
                    index: 1,
                    id: 'call_deck_1',
                    type: 'function',
                    function: {
                      name: 'make',
                      arguments: JSON.stringify({
                        kind: 'slideshow',
                        step: 1,
                        title: DECK_TITLE,
                        subject: 'Physics',
                        topic: 'Wave Optics',
                        difficulty: 'intermediate',
                        summary: 'Four-slide walkthrough of superposition, nodes, and fringe spacing.',
                        tags: ['waves', 'optics', 'interference'],
                        slides: [
                          {
                            id: 'superposition',
                            layout: 'hero',
                            title: 'Superposition Principle',
                            bodyHtml: '<p>Overlapping waves add their displacements at every point.</p>',
                          },
                          {
                            id: 'constructive',
                            layout: 'hero',
                            title: 'Constructive Interference',
                            bodyHtml: '<p>In-phase crests reinforce to double the amplitude.</p>',
                          },
                          {
                            id: 'destructive',
                            layout: 'hero',
                            title: 'Destructive Nodes',
                            bodyHtml: '<p>Out-of-phase waves cancel at a destructive node.</p>',
                          },
                          {
                            id: 'fringes',
                            layout: 'hero',
                            title: POINT_TERM,
                            bodyHtml: '<p>Bright fringes separate by wavelength times screen distance over slit gap.</p>',
                          },
                        ],
                      }),
                    },
                  },
                ],
              },
              'tool_calls',
            ],
          ]);
          return;
        }

        // Automatic [CONTINUE] turns: answer one arc step at a time.
        continuePrompts.push(lastUserText);
        if (continuePrompts.length === 1) {
          // [CONTINUE] #1 (after step 1 slideshow completes): make step 2 (quiz) only.
          sendSse(res, id, [
            [{}],
            [
              {
                tool_calls: [
                  {
                    index: 0,
                    id: 'call_quiz_2',
                    type: 'function',
                    function: {
                      name: 'make',
                      arguments: JSON.stringify({
                        kind: 'quiz',
                        step: 2,
                        title: QUIZ_TITLE,
                        subject: 'Physics',
                        topic: 'Wave Optics',
                        difficulty: 'intermediate',
                        summary: 'Quick check on destructive interference phase shift.',
                        tags: ['waves', 'quiz'],
                        questions: [
                          {
                            type: 'choice',
                            concept: SECRET_CONCEPT,
                            prompt: 'What path difference produces destructive interference between two coherent waves?',
                            choices: [
                              'A whole number of wavelengths',
                              'Half a wavelength shift',
                              'Zero path difference',
                            ],
                            correct_index: 1,
                            explanation: SECRET_EXPLANATION,
                          },
                        ],
                      }),
                    },
                  },
                ],
              },
              'tool_calls',
            ],
          ]);
          return;
        }

        if (continuePrompts.length === 2) {
          // [CONTINUE] #2 (after step 2 quiz completes): make step 3 (flashcards) only.
          sendSse(res, id, [
            [{}],
            [
              {
                tool_calls: [
                  {
                    index: 0,
                    id: 'call_cards_3',
                    type: 'function',
                    function: {
                      name: 'make',
                      arguments: JSON.stringify({
                        kind: 'flashcards',
                        step: 3,
                        title: CARDS_TITLE,
                        subject: 'Physics',
                        topic: 'Wave Optics',
                        difficulty: 'intermediate',
                        summary: 'Spaced-repetition cards for wave interference.',
                        tags: ['waves', 'flashcards'],
                        cards: [
                          {
                            front: 'What condition causes destructive interference?',
                            back: 'A path difference of half a wavelength (odd multiples of lambda / 2).',
                            hint: 'Crest meets trough',
                          },
                          {
                            front: 'How does fringe spacing change if slit separation doubles?',
                            back: 'Fringe spacing halves.',
                          },
                        ],
                      }),
                    },
                  },
                ],
              },
              'tool_calls',
            ],
          ]);
          return;
        }

        sendSse(res, id, [
          [{ content: 'All three steps of our wave interference arc are finished.' }],
          [{}, 'stop'],
        ]);
      });
      return;
    }
    res.writeHead(404);
    res.end('not found');
  });

  return new Promise((resolveServer) => {
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address();
      resolveServer({
        url: `http://127.0.0.1:${addr.port}`,
        seenRequests,
        continuePrompts,
        makeResults,
        get typedTurns() {
          return typedTurns;
        },
        close: () => new Promise((r) => server.close(r)),
      });
    });
  });
}

class McpStdioClient {
  constructor(binPath, args, env = {}) {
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

  request(method, params = {}, timeoutMs = 45_000) {
    const id = this.nextId++;
    return new Promise((resolveReq, rejectReq) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        rejectReq(new Error(`MCP request '${method}' (id=${id}) timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      this.pending.set(id, { resolve: resolveReq, reject: rejectReq, timer });
      this.proc.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
    });
  }

  notify(method, params = {}) {
    this.proc.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method, params })}\n`);
  }

  async initialize(clientName) {
    const init = await this.request('initialize', {
      protocolVersion: '2025-03-26',
      capabilities: {},
      clientInfo: { name: clientName, version: '1.0.0' },
    });
    this.notify('notifications/initialized', {});
    return init;
  }

  async callTool(name, args = {}, timeoutMs = 45_000) {
    const t0 = performance.now();
    const result = await this.request('tools/call', { name, arguments: args }, timeoutMs);
    const elapsedMs = performance.now() - t0;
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
      elapsedMs,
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
        console.warn(`[lesson] ${label} did not exit on SIGTERM; sending SIGKILL`);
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

async function spawnDevApp(dataDir, extraEnv = {}) {
  const env = {
    ...process.env,
    DIDACTUM_DATA_DIR: dataDir,
    ...extraEnv,
  };
  const proc = spawn('bash', [join(ROOT, 'scripts', 'dev.sh'), 'app'], {
    cwd: ROOT,
    stdio: ['ignore', 'pipe', 'pipe'],
    env,
  });

  const stderrLines = [];
  const stdoutLines = [];
  proc.stdout.setEncoding('utf8');
  proc.stdout.on('data', (chunk) => {
    for (const line of chunk.split(/\r?\n/)) {
      if (line.trim()) stdoutLines.push(line);
    }
  });
  proc.stderr.setEncoding('utf8');
  proc.stderr.on('data', (chunk) => {
    for (const line of chunk.split(/\r?\n/)) {
      if (line.trim()) stderrLines.push(line);
    }
  });

  const sockPath = join(dataDir, 'control.sock');
  const deadline = Date.now() + 90_000;
  while (Date.now() < deadline) {
    if (proc.exitCode !== null) {
      throw new Error(
        `scripts/dev.sh app exited early (code=${proc.exitCode}).\nstdout:\n${stdoutLines.slice(-20).join('\n')}\nstderr:\n${stderrLines.slice(-40).join('\n')}`,
      );
    }
    if (existsSync(sockPath)) break;
    await new Promise((r) => setTimeout(r, 150));
  }
  if (!existsSync(sockPath)) {
    await stopChild(proc, 'dev.sh app');
    throw new Error(
      `Timed out waiting for control.sock (${sockPath}).\nstderr:\n${stderrLines.slice(-40).join('\n')}`,
    );
  }
  if (process.platform !== 'win32') {
    const mode = statSync(sockPath).mode & 0o777;
    assert.equal(mode, 0o600, `control.sock permissions must be 0600, got 0${mode.toString(8)}`);
  }
  return { proc, socketPath: sockPath, stderrLines };
}

function percentile(values, p) {
  assert.ok(values.length > 0, 'cannot compute percentile of empty samples');
  const sorted = [...values].sort((a, b) => a - b);
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.floor((sorted.length - 1) * p)));
  return sorted[idx];
}

function assertPngBlock(res, label) {
  const img = (res.content || []).find((c) => c.type === 'image');
  assert.ok(img, `${label}: expected image content block`);
  assert.equal(img.mimeType, 'image/png', `${label}: expected image/png`);
  const bytes = Buffer.from(String(img.data || ''), 'base64');
  assert.ok(bytes.length > 64, `${label}: PNG too small (${bytes.length} bytes)`);
  assert.deepEqual(bytes.subarray(0, 8), PNG_SIGNATURE, `${label}: invalid PNG signature`);
  return bytes;
}

function findRef(outlineText, role, nameRe, prefix = null) {
  const lines = String(outlineText || '').split(/\r?\n/);
  for (const line of lines) {
    const m = /^\s*([ms]\d+)\s+(\S+)\s+"((?:[^"\\]|\\.)*)"/.exec(line);
    if (!m) continue;
    const [, ref, lineRole, rawName] = m;
    if (prefix && !ref.startsWith(prefix)) continue;
    if (role && lineRole !== role) continue;
    const name = rawName.replace(/\\"/g, '"');
    if (nameRe.test(name)) return ref;
  }
  return null;
}

function findAllRefs(outlineText, role, prefix = null) {
  const out = [];
  const lines = String(outlineText || '').split(/\r?\n/);
  for (const line of lines) {
    const m = /^\s*([ms]\d+)\s+(\S+)\s+"((?:[^"\\]|\\.)*)"/.exec(line);
    if (!m) continue;
    const [, ref, lineRole, rawName] = m;
    if (prefix && !ref.startsWith(prefix)) continue;
    if (role && lineRole !== role) continue;
    out.push({ ref, role: lineRole, name: rawName.replace(/\\"/g, '"'), line });
  }
  return out;
}

async function pollSee(client, args, predicate, timeoutMs = 20_000, label = 'see') {
  const deadline = Date.now() + timeoutMs;
  let last = null;
  let lastErr = null;
  while (Date.now() < deadline) {
    try {
      const res = await client.callTool('see', args);
      last = res;
      lastErr = null;
      if (!res.isError && predicate(res)) return res;
    } catch (err) {
      lastErr = err;
    }
    await new Promise((r) => setTimeout(r, 200));
  }
  const detail = lastErr
    ? String(lastErr)
    : `isError=${last?.isError} state=${last?.data?.state} text=${String(last?.text || '').slice(-2500)}`;
  throw new Error(`Timed out waiting for ${label}: ${detail}`);
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const seeTextSamples = [];
  const seeImageSamples = [];
  const actSamples = [];

  const timedSee = async (client, args) => {
    const res = await client.callTool('see', args);
    if (!res.isError) {
      if (args.image === false) seeTextSamples.push(res.elapsedMs);
      else seeImageSamples.push(res.elapsedMs);
    }
    return res;
  };

  const timedAct = async (client, args, timeoutMs = 75_000) => {
    const res = await client.callTool('act', args, timeoutMs);
    if (!res.isError) actSamples.push(res.elapsedMs);
    return res;
  };

  let mockLocalEngine = null;
  let tempDir = null;
  let devApp = null;
  let fullClient = null;
  let tutorClient = null;

  try {
    let socketPath;
    if (opts.installed || opts.socketPath) {
      socketPath = opts.socketPath || installedControlSock();
      if (!existsSync(socketPath)) {
        throw new Error(`control.sock not found at ${socketPath}`);
      }
      if (opts.installed) {
        console.log('[lesson] attached to installed app; click Allow in Didactum when prompted.');
      }
    } else {
      tempDir = makeTempDataDir('da-lesson-');
      const extraEnv = {};
      if (!opts.live) {
        const apiKey = 'didactum-lesson-mcp-mock-key';
        mockLocalEngine = await startMockLocalEngine(apiKey);
        extraEnv.DIDACTUM_LOCAL_ENGINE_URL = mockLocalEngine.url;
        extraEnv.DIDACTUM_LOCAL_ENGINE_API_KEY = apiKey;
      }
      devApp = await spawnDevApp(tempDir, extraEnv);
      socketPath = devApp.socketPath;
      console.log(`[lesson] launched isolated dev app (pid=${devApp.proc.pid}, socket=${socketPath})`);
    }

    const mcpBin = findMcpBinary(opts.mcpBin);
    fullClient = new McpStdioClient(mcpBin, ['--stdio', '--socket', socketPath]);
    await fullClient.initialize('lesson-through-mcp');

    // Wait for the desktop shell to mount and report Studio.
    let initialSee = await pollSee(
      fullClient,
      { of: 'window', image: false },
      (r) =>
        /^Didactum .+ · profile ".+"/.test(String(r.data?.state || '')) &&
        Boolean(findRef(r.text, 'textbox', /Ask, or drop|Message/i, 'm') || /#chat-input\b/.test(r.text)),
      25_000,
      'app shell ready',
    );

    // Step 0: Close the starter lesson through its own button first (Ruling 31c).
    const closeStarterRef = findRef(initialSee.text, 'button', /^Close and browse the library$/i, 'm');
    if (closeStarterRef) {
      const closed = await timedAct(fullClient, { on: closeStarterRef, do: 'click' });
      assert.equal(closed.isError, false, `closing starter lesson failed: ${closed.text}`);
      console.log(`[lesson] closed starter lesson via ${closeStarterRef}`);
    }

    // Step 1: `see` (Studio, empty stage) — measure both text and image.
    const emptyTextSee = await pollSee(
      fullClient,
      { of: 'window', image: false },
      (r) => {
        const st = String(r.data?.state || '');
        return st.includes('· Studio ·') && !st.includes('· showing "');
      },
      10_000,
      'Studio empty stage',
    );
    const emptyTextTimed = await timedSee(fullClient, { of: 'window', image: false });
    assert.equal(emptyTextTimed.isError, false, emptyTextTimed.text);
    assert.match(String(emptyTextTimed.data?.state || ''), /· Studio ·/);
    assert.ok(!String(emptyTextTimed.data?.state || '').includes('· showing "'), `expected empty stage, got: ${emptyTextTimed.data?.state}`);

    const emptyImgTimed = await timedSee(fullClient, { of: 'window', image: true });
    assert.equal(emptyImgTimed.isError, false, emptyImgTimed.text);
    assertPngBlock(emptyImgTimed, 'initial window see');
    console.log(`[lesson] step 1 ok: Studio empty stage (${emptyTextTimed.data?.state})`);

    // Locate `#chat-input` (and verify both E3 `data-control` markers on local dev builds).
    if (!opts.installed && !opts.socketPath) {
      assert.match(emptyTextSee.text, /#chat-input\b/, `missing #chat-input in outline:\n${emptyTextSee.text}`);
      assert.match(emptyTextSee.text, /#chat-send\b/, `missing #chat-send in outline:\n${emptyTextSee.text}`);
    }
    const chatTarget = /#chat-input\b/.test(emptyTextSee.text)
      ? '#chat-input'
      : findRef(emptyTextSee.text, 'textbox', /Ask, or drop|Message/i, 'm');
    assert.ok(chatTarget, `chat input not found in outline:\n${emptyTextSee.text}`);

    // Step 2: Turn 1 — `act type` into `#chat-input` with `submit: true` -> `wait for: turn`.
    const seqBeforeTurn1 = (await fullClient.callTool('wait', { for: 'idle', timeout_s: 5 })).data?.seq ?? 0;
    const tTurn1Start = performance.now();
    const sent1 = await timedAct(fullClient, {
      on: chatTarget,
      do: 'type',
      text: 'Teach me wave interference with a slideshow, then a quiz and flashcards.',
      submit: true,
    });
    assert.equal(sent1.isError, false, `chat submit turn 1 failed: ${sent1.text}`);

    const turn1Wait = await fullClient.callTool(
      'wait',
      { for: 'turn', since: seqBeforeTurn1, timeout_s: 30 },
      40_000,
    );
    const turn1ElapsedMs = performance.now() - tTurn1Start;
    assert.equal(turn1Wait.isError, false, `wait(turn 1) failed: ${turn1Wait.text}`);
    const turn1Events = Array.isArray(turn1Wait.data?.events) ? turn1Wait.data.events : [];
    assert.ok(
      turn1Events.some((e) => /turn started/i.test(e)) && turn1Events.some((e) => /turn finished/i.test(e)),
      `expected turn_started and turn_done in wait(turn 1), got: ${JSON.stringify(turn1Events)}`,
    );
    console.log(`[lesson] step 2 ok: turn 1 finished in ${Math.round(turn1ElapsedMs)} ms (${JSON.stringify(turn1Events)})`);

    // Step 3: `see` (slideshow showing; outline has `s` refs; image is PNG).
    const deckReadySee = await pollSee(
      fullClient,
      { of: 'stage', image: false },
      (r) =>
        String(r.data?.state || '').includes(DECK_TITLE) &&
        /\bs\d+\b/.test(r.text) &&
        /Superposition Principle/i.test(r.text),
      15_000,
      'slideshow mounted with s-refs',
    );
    const deckTextSee = await timedSee(fullClient, { of: 'stage', image: false });
    assert.equal(deckTextSee.isError, false, deckTextSee.text);
    assert.match(deckTextSee.text, /\bs\d+\b/);
    const deckImgSee = await timedSee(fullClient, { of: 'stage', image: true });
    assert.equal(deckImgSee.isError, false, deckImgSee.text);
    assertPngBlock(deckImgSee, 'slideshow stage see');
    console.log(`[lesson] step 3 ok: slideshow visible with s-refs (${deckReadySee.data?.state})`);

    // Step 4: `show { slide: 3 }`.
    const slide3Res = await fullClient.callTool('show', { slide: 3 });
    assert.equal(slide3Res.isError, false, `show(slide: 3) failed: ${slide3Res.text}`);
    assert.match(String(slide3Res.data?.state || ''), /slide 3\/4/, `expected slide 3/4, got: ${slide3Res.data?.state}`);
    const slide3See = await pollSee(
      fullClient,
      { of: 'stage', image: false },
      (r) => /Destructive Nodes/i.test(r.text),
      5_000,
      'slide 3 visible',
    );
    console.log(`[lesson] step 4 ok: show(slide: 3) -> ${slide3Res.data?.state}`);

    const assertNoChatLoadFailure = (outlineText, context) => {
      assert.ok(
        !/That lesson didn[’']t load|That step didn[’']t finish/i.test(outlineText),
        `${context}: chat reported an unloaded lesson or failed step:\n${outlineText}`,
      );
    };

    const assertMakeOk = (callId, expectedTitle) => {
      if (!mockLocalEngine) return;
      const entry = mockLocalEngine.makeResults.get(callId);
      assert.ok(entry, `missing tool result for ${callId} (saw: ${[...mockLocalEngine.makeResults.keys()].join(', ')})`);
      assert.ok(
        entry.parsed && typeof entry.parsed === 'object' && !entry.parsed.error,
        `${callId} returned error or invalid JSON: ${entry.raw}`,
      );
      const createdId = entry.parsed.explainerId || entry.parsed.id;
      assert.ok(typeof createdId === 'string' && createdId.length > 0, `${callId} missing explainerId: ${entry.raw}`);
      if (expectedTitle && entry.parsed.title) {
        assert.equal(entry.parsed.title, expectedTitle, `${callId} unexpected title: ${entry.raw}`);
      }
    };

    // Step 5: Advance slide as a learner does, by clicking on the slide (Ruling 31c) -> slide 4/4 (last slide completes step 1).
    const seqBeforeContinue1 = (await fullClient.callTool('wait', { for: 'idle', timeout_s: 5 })).data?.seq ?? 0;
    const slide3ClickRef =
      findRef(slide3See.text, 'heading', /Destructive Nodes/i, 's') ||
      findRef(slide3See.text, 'text', /destructive node/i, 's');
    assert.ok(slide3ClickRef, `expected clickable heading/text ref on slide 3:\n${slide3See.text}`);
    const advanceRes = await timedAct(fullClient, { on: slide3ClickRef, do: 'click' });
    assert.equal(advanceRes.isError, false, `slide advance click failed: ${advanceRes.text}`);
    const slide4See = await pollSee(
      fullClient,
      { of: 'stage', image: false },
      (r) => String(r.data?.state || '').includes('slide 4/4') && new RegExp(POINT_TERM, 'i').test(r.text),
      10_000,
      'slide 4/4 after click',
    );
    assert.match(String(slide4See.data?.state || ''), /slide 4\/4/);
    console.log(`[lesson] step 5 ok: learner click advanced to slide 4/4 (${slide4See.data?.state})`);

    // Step 6: `show { point }` on a term on the current slide.
    const pointRes = await fullClient.callTool('show', { point: POINT_TERM });
    assert.equal(pointRes.isError, false, `show(point) failed: ${pointRes.text}`);
    assert.equal(pointRes.data?.outcome, 'opened', `expected show(point) outcome=opened, got: ${JSON.stringify(pointRes.data)}`);
    console.log(`[lesson] step 6 ok: show(point="${POINT_TERM}")`);

    // Step 7: Wait for automatic [CONTINUE] turn after step 1 completes (no typed chat turn; mock makes quiz only).
    const turn2Wait = await fullClient.callTool(
      'wait',
      { for: 'turn', since: seqBeforeContinue1, timeout_s: 30 },
      40_000,
    );
    assert.equal(turn2Wait.isError, false, `wait([CONTINUE] #1) failed: ${turn2Wait.text}`);
    const turn2Events = Array.isArray(turn2Wait.data?.events) ? turn2Wait.data.events : [];
    assert.ok(
      turn2Events.some((e) => /turn finished/i.test(e)),
      `expected automatic [CONTINUE] turn to finish after step 1, got: ${JSON.stringify(turn2Events)}`,
    );
    if (mockLocalEngine) {
      assert.equal(mockLocalEngine.typedTurns, 1, `expected only 1 typed turn, got ${mockLocalEngine.typedTurns}`);
      assert.ok(
        mockLocalEngine.continuePrompts.length >= 1 && mockLocalEngine.continuePrompts[0].includes('[CONTINUE]'),
        `expected [CONTINUE] prompt after step 1, got: ${JSON.stringify(mockLocalEngine.continuePrompts)}`,
      );
      assertMakeOk('call_deck_1', DECK_TITLE);
      assertMakeOk('call_quiz_2', QUIZ_TITLE);
    }
    console.log('[lesson] step 7 ok: automatic [CONTINUE] #1 created quiz after step 1 completed');

    const findTrailButtonRef = (outlineText, titleRe) => {
      const lines = String(outlineText || '').split(/\r?\n/);
      let navIndent = null;
      for (const line of lines) {
        const mNav = /^(\s*)m\d+\s+navigation\s+"((?:[^"\\]|\\.)*)"/.exec(line);
        if (mNav) {
          navIndent = /In this conversation|trail|history|lesson/i.test(mNav[2]) ? mNav[1].length : null;
          continue;
        }
        if (navIndent !== null) {
          const mIndent = /^(\s*)m\d+\s+/.exec(line);
          if (!mIndent || mIndent[1].length <= navIndent) {
            navIndent = null;
            continue;
          }
          const mBtn = /^\s*(m\d+)\s+button\s+"((?:[^"\\]|\\.)*)"/.exec(line);
          if (mBtn && titleRe.test(mBtn[2].replace(/\\"/g, '"'))) {
            return mBtn[1];
          }
        }
      }
      return null;
    };

    // Step 8: Open the quiz by `act click` on its trail entry (and verify chat has no load failure notice).
    const withTrailSee = await pollSee(
      fullClient,
      { of: 'window', image: false },
      (r) =>
        String(r.data?.state || '').includes('· tutor idle ·') &&
        Boolean(findTrailButtonRef(r.text, new RegExp(QUIZ_TITLE, 'i'))),
      10_000,
      'quiz trail entry visible',
    );
    assertNoChatLoadFailure(withTrailSee.text, 'after [CONTINUE] #1');
    const quizTrailRef = findTrailButtonRef(withTrailSee.text, new RegExp(QUIZ_TITLE, 'i'));
    assert.ok(quizTrailRef, `quiz trail button not found in outline:\n${withTrailSee.text}`);
    const openQuizRes = await timedAct(fullClient, { on: quizTrailRef, do: 'click' });
    assert.equal(openQuizRes.isError, false, `clicking quiz trail entry failed: ${openQuizRes.text}`);

    const quizStageSee = await pollSee(
      fullClient,
      { of: 'stage', image: false },
      (r) =>
        String(r.data?.state || '').includes(QUIZ_TITLE) &&
        Boolean(findRef(r.text, 'button', /Half a wavelength shift/i, 's')),
      10_000,
      'quiz loaded on stage',
    );
    console.log(`[lesson] step 8 ok: opened quiz from trail (${quizStageSee.data?.state})`);

    // Step 9: Second client started with `--reach tutor`: `see` hides answers/explanations, `act` is refused.
    tutorClient = new McpStdioClient(mcpBin, ['--stdio', '--socket', socketPath, '--reach', 'tutor']);
    await tutorClient.initialize('lesson-through-mcp-tutor');

    const tutorSee = await timedSee(tutorClient, { of: 'window', image: false });
    assert.equal(tutorSee.isError, false, `tutor see failed: ${tutorSee.text}`);
    assert.equal(tutorSee.data?.level, 'tutor', `expected tutor level, got: ${tutorSee.data?.level}`);
    assert.match(String(tutorSee.data?.state || ''), /you: tutor reach$/);
    assert.ok(!/^\s*m\d+\s+/m.test(tutorSee.text), `tutor reach must not expose app-frame m-refs:\n${tutorSee.text}`);
    assert.ok(
      !tutorSee.text.includes(SECRET_EXPLANATION),
      `tutor see leaked quiz explanation:\n${tutorSee.text}`,
    );
    assert.ok(
      !tutorSee.text.includes(SECRET_CONCEPT),
      `tutor see leaked quiz concept key:\n${tutorSee.text}`,
    );

    const tutorImgSee = await timedSee(tutorClient, { of: 'stage', image: true });
    assert.equal(tutorImgSee.isError, false, `tutor see(image) failed: ${tutorImgSee.text}`);
    assertPngBlock(tutorImgSee, 'tutor stage see');

    const tutorActRefused = await tutorClient.callTool('act', { on: 's1', do: 'click' });
    assert.equal(tutorActRefused.isError, true, `tutor reach act must be refused, got: ${tutorActRefused.text}`);
    assert.match(tutorActRefused.text, /NeedsAllow/, `expected NeedsAllow refusal, got: ${tutorActRefused.text}`);
    console.log('[lesson] step 9 ok: tutor-reach see redacted secrets and act refused with NeedsAllow');

    // Step 10: Full client answers quiz by `act click` while tutor waits for learner -> "answered ...".
    const answerRef = findRef(quizStageSee.text, 'button', /Half a wavelength shift/i, 's');
    assert.ok(answerRef, `quiz answer option ref not found:\n${quizStageSee.text}`);
    const seqBeforeAnswer = (await tutorClient.callTool('wait', { for: 'idle', timeout_s: 5 })).data?.seq ?? 0;
    const waitLearnerPromise = tutorClient.callTool(
      'wait',
      { for: 'learner', since: seqBeforeAnswer, timeout_s: 15 },
      25_000,
    );
    await new Promise((r) => setTimeout(r, 150));

    const answeredAct = await timedAct(fullClient, { on: answerRef, do: 'click' });
    assert.equal(answeredAct.isError, false, `quiz answer click failed: ${answeredAct.text}`);

    const learnerWait = await waitLearnerPromise;
    assert.equal(learnerWait.isError, false, `wait(learner) failed: ${learnerWait.text}`);
    const learnerEvents = Array.isArray(learnerWait.data?.events) ? learnerWait.data.events : [];
    assert.ok(
      learnerEvents.some((line) => typeof line === 'string' && /^answered\b/i.test(line)),
      `expected wait(learner) event starting "answered", got: ${JSON.stringify(learnerEvents)}`,
    );
    if (mockLocalEngine) {
      // Completing step 2 (quiz) triggers automatic [CONTINUE] #2 to build step 3 (flashcards).
      const turn3Wait = await fullClient.callTool(
        'wait',
        { for: 'turn', since: seqBeforeAnswer, timeout_s: 30 },
        40_000,
      );
      assert.equal(turn3Wait.isError, false, `wait([CONTINUE] #2) failed: ${turn3Wait.text}`);
      const turn3Events = Array.isArray(turn3Wait.data?.events) ? turn3Wait.data.events : [];
      assert.ok(
        turn3Events.some((e) => /turn finished/i.test(e)),
        `expected automatic [CONTINUE] #2 turn to finish after quiz, got: ${JSON.stringify(turn3Events)}`,
      );
      assert.equal(mockLocalEngine.typedTurns, 1, `expected only 1 typed turn, got ${mockLocalEngine.typedTurns}`);
      assert.ok(
        mockLocalEngine.continuePrompts.length >= 2 && mockLocalEngine.continuePrompts[1].includes('[CONTINUE]'),
        `expected second [CONTINUE] prompt after quiz, got: ${JSON.stringify(mockLocalEngine.continuePrompts)}`,
      );
      assertMakeOk('call_cards_3', CARDS_TITLE);
      const afterCardsSee = await fullClient.callTool('see', { of: 'window', image: false });
      assert.equal(afterCardsSee.isError, false, afterCardsSee.text);
      assertNoChatLoadFailure(afterCardsSee.text, 'after [CONTINUE] #2');
    }
    console.log(`[lesson] step 10 ok: quiz answered -> wait(learner) returned ${JSON.stringify(learnerEvents)} and [CONTINUE] #2 created flashcards`);

    // Step 10b (mock/dev only): Verify Tauri IPC is unreachable from the sandboxed lesson frame at runtime.
    if (!opts.live && !opts.installed && !opts.socketPath) {
      const probeLesson = await fullClient.callTool('make', {
        kind: 'lesson',
        title: 'IPC Isolation Probe',
        summary: 'Runtime verification that Tauri IPC is absent inside sandboxed lesson frames.',
        html: `<!doctype html><html><body><main><h1>IPC Isolation Probe</h1><p id="ipc-out">pending</p><script>document.getElementById('ipc-out').textContent = (typeof window.__TAURI_INTERNALS__ === 'undefined' && typeof window.__TAURI__ === 'undefined') ? 'tauri-ipc:blocked' : 'tauri-ipc:EXPOSED';</script></main></body></html>`,
      });
      assert.equal(probeLesson.isError, false, `make(IPC probe) failed: ${probeLesson.text}`);
      const probeId = probeLesson.data?.id || probeLesson.data?.explainerId || probeLesson.data?.slug;
      assert.ok(probeId, `expected probe lesson id, got: ${JSON.stringify(probeLesson.data)}`);
      const shownProbe = await fullClient.callTool('show', { artifact: probeId });
      assert.equal(shownProbe.isError, false, `show(IPC probe) failed: ${shownProbe.text}`);
      const probeSee = await pollSee(
        fullClient,
        { of: 'stage', image: false },
        (r) => /tauri-ipc:(blocked|EXPOSED)/.test(r.text),
        8_000,
        'IPC probe rendered',
      );
      assert.ok(probeSee.text.includes('tauri-ipc:blocked'), `lesson frame exposed Tauri IPC:\n${probeSee.text}`);
      assert.ok(!probeSee.text.includes('tauri-ipc:EXPOSED'), `lesson frame exposed Tauri IPC:\n${probeSee.text}`);
      console.log('[lesson] step 10b ok: sandboxed lesson frame confirmed tauri-ipc:blocked at runtime');
    }

    // Step 11: `show { view: "review" }` -> `act` one flashcard flip and rating.
    const reviewShow = await fullClient.callTool('show', { view: 'review' });
    assert.equal(reviewShow.isError, false, `show(view: review) failed: ${reviewShow.text}`);
    assert.match(String(reviewShow.data?.state || ''), /· Review ·/);

    const reviewSee = await pollSee(
      fullClient,
      { of: 'window', image: false },
      (r) => Boolean(findRef(r.text, 'button', /Show answer/i, 'm')),
      10_000,
      'Review deck card loaded',
    );
    const flipRef = findRef(reviewSee.text, 'button', /Show answer/i, 'm');
    assert.ok(flipRef, `Show answer button not found:\n${reviewSee.text}`);
    const flippedRes = await timedAct(fullClient, { on: flipRef, do: 'click' });
    assert.equal(flippedRes.isError, false, `flashcard flip failed: ${flippedRes.text}`);

    const rateSee = await pollSee(
      fullClient,
      { of: 'window', image: false },
      (r) => Boolean(findRef(r.text, 'button', /Good\b/i, 'm')),
      5_000,
      'flashcard rating buttons visible',
    );
    const goodRef = findRef(rateSee.text, 'button', /Good\b/i, 'm');
    assert.ok(goodRef, `Good rating button not found:\n${rateSee.text}`);
    const ratedRes = await timedAct(fullClient, { on: goodRef, do: 'click' });
    assert.equal(ratedRes.isError, false, `flashcard rating failed: ${ratedRes.text}`);
    console.log('[lesson] step 11 ok: flipped and rated flashcard Good in Review');

    // Step 12: Return to Studio so stage is live, then turn Kiosk on through the UI.
    const backStudio = await fullClient.callTool('show', { view: 'studio' });
    assert.equal(backStudio.isError, false, `show(view: studio) failed: ${backStudio.text}`);

    const studioSee = await pollSee(
      fullClient,
      { of: 'window', image: false },
      (r) => Boolean(findRef(r.text, 'button', /Learner 1|Open menu|Studio/i, 'm')),
      10_000,
      'Studio menu anchor visible',
    );
    const anchorRef = findRef(studioSee.text, 'button', /Learner 1/i, 'm');
    assert.ok(anchorRef, `Studio menu trigger not found:\n${studioSee.text}`);
    const menuOpenRes = await timedAct(fullClient, { on: anchorRef, do: 'click' });
    assert.equal(menuOpenRes.isError, false, `opening Studio menu failed: ${menuOpenRes.text}`);

    const kioskMenuSee = await pollSee(
      fullClient,
      { of: 'window', image: false },
      (r) => Boolean(findRef(r.text, 'button', /^Kiosk Mode/i, 'm')),
      5_000,
      'Kiosk Mode row in Studio menu',
    );
    const kioskMenuBtn = findRef(kioskMenuSee.text, 'button', /^Kiosk Mode/i, 'm');
    const kioskModalOpen = await timedAct(fullClient, { on: kioskMenuBtn, do: 'click' });
    assert.equal(kioskModalOpen.isError, false, `opening Kiosk modal failed: ${kioskModalOpen.text}`);

    const kioskDialogSee = await pollSee(
      fullClient,
      { of: 'window', image: false },
      (r) =>
        Boolean(findRef(r.text, 'button', /^Enter Kiosk Mode$/i, 'm')) ||
        Boolean(findRef(r.text, 'button', /^Create password$/i, 'm')),
      5_000,
      'Kiosk modal ready',
    );

    const directEnterRef = findRef(kioskDialogSee.text, 'button', /^Enter Kiosk Mode$/i, 'm');
    if (directEnterRef) {
      const entered = await timedAct(fullClient, { on: directEnterRef, do: 'click' });
      assert.equal(entered.isError, false, `Enter Kiosk Mode failed: ${entered.text}`);
    } else {
      // Fresh library: set educator password, acknowledge recovery code, then enter Kiosk Mode.
      const dialogTextboxes = findAllRefs(kioskDialogSee.text, 'textbox', 'm').filter(
        (b) => !/Ask, or drop|Message/i.test(b.name),
      );
      assert.ok(
        dialogTextboxes.length >= 2,
        `expected 2 password inputs in Kiosk modal, got ${JSON.stringify(dialogTextboxes)}\n${kioskDialogSee.text}`,
      );
      const kioskPass = 'didactum-kiosk-99';
      const typedPw1 = await timedAct(fullClient, {
        on: dialogTextboxes[0].ref,
        do: 'type',
        text: kioskPass,
      });
      assert.equal(typedPw1.isError, false, `typing kiosk password failed: ${typedPw1.text}`);
      const typedPw2 = await timedAct(fullClient, {
        on: dialogTextboxes[1].ref,
        do: 'type',
        text: kioskPass,
      });
      assert.equal(typedPw2.isError, false, `typing kiosk confirm failed: ${typedPw2.text}`);

      const createSee = await pollSee(
        fullClient,
        { of: 'window', image: false },
        (r) => Boolean(findRef(r.text, 'button', /^Create password$/i, 'm')),
        5_000,
        'Create password button',
      );
      const createBtn = findRef(createSee.text, 'button', /^Create password$/i, 'm');
      const created = await timedAct(fullClient, { on: createBtn, do: 'click' });
      assert.equal(created.isError, false, `Create password click failed: ${created.text}`);

      // Debug builds run 2x 600,000-iteration PBKDF2-HMAC-SHA256 (~10s idle, longer under CPU load).
      const recoverySee = await pollSee(
        fullClient,
        { of: 'window', image: false },
        (r) => r.text.includes('Save your recovery code') && Boolean(findRef(r.text, 'checkbox', /.*/, 'm')),
        60_000,
        'Kiosk recovery screen',
      );
      const savedCheckbox = findRef(recoverySee.text, 'checkbox', /.*/, 'm');
      const checked = await timedAct(fullClient, { on: savedCheckbox, do: 'click' });
      assert.equal(checked.isError, false, `checking recovery code failed: ${checked.text}`);

      const enterSee = await pollSee(
        fullClient,
        { of: 'window', image: false },
        (r) => Boolean(findRef(r.text, 'button', /^Enter Kiosk Mode$/i, 'm')),
        10_000,
        'Enter Kiosk Mode button',
      );
      const enterBtn = findRef(enterSee.text, 'button', /^Enter Kiosk Mode$/i, 'm');
      const entered = await timedAct(fullClient, { on: enterBtn, do: 'click' });
      assert.equal(entered.isError, false, `Enter Kiosk Mode click failed: ${entered.text}`);
    }

    // Step 13: Verify Kiosk enforcement: `act` refused with `Kiosk`, `see` still returns stage.
    const kioskOnSee = await pollSee(
      fullClient,
      { of: 'stage', image: false },
      (r) => /kiosk on · you: tutor reach$/.test(String(r.data?.state || '')),
      15_000,
      'kiosk on state',
    );
    const kioskTextTimed = await timedSee(fullClient, { of: 'stage', image: false });
    assert.equal(kioskTextTimed.isError, false, `see under Kiosk failed: ${kioskTextTimed.text}`);
    assert.match(String(kioskTextTimed.data?.state || ''), /kiosk on · you: tutor reach$/);
    assert.match(kioskTextTimed.text, /\bs\d+\b/, `see under Kiosk must still return stage outline:\n${kioskTextTimed.text}`);

    const kioskActRefused = await fullClient.callTool('act', { on: 's1', do: 'click' });
    assert.equal(kioskActRefused.isError, true, `act under Kiosk must be refused, got: ${kioskActRefused.text}`);
    assert.match(kioskActRefused.text, /Kiosk/, `expected Kiosk refusal, got: ${kioskActRefused.text}`);
    console.log(`[lesson] step 12 ok: Kiosk active -> act refused with Kiosk, see returned stage (${kioskOnSee.data?.state})`);

    // Latency p50 summary and budgets.
    const seeTextP50 = percentile(seeTextSamples, 0.5);
    const seeImageP50 = percentile(seeImageSamples, 0.5);
    const actP50 = percentile(actSamples, 0.5);

    console.log(
      `latencies p50: see_text=${seeTextP50.toFixed(1)}ms (n=${seeTextSamples.length}, limit=${BUDGET_SEE_TEXT_MS}ms) ` +
        `see_image=${seeImageP50.toFixed(1)}ms (n=${seeImageSamples.length}, limit=${BUDGET_SEE_IMAGE_MS}ms) ` +
        `act=${actP50.toFixed(1)}ms (n=${actSamples.length}, limit=${BUDGET_ACT_MS}ms)`,
    );

    assert.ok(
      seeTextP50 <= BUDGET_SEE_TEXT_MS,
      `see text p50 ${seeTextP50.toFixed(1)}ms exceeded ${BUDGET_SEE_TEXT_MS}ms`,
    );
    assert.ok(
      seeImageP50 <= BUDGET_SEE_IMAGE_MS,
      `see image p50 ${seeImageP50.toFixed(1)}ms exceeded ${BUDGET_SEE_IMAGE_MS}ms`,
    );
    assert.ok(
      actP50 <= BUDGET_ACT_MS,
      `act p50 ${actP50.toFixed(1)}ms exceeded ${BUDGET_ACT_MS}ms`,
    );

    console.log('lesson: pass');
  } finally {
    if (tutorClient) await tutorClient.close();
    if (fullClient) await fullClient.close();
    if (devApp) await stopChild(devApp.proc, 'dev.sh app');
    if (mockLocalEngine) await mockLocalEngine.close();
    if (tempDir) {
      try {
        rmSync(tempDir, { recursive: true, force: true });
      } catch {}
    }
  }
}

main().catch((err) => {
  console.error('[lesson] FAIL:', err?.stack || err);
  process.exit(1);
});
