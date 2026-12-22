import { build } from 'esbuild';
import { mkdirSync, rmSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const outdir = resolve(here, '..', 'assets');

mkdirSync(outdir, { recursive: true });

for (const [entry, name] of [
  ['index.ts', 'runtime.js'],
  ['kit.ts', 'kit.js'],
  ['solve.ts', 'solve.js'],
  ['labs.ts', 'labs.js'],
  ['ask.ts', 'ask.js'],
  ['stage.ts', 'stage.js'],
  ['kit.css', 'kit.css'],
  ['stage.css', 'stage.css'],
]) {
  await build({
    entryPoints: [resolve(here, 'src', entry)],
    outfile: resolve(outdir, name),
    bundle: true,
    format: name.endsWith('.js') ? 'iife' : undefined,
    target: ['es2020', 'safari16'],
    charset: 'utf8',
    minify: true,
    sourcemap: false,
    logLevel: 'warning',
  });
  rmSync(resolve(outdir, `${name}.map`), { force: true });
}
