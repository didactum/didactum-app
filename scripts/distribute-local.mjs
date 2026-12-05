#!/usr/bin/env node
/**
 * Build Didactum's distribution folder and hand it out: over the LAN (zero-quarantine curl
 * rail), via AirDrop DMG, or as a folder a classroom copies to a USB stick or file share.
 *
 * Every mode first produces the same trio, which is also what the in-app updater reads:
 *   Didactum.app.tar.gz      the ad-hoc (or Developer ID) signed app
 *   Didactum-Installer.dmg   drag-to-Applications image with install notes
 *   latest.json              version, build SHA and SHA-256 of both
 * Zero external dependencies (Node ESM built-ins + macOS CLI tools).
 */
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import {
  chmodSync,
  createReadStream,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { createServer } from 'node:http';
import { networkInterfaces, tmpdir } from 'node:os';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const DIST_DIR = join(ROOT, 'dist');
const ARCHIVE_NAME = 'Didactum.app.tar.gz';
const DMG_NAME = 'Didactum-Installer.dmg';
const MANIFEST_NAME = 'latest.json';
const DEFAULT_PORT = 8765;
const APP_NAME = 'Didactum.app';
const APP_CANDIDATES = [
  join(ROOT, 'target', 'release', 'bundle', 'macos', APP_NAME),
  join(ROOT, 'src-tauri', 'target', 'release', 'bundle', 'macos', APP_NAME),
];

function usage() {
  return `Usage: node scripts/distribute-local.mjs [--dist | --serve | --airdrop] [options]

Modes (each builds the distribution folder first):
  --dist                  Build/sign and write ${ARCHIVE_NAME}, ${DMG_NAME} and
                          ${MANIFEST_NAME} to dist/ (point Didactum's update source at it)
  --serve                 ...then serve it, plus a zero-quarantine curl installer,
                          over the local network
  --airdrop               ...then name the DMG to AirDrop
  --help, -h              Show this help text

Options:
  --out <dir>             Write the distribution folder here instead of dist/
  --notes <text>          Release notes shown in the app's update banner
  --skip-build            Reuse existing target/release/bundle/macos/Didactum.app
  --sign-adhoc            Bottom-up ad-hoc codesign (default: true; disable with --no-sign-adhoc)
  --developer-id <id>     Sign with a Developer ID identity (hardened runtime + timestamp)
  --port <port>           HTTP port for --serve (default: ${DEFAULT_PORT})
  --serve-models <dir>    Also serve local MLX model files at /models/<file> for classroom sync

Examples:
  node scripts/distribute-local.mjs --dist --out /Volumes/Classroom/didactum --notes "Faster quizzes"
  node scripts/distribute-local.mjs --serve
  node scripts/distribute-local.mjs --skip-build --serve --port 8765 --serve-models ~/models
  node scripts/distribute-local.mjs --airdrop
`;
}

function parseArgs(argv) {
  const opts = {
    dist: false,
    serve: false,
    airdrop: false,
    out: DIST_DIR,
    notes: '',
    skipBuild: false,
    signAdhoc: true,
    developerId: null,
    port: DEFAULT_PORT,
    serveModels: null,
    help: false,
  };

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--help' || arg === '-h') {
      opts.help = true;
    } else if (arg === '--dist') {
      opts.dist = true;
    } else if (arg === '--out') {
      const dir = argv[++i];
      if (!dir) throw new Error('--out requires a directory path');
      opts.out = resolve(dir);
    } else if (arg.startsWith('--out=')) {
      opts.out = resolve(arg.slice('--out='.length));
    } else if (arg === '--notes') {
      const text = argv[++i];
      if (text === undefined) throw new Error('--notes requires text');
      opts.notes = text;
    } else if (arg.startsWith('--notes=')) {
      opts.notes = arg.slice('--notes='.length);
    } else if (arg === '--serve') {
      opts.serve = true;
    } else if (arg === '--airdrop') {
      opts.airdrop = true;
    } else if (arg === '--skip-build') {
      opts.skipBuild = true;
    } else if (arg === '--sign-adhoc') {
      const next = argv[i + 1];
      if (next === 'true' || next === 'false') {
        opts.signAdhoc = next === 'true';
        i++;
      } else {
        opts.signAdhoc = true;
      }
    } else if (arg === '--no-sign-adhoc' || arg === '--sign-adhoc=false') {
      opts.signAdhoc = false;
    } else if (arg === '--sign-adhoc=true') {
      opts.signAdhoc = true;
    } else if (arg === '--developer-id') {
      const val = argv[++i];
      if (!val) throw new Error('--developer-id requires a signing identity');
      opts.developerId = val;
    } else if (arg.startsWith('--developer-id=')) {
      opts.developerId = arg.slice('--developer-id='.length);
    } else if (arg === '--port') {
      const raw = argv[++i];
      const port = Number(raw);
      if (!Number.isInteger(port) || port < 1 || port > 65535) {
        throw new Error(`Invalid port: ${raw}`);
      }
      opts.port = port;
    } else if (arg.startsWith('--port=')) {
      const port = Number(arg.slice('--port='.length));
      if (!Number.isInteger(port) || port < 1 || port > 65535) {
        throw new Error(`Invalid port: ${arg}`);
      }
      opts.port = port;
    } else if (arg === '--serve-models') {
      const dir = argv[++i];
      if (!dir) throw new Error('--serve-models requires a directory path');
      opts.serveModels = resolve(dir);
    } else if (arg.startsWith('--serve-models=')) {
      opts.serveModels = resolve(arg.slice('--serve-models='.length));
    } else {
      throw new Error(`Unknown option: ${arg}`);
    }
  }
  return opts;
}

