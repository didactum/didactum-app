// The one reader of brand.toml for the JS build. `crates/protocol/build.rs` mirrors it for Rust.
// `BRAND_TOML=<path>` builds an overlay without editing this repository.
import { readFileSync } from 'node:fs';
import { dirname, isAbsolute, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');

export const PROFILES = {
  education: { modes: ['study', 'chat', 'code'], default_mode: 'study', tagline: 'A teacher at the board, offline.' },
  personal: { modes: ['chat', 'code'], default_mode: 'chat', tagline: 'Your models, on your Mac.' },
};

export const brandTomlPath = () => (process.env.BRAND_TOML ? resolve(process.env.BRAND_TOML) : join(ROOT, 'brand.toml'));

function parseValue(raw, line) {
  if (raw === 'true' || raw === 'false') return raw === 'true';
  if (/^\d+$/.test(raw)) return Number(raw);
  const string = /^"([^"\\]*)"$/.exec(raw);
  if (string) return string[1];
  const list = /^\[(.*)\]$/.exec(raw);
  if (list) return list[1].split(',').map((v) => v.trim()).filter(Boolean).map((v) => parseValue(v, line));
  throw new Error(`brand.toml: unreadable value in: ${line}`);
}

/** `{ brand: {...}, product: {...} }` from the flat subset of TOML brand.toml uses. */
export function parseBrandToml(raw) {
  const out = { brand: {}, product: {} };
  let section = null;
  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith('#')) continue;
    const header = /^\[(\w+)\]$/.exec(trimmed);
    if (header) {
      section = header[1];
      continue;
    }
    if (section !== 'brand' && section !== 'product') continue;
    const match = /^(\w+)\s*=\s*(.+)$/.exec(trimmed);
    if (!match) throw new Error(`brand.toml line must be key = value: ${trimmed}`);
    out[section][match[1]] = parseValue(match[2], trimmed);
  }
  return out;
}

