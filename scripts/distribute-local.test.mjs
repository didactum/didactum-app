import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { productConfig } from './brand-config.mjs';
import { infoPlistOverlay, tauriOverlay } from './bundle-overlay.mjs';
import { defaultMinNativeVersion, meetsIpcFloor, packageEngine, vendorDadeServer } from './distribute-local.mjs';

const skip = process.platform !== 'darwin' && 'needs cc and otool';
const host = (...parts) => ['', ...parts].join('/');

/** An engine build folder and an empty app bundle. */
function fixture() {
  const root = mkdtempSync(join(tmpdir(), 'vendor-dade-'));
  const build = join(root, 'build');
  const macos = join(root, 'Didactum.app', 'Contents', 'MacOS');
  mkdirSync(join(build, 'lib'), { recursive: true });
  mkdirSync(macos, { recursive: true });
  writeFileSync(join(root, 'lib.c'), 'int answer(void) { return 42; }\n');
  writeFileSync(join(root, 'main.c'), 'int answer(void); int main(void) { return answer() != 42; }\n');
  writeFileSync(join(root, 'alone.c'), 'int main(void) { return 0; }\n');
  return { root, build, macos, bin: join(build, 'dade-server') };
}

const cc = (args) => execFileSync('cc', args, { stdio: 'pipe' });

/** `dade-server` linked to `lib/<at>`, which is known by `installName`. */
function engine({ root, build, bin }, { installName, rpaths = [], at = 'libanswer.dylib' }) {
  const dylib = join(build, 'lib', at);
  mkdirSync(join(dylib, '..'), { recursive: true });
  cc(['-dynamiclib', join(root, 'lib.c'), '-install_name', installName, '-o', dylib]);
  cc([join(root, 'main.c'), dylib, ...rpaths.map((r) => `-Wl,-rpath,${r}`), '-o', bin]);
  return { DADE_SERVER_BIN: bin };
}

test('a missing DADE_SERVER_BIN is refused', { skip }, () => {
  const { macos, bin } = fixture();
  assert.throws(() => vendorDadeServer(macos, {}), /Missing dade-server/);
  assert.throws(() => vendorDadeServer(macos, { DADE_SERVER_BIN: bin }), /Missing dade-server/);
});

test('a library loaded from the build Mac is refused', { skip }, () => {
  const f = fixture();
  const env = engine(f, { installName: host('opt', 'x', 'libanswer.dylib') });
  assert.throws(() => vendorDadeServer(f.macos, env), /not self-contained.*opt/);
  assert.equal(existsSync(join(f.macos, 'dade-server')), false);
});

test('a host LC_RPATH is refused, in the binary and in a nested library', { skip }, () => {
  for (const dir of [host('opt', 'x'), host('usr', 'local', 'lib'), host('Users', 'someone')]) {
    const f = fixture();
    const env = engine(f, {
      installName: '@rpath/libanswer.dylib',
      rpaths: ['@loader_path/lib', dir],
    });
    assert.throws(() => vendorDadeServer(f.macos, env), /not self-contained/, dir);
  }
  const f = fixture();
  const env = engine(f, { installName: '@rpath/libanswer.dylib', rpaths: ['@loader_path/lib'] });
  mkdirSync(join(f.build, 'lib', 'deep'));
  cc(['-dynamiclib', join(f.root, 'lib.c'), `-Wl,-rpath,${host('opt', 'x')}`,
    '-o', join(f.build, 'lib', 'deep', 'libdeep.dylib')]);
  assert.throws(() => vendorDadeServer(f.macos, env), /libdeep\.dylib is not self-contained/);
});

test('an @rpath name no bundled file answers is refused', { skip }, () => {
  // No rpath at all, one that leaves the bundle, and a name at a path the file is not at.
  for (const [installName, rpaths] of [
    ['@rpath/libanswer.dylib', []],
    ['@rpath/libanswer.dylib', ['@loader_path/../../..']],
    ['@rpath/sub/libanswer.dylib', ['@loader_path/lib']],
  ]) {
    const f = fixture();
    const env = engine(f, { installName, rpaths });
    assert.throws(() => vendorDadeServer(f.macos, env), /no bundled file resolves/, installName);
    assert.equal(existsSync(join(f.macos, 'dade-server')), false);
  }
});

test('a self-contained build lands where its rpath looks, and runs', { skip }, () => {
  for (const [rpath, dir] of [
    ['@loader_path/lib', 'MacOS/lib'],
    ['@loader_path/../lib', 'lib'],
    ['@executable_path/../Frameworks', 'Frameworks'],
  ]) {
    const f = fixture();
    const env = engine(f, { installName: '@rpath/libanswer.dylib', rpaths: [rpath] });
    writeFileSync(join(f.build, 'lib', 'mlx.metallib'), 'kernels');
    const dest = vendorDadeServer(f.macos, env);
    const lib = join(f.macos, '..', dir);
    assert.ok(existsSync(join(lib, 'libanswer.dylib')), dir);
    assert.equal(readFileSync(join(lib, 'mlx.metallib'), 'utf8'), 'kernels');
    // Unsigned data may sit only in a folder `codesign` does not treat as code.
    assert.equal(lstatSync(join(lib, 'mlx.metallib')).isSymbolicLink(), dir !== 'lib');
    execFileSync(dest);
  }
});

