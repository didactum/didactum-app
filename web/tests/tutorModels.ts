import type { ModelCatalogItem } from '../src/types';

const row = (over: Partial<ModelCatalogItem> & { id: string; displayName: string }): ModelCatalogItem => ({
  repoId: `mlx-community/${over.id}`, family: '', familyLabel: '', shortName: over.displayName, sizeGb: 6, minRamGb: 16,
  supportsVision: true, recommendedForHost: false, shortOfRam: false, fitLabel: '', fit: 'great', installed: false, localPath: null, ...over,
});

/** What a 24 GB Mac lists with only Balanced downloaded. */
export const tutorModels = (): ModelCatalogItem[] => [
  row({ id: 'Qwen3.5-4B-MLX-4bit', displayName: 'Qwen 3.5 · 4B', familyLabel: 'Qwen', sizeGb: 3.06, minRamGb: 8, tier: 'fast', tierPicks: ['fast'] }),
  row({ id: 'Qwen3.5-9B-MLX-4bit', displayName: 'Qwen 3.5 · 9B', familyLabel: 'Qwen', sizeGb: 5.98, tier: 'balanced', tierPicks: ['balanced'], installed: true }),
  row({ id: 'gemma-3-12b-it-4bit', displayName: 'Gemma 3 · 12B', familyLabel: 'Gemma', sizeGb: 8.07, tier: 'smart', tierPicks: ['smart'], recommendedForHost: true }),
  row({ id: 'gemma-4-26b-a4b-it-4bit', displayName: 'Gemma 4 · 26B', familyLabel: 'Gemma', sizeGb: 15.37, minRamGb: 24, tier: 'smart', fit: 'tight' }),
  row({ id: 'Inkling-2-Mini-oQ4e-mtp', displayName: 'Inkling 2 · Mini', familyLabel: 'Inkling', sizeGb: 16.87, minRamGb: 24, tier: 'smart', fit: 'tight' }),
  row({ id: 'Mistral-7B-Instruct-v0.3-4bit', displayName: 'Mistral · 7B', familyLabel: 'Mistral', sizeGb: 4.08, tier: 'balanced' }),
  row({ id: 'Qwen4-35B-A3B-oQ4e-mtp', displayName: 'Qwen 4 · 35B', familyLabel: 'Qwen', sizeGb: 35.22, minRamGb: 48, tier: 'genius', fit: 'needs', shortOfRam: true }),
  row({ id: 'Muse-Glimmer-1.5-30B-MLX-4bit', displayName: 'Muse Glimmer 1.5 · 30B', familyLabel: 'Muse Glimmer', sizeGb: 19.54, minRamGb: 32, tier: 'genius', fit: 'needs', shortOfRam: true }),
];

/** Words a learner never meets outside Advanced / Developer. */
export const PLUMBING =
  /\d+\.\d+\.\d+\.\d+|API key|Refresh|(Start|Stop) Engine|Other Local|Nightly|Endpoint|Not supported yet|\(\d-bit\)|MLX|MCP|Reasoning/i;
