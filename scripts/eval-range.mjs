#!/usr/bin/env node
import { execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import readline from 'node:readline';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, '..');
const PROMPTS_PATH = path.join(__dirname, 'eval-range', 'prompts.json');
const AGY_BIN = '/opt/homebrew/bin/agy';
const USAGE = [
  'Usage: node scripts/eval-range.mjs --bin <didactum_headless> --arm <name> --engine agy|claude|custom [--model <id>] [--custom-url <url>] [--reps <n>] [--only <id,id>] [--concurrency <1..4>] --out <dir>',
  '  --out should be a durable folder outside /tmp so transcripts and baseline artifacts outlive temp cleanup.',
].join('\n');

function parseArgs(argv) {
  const opts = {
    bin: '',
    arm: '',
    engine: '',
    model: '',
    customUrl: '',
    reps: 1,
    concurrency: 1,
    only: null,
    out: '',
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--bin' && argv[i + 1]) opts.bin = path.resolve(argv[++i]);
    else if (a === '--arm' && argv[i + 1]) opts.arm = argv[++i];
    else if (a === '--engine' && argv[i + 1]) opts.engine = argv[++i];
    else if (a === '--model' && argv[i + 1]) opts.model = argv[++i];
    else if (a === '--custom-url' && argv[i + 1]) opts.customUrl = argv[++i];
    else if (a === '--reps' && argv[i + 1]) opts.reps = Math.max(1, Number.parseInt(argv[++i], 10) || 1);
    else if (a === '--concurrency' && argv[i + 1]) opts.concurrency = Math.min(4, Math.max(1, Number.parseInt(argv[++i], 10) || 1));
    else if (a === '--only' && argv[i + 1]) {
      opts.only = new Set(argv[++i].split(',').map((s) => s.trim()).filter(Boolean));
    } else if (a === '--out' && argv[i + 1]) opts.out = path.resolve(argv[++i]);
    else if (a === '--help' || a === '-h') {
      console.log(USAGE);
      process.exit(0);
    }
  }
  if (!opts.bin || !opts.arm || !opts.engine || !opts.out) {
    console.error('Missing required arguments: --bin, --arm, --engine, --out');
    console.error(USAGE);
    process.exit(2);
  }
  if (!['agy', 'claude', 'custom'].includes(opts.engine)) {
    console.error(`Invalid --engine '${opts.engine}': expected agy|claude|custom`);
    process.exit(2);
  }
  if (opts.engine === 'custom' && (!opts.customUrl || !opts.model)) {
    console.error('--engine custom requires --custom-url and --model');
    process.exit(2);
  }
  return opts;
}

function listAgyModels() {
  const out = execFileSync(AGY_BIN, ['models'], { encoding: 'utf8', timeout: 15000 });
  const ids = [];
  for (const rawLine of out.split('\n')) {
    const line = rawLine.split('\r').pop().trim();
    if (!line) continue;
    const tab = line.indexOf('\t');
    if (tab <= 0) continue;
    const id = line.slice(0, tab).trim();
    if (id) ids.push(id);
  }
  return ids;
}

function splitEffortSuffix(modelId) {
  const idx = modelId.lastIndexOf('-');
  if (idx <= 0) return null;
  const suffix = modelId.slice(idx + 1);
  if (['low', 'medium', 'high', 'xhigh', 'max'].includes(suffix)) {
    return { base: modelId.slice(0, idx), effort: suffix };
  }
  return null;
}

function classifyFatalEngineError(msg) {
  const text = String(msg || '');
  if (/\b(?:not signed in|please sign in|unauthenticated|unauthorized|logged out|login required|invalid api key|auth(?:entication)? (?:failed|error|required|expired)|http(?: status)? 401)\b/i.test(text)) {
    return 'dead';
  }
  if (/\b(?:quota exceeded|out of quota|rate limit(?: exceeded)?|usage limit(?: reached)?|hit your limit|too many requests|http(?: status)? 429|insufficient_quota|out of credits|credit balance is too low)\b/i.test(text)) {
    return 'exhausted';
  }
  return null;
}

