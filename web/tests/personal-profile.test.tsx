// @vitest-environment jsdom
// A build from a `profile = "personal"` brand.toml: Chat and Code, nothing about learning.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { describe, expect, it, vi } from 'vitest';
import { App } from '../src/app';
import { call, stubDom } from './appHarness';

vi.mock('../src/brand.generated', async (original) => {
  const real = await original<typeof import('../src/brand.generated')>();
  return {
    ...real,
    DISPLAY: 'Acme',
    BRAND: { ...real.BRAND, DISPLAY: 'Acme' },
    PRODUCT: { ...real.PRODUCT, profile: 'personal', modes: ['chat', 'code'], defaultMode: 'chat', licenseEnabled: true, tagline: 'Your models, on your Mac.', apiBase: 'https://api.example.test' },
  };
});
vi.mock('../src/api', async () => (await import('./appHarness')).apiMock);
vi.mock('../src/hooks/useAppUpdate', async () => (await import('./appHarness')).updateMock);

const EDUCATION = /tutor|homework|\bSAT\b|lesson|quiz|flashcard|stud(y|ent|io)|learn|teacher|syllabus|exam|Didactum/i;

const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)));

describe('the personal profile', () => {
  it('is Chat and Code under its own name, with no study wording anywhere', async () => {
    stubDom();
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_conversations') return [];
      if (cmd === 'local_engine_models')
        return ['fast', 'genius'].map((tier) => ({
          id: tier, repoId: `o/${tier}`, displayName: tier, shortName: tier, family: 'qwen', familyLabel: 'Qwen', sizeGb: 3, minRamGb: 8,
          supportsVision: false, recommendedForHost: tier === 'fast', deepestForHost: tier === 'genius', decodeTokS: tier === 'fast' ? 118 : 24, shortOfRam: false, fitLabel: '', installed: true, localPath: `/m/${tier}`, tier,
        }));
      if (cmd === 'local_engine_status')
        return { installed: true, running: true, activeModel: 'o/fast', offlineMode: true, safeMode: true, hardware: { totalRamGb: 32 } };
      if (cmd === 'app_update_status') return { state: 'up_to_date', currentVersion: '1.2.3' };
      if (cmd === 'get_settings') return { telemetryEnabled: false };
      if (cmd === 'agents_list') return { agents: [], model: 'm', gatewayUrl: 'http://127.0.0.1:1', problem: null };
      if (cmd === 'license_status') return { state: 'free', unlocked: false };
      if (cmd === 'license_activate') return { state: 'licensed', unlocked: true, plan: 'pro' };
      if (cmd === 'hardware_bench') return { chip: 'Apple', ramGb: 32, macosVersion: '27', measured: null };
      return null;
    });
    const root = document.body.appendChild(document.createElement('div'));
    await act(() => void render(<App />, root));
    await settle();

    const nav = [...root.querySelectorAll<HTMLButtonElement>('.work-modes button, .rail-foot .rail-item')];
    expect(nav.map((b) => b.textContent)).toEqual(['Chat', 'Code', 'Free planUpgrade', 'Settings']);
    expect(root.textContent).toContain('Acme');
    // The server names the model with its owner; the list does not.
    expect(root.querySelector<HTMLSelectElement>('.work-active select')!.value).toBe('fast');

    for (const button of nav) {
      const page = button.textContent!;
      await act(() => void button.click());
      await settle();
      const words = [...root.querySelectorAll('*')]
        .flatMap((el) => ['aria-label', 'title', 'placeholder'].map((a) => el.getAttribute(a)))
        .concat(root.textContent)
        .filter(Boolean)
        .join(' ');
      expect(words.match(EDUCATION)?.[0], `${page}: ${words}`).toBeUndefined();
      expect(words, page).toContain('Running in safe mode to stay stable');
    }
    // Settings is open: what costs money says so, and reports are off until asked for.
    expect(root.querySelector('[data-model="genius"]')!.textContent).toContain('Paid');
    expect(root.querySelector('[data-model="fast"]')!.textContent).toContain('Free');
    expect(root.querySelector('[data-model="fast"]')!.textContent).toContain('Recommended · 100+ tok/s');
    expect(root.querySelector('[data-model="genius"]')!.textContent).toContain('Deepest · 0 B SSD');
    const press = (name: string) =>
      act(() => void [...root.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent === name)!.click());
    await press('Retry full speed');
    expect(call).toHaveBeenCalledWith('local_engine_full_speed');
    await press('Licence');
    await press('Lost your key? Email it to me');
    const address = root.querySelector<HTMLInputElement>('input[type="email"]')!;
    address.value = 'ada@example.test';
    await act(() => void address.dispatchEvent(new Event('input', { bubbles: true })));
    await press('Email my key');
    await settle();
    expect(call).toHaveBeenCalledWith('license_recover', { email: 'ada@example.test' });
    const key = root.querySelector<HTMLInputElement>('input[aria-label="Licence key"]')!;
    key.value = 'ACME-1234';
    await act(() => void key.dispatchEvent(new Event('input', { bubbles: true })));
    await press('Activate');
    await settle();
    expect(call).toHaveBeenCalledWith('license_activate', { key: 'ACME-1234' });
    expect(call).toHaveBeenCalledWith('app_update_stage');
    await press('Deactivate this Mac');
    expect(call).toHaveBeenCalledWith('license_deactivate');
    await press('Advanced');
    const reports = [...root.querySelectorAll('label')].find((l) => l.textContent!.includes('Share anonymous'))!.querySelector('input')!;
    expect(reports.checked).toBe(false);
    await act(() => void reports.click());
    expect(call).toHaveBeenCalledWith('update_settings', { telemetryEnabled: true });
    render(null, root);
  });
});