test('a build with no lib folder is taken as it is', { skip }, () => {
  const f = fixture();
  cc([join(f.root, 'alone.c'), '-o', f.bin]);
  execFileSync(vendorDadeServer(f.macos, { DADE_SERVER_BIN: f.bin }));
});

test('an engine published on its own unpacks to one that runs, with its libraries beside it', { skip }, () => {
  const f = fixture();
  writeFileSync(join(f.root, 'main.c'), '#include <stdio.h>\nint answer(void);\nint main(void) { printf("dade-server 1.2.3\\n"); return answer() != 42; }\n');
  const env = engine(f, { installName: '@rpath/libanswer.dylib', rpaths: ['@loader_path/lib'] });
  writeFileSync(join(f.build, 'lib', 'mlx.metallib'), 'kernels');
  const { engineVersion, engineUrl, engineSize } = packageEngine(f.root, {}, env);
  assert.equal(engineVersion, '1.2.3');
  assert.ok(engineSize > 0);
  const out = join(f.root, 'out');
  mkdirSync(out);
  execFileSync('tar', ['-xzf', join(f.root, engineUrl), '-C', out]);
  assert.equal(execFileSync(join(out, 'dade-server'), { encoding: 'utf8' }), 'dade-server 1.2.3\n');
  assert.ok(lstatSync(join(out, 'lib', 'mlx.metallib')).isFile(), 'the file itself, not a link out of the folder');
});

test('a live bundle is never offered to a binary without its engine commands', () => {
  // Binaries through 1.6.0 lack the `local_engine_*` commands.
  const defaults = ['1.6.0', '1.6.1', '1.6.4', '1.7.3', '2.0.1'].map(defaultMinNativeVersion);
  assert.deepEqual(defaults, ['1.6.1', '1.6.1', '1.6.1', '1.7.0', '2.0.0']);
  assert.deepEqual(['1.5.9', '1.6.0', '1.6.0-beta.2'].filter(meetsIpcFloor), []);
  assert.ok(['1.6.1-nightly.5', 'v1.6.1', '1.10.0', '2.0.0'].every(meetsIpcFloor));
});

test('only a brand that sells licences opens its own links', () => {
  const tracked = readFileSync(new URL('../src-tauri/Info.plist', import.meta.url), 'utf8');
  const brand = { slug: 'acme', display: 'Acme', reverse_dns: 'test.acme' };
  const schemes = (product) => {
    const file = join(mkdtempSync(join(tmpdir(), 'plist-')), 'Info.plist');
    writeFileSync(file, infoPlistOverlay({ brand, product }, tracked));
    const plist = JSON.parse(execFileSync('plutil', ['-convert', 'json', '-o', '-', file], { encoding: 'utf8' }));
    return plist.CFBundleURLTypes?.flatMap((type) => type.CFBundleURLSchemes);
  };
  for (const modes of [['study', 'chat'], ['chat', 'tasks']]) {
    assert.equal(schemes({ modes, licenseEnabled: false }), undefined);
    assert.deepEqual(schemes({ modes, licenseEnabled: true }), ['acme']);
  }
});

test('the bundle of a brand without study mode names neither Didactum nor its subject', () => {
  const brand = { slug: 'acme', display: 'Acme', reverse_dns: 'test.acme' };
  const config = { brand, product: productConfig({ profile: 'personal' }) };
  const tracked = (name) => readFileSync(new URL(`../src-tauri/${name}`, import.meta.url), 'utf8');
  const conf = JSON.parse(tracked('tauri.conf.json'));
  const overlay = tauriOverlay(config, conf, { icons: [], infoPlist: 'Info.plist' });
  // What Tauri ends up with: the overlay's keys over the tracked ones.
  const merged = JSON.stringify({ ...conf, ...overlay, bundle: { ...conf.bundle, ...overlay.bundle } });
  const plist = infoPlistOverlay(config, tracked('Info.plist'));
  assert.doesNotMatch(merged + plist, /didactum|tutor|flashcard|study/i);
  // Every text of the tracked plist that says so is replaced, not left beside the new ones.
  for (const [, key, value] of tracked('Info.plist').matchAll(/^\t<key>(\w+)<\/key>\n([\s\S]*?)(?=^\t<key>|^<\/dict>)/gm)) {
    if (/didactum/i.test(value)) assert.ok(plist.includes(`<key>${key}</key>`), key);
  }
});