function isToolViolationError(msg) {
  const text = String(msg || '');
  return /Kiosk safety blocked an unexpected host tool call|SecurityViolation|tool violation/i.test(text);
}

async function spawnHeadless(binPath, dataDir) {
  fs.mkdirSync(dataDir, { recursive: true });
  const webDist = path.join(path.dirname(path.dirname(path.dirname(binPath))), 'web', 'dist');
  const resolvedWebDist = fs.existsSync(webDist) ? webDist : path.join(ROOT, 'web', 'dist');

  const childEnv = {
    ...process.env,
    DIDACTUM_DATA_DIR: dataDir,
    DIDACTUM_WEB_DIST: resolvedWebDist,
    DIDACTUM_BIND: '127.0.0.1:0',
    DIDACTUM_AGY_BIN: process.env.DIDACTUM_AGY_BIN || AGY_BIN,
  };
  delete childEnv.DIDACTUM_MCP_BIN;

  const proc = spawn(binPath, [], {
    env: childEnv,
    stdio: ['ignore', 'pipe', 'pipe'],
  });

  const stderrLines = [];
  proc.stderr.on('data', (chunk) => {
    for (const line of chunk.toString().split('\n')) {
      if (line.trim()) stderrLines.push(line);
    }
  });

  const ready = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      reject(new Error(`didactum_headless DIDACTUM_READY timeout. stderr:\n${stderrLines.slice(-20).join('\n')}`));
    }, 20000);
    const onExit = (code, sig) => {
      clearTimeout(timer);
      reject(new Error(`didactum_headless exited early (${code}/${sig}). stderr:\n${stderrLines.slice(-20).join('\n')}`));
    };
    proc.once('exit', onExit);
    const rl = readline.createInterface({ input: proc.stdout });
    rl.on('line', (line) => {
      if (line.startsWith('DIDACTUM_READY ')) {
        clearTimeout(timer);
        proc.removeListener('exit', onExit);
        rl.close();
        try {
          resolve(JSON.parse(line.slice('DIDACTUM_READY '.length)));
        } catch (err) {
          reject(err);
        }
      }
    });
  });

  const stop = async () => {
    if (proc.exitCode !== null || proc.signalCode !== null) return;
    await new Promise((resolve) => {
      const killTimer = setTimeout(() => {
        try {
          proc.kill('SIGKILL');
        } catch {
          // already exited
        }
        resolve();
      }, 4000);
      proc.once('exit', () => {
        clearTimeout(killTimer);
        resolve();
      });
      try {
        proc.kill('SIGTERM');
      } catch {
        clearTimeout(killTimer);
        resolve();
      }
    });
  };

  return { baseUrl: ready.url, proc, stop, stderrLines };
}

async function cmdCall(baseUrl, name, args = {}) {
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
    const err = new Error(`Command ${name} failed (${res.status}): ${json.message || text}`);
    err.status = res.status;
    err.code = json.code;
    throw err;
  }
  return json;
}

