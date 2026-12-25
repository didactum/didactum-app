#!/usr/bin/env node
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import readline from 'node:readline';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, '..');

function findChrome() {
  const candidates = [
    process.env.CHROME_PATH,
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    '/Applications/Chromium.app/Contents/MacOS/Chromium',
  ].filter(Boolean);
  for (const c of candidates) {
    if (fs.existsSync(c)) return c;
  }
  throw new Error('Google Chrome / Chromium binary not found');
}

function findHeadlessBinary() {
  const candidates = [
    process.env.DIDACTUM_HEADLESS_BIN,
    path.join(ROOT, 'target/debug/didactum_headless'),
    path.join(ROOT, 'target/release/didactum_headless'),
  ].filter(Boolean);
  for (const c of candidates) {
    if (fs.existsSync(c)) return c;
  }
  throw new Error('didactum_headless binary not found; build it first with `cargo build -p didactum-desktop --bin didactum_headless`');
}

function startMockOmlx(expectedKey) {
  let turn = 0;
  let lessonId = null;
  let filedAt = 0;
  const seenRequests = [];

  const lessonHtml = `<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>de Broglie Matter Waves</title></head>
<body>
  <main class="dk-page">
    <h1>de Broglie Matter Waves</h1>
    <p>Every particle with momentum <span class="math">p</span> has wavelength <span class="math">\\lambda = \\frac{h}{p}</span>.</p>
    <didactum-stepper>
      <section data-title="Wave-Particle Duality">Electrons diffract through slits just like light.</section>
      <section data-title="Momentum Relation">Higher momentum means a shorter de Broglie wavelength.</section>
    </didactum-stepper>
    <didactum-quiz id="e2e-quiz">
      <script type="application/json">
      [
        {
          "q": "What happens to the de Broglie wavelength when momentum doubles?",
          "options": ["It halves", "It doubles", "It stays constant", "It quadruples"],
          "answer": 0,
          "explanation": "Since lambda = h / p, doubling p halves lambda.",
          "concept": "de-broglie-wavelength"
        }
      ]
      </script>
    </didactum-quiz>
  </main>
</body>
</html>`;

  const server = http.createServer((req, res) => {
    if (req.url === '/health') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ status: 'ok' }));
      return;
    }
    if (req.url === '/v1/models') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ data: [{ id: 'inkling-26b-oq4e', object: 'model' }] }));
      return;
    }
    if (req.url === '/v1/chat/completions' && req.method === 'POST') {
      assert.equal(req.headers.authorization, `Bearer ${expectedKey}`, 'Bearer API key must match');
      let body = '';
      req.on('data', (chunk) => { body += chunk; });
      req.on('end', () => {
        const parsed = JSON.parse(body);
        seenRequests.push(parsed);
        turn += 1;
        res.writeHead(200, {
          'content-type': 'text/event-stream',
          'cache-control': 'no-cache',
          connection: 'keep-alive',
        });

        const sendChunk = (delta, finish = null) => {
          res.write(`data: ${JSON.stringify({
            id: `chatcmpl-e2e-${turn}`,
            object: 'chat.completion.chunk',
            choices: [{ index: 0, delta, finish_reason: finish }],
          })}\n\n`);
        };

        if (turn === 1) {
          // Verify uploaded notes reached Inkling!
          const serialized = JSON.stringify(parsed.messages);
          assert.ok(serialized.includes('de Broglie'), 'Uploaded note content must reach Inkling');
          res.write(': keepalive\n\n');
          sendChunk({});
          sendChunk({ reasoning_content: 'The student uploaded quantum notes. I will build an interactive lesson with a quiz and SM-2 flashcards, filed under Physics -> Quantum Mechanics.' });
          sendChunk({
            tool_calls: [
              {
                index: 0,
                id: 'call_lesson_1',
                type: 'function',
                function: {
                  name: 'make',
                  arguments: JSON.stringify({
                    kind: 'lesson',
                    title: 'de Broglie Matter Waves',
                    subject: 'Physics',
                    topic: 'Quantum Mechanics',
                    difficulty: 'intermediate',
                    summary: 'Interactive lesson on wave-particle duality and de Broglie wavelength lambda = h / p.',
                    tags: ['quantum', 'waves', 'de-broglie'],
                    html: lessonHtml,
                  }),
                },
              },
              {
                index: 1,
                id: 'call_cards_1',
                type: 'function',
                function: {
                  name: 'make',
                  arguments: JSON.stringify({
                    kind: 'flashcards',
                    subject: 'Physics',
                    topic: 'Quantum Mechanics',
                    title: 'Matter Waves Flashcards',
                    cards: [
                      {
                        front: 'State the de Broglie wavelength equation.',
                        back: 'lambda = h / p (Planck constant divided by momentum)',
                        hint: 'Relates wavelength to momentum',
                      },
                      {
                        front: 'What happens to electron diffraction wavelength as velocity increases?',
                        back: 'Wavelength decreases because momentum p = mv increases.',
                      },
                    ],
                  }),
                },
              },
            ],
          }, 'tool_calls');
          res.write('data: [DONE]\n\n');
          res.end();
        } else {
          if (!lessonId) {
            const lessonTool = parsed.messages.find((m) => m.role === 'tool' && m.tool_call_id === 'call_lesson_1');
            if (lessonTool) {
              try {
                const parsedTool = JSON.parse(String(lessonTool.content));
                if (parsedTool.explainerId) lessonId = parsedTool.explainerId;
              } catch {}
            }
          }
          const lastMsg = parsed.messages[parsed.messages.length - 1];
          const lastUser = [...parsed.messages].reverse().find((m) => m.role === 'user');
          const lastUserText = typeof lastUser?.content === 'string'
            ? lastUser.content
            : JSON.stringify(lastUser?.content ?? '');

          if (lastMsg?.role === 'user' && lastUserText.includes('File this under Astronomy')) {
            sendChunk({
              tool_calls: [
                {
                  index: 0,
                  id: 'call_org_sub_1',
                  type: 'function',
                  function: {
                    name: 'organize_library',
                    arguments: JSON.stringify({
                      action: 'create_subject',
                      subject: 'Astronomy',
                      topic: 'Orbits',
                    }),
                  },
                },
                {
                  index: 1,
                  id: 'call_org_item_1',
                  type: 'function',
                  function: {
                    name: 'organize_library',
                    arguments: JSON.stringify({
                      action: 'update_item',
                      explainer_id: lessonId || 'de-broglie-matter-waves',
                      subject: 'Astronomy',
                      topic: 'Orbits',
                    }),
                  },
                },
              ],
            }, 'tool_calls');
            res.write('data: [DONE]\n\n');
            res.end();
            filedAt = Date.now();
          } else if (lastUserText.includes('File this under Astronomy')) {
            sendChunk({ content: 'Filed **de Broglie Matter Waves** under **Astronomy › Orbits**.' });
            sendChunk({}, 'stop');
            res.write('data: [DONE]\n\n');
            res.end();
          } else {
            // Assert compact tool results — full lesson HTML must NOT be echoed back in tool role messages
            const toolMsgs = parsed.messages.filter((m) => m.role === 'tool');
            assert.ok(toolMsgs.length >= 2, 'Expected compact tool results on turn 2');
            for (const tm of toolMsgs) {
              assert.ok(!String(tm.content).includes('<didactum-stepper>'), 'Tool results must be compact, not raw HTML');
            }
            sendChunk({ content: 'I turned your notes into an interactive **de Broglie Matter Waves** lesson and a **2-card SM-2 deck**, organized under **Physics › Quantum Mechanics**.' });
            sendChunk({}, 'stop');
            res.write('data: [DONE]\n\n');
            res.end();
          }
        }
      });
      return;
    }
    res.writeHead(404);
    res.end('not found');
  });

  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address();
      resolve({
        url: `http://127.0.0.1:${addr.port}`,
        seenRequests,
        get filedAt() { return filedAt; },
        close: () => new Promise((r) => server.close(r)),
      });
    });
  });
}

