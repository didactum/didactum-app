import { readdirSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

const STYLES_DIR = resolve(__dirname, '../src/styles');
// Custom properties set dynamically via inline element styles in TSX.
const RUNTIME_BOUND_VARS = new Set(['--chat-width', '--efforts']);

describe('CSS custom property integrity', () => {
  it('defines every non-fallback var(--*) referenced across web stylesheets (prevents transparent popovers)', () => {
    const files = readdirSync(STYLES_DIR).filter((f) => f.endsWith('.css')).sort();
    const defined = new Set<string>();
    const sources = files.map((file) => {
      const text = readFileSync(join(STYLES_DIR, file), 'utf8');
      for (const match of text.matchAll(/(--[a-zA-Z0-9_-]+)\s*:/g)) {
        defined.add(match[1]);
      }
      return { file, text };
    });

    const undefinedRefs: string[] = [];
    for (const { file, text } of sources) {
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
