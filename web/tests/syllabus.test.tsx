// @vitest-environment jsdom
// Auto-organize files unfiled lessons, and Undo puts back exactly that batch.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { SyllabusModal } from '../src/components/SyllabusModal';
import type { ReclassifyReport, Syllabus, SyllabusList } from '../src/types';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));

const active: Syllabus = {
  id: 'std',
  name: 'Standard Syllabus',
  isActive: true,
  isBuiltin: true,
  createdAt: 0,
  subjects: [{ name: 'Physics', code: '', aliases: [], topics: [{ name: 'Optics & Waves', code: '', aliases: [] }] }],
};
const report: ReclassifyReport = {
  batchId: 'batch-1',
  moved: [{ explainerId: 'e1', title: 'Why the Sky Is Blue', subjectName: 'Physics', topicName: 'Optics & Waves' }],
  unmatched: ['Notes from Tuesday'],
};

let root: HTMLDivElement;
let pending: string | null;
beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  root = document.createElement('div');
  document.body.append(root);
  pending = null;
  call.mockReset();
  call.mockImplementation(async (cmd: string) => {
    if (cmd === 'syllabus_list') {
      const list: SyllabusList = {
        syllabi: [{ id: 'std', name: 'Standard Syllabus', isActive: true, isBuiltin: true, createdAt: 0, subjectCount: 1, topicCount: 1 }],
        pendingUndoBatchId: pending,
      };
      return list;
    }
    if (cmd === 'syllabus_get_active') return active;
    if (cmd === 'reclassify_uncategorized_explainers') {
      pending = 'batch-1';
      return report;
    }
    if (cmd === 'reclassify_undo') {
      pending = null;
      return { restored: 1 };
    }
    throw new Error(`unexpected ${cmd}`);
  });
});
afterEach(() => {
  render(null, root);
  root.remove();
});

const settle = () => act(async () => {
  for (let i = 0; i < 5; i++) await Promise.resolve();
});

const button = (label: string) =>
  [...root.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.includes(label));

describe('syllabus drawer', () => {
  it('files unfiled lessons, shows where they went, and undoes that batch', async () => {
    await act(() => void render(<SyllabusModal tutorName="Tutor" onClose={() => {}} />, root));
    await settle();
    expect(root.textContent).toContain('Optics & Waves');
    expect(button('Undo')).toBeUndefined();

    await act(async () => button('Auto-organize Unfiled Lessons')!.click());
    await settle();
    expect(root.querySelector('.syllabus-report')?.textContent).toContain('Why the Sky Is Blue');
    expect(root.querySelector('.syllabus-report')?.textContent).toContain('Physics / Optics & Waves');

    await act(async () => button('Undo')!.click());
    await settle();
    expect(call).toHaveBeenCalledWith('reclassify_undo', { batchId: 'batch-1' });
    expect(root.querySelector('.syllabus-report')).toBeNull();
    expect(button('Undo')).toBeUndefined();
  });
});