function connectSse(baseUrl) {
  let req = null;
  const listeners = new Set();
  const ready = new Promise((resolve, reject) => {
    const u = new URL(`${baseUrl}/api/events`);
    req = http.get(
      {
        hostname: u.hostname,
        port: u.port,
        path: u.pathname,
        headers: { Accept: 'text/event-stream' },
      },
      (res) => {
        let buf = '';
        let eventName = 'message';
        let dataLines = [];
        let resolved = false;
        const finishReady = () => {
          if (!resolved) {
            resolved = true;
            resolve();
          }
        };
        res.setEncoding('utf8');
        res.on('data', (chunk) => {
          finishReady();
          buf += chunk;
          let idx;
          while ((idx = buf.indexOf('\n')) >= 0) {
            const line = buf.slice(0, idx).replace(/\r$/, '');
            buf = buf.slice(idx + 1);
            if (line === '') {
              if (dataLines.length > 0) {
                const raw = dataLines.join('\n');
                let parsed = raw;
                try {
                  parsed = JSON.parse(raw);
                } catch {
                  // leave as string
                }
                for (const fn of listeners) fn(eventName, parsed);
              }
              eventName = 'message';
              dataLines = [];
            } else if (line.startsWith(':')) {
              // keepalive/comment
            } else if (line.startsWith('event:')) {
              eventName = line.slice(6).trim();
            } else if (line.startsWith('data:')) {
              dataLines.push(line.slice(5).trimStart());
            }
          }
        });
        res.on('error', (e) => {
          if (!resolved) reject(e);
        });
      },
    );
    req.on('error', (e) => reject(e));
  });

  return {
    ready,
    onEvent(fn) {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    close() {
      if (req) req.destroy();
    },
  };
}

async function configureEngine(baseUrl, opts) {
  await cmdCall(baseUrl, 'update_settings', { offlineMode: false });
  if (opts.engine === 'agy') {
    const split = splitEffortSuffix(opts.model);
    await cmdCall(baseUrl, 'set_inference_selection', {
      provider: 'agy',
      agyModel: opts.model,
      ...(split ? { agyEffort: split.effort } : {}),
    });
  } else if (opts.engine === 'claude') {
    await cmdCall(baseUrl, 'set_inference_selection', {
      provider: 'claude',
      ...(opts.model ? { claudeModel: opts.model } : {}),
    });
  } else {
    await cmdCall(baseUrl, 'set_inference_selection', {
      provider: 'custom',
      customUrl: opts.customUrl,
      customModel: opts.model,
    });
  }
}

async function sendTurnAndWait(baseUrl, sse, payload, timeoutMs = 240000) {
  const convId = payload.conversationId;
  const startedAt = Date.now();
  let unsubscribe = () => {};
  const resultPromise = new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      unsubscribe();
      reject(new Error(`Turn timed out after ${timeoutMs}ms for ${convId}`));
    }, timeoutMs);
    unsubscribe = sse.onEvent((eventName, data) => {
      if (eventName !== 'didactum:tutor-event' || !data || data.conversation_id !== convId) return;
      if (data.type === 'done') {
        clearTimeout(timer);
        unsubscribe();
        resolve({ status: 'done', messageId: data.message_id, seconds: (Date.now() - startedAt) / 1000 });
      } else if (data.type === 'error') {
        clearTimeout(timer);
        unsubscribe();
        resolve({ status: 'error', message: data.message, seconds: (Date.now() - startedAt) / 1000 });
      }
    });
  });

  const sendReply = await cmdCall(baseUrl, 'send_chat_message', payload);
  if (payload.continueArc && sendReply && sendReply.continued === false) {
    unsubscribe();
    return { status: 'not_continued', seconds: (Date.now() - startedAt) / 1000 };
  }
  return resultPromise;
}

async function runProbe(opts, phase = 'pre') {
  const probeDir = fs.mkdtempSync(path.join(os.tmpdir(), 'eval-range-probe-'));
  const server = await spawnHeadless(opts.bin, probeDir);
  const sse = connectSse(server.baseUrl);
  try {
    await sse.ready;
    await configureEngine(server.baseUrl, opts);
    await cmdCall(server.baseUrl, 'update_learner_profile', { configured: true });
    const conv = await cmdCall(server.baseUrl, 'create_conversation', { title: 'probe' });
    const turn = await sendTurnAndWait(server.baseUrl, sse, {
      conversationId: conv.id,
      content: 'Reply with the word OK.',
    }, 180000);
    if (turn.status === 'error') {
      const msg = String(turn.message || '').trim();
      const kind = classifyFatalEngineError(msg);
      if (kind === 'dead') {
        console.error(`ENGINE DEAD ${opts.engine}: not signed in\n${msg}`);
        process.exitCode = 3;
        return false;
      }
      if (kind === 'exhausted') {
        console.error(`ENGINE EXHAUSTED ${opts.engine}\n${msg}`);
        process.exitCode = 4;
        return false;
      }
      console.error(`ENGINE PROBE FAILED ${opts.engine} (${phase}): ${msg || '<empty>'}`);
      process.exitCode = 1;
      return false;
    }
    const msgs = await cmdCall(server.baseUrl, 'list_messages', { conversationId: conv.id });
    const reply = [...msgs].reverse().find((m) => m.role === 'assistant');
    if (!reply) {
      console.error(`ENGINE PROBE FAILED ${opts.engine} (${phase}): returned no assistant message`);
      process.exitCode = 1;
      return false;
    }
    const replyText = String(reply.content || '').trim();
    if (!/^\s*OK\b/i.test(replyText)) {
      const kind = classifyFatalEngineError(replyText);
      if (kind === 'dead') {
        console.error(`ENGINE DEAD ${opts.engine}: not signed in\n${replyText}`);
        process.exitCode = 3;
        return false;
      }
      if (kind === 'exhausted') {
        console.error(`ENGINE EXHAUSTED ${opts.engine}\n${replyText}`);
        process.exitCode = 4;
        return false;
      }
      console.error(`ENGINE PROBE FAILED ${opts.engine} (${phase}): expected OK, got: ${replyText || '<empty>'}`);
      process.exitCode = 1;
      return false;
    }
    return true;
  } finally {
    sse.close();
    await server.stop();
    fs.rmSync(probeDir, { recursive: true, force: true });
  }
}

