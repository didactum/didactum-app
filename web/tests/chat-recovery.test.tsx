// @vitest-environment jsdom
// What a learner sees when a build fails, and when the tutor writes LaTeX.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { describe, expect, it, vi } from 'vitest';
import { ChatPane } from '../src/components/ChatPane';
import { Markdown } from '../src/lib/markdown';

const mount = (node: preact.ComponentChild) => {
  const root = document.createElement('div');
  act(() => render(node, root));
  return root;
};

const reply = (toolCalls: unknown[]) => ({
  messages: [{ id: 'm', conversationId: 'c', role: 'assistant', content: '', reasoning: null, toolCalls, attachments: [], createdAt: 0 }],
  attachments: [],
  draft: '',
  retry: vi.fn(),
});

const failed = { id: 'a', name: 'create_explainer', ok: false, explainerId: null, summary: 'Tool error: expected `,` at line 9 column 13360' };

const pane = (chat: ReturnType<typeof reply>) =>
  mount(<ChatPane chat={chat as never} aiReady tutorName="Tutor" activeExplainer={null} onOpenExplainer={() => {}} thinking={false} onThinking={() => {}} />);

describe('failed builds', () => {
  it('offers a retry and shows none of the parser error', () => {
    const chat = reply([failed]);
    const root = pane(chat);
    expect(root.querySelector('[role="alert"] p')!.textContent).toBe('That lesson didn’t load.');
    expect(root.innerHTML).not.toMatch(/column|Tool error|create_explainer/);
    root.querySelector<HTMLButtonElement>('[role="alert"] button')!.click();
    expect(chat.retry).toHaveBeenCalled();
  });

  it('says nothing about a failure a later call made good', () => {
    const root = pane(reply([failed, { ...failed, id: 'b', ok: true, summary: 'Created' }]));
    expect(root.querySelector('[role="alert"]')).toBeNull();
  });
});

describe('chat math', () => {
  it('typesets delimited, display and bare LaTeX and leaves code and money alone', () => {
    const root = mount(
      <Markdown
        text={[
          'Solve A\\mathbf{x} = \\mathbf{0} for \\(x_1 \\to \\text{free}\\).',
          '',
          '$$',
          '\\begin{bmatrix} 1 & 2 \\\\ 0 & 0 \\end{bmatrix}',
          '$$',
          '',
          'It costs $5 and $10. Run `\\to` in C:\\temp.',
        ].join('\n')}
      />,
    );
    expect(root.querySelectorAll('.dk-math')).toHaveLength(3);
    expect(root.querySelectorAll('.md-math .dk-row')).toHaveLength(2);
    expect(root.textContent).toContain('It costs $5 and $10.');
    expect(root.textContent).toContain('C:\\temp');
    expect(root.querySelector('code')!.textContent).toBe('\\to');
    expect(root.textContent!.replace('\\to in', '')).not.toMatch(/\\(mathbf|text|to|begin)\b/);
  });
});
