#!/usr/bin/env node
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, lstatSync, readdirSync, readFileSync } from 'node:fs';
import { basename, dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gunzipSync } from 'node:zlib';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '..');

// Upstream banned tokens stored base64-encoded so the scanner itself holds zero literal traces.
const UPSTREAM_BANNED_B64 = [
  'aXRjYW4uZG8=',
  'YWFyeWFuLWthcG9vcg==',
  'Y29udmV4LmRldg==',
  'Y29udmV4LWxvY2FsLWJhY2tlbmQ=',
  'Y29udmV4cmVhY3RjbGllbnQ=',
  'Y29udmV4ZXJyb3I=',
  'QGl0Lw==',
  'd2luZG93Lkl0',
  'd2luZG93Ll9fSVRfXw==',
  'eC1pdC1zaXRl',
  'eC1pdC1kb29y',
  'eC1pdC1zaGEyNTY=',
  'eC1pdC1vZmZzZXQ=',
  'eC1pdC10b2tlbg==',
  'eC1pdC1ub25jZQ==',
  'eC1pdC1tYWM=',
  'aXQtYnJpZGdl',
  'ZGV2Lml0',
  'aXRfc2Vzc2lvbl8=',
  'aXQtbWFjaGluZQ==',
  'aXQtYnJvd3Nlcg==',
  'aXQtY29udGVudA==',
  'aXQtc2lnbm91dA==',
  'aXQtdXBsb2Fk',
  'aXQtZG93bmxvYWQ=',
  'aXQtY29udHJvbA==',
  'aXQtcHVzaA==',
  'aXQuaW52YWxpZA==',
  'SVRfSE9NRQ==',
  'SVRfUE9SVA==',
  'SVRfRE9PUl9LRVk=',
  'SVRfSEFSTkVTUw==',
  'SVRfU0VTU0lPTg==',
  'SVRfVEVMRU1FVFJZ',
  'SVRfQkFDS0VORF8=',
  'aXQtc291bmQtcGllY2Vz',
  'aXQtb3V0Ym94',
  'ZGF0YS1pdC1iaW5k',
  'ZGF0YS1pdC1zaG93',
  'ZGF0YS1pdC1mdWxsc2NyZWVu',
  'aXQ6aGVsbG8=',
  'aXQ6cG9ydA==',
  'aXQ6YWN0aW9u',
  'aXQ6c3RvcmU=',
  'aXQ6c3RhdGU=',
  'aXQ6Y2hhbmdlZA==',
  'aXQ6cHJvZ3Jlc3M=',
  'aXQ6ZmF1bHQ=',
  'aXQ6bWVzc2FnZQ==',
  'VEhJUkRfUEFSVFlfTk9USUNFUw==',
  'ZmlzaC1icmlkZ2U=',
  'ZGV2LmZpc2g=',
  'ZmlzaC5pbnZhbGlk',
];

const UPSTREAM_BANNED = UPSTREAM_BANNED_B64.map((b) =>
  Buffer.from(b, 'base64').toString('utf8'),
);

const decode = (list) => list.map((b) => Buffer.from(b, 'base64').toString('utf8'));

// Legacy product names and files that must not come back (encoded for the same reason).
const LEGACY_BANNED = decode([
  'YXJ0ZWV0',
  'dGVldHJh',
  'cGljdHVyZS1jbG9jaw==',
  'c291bmQtd29ya2xldA==',
]);

// Explainers and the app work offline: no CDN may be referenced by anything that ships.
const CDN_BANNED = decode([
  'Y2RuLmpzZGVsaXZyLm5ldA==',
  'dW5wa2cuY29t',
  'Zm9udHMuZ29vZ2xlYXBpcy5jb20=',
]);