/** The canonical base64 of exactly 32 bytes. Mirrors `is_key_32` in crates/protocol/build.rs. */
const KEY_32 = /^[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=$/;

/** What a build without study mode may offer to make in a chat. Mirrors crates/protocol/build.rs. */
export const PRODUCERS = ['diagrams', 'slides', 'cheatsheets', 'notebooks', 'stage'];

/** `fast_badge_icon`: an SVG inside brand.toml's folder (e.g. `mark.svg` or `icons/mark.svg`), inlined. */
function badgeIcon(name, dir) {
  if (!name) return '';
  if (!dir || isAbsolute(name) || name.includes('\\') || !name.endsWith('.svg')) {
    throw new Error('product.fast_badge_icon must name a relative .svg file inside brand.toml’s folder');
  }
  const base = resolve(dir);
  const full = resolve(base, name);
  const rel = relative(base, full);
  if (!rel || rel.startsWith('..') || isAbsolute(rel)) {
    throw new Error('product.fast_badge_icon must stay inside brand.toml’s folder');
  }
  return `data:image/svg+xml,${encodeURIComponent(readFileSync(full, 'utf8').trim())}`;
}

/** The `[product]` table with defaults filled in, refused when it cannot build. */
export function productConfig(table, dir) {
  const profile = table.profile ?? 'education';
  const preset = PROFILES[profile];
  if (!preset) throw new Error(`product.profile must be one of ${Object.keys(PROFILES).join(', ')}`);
  const product = {
    profile,
    modes: table.modes ?? preset.modes,
    defaultMode: table.default_mode ?? preset.default_mode,
    licenseEnabled: table.license_enabled ?? false,
    licensePublicKeyB64: table.license_public_key_b64 ?? '',
    licensePrefix: table.license_prefix ?? '',
    telemetryUrl: table.telemetry_url ?? '',
    apiBase: (table.api_base ?? '').replace(/\/+$/, ''),
    releaseChannelBase: (table.release_channel_base ?? '').replace(/\/+$/, ''),
    tagline: table.tagline ?? preset.tagline,
    gatewayPort: table.gateway_port ?? 18420,
    systemPrompt: (table.system_prompt ?? '').trim(),
    optionalProducers: table.optional_producers ?? [],
    portalUrl: (table.portal_url ?? '').replace(/\/+$/, ''),
    fastBadgeTokS: table.fast_badge_tok_s ?? 100,
    fastBadgeLabel: table.fast_badge_label ?? 'Fast',
    fastBadgeIcon: badgeIcon(table.fast_badge_icon, dir),
  };
  const known = ['study', 'chat', 'tasks', 'code'];
  if (!product.modes.includes('chat') || product.modes.some((m) => !known.includes(m))) {
    throw new Error('product.modes must include "chat" and name only study, chat, tasks, code');
  }
  if (!product.modes.includes(product.defaultMode)) throw new Error('product.default_mode must be one of product.modes');
  const key = product.licensePublicKeyB64;
  if (!KEY_32.test(key) && (key || product.licenseEnabled)) {
    throw new Error('product.license_public_key_b64 must be the base64 of a 32-byte Ed25519 key');
  }
  if (product.licensePrefix && !/^[A-Z]{2,6}1$/.test(product.licensePrefix)) {
    throw new Error('product.license_prefix must match ^[A-Z]{2,6}1$');
  }
  for (const url of [product.apiBase, product.releaseChannelBase, product.telemetryUrl, product.portalUrl]) {
    if (url && !url.startsWith('https://')) throw new Error(`product URLs must be https: ${url}`);
  }
  if (!Number.isInteger(product.gatewayPort) || product.gatewayPort < 1024 || product.gatewayPort > 65535) {
    throw new Error('product.gateway_port must be 1024..65535');
  }
  if (!Array.isArray(product.optionalProducers) || product.optionalProducers.some((p) => !PRODUCERS.includes(p))) {
    throw new Error(`product.optional_producers must name only ${PRODUCERS.join(', ')}`);
  }
  if (!Number.isInteger(product.fastBadgeTokS) || product.fastBadgeTokS < 1) {
    throw new Error('product.fast_badge_tok_s must be a whole number above 0');
  }
  if (typeof product.fastBadgeLabel !== 'string' || !product.fastBadgeLabel || [...product.fastBadgeLabel].length > 24) {
    throw new Error('product.fast_badge_label must be 1..=24 characters');
  }
  return product;
}

/** The Bonjour service of this brand's own cast. Mirrors `cast_service` in crates/protocol/build.rs. */
export const castService = (slug) => `_${slug.slice(0, 10).replace(/-+$/, '')}-cast._tcp`;

const COLORS = { ACCENT: 'accent_color', SURFACE: 'surface_color', PAPER: 'paper_color', WOOD: 'wood_color' };

function brandColors(b) {
  return Object.fromEntries(
    Object.entries(COLORS).map(([name, key]) => {
      if (!/^#[0-9A-Fa-f]{6}$/.test(b[key] ?? '')) throw new Error(`brand.${key} must be #RRGGBB`);
      return [`${name}_COLOR`, b[key]];
    }),
  );
}

/** The mark of a brand without artwork of its own: a ring in its colours. */
export function markSvg(b, { margin = 0 } = {}) {
  const { ACCENT_COLOR: ring, SURFACE_COLOR: ground } = brandColors(b);
  const side = 1024 - 2 * margin;
  return (
    `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">` +
    `<rect x="${margin}" y="${margin}" width="${side}" height="${side}" rx="${Math.round(side * 0.225)}" fill="${ground}"/>` +
    `<circle cx="512" cy="512" r="${Math.round(side * 0.24)}" fill="none" stroke="${ring}" stroke-width="${Math.round(side * 0.12)}"/></svg>`
  );
}

/** The subset of protocol/build.rs's brand constants the TypeScript code reads, and the colours. */
export function brandConstants(b) {
  return {
    ...brandColors(b),
    DATA_ATTR_PREFIX: `data-${b.slug}-`,
    DISPLAY: b.display,
    DOMAIN_INVALID: b.domain_invalid,
    ENV_PREFIX: b.env_prefix,
    FAULT_ACTION: `${b.slug}:fault`,
    HEADER_OFFSET: `x-${b.slug}-offset`,
    HEADER_SITE: `x-${b.slug}-site`,
    HOT_SCHEME: `${b.slug}-hot`,
    MARK_URI: `data:image/svg+xml,${encodeURIComponent(markSvg(b))}`,
    IDB_NAME: `${b.slug}-outbox`,
    MESSAGE_ACTION: `${b.slug}:message`,
    MSG_PREFIX: `${b.slug}:`,
    REVERSE_DNS: b.reverse_dns,
    RUNTIME_BOOT_GLOBAL: `__${b.env_prefix}__`,
    RUNTIME_GLOBAL: b.display,
    RUNTIME_PATH_PREFIX: `/__${b.slug}`,
    SLUG: b.slug,
    STORAGE_KEY_PREFIX: `${b.slug}.`,
  };
}

export function generatedBrandTs({ brand, product }) {
  const value = brandConstants(brand);
  const fields = Object.entries(value)
    .map(([k, v]) => `export const ${k} = ${JSON.stringify(v)} as const;`)
    .join('\n');
  return (
    `// @generated by scripts/build-assets.mjs from brand.toml — DO NOT EDIT\n` +
    `${fields}\nexport const BRAND = {\n${Object.keys(value).map((k) => `  ${k},`).join('\n')}\n} as const;\n` +
    `export type AppMode = 'study' | 'chat' | 'tasks' | 'code';\n` +
    `export interface ProductConfig {\n` +
    `  profile: 'education' | 'personal';\n  modes: readonly AppMode[];\n  defaultMode: AppMode;\n` +
    `  licenseEnabled: boolean;\n  licensePublicKeyB64: string;\n  licensePrefix: string;\n  telemetryUrl: string;\n  apiBase: string;\n  releaseChannelBase: string;\n` +
    `  tagline: string;\n  gatewayPort: number;\n  systemPrompt: string;\n` +
    `  optionalProducers: readonly (${PRODUCERS.map((p) => `'${p}'`).join(' | ')})[];\n` +
    `  portalUrl: string;\n  fastBadgeTokS: number;\n  fastBadgeLabel: string;\n  fastBadgeIcon: string;\n}\n` +
    `export const PRODUCT: ProductConfig = ${JSON.stringify(product, null, 2)};\n`
  );
}

export function readBrandConfig(path = brandTomlPath()) {
  const { brand, product } = parseBrandToml(readFileSync(path, 'utf8'));
  return { brand, product: productConfig(product, dirname(path)) };
}
