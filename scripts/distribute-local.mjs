#!/usr/bin/env node
/**
 * Build the app's distribution folder and hand it out: over the LAN (zero-quarantine curl
 * rail), via AirDrop DMG, or as a folder a classroom copies to a USB stick or file share.
 *
 * Every mode first produces the canonical distribution files (also read by the in-app updater):
 *   <App>.app.tar.gz         the ad-hoc (or Developer ID) signed app
 *   <App>-Installer.dmg      1-click installer command + drag-to-Applications image + install notes
 *   install.sh               zero-quarantine curl installer (SHA-256 + codesign + lsregister)
 *   latest.json              version, build SHA and SHA-256 of archive and DMG
 * With --channel the manifest is also written as <channel>.json (schemaVersion 2), and with
 * --sign-key it carries an Ed25519 signature the app verifies before trusting any hash.
 * The name and the settings' prefix come from brand.toml, or the BRAND_TOML overlay.
 * Zero external dependencies (Node ESM built-ins + macOS CLI tools).
 */
import { createHash, createPrivateKey, createPublicKey, sign as cryptoSign } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import {
  chmodSync,
  copyFileSync,
  cpSync,
  createReadStream,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { createServer } from 'node:http';
import { homedir, networkInterfaces, tmpdir } from 'node:os';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { readBrandConfig } from './brand-config.mjs';
import { writeBundleOverlay } from './bundle-overlay.mjs';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const { brand, product } = readBrandConfig();
const APP = brand.display;
const STUDY = product.modes.includes('study');
/** The app reads its settings from `<PREFIX>_*`, and so do these scripts. */
const envName = (name) => `${brand.env_prefix}_${name}`;
const DIST_DIR = join(ROOT, 'dist');
export const APP_NAME = `${APP}.app`;
export const ARCHIVE_NAME = `${APP_NAME}.tar.gz`;
const HOT_BUNDLE_NAME = 'hot-bundle.tar.gz';
const ENGINE_ARCHIVE_NAME = 'dade-server.tar.gz';
export const DMG_NAME = `${APP}-Installer.dmg`;
const INSTALL_SCRIPT_NAME = 'install.sh';
const DMG_INSTALL_COMMAND = `Install ${APP}.command`;
const MANIFEST_NAME = 'latest.json';
const CHANNELS = ['stable', 'beta', 'nightly'];
export const DEFAULT_KEY_ID = `${brand.slug}-release-1`;
// The brand's releases on GitHub, else its own server. A brand with neither names --base-url.
const DEFAULT_RELEASE_BASE_URL = brand.update_repo
  ? `https://github.com/${brand.update_repo}/releases/latest/download`
  : product.releaseChannelBase;
const LSREGISTER =
  '/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister';
const DEFAULT_PORT = 8765;
const APP_CANDIDATES = [
  join(ROOT, 'target', 'release', 'bundle', 'macos', APP_NAME),
  join(ROOT, 'src-tauri', 'target', 'release', 'bundle', 'macos', APP_NAME),
];

function usage() {
  return `Usage: node scripts/distribute-local.mjs [--dist | --serve | --airdrop] [options]

Modes (each builds the distribution folder first):
  --dist                  Build/sign and write ${ARCHIVE_NAME}, ${DMG_NAME},
                          ${INSTALL_SCRIPT_NAME} and ${MANIFEST_NAME} to dist/
  --serve                 ...then serve it, plus a zero-quarantine curl installer,
                          over the local network
  --airdrop               ...then name the DMG to AirDrop
  --help, -h              Show this help text

Options:
  --out <dir>             Write the distribution folder here instead of dist/
  --base-url <url>        Default download base URL baked into dist/${INSTALL_SCRIPT_NAME}
                          (default: ${envName('DIST_URL')} or ${DEFAULT_RELEASE_BASE_URL})
  --notes <text>          Release notes shown in the app's update banner
  --min-native <ver>      Minimum native binary version compatible with ${HOT_BUNDLE_NAME}
                          (default: current major.minor.0, e.g. 0.2.0)
  --channel <name>        stable | beta | nightly: also write <name>.json (schemaVersion 2)
  --seq <n>               Release sequence number; must rise with every publish on a channel
                          (default: seconds since the epoch)
  --sign-key <key>        Ed25519 private key (PEM): a file, or env:NAME to read a variable.
                          keyId comes from ${envName('RELEASE_KEY_ID')} (default ${DEFAULT_KEY_ID})
  --hot-only              Publish only a new ${HOT_BUNDLE_NAME}; the native archive and DMG stay
                          those of the previous manifest in the output folder
  --engine                Also publish DADE_SERVER_BIN as ${ENGINE_ARCHIVE_NAME}, which installed
                          apps swap in between two replies; with --hot-only nothing else changes
  --skip-build            Reuse existing target/release/bundle/macos/${APP_NAME}
  --sign-adhoc            Bottom-up ad-hoc codesign (default: true; disable with --no-sign-adhoc)
  --developer-id <id>     Sign with a Developer ID identity (hardened runtime + timestamp)
  --port <port>           HTTP port for --serve (default: ${DEFAULT_PORT})
  --serve-models <dir>    Also serve local MLX model files at /models/<file> for classroom sync

Examples:
  node scripts/distribute-local.mjs --dist --out /Volumes/Classroom/${brand.slug} --notes "Faster quizzes"
  node scripts/distribute-local.mjs --serve
  node scripts/distribute-local.mjs --skip-build --serve --port 8765 --serve-models ~/models
  node scripts/distribute-local.mjs --airdrop
`;
}

export function parseArgs(argv) {
  const opts = {
    dist: false,
    serve: false,
    airdrop: false,
    out: DIST_DIR,
    baseUrl: (process.env[envName('DIST_URL')] || DEFAULT_RELEASE_BASE_URL).replace(/\/+$/, ''),
    notes: '',
    minNative: null,
    skipBuild: false,
    signAdhoc: true,
    developerId: null,
    port: DEFAULT_PORT,
    serveModels: null,
    channel: null,
    seq: null,
    signKey: null,
    hotOnly: false,
    engine: false,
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
    } else if (arg === '--base-url') {
      const url = argv[++i];
      if (!url) throw new Error('--base-url requires a URL');
      opts.baseUrl = url.replace(/\/+$/, '');
    } else if (arg.startsWith('--base-url=')) {
      opts.baseUrl = arg.slice('--base-url='.length).replace(/\/+$/, '');
    } else if (arg === '--notes') {
      const text = argv[++i];
      if (text === undefined) throw new Error('--notes requires text');
      opts.notes = text;
    } else if (arg.startsWith('--notes=')) {
      opts.notes = arg.slice('--notes='.length);
    } else if (arg === '--min-native') {
      const ver = argv[++i];
      if (!ver || !/^\d+\.\d+(?:\.\d+)?/.test(ver.trim())) {
        throw new Error(`Invalid --min-native version: ${ver ?? ''}`);
      }
      opts.minNative = ver.trim();
    } else if (arg.startsWith('--min-native=')) {
      const ver = arg.slice('--min-native='.length).trim();
      if (!ver || !/^\d+\.\d+(?:\.\d+)?/.test(ver)) {
        throw new Error(`Invalid --min-native version: ${ver}`);
      }
      opts.minNative = ver;
    } else if (arg === '--channel' || arg.startsWith('--channel=')) {
      const name = arg === '--channel' ? argv[++i] : arg.slice('--channel='.length);
      if (!CHANNELS.includes(name)) throw new Error(`Invalid --channel: ${name ?? ''}`);
      opts.channel = name;
    } else if (arg === '--seq' || arg.startsWith('--seq=')) {
      const raw = arg === '--seq' ? argv[++i] : arg.slice('--seq='.length);
      if (!/^[1-9]\d{0,14}$/.test(raw ?? '')) throw new Error(`Invalid --seq: ${raw ?? ''}`);
      opts.seq = Number(raw);
    } else if (arg === '--sign-key' || arg.startsWith('--sign-key=')) {
      const key = arg === '--sign-key' ? argv[++i] : arg.slice('--sign-key='.length);
      if (!key) throw new Error('--sign-key requires a PEM file or env:NAME');
      opts.signKey = key;
    } else if (arg === '--hot-only') {
      opts.hotOnly = true;
    } else if (arg === '--engine') {
      opts.engine = true;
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
        // Data such as `.metallib` is sealed by the bundle signature, never signed itself.
        if ((isDylib || isExec) && isMachOBinary(full)) {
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

const codesignArgs = (target, developerId) =>
  developerId
    ? ['--force', '--options', 'runtime', '--timestamp', '--sign', developerId, target]
    : ['--force', '--sign', '-', target];

function signAppBundle(appPath, developerId) {
  console.log(`[distribute] Signing ${appPath} (${developerId ? `Developer ID: ${developerId}` : 'ad-hoc bottom-up'})...`);
  try {
    run('xattr', ['-cr', appPath]);
  } catch {
    // Non-fatal if no xattrs exist.
  }

  const nested = collectSignTargets(join(appPath, 'Contents'));
  for (const target of nested) {
    run('codesign', codesignArgs(target, developerId));
  }
  run('codesign', codesignArgs(appPath, developerId));
  run('codesign', ['--verify', '--deep', '--strict', '--verbose=2', appPath]);
}

export function buildReleaseRustflags(env = process.env, rootDir = ROOT, homeDir = homedir()) {
  const cargoHome = env.CARGO_HOME || join(homeDir, '.cargo');
  const rustupHome = env.RUSTUP_HOME || join(homeDir, '.rustup');
  const flags = [
    env.RUSTFLAGS?.trim() || '',
    `--remap-path-prefix=${rootDir}=/${brand.slug}`,
    `--remap-path-prefix=${cargoHome}=/cargo`,
    `--remap-path-prefix=${rustupHome}=/rustup`,
    `--remap-path-prefix=${homeDir}=/home`,
    '-C strip=symbols',
  ].filter(Boolean);
  return flags.join(' ');
}

function stripAndCheckReleaseBinaries(appPath) {
  const macosDir = join(appPath, 'Contents', 'MacOS');
  if (!existsSync(macosDir)) return;
  const check = (path) => {
    console.log(`[distribute] Checking binary hygiene for ${relative(appPath, path)}...`);
    run(process.execPath, [join('scripts', 'check-hygiene.mjs'), '--no-history', '--binary', path]);
  };
  for (const entry of readdirSync(macosDir)) {
    const binPath = join(macosDir, entry);
    const st = lstatSync(binPath);
    if (!st.isFile() || !isMachOBinary(binPath)) continue;
    try {
      run('strip', ['-x', binPath]);
    } catch {
      // Already stripped by rustc `-C strip=symbols`.
    }
    check(binPath);
  }
  for (const dir of [join('MacOS', 'lib'), 'lib', 'Frameworks']) {
    filesUnder(join(appPath, 'Contents', dir))
      .filter((path) => path.endsWith('.dylib'))
      .forEach(check);
  }
}

const HOST_PATH = /^\/(opt|usr\/local|Users)\//;
const DYLIB_COMMANDS = /^LC_(LOAD|LOAD_WEAK|LAZY_LOAD|LOAD_UPWARD|REEXPORT)_DYLIB$/;

/** Every file under `dir`, following links. */
function filesUnder(dir) {
  if (!existsSync(dir)) return [];
  return readdirSync(dir).flatMap((name) => {
    const full = join(dir, name);
    return statSync(full).isDirectory() ? filesUnder(full) : [full];
  });
}

/** What a Mach-O file asks `dyld` for. Throws when any of it lives only on the build Mac. */
function loadCommands(binary) {
  const rpaths = [];
  const deps = [];
  let command = '';
  for (const line of execFileSync('otool', ['-l', binary], { encoding: 'utf8' }).split('\n')) {
    command = /^\s+cmd (\S+)/.exec(line)?.[1] ?? command;
    const value = /^\s+(?:name|path) (.+) \(offset \d+\)$/.exec(line)?.[1];
    if (!value) continue;
    if (command === 'LC_RPATH') rpaths.push(value);
    else if (DYLIB_COMMANDS.test(command)) deps.push(value);
  }
  // `otool -L` adds the library's own install name; its unindented lines name the file read.
  const linked = execFileSync('otool', ['-L', binary], { encoding: 'utf8' })
    .split('\n')
    .filter((line) => /^\s/.test(line))
    .map((line) => line.trim());
  const local = [...rpaths, ...deps, ...linked].find((path) => HOST_PATH.test(path));
  if (local) throw new Error(`${binary} is not self-contained: it names ${local}`);
  return { rpaths, deps };
}

/** `path` with a leading `@loader_path` or `@executable_path` made real; null for any other. */
function anchored(path, loaderDir, exeDir) {
  const match = /^@(loader|executable)_path(\/.*)?$/.exec(path);
  return match ? join(match[1] === 'loader' ? loaderDir : exeDir, match[2] ?? '') : null;
}

/** The first load command in `images` that no bundled file answers, or null when all resolve. */
function unresolvedDependency(images, bundled, exeDir) {
  const exe = images[0];
  for (const image of images) {
    const searched = [image, exe].flatMap((owner) =>
      owner.rpaths.map((rpath) => anchored(rpath, dirname(owner.dest), exeDir)),
    );
    for (const dep of image.deps) {
      if (/^\/(usr\/lib|System)\//.test(dep)) continue;
      const candidates = dep.startsWith('@rpath/')
        ? searched.filter(Boolean).map((dir) => join(dir, dep.slice('@rpath/'.length)))
        : [anchored(dep, dirname(image.dest), exeDir)];
      if (!candidates.some((path) => bundled.has(path))) return `${image.source} loads ${dep}`;
    }
  }
  return null;
}

/**
 * Copy the closed-source engine next to the app binary, and the `lib/` beside it to wherever
 * its `LC_RPATH` looks. A build that loads anything the bundle lacks would not start on a
 * learner's Mac, so it fails here.
 */
export function vendorDadeServer(macosDir, env = process.env) {
  const source = env.DADE_SERVER_BIN;
  if (!source || !existsSync(source)) {
    throw new Error(`Missing dade-server at '${source ?? ''}'. Set DADE_SERVER_BIN to a release build.`);
  }
  const real = realpathSync(source);
  const lib = join(dirname(real), 'lib');
  const libFiles = filesUnder(lib).map((path) => ({
    source: path,
    rel: relative(lib, path),
    machO: isMachOBinary(path),
  }));
  const contents = dirname(macosDir);
  const dest = join(macosDir, 'dade-server');
  const exe = { source: real, dest, ...loadCommands(real) };
  const libraries = libFiles
    .filter((file) => file.machO)
    .map((file) => ({ ...file, ...loadCommands(file.source) }));

  const libDirs = [
    ...exe.rpaths.map((rpath) => anchored(rpath, macosDir, macosDir)),
    join(macosDir, 'lib'),
    join(contents, 'lib'),
    join(contents, 'Frameworks'),
  ].filter((dir) => dir?.startsWith(`${contents}${sep}`) && dir !== macosDir);
  let unresolved;
  const libDir = libDirs.find((dir) => {
    const images = [exe, ...libraries.map((file) => ({ ...file, dest: join(dir, file.rel) }))];
    const bundled = new Set([dest, ...libFiles.map((file) => join(dir, file.rel))]);
    const missing = unresolvedDependency(images, bundled, macosDir);
    unresolved ??= missing;
    return !missing;
  });
  if (!libDir) {
    throw new Error(`dade-server would not start from the bundle: ${unresolved}, which no bundled file resolves.`);
  }

  copyFileSync(real, dest);
  chmodSync(dest, 0o755);
  for (const file of libFiles) {
    const target = join(libDir, file.rel);
    mkdirSync(dirname(target), { recursive: true });
    rmSync(target, { force: true });
    // `codesign` takes unsigned data (`mlx.metallib`) only outside the code folders, so it
    // lives in Resources with a link where the library looks for it.
    if (!file.machO && libDir !== join(contents, 'lib')) {
      const data = join(contents, 'Resources', 'dade-lib', file.rel);
      mkdirSync(dirname(data), { recursive: true });
      copyFileSync(file.source, data);
      symlinkSync(relative(dirname(target), data), target);
    } else {
      copyFileSync(file.source, target);
    }
  }
  return dest;
}

/** The study tools' server and the screen receiver, with the receiver's licence. */
function addStudySidecars(appPath) {
  const macosDir = join(appPath, 'Contents', 'MacOS');
  const bridge = join(ROOT, 'crates', 'airplay-bridge');
  for (const [name, source] of [
    ['didactum-mcp', join(ROOT, 'target', 'release', 'didactum-mcp')],
    ['didactum-airplay-bridge', join(bridge, 'target', 'release', 'didactum-airplay-bridge')],
  ]) {
    if (!existsSync(source)) throw new Error(`Missing built ${name} binary at ${source}`);
    copyFileSync(source, join(macosDir, name));
    chmodSync(join(macosDir, name), 0o755);
  }
  const license = join(bridge, 'LICENSE-LGPL-3.0.txt');
  const resourcesDir = join(appPath, 'Contents', 'Resources');
  if (existsSync(license) && existsSync(resourcesDir)) {
    copyFileSync(license, join(resourcesDir, 'LICENSE-LGPL-3.0-airplay-bridge.txt'));
  }
}

function buildAppIfNeeded(opts) {
  const releaseEnv = {
    ...process.env,
    CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS || '2',
    RUSTFLAGS: buildReleaseRustflags(),
  };
  if (!opts.skipBuild) {
    console.log('[distribute] Building runtime and web assets...');
    run(process.execPath, [join('scripts', 'build-assets.mjs')]);
    console.log('[distribute] Checking hygiene...');
    run(process.execPath, [join('scripts', 'check-hygiene.mjs')]);
    console.log('[distribute] Building macOS app bundle...');
    const overlay = process.env.BRAND_TOML ? mkdtempSync(join(tmpdir(), 'bundle-overlay-')) : null;
    try {
      const config = overlay ? ['--config', writeBundleOverlay(join(overlay, 'config'))] : [];
      run('npx', ['tauri', 'build', '--bundles', 'app', ...config], { env: releaseEnv });
    } finally {
      if (overlay) rmSync(overlay, { recursive: true, force: true });
    }
  }
  // The study tools' own server and the screen receiver ship only with study mode.
  if (!opts.skipBuild && STUDY) {
    console.log('[distribute] Building didactum-mcp unified stdio/HTTP binary...');
    run(
      'cargo',
      ['build', '--release', '--locked', '-p', 'didactum-mcp', '--bin', 'didactum-mcp'],
      { env: releaseEnv },
    );
    console.log('[distribute] Building didactum-airplay-bridge sidecar binary...');
    run(
      'cargo',
      [
        'build',
        '--manifest-path',
        join('crates', 'airplay-bridge', 'Cargo.toml'),
        '--release',
        '--locked',
      ],
      { env: releaseEnv },
    );
  }

  const appPath = APP_CANDIDATES.find((candidate) => existsSync(candidate));
  if (!appPath) {
    throw new Error(
      `Could not find ${APP_NAME}. Checked:\n  - ${APP_CANDIDATES.join('\n  - ')}\nRun without --skip-build first.`,
    );
  }

  // Tauri bundles every binary of the crate; the headless server is for development and CI.
  if (!STUDY) rmSync(join(appPath, 'Contents', 'MacOS', 'didactum_headless'), { force: true });
  if (!opts.skipBuild) {
    if (STUDY) addStudySidecars(appPath);
    const renderCrateDir = join(ROOT, 'crates', 'render');
    const resourcesDir = join(appPath, 'Contents', 'Resources');
    if (existsSync(renderCrateDir) && existsSync(resourcesDir)) {
      for (const entry of readdirSync(renderCrateDir).sort()) {
        if (entry.toLowerCase().endsWith('.txt')) {
          copyFileSync(join(renderCrateDir, entry), join(resourcesDir, entry));
        }
      }
    }
    vendorDadeServer(join(appPath, 'Contents', 'MacOS'));
    stripAndCheckReleaseBinaries(appPath);
  }

  if (opts.developerId || opts.signAdhoc) {
    signAppBundle(appPath, opts.developerId);
  }
  return appPath;
}

/** `dade-server` and its `lib/`, signed, in the archive an installed app swaps in by itself. */
export function packageEngine(outDir, { developerId = null, signAdhoc = true } = {}, env = process.env) {
  const stage = mkdtempSync(join(tmpdir(), 'engine-'));
  try {
    const macosDir = join(stage, 'Contents', 'MacOS');
    mkdirSync(macosDir, { recursive: true });
    const server = vendorDadeServer(macosDir, env);
    if (['lib', 'Frameworks'].some((dir) => existsSync(join(stage, 'Contents', dir)))) {
      throw new Error('dade-server must find its libraries in lib/ beside it to be published on its own.');
    }
    stripAndCheckReleaseBinaries(stage);
    if (developerId || signAdhoc) {
      for (const path of filesUnder(macosDir).filter(isMachOBinary)) run('codesign', codesignArgs(path, developerId));
    }
    const said = execFileSync(server, ['--version'], { encoding: 'utf8' });
    const engineVersion = /\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?/.exec(said)?.[0];
    if (!engineVersion) throw new Error(`dade-server --version names no version: ${said.trim()}`);
    const archive = join(outDir, ENGINE_ARCHIVE_NAME);
    rmSync(archive, { force: true });
    // `-h`: what the app bundle links to is packed as the file itself.
    run('tar', ['-czhf', archive, '-C', macosDir, ...readdirSync(macosDir)], {
      env: { ...process.env, COPYFILE_DISABLE: '1' },
    });
    return {
      engineVersion,
      engineUrl: ENGINE_ARCHIVE_NAME,
      engineSha256: sha256File(archive),
      engineSize: statSync(archive).size,
    };
  } finally {
    rmSync(stage, { recursive: true, force: true });
  }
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

export function buildInstallScript({ baseUrl, archiveSha256 = '', modelFiles = [] }) {
  const normalizedBaseUrl = baseUrl.replace(/\/+$/, '');
  const modelSnippet =
    modelFiles.length > 0
      ? `
MODELS_DIR="$HOME/Library/Application Support/${brand.slug}/models"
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

DEFAULT_BASE_URL=${shellSingleQuote(normalizedBaseUrl)}
BASE_URL="\${${envName('DIST_URL')}:-$DEFAULT_BASE_URL}"
BASE_URL="\${BASE_URL%/}"
EXPECTED_SHA256=${shellSingleQuote(archiveSha256)}
LSREGISTER=${shellSingleQuote(LSREGISTER)}

TMPDIR_INSTALL="$(mktemp -d)"
trap 'rm -rf "$TMPDIR_INSTALL"' EXIT INT TERM

if [ -z "$EXPECTED_SHA256" ] || [ -n "\${${envName('DIST_URL')}:-}" ]; then
  echo "Fetching release manifest from $BASE_URL/${MANIFEST_NAME}..."
  MANIFEST_JSON="$(curl -fsSL "$BASE_URL/${MANIFEST_NAME}")"
  EXPECTED_SHA256="$(printf '%s\\n' "$MANIFEST_JSON" | sed -n 's/.*"sha256"[[:space:]]*:[[:space:]]*"\\([0-9a-fA-F]\\{64\\}\\)".*/\\1/p' | head -n 1)"
  if [ -z "$EXPECTED_SHA256" ]; then
    echo "Error: could not read archive sha256 from $BASE_URL/${MANIFEST_NAME}" >&2
    exit 1
  fi
fi

echo "Downloading ${ARCHIVE_NAME} from $BASE_URL..."
curl -fSL --progress-bar "$BASE_URL/${ARCHIVE_NAME}" -o "$TMPDIR_INSTALL/${ARCHIVE_NAME}"

echo "Verifying SHA-256 checksum..."
printf '%s  %s\\n' "$EXPECTED_SHA256" "$TMPDIR_INSTALL/${ARCHIVE_NAME}" | shasum -a 256 -c -

echo "Extracting ${APP_NAME}..."
tar -xzf "$TMPDIR_INSTALL/${ARCHIVE_NAME}" -C "$TMPDIR_INSTALL"
if [ ! -d "$TMPDIR_INSTALL/${APP_NAME}" ]; then
  echo "Error: archive did not contain ${APP_NAME}" >&2
  exit 1
fi

if [ -w /Applications ]; then
  DEST="/Applications"
else
  DEST="$HOME/Applications"
  mkdir -p "$DEST"
fi

TARGET="$DEST/${APP_NAME}"
rm -rf "$TARGET"
mv "$TMPDIR_INSTALL/${APP_NAME}" "$TARGET"

/usr/bin/xattr -dr com.apple.quarantine "$TARGET" 2>/dev/null || true

echo "Verifying code signature..."
/usr/bin/codesign --verify --deep --strict "$TARGET"

if [ -x "$LSREGISTER" ]; then
  "$LSREGISTER" -f "$TARGET" >/dev/null 2>&1 || true
fi
${modelSnippet}
echo "Installed ${APP} to $TARGET"
open "$TARGET"
`;
}

export function buildDmgInstallCommand() {
  return `#!/bin/sh
set -eu

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SRC="$SCRIPT_DIR/${APP_NAME}"
LSREGISTER=${shellSingleQuote(LSREGISTER)}

if [ ! -d "$SRC" ]; then
  echo "Error: ${APP_NAME} was not found beside this installer ($SCRIPT_DIR)." >&2
  exit 1
fi

if [ -w /Applications ]; then
  DEST="/Applications"
else
  DEST="$HOME/Applications"
  mkdir -p "$DEST"
fi

TARGET="$DEST/${APP_NAME}"
STAGING="$DEST/.${APP_NAME}.installing.$$"
trap 'rm -rf "$STAGING"' EXIT INT TERM

echo "Installing ${APP} to $TARGET..."
rm -rf "$STAGING"
ditto "$SRC" "$STAGING"
rm -rf "$TARGET"
mv "$STAGING" "$TARGET"

echo "Clearing macOS download quarantine..."
/usr/bin/xattr -dr com.apple.quarantine "$TARGET" 2>/dev/null || true

if [ -x "$LSREGISTER" ]; then
  "$LSREGISTER" -f "$TARGET" >/dev/null 2>&1 || true
fi

echo ""
echo "${APP} has been installed to $TARGET and unquarantined."
echo "Opening ${APP}..."
open "$TARGET"
`;
}

function serveDistribution(dist, opts) {
  const archivePath = dist.archivePath;
  const archiveSha256 = dist.manifest.sha256;
  const archiveSize = dist.manifest.size;
  const files = new Map([
    [`/${ARCHIVE_NAME}`, { path: archivePath, type: 'application/gzip' }],
    [`/${HOT_BUNDLE_NAME}`, { path: dist.hotBundlePath, type: 'application/gzip' }],
    [`/${DMG_NAME}`, { path: dist.dmgPath, type: 'application/x-apple-diskimage' }],
    [`/${MANIFEST_NAME}`, { path: dist.manifestPath, type: 'application/json', fresh: true }],
  ]);
  if (dist.channelPath) {
    files.set(`/${dist.manifest.channel}.json`, { path: dist.channelPath, type: 'application/json', fresh: true });
  }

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

export const README_INSTALL = `${APP} — Install
==================

Option 1 — 1-Click Installer (from this disk image)
---------------------------------------------------
Double-click "Install ${APP}.command" (or right-click -> Open).
It copies ${APP_NAME} to Applications, clears macOS download quarantine,
registers the app, and opens ${APP} automatically.

Option 2 — Zero-Quarantine 1-Line Terminal Install (no Gatekeeper warning)
--------------------------------------------------------------------------
  curl -fsSL ${DEFAULT_RELEASE_BASE_URL}/${INSTALL_SCRIPT_NAME} | sh

Option 3 — Manual Drag-and-Drop
-------------------------------
1. Drag ${APP_NAME} onto the Applications folder icon.
2. Open ${APP} from Applications.

If macOS says ${APP} "cannot be opened" or "is damaged" (macOS 15 Sequoia+):

   System Settings > Privacy & Security > scroll to Security > "Open Anyway",
   then confirm with your password or Touch ID.

Or clear quarantine once in Terminal:

   xattr -dr com.apple.quarantine /Applications/${APP_NAME} && open /Applications/${APP_NAME}

Updates: ${APP} updates itself quietly, online or from a local/LAN
distribution folder.
`;

function packageDmg(appPath, outDir) {
  const dmgPath = join(outDir, DMG_NAME);
  const stageDir = mkdtempSync(join(tmpdir(), `${brand.slug}-dmg-`));
  try {
    run('ditto', [appPath, join(stageDir, APP_NAME)]);
    symlinkSync('/Applications', join(stageDir, 'Applications'));
    const installCmdPath = join(stageDir, DMG_INSTALL_COMMAND);
    writeFileSync(installCmdPath, buildDmgInstallCommand());
    chmodSync(installCmdPath, 0o755);
    writeFileSync(join(stageDir, 'README-Install.txt'), README_INSTALL);
    rmSync(dmgPath, { force: true });
    run('hdiutil', [
      'create',
      '-volname',
      APP,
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

/** The signed bytes: keys sorted, no spaces. Mirrors `canonical_manifest` in updater.rs. */
export function canonicalManifest(value) {
  if (Array.isArray(value)) return `[${value.map(canonicalManifest).join(',')}]`;
  if (value && typeof value === 'object') {
    const keys = Object.keys(value).filter((key) => value[key] !== undefined).sort();
    return `{${keys.map((key) => `${JSON.stringify(key)}:${canonicalManifest(value[key])}`).join(',')}}`;
  }
  if (typeof value === 'number' && !Number.isSafeInteger(value)) {
    throw new Error(`A manifest holds only integers, not ${value}`);
  }
  return JSON.stringify(value);
}

/** `manifest` with `keyId` and an Ed25519 `sig` over its canonical form. */
export function signManifest(manifest, privateKeyPem, keyId = DEFAULT_KEY_ID) {
  const { sig: _previous, ...rest } = manifest;
  const unsigned = { ...rest, keyId };
  const sig = cryptoSign(null, Buffer.from(canonicalManifest(unsigned)), createPrivateKey(privateKeyPem));
  return { ...unsigned, sig: sig.toString('base64') };
}

/** The raw public key, base64: what <PREFIX>_RELEASE_PUBKEY and updater.rs hold. */
export function publicKeyBase64(privateKeyPem) {
  const der = createPublicKey(createPrivateKey(privateKeyPem)).export({ type: 'spki', format: 'der' });
  return der.subarray(-32).toString('base64');
}

function readSigningKey(spec) {
  const pem = spec.startsWith('env:') ? process.env[spec.slice(4)] : readFileSync(spec, 'utf8');
  if (!pem?.trim()) throw new Error(`No signing key in ${spec}`);
  return pem;
}

/** Release notes from commit subjects: what a learner gets, in at most six lines. */
export function releaseNotes(subjects) {
  const notes = new Set();
  for (const subject of subjects) {
    const [, scope = '', text] = /^(?:feat|fix|perf)(?:\(([^)]*)\))?!?:\s*(.+)$/.exec(subject.trim()) ?? [];
    if (!text || scope.split(/[,/]/).some((part) => /^(release|ci|build|test|dev)$/i.test(part.trim()))) continue;
    const line = text.replace(/\s*\(#\d+\)/g, '').trim();
    if (line) notes.add(line.charAt(0).toUpperCase() + line.slice(1));
  }
  return [...notes].slice(0, 6).join('\n') || 'Fixes and improvements.';
}

/**
 * The first native version that has the `local_engine_*` commands this web UI calls. A live bundle
 * on anything older could not reach the engine. See `IPC_FLOOR` in `src-tauri/src/updater.rs`.
 */
export const IPC_FLOOR = '1.6.1';

/** Whether `version`, or the release a prerelease leads to, is at least `IPC_FLOOR`. */
export function meetsIpcFloor(version) {
  const parts = (v) => String(v).trim().replace(/^v/i, '').split(/[-+]/)[0].split('.').map(Number);
  const [have, floor] = [parts(version), parts(IPC_FLOOR)];
  const at = floor.findIndex((n, i) => (have[i] ?? 0) !== n);
  return at < 0 || (have[at] ?? 0) > floor[at];
}

/**
 * Default compatible native floor for live hot bundles: `major.minor.0` (e.g. `1.7.3` -> `1.7.0`),
 * never below `IPC_FLOOR`.
 */
export function defaultMinNativeVersion(version) {
  const match = /^v?(\d+)\.(\d+)/i.exec(String(version).trim());
  if (!match) return String(version).trim();
  const minor = `${match[1]}.${match[2]}.0`;
  return meetsIpcFloor(minor) ? minor : IPC_FLOOR;
}

/** Extracts the compiled module entry JS and stylesheet paths from Vite's `web/dist/index.html`. */
export function parseWebDistEntries(indexHtml) {
  const jsMatch = /<script\b[^>]*\btype=["']module["'][^>]*\bsrc=["']([^"']+)["'][^>]*>/i.exec(indexHtml)
    ?? /<script\b[^>]*\bsrc=["']([^"']+)["'][^>]*\btype=["']module["'][^>]*>/i.exec(indexHtml);
  if (!jsMatch) {
    throw new Error('Could not find <script type="module" src="..."> entry in web/dist/index.html');
  }
  const entryJs = jsMatch[1].replace(/^\/+/, '');

  const cssMatch = /<link\b[^>]*\brel=["']stylesheet["'][^>]*\bhref=["']([^"']+)["'][^>]*>/i.exec(indexHtml)
    ?? /<link\b[^>]*\bhref=["']([^"']+)["'][^>]*\brel=["']stylesheet["'][^>]*>/i.exec(indexHtml);
  const entryCss = cssMatch ? cssMatch[1].replace(/^\/+/, '') : null;

  return { entryJs, entryCss };
}

function copyTreeCollectingHashes(srcDir, destDir, relPrefix, filesMap) {
  mkdirSync(destDir, { recursive: true });
  for (const name of readdirSync(srcDir).sort()) {
    if (name.startsWith('.') || name.endsWith('.map')) continue;
    const src = join(srcDir, name);
    const dst = join(destDir, name);
    const st = lstatSync(src);
    if (st.isSymbolicLink()) continue;
    if (st.isDirectory()) {
      copyTreeCollectingHashes(src, dst, `${relPrefix}/${name}`, filesMap);
    } else if (st.isFile()) {
      copyFileSync(src, dst);
      filesMap[`${relPrefix}/${name}`] = sha256File(dst);
    }
  }
}

/** Packages `hot-bundle.tar.gz` containing `manifest.json`, `web/`, `runtime/`, and optional `skills/*.md` + `cast/cast_web.html`. */
export function packageHotBundle(
  outDir,
  {
    version,
    buildSha: sha,
    minNativeVersion,
    webDistDir = join(ROOT, 'web', 'dist'),
    assetsDir = join(ROOT, 'assets'),
    skillsDir = join(ROOT, 'skills'),
    castWebHtmlPath = join(ROOT, 'src-tauri', 'src', 'cast_web.html'),
  },
) {
  const indexPath = join(webDistDir, 'index.html');
  if (!existsSync(indexPath)) {
    throw new Error(`Missing ${indexPath}. Run \`node scripts/build-assets.mjs\` first.`);
  }
  const runtimeFiles = ['runtime.js', 'kit.js', 'kit.css', 'solve.js', 'labs.js', 'ask.js', 'stage.js', 'stage.css'];
  for (const name of runtimeFiles) {
    const p = join(assetsDir, name);
    if (!existsSync(p)) {
      throw new Error(`Missing ${p}. Run \`node scripts/build-assets.mjs\` first.`);
    }
  }

  const { entryJs, entryCss } = parseWebDistEntries(readFileSync(indexPath, 'utf8'));
  const stageDir = mkdtempSync(join(tmpdir(), `${brand.slug}-hot-`));
  const hotBundlePath = join(outDir, HOT_BUNDLE_NAME);
  try {
    const files = {};
    const tarEntries = ['manifest.json', 'web', 'runtime'];
    copyTreeCollectingHashes(webDistDir, join(stageDir, 'web'), 'web', files);
    const runtimeDest = join(stageDir, 'runtime');
    mkdirSync(runtimeDest, { recursive: true });
    for (const name of runtimeFiles) {
      const dst = join(runtimeDest, name);
      copyFileSync(join(assetsDir, name), dst);
      files[`runtime/${name}`] = sha256File(dst);
    }

    const skills = [];
    if (skillsDir && existsSync(skillsDir) && lstatSync(skillsDir).isDirectory()) {
      const mdFiles = readdirSync(skillsDir)
        .sort()
        .filter((name) => {
          if (name.startsWith('.') || !name.toLowerCase().endsWith('.md')) return false;
          const st = lstatSync(join(skillsDir, name));
          return !st.isSymbolicLink() && st.isFile() && st.size > 0;
        });
      if (mdFiles.length > 0) {
        const skillsDest = join(stageDir, 'skills');
        mkdirSync(skillsDest, { recursive: true });
        for (const name of mdFiles) {
          const dst = join(skillsDest, name);
          copyFileSync(join(skillsDir, name), dst);
          const rel = `skills/${name}`;
          files[rel] = sha256File(dst);
          skills.push(rel);
        }
        tarEntries.push('skills');
      }
    }

    let castWebHtml = null;
    if (castWebHtmlPath && existsSync(castWebHtmlPath)) {
      const st = lstatSync(castWebHtmlPath);
      if (!st.isSymbolicLink() && st.isFile() && st.size > 0) {
        const castDest = join(stageDir, 'cast');
        mkdirSync(castDest, { recursive: true });
        const dst = join(castDest, 'cast_web.html');
        copyFileSync(castWebHtmlPath, dst);
        castWebHtml = 'cast/cast_web.html';
        files[castWebHtml] = sha256File(dst);
        tarEntries.push('cast');
      }
    }

    const hotManifest = {
      version,
      buildSha: sha,
      minNativeVersion,
      entryJs,
      entryCss,
      ...(skills.length > 0 ? { skills } : {}),
      ...(castWebHtml ? { castWebHtml } : {}),
      files,
    };
    writeFileSync(join(stageDir, 'manifest.json'), `${JSON.stringify(hotManifest, null, 2)}\n`);
    rmSync(hotBundlePath, { force: true });
    run('tar', ['-czf', hotBundlePath, '-C', stageDir, ...tarEntries], {
      env: { ...process.env, COPYFILE_DISABLE: '1' },
    });
  } finally {
    rmSync(stageDir, { recursive: true, force: true });
  }

  return {
    hotBundlePath,
    hotSha256: sha256File(hotBundlePath),
    hotSize: statSync(hotBundlePath).size,
  };
}

function buildSha() {
  try {
    return execFileSync('git', ['rev-parse', '--short=12', 'HEAD'], { cwd: ROOT, encoding: 'utf8' }).trim();
  } catch {
    return 'unknown';
  }
}

/** The canonical distribution files, written to `opts.out`. `latest.json` appears last, so a
 * reader never sees a manifest whose archive is still being written. */
function produceDist(appPath, opts) {
  const outDir = opts.out;
  mkdirSync(outDir, { recursive: true });
  const archivePath = join(outDir, ARCHIVE_NAME);
  const installScriptPath = join(outDir, INSTALL_SCRIPT_NAME);
  const manifestPath = join(outDir, MANIFEST_NAME);
  const channel = opts.channel ?? (opts.seq || opts.signKey || opts.hotOnly ? 'stable' : null);
  const channelPath = channel ? join(outDir, `${channel}.json`) : null;
  // A live-only publish keeps the native half of the release before it.
  let previous = null;
  if (opts.hotOnly) {
    const from = [channelPath, manifestPath].find((p) => p && existsSync(p));
    if (!from) throw new Error(`--hot-only needs the previous ${channel}.json in ${outDir}`);
    previous = JSON.parse(readFileSync(from, 'utf8'));
    if (previous.channel && previous.channel !== channel) {
      throw new Error(`--hot-only: ${from} is a ${previous.channel} manifest, not ${channel}`);
    }
  }
  const signingKey = opts.signKey ? readSigningKey(opts.signKey) : null;
  rmSync(manifestPath, { force: true });
  if (channelPath) rmSync(channelPath, { force: true });

  const version = appVersion();
  const sha = buildSha();
  const previousNative = previous ? (previous.nativeVersion ?? previous.version) : null;
  // A prerelease sorts below its own major.minor.0, so those channels default to themselves.
  const minNativeVersion =
    opts.minNative || previousNative || (version.includes('-') ? version : defaultMinNativeVersion(version));
  if (!meetsIpcFloor(minNativeVersion)) {
    throw new Error(`minNativeVersion ${minNativeVersion} is below ${IPC_FLOOR}: older binaries lack the commands this web UI calls`);
  }

  if (!previous) {
    console.log(`[distribute] Creating ${archivePath}...`);
    run('tar', ['-czf', archivePath, '-C', dirname(appPath), APP_NAME], {
      env: { ...process.env, COPYFILE_DISABLE: '1' },
    });
  }
  console.log(`[distribute] Creating ${join(outDir, HOT_BUNDLE_NAME)} (minNativeVersion=${minNativeVersion})...`);
  const { hotBundlePath, hotSha256, hotSize } = packageHotBundle(outDir, {
    version,
    buildSha: sha,
    minNativeVersion,
  });
  let native;
  let engine = {};
  let dmgPath = join(outDir, DMG_NAME);
  if (previous) {
    const { sha256, size, url, dmgUrl, dmgSha256 } = previous;
    native = { sha256, size, url, dmgUrl, dmgSha256, nativeVersion: previousNative };
    const { engineVersion, engineUrl, engineSha256, engineSize } = previous;
    if (engineUrl) engine = { engineVersion, engineUrl, engineSha256, engineSize };
  } else {
    console.log(`[distribute] Creating ${dmgPath}...`);
    dmgPath = packageDmg(appPath, outDir);
    const archiveSha256 = sha256File(archivePath);
    console.log(`[distribute] Writing ${installScriptPath}...`);
    writeFileSync(
      installScriptPath,
      buildInstallScript({
        baseUrl: opts.baseUrl,
        archiveSha256,
        modelFiles: [],
      }),
    );
    chmodSync(installScriptPath, 0o755);
    native = {
      sha256: archiveSha256,
      size: statSync(archivePath).size,
      url: ARCHIVE_NAME,
      dmgUrl: DMG_NAME,
      dmgSha256: sha256File(dmgPath),
    };
  }

  if (opts.engine) {
    console.log(`[distribute] Creating ${join(outDir, ENGINE_ARCHIVE_NAME)}...`);
    engine = packageEngine(outDir, opts);
  }

  let manifest = {
    ...(channel ? { schemaVersion: 2, channel, seq: opts.seq ?? Math.floor(Date.now() / 1000) } : {}),
    version,
    buildSha: sha,
    ...native,
    hotUrl: HOT_BUNDLE_NAME,
    hotSha256,
    hotSize,
    ...engine,
    minNativeVersion,
    minMacos: '14.0',
    notes: opts.notes,
    publishedAt: new Date().toISOString(),
  };
  if (signingKey) {
    manifest = signManifest(manifest, signingKey, process.env[envName('RELEASE_KEY_ID')] || DEFAULT_KEY_ID);
  } else {
    console.warn(`[distribute] UNSIGNED manifest: the app takes it only with ${envName('ALLOW_UNSIGNED_LOCAL')}=1.`);
  }
  // <channel>.json and latest.json are the same bytes.
  const body = `${JSON.stringify(manifest, null, 2)}\n`;
  for (const target of [channelPath, manifestPath]) {
    if (!target) continue;
    writeFileSync(`${target}.tmp`, body);
    renameSync(`${target}.tmp`, target);
  }
  console.log(
    `[distribute] Distribution folder ready: ${outDir} (${APP} ${manifest.version}, ${manifest.buildSha}, hot=${hotSize}B)`,
  );
  return { archivePath, hotBundlePath, dmgPath, installScriptPath, manifestPath, channelPath, manifest };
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

  if (opts.hotOnly && !opts.skipBuild) {
    run(process.execPath, [join('scripts', 'build-assets.mjs')]);
  }
  const appPath = opts.hotOnly ? null : buildAppIfNeeded(opts);
  const dist = produceDist(appPath, opts);
  if (opts.airdrop) {
    console.log(`[distribute] AirDrop this disk image: ${dist.dmgPath}`);
  }
  if (opts.serve) {
    serveDistribution(dist, opts);
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