class CdpClient {
  constructor(wsUrl) {
    this.ws = new WebSocket(wsUrl);
    this.nextId = 1;
    this.pending = new Map();
    this.listeners = new Map();
    this.ready = new Promise((resolve, reject) => {
      this.ws.addEventListener('open', resolve, { once: true });
      this.ws.addEventListener('error', reject, { once: true });
    });
    this.ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data));
      if (msg.id) {
        const slot = this.pending.get(msg.id);
        if (slot) {
          this.pending.delete(msg.id);
          if (msg.error) slot.reject(new Error(`${msg.error.message} (${msg.error.code})`));
          else slot.resolve(msg.result);
        }
      } else if (msg.method) {
        const key = msg.sessionId ? `${msg.sessionId}:${msg.method}` : msg.method;
        for (const fn of this.listeners.get(key) || []) fn(msg.params, msg.sessionId);
        for (const fn of this.listeners.get(`*:${msg.method}`) || []) fn(msg.params, msg.sessionId);
      }
    });
  }

  on(method, fn, sessionId = '*') {
    const key = `${sessionId}:${method}`;
    if (!this.listeners.has(key)) this.listeners.set(key, []);
    this.listeners.get(key).push(fn);
  }

  send(method, params = {}, sessionId = undefined) {
    const id = this.nextId++;
    const payload = sessionId ? { id, method, params, sessionId } : { id, method, params };
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify(payload));
    });
  }

  async eval(expression, sessionId = undefined) {
    const res = await this.send(
      'Runtime.evaluate',
      { expression, awaitPromise: true, returnByValue: true },
      sessionId,
    );
    if (res.exceptionDetails) {
      throw new Error(`JS exception: ${res.exceptionDetails.text} ${res.exceptionDetails.exception?.description || ''}`);
    }
    return res.result?.value;
  }

  close() {
    this.ws.close();
  }
}

async function waitFor(label, fn, timeoutMs = 15000, intervalMs = 120) {
  const deadline = Date.now() + timeoutMs;
  let lastErr = null;
  while (Date.now() < deadline) {
    try {
      const val = await fn();
      if (val) return val;
    } catch (e) {
      lastErr = e;
    }
    await new Promise((r) => setTimeout(r, intervalMs));
  }
  throw new Error(`Timed out waiting for ${label}${lastErr ? `: ${lastErr.message}` : ''}`);
}