// Public-repo leak classes: private networks, personal paths and mail, fleet hosts, secrets.
// Tokens are encoded and regexes assembled at runtime so this file never matches itself.
const esc = (t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
const [USERS_DIR, ...REST] = decode([
  'L1VzZXJzLw==', 'b2Rpbg==', 'dGhvcg==', 'ZnJleWE=',
  'QGdtYWlsLmNvbQ==', 'QGljbG91ZC5jb20=', 'QG1lLmNvbQ==', 'QHlhaG9vLmNvbQ==',
  'Z2hwXw==', 'Z2l0aHViX3BhdF8=', 'QUtJQQ==', 'c2stYW50LQ==', 'c2stcHJvai0=', 'UFJJVkFURSBLRVk=',
]);
const HOSTS = REST.slice(0, 3);
const [GMAIL, ICLOUD, ME, YAHOO, GHP, GHPAT, AKIA, SKANT, SKPROJ, PRIVKEY] = REST.slice(3);
const OCTET = '(?:25[0-5]|2[0-4]\\d|1\\d\\d|[1-9]?\\d)';
const LEAK_RULES = [
  // RFC 1918 + CGNAT. Loopback, 0.0.0.0 and localhost are not in these ranges, so they pass.
  ['private IP', new RegExp(
    `(?<![\\d.])(?:10\\.${OCTET}\\.${OCTET}\\.${OCTET}|192\\.168\\.${OCTET}\\.${OCTET}` +
      `|172\\.(?:1[6-9]|2\\d|3[01])\\.${OCTET}\\.${OCTET}` +
      `|100\\.(?:6[4-9]|[7-9]\\d|1[01]\\d|12[0-7])\\.${OCTET}\\.${OCTET})(?![\\d]|\\.\\d)`)],
  ['personal path', new RegExp(`${esc(USERS_DIR)}[A-Za-z0-9._-]+`)],
  ['internal hostname', new RegExp(`\\b(?:${HOSTS.join('|')})\\b`, 'i')],
  ['personal email', new RegExp(`[A-Za-z0-9._%+-]+(?:${[GMAIL, ICLOUD, ME, YAHOO].map(esc).join('|')})\\b`, 'i')],
  ['secret', new RegExp(
    `${GHP}[A-Za-z0-9]{20,}|${GHPAT}[A-Za-z0-9_]{20,}|${AKIA}[0-9A-Z]{16}` +
      `|${esc(SKANT)}[A-Za-z0-9_-]{10,}|${esc(SKPROJ)}[A-Za-z0-9_-]{10,}` +
      `|BEGIN (?:OPENSSH |RSA |EC )?${PRIVKEY}`)],
];

function scanLeaks(label, text) {
  const findings = [];
  const lines = text.split(/\r?\n/);
  for (let i = 0; i < lines.length; i++) {
    for (const [kind, re] of LEAK_RULES) {
      const m = re.exec(lines[i]);
      if (m) findings.push(`${label}:${i + 1} ${kind} '${m[0]}'`);
    }
  }
  return findings;
}

/**
 * Every commit reachable from HEAD (this branch/PR/tag). Scanning `--all` pulls in unrelated
 * unmerged remote PR branches fetched by `actions/checkout` (`fetch-depth: 0`), letting one bad
 * feature branch poison `main` and every sibling PR.
 */
function scanHistory(scanAll) {
  let log;
  try {
    log = execFileSync(
      'git',
      ['log', 'HEAD', '-p', '--no-color', '--no-ext-diff',
        '--format=@@commit %H%n%an <%ae>%n%cn <%ce>%n%B'],
      { cwd: ROOT, encoding: 'utf8', maxBuffer: 1 << 30, stdio: ['ignore', 'pipe', 'ignore'] },
    );
  } catch {
    return { commits: 0, violations: [] }; // not a git checkout (e.g. a source tarball)
  }
  const violations = [];
  let commits = 0;
  for (const chunk of log.split(/^@@commit /m).slice(1)) {
    commits++;
    const sha = chunk.slice(0, 12);
    const kept = chunk
      .split('\n')
      .filter((l) => !/^(diff --git|index |--- |\+\+\+ |@@ |-|Binary files )/.test(l))
      .map((l) => (l.startsWith('+') ? l.slice(1) : l))
      .join('\n');
    const label = `history(${sha})`;
    scanAll(label, kept, violations);
  }
  return { commits, violations };
}

const SKIP_DIRS = new Set(['.git', 'target', 'node_modules', '.pasture', 'gen']);

/** The part of a file that can ship. Tests may name a CDN to prove it gets stripped. */
function shippedText(relPath, text) {
  if (/(^|\/)tests?\/|\.test\.[tj]sx?$/.test(relPath)) return '';
  return relPath.endsWith('.rs') ? text.split('#[cfg(test)]')[0] : text;
}

function isBinaryExt(relPath) {
  return /\.(png|jpg|jpeg|gif|webp|avif|ico|woff|woff2|ttf|gz|wasm|sqlite|db)$/i.test(relPath);
}

function walkRepo(dir, files = []) {
  for (const name of readdirSync(dir).sort()) {
    if (SKIP_DIRS.has(name)) continue;
    const full = join(dir, name);
    // Never follow links: a linked node_modules would lead outside the workspace.
    const st = lstatSync(full);
    if (st.isDirectory()) {
      walkRepo(full, files);
    } else if (st.isFile()) {
      files.push(full);
    }
  }
  return files;
}

function extractPrintableStrings(buf, minLen = 4) {
  const chunks = [];
  let start = -1;
  for (let i = 0; i < buf.length; i++) {
    const b = buf[i];
    const ok = (b >= 0x20 && b <= 0x7e) || b === 0x09;
    if (ok) {
      if (start === -1) start = i;
    } else if (start !== -1) {
      if (i - start >= minLen) {
        chunks.push(buf.subarray(start, i).toString('latin1'));
      }
      start = -1;
    }
  }
  if (start !== -1 && buf.length - start >= minLen) {
    chunks.push(buf.subarray(start).toString('latin1'));
  }
  return chunks.join('\n');
}

/** With `wholeStart`, a hit must not continue a word, so a short token cannot fire mid-word. */
function scanText(label, text, patterns, { wholeStart = false } = {}) {
  const findings = [];
  const lines = text.split(/\r?\n/);
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const hay = line.toLowerCase();
    for (const pat of patterns) {
      const needle = pat.toLowerCase();
      let at = hay.indexOf(needle);
      while (
        wholeStart &&
        at !== -1 &&
        ((at > 0 && (needle.startsWith('@') ? /[a-z0-9_@]/ : /[a-z0-9]/).test(hay[at - 1])) ||
          (needle.endsWith('/') && !/[a-z0-9]/.test(line[at + needle.length] ?? '')))
      ) {
        at = hay.indexOf(needle, at + 1);
      }
      if (at !== -1) {
        findings.push(`${label}:${i + 1} matched banned token '${pat}'`);
      }
    }
  }
  return findings;
}

