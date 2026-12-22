import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const EVAL_SCRIPT = path.resolve(__dirname, '..', 'eval-range.mjs');
const SCORE_SCRIPT = path.join(__dirname, 'score.mjs');
import { summarizeBreakdown } from './judge.mjs';

test('eval-range refuses to start when didactum-mcp is missing beside didactum_headless', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'eval-r4-34c-bin-'));
  try {
    const fakeBin = path.join(tmp, 'didactum_headless');
    fs.writeFileSync(fakeBin, '#!/bin/sh\nexit 0\n', { mode: 0o755 });
    const outDir = path.join(tmp, 'out');
    const res = spawnSync(
      process.execPath,
      [EVAL_SCRIPT, '--bin', fakeBin, '--arm', 't', '--engine', 'claude', '--only', 'q-fact', '--out', outDir],
      { encoding: 'utf8' },
    );
    assert.equal(res.status, 2, `expected exit 2 when didactum-mcp missing, got ${res.status}: ${res.stderr}`);
    assert.match(res.stderr, /didactum-mcp/i, `stderr must name didactum-mcp: ${res.stderr}`);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('score.mjs reports tool_violations and fails --gate new when tool_violations > 0', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'eval-r4-34c-score-'));
  try {
    const repDir = path.join(tmp, 'new', 'claude', 'l-concept', '1');
    fs.mkdirSync(repDir, { recursive: true });
    const transcript = {
      arm: 'new',
      engine: 'claude',
      prompt: { id: 'l-concept', type: 'lesson', say: 'teach me photosynthesis' },
      rep: 1,
      messages: [{ role: 'assistant', content: 'Here is the lesson.' }],
      tool_calls: [{ name: 'plan' }],
      seconds_per_turn: [3.0],
      tool_violations: 1,
      artifacts: [
        { id: 'a1', kind: 'board', kind_norm: 'board', before_first_nudge: true },
        { id: 'a2', kind: 'notebook', kind_norm: 'notebook', before_first_nudge: true },
        { id: 'a3', kind: 'quiz', kind_norm: 'quiz', before_first_nudge: true },
        { id: 'a4', kind: 'flashcards', kind_norm: 'flashcards', before_first_nudge: true },
      ],
    };
    fs.writeFileSync(path.join(repDir, 'transcript.json'), JSON.stringify(transcript, null, 2));

    const resFail = spawnSync(process.execPath, [SCORE_SCRIPT, tmp, '--arm', 'new', '--gate', 'new'], {
      encoding: 'utf8',
    });
    assert.equal(resFail.status, 1, `expected --gate new to fail with tool_violations=1, stdout=${resFail.stdout}`);
    const score = JSON.parse(fs.readFileSync(path.join(tmp, 'score.json'), 'utf8'));
    assert.equal(score.rows[0].tool_violations, 1, 'score.json must report tool_violations=1');

    transcript.tool_violations = 0;
    fs.writeFileSync(path.join(repDir, 'transcript.json'), JSON.stringify(transcript, null, 2));
    const resPass = spawnSync(process.execPath, [SCORE_SCRIPT, tmp, '--arm', 'new', '--gate', 'new'], {
      encoding: 'utf8',
    });
    assert.equal(resPass.status, 0, `expected --gate new to pass with tool_violations=0, stderr=${resPass.stderr}`);
    const scorePass = JSON.parse(fs.readFileSync(path.join(tmp, 'score.json'), 'utf8'));
    assert.equal(scorePass.rows[0].tool_violations, 0);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('judge.mjs summarizeBreakdown separates lessons and quick questions per engine', () => {
  const b = summarizeBreakdown([
    { id: 'agy/l-exam/1', winner: 'b' },
    { id: 'agy/l-open/1', winner: 'a' },
    { id: 'agy/q-fact/1', winner: 'undecided' },
    { id: 'claude/l-exam/1', winner: 'b' },
    { id: 'claude/q-fact/1', winner: 'b' },
  ]);
  assert.equal(b.by_type.lesson.b_wins, 2);
  assert.equal(b.by_type.lesson.total_pairs, 3);
  assert.equal(b.by_type.quick.b_wins, 1);
  assert.equal(b.by_type.quick.total_pairs, 2);
  assert.equal(b.by_engine_type.agy.lesson.b_preference, 0.5);
  assert.equal(b.by_engine_type.claude.lesson.b_preference, 1);
  assert.equal(b.by_engine_type.agy.quick.undecided, 1);
});
