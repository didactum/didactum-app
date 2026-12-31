#!/usr/bin/env node
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { generatedBrandTs, parseBrandToml, productConfig, PROFILES } from './brand-config.mjs';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '..');

function parseArgs(argv) {
  const opts = {
    slug: null,
    display: null,
    env: null,
    reverseDns: null,
    domainInvalid: null,
    cleanHistory: false,
    skipBuild: false,
    release: false,
    profile: null,
    dryRun: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--slug') opts.slug = argv[++i];
    else if (a === '--display') opts.display = argv[++i];
    else if (a === '--env') opts.env = argv[++i];
    else if (a === '--reverse-dns') opts.reverseDns = argv[++i];
    else if (a === '--domain-invalid') opts.domainInvalid = argv[++i];
    else if (a === '--clean-history') opts.cleanHistory = true;
    else if (a === '--skip-build') opts.skipBuild = true;
    else if (a === '--release') opts.release = true;
    else if (a === '--profile') opts.profile = argv[++i];
    else if (a === '--dry-run') opts.dryRun = true;
    else throw new Error(`Unknown argument: ${a}`);
  }
  if (!opts.slug || !/^[a-z][a-z0-9-]{1,31}$/.test(opts.slug)) {
    throw new Error('--slug is required and must match ^[a-z][a-z0-9-]{1,31}$');
  }
  if (opts.profile !== null && !PROFILES[opts.profile]) {
    throw new Error(`--profile must be one of ${Object.keys(PROFILES).join(', ')}`);
  }
  opts.display ??= opts.slug[0].toUpperCase() + opts.slug.slice(1);
  opts.env ??= opts.slug.toUpperCase().replace(/-/g, '_');
  opts.reverseDns ??= `dev.${opts.slug}`;
  opts.domainInvalid ??= `${opts.slug}.invalid`;
  return opts;
}

function readOldSlug() {
  const raw = readFileSync(join(ROOT, 'brand.toml'), 'utf8');
  const m = raw.match(/slug\s*=\s*"([^"]+)"/);
  return m ? m[1] : null;
}

function updateJsonName(path, newName) {
  if (!existsSync(path)) return;
  const obj = JSON.parse(readFileSync(path, 'utf8'));
  obj.name = newName;
  if (obj.packages && obj.packages['']) {
    obj.packages[''].name = newName;
  }
  writeFileSync(path, JSON.stringify(obj, null, 2) + '\n', 'utf8');
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const oldSlug = readOldSlug();
  if (!oldSlug) throw new Error('Could not read current slug from brand.toml');

  // 1. Update brand.toml, keeping the keys that are not names (colours and so on)
  const brandPath = join(ROOT, 'brand.toml');
  const values = {
    slug: opts.slug,
    display: opts.display,
    env_prefix: opts.env,
    reverse_dns: opts.reverseDns,
    domain_invalid: opts.domainInvalid,
  };
  let brandToml = readFileSync(brandPath, 'utf8').replace(
    /^(slug|display|env_prefix|reverse_dns|domain_invalid)\s*=.*$/gm,
    (_, key) => `${key} = "${values[key]}"`,
  );
  if (opts.profile) {
    const preset = PROFILES[opts.profile];
    brandToml = brandToml
      .replace(/^profile\s*=.*$/m, `profile = "${opts.profile}"`)
      .replace(/^modes\s*=.*$/m, `modes = [${preset.modes.map((m) => `"${m}"`).join(', ')}]`)
      .replace(/^default_mode\s*=.*$/m, `default_mode = "${preset.default_mode}"`)
      .replace(/^tagline\s*=.*$/m, `tagline = "${preset.tagline}"`);
  }
  // Refuses a table that cannot build before anything is written.
  const parsed = parseBrandToml(brandToml);
  const config = { brand: parsed.brand, product: productConfig(parsed.product) };
  if (opts.dryRun) {
    console.log(`[pivot-brand] dry run, nothing written\n${brandToml}\n${generatedBrandTs(config)}`);
    return;
  }
  writeFileSync(brandPath, brandToml, 'utf8');

  // 2. Update [[bin]] name in crates/cli/Cargo.toml, if there is a CLI crate
  const cliCargoPath = join(ROOT, 'crates', 'cli', 'Cargo.toml');
  if (existsSync(cliCargoPath)) {
    const cliCargo = readFileSync(cliCargoPath, 'utf8').replace(
      /(\[\[bin\]\]\s*\nname\s*=\s*")[^"]+(")/,
      `$1${opts.slug}$2`,
    );
    writeFileSync(cliCargoPath, cliCargo, 'utf8');
  }

  // 3. Update package.json and package-lock.json names
  updateJsonName(join(ROOT, 'package.json'), opts.slug);
  updateJsonName(join(ROOT, 'package-lock.json'), opts.slug);
  updateJsonName(join(ROOT, 'runtime', 'package.json'), `${opts.slug}-runtime`);
  updateJsonName(join(ROOT, 'runtime', 'package-lock.json'), `${opts.slug}-runtime`);
  updateJsonName(join(ROOT, 'web', 'package.json'), `${opts.slug}-web`);
  updateJsonName(join(ROOT, 'web', 'package-lock.json'), `${opts.slug}-web`);

  // 4. Regenerate schema, TS bindings, and assets
  execFileSync('node', [join(ROOT, 'scripts', 'build-assets.mjs')], {
    cwd: ROOT,
    stdio: 'inherit',
  });

  // 5. Refresh Cargo.lock and optionally build binary
  let binaryPath = null;
  if (!opts.skipBuild) {
    const cargoArgs = opts.release ? ['build', '--release'] : ['build'];
    const env = { ...process.env };
    if (opts.release) {
      env.BRAND_REQUIRE_ASSETS = '1';
    } else if (!existsSync(join(ROOT, 'assets', 'runtime.js'))) {
      env.BRAND_ALLOW_MISSING_ASSETS = '1';
    }
    execFileSync('cargo', cargoArgs, { cwd: ROOT, stdio: 'inherit', env });
    binaryPath = join(ROOT, 'target', opts.release ? 'release' : 'debug', opts.slug);
  }

  // 6. Run hygiene check banning BOTH upstream traces AND oldSlug
  const hygieneArgs = [join(ROOT, 'scripts', 'check-hygiene.mjs')];
  if (oldSlug !== opts.slug) {
    hygieneArgs.push('--forbid-brand', oldSlug);
  }
  if (binaryPath && existsSync(binaryPath)) {
    hygieneArgs.push('--binary', binaryPath);
  }
  execFileSync('node', hygieneArgs, { cwd: ROOT, stdio: 'inherit' });

  // 7. Optional --clean-history (orphan fresh initial commit with zero git log of old brand)
  if (opts.cleanHistory) {
    execFileSync('git', ['checkout', '--orphan', 'brand-pivot-clean'], { cwd: ROOT, stdio: 'inherit' });
    execFileSync('git', ['add', '-A'], { cwd: ROOT, stdio: 'inherit' });
    execFileSync(
      'git',
      ['commit', '-m', `Initialize ${opts.display} workspace`],
      { cwd: ROOT, stdio: 'inherit' },
    );
    execFileSync('git', ['branch', '-M', 'brand-pivot-clean', 'main'], { cwd: ROOT, stdio: 'inherit' });
    execFileSync('git', ['gc', '--prune=now', '--aggressive'], { cwd: ROOT, stdio: 'inherit' });
  }

  console.log(`[pivot-brand] pivoted '${oldSlug}' -> '${opts.slug}' cleanly`);
}

main();