function run(cmd, args, extra = {}) {
  execFileSync(cmd, args, { cwd: ROOT, stdio: 'inherit', ...extra });
}

function isMachOBinary(filePath) {
  try {
    const out = execFileSync('file', ['-b', filePath], { encoding: 'utf8' });
    return out.includes('Mach-O');
  } catch {
    return false;
  }
}

function collectSignTargets(contentsDir) {
  const targets = [];
  const bundleExts = ['.framework', '.app', '.xpc', '.appex', '.plugin'];

  function walk(dir) {
    for (const entry of readdirSync(dir)) {
      const full = join(dir, entry);
      const st = lstatSync(full);
      if (st.isSymbolicLink()) continue;
      if (st.isDirectory()) {
        walk(full);
        if (bundleExts.some((ext) => entry.endsWith(ext))) {
          targets.push(full);
        }
      } else if (st.isFile()) {
        const lower = entry.toLowerCase();
        const isDylib = lower.endsWith('.dylib') || lower.endsWith('.so');
        const isExec = (st.mode & 0o111) !== 0;
        if (isDylib || (isExec && isMachOBinary(full))) {
          targets.push(full);
        }
      }
    }
  }

  if (existsSync(contentsDir)) {
    walk(contentsDir);
  }
  // Bottom-up order: deepest nested binaries & inner bundles before enclosing bundles.
  targets.sort((a, b) => b.split(sep).length - a.split(sep).length || b.localeCompare(a));
  return targets;
}

function signAppBundle(appPath, developerId) {
  console.log(`[distribute] Signing ${appPath} (${developerId ? `Developer ID: ${developerId}` : 'ad-hoc bottom-up'})...`);
  try {
    run('xattr', ['-cr', appPath]);
  } catch {
    // Non-fatal if no xattrs exist.
  }

  const signArgs = (target) =>
    developerId
      ? ['--force', '--options', 'runtime', '--timestamp', '--sign', developerId, target]
      : ['--force', '--sign', '-', target];

  const nested = collectSignTargets(join(appPath, 'Contents'));
  for (const target of nested) {
    run('codesign', signArgs(target));
  }
  run('codesign', signArgs(appPath));
  run('codesign', ['--verify', '--verbose=2', appPath]);
}

