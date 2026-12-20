import { describe, expect, it } from 'vitest';
// @ts-expect-error no Node typings in this package; vitest runs on Node
import { readFileSync } from 'node:fs';

// Vitest hands back an empty string for `?raw` stylesheets, so read them from disk.
const css = (name: string) => readFileSync(new URL(`../src/styles/${name}`, import.meta.url), 'utf8');
const [tokensCss, shellCss, viewsCss] = ['tokens.css', 'shell.css', 'views.css'].map(css);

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

  it('keeps card and dialog radii on skin tokens', () => {
    const SELECTORS = ['.msg-user > p', '.composer', '.drop-veil', '.cast-send-live-card', '.cast-sight-card', '.cast-voice-strip', '.queued-chip', '.palette', '.panel-dialog'];
    const esc = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const targetRes = SELECTORS.map((s) => new RegExp(`(?:^|[\\s>])${esc(s)}(?:[.:\\[#][^,\\s{]*)*$`));
    const selectorMatches = (raw: string) =>
      raw
        .split(',')
        .map((x) => x.trim())
        .some((part) => targetRes.some((re) => re.test(part)));
    const bypass: string[] = [];
    for (const [file, text] of STYLESHEETS) {
      const stripped = text.replace(/\/\*[\s\S]*?\*\//g, '');
      for (const [, selector, body] of stripped.matchAll(/(^[^{}\n@][^{}]*)\{([^{}]*)\}/gm)) {
        if (!selectorMatches(selector)) continue;
        for (const m of body.matchAll(/border(?:-(?:top|bottom)-(?:left|right))?-radius\s*:\s*([^;}\n]+)/g)) {
          const radius = m[1].trim();
          const cleaned = radius.replace(/\b4px\b/g, '');
          if (/\d+(?:\.\d+)?(?:px|rem|em|vh|vw|%|ch|ex|pt)\b/.test(cleaned)) {
            bypass.push(`${file}: ${selector.trim()} ${m[0].trim()}`);
          }
        }
      }
    }
    expect(bypass).toEqual([]);
  });
});
