// @vitest-environment jsdom
// Live QA: a file AirDropped while the tutor was answering was lost. It must wait in the queue,
// and "Queue Next" must stage it and start the lesson the moment the answer ends.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AirDropToast, type AirDropToastProps } from '../src/components/AirDropToast';
import type { AirDropArrival, AttachmentRecord } from '../src/types';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));

const arrival = (id: string, filename: string, kind = 'image'): AirDropArrival => ({
  id,
  path: `/tmp/Downloads/${filename}`,
  filename,
  sizeBytes: 2048,
  kind,
  viaAirdrop: true,
});

const record = (id: string, filename: string): AttachmentRecord => ({
  id,
  conversationId: 'c1',
  messageId: null,
  filename,
  mimeType: 'image/jpeg',
  byteSize: 2048,
  pageCount: null,
  createdAt: 0,
});

let root: HTMLDivElement;
beforeEach(() => {
  root = document.createElement('div');
  document.body.append(root);
});
afterEach(() => {
  render(null, root);
  root.remove();
});

const buttonNamed = (text: RegExp) => [...root.querySelectorAll('button')].find((b) => text.test(b.textContent ?? ''));
const click = (el: Element | undefined) => act(async () => void (el as HTMLElement).click());

function harness(initial: Partial<AirDropToastProps>) {
  let props: AirDropToastProps = {
    arrivals: [],
    streaming: false,
    ingest: vi.fn(async (a: AirDropArrival) => record(`rec-${a.id}`, a.filename)),
    study: vi.fn(),
    stop: vi.fn(),
    onDone: vi.fn((id: string) => update({ arrivals: props.arrivals.filter((a) => a.id !== id) })),
    ...initial,
  };
  const update = (next: Partial<AirDropToastProps>) => {
    props = { ...props, ...next };
    render(<AirDropToast {...props} />, root);
  };
  update({});
  return { props: () => props, update };
}

