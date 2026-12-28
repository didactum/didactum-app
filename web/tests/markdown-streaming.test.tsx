// @vitest-environment jsdom
// A reply is read while it is being written: no half-typed Markdown on screen, nothing above
// the writing edge moving, formulas typeset once, and no way for model text to become markup.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { describe, expect, it, vi } from 'vitest';

const typeset = vi.hoisted(() => ({ calls: [] as string[] }));
vi.mock('../src/lib/math', async (original) => {
  const actual = await original<typeof import('../src/lib/math')>();
  return {
    typeset: (source: string) => {
      typeset.calls.push(source);
      return actual.typeset(source);
    },
  };
});
const library = [{ id: 'e7', slug: 'fourier', title: 'Fourier series' }];
vi.mock('../src/api', () => ({ call: async () => library, errorText: String }));

import { ChatPane } from '../src/components/ChatPane';
import { Markdown } from '../src/lib/markdown';

const mount = (node: preact.ComponentChild, root = document.createElement('div')) => {
  act(() => render(node, root));
  return root;
};

/** What the learner reads as prose: code keeps its symbols and formulas are checked apart. */
function prose(root: Element): string {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  let out = '';
  while (walker.nextNode()) if (!walker.currentNode.parentElement!.closest('code, .dkx-math')) out += walker.currentNode.textContent;
  return out;
}

const RAW = /\*|~|`|\$|\[!|\]\(|#|\||\\/;

const REPLY = [
  '## Waves and **interference**',
  '',
  'A *wave* carries ~~matter~~ energy at `speed = f * λ`, see [Fourier series](lesson:fourier).',
  'Inline $a_1 + b_2 = \\frac{1}{2}$ and \\(x^2\\), then **bold with $y_1$ and *nested* text**.',
  '',
  '$$',
  '\\int_0^1 x_i \\, dx = \\begin{bmatrix} 1 & 2 \\end{bmatrix}',
  '$$',
  '',
  '```python',
  'total = a ** 2  # `not` **markup** $here',
  '```',
  '',
  '| Term | Value |',
  '| --- | --- |',
  '| **Period** | $T = 1/f$ |',
  '',
  '> [!STEPS] Derive it',
  '> 1. Start with $v = f\\lambda$',
  '>    so that **each** cycle counts',
  '> 2. Divide by `f`',
  '',
  '> [!TABS]',
  '> ### Intuitive',
  '> Ripples *add up*.',
  '> ### Formal',
  '> $$y = y_1 + y_2$$',
  '',
  '> [!STATS]',
  '> - **343 m/s** speed of sound',
  '> - Frequency: $440$ Hz',
  '',
  '> [!PROS]',
  '> - **Simple** model',
  '> [!CONS]',
  '> - Ignores *damping*',
  '',
  '> [!WARNING]',
  '> Amplitudes add, **energies** do not.',
  '',
  '> [!SOURCES]',
  '> - [Fourier series](lesson:fourier)',
  '> - Physics notes, p. 12',
].join('\n');

