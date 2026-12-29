// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/app';
import { setLocale } from '../src/i18n';
import { detectUnified } from '../src/lib/engines';
const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../src/api')>()),
  call,
  subscribeEvents: () => () => {},
  getCastStatus: () => call('cast_status'),
  getCastSightStatus: () => call('cast_sight_status'),
}));
let root: HTMLDivElement;
const flush = async (n = 8) => { for (let i = 0; i < n; i++) await act(async () => {}); };
beforeEach(() => {
  setLocale('en'); detectUnified(null);
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute('open', ''); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute('open'); };
  root = document.createElement('div'); document.body.append(root); call.mockReset();
});
afterEach(() => { render(null, root); root.remove(); });
describe('custom server ready', () => {
  it('shows no setup banner when a reachable custom server is active without the local engine', async () => {
    call.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case 'profiles_list': return { activeProfileId: 'default', profiles: [{ id: 'default', name: 'Learner 1', color: '#16a34a', createdAt: 1, lastUsedAt: 1 }] };
        case 'get_settings': return { theme: 'dark', offlineMode: true, activeModel: null, onboardingCompleted: true, engineProvider: 'custom', claudeModel: 'sonnet', claudeEffort: 'medium' };
        case 'local_engine_status': return { installed: false, installSource: 'none', binaryPath: null, localEngineVersion: null, running: false, loading: false, offlineMode: true, baseUrl: null, activeModel: null, loadedModels: [], hardware: { arch: 'arm64', isAppleSilicon: true, macosVersion: '15.0', totalRamGb: 8, recommendedRamBudgetGb: 5, freeDiskGb: 50, tier: 'base' }, lastError: null };
        case 'engines_status': return { provider: 'custom', offlineMode: true, localEngine: { installed: false, running: false, loading: false, offlineMode: true }, agy: { installed: false, binaryPath: null, models: [], defaultModel: null, efforts: [], error: null }, claude: { installed: false, binaryPath: null, models: [], defaultModel: null, efforts: [], error: null }, custom: { url: 'http://127.0.0.1:11434', model: 'llama3.2:3b', keySet: false, reachable: true, models: ['llama3.2:3b'], discovered: [] }, claudeModel: 'sonnet', claudeEffort: 'medium' };
        case 'kiosk_status': return { active: false, hasPassword: false, autoEnter: false, lockedUntilMs: null, failedAttempts: 0, supported: true };
        case 'get_learner_profile': return { configured: true, language: 'en' };
        case 'get_study_stats': return { totalExplainers: 0, totalSubjects: 0, totalFlashcards: 0, dueFlashcards: 0, averageMastery: 0, totalQuizzesTaken: 0 };
        case 'app_update_status': return { state: 'up_to_date', currentVersion: '0.4.6' };
        case 'app_update_resume': return { conversationId: null };
        case 'syllabus_list': return { syllabi: [], pendingUndoBatchId: null };
        case 'list_subjects_tree': case 'list_conversations': case 'list_explainers': case 'local_engine_models': return [];
        default: return null;
      }
    });
    await act(() => void render(<App />, root));
    await flush(10);
    expect(root.querySelector('.notice.setup')).toBeNull();
  });
});