function normalizeKind(summary) {
  const tags = Array.isArray(summary.tags) ? summary.tags : [];
  if (summary.kind === 'board' || tags.includes('stage')) return 'board';
  if (summary.kind === 'slideshow' || tags.includes('slideshow')) return 'slideshow';
  return summary.kind;
}

function extractTagJson(html, tagName) {
  const re = new RegExp(`<${tagName}\\b[^>]*>[\\s\\S]*?<script[^>]*type=["']application/json["'][^>]*>([\\s\\S]*?)</script>[\\s\\S]*?</${tagName}>`, 'i');
  const m = String(html || '').match(re);
  if (!m) return null;
  try {
    return JSON.parse(m[1].trim());
  } catch {
    return null;
  }
}

function extractArcContinue(res) {
  const arc = res?.arc || res?.result?.arc;
  return Boolean(arc && arc.continue === true);
}

async function applySeed(baseUrl, seed) {
  if (!seed) return null;
  const seeded = {};
  if (seed.diagram) {
    const title = seed.diagram.title || 'Photosynthesis Diagram';
    const deck = await cmdCall(baseUrl, 'import_flashcard_deck', {
      filename: 'seed-diagram.tsv',
      title,
      text: 'Sunlight\tDrives the light reactions inside the chloroplast\n',
    });
    const diagramId = deck?.id || deck?.summary?.id;
    if (diagramId) {
      await cmdCall(baseUrl, 'organize_explainer', {
        explainerId: diagramId,
        title,
        kind: 'explainer',
      });
      seeded.diagramId = diagramId;
      seeded.diagramSlug = deck?.slug || deck?.summary?.slug || diagramId;
    }
    await cmdCall(baseUrl, 'control_view', {
      mode: 'studio',
      title: 'Follow-up Notes',
      version: 1,
    });
  }
  if (seed.slideshow) {
    const title = seed.slideshow.title || 'Cell Respiration Deck';
    const slideCount = Number(seed.slideshow.slides) || 5;
    const currentSlide = Math.max(1, Math.min(slideCount, Number(seed.slideshow.current_slide) || 1));
    const deckState = {
      slideIndex: currentSlide - 1,
      slideCount,
      buildStep: 0,
      buildCount: 0,
      title,
      notes: '',
    };
    seeded.deckState = deckState;
    await cmdCall(baseUrl, 'cast_update_deck_state', { deckState });
    await cmdCall(baseUrl, 'control_view', {
      mode: 'studio',
      title,
      version: 1,
      slide: currentSlide,
      slideCount,
    });
  }
  if (typeof seed.exam_in_days === 'number') {
    const targetDate = new Date(Date.now() + seed.exam_in_days * 86400000).toISOString().slice(0, 10);
    await cmdCall(baseUrl, 'syllabus_import_text', {
      name: 'Study Syllabus',
      text: 'Statistics\n- Hypothesis Testing\nMathematics\n- Fractions\n',
      activate: true,
    });
    await cmdCall(baseUrl, 'syllabus_set_target_date', { targetDate });
  }
  let seedDeckId = null;
  if (typeof seed.due_cards === 'number' && seed.due_cards > 0) {
    const lines = [];
    for (let i = 1; i <= seed.due_cards; i++) {
      lines.push(`Review concept ${i}: dividing by a fraction\tMultiply by the reciprocal (${i})`);
    }
    const deck = await cmdCall(baseUrl, 'import_flashcard_deck', {
      filename: 'seed-due.tsv',
      title: 'Seeded Due Review',
      text: lines.join('\n'),
    });
    seedDeckId = deck?.id || deck?.summary?.id || null;
  }
  if (seed.open_misconception) {
    if (!seedDeckId) {
      const deck = await cmdCall(baseUrl, 'import_flashcard_deck', {
        filename: 'seed-trap.tsv',
        title: 'Seeded Fraction Concept',
        text: 'Dividing by 1/2\tSame as multiplying by 2\n',
      });
      seedDeckId = deck?.id || deck?.summary?.id || null;
    }
    if (seedDeckId) {
      await cmdCall(baseUrl, 'explainer_action', {
        explainerId: seedDeckId,
        name: 'trap_miss',
        payload: {
          concept: 'fraction division',
          wrongBelief: seed.open_misconception,
          correction: 'Dividing by a fraction between 0 and 1 makes a positive number larger.',
        },
      });
    }
  }
  return seeded;
}