describe('a streaming reply', () => {
  it('never shows raw markup and never reshapes what is above', async () => {
    const root = mount(<Markdown text="" streaming onOpen={() => {}} />);
    let before: Element[] = [];
    let heading: Element | null = null;
    for (let end = 1; end <= REPLY.length; end++) {
      const frame = REPLY.slice(0, end);
      mount(<Markdown text={frame} streaming onOpen={() => {}} />, root);
      // Let the lesson library arrive, as it does mid-reply.
      if (frame.endsWith('(lesson:fourier)')) await act(async () => {});
      const context = `frame ${end}: ${JSON.stringify(frame.slice(-40))}`;

      expect(prose(root), context).not.toMatch(RAW);
      for (const math of root.querySelectorAll('.dkx-math')) expect(math.textContent, context).not.toMatch(/[$\\]/);

      const blocks = [...root.firstElementChild!.children];
      // Everything but the block being written keeps its element.
      for (const [i, node] of before.slice(0, -1).entries()) expect(blocks[i], context).toBe(node);
      before = blocks;
      heading ??= root.querySelector('h3');
      if (heading) expect(root.querySelector('h3'), context).toBe(heading);

    }
    expect(root.querySelectorAll('[role="tab"]')).toHaveLength(2);
    expect(root.querySelector('button.md-link')!.textContent).toBe('Fourier series');
    // Finishing the reply changes nothing that is on screen.
    const shown = root.textContent;
    mount(<Markdown text={REPLY} onOpen={() => {}} />, root);
    expect(root.textContent).toBe(shown);
  });

  it('survives a percent-encoded link arriving a character at a time', async () => {
    const reply = '[Fourier series](lesson:fourier), [Café](https://example.org/Caf%C3%A9) and [waves](lesson:Fourier%20series) at 100%.';
    const root = mount(<Markdown text="" streaming onOpen={() => {}} />);
    for (let end = 1; end <= reply.length; end++) {
      mount(<Markdown text={reply.slice(0, end)} streaming onOpen={() => {}} />, root);
      await act(async () => {});
    }
    expect([...root.querySelectorAll('button.md-link')].map((b) => b.textContent)).toEqual(['Fourier series', 'waves']);
    // A finished reply may carry a stray `%` too.
    expect(() => mount(<Markdown text="[half](Caf%C)" onOpen={() => {}} />, root)).not.toThrow();
  });

  it('repairs a formatted form title or tab name while it is the last thing written', () => {
    const reply = [
      '> [!NOTE] **Important** rule',
      '',
      '> [!STEPS] Derive $v = f\\lambda$',
      '',
      '> [!TABS] *Two* views',
      '> ### **Intuitive**',
      '> a',
      '> ### `Formal`',
      '',
      '> [!SOURCES] **Reading**',
      '',
      '> [!PROS] **Fast**',
    ].join('\n');
    const root = mount(<Markdown text="" streaming />);
    for (let end = 1; end <= reply.length; end++) {
      mount(<Markdown text={reply.slice(0, end)} streaming />, root);
      expect(prose(root), `frame ${end}`).not.toMatch(RAW);
      // Nor is a heading ever drawn with no words in it.
      for (const name of root.querySelectorAll('.md-callout-label, .md-form-title, .md-sources-label, h4, [role="tab"]')) {
        expect(name.textContent, `frame ${end}`).not.toBe('');
      }
    }
    expect([...root.querySelectorAll('strong')].map((e) => e.textContent)).toEqual(['Important', 'Intuitive', 'Reading', 'Fast']);
  });

  // Blocks are reused between frames, which must never show in what is drawn.
  it('draws frame after frame what it would draw from scratch', () => {
    const shape = (el: Element) => el.innerHTML.replace(/(id|aria-controls|aria-labelledby)="[^"]*"/g, '$1');
    const root = mount(<Markdown text="" streaming />);
    for (let end = 1; end <= REPLY.length; end++) {
      mount(<Markdown text={REPLY.slice(0, end)} streaming />, root);
      if (end % 9 === 0 || end === REPLY.length) expect(shape(root), `frame ${end}`).toBe(shape(mount(<Markdown text={REPLY.slice(0, end)} streaming />)));
    }
  });

  it('is repaired in the chat while it arrives, and left exactly as written once it stops', () => {
    const chat = (status: string) => {
      const turn = { status, text: 'The **key idea', thinking: '', error: null, tools: [] };
      const props = { messages: [], turn, queued: null, attachments: [], draft: '', conversations: [], setDraft() {} };
      return mount(<ChatPane chat={props as never} aiReady tutorName="Tutor" activeExplainer={null} onOpenExplainer={() => {}} thinking={false} onThinking={() => {}} />);
    };
    expect(chat('streaming').querySelector('.msg-tutor strong')!.textContent).toBe('key idea');
    expect(chat('stopped').querySelector('.msg-tutor .md')!.textContent).toBe('The **key idea');
  });

  it('holds back a half-typed link, fence or formula, and leaves money as money', () => {
    const draw = (text: string) => mount(<Markdown text={text} streaming />);
    expect(prose(draw('Read [the notes](http://exam'))).toBe('Read the notes');
    expect(prose(draw('Area:\n\n$$\n\\pi r^2 \\fr'))).toBe('Area:');
    expect(draw('```js\nlet a = 1;\n``').querySelector('code')!.textContent).toBe('let a = 1;');
    expect(draw('Solve $2x + 1').querySelector('.dkx-math')!.textContent).toBe('2x + 1');
    expect(prose(draw('It costs $5'))).toBe('It costs');
    expect(prose(draw('It costs $5 a'))).toBe('It costs $5 a');
    expect(prose(draw('It costs $5 and $10k total'))).toBe('It costs $5 and $10k total');
    expect(prose(draw('这很**重要'))).toBe('这很重要');
  });
});