function buildAppIfNeeded(opts) {
  if (!opts.skipBuild) {
    console.log('[distribute] Building runtime and web assets...');
    run(process.execPath, [join('scripts', 'build-assets.mjs')]);
    console.log('[distribute] Checking hygiene...');
    run(process.execPath, [join('scripts', 'check-hygiene.mjs')]);
    console.log('[distribute] Building macOS app bundle...');
    run('npx', ['tauri', 'build', '--bundles', 'app']);
  }

  const appPath = APP_CANDIDATES.find((candidate) => existsSync(candidate));
  if (!appPath) {
    throw new Error(
      `Could not find ${APP_NAME}. Checked:\n  - ${APP_CANDIDATES.join('\n  - ')}\nRun without --skip-build first.`,
    );
  }

  if (opts.developerId || opts.signAdhoc) {
    signAppBundle(appPath, opts.developerId);
  }
  return appPath;
}

function sha256File(filePath) {
  const hash = createHash('sha256');
  hash.update(readFileSync(filePath));
  return hash.digest('hex');
}

function detectLanIp() {
  const ifaces = networkInterfaces();
  const candidates = [];
  for (const [name, addrs] of Object.entries(ifaces)) {
    for (const addr of addrs ?? []) {
      if (addr.family === 'IPv4' && !addr.internal) {
        candidates.push({ name, address: addr.address });
      }
    }
  }
  const preferred =
    candidates.find((c) => c.name === 'en0') ??
    candidates.find((c) => c.name.startsWith('en')) ??
    candidates[0];
  return preferred ? preferred.address : '127.0.0.1';
}

function listServedModels(modelsDir) {
  const files = [];
  const rootReal = resolve(modelsDir);

  function walk(dir) {
    for (const name of readdirSync(dir).sort()) {
      if (name.startsWith('.')) continue;
      const full = join(dir, name);
      const st = lstatSync(full);
      if (st.isSymbolicLink()) continue;
      if (st.isDirectory()) {
        walk(full);
      } else if (st.isFile()) {
        const rel = relative(rootReal, full).split(sep).join('/');
        files.push({ rel, full, size: st.size });
      }
    }
  }

  walk(rootReal);
  return files;
}

