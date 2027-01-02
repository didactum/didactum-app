// The app bundle of an overlay brand (`BRAND_TOML=<path>`): its name, identifier, icons,
// permission texts and Services, as a config for `tauri build --config`. Everything is written
// to a folder of its own, so no tracked file changes. Didactum's own build needs none of this.
//
//   node scripts/bundle-overlay.mjs <new folder>   write the overlay there, print its config path
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { brandTomlPath, castService, markSvg, readBrandConfig } from './brand-config.mjs';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const TAURI = join(ROOT, 'src-tauri');
const ICONS = ['32x32.png', '128x128.png', '128x128@2x.png', 'icon.icns', 'icon.png'];

const xml = (text) => text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
const branded = (text, brand) => text.replace(/\bDidactum\b/g, brand.display);

/** Laid over tauri.conf.json (a JSON merge patch: `null` removes, a list replaces). */
export function tauriOverlay({ brand, product }, conf, { icons, infoPlist }) {
  const study = product.modes.includes('study');
  return {
    productName: brand.display,
    mainBinaryName: brand.slug,
    identifier: `${brand.reverse_dns}.desktop`,
    app: {
      windows: conf.app.windows.map((window) => ({ ...window, title: brand.display })),
      security: { csp: conf.app.security.csp.replaceAll('didactum-hot:', `${brand.slug}-hot:`) },
    },
    bundle: {
      icon: icons,
      macOS: { infoPlist },
      ...(study ? {} : { fileAssociations: null }),
    },
  };
}

/** `<slug>://`, for the invite and activation links of a brand that sells licences. The empty
 * list takes the tracked scheme away from one that does not. */
function urlScheme({ brand, product }) {
  if (!product.licenseEnabled) return '\t<key>CFBundleURLTypes</key>\n\t<array/>\n';
  return `\t<key>CFBundleURLTypes</key>
	<array>
		<dict>
			<key>CFBundleURLName</key>
			<string>${xml(brand.reverse_dns)}</string>
			<key>CFBundleURLSchemes</key>
			<array>
				<string>${xml(brand.slug)}</string>
			</array>
		</dict>
	</array>
`;
}

/** Merged over src-tauri/Info.plist, which Tauri always reads: every key naming Didactum. */
export function infoPlistOverlay(config, tracked) {
  const { brand, product } = config;
  if (product.modes.includes('study')) {
    return branded(tracked, brand)
      .replace('_didactum-cast._tcp', castService(brand.slug))
      .replace(/\t<key>CFBundleURLTypes<\/key>\n\t<array>[\s\S]*?\n\t<\/array>\n/, '')
      .replace(/<\/dict>\s*<\/plist>\s*$/, () => `${urlScheme(config)}</dict>\n</plist>\n`);
  }
  const usage = {
    NSSpeechRecognitionUsageDescription: `${brand.display} turns what you say into text on this Mac.`,
    NSMicrophoneUsageDescription: `${brand.display} listens only while you dictate.`,
    NSLocalNetworkUsageDescription: `${brand.display} connects to model servers on your network.`,
  };
  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
${Object.entries(usage)
  .map(([key, text]) => `\t<key>${key}</key>\n\t<string>${xml(text)}</string>`)
  .join('\n')}
	<key>NSBonjourServices</key>
	<array/>
	<key>NSServices</key>
	<array/>
${urlScheme(config)}</dict>
</plist>
`;
}

function brandIcons(brand, dir) {
  const out = join(dir, 'icons');
  mkdirSync(out);
  if (brand.icon_dir) {
    const from = resolve(dirname(brandTomlPath()), brand.icon_dir);
    for (const name of ICONS) copyFileSync(join(from, name), join(out, name));
  } else {
    const mark = join(dir, 'mark.svg');
    writeFileSync(mark, markSvg(brand, { margin: 100 }));
    execFileSync('npx', ['tauri', 'icon', mark, '--output', out], { cwd: ROOT, stdio: ['ignore', 'ignore', 'inherit'] });
  }
  return ICONS.map((name) => join(out, name));
}

/** Writes the overlay into `dir`, which must not exist, and returns the config's path. */
export function writeBundleOverlay(dir, config = readBrandConfig()) {
  mkdirSync(dir);
  const infoPlist = join(dir, 'Info.plist');
  writeFileSync(infoPlist, infoPlistOverlay(config, readFileSync(join(TAURI, 'Info.plist'), 'utf8')));
  const conf = JSON.parse(readFileSync(join(TAURI, 'tauri.conf.json'), 'utf8'));
  const overlay = tauriOverlay(config, conf, { icons: brandIcons(config.brand, dir), infoPlist });
  const path = join(dir, 'tauri.json');
  writeFileSync(path, `${JSON.stringify(overlay, null, 2)}\n`);
  return path;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  if (!process.argv[2]) throw new Error('Usage: BRAND_TOML=<path> node scripts/bundle-overlay.mjs <new folder>');
  console.log(writeBundleOverlay(resolve(process.argv[2])));
}