describe('math', () => {
  it('keeps money as text and keeps _ and * inside a formula', () => {
    const root = mount(<Markdown text={'Pay $5 and $10. Then $a_1 * b_2 * c$ and *this*.'} />);
    expect(prose(root)).toContain('Pay $5 and $10.');
    expect(root.querySelectorAll('.dkx-math')).toHaveLength(1);
    expect([...root.querySelectorAll('em')].map((e) => e.textContent)).toEqual(['this']);
  });

  it('typesets a finished formula once across frames and remounts', () => {
    typeset.calls.length = 0;
    const text = 'Energy $E_k = mv^2$ is conserved.\n\nSo the next paragraph grows';
    const root = mount(<Markdown text="Energy $E_k = mv^2$" streaming />);
    for (let end = 20; end <= text.length; end++) mount(<Markdown text={text.slice(0, end)} streaming />, root);
    mount(<Markdown text={text} />);
    expect(typeset.calls.filter((source) => source === 'E_k = mv^2')).toHaveLength(1);
    expect(root.querySelector('.dkx-math')!.textContent).toBe('Ek = mv2');
  });
});

describe('reply forms', () => {
  it('draws steps, stats, both sides and a callout with their semantics', () => {
    const root = mount(<Markdown text={REPLY} />);
    expect(root.querySelectorAll('ol.md-steps > li')).toHaveLength(2);
    expect([...root.querySelectorAll('.md-stats dd')].map((d) => d.textContent)).toEqual(['343 m/s', '440 Hz']);
    expect([...root.querySelectorAll('.md-stats dt')].map((d) => d.textContent)).toEqual(['speed of sound', 'Frequency']);
    expect([...root.querySelectorAll('.md-compare > section > h4')].map((h) => h.textContent)).toEqual(['Pros', 'Cons']);
    expect(root.querySelector('[role="note"]')!.getAttribute('aria-label')).toBe('Warning');

    const headed = mount(<Markdown text={'> [!COMPARE]\n> **Mitosis**\n> two cells\n> **Meiosis**\n> four cells'} />);
    expect([...headed.querySelectorAll('.md-compare h4')].map((h) => h.textContent)).toEqual(['Mitosis', 'Meiosis']);
  });

  it('switches tabs by click and arrow keys, each block on its own', () => {
    const tabs = '> [!TABS]\n> ### One\n> first\n> ### Two\n> second';
    const root = mount(<Markdown text={`${tabs}\n\nbetween\n\n${tabs}`} />);
    document.body.append(root);
    const [a, b] = root.querySelectorAll('.md-tabs');
    const open = (block: Element) => [...block.querySelectorAll('[role="tabpanel"]')].filter((p) => !(p as HTMLElement).hidden).map((p) => p.textContent);
    const press = (key: string) => act(() => void document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true })));

    act(() => a!.querySelectorAll<HTMLButtonElement>('[role="tab"]')[1]!.click());
    expect(open(a!)).toEqual(['second']);
    expect(open(b!)).toEqual(['first']);

    b!.querySelector<HTMLButtonElement>('[role="tab"]')!.focus();
    press('ArrowRight');
    expect(open(b!)).toEqual(['second']);
    expect(document.activeElement!.getAttribute('aria-selected')).toBe('true');
    press('ArrowRight');
    expect(open(b!)).toEqual(['first']);
    root.remove();
  });

  it('opens a source chip that names a lesson, else hands it to the caller, else shows it', async () => {
    const onOpen = vi.fn();
    const onSource = vi.fn();
    const sources = '> [!SOURCES]\n> - [Fourier series](lesson:fourier)\n> - Physics notes, p. 12';
    const root = mount(<Markdown text={sources} onOpen={onOpen} onSource={onSource} />);
    await act(async () => {});
    const chips = [...root.querySelectorAll<HTMLButtonElement>('button.md-source')];
    for (const chip of chips) chip.click();
    expect(onOpen).toHaveBeenCalledWith('e7');
    expect(onSource).toHaveBeenCalledWith({ label: 'Physics notes, p. 12', href: undefined });
    expect(mount(<Markdown text={sources} />).querySelectorAll('button')).toHaveLength(0);
  });

  it('turns model markup and script links into text in every form', async () => {
    const attack = '<script>alert(1)</script> <img src=x onerror=alert(1)> [go](javascript:alert)';
    const onSource = vi.fn();
    const forms = ['', '[!NOTE]', '[!STEPS]', '[!TABS]\n> ### T', '[!STATS]', '[!PROS]', '[!SOURCES]'];
    const root = mount(
      <Markdown text={[attack, ...forms.map((f) => (f ? `> ${f}\n> - ${attack}` : `- ${attack}`))].join('\n\n')} onOpen={() => {}} onSource={onSource} />,
    );
    await act(async () => {});
    expect(root.querySelector('script, img, a, iframe, [onerror], [href], [src], [title^="javascript"]')).toBeNull();
    expect(root.textContent).toContain('<script>alert(1)</script>');
    root.querySelector<HTMLButtonElement>('button.md-source')!.click();
    expect(onSource.mock.calls[0]![0].href).toBeUndefined();
  });
});