function shellSingleQuote(str) {
  return `'${str.replace(/'/g, `'\\''`)}'`;
}

function buildInstallScript({ baseUrl, archiveSha256, modelFiles }) {
  const modelSnippet =
    modelFiles.length > 0
      ? `
MODELS_DIR="$HOME/Library/Application Support/didactum/models"
echo "Syncing ${modelFiles.length} local model file(s) into $MODELS_DIR..."
mkdir -p "$MODELS_DIR"
${modelFiles
  .map((f) => {
    const encoded = f.rel.split('/').map(encodeURIComponent).join('/');
    const qRel = shellSingleQuote(f.rel);
    return `mkdir -p "$MODELS_DIR/$(dirname ${qRel})"
curl -fSL --progress-bar "$BASE_URL/models/${encoded}" -o "$MODELS_DIR"/${qRel}`;
  })
  .join('\n')}
`
      : '';

  return `#!/bin/sh
set -eu

BASE_URL=${shellSingleQuote(baseUrl)}
EXPECTED_SHA256=${shellSingleQuote(archiveSha256)}
TMPDIR_INSTALL="$(mktemp -d)"
trap 'rm -rf "$TMPDIR_INSTALL"' EXIT INT TERM

echo "Downloading Didactum.app from $BASE_URL..."
curl -fSL --progress-bar "$BASE_URL/Didactum.app.tar.gz" -o "$TMPDIR_INSTALL/Didactum.app.tar.gz"

echo "Verifying SHA-256 checksum..."
printf '%s  %s\n' "$EXPECTED_SHA256" "$TMPDIR_INSTALL/Didactum.app.tar.gz" | shasum -a 256 -c -

echo "Extracting Didactum.app..."
tar -xzf "$TMPDIR_INSTALL/Didactum.app.tar.gz" -C "$TMPDIR_INSTALL"

if [ -w /Applications ]; then
  DEST="/Applications"
else
  DEST="$HOME/Applications"
  mkdir -p "$DEST"
fi

TARGET="$DEST/Didactum.app"
rm -rf "$TARGET"
mv "$TMPDIR_INSTALL/Didactum.app" "$TARGET"
xattr -dr com.apple.quarantine "$TARGET" 2>/dev/null || true
${modelSnippet}
echo "Installed Didactum to $TARGET"
open -a "$TARGET"
`;
}

function serveDistribution(dist, opts) {
  const archivePath = dist.archivePath;
  const archiveSha256 = dist.manifest.sha256;
  const archiveSize = dist.manifest.size;
  const files = new Map([
    [`/${ARCHIVE_NAME}`, { path: archivePath, type: 'application/gzip' }],
    [`/${DMG_NAME}`, { path: dist.dmgPath, type: 'application/x-apple-diskimage' }],
    [`/${MANIFEST_NAME}`, { path: dist.manifestPath, type: 'application/json', fresh: true }],
  ]);

  let modelFiles = [];
  let modelMap = new Map();
  if (opts.serveModels) {
    if (!existsSync(opts.serveModels) || !lstatSync(opts.serveModels).isDirectory()) {
      throw new Error(`--serve-models path is not a directory: ${opts.serveModels}`);
    }
    modelFiles = listServedModels(opts.serveModels);
    modelMap = new Map(modelFiles.map((f) => [f.rel, f]));
    console.log(`[distribute] Indexing ${modelFiles.length} model file(s) from ${opts.serveModels}`);
  }

  const lanIp = detectLanIp();
  const defaultBaseUrl = `http://${lanIp}:${opts.port}`;

  const server = createServer((req, res) => {
    const urlPath = (req.url ?? '/').split('?')[0];
    if (req.method !== 'GET' && req.method !== 'HEAD') {
      res.writeHead(405, { 'Content-Type': 'text/plain; charset=utf-8' });
      res.end('Method Not Allowed\n');
      return;
    }

    if (urlPath === '/install.sh') {
      const host = req.headers.host || `${lanIp}:${opts.port}`;
      const script = buildInstallScript({
        baseUrl: `http://${host}`,
        archiveSha256,
        modelFiles,
      });
      res.writeHead(200, {
        'Content-Type': 'text/x-shellscript; charset=utf-8',
        'Content-Length': Buffer.byteLength(script),
        'Cache-Control': 'no-store',
      });
      if (req.method === 'HEAD') return res.end();
      res.end(script);
      return;
    }

    const file = files.get(urlPath);
    if (file) {
      res.writeHead(200, {
        'Content-Type': file.type,
        'Content-Length': statSync(file.path).size,
        ...(file.fresh ? { 'Cache-Control': 'no-store' } : {}),
      });
      if (req.method === 'HEAD') return res.end();
      createReadStream(file.path).pipe(res);
      return;
    }

    if (opts.serveModels && urlPath.startsWith('/models/')) {
      let rel;
      try {
        rel = decodeURIComponent(urlPath.slice('/models/'.length));
      } catch {
        res.writeHead(400, { 'Content-Type': 'text/plain; charset=utf-8' });
        res.end('Bad Request\n');
        return;
      }
      const file = modelMap.get(rel);
      if (!file) {
        res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
        res.end('Model file not found\n');
        return;
      }
      res.writeHead(200, {
        'Content-Type': 'application/octet-stream',
        'Content-Length': file.size,
      });
      if (req.method === 'HEAD') return res.end();
      createReadStream(file.full).pipe(res);
      return;
    }

    res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
    res.end(`Not found. Try /install.sh, /${MANIFEST_NAME} or /${ARCHIVE_NAME}\n`);
  });

  server.listen(opts.port, '0.0.0.0', () => {
    console.log('');
    console.log(`[distribute] Archive SHA-256: ${archiveSha256} (${archiveSize} bytes)`);
    console.log(`[distribute] Serving on 0.0.0.0:${opts.port} (LAN IP: ${lanIp})`);
    console.log('');
    console.log('Run this 1-line command on the target MacBook:');
    console.log(`  curl -fsSL ${defaultBaseUrl}/install.sh | sh`);
    console.log('');
    console.log('Installed copies update themselves from this update source:');
    console.log(`  ${defaultBaseUrl}/${MANIFEST_NAME}`);
    console.log('');
    console.log('Press Ctrl+C to stop serving.');
  });

  const shutdown = () => {
    server.close(() => process.exit(0));
  };
  process.on('SIGINT', shutdown);
  process.on('SIGTERM', shutdown);
}

