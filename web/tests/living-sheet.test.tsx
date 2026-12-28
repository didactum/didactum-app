// @vitest-environment jsdom
// @ts-expect-error no Node typings in web package; vitest runs on Node
import { readFileSync } from 'node:fs';
// @ts-expect-error no Node typings in web package; vitest runs on Node
import { resolve } from 'node:path';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AudioMasterClock } from '../../runtime/src/living-sheet/audio_clock.ts';
import { FieldShaderRenderer } from '../../runtime/src/living-sheet/shader.ts';
import { LivingSheet, type LivingSheetProps } from '../src/components/LivingSheet';

let root: HTMLDivElement;

beforeEach(() => {
  root = document.createElement('div');
  document.body.append(root);
});

afterEach(() => {
  render(null, root);
  root.remove();
});

async function mountSheet(props: LivingSheetProps) {
  await act(async () => {
    render(<LivingSheet {...props} />, root);
  });
  return root.querySelector<HTMLElement>('section.living-sheet')!;
}

describe('<LivingSheet /> unified canvas UI', () => {
  it('renders a calm full-bleed workspace with ZERO modal dialogs, ZERO settings gear, and ZERO zoom toolbar bloat', async () => {
    const el = await mountSheet({
      sheetId: 'sheet-optics',
      title: 'Refraction & Snell Law',
      liveOps: [
        { id: 'op-1', label: 'Incident Ray', body: 'Light bends toward the normal in denser media.', truthClass: 'class_a' },
      ],
    });

    expect(el).not.toBeNull();
    expect(el.getAttribute('role')).toBe('region');
    expect(el.getAttribute('aria-label')).toBe('Refraction & Snell Law');
    expect(el.querySelector('dialog, [role="dialog"], .modal')).toBeNull();
    expect(el.querySelector('[data-action*="settings"], [aria-label*="Settings"]')).toBeNull();
    expect(el.querySelector('[data-role="zoom-strip"], [aria-label*="Zoom in"]')).toBeNull();
    expect(el.querySelector('[aria-live="polite"]')).not.toBeNull();
  });

  it('coexists smoothly with pinned read-only legacy Study Kit artifacts without hiding live tutor/MCP ops', async () => {
    const el = await mountSheet({
      sheetId: 'sheet-waves',
      title: 'Standing Waves',
      liveOps: [
        { id: 'tutor-op-1', label: 'Node Spacing', body: 'Half a wavelength between adjacent nodes.' },
        { id: 'mcp-op-2', label: 'Harmonic #3', body: 'Three antinodes across the string.' },
      ],
      pinnedArtifacts: [
        {
          id: 'kit-quiz-1',
          kind: 'quiz',
          title: 'Legacy Wave Quiz',
          summary: 'Score 85% · 3 cards due',
          sourceLabel: 'Chapter 4',
        },
      ],
    });

    const liveLayer = el.querySelector('[data-role="live-ops-layer"]');
    const pinnedCard = el.querySelector('[data-artifact-id="kit-quiz-1"]');
    expect(liveLayer).not.toBeNull();
    expect(liveLayer?.textContent).toContain('Node Spacing');
    expect(liveLayer?.textContent).toContain('Harmonic #3');
    expect(pinnedCard).not.toBeNull();
    expect(pinnedCard?.getAttribute('data-readonly')).toBe('true');
    expect(pinnedCard?.textContent).toContain('Read-only');
    expect(pinnedCard?.textContent).toContain('Legacy Wave Quiz');
  });

  it('Close leaves the sheet, and stands only where there is somewhere to go', async () => {
    const onClose = vi.fn();
    const close = (el: HTMLElement) => el.querySelector<HTMLButtonElement>('.stage-head .ls-close');
    expect(close(await mountSheet({ sheetId: 'sheet-pinned' }))).toBeNull();
    const el = await mountSheet({ sheetId: 'sheet-close', onClose });
    await act(async () => close(el)!.click());
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('strictly separates narration timeline scrubber from fork branch DAG selector', async () => {
    const timelineEvents: number[] = [];
    const forkEvents: Array<{ branchId: string; parentRev: string | null }> = [];

    const el = await mountSheet({
      sheetId: 'sheet-dag',
      title: 'Pendulum Lab',
      durationMs: 10000,
      maxBeat: 4,
      initialBranchId: 'main',
      initialRev: 'rev:7',
      onTimelineChange: (t) => void timelineEvents.push(t.timelineMs),
      onForkBranch: (d) => void forkEvents.push({ branchId: d.branchId, parentRev: d.parentRev }),
    });

    const scrubber = el.querySelector<HTMLInputElement>('input.ls-timeline-scrubber')!;
    const forkBtn = el.querySelector<HTMLButtonElement>('button[data-action="fork-branch"]')!;

    // Untouched sheet hides the version dropdown so raw git plumbing never bleeds into learner UI.
    expect(el.querySelector('select.ls-fork-select')).toBeNull();

    // Scrub narration timeline -> branchId remains 'main'!
    await act(async () => {
      scrubber.value = '4500';
      scrubber.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(el.getAttribute('data-timeline-ms')).toBe('4500');
    expect(el.getAttribute('data-branch-id')).toBe('main');
    expect(timelineEvents[timelineEvents.length - 1]).toBe(4500);

    // Fork a new branch -> branchId changes & parentRev='rev:7', while timelineMs stays 4500!
    await act(async () => {
      forkBtn.click();
    });
    expect(el.getAttribute('data-branch-id')).toBe('remix-1');
    expect(el.getAttribute('data-timeline-ms')).toBe('4500');
    expect(forkEvents[0]).toEqual({ branchId: 'remix-1', parentRev: 'rev:7' });
    const forkSelect = el.querySelector<HTMLSelectElement>('select.ls-fork-select')!;
    expect(forkSelect).not.toBeNull();
    expect(forkSelect.value).toBe('remix-1');

    // Switch back to Original (`main`) -> timelineMs STILL 4500!
    await act(async () => {
      forkSelect.value = 'main';
      forkSelect.dispatchEvent(new Event('change', { bubbles: true }));
    });
    expect(el.getAttribute('data-branch-id')).toBe('main');
    expect(el.getAttribute('data-timeline-ms')).toBe('4500');
  });

  it('wires keyboard navigation, Open KC Map, Teach back, focus/expand, and live interactive bet controls', async () => {
    const onOpenKcMap = vi.fn();
    const onTeachBack = vi.fn();
    const onToggleExpand = vi.fn();
    const onControlChange = vi.fn();

    const el = await mountSheet({
      sheetId: 'sheet-interactive',
      title: 'Projectile',
      maxBeat: 3,
      controlOps: [
        {
          op: 'control',
          spec: { kind: 'handle', id: 'peak', param: 'peak', label: 'Apex Height', min: 0, max: 10, step: 1, value: 3 },
        },
        {
          op: 'bet_gate',
          betId: 'b1',
          targetControlId: 'peak',
          prompt: 'Guess apex height',
          hiddenTruth: 8,
        },
      ],
      fields: [{ id: 'traj-field', expr: 'sin(x + t) * cos(y)' }],
      onOpenKcMap,
      onTeachBack,
      onToggleExpand,
      onControlChange,
    });

    // Live shader canvas rendered (replaces old text chip stub).
    expect(el.querySelector('canvas.ls-field-canvas')).not.toBeNull();

    // Open KC Map & Teach back hooks.
    await act(async () => {
      el.querySelector<HTMLButtonElement>('button[data-action="open-kc-map"]')?.click();
      el.querySelector<HTMLButtonElement>('button[data-action="teach-back"]')?.click();
    });
    expect(onOpenKcMap).toHaveBeenCalledTimes(1);
    expect(onTeachBack).toHaveBeenCalledWith('sheet-interactive');

    // Cmd/Ctrl+Shift+F expands focus view; Escape exits!
    await act(async () => {
      el.dispatchEvent(new KeyboardEvent('keydown', { key: 'F', metaKey: true, shiftKey: true, bubbles: true }));
    });
    expect(el.getAttribute('data-expanded')).toBe('true');
    expect(onToggleExpand).toHaveBeenCalledWith(true);

    await act(async () => {
      el.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(el.getAttribute('data-expanded')).toBe('false');
    expect(onToggleExpand).toHaveBeenCalledWith(false);

    // `[` and `]` step beats and announce in aria-live="polite".
    await act(async () => {
      el.dispatchEvent(new KeyboardEvent('keydown', { key: ']', bubbles: true }));
    });
    expect(el.querySelector('[data-role="timeline-readout"]')?.textContent).toContain('1/3');
    expect(el.querySelector('[aria-live="polite"]')?.textContent).toContain('Step 1 of 3');

    // Keyboard ArrowRight on bet handle does NOT early-commit; Enter commits and reveals gap!
    const handleInput = el.querySelector<HTMLInputElement>('[data-control-id="peak"] input[type="range"]')!;
    await act(async () => {
      handleInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      handleInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
    });
    expect(el.querySelector('[data-role="bet-gap"]')?.getAttribute('data-gap')).toBeNull();

    await act(async () => {
      handleInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(el.querySelector('[data-role="bet-ghost"]')?.getAttribute('data-bet-value')).toBe('5');
    expect(el.querySelector('[data-role="bet-truth"]')?.getAttribute('data-truth-value')).toBe('8');
    expect(el.querySelector('[data-role="bet-gap"]')?.getAttribute('data-gap')).toBe('3');
    expect(onControlChange).toHaveBeenCalled();
  });

  it('surfaces muted visual-equivalence pulse cues in the UI and live region when audio is muted', async () => {
    const clock = new AudioMasterClock({ muted: true });
    const el = await mountSheet({
      sheetId: 'sheet-muted',
      title: 'Silent Harmonic',
      muted: true,
      audioClock: clock,
    });

    await act(async () => {
      clock.scheduleNote({ id: 'cue-a4', atMs: 0, durMs: 100, hz: 440, label: 'A4 pulse' });
      clock.tick(0);
    });

    const pulseEl = el.querySelector('[data-role="muted-visual-pulse"]');
    expect(pulseEl).not.toBeNull();
    expect(pulseEl?.textContent).toContain('A4 pulse');
    expect(el.querySelector('[aria-live="polite"]')?.textContent).toContain('A4 pulse');
    clock.destroy();
  });

  it('uses ONLY Didactum CSS custom properties in living-sheet.css (zero hardcoded colors breaking skins)', () => {
    const cwd = (globalThis as unknown as { process: { cwd: () => string } }).process.cwd();
    const tokensCss = readFileSync(resolve(cwd, 'src/styles/tokens.css'), 'utf8') as string;
    const sheetCss = readFileSync(resolve(cwd, 'src/components/living-sheet.css'), 'utf8') as string;

    const stripped = sheetCss.replace(/\/\*[\s\S]*?\*\//g, '');
    // Zero hardcoded hex, rgb(), rgba(), hsl(), hsla() colors anywhere in living-sheet.css!
    expect(stripped).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
    expect(stripped).not.toMatch(/\brgba?\s*\(/i);
    expect(stripped).not.toMatch(/\bhsla?\s*\(/i);

    // Every var(--*) referenced in living-sheet.css is defined in tokens.css!
    const defined = new Set<string>();
    for (const m of tokensCss.matchAll(/(--[a-zA-Z0-9_-]+)\s*:/g)) {
      defined.add(m[1]);
    }
    const undefinedVars: string[] = [];
    for (const m of stripped.matchAll(/var\(\s*(--[a-zA-Z0-9_-]+)\s*([,)])/g)) {
      if (m[2] !== ',' && !defined.has(m[1])) {
        undefinedVars.push(m[1]);
      }
    }
    expect(undefinedVars).toEqual([]);
  });

  it('preserves slider params and accumulated animation time across pause/resume, and honors narrated scrub when paused', async () => {
    const renderSpy = vi.spyOn(FieldShaderRenderer.prototype, 'renderFrame');
    const destroySpy = vi.spyOn(FieldShaderRenderer.prototype, 'destroy');
    const handleSpy = vi.spyOn(FieldShaderRenderer.prototype, 'onHandleChange');

    // 1. Static-canvas live field: pausing/resuming NEVER destroys the renderer or discards slider params!
    const el = await mountSheet({
      sheetId: 'sheet-pause-state',
      title: 'Live Wave',
      hasTimeline: false,
      fields: [{ id: 'wave', expr: 'sin(k*x - t)', params: { k: 6 } }],
      controlOps: [
        { op: 'control', spec: { id: 'k', kind: 'handle', label: 'Wave number k', param: 'k', min: 1, max: 12, value: 6, step: 1 } },
      ],
    });
    const slider = el.querySelector<HTMLInputElement>('[data-control-id="k"] input[type="range"]')!;
    await act(async () => {
      slider.value = '9';
      slider.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(handleSpy).toHaveBeenCalledWith('k', 9);

    const destroysBeforePause = destroySpy.mock.calls.length;
    const pauseBtn = el.querySelector<HTMLButtonElement>('button[data-action="play-pause"]')!;
    expect(pauseBtn.getAttribute('aria-label')).toBe('Pause');
    await act(async () => {
      pauseBtn.click();
    });
    expect(pauseBtn.getAttribute('aria-label')).toBe('Play');
    // Pausing MUST NOT destroy & recreate the shader renderer (which would wipe `k=9` back to `6`)!
    expect(destroySpy.mock.calls.length).toBe(destroysBeforePause);

    await act(async () => {
      pauseBtn.click();
    });
    expect(pauseBtn.getAttribute('aria-label')).toBe('Pause');
    expect(destroySpy.mock.calls.length).toBe(destroysBeforePause);

    // 2. Narrated sheet (`hasTimeline=true`): scrubbing while paused stays pinned to scrubbed time!
    renderSpy.mockClear();
    const narrated = await mountSheet({
      sheetId: 'sheet-narrated-scrub',
      title: 'Narrated Beats',
      hasTimeline: true,
      durationMs: 12000,
      maxBeat: 4,
      fields: [{ id: 'beat-wave', expr: 'sin(x - t)' }],
    });
    const scrubber = narrated.querySelector<HTMLInputElement>('input.ls-timeline-scrubber')!;
    await act(async () => {
      scrubber.value = '6000';
      scrubber.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(renderSpy).toHaveBeenCalledWith(6.75);
    const callsAfterScrub = renderSpy.mock.calls.length;
    await new Promise((r) => setTimeout(r, 80));
    // Must remain pinned at scrubbed frame while paused (zero background rAF overwrite!).
    expect(renderSpy.mock.calls.length).toBe(callsAfterScrub);

    vi.restoreAllMocks();
  });
});
