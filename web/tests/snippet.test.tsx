// @vitest-environment jsdom
// Search snippets are raw text from lessons, chats and uploaded files.
import { render } from 'preact';
import { describe, expect, it } from 'vitest';
import { Snippet } from '../src/lib/snippet';

describe('search snippet', () => {
  it('highlights <mark> and shows every other tag as text', () => {
    const hostile =
      '<script>alert(1)</script> <img src=x onerror=alert(2)> a <mark>wave</mark> <mark onclick="x()">no</mark>';
    const root = document.createElement('div');
    render(<Snippet text={hostile} />, root);

    expect(root.querySelectorAll('*')).toHaveLength(1);
    expect(root.querySelector('mark')!.textContent).toBe('wave');
    expect(root.textContent).toContain('<script>alert(1)</script> <img src=x onerror=alert(2)>');
    expect(root.textContent).toContain('<mark onclick="x()">no');
  });
});