const README_INSTALL = `Didactum — Install
==================

1. Drag Didactum.app onto the Applications folder icon.
2. Open Didactum from Applications.

If macOS says Didactum "cannot be opened" or "is damaged" (macOS 15 Sequoia and later):

   System Settings > Privacy & Security > scroll to Security > "Open Anyway",
   then confirm with your password or Touch ID.

Or, in Terminal, clear the download quarantine once and open it:

   xattr -dr com.apple.quarantine /Applications/Didactum.app && open -a Didactum

(macOS marks files received over AirDrop, the web or a USB stick as quarantined. This
build is signed locally rather than notarised by Apple, so it needs that one approval.)

Updates: Didactum installs newer builds from the same distribution folder by itself.
`;

function packageDmg(appPath, outDir) {
  const dmgPath = join(outDir, DMG_NAME);
  const stageDir = mkdtempSync(join(tmpdir(), 'didactum-dmg-'));
  try {
    run('ditto', [appPath, join(stageDir, APP_NAME)]);
    symlinkSync('/Applications', join(stageDir, 'Applications'));
    writeFileSync(join(stageDir, 'README-Install.txt'), README_INSTALL);
    rmSync(dmgPath, { force: true });
    run('hdiutil', [
      'create',
      '-volname',
      'Didactum',
      '-srcfolder',
      stageDir,
      '-ov',
      '-format',
      'UDZO',
      dmgPath,
    ]);
  } finally {
    rmSync(stageDir, { recursive: true, force: true });
  }
  return dmgPath;
}

function appVersion() {
  const conf = JSON.parse(readFileSync(join(ROOT, 'src-tauri', 'tauri.conf.json'), 'utf8'));
  if (typeof conf.version !== 'string' || !conf.version) throw new Error('tauri.conf.json has no version');
  return conf.version;
}

function buildSha() {
  try {
    return execFileSync('git', ['rev-parse', '--short=12', 'HEAD'], { cwd: ROOT, encoding: 'utf8' }).trim();
  } catch {
    return 'unknown';
  }
}

/** The canonical trio, written to `opts.out`. `latest.json` appears last, so a reader never
 * sees a manifest whose archive is still being written. */
function produceDist(appPath, opts) {
  const outDir = opts.out;
  mkdirSync(outDir, { recursive: true });
  const archivePath = join(outDir, ARCHIVE_NAME);
  const manifestPath = join(outDir, MANIFEST_NAME);
  rmSync(manifestPath, { force: true });

  console.log(`[distribute] Creating ${archivePath}...`);
  run('tar', ['-czf', archivePath, '-C', dirname(appPath), APP_NAME], {
    env: { ...process.env, COPYFILE_DISABLE: '1' },
  });
  console.log(`[distribute] Creating ${join(outDir, DMG_NAME)}...`);
  const dmgPath = packageDmg(appPath, outDir);

  const manifest = {
    version: appVersion(),
    buildSha: buildSha(),
    sha256: sha256File(archivePath),
    size: statSync(archivePath).size,
    url: ARCHIVE_NAME,
    dmgUrl: DMG_NAME,
    dmgSha256: sha256File(dmgPath),
    minMacos: '14.0',
    notes: opts.notes,
    publishedAt: new Date().toISOString(),
  };
  const temp = `${manifestPath}.tmp`;
  writeFileSync(temp, `${JSON.stringify(manifest, null, 2)}\n`);
  renameSync(temp, manifestPath);
  console.log(`[distribute] Distribution folder ready: ${outDir} (Didactum ${manifest.version}, ${manifest.buildSha})`);
  return { archivePath, dmgPath, manifestPath, manifest };
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    process.stdout.write(usage());
    return;
  }
  if (!opts.dist && !opts.serve && !opts.airdrop) {
    process.stderr.write(usage());
    process.exit(1);
  }

  const appPath = buildAppIfNeeded(opts);
  const dist = produceDist(appPath, opts);
  if (opts.airdrop) {
    console.log(`[distribute] AirDrop this disk image: ${dist.dmgPath}`);
  }
  if (opts.serve) {
    serveDistribution(dist, opts);
  }
}

main();
