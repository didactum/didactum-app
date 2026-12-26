import { describe, expect, it } from 'vitest';
import { adaptLiveStageOps, buildPinnedExplainerArtifact } from '../src/lib/livingSheetAdapter';
import type { ExplainerDetail } from '../src/types';

describe('adaptLiveStageOps', () => {
  it('adapts stage.add, stage.update, stage.patch, express, and truthClass cleanly', () => {
    const res = adaptLiveStageOps([
      {
        stageId: 'sheet-optics',
        seq: 1,
        ops: [
          { op: 'scene', title: 'Snell Law Lab' },
          { op: 'stage.add', id: 'n1', label: 'Incident Ray', body: 'Initial angle', truth_class: 'class_a', x: 10, y: 20 },
          { op: 'express', id: 'n2', form: 'math', label: 'Snell Equation', source: 'n1 sin(theta1) = n2 sin(theta2)', truthClass: 'class_a' },
          { op: 'put', id: 'n3', label: 'Refracted Ray', truthClass: 'class_b' },
        ],
      },
      {
        stageId: 'sheet-optics',
        seq: 2,
        ops: [
          { op: 'stage.update', id: 'n1', body: 'Bends toward normal in glass' },
          { op: 'stage.patch', id: 'n3', body: 'Slower phase velocity', x: 120 },
        ],
      },
    ]);

    expect(res.sheetId).toBe('sheet-optics');
    expect(res.title).toBe('Snell Law Lab');
    expect(res.liveOps).toEqual([
      { id: 'n1', label: 'Incident Ray', body: 'Bends toward normal in glass', truthClass: 'class_a', x: 10, y: 20 },
      { id: 'n2', label: 'Snell Equation', body: 'n1 sin(theta1) = n2 sin(theta2)', truthClass: 'class_a' },
      { id: 'n3', label: 'Refracted Ray', body: 'Slower phase velocity', truthClass: 'class_b', x: 120 },
    ]);
  });

  it('routes @shader.*, field, and WGSL express ops strictly to FieldShaderSpec (never fake text-chip liveOps)', () => {
    const wgslCode = '@fragment fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> { return vec4<f32>(uv, 0.5, 1.0); }';
    const res = adaptLiveStageOps([
      {
        stageId: 'sheet-shaders',
        ops: [
          { op: 'field', id: 'wave-2d', expr: 'sin(x + t) * cos(y)', params: [['k', 2.5]] },
          {
            op: '@shader.interference',
            id: 'wgsl-ripples',
            wgsl: wgslCode,
            uniformBlocks: [
              { name: 'Uniforms', binding: 0, byteSize: 16, fields: [{ name: 't', offset: 0, size: 4, type: 'f32' }] },
            ],
            params: { freq: 3 },
            domain: { minX: -4, maxX: 4, minY: -2, maxY: 2 },
          },
          { op: 'express', id: 'wgsl-direct', form: 'shader', source: wgslCode },
        ],
      },
    ]);

    expect(res.liveOps).toEqual([]);
    expect(res.fields).toHaveLength(3);
    expect(res.fields[0]).toEqual({
      id: 'wave-2d',
      expr: 'sin(x + t) * cos(y)',
      params: { k: 2.5 },
    });
    expect(res.fields[1]).toEqual({
      id: 'wgsl-ripples',
      wgsl: wgslCode,
      uniformBlocks: [
        { name: 'Uniforms', binding: 0, group: undefined, byteSize: 16, fields: [{ name: 't', offset: 0, size: 4, type: 'f32' }] },
      ],
      params: { freq: 3 },
      domain: { minX: -4, maxX: 4, minY: -2, maxY: 2 },
    });
    expect(res.fields[2]).toEqual({
      id: 'wgsl-direct',
      wgsl: wgslCode,
    });
  });

  it('maps distinct interactive controls (handle, slider, toggle, vector, token, rule) and bet gates without eval', () => {
    const res = adaptLiveStageOps([
      {
        stageId: 'sheet-controls',
        ops: [
          { op: 'handle', id: 'apex', param: 'apex', label: 'Apex Height', min: 0, max: 10, step: 1, value: 3, feel: 'heavy' },
          { op: 'slider', id: 'freq', param: 'freq', label: 'Frequency', min: 1, max: 20, value: 5, unit: 'Hz', ticks: [1, 10, 20] },
          { op: 'toggle', id: 'cups', param: 'cups', label: 'Three Cups', states: ['up', 'down'], count: 3, value: ['up', 'up', 'up'] },
          { op: 'vector', id: 'vel', param: 'vel', label: 'Launch Velocity', minX: -5, maxX: 5, minY: -5, maxY: 5, value: { x: 2, y: 3 } },
          { op: 'token', id: 'piece', param: 'piece', label: 'Electron', slots: ['n=1', 'n=2', 'n=3'], value: 'n=1' },
          { op: 'rule', id: 'parity', label: 'All Cups Down', ruleKind: 'win', targetId: 'cups', equals: ['down', 'down', 'down'] },
          { op: 'beat', n: 2, wait: 'bet', target: 'apex', prompt: 'Predict the apex height', answer: 8 },
          { op: 'note', id: 'c4', atMs: 14_000, durMs: 1_500, hz: 261.63 },
        ],
      },
    ]);

    expect(res.hasBetGate).toBe(true);
    expect(res.maxBeat).toBe(2);
    expect(res.durationMs).toBe(15_500);
    expect(res.controlOps).toHaveLength(7);
    expect(res.controlOps[0]).toMatchObject({ op: 'control', spec: { kind: 'handle', id: 'apex', feel: 'heavy' } });
    expect(res.controlOps[1]).toMatchObject({ op: 'control', spec: { kind: 'slider', id: 'freq', unit: 'Hz' } });
    expect(res.controlOps[2]).toMatchObject({ op: 'control', spec: { kind: 'toggle', id: 'cups', count: 3 } });
    expect(res.controlOps[3]).toMatchObject({ op: 'control', spec: { kind: 'vector', id: 'vel', value: { x: 2, y: 3 } } });
    expect(res.controlOps[4]).toMatchObject({ op: 'control', spec: { kind: 'token', id: 'piece', value: 'n=1' } });
    expect(res.controlOps[6]).toMatchObject({
      op: 'bet_gate',
      targetControlId: 'apex',
      prompt: 'Predict the apex height',
      hiddenTruth: 8,
    });

    // Safe declarative rule evaluator works deterministically without eval.
    const ruleOp = res.controlOps[5];
    expect(ruleOp.op).toBe('control');
    if (ruleOp.op === 'control' && ruleOp.spec.kind === 'rule') {
      expect(ruleOp.spec.evaluate({ cups: ['up', 'up', 'up'] }).satisfied).toBe(false);
      expect(ruleOp.spec.evaluate({ cups: ['down', 'down', 'down'] }).satisfied).toBe(true);
    }
  });

  it('never leaks hidden lie rationales pre-reveal and honors clear/drop ops', () => {
    const res = adaptLiveStageOps([
      {
        stageId: 'sheet-hunt',
        ops: [
          { op: 'put', id: 'step-1', label: 'Step 1', body: 'Take derivative of x^2' },
          { op: 'put', id: 'step-2', label: 'Step 2', body: 'Write 2x + 1' },
          { op: 'mark', target: 'step-2', mark: 'lie', why: 'SECRET: dropped constant rule', hidden: true },
        ],
      },
    ]);

    expect(res.hasBetGate).toBe(true);
    expect(JSON.stringify(res.liveOps)).not.toContain('SECRET');

    const cleared = adaptLiveStageOps([
      { stageId: 's', ops: [{ op: 'put', id: 'old', label: 'Old' }] },
      { stageId: 's', ops: [{ op: 'clear' }, { op: 'put', id: 'fresh', label: 'Fresh' }, { op: 'drop', id: 'missing' }] },
    ]);
    expect(cleared.liveOps.map((o) => o.id)).toEqual(['fresh']);
  });

  it('uses prediction wording rather than gambling phrasing on beat wait:bet fallback prompts', () => {
    const res = adaptLiveStageOps([
      {
        stageId: 'sheet-predict',
        ops: [
          { op: 'handle', id: 'temp', label: 'Temp', min: 0, max: 100, value: 20 },
          { op: 'beat', n: 1, wait: 'bet', target: 'temp', answer: 60 },
        ],
      },
    ]);
    const gate = res.controlOps.find((o) => o.op === 'bet_gate');
    expect(gate).toBeDefined();
    if (gate && gate.op === 'bet_gate') {
      expect(gate.prompt).toBe('Make your prediction first');
      expect(gate.prompt).not.toMatch(/\bbet\b/i);
    }
  });

  it('produces safe data:image/svg+xml;charset=utf-8 URI for Op::Svg and rejects non-<svg markup', () => {
    const svgMarkup = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><circle cx="50" cy="50" r="20"/></svg>';
    const res = adaptLiveStageOps([
      {
        stageId: 'sheet-svg',
        ops: [
          { op: 'svg', id: 'fig-1', label: 'Unit Circle', svg: svgMarkup, width: 120, height: 120 },
          { op: 'svg', id: 'fig-bad', label: 'Invalid', svg: '<script>alert(1)</script>', width: 100, height: 80 },
        ],
      },
    ]);

    expect(res.liveOps).toHaveLength(2);
    expect(res.liveOps[0].id).toBe('fig-1');
    expect(res.liveOps[0].svgDataUri).toBe(
      `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svgMarkup)}`,
    );
    expect(res.liveOps[0].svgDataUri?.startsWith('data:image/svg+xml;charset=utf-8,')).toBe(true);
    expect(res.liveOps[0].width).toBe(120);
    expect(res.liveOps[0].height).toBe(120);

    // Non-<svg markup must NOT produce an svgDataUri.
    expect(res.liveOps[1].svgDataUri).toBeUndefined();
    expect(res.liveOps[1].body).toBe('100×80 vector graphic');
  });

  it('ignores shader form-switch markers (zero duplicate field-1) and humanizes raw developer labels', () => {
    const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80"></svg>';
    const res = adaptLiveStageOps([
      {
        stageId: 'sheet-polish',
        ops: [
          { op: 'scene', title: 'Wave Superposition' },
          { op: 'svg', id: 'math.eq1', label: '\\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}', svg, width: 320, height: 84 },
          { op: 'svg', id: 'mermaid.diagram', label: 'Mermaid: flowchart LR', svg, width: 440, height: 110 },
          { op: 'svg', id: 'svg.graphic', label: 'SVG (180x180)', svg, width: 180, height: 180 },
          { op: 'svg', id: 'math.named', label: 'Quadratic Formula', svg, width: 320, height: 84 },
          { op: 'form', form: 'shader.wave' },
          { op: 'field', id: 'wave.field', expr: 'sin(k*x - w*t)', params: { k: 6, w: 2 } },
        ],
      },
    ]);

    // Exactly one field (no duplicate `field-1` from `{ op: 'form', form: 'shader.wave' }`).
    expect(res.fields.map((f) => f.id)).toEqual(['wave.field']);
    // Static sheet without cues/maxBeat has hasTimeline=false.
    expect(res.hasTimeline).toBe(false);
    // Raw developer/LaTeX labels are stripped from visible captions and replaced with clean accessible alt text.
    expect(res.liveOps[0]).toMatchObject({ id: 'math.eq1', label: '', altLabel: 'Mathematical equation', svgKind: 'math' });
    expect(res.liveOps[1]).toMatchObject({ id: 'mermaid.diagram', label: '', altLabel: 'Diagram', svgKind: 'diagram' });
    expect(res.liveOps[2]).toMatchObject({ id: 'svg.graphic', label: '', altLabel: 'Vector graphic', svgKind: 'svg' });
    // Real human-readable headings stay intact.
    expect(res.liveOps[3]).toMatchObject({ id: 'math.named', label: 'Quadratic Formula', altLabel: 'Quadratic Formula', svgKind: 'math' });
  });

  it('clears stale ops on refused, new stageId, or conflicting stageId:seq while preserving multi-scene beats', () => {
    const retryFreshId = adaptLiveStageOps([
      {
        stageId: 'stage-conv-ext',
        seq: 1,
        ops: [
          { op: 'scene', title: 'Bad' },
          { op: 'text', id: 's1', text: 'refuted board' },
          { op: 'text', id: 'stale', text: 'stale line' },
        ],
      },
      {
        stageId: 'stage-conv-ext-r1',
        seq: 1,
        ops: [
          { op: 'scene', title: 'Fixed' },
          { op: 'text', id: 'r1', text: 'repaired board' },
        ],
      },
    ]);
    expect(retryFreshId.title).toBe('Fixed');
    expect(retryFreshId.sheetId).toBe('stage-conv-ext-r1');
    expect(retryFreshId.liveOps.map((o) => ({ id: o.id, body: o.body }))).toEqual([
      { id: 'r1', body: 'repaired board' },
    ]);

    // Multi-scene board in the same stageId keeps prior beats and seen seqs when a later scene
    // has no beat op of its own, while clearing prior drawn ops (Ruling 38e).
    const twoScenes = adaptLiveStageOps([
      {
        stageId: 'stage-multi',
        seq: 1,
        ops: [
          { op: 'scene', title: 'Scene 1' },
          { op: 'text', id: 'a1', text: 'First scene' },
          { op: 'beat', n: 3 },
        ],
      },
      {
        stageId: 'stage-multi',
        seq: 2,
        ops: [
          { op: 'scene', title: 'Scene 2' },
          { op: 'text', id: 'a2', text: 'Second scene' },
        ],
      },
      // Identical re-send of seq 1 with reordered keys must deduplicate (proving seenSeq survived
      // scene 2 AND signature sorts keys).
      {
        ops: [
          { title: 'Scene 1', op: 'scene' },
          { text: 'First scene', id: 'a1', op: 'text' },
          { op: 'beat', n: 3 },
        ],
        seq: 1,
        stageId: 'stage-multi',
      },
    ]);
    expect(twoScenes.title).toBe('Scene 2');
    expect(twoScenes.maxBeat).toBe(3);
    // Beats alone give the player nothing to play.
    expect(twoScenes.hasTimeline).toBe(false);
    expect(twoScenes.liveOps.map((o) => o.id)).toEqual(['a2']);

    // Re-sent delta for an edited board with reordered JSON keys deduplicates without wiping prior ops/title.
    const editedResend = adaptLiveStageOps([
      {
        stageId: 'stage-edit',
        seq: 1,
        ops: [
          { op: 'scene', title: 'Edited Title' },
          { op: 'text', id: 'p1', text: 'Original node' },
        ],
      },
      {
        stageId: 'stage-edit',
        seq: 2,
        ops: [{ op: 'text', id: 'p2', text: 'Added node' }],
      },
      {
        ops: [{ text: 'Added node', op: 'text', id: 'p2' }],
        seq: 2,
        stageId: 'stage-edit',
      },
    ]);
    expect(editedResend.title).toBe('Edited Title');
    expect(editedResend.liveOps.map((o) => o.id)).toEqual(['p1', 'p2']);

    // Conflicting re-send of seen stageId:seq resets prior beats and drawn ops.
    const conflictingResend = adaptLiveStageOps([
      {
        stageId: 'stage-same',
        seq: 1,
        ops: [
          { op: 'text', id: 'old', text: 'old content' },
          { op: 'beat', n: 3 },
        ],
      },
      {
        stageId: 'stage-same',
        seq: 1,
        ops: [{ op: 'text', id: 'fresh', text: 'fresh content' }],
      },
    ]);
    expect(conflictingResend.liveOps.map((o) => o.id)).toEqual(['fresh']);
    expect(conflictingResend.maxBeat).toBe(4); // reset back to default (no beat=3 retained as timeline)
    expect(conflictingResend.hasTimeline).toBe(false);

    // Refused delta wipes prior ops.
    const refused = adaptLiveStageOps([
      {
        stageId: 'stage-ref',
        seq: 1,
        ops: [{ op: 'text', id: 'old', text: 'bad' }],
      },
      {
        stageId: 'stage-ref',
        seq: 0,
        refused: true,
        ops: [],
      },
    ]);
    expect(refused.liveOps).toEqual([]);
  });
});

describe('buildPinnedExplainerArtifact', () => {
  it('builds a read-only Study Kit pinned artifact from ExplainerDetail or target fallback', () => {
    const detail = {
      id: 'exp-1',
      slug: 'standing-waves',
      title: 'Standing Waves',
      kind: 'quiz',
      masteryScore: 0.85,
      dueCards: 3,
      currentVersion: 2,
      subjectName: 'Physics',
    } as unknown as ExplainerDetail;

    expect(buildPinnedExplainerArtifact(detail, { idOrSlug: 'standing-waves' })).toEqual([
      {
        id: 'legacy-explainer:exp-1',
        kind: 'quiz',
        title: 'Standing Waves',
        summary: 'Mastery 85% · 3 due · v2',
        sourceLabel: 'Physics',
      },
    ]);

    expect(buildPinnedExplainerArtifact(null, { idOrSlug: 'optics-101', version: 4 })).toEqual([
      {
        id: 'legacy-explainer:optics-101',
        kind: 'explainer',
        title: 'optics-101',
        summary: 'Legacy Study Kit lesson · v4',
        sourceLabel: 'Study Kit',
      },
    ]);

    expect(buildPinnedExplainerArtifact(null, null)).toEqual([]);
  });
});