async function useArtifact(baseUrl, conversationId, item, detail, html) {
  const kindNorm = normalizeKind(item);
  let shouldContinue = false;

  if (kindNorm === 'quiz') {
    const questions = extractTagJson(html, 'didactum-quiz');
    const arr = Array.isArray(questions) ? questions : Array.isArray(questions?.questions) ? questions.questions : [];
    const total = Math.max(1, arr.length);
    const correct = total > 1 ? total - 1 : 0;
    const q2 = arr[1] || arr[0] || {};
    const concept = q2.concept || item.title || 'core-idea';
    const res = await cmdCall(baseUrl, 'explainer_action', {
      explainerId: item.id,
      name: 'quiz_submit',
      payload: {
        correctCount: correct,
        totalCount: total,
        missedConcepts: [concept],
      },
    });
    shouldContinue = extractArcContinue(res);
  } else if (kindNorm === 'test') {
    const questions = extractTagJson(html, 'didactum-test');
    const arr = Array.isArray(questions) ? questions : Array.isArray(questions?.questions) ? questions.questions : [];
    const total = Math.max(1, arr.length);
    const firstConcept = (arr[0] && arr[0].concept) || 'core-idea';
    const firstConceptIndices = arr.map((q, idx) => ((q.concept || firstConcept) === firstConcept ? idx : -1)).filter((i) => i >= 0);
    const targetCorrect = Math.max(0, Math.min(total - firstConceptIndices.length, Math.round(total * 0.7)));
    const byConcept = {};
    for (const q of arr) {
      const c = q.concept || firstConcept;
      if (!byConcept[c]) byConcept[c] = { correct: 0, total: 0 };
      byConcept[c].total += 1;
    }
    let remaining = targetCorrect;
    for (const [c, stat] of Object.entries(byConcept)) {
      if (c === firstConcept) continue;
      const take = Math.min(stat.total, remaining);
      stat.correct = take;
      remaining -= take;
    }
    const res = await cmdCall(baseUrl, 'explainer_action', {
      explainerId: item.id,
      name: 'quiz_submit',
      payload: {
        correctCount: targetCorrect,
        totalCount: total,
        missedConcepts: [firstConcept],
        source: 'test',
        byConcept,
      },
    });
    shouldContinue = extractArcContinue(res);
  } else if (kindNorm === 'flashcards') {
    const cards = Array.isArray(detail?.flashcards) ? detail.flashcards : [];
    if (cards.length > 0) {
      for (let i = 0; i < cards.length; i++) {
        const res = await cmdCall(baseUrl, 'explainer_action', {
          explainerId: item.id,
          name: 'flashcard_rate',
          payload: {
            cardId: cards[i].id,
            rating: i === 0 ? 'again' : 'good',
          },
        });
        if (extractArcContinue(res)) shouldContinue = true;
      }
    } else {
      const res = await cmdCall(baseUrl, 'explainer_action', {
        explainerId: item.id,
        name: 'flashcard_rate',
        payload: { rating: 'good' },
      });
      shouldContinue = extractArcContinue(res);
    }
  } else if (kindNorm === 'notebook') {
    const cells = (html.match(/class=["'][^"']*\bdk-cell\b/gi) || []).length;
    const steppers = (html.match(/<section\b[^>]*data-title=/gi) || []).length;
    const total = Math.max(1, cells || steppers);
    const res = await cmdCall(baseUrl, 'explainer_action', {
      explainerId: item.id,
      name: 'step_complete',
      payload: { step: total, total },
    });
    shouldContinue = extractArcContinue(res);
  } else if (kindNorm === 'lesson') {
    const stepperMatch = html.match(/<didactum-stepper\b[\s\S]*?<\/didactum-stepper>/i);
    if (stepperMatch) {
      const steps = Math.max(1, (stepperMatch[0].match(/<section\b/gi) || []).length);
      const res = await cmdCall(baseUrl, 'explainer_action', {
        explainerId: item.id,
        name: 'step_complete',
        payload: { step: steps, total: steps },
      });
      shouldContinue = extractArcContinue(res);
    }
  } else if (kindNorm === 'slideshow') {
    const slides = Math.max(1, (html.match(/<didactum-slide\b/gi) || []).length);
    const res = await cmdCall(baseUrl, 'explainer_action', {
      explainerId: item.id,
      name: 'step_complete',
      payload: { step: slides, total: slides },
    });
    shouldContinue = extractArcContinue(res);
  } else if (kindNorm === 'board') {
    try {
      const res = await cmdCall(baseUrl, 'arc_evidence', {
        conversationId,
        summary: 'gate passed',
      });
      shouldContinue = extractArcContinue(res);
    } catch (err) {
      // v1.2.0 has no arc_evidence command
      if (err.status !== 404 && !/unknown command/i.test(err.message)) {
        throw err;
      }
    }
  }

  return shouldContinue;
}

async function runPromptRep(opts, prompt, rep, promptsData) {
  const repDir = path.join(opts.out, opts.arm, opts.engine, prompt.id, String(rep));
  const dataDir = path.join(repDir, 'data');
  const artifactsDir = path.join(repDir, 'artifacts');
  fs.rmSync(repDir, { recursive: true, force: true });
  fs.mkdirSync(artifactsDir, { recursive: true });

  const server = await spawnHeadless(opts.bin, dataDir);
  const sse = connectSse(server.baseUrl);
  let unsubControl = () => {};
  try {
    await sse.ready;
    await configureEngine(server.baseUrl, opts);
    await cmdCall(server.baseUrl, 'update_learner_profile', {
      configured: true,
      ...(prompt.locale ? { language: prompt.locale } : {}),
    });
    const seeded = await applySeed(server.baseUrl, prompt.seed);

    if (prompt.type === 'show') {
      let deckState = seeded?.deckState ? { ...seeded.deckState } : null;
      unsubControl = sse.onEvent((eventName, data) => {
        if (eventName === 'didactum:control' && data && data.kind === 'show' && data.id) {
          void cmdCall(server.baseUrl, 'control_reply', {
            id: data.id,
            ok: true,
            outcome: 'opened',
          }).catch(() => {});
        } else if (eventName === 'didactum:deck-command' && deckState && data && typeof data.action === 'string') {
          if (data.action === 'next' && deckState.slideIndex + 1 < deckState.slideCount) {
            deckState = { ...deckState, slideIndex: deckState.slideIndex + 1 };
          } else if (data.action === 'prev' && deckState.slideIndex > 0) {
            deckState = { ...deckState, slideIndex: deckState.slideIndex - 1 };
          }
          void cmdCall(server.baseUrl, 'cast_update_deck_state', { deckState }).catch(() => {});
        }
      });
    }

    const preExisting = await cmdCall(server.baseUrl, 'list_explainers', {});
    const preExistingIds = new Set(preExisting.map((e) => e.id));

    const conv = await cmdCall(server.baseUrl, 'create_conversation', { title: prompt.id });
    const attachmentIds = [];
    if (prompt.attach) {
      const attachPath = path.join(__dirname, 'eval-range', prompt.attach);
      const bytes = fs.readFileSync(attachPath);
      const att = await cmdCall(server.baseUrl, 'upload_attachment', {
        conversationId: conv.id,
        filename: path.basename(attachPath),
        mimeType: attachPath.endsWith('.pdf') ? 'application/pdf' : 'application/octet-stream',
        dataBase64: bytes.toString('base64'),
      });
      attachmentIds.push(att.id);
    }

    const learnerCfg = promptsData.learner[prompt.type];
    const maxRounds = learnerCfg.rounds;
    const maxNudges = learnerCfg.nudges;
    const seenVersion = new Map();
    const artifacts = [];
    const secondsPerTurn = [];
    let toolViolations = 0;
    const toolViolationEvents = [];
    let nudgesUsed = 0;
    let nextPayload = {
      conversationId: conv.id,
      content: prompt.say,
      ...(attachmentIds.length ? { attachmentIds } : {}),
    };

    for (let round = 1; round <= maxRounds; round++) {
      const turn = await sendTurnAndWait(server.baseUrl, sse, nextPayload, 240000);
      if (turn.status === 'not_continued') break;
      if (turn.status === 'error') {
        const fatal = classifyFatalEngineError(turn.message);
        if (fatal === 'dead') {
          console.error(`ENGINE DEAD ${opts.engine}: not signed in`);
          return { fatalCode: 3 };
        }
        if (fatal === 'exhausted') {
          console.error(`ENGINE EXHAUSTED ${opts.engine}`);
          return { fatalCode: 4 };
        }
        if (isToolViolationError(turn.message)) {
          toolViolations += 1;
          toolViolationEvents.push({ round, message: turn.message });
          console.error(`[eval-range] TOOL VIOLATION on ${opts.arm} ${opts.engine} ${prompt.id}#${rep} round ${round}: ${turn.message}`);
          break;
        }
        throw new Error(`Turn failed on ${prompt.id} rep ${rep} round ${round}: ${turn.message}`);
      }
      secondsPerTurn.push(Number(turn.seconds.toFixed(3)));

      const allExplainers = await cmdCall(server.baseUrl, 'list_explainers', {});
      const changed = allExplainers
        .filter((e) => !preExistingIds.has(e.id) && (seenVersion.get(e.id) || 0) < e.currentVersion)
        .sort((a, b) => a.createdAt - b.createdAt || a.updatedAt - b.updatedAt);

      let continueArc = false;
      let lastExplainerId = null;
      for (const item of changed) {
        seenVersion.set(item.id, item.currentVersion);
        lastExplainerId = item.id;
        const kindNorm = normalizeKind(item);
        const detail = await cmdCall(server.baseUrl, 'get_explainer', { idOrSlug: item.id });
        const exported = await cmdCall(server.baseUrl, 'export_explainer_html', { explainerId: item.id });
        const idx = artifacts.length + 1;
        const htmlRel = path.join('artifacts', `${idx}-${kindNorm}.html`);
        fs.writeFileSync(path.join(repDir, htmlRel), exported.html, 'utf8');

        artifacts.push({
          id: item.id,
          kind: item.kind,
          tags: item.tags || [],
          version: item.currentVersion,
          title: item.title,
          kind_norm: kindNorm,
          before_first_nudge: nudgesUsed === 0,
          html_file: htmlRel,
        });

        const arcCont = await useArtifact(server.baseUrl, conv.id, item, detail, exported.html);
        if (arcCont) continueArc = true;
      }

      if (round >= maxRounds) break;
      if (continueArc) {
        nextPayload = {
          conversationId: conv.id,
          content: '',
          continueArc: true,
          ...(lastExplainerId ? { activeExplainerId: lastExplainerId } : {}),
        };
      } else if (nudgesUsed < maxNudges) {
        nudgesUsed += 1;
        nextPayload = {
          conversationId: conv.id,
          content: promptsData.nudge,
        };
      } else {
        break;
      }
    }

    const messages = await cmdCall(server.baseUrl, 'list_messages', { conversationId: conv.id });
    const toolCalls = messages.flatMap((m) => Array.isArray(m.toolCalls) ? m.toolCalls : []);
    const buildSha = (() => {
      try {
        return execFileSync('git', ['rev-parse', '--short', 'HEAD'], { cwd: ROOT, encoding: 'utf8' }).trim();
      } catch {
        return null;
      }
    })();
    const transcript = {
      arm: opts.arm,
      engine: opts.engine,
      model: opts.model || null,
      build: buildSha,
      prompt,
      rep,
      conversation_id: conv.id,
      messages,
      tool_calls: toolCalls,
      seconds_per_turn: secondsPerTurn,
      tool_violations: toolViolations,
      ...(toolViolationEvents.length ? { tool_violation_events: toolViolationEvents } : {}),
      artifacts,
    };
    fs.writeFileSync(path.join(repDir, 'transcript.json'), `${JSON.stringify(transcript, null, 2)}\n`);
    console.log(`[eval-range] ${opts.arm} ${opts.engine} ${prompt.id}#${rep}: ${secondsPerTurn.length} turns, ${artifacts.length} artifacts (${artifacts.map((a) => a.kind_norm).join(', ') || 'none'})${toolViolations ? ` [TOOL_VIOLATIONS=${toolViolations}]` : ''}`);
    return { fatalCode: 0 };
  } finally {
    unsubControl();
    sse.close();
    await server.stop();
  }
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (!fs.existsSync(opts.bin)) {
    console.error(`Binary not found: ${opts.bin}`);
    process.exit(2);
  }
  const siblingMcpBin = path.join(path.dirname(opts.bin), 'didactum-mcp');
  let mcpOk = false;
  try {
    fs.accessSync(siblingMcpBin, fs.constants.X_OK);
    mcpOk = true;
  } catch {
    mcpOk = false;
  }
  if (!mcpOk) {
    console.error(
      `Missing executable didactum-mcp beside ${opts.bin} (expected ${siblingMcpBin}). Build both binaries together: cargo build -p didactum-desktop --bin didactum_headless -p didactum-mcp --bin didactum-mcp`,
    );
    process.exit(2);
  }
  if (opts.engine === 'agy') {
    const models = listAgyModels();
    if (!opts.model || !models.includes(opts.model)) {
      console.error(`UNKNOWN MODEL ${opts.model || '<empty>'}`);
      process.exit(5);
    }
  }

  const promptsData = JSON.parse(fs.readFileSync(PROMPTS_PATH, 'utf8'));
  const selected = opts.only
    ? promptsData.prompts.filter((p) => opts.only.has(p.id) || opts.only.has(p.type))
    : promptsData.prompts.filter((p) => p.type !== 'show');
  if (selected.length === 0) {
    console.error('No prompts matched --only filter');
    process.exit(2);
  }

  const probeOk = await runProbe(opts, 'pre');
  if (!probeOk) return;

  const jobs = [];
  for (const prompt of selected) {
    for (let rep = 1; rep <= opts.reps; rep++) {
      jobs.push({ prompt, rep });
    }
  }

  let fatalCode = 0;
  let cursor = 0;
  const worker = async () => {
    while (cursor < jobs.length && !fatalCode) {
      const { prompt, rep } = jobs[cursor++];
      const res = await runPromptRep(opts, prompt, rep, promptsData);
      if (res.fatalCode) {
        fs.rmSync(path.join(opts.out, opts.arm, opts.engine, prompt.id, String(rep)), { recursive: true, force: true });
        fatalCode = res.fatalCode;
        return;
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(opts.concurrency, jobs.length) }, worker));
  if (fatalCode) {
    process.exit(fatalCode);
  }

  const postProbeOk = await runProbe(opts, 'post');
  if (!postProbeOk) return;
}

main().catch((err) => {
  console.error('[eval-range] ERROR:', err);
  process.exit(1);
});
