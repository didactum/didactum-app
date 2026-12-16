import { describe, expect, it } from 'vitest';
import shellCss from '../src/styles/shell.css?raw';
import tokensCss from '../src/styles/tokens.css?raw';
import viewsCss from '../src/styles/views.css?raw';

// Custom properties set dynamically via inline element styles in TSX.
const RUNTIME_BOUND_VARS = new Set(['--chat-width', '--efforts']);

const STYLESHEETS: Array<[string, string]> = [
  ['tokens.css', tokensCss],
  ['shell.css', shellCss],
  ['views.css', viewsCss],
];

describe('CSS custom property integrity', () => {
  it('defines every non-fallback var(--*) referenced across web stylesheets (prevents transparent popovers)', () => {
    const defined = new Set<string>();
    for (const [, text] of STYLESHEETS) {
      for (const match of text.matchAll(/(--[a-zA-Z0-9_-]+)\s*:/g)) {
        defined.add(match[1]);
      }
    }

    const undefinedRefs: string[] = [];
    for (const [file, text] of STYLESHEETS) {
      for (const match of text.matchAll(/var\(\s*(--[a-zA-Z0-9_-]+)\s*([,)])/g)) {
        const name = match[1];
        const hasFallback = match[2] === ',';
        if (!hasFallback && !defined.has(name) && !RUNTIME_BOUND_VARS.has(name)) {
          undefinedRefs.push(`${file}: ${name}`);
        }
      }
    }

    expect(undefinedRefs).toEqual([]);
  });
});