const BUILT_OUTPUT_DIRS = ['assets', join('web', 'dist')];

function listRepoFiles(root) {
  try {
    // Tracked files plus newly staged files in the index, plus gitignored built bundles
    // (`assets/`, `web/dist/`) that ship in releases; ignores untracked scratch files elsewhere.
    const out = execFileSync('git', ['ls-files', '-z'], {
      cwd: root,
      encoding: 'utf8',
      maxBuffer: 1 << 26,
      stdio: ['ignore', 'pipe', 'ignore'],
    });
    const seen = new Set();
    const files = [];
    const add = (full) => {
      if (seen.has(full)) return;
      if (!existsSync(full) || !lstatSync(full).isFile()) return;
      seen.add(full);
      files.push(full);
    };
    for (const rel of out.split('\0')) {
      if (rel) add(join(root, rel));
    }
    for (const sub of BUILT_OUTPUT_DIRS) {
      const dir = join(root, sub);
      if (existsSync(dir) && lstatSync(dir).isDirectory()) {
        for (const full of walkRepo(dir)) add(full);
      }
    }
    return files;
  } catch {
    return walkRepo(root); // not a git checkout (e.g. a source tarball)
  }
}

function main() {
  const argv = process.argv.slice(2);
  let binaryPath = null;
  const forbidBrands = [];
  const noHistory = argv.includes('--no-history');

  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--binary' && argv[i + 1]) {
      binaryPath = resolve(argv[++i]);
    } else if (argv[i] === '--forbid-brand' && argv[i + 1]) {
      forbidBrands.push(argv[++i]);
    }
  }

  const files = listRepoFiles(ROOT);
  const violations = [];

  if (files.length === 0) {
    console.error('[hygiene] ERROR: scanned 0 files');
    process.exit(1);
  }

  const scanAll = (label, text, into = violations) => {
    into.push(...scanText(label, text, UPSTREAM_BANNED, { wholeStart: true }));
    into.push(...scanText(label, text, LEGACY_BANNED));
    into.push(...scanText(label, text, forbidBrands));
    into.push(...scanLeaks(label, text));
  };

  for (const full of files) {
    const rel = relative(ROOT, full).replace(/\\/g, '/');

    // Ban source maps anywhere in assets/
    if (rel.startsWith('assets/') && rel.endsWith('.map')) {
      violations.push(`${rel}: source map forbidden in assets/`);
    }

    // Decompress & scan pre-gzipped embedded assets under assets/ so compressed bundles cannot hide leaks
    if (rel.startsWith('assets/') && rel.endsWith('.gz')) {
      const gunzipped = gunzipSync(readFileSync(full)).toString('utf8');
      scanAll(`${rel}[gunzip]`, gunzipped);
      violations.push(...scanText(`${rel}[gunzip]`, gunzipped, CDN_BANNED));
      continue;
    }

    if (isBinaryExt(rel)) continue;
    const text = readFileSync(full, 'utf8');
    scanAll(rel, text);
    violations.push(...scanText(rel, shippedText(rel, text), CDN_BANNED));

    // Anti-hollow checks in production Rust sources
    if (/^crates\/[^/]+\/src\/.+\.rs$/.test(rel)) {
      if (text.includes('#![allow(dead_code)]')) {
        violations.push(`${rel}: #![allow(dead_code)] forbidden in production crate`);
      }
    }
  }

  // Optional compiled binary scan
  if (binaryPath) {
    if (!existsSync(binaryPath)) {
      violations.push(`binary not found: ${binaryPath}`);
    } else {
      const binBuf = readFileSync(binaryPath);
      let binStrings = extractPrintableStrings(binBuf, 4);
      // `didactum-airplay-bridge` links LGPL `shairplay`, which embeds the well-known public
      // AirPort Express RAOP protocol key (`airport.key`). Mask only that exact public key's
      // PEM header line when followed by its SHA-256-verified first body line, keeping secret
      // detection active for every other key and every other binary.
      const binName = basename(binaryPath);
      if (binName === 'didactum-airplay-bridge' || binName === 'didactum-airplay-bridge.exe') {
        const AIRPORT_KEY_LINE1_SHA256 =
          'f646355041b224656ee92032d74a27acae50c1a1e369d7e461ed0d0625bf6d2d';
        const pemHeaderRe = new RegExp(`-----BEGIN RSA ${esc(PRIVKEY)}-----`, 'g');
        const lines = binStrings.split('\n');
        for (let i = 0; i + 1 < lines.length; i++) {
          if (
            createHash('sha256').update(lines[i + 1]).digest('hex') === AIRPORT_KEY_LINE1_SHA256
          ) {
            lines[i] = lines[i].replace(pemHeaderRe, '');
          }
        }
        binStrings = lines.join('\n');
      }
      scanAll(`binary(${binaryPath})`, binStrings);
    }
  }

  const history = noHistory ? { commits: 0, violations: [] } : scanHistory(scanAll);
  violations.push(...history.violations);

  if (violations.length > 0) {
    console.error(`[hygiene] FAILED (${violations.length} violation(s)):`);
    for (const v of violations.slice(0, 50)) {
      console.error(`  - ${v}`);
    }
    if (violations.length > 50) {
      console.error(`  ... and ${violations.length - 50} more`);
    }
    process.exit(1);
  }

  console.log(
    `[hygiene] PASS: scanned ${files.length} files, ${history.commits} commits${
      forbidBrands.length ? `, forbidden=[${forbidBrands.join(',')}]` : ''
    }${binaryPath ? ', binary=clean' : ''}`,
  );
}

main();
