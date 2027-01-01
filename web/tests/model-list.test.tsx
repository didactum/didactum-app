// @vitest-environment jsdom
// What the host-first model list puts on top, and what it says of a model another server has.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { expect, it } from 'vitest';
import { LocalModelPicker } from '../src/components/LocalModelPicker';
import { canAnswer, groupModelsForHost } from '../src/lib/format';
import type { LocalEngineStatus, ModelCatalogItem } from '../src/types';

const model = (id: string, over: Partial<ModelCatalogItem> = {}): ModelCatalogItem => ({
  id, repoId: `o/${id}`, displayName: id, shortName: id, family: '', familyLabel: '', sizeGb: 6, minRamGb: 16, supportsVision: false,
  recommendedForHost: false, shortOfRam: false, fitLabel: '', installed: false, localPath: null, intelligenceGrade: 3, decodeTokS: 110, isFastBadge: true, ...over,
});
const here = { installed: true, localPath: '/m' };
const served = { installed: true, localPath: null, isFastBadge: false, decodeTokS: null };
const groups = (models: ModelCatalogItem[], active: string | null = null, url?: string) =>
  groupModelsForHost(models, active, 'Fast', url).map((g) => [g.family, ...g.models.map((m) => m.id)]);

it('among fast models puts the one in use first, then what suits this Mac, then what a model can do', () => {
  const list = [
    model('quick', { intelligenceGrade: 2, decodeTokS: 300, speedMeasured: true, ...here }),
    model('faster', { decodeTokS: 140 }),
    model('slower', { decodeTokS: 120 }),
    model('measured', { decodeTokS: 105, speedMeasured: true }),
    model('downloaded', { decodeTokS: 101, ...here }),
    model('smart', { intelligenceGrade: 4, decodeTokS: 102 }),
    model('suits', { intelligenceGrade: 2, recommendedForHost: true }),
    model('active', { intelligenceGrade: 1, decodeTokS: 100, ...here }),
  ];
  expect(groups(list, 'active')).toEqual([['fast', 'active', 'suits', 'smart', 'downloaded', 'measured', 'faster', 'slower', 'quick']]);
});

it('keeps a connected server, deeper, too large and tiny models apart, in that order', () => {
  const list = [
    model('tiny', { tinyForHost: true }),
    model('huge', { shortOfRam: true }),
    model('deep', { isFastBadge: false }),
    model('remote-smart', { ...served, intelligenceGrade: 5 }),
    model('remote-active', { ...served, intelligenceGrade: 1 }),
    model('fast'),
  ];
  expect(groups(list, 'remote-active')).toEqual([['fast', 'fast'], ['server', 'remote-active', 'remote-smart'], ['deeper', 'deep'], ['needs', 'huge'], ['tiny', 'tiny']]);
});

const show = (models: ModelCatalogItem[], status: Partial<LocalEngineStatus>) => {
  const root = document.createElement('div');
  const whole = { installed: true, running: true, activeModel: null, loadedModels: [], hardware: { totalRamGb: 48 }, ...status } as unknown as LocalEngineStatus;
  act(() => render(<LocalModelPicker models={models} status={whole} activeId={null} disabled={false} onPick={() => {}} figures hostFirst />, root));
  return root;
};

it('says where a server is, and nothing of its speed before it has answered', () => {
  const connected = { binaryPath: null };
  const title = (baseUrl: string) => show([model('r', served)], { ...connected, baseUrl }).querySelector('h4')!.textContent;
  expect(title('http://127.0.0.1:1234')).toBe('Connected server · this Mac');
  expect(title('http://studio.local:1234')).toContain('studio.local');

  // Set aside for the built-in engine, it is still the server's.
  for (const status of [connected, { binaryPath: '/opt/dade-server' }]) {
    const row = (over: Partial<ModelCatalogItem>) => show([model('r', { ...served, ...over })], status).querySelector('.model-row')!.textContent;
    expect(row({})).toContain('—');
    expect(row({})).not.toContain('Downloaded');
    expect(row({ decodeTokS: 72, speedMeasured: true, speedGrade: 4 })).toMatch(/72 tok\/s/);
    expect(row({ decodeTokS: 72, speedMeasured: true, speedGrade: 4 })).not.toMatch(/—|Downloaded/);
  }
  expect(show([model('l', here)], connected).querySelector('.model-row')!.textContent).toContain('Downloaded');
});

it('folds the tiny models away', () => {
  const fold = show([model('fast'), model('tiny', { tinyForHost: true })], {}).querySelector('details')!;
  expect(fold.open).toBe(false);
  expect(fold.querySelector('summary')!.textContent).toBe('Tiny models');
  expect(fold.querySelector('[data-model="tiny"]')).not.toBeNull();
});

it('an engine can answer only once it is known to run a model', () => {
  const engine = (over: Partial<LocalEngineStatus>) => ({ installed: true, running: true, activeModel: null, loadedModels: [], ...over }) as unknown as LocalEngineStatus;
  expect(canAnswer(null)).toBe(false);
  expect(canAnswer(engine({}))).toBe(false);
  expect(canAnswer(engine({ activeModel: 'm', loading: true }))).toBe(false);
  expect(canAnswer(engine({ activeModel: 'm' }))).toBe(true);
  expect(canAnswer(engine({ loadedModels: ['m'] }))).toBe(true);
});