describe('AirDrop queue', () => {
  it('keeps arrivals during an answer, stages Queue Next and starts it when the answer ends', async () => {
    const h = harness({ streaming: true });
    await act(async () => h.update({ arrivals: [arrival('a1', 'leaf.heic'), arrival('a2', 'notes.docx', 'docx')] }));

    expect(root.textContent).toContain('leaf.heic');
    expect(root.textContent).toContain('notes.docx');
    expect(buttonNamed(/Study Now/)).toBeUndefined();

    await click(buttonNamed(/Queue Next/));
    expect(h.props().ingest).toHaveBeenCalledWith(arrival('a1', 'leaf.heic'));
    expect(h.props().study).not.toHaveBeenCalled();
    expect(root.textContent).toContain('1 file will be studied when this answer finishes');
    expect(root.textContent).not.toContain('leaf.heic');
    expect(root.textContent).toContain('notes.docx'); // the other arrival is still waiting

    await act(async () => h.update({ streaming: false }));
    expect(h.props().study).toHaveBeenCalledTimes(1);
    expect(h.props().study).toHaveBeenCalledWith([record('rec-a1', 'leaf.heic')]);
    expect(root.textContent).not.toContain('will be studied');

    // Idle now: the remaining arrival offers Study Now, which starts at once.
    await click(buttonNamed(/Study Now/));
    expect(h.props().study).toHaveBeenLastCalledWith([record('rec-a2', 'notes.docx')]);
  });

  it('Interrupt & Study stops the answer and studies the file once it has stopped', async () => {
    const h = harness({ streaming: true, arrivals: [arrival('a1', 'slide.png')] });
    await click(buttonNamed(/Interrupt & Study/));
    expect(h.props().stop).toHaveBeenCalledTimes(1);
    expect(h.props().study).not.toHaveBeenCalled();
    await act(async () => h.update({ streaming: false }));
    expect(h.props().study).toHaveBeenCalledWith([record('rec-a1', 'slide.png')]);
  });

  it('Dismiss reads nothing, and a failed read keeps the file listed', async () => {
    const h = harness({ arrivals: [arrival('a1', 'x.pdf', 'pdf')] });
    await click(buttonNamed(/Dismiss/));
    expect(h.props().ingest).not.toHaveBeenCalled();
    expect(root.textContent).not.toContain('x.pdf');

    const failing = vi.fn(async () => {
      throw new Error('gone');
    });
    h.update({ ingest: failing, arrivals: [arrival('a2', 'y.pdf', 'pdf')] });
    await click(buttonNamed(/Study Now/));
    expect(h.props().study).not.toHaveBeenCalled();
    expect(root.textContent).toContain('y.pdf');
  });

  it('groups multiple AirDropped files into one multi-file inspection card and studies all selected in one turn', async () => {
    const h = harness({
      streaming: false,
      arrivals: [
        arrival('a1', 'page1.heic'),
        arrival('a2', 'page2.heic'),
        arrival('a3', 'rubric.pdf', 'pdf'),
      ],
    });

    expect(root.textContent).toContain('3 files received');
    expect(buttonNamed(/Study All \(3\)/)).toBeDefined();

    // Uncheck page2.heic and study the remaining 2 together in a single call.
    const boxes = [...root.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')];
    expect(boxes).toHaveLength(3);
    await click(boxes[1]);
    expect(buttonNamed(/Study All \(2\)/)).toBeDefined();

    await click(buttonNamed(/Study All \(2\)/));
    expect(h.props().study).toHaveBeenCalledTimes(1);
    expect(h.props().study).toHaveBeenCalledWith([
      record('rec-a1', 'page1.heic'),
      record('rec-a3', 'rubric.pdf'),
    ]);
    // Unchecked file remains available.
    expect(root.textContent).toContain('page2.heic');
  });

  it('queues all multi-file AirDrop arrivals together during streaming and starts one combined turn on finish', async () => {
    const h = harness({
      streaming: true,
      arrivals: [arrival('a1', 'slide1.png'), arrival('a2', 'slide2.png')],
    });

    await click(buttonNamed(/Queue All \(2\)/));
    expect(h.props().study).not.toHaveBeenCalled();
    expect(root.textContent).toContain('2 files will be studied when this answer finishes');

    await act(async () => h.update({ streaming: false }));
    expect(h.props().study).toHaveBeenCalledTimes(1);
    expect(h.props().study).toHaveBeenCalledWith([
      record('rec-a1', 'slide1.png'),
      record('rec-a2', 'slide2.png'),
    ]);
  });

  it('displays the real document title instead of raw file size when title is present, and omits airdrop.tip', () => {
    const titled: AirDropArrival = {
      ...arrival('a1', 'lec04_final.pdf', 'pdf'),
      sizeBytes: 512 * 1024,
      title: 'Thermodynamics Lecture 4',
    };
    harness({ arrivals: [titled] });

    expect(root.textContent).toContain('Thermodynamics Lecture 4');
    expect(root.textContent).toContain('PDF');
    expect(root.textContent).not.toContain('512 KB');
    expect(root.querySelector('.airdrop-tip')).toBeNull();
  });

  it('merges a received learner archive instead of studying it', async () => {
    const h = harness({ arrivals: [arrival('z1', 'Maya.didactum-archive', 'archive'), arrival('a1', 'leaf.heic')] });
    call.mockResolvedValueOnce({ lessonsAdded: 1, lessonsUpdated: 0, lessonsKeptNewer: 0, flashcardsAdded: 2, flashcardsMerged: 0, quizAttemptsAdded: 1, quizAttemptsPreserved: 0 });
    await click(buttonNamed(/^Merge$/));
    expect(call).toHaveBeenCalledWith('profile_archive_merge', { path: '/tmp/Downloads/Maya.didactum-archive' });
    expect(h.props().ingest).not.toHaveBeenCalled();
    expect(h.props().onDone).toHaveBeenCalledWith('z1');
  });
});
