// @vitest-environment node
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { gzipSync } from 'node:zlib';
import { describe, expect, it } from 'vitest';

describe('built assets', () => {
  const runtimeDir = resolve(__dirname, '..');
  const read = (name: string) => readFileSync(resolve(runtimeDir, '..', 'assets', name));
  const buildAll = () => {
    execFileSync('node', ['build.mjs'], { cwd: runtimeDir });
    return ['runtime.js', 'kit.js', 'kit.css'].map(read);
  };

  it('are reproducible and within their gzip budgets', () => {
    const first = buildAll();
    const second = buildAll();
    expect(second).toEqual(first);

    const [runtime, kit, css] = first.map((bytes) => gzipSync(bytes, { level: 9 }).length);
    console.log(`[assets] gzip bytes: runtime=${runtime} kit.js=${kit} kit.css=${css}`);
    expect(runtime).toBeLessThanOrEqual(15 * 1024);
    // Align with kit.test.ts CORE_GZIP_BUDGET_BYTES (26 KiB covers 6 studio skins + live stage/highlight-to-ask + zlib variance).
    expect(runtime + kit + css).toBeLessThanOrEqual(26 * 1024);
  });
});