async function main() {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'didactum-e2e-'));
  const dataDir = path.join(tmpDir, 'data');
  const chromeProfile = path.join(tmpDir, 'chrome');
  fs.mkdirSync(dataDir, { recursive: true });
  fs.mkdirSync(chromeProfile, { recursive: true });

  const notesFile = path.join(tmpDir, 'quantum_notes.md');
  fs.writeFileSync(
    notesFile,
    '# Quantum Mechanics Notes\n\nWave-particle duality and de Broglie wavelength: lambda = h / p.\n',
    'utf8',
  );

  const apiKey = 'didactum-e2e-secret-key';
  const mockOmlx = await startMockOmlx(apiKey);
  const headlessBin = findHeadlessBinary();
  const chromeBin = findChrome();

  let serverProc = null;
  let chromeProc = null;
  let cdp = null;

  try {
    // 1. Spawn real didactum_headless
    serverProc = spawn(headlessBin, [], {
      env: {
        ...process.env,
        DIDACTUM_DATA_DIR: dataDir,
        DIDACTUM_WEB_DIST: path.join(ROOT, 'web/dist'),
        DIDACTUM_BIND: '127.0.0.1:0',
        DIDACTUM_OMLX_URL: mockOmlx.url,
        DIDACTUM_OMLX_API_KEY: apiKey,
      },
      stdio: ['ignore', 'pipe', 'pipe'],
    });

    const readyInfo = await new Promise((resolve, reject) => {
      let stderr = '';
      serverProc.stderr.on('data', (d) => { stderr += d.toString(); });
      serverProc.once('exit', (code) => reject(new Error(`didactum_headless exited early (${code}): ${stderr}`)));
      const rl = readline.createInterface({ input: serverProc.stdout });
      rl.on('line', (line) => {
        if (line.startsWith('DIDACTUM_READY ')) {
          resolve(JSON.parse(line.slice('DIDACTUM_READY '.length)));
        }
      });
    });

    console.log('[e2e] didactum_headless ready:', readyInfo);

    // 2. Spawn real headless Google Chrome
    chromeProc = spawn(
      chromeBin,
      [
        '--headless=new',
        '--disable-gpu',
        '--disable-background-networking',
        '--disable-features=DialLocalDiscovery,MediaRouter',
        '--no-first-run',
        '--no-default-browser-check',
        '--remote-debugging-port=0',
        `--user-data-dir=${chromeProfile}`,
        '--window-size=1440,920',
        'about:blank',
      ],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );

    const browserWsUrl = await new Promise((resolve, reject) => {
      let stderr = '';
      chromeProc.stderr.on('data', (d) => {
        const s = d.toString();
        stderr += s;
        const m = s.match(/DevTools listening on (ws:\/\/[^\s]+)/);
        if (m) resolve(m[1]);
      });
      chromeProc.once('exit', (code) => reject(new Error(`Chrome exited early (${code}): ${stderr}`)));
    });

    cdp = new CdpClient(browserWsUrl);
    await cdp.ready;

    // Create page target & attach
    const { targetId } = await cdp.send('Target.createTarget', { url: 'about:blank' });
    const { sessionId } = await cdp.send('Target.attachToTarget', { targetId, flatten: true });
    await cdp.send('Page.enable', {}, sessionId);
    await cdp.send('Runtime.enable', {}, sessionId);
    await cdp.send('Network.enable', {}, sessionId);
    await cdp.send('DOM.enable', {}, sessionId);
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 1440,
      height: 920,
      deviceScaleFactor: 2,
      mobile: false,
    }, sessionId);

    const badRequests = [];
    const externalRequests = [];
    const consoleErrors = [];
    const pageExceptions = [];

    cdp.on('Network.requestWillBeSent', (p) => {
      const u = p.request?.url || '';
      if (!u.startsWith('http://127.0.0.1:') && !u.startsWith('data:') && !u.startsWith('blob:') && !u.startsWith('about:')) {
        externalRequests.push(u);
      }
    });
    cdp.on('Network.responseReceived', (p) => {
      if (p.response?.status >= 400) {
        badRequests.push(`${p.response.status} ${p.response.url}`);
      }
    });
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p.type === 'error') {
        consoleErrors.push((p.args || []).map((a) => a.value ?? a.description).join(' '));
      }
    });
    cdp.on('Runtime.exceptionThrown', (p) => {
      pageExceptions.push(p.exceptionDetails?.text || 'uncaught exception');
    });

    // 3. Navigate to Didactum Study Studio
    await cdp.send('Page.navigate', { url: readyInfo.url }, sessionId);
    await waitFor('Didactum shell mounted', () => cdp.eval(`
      Boolean(document.querySelector('.wordmark')?.textContent?.includes('Didactum'))
    `, sessionId));
    console.log('[e2e] Study Studio loaded cleanly');

    // Wait for initial oMLX status: because oMLX + Inkling are already running,
    // Didactum must NOT pop up the first-run install wizard!
    // The single Studio anchor reports the engine quietly: a ready light and the model's family.
    const studioAnchor = `document.querySelector('[data-testid="studio-menu-trigger"]')`;
    await waitFor('initial oMLX status loaded', () => cdp.eval(`(() => {
      const anchor = ${studioAnchor};
      return Boolean(anchor && anchor.querySelector('[data-ai="ready"]') && /Inkling/.test(anchor.textContent || ''));
    })()`, sessionId));
    await new Promise((r) => setTimeout(r, 250));
    const unwantedSetup = await cdp.eval(`Boolean(document.querySelector('dialog[open]'))`, sessionId);
    assert.equal(unwantedSetup, false, 'Must NOT show first-run install wizard when oMLX + Inkling are already running');

    // "More with less": the canvas chrome is the sidebar toggle and the title; everything else
    // that is not learning sits behind ONE anchor at the foot of the rail.
    const chrome = await cdp.eval(`({
      anchors: document.querySelectorAll('[data-testid="studio-menu-trigger"]').length,
      titlebarButtons: document.querySelectorAll('.titlebar button').length,
      footButtons: document.querySelectorAll('.rail-foot button').length,
      legacy: document.querySelectorAll('.titlebar-search, .profile-pill, .engine-pill, .update-pill, .ai-pill, .language-picker').length,
    })`, sessionId);
    assert.deepEqual(chrome, { anchors: 1, titlebarButtons: 1, footButtons: 1, legacy: 0 }, `Studio chrome must be one anchor: ${JSON.stringify(chrome)}`);

    // Level 1: the one progressive menu holds learner, tutor, preferences and classroom actions.
    await cdp.eval(`${studioAnchor}.click()`, sessionId);
    const menuText = await waitFor('Studio menu open', () => cdp.eval(`(() => {
      const menu = document.querySelector('[data-testid="studio-menu"]');
      return menu ? menu.textContent : null;
    })()`, sessionId));
    for (const part of ['Learner 1', 'Switch / Add', 'Learning Profile', 'AI Tutor', 'Ready · Inkling', 'Kiosk Mode', 'Share Didactum (AirDrop)', 'Settings & Updates']) {
      assert.ok(menuText.includes(part), `Studio menu must offer "${part}": ${menuText}`);
    }
    const menuControls = await cdp.eval(`({
      languages: document.querySelectorAll('[data-testid="studio-menu"] select[aria-label="Language"] option').length,
      theme: document.querySelectorAll('[data-testid="studio-menu"] .studio-theme button').length,
    })`, sessionId);
    assert.deepEqual(menuControls, { languages: 12, theme: 2 }, 'Studio menu must carry all 12 languages and the theme toggle');
    console.log('[e2e] Single Studio anchor + progressive menu verified (learner, AI tutor, 12 languages, theme, kiosk, AirDrop, settings)');

    // Level 2: Settings & Updates opens the Local AI drawer, showing Connected Engine with NO install/download buttons
    await cdp.eval(`document.querySelector('[data-testid="studio-menu"] [data-action="settings"]').click()`, sessionId);
    const settingsText = await waitFor('Local AI settings drawer', () => cdp.eval(`(() => {
      const d = document.querySelector('dialog[open]');
      const txt = d?.textContent || '';
      return d && /Connected engine/i.test(txt) && txt.includes('inkling-26b-oq4e') ? txt : null;
    })()`, sessionId));
    assert.ok(!settingsText.includes('Install oMLX.app'), 'Must NOT offer Install oMLX.app when environment oMLX is detected');
    assert.ok(!settingsText.includes('Install via uv'), 'Must NOT offer Install via uv when environment oMLX is detected');
    // Strict Offline Mode's note mentions downloads; what must be absent is a Download button.
    const downloadButtons = await cdp.eval(`[...document.querySelectorAll('dialog[open] button')].filter((b) => /Download/i.test(b.textContent || '')).length`, sessionId);
    assert.equal(downloadButtons, 0, 'Must NOT offer Download buttons when environment oMLX is detected');
    console.log('[e2e] Verified environment-aware Connected engine UI (zero install/download prompts)');
    await cdp.eval(`(() => {
      const closeBtn = document.querySelector('dialog[open] button[aria-label="Close"]');
      closeBtn.click();
    })()`, sessionId);
    await waitFor('settings drawer closed', () => cdp.eval(`!document.querySelector('dialog[open]')`, sessionId));

    // 4. Upload quantum_notes.md via real <input type="file"> & send chat prompt
    const doc = await cdp.send('DOM.getDocument', { depth: -1 }, sessionId);
    const fileInput = await cdp.send('DOM.querySelector', {
      nodeId: doc.root.nodeId,
      selector: 'input[type="file"]',
    }, sessionId);
    assert.ok(fileInput.nodeId > 0, 'Chat file upload input must exist');
    await cdp.send('DOM.setFileInputFiles', {
      nodeId: fileInput.nodeId,
      files: [notesFile],
    }, sessionId);

    await waitFor('uploaded attachment chip', () => cdp.eval(`
      document.body.textContent.includes('quantum_notes.md')
    `, sessionId));
    console.log('[e2e] File uploaded & indexed: quantum_notes.md');

    // Wait for upload chip to finish reading (no "reading…" meta)
    await waitFor('attachment upload finished', () => cdp.eval(`
      document.body.textContent.includes('quantum_notes.md') && !document.querySelector('.chip.uploading')
    `, sessionId));

    // Type message into controlled textarea, wait for Preact to enable Send, then click Send
    await cdp.eval(`
      const ta = document.querySelector('textarea');
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set;
      setter.call(ta, 'Turn my quantum notes into an interactive lesson and flashcards.');
      ta.dispatchEvent(new Event('input', { bubbles: true }));
    `, sessionId);
    await waitFor('Send button enabled', () => cdp.eval(`
      Boolean(document.querySelector('button[type="submit"]:not([disabled])'))
    `, sessionId));
    await cdp.eval(`
      document.querySelector('button[type="submit"]').click();
    `, sessionId);

    // Wait for autonomous Inkling response + tool pills + Physics subject in nav rail
    try {
      await waitFor('autonomous tutor completion', () => cdp.eval(`
        document.body.textContent.includes('de Broglie Matter Waves') &&
        document.body.textContent.includes('Physics') &&
        !document.querySelector('.msg-tutor[aria-busy="true"]')
      `, sessionId), 15000);
    } catch (err) {
      const diag = await cdp.eval(`({
        text: document.body.innerText.slice(0, 1500),
        mockTurns: ${mockOmlx.seenRequests.length},
        hasBusy: Boolean(document.querySelector('.msg-tutor[aria-busy="true"]')),
        consoleErrors: ${JSON.stringify(consoleErrors)},
        badRequests: ${JSON.stringify(badRequests)},
      })`, sessionId);
      throw new Error(`${err.message}\nDIAG: ${JSON.stringify(diag, null, 2)}`);
    }
    console.log('[e2e] Autonomous tutor streamed reasoning, executed tools, and categorized under Physics');

    // 5. Assert the created explainer mounts in the sandboxed OOPIF AUTOMATICALLY without clicking the chat card!
    const iframeMeta = await waitFor('auto-mounted sandboxed explainer iframe (zero click)', () => cdp.eval(`(() => {
      const f = document.querySelector('iframe');
      if (!f || !f.src) return null;
      return { src: f.src, sandbox: f.getAttribute('sandbox') || '', title: f.title || '' };
    })()`, sessionId));

    assert.ok(iframeMeta.src.startsWith(readyInfo.contentOrigin), `iframe must load on contentOrigin (${readyInfo.contentOrigin}), got ${iframeMeta.src}`);
    assert.ok(!iframeMeta.sandbox.includes('allow-same-origin'), `sandbox must NEVER include allow-same-origin: ${iframeMeta.sandbox}`);
    assert.ok(iframeMeta.title.includes('de Broglie'), `auto-mounted iframe must show the created lesson, got "${iframeMeta.title}"`);
    console.log('[e2e] Sandboxed OOPIF auto-mounted without clicking chat card:', iframeMeta);

    // Inspect the sandboxed OOPIF target directly via CDP & interact with <didactum-quiz>
    const iframeTarget = await waitFor('OOPIF iframe target', async () => {
      const { targetInfos } = await cdp.send('Target.getTargets');
      return targetInfos.find((t) => t.type === 'iframe' && t.url.startsWith(readyInfo.contentOrigin));
    });
    const { sessionId: frameSession } = await cdp.send('Target.attachToTarget', {
      targetId: iframeTarget.targetId,
      flatten: true,
    });
    await cdp.send('Runtime.enable', {}, frameSession);
    await cdp.send('Network.enable', {}, frameSession);

    const runtimeCheck = await waitFor('window.Didactum & <didactum-quiz> inside OOPIF', () => cdp.eval(`(() => {
      if (!window.Didactum || !window.__DIDACTUM__) return null;
      const quiz = document.querySelector('didactum-quiz');
      const opt = quiz?.querySelector('button.dkx-option');
      return opt ? { id: window.Didactum.id, slug: window.Didactum.slug, origin: window.origin } : null;
    })()`, frameSession));
    assert.equal(runtimeCheck.origin, 'null', 'Sandboxed OOPIF document origin MUST be opaque "null"');
    console.log('[e2e] Inside OOPIF verified opaque origin & window.Didactum:', runtimeCheck);

    // Live egress lockdown probe inside OOPIF: fetch to app API & oMLX MUST be blocked by connect-src 'none'
    const egressProbe = await cdp.eval(`(async () => {
      const results = {};
      for (const [k, u] of [['app', ${JSON.stringify(readyInfo.url + '/api/cmd/get_app_info')}], ['omlx', ${JSON.stringify(mockOmlx.url + '/v1/models')}]]) {
        try {
          await fetch(u);
          results[k] = 'UNEXPECTED_SUCCESS';
        } catch (err) {
          results[k] = 'BLOCKED:' + err.name;
        }
      }
      try {
        void window.parent.document;
        results.parentDom = 'UNEXPECTED_SUCCESS';
      } catch (err) {
        results.parentDom = 'BLOCKED:' + err.name;
      }
      return results;
    })()`, frameSession);
    assert.ok(egressProbe.app.startsWith('BLOCKED:'), `OOPIF fetch to app must be blocked, got ${egressProbe.app}`);
    assert.ok(egressProbe.omlx.startsWith('BLOCKED:'), `OOPIF fetch to oMLX must be blocked, got ${egressProbe.omlx}`);
    assert.ok(egressProbe.parentDom.startsWith('BLOCKED:'), `OOPIF parent DOM access must be blocked, got ${egressProbe.parentDom}`);
    console.log('[e2e] Live OOPIF egress lockdown verified:', egressProbe);

    // Click the first (correct) answer in <didactum-quiz> and verify quiz attempt persists to SQLite!
    await cdp.eval(`(() => {
      const quiz = document.querySelector('didactum-quiz');
      const opt = quiz.querySelector('button.dkx-option');
      if (opt) opt.click();
    })()`, frameSession);

    // Wait briefly and check SQLite via API for recorded quiz attempt
    const detailAfterQuiz = await waitFor('quiz attempt persisted in SQLite', async () => {
      const r = await fetch(`${readyInfo.url}/api/cmd/get_explainer`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ idOrSlug: runtimeCheck.id }),
      });
      const data = await r.json();
      return data.recentQuizzes && data.recentQuizzes.length >= 1 ? data : null;
    }, 8000);
    assert.ok(detailAfterQuiz.recentQuizzes[0].score >= 0.99, 'Perfect quiz score should be persisted');
    console.log('[e2e] Sandboxed <didactum-quiz> -> MessageChannel v2 -> SQLite persistence verified! Mastery:', detailAfterQuiz.masteryScore);

    // 5b. Conversation trail bar: click between artifacts, step with Meta+], and verify persistence across reload
    const trailTitles = await waitFor('two trail items in conversation bar', () => cdp.eval(`(() => {
      const items = [...document.querySelectorAll('.trail-item')];
      return items.length >= 2 ? items.map((b) => b.getAttribute('title') || b.textContent?.trim() || '') : null;
    })()`, sessionId));
    assert.equal(trailTitles.length, 2, `Expected 2 trail items, got ${JSON.stringify(trailTitles)}`);
    await cdp.eval(`document.querySelectorAll('.trail-item')[0].click()`, sessionId);
    await waitFor('first trail artifact shown in frame', () => cdp.eval(`(() => {
      const f = document.querySelector('iframe');
      return f && f.title === ${JSON.stringify(trailTitles[0])} ? f.title : null;
    })()`, sessionId));
    await cdp.eval(`(() => {
      const ev = new KeyboardEvent('keydown', { key: ']', metaKey: true, cancelable: true, bubbles: true });
      document.dispatchEvent(ev);
      return ev.defaultPrevented;
    })()`, sessionId);
    await waitFor('second trail artifact shown after Meta+]', () => cdp.eval(`(() => {
      const f = document.querySelector('iframe');
      return f && f.title === ${JSON.stringify(trailTitles[1])} ? f.title : null;
    })()`, sessionId));
    await cdp.send('Page.reload', {}, sessionId);
    const reloadedTrailTitles = await waitFor('same two trail items after reload', () => cdp.eval(`(() => {
      const items = [...document.querySelectorAll('.trail-item')];
      return items.length >= 2 ? items.map((b) => b.getAttribute('title') || b.textContent?.trim() || '') : null;
    })()`, sessionId));
    assert.deepEqual(reloadedTrailTitles, trailTitles, 'Trail items must persist across reload');
    console.log('[e2e] Conversation trail bar click, Meta+] stepping, and reload persistence verified:', reloadedTrailTitles);

    // Optional visual screenshot for inspection
    if (process.env.E2E_SCREENSHOT) {
      const shot = await cdp.send('Page.captureScreenshot', { format: 'png' }, sessionId);
      fs.writeFileSync(process.env.E2E_SCREENSHOT, Buffer.from(shot.data, 'base64'));
      console.log('[e2e] Saved screenshot to', process.env.E2E_SCREENSHOT);
    }

    // 6. Test ⌘K Quick Search Palette (FTS5 search with highlighted <mark> snippets)
    await cdp.eval(`(() => {
      document.querySelector('.rail-search').click();
    })()`, sessionId);
    await waitFor('Search palette open', () => cdp.eval(`Boolean(document.querySelector('.palette input'))`, sessionId));
    await cdp.eval(`(() => {
      const inp = document.querySelector('.palette input');
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
      setter.call(inp, 'Broglie');
      inp.dispatchEvent(new Event('input', { bubbles: true }));
    })()`, sessionId);

    const searchCount = await waitFor('FTS5 search results with <mark>', () => cdp.eval(`(() => {
      const marks = document.querySelectorAll('.palette mark');
      const items = document.querySelectorAll('.palette li');
      return marks.length > 0 && items.length >= 2 ? items.length : 0;
    })()`, sessionId));
    console.log('[e2e] ⌘K FTS5 search returned', searchCount, 'hits with highlighted <mark> snippets');

    // Close palette
    await cdp.eval(`(() => {
      document.querySelector('.palette input').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    })()`, sessionId);

    // 7. Open Due Today SM-2 Flashcard Review Deck -> Flip -> Rate Good
    await cdp.eval(`(() => {
      const dueBtn = [...document.querySelectorAll('.rail button')].find(b => b.textContent.includes('Due Today'));
      dueBtn.click();
    })()`, sessionId);
    await waitFor('SM-2 Review Deck loaded', () => cdp.eval(`
      document.body.textContent.includes('State the de Broglie wavelength equation')
    `, sessionId));
    await cdp.eval(`(() => {
      const flip = [...document.querySelectorAll('button')].find(b => /Show Answer|Flip|Reveal/i.test(b.textContent || '')) || document.querySelector('.flashcard, .review-card');
      if (flip) flip.click();
    })()`, sessionId);
    await waitFor('SM-2 rating buttons visible', () => cdp.eval(`
      [...document.querySelectorAll('button')].some(b => /Good/i.test(b.textContent || ''))
    `, sessionId));
    await cdp.eval(`(() => {
      const good = [...document.querySelectorAll('button')].find(b => /Good/i.test(b.textContent || ''));
      good.click();
    })()`, sessionId);
    await waitFor('SM-2 due count decremented', async () => {
      const r = await fetch(`${readyInfo.url}/api/cmd/get_study_stats`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: '{}',
      });
      const stats = await r.json();
      return stats.dueFlashcards === 1 ? stats : null;
    });
    console.log('[e2e] SM-2 flashcard review persisted (due cards 2 -> 1)');

    // 8. Concept Graph view renders SVG cleanly
    await cdp.eval(`(() => {
      const gBtn = [...document.querySelectorAll('.rail button')].find(b => b.textContent.includes('Concept Graph'));
      gBtn.click();
    })()`, sessionId);
    await waitFor('Concept Graph SVG rendered', () => cdp.eval(`
      Boolean(document.querySelector('svg text'))
    `, sessionId));
    console.log('[e2e] Concept Graph SVG rendered cleanly');

    // 9. Standalone offline .html export check
    const expRes = await fetch(`${readyInfo.url}/api/cmd/export_explainer_html`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ explainerId: runtimeCheck.id }),
    });
    assert.equal(expRes.status, 200);
    const expData = await expRes.json();
    assert.ok(expData.html.includes('de Broglie Matter Waves'), 'Export must contain title');
    assert.ok(!/<script[^>]+src=["']https?:/i.test(expData.html), 'Export must have ZERO external script URLs');
    assert.ok(!/<link[^>]+href=["']https?:/i.test(expData.html), 'Export must have ZERO external stylesheet URLs');
    console.log('[e2e] Standalone offline .html export verified (', expData.html.length, 'bytes, zero external URLs)');

    // 9b. Adding a new subject in the left rail appears immediately + Ctrl+R performs a live refresh without blanking.
    await cdp.eval(`(() => {
      window.__e2eNoFullReload = 'alive';
      document.querySelector('button[aria-label="Add subject"]').click();
    })()`, sessionId);
    await waitFor('Add subject input', () => cdp.eval(`Boolean(document.querySelector('input[aria-label="New subject name"]'))`, sessionId));
    await cdp.eval(`(() => {
      const inp = document.querySelector('input[aria-label="New subject name"]');
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(inp, 'Astrophysics');
      inp.dispatchEvent(new Event('input', { bubbles: true }));
    })()`, sessionId);
    await new Promise((r) => setTimeout(r, 50));
    await cdp.eval(`(() => {
      const inp = document.querySelector('input[aria-label="New subject name"]');
      inp.form.requestSubmit();
    })()`, sessionId);
    await waitFor('Astrophysics subject immediately visible in left rail', () => cdp.eval(`
      document.querySelector('.rail')?.textContent?.includes('Astrophysics')
    `, sessionId));

    const ctrlRefresh = await cdp.eval(`(() => {
      const ev = new KeyboardEvent('keydown', { key: 'r', ctrlKey: true, cancelable: true, bubbles: true });
      document.dispatchEvent(ev);
      return { prevented: ev.defaultPrevented, sentinel: window.__e2eNoFullReload };
    })()`, sessionId);
    assert.equal(ctrlRefresh.prevented, true, 'Ctrl+R must call event.preventDefault()');
    assert.equal(ctrlRefresh.sentinel, 'alive', 'Ctrl+R must live-refresh without reloading/blanking the page');
    await waitFor('Astrophysics still rendered after Ctrl+R live refresh', () => cdp.eval(`
      document.querySelector('.rail')?.textContent?.includes('Astrophysics')
    `, sessionId));
    console.log('[e2e] Immediate subject auto-refresh + Kiosk-safe Ctrl+R live refresh verified');

    // 10. A second learner on the same Mac: their own empty studio, then back to the first one's.
    const railChats = `document.querySelectorAll('.rail-section.chats .rail-row').length`;
    const chatsBefore = await cdp.eval(railChats, sessionId);
    assert.ok(chatsBefore > 0, 'the first learner has study chats');
    // Learners are switched from the single Studio anchor: anchor -> Switch / Add -> "Who's studying?".
    const learnerName = `document.querySelector('[data-testid="studio-menu-trigger"] .studio-anchor-name')?.textContent`;
    const openLearners = async (label) => {
      await cdp.eval(`document.querySelector('[data-testid="studio-menu-trigger"]').click()`, sessionId);
      await waitFor(`${label}: Studio menu open`, () => cdp.eval(`Boolean(document.querySelector('[data-testid="studio-menu"] [data-action="switch-learner"]'))`, sessionId));
      await cdp.eval(`document.querySelector('[data-testid="studio-menu"] [data-action="switch-learner"]').click()`, sessionId);
      await waitFor(`${label}: profile switcher open`, () => cdp.eval(`
        Boolean(document.querySelector('dialog[open] .profile-choice')) && !document.querySelector('[data-testid="studio-menu"]')
      `, sessionId));
    };
    assert.equal(await cdp.eval(learnerName, sessionId), 'Learner 1', 'the anchor names the active learner');
    await openLearners('Add Leo');
    await cdp.eval(`[...document.querySelectorAll('dialog[open] button')].find((b) => /Add Learner/.test(b.textContent)).click()`, sessionId);
    await waitFor('Add learner form', () => cdp.eval(`Boolean(document.querySelector('.profile-form-inline input'))`, sessionId));
    await cdp.eval(`(() => {
      const inp = document.querySelector('.profile-form-inline input');
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(inp, 'Leo');
      inp.dispatchEvent(new Event('input', { bubbles: true }));
    })()`, sessionId);
    if (process.env.E2E_SCREENSHOT) {
      const shot = await cdp.send('Page.captureScreenshot', { format: 'png' }, sessionId);
      fs.writeFileSync(process.env.E2E_SCREENSHOT.replace(/\.png$/, '-profiles.png'), Buffer.from(shot.data, 'base64'));
    }
    await cdp.eval(`[...document.querySelectorAll('dialog[open] button')].find((b) => /Add and switch/.test(b.textContent)).click()`, sessionId);
    await waitFor('Switched to Leo', () => cdp.eval(`
      ${learnerName} === 'Leo' && ${railChats} === 0
        && !document.querySelector('dialog[open]')
    `, sessionId));
    await openLearners('Back to Learner 1');
    await cdp.eval(`[...document.querySelectorAll('dialog[open] .profile-choice')].find((b) => b.textContent === 'Learner 1').click()`, sessionId);
    await waitFor('Back to the first learner', () => cdp.eval(`
      ${learnerName} === 'Learner 1' && ${railChats} === ${chatsBefore}
        && document.querySelectorAll('[data-testid="studio-menu-trigger"]').length === 1
    `, sessionId));
    console.log('[e2e] Learner profiles: Leo starts empty, Learner 1 gets', chatsBefore, 'chats back');

    // 10b. Filing a lesson under a new category updates the left rail within 1s without a page reload.
    await cdp.eval(`(() => {
      const ta = document.querySelector('textarea');
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set;
      setter.call(ta, 'File this under Astronomy');
      ta.dispatchEvent(new Event('input', { bubbles: true }));
    })()`, sessionId);
    await waitFor('Send button enabled for filing turn', () => cdp.eval(`
      Boolean(document.querySelector('button[type="submit"]:not([disabled])'))
    `, sessionId));
    await cdp.eval(`
      document.querySelector('button[type="submit"]').click();
    `, sessionId);
    const navCount = await waitFor('Astronomy and Orbits visible in rail', () => cdp.eval(`(() => {
      const railText = document.querySelector('.rail')?.textContent || '';
      if (!railText.includes('Astronomy') || !railText.includes('Orbits')) return null;
      return performance.getEntriesByType('navigation').length;
    })()`, sessionId));
    const filingElapsedMs = Date.now() - mockOmlx.filedAt;
    assert.ok(mockOmlx.filedAt > 0 && filingElapsedMs < 1000, `Expected Astronomy & Orbits in rail <1000ms after filing, got ${filingElapsedMs}ms`);
    assert.equal(navCount, 1, 'Expected zero page reloads when filing under a new category');
    await waitFor('filing turn completion', () => cdp.eval(`
      !document.querySelector('.msg-tutor[aria-busy="true"]') &&
      document.body.textContent.includes('Astronomy')
    `, sessionId), 15000);
    console.log('[e2e] Filing under new category Astronomy > Orbits updated rail in', filingElapsedMs, 'ms without reload');

    // 11. Hard zero-defect assertions
    assert.deepEqual(externalRequests, [], `Forbidden external network requests: ${externalRequests.join(', ')}`);
    assert.deepEqual(badRequests, [], `HTTP >= 400 responses: ${badRequests.join(', ')}`);
    assert.deepEqual(consoleErrors, [], `Console errors: ${consoleErrors.join('; ')}`);
    assert.deepEqual(pageExceptions, [], `Uncaught JS exceptions: ${pageExceptions.join('; ')}`);

    console.log('\nPASS: All live headless Chromium E2E checks succeeded with 0 external requests, 0 HTTP>=400, 0 console/JS errors!');
  } finally {
    if (cdp) try { cdp.close(); } catch {}
    const killAndWait = (p) => new Promise((r) => {
      if (!p || p.exitCode !== null) return r();
      p.once('exit', r);
      try { p.kill('SIGTERM'); } catch { r(); }
      setTimeout(r, 1500);
    });
    await Promise.all([killAndWait(chromeProc), killAndWait(serverProc)]);
    await mockOmlx.close();
    try { fs.rmSync(tmpDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }); } catch {}
  }
}

main().catch((err) => {
  console.error('\nFAIL:', err);
  process.exit(1);
});
