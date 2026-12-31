#!/usr/bin/env bash
# Release a channel from our own Macs.
#
#   release-local.sh build   <nightly|beta|stable> [vX.Y.Z-beta.N]   on the build Mac, in a clean checkout
#   release-local.sh publish <dist folder> <signing key file>        on the Mac that holds the key
#
# The key never goes to the build Mac: it writes an unsigned manifest, and `publish` checks every
# file against that manifest before signing and uploading.
# <PREFIX>_RELEASE_PUBKEY (keyId=base64) must be set for both, where the prefix is the brand's
# env_prefix: DIDACTUM, or that of the BRAND_TOML overlay. `build` writes the notes from the
# commits since the last Stable, or takes RELEASE_NOTES. Publishing Stable needs the owner's word:
# OWNER_SHIPS_NOW=<version>.
set -euo pipefail
cd "$(dirname "$0")/.."
die() { echo "release: $*" >&2; exit 1; }
brand() { KEY="$1" node --input-type=module -e '
  import { readBrandConfig } from "./scripts/brand-config.mjs";
  process.stdout.write(readBrandConfig().brand[process.env.KEY]);'; }
APP_DISPLAY="$(brand display)"
PREFIX="$(brand env_prefix)"
PUBKEY_VAR="${PREFIX}_RELEASE_PUBKEY"
KEY_ID_VAR="${PREFIX}_RELEASE_KEY_ID"
[[ -n "$APP_DISPLAY" && -n "$PREFIX" ]] || die "brand.toml names no app"
[[ -n "${!PUBKEY_VAR:-}" ]] || die "$PUBKEY_VAR is not set"
# The macOS SDK the released app reports. It decides how macOS draws and treats the app, so it
# changes on purpose, never because the build Mac was updated.
APP_SDK=15.5
BETA_RE='^v([0-9]+\.[0-9]+\.[0-9]+)-beta\.[0-9]+$'

build() {
  local channel="$1" tag="${2:-}" base version seq min=()
  [[ -z "$(git status --porcelain)" ]] || die "the checkout is not clean"
  [[ "$(node -v)" == v22.* ]] || die "Node 22 is required, found $(node -v)"
  seq="$(date +%s)"
  [[ -x "${DADE_SERVER_BIN:-}" ]] || die "set DADE_SERVER_BIN to a release build of dade-server"
  case "$channel" in
    nightly)
      base="$(node -p "require('./src-tauri/tauri.conf.json').version.split('-')[0]")"
      version="$(BASE="$base" node -p 'const [a,b,c]=process.env.BASE.split(".").map(Number); [a,b,c+1].join(".")')-nightly.$seq" ;;
    beta|stable)
      [[ "$tag" =~ $BETA_RE ]] || die "not a beta tag: $tag"
      version="${tag#v}"
      if [[ "$channel" == stable ]]; then version="${BASH_REMATCH[1]}"; min=(--min-native "$version"); fi
      [[ "$(git rev-parse HEAD)" == "$(git rev-parse "$tag^{commit}")" ]] || die "HEAD is not $tag" ;;
    *) die "unknown channel: $channel" ;;
  esac
  local last_stable notes
  git fetch --quiet --tags
  last_stable="$(git tag --list 'v*' --merged HEAD --sort=-v:refname | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | grep -vx "v$version" | head -1 || true)"
  notes="$(SUBJECTS="$(git log --no-merges --max-count=500 --format=%s "${last_stable:+$last_stable..}HEAD")" node --input-type=module -e '
    import { releaseNotes } from "./scripts/distribute-local.mjs";
    const { RELEASE_NOTES, SUBJECTS } = process.env;
    process.stdout.write(RELEASE_NOTES || releaseNotes(SUBJECTS.split("\n")));')"
  npm ci --no-audit --no-fund; npm ci --prefix runtime --no-audit --no-fund; npm ci --prefix web --no-audit --no-fund
  VERSION="$version" node --input-type=module -e '
    import { readFileSync, writeFileSync } from "node:fs";
    const v = process.env.VERSION;
    for (const [file, re, to] of [
      ["src-tauri/tauri.conf.json", /("version":\s*")[^"]+"/, `$1${v}"`],
      ["Cargo.toml", /^version = "[^"]+"/m, `version = "${v}"`],
    ]) writeFileSync(file, readFileSync(file, "utf8").replace(re, to));'
  cargo update --workspace
  rm -rf dist target/release/bundle/macos
  node scripts/distribute-local.mjs --dist --out dist/first
  local app=target/release/bundle/macos/"$APP_DISPLAY".app bin
  for bin in "$app"/Contents/MacOS/*; do
    [[ -f "$bin" ]] || continue
    local min_os; min_os="$(xcrun vtool -show-build "$bin" | awk '/minos/{print $2; exit}')"
    xcrun vtool -set-build-version macos "$min_os" "$APP_SDK" -replace -output "$bin.sdk" "$bin"
    chmod +x "$bin.sdk"; mv "$bin.sdk" "$bin"
  done
  rm -rf dist
  # Signs the changed binaries again and packages them.
  node scripts/distribute-local.mjs --dist --skip-build --out dist --channel "$channel" --seq "$seq" \
    --notes "$notes" ${min[@]+"${min[@]}"}
  codesign --verify --deep --strict "$app"
  for bin in "$app"/Contents/MacOS/*; do
    [[ -f "$bin" ]] || continue
    [[ "$(xcrun vtool -show-build "$bin" | awk '/sdk/{print $2; exit}')" == "$APP_SDK" ]] || die "$bin does not report SDK $APP_SDK"
  done
  git rev-parse HEAD > dist/commit
  [[ -z "$tag" ]] || echo "$tag" > dist/tag
  echo "BUILT $channel $version $(cat dist/commit)"
}

publish() {
  local dist="$1" key="$2" file channel version sha tag="" rolling assets notes
  file=""
  for channel in nightly beta stable; do
    [[ -f "$dist/$channel.json" ]] || continue
    [[ -z "$file" ]] || die "more than one channel manifest in $dist"
    file="$dist/$channel.json"
  done
  [[ -n "$file" ]] || die "no channel manifest in $dist"
  channel="$(basename "$file" .json)"
  sha="$(cat "$dist/commit")"
  [[ ! -f "$dist/tag" ]] || tag="$(cat "$dist/tag")"
  version="$(FILE="$file" node -p 'JSON.parse(require("fs").readFileSync(process.env.FILE, "utf8")).version')"
  # Asked before anything is signed.
  [[ "$channel" != stable || "${OWNER_SHIPS_NOW:-}" == "$version" ]] || die "Stable needs the owner's word: OWNER_SHIPS_NOW=$version"
  DIST="$dist" FILE="$file" KEY="$key" SHA="$sha" TRUSTED="${!PUBKEY_VAR}" KEY_ID="${!KEY_ID_VAR:-}" node --input-type=module -e '
    import { readFileSync, statSync, writeFileSync } from "node:fs";
    import { createHash } from "node:crypto";
    import { ARCHIVE_NAME, buildInstallScript, DEFAULT_KEY_ID, DMG_NAME, parseArgs, publicKeyBase64, signManifest } from "./scripts/distribute-local.mjs";
    const { DIST, FILE, KEY, SHA, TRUSTED: trusted } = process.env;
    const id = process.env.KEY_ID || DEFAULT_KEY_ID;
    const pem = readFileSync(KEY, "utf8");
    const m = JSON.parse(readFileSync(FILE, "utf8"));
    const fail = (why) => { console.error(`release: ${why}`); process.exit(1); };
    if (!trusted.split(",").includes(`${id}=${publicKeyBase64(pem)}`)) fail("the app does not trust this key");
    if (!/^[0-9a-f]{40}$/.test(SHA)) fail(`${SHA} is not a commit`);
    if (!/^[0-9a-f]{7,40}$/.test(m.buildSha) || !SHA.startsWith(m.buildSha)) fail(`manifest is for "${m.buildSha}", not ${SHA}`);
    const uploaded = { url: ARCHIVE_NAME, dmgUrl: DMG_NAME, hotUrl: "hot-bundle.tar.gz" };
    for (const [key, name] of Object.entries(uploaded)) if (m[key] !== name) fail(`${key} is ${m[key]}, not ${name}`);
    for (const [name, sum, size] of [[m.url, m.sha256, m.size], [m.dmgUrl, m.dmgSha256], [m.hotUrl, m.hotSha256, m.hotSize]]) {
      const path = `${DIST}/${name}`;
      if (createHash("sha256").update(readFileSync(path)).digest("hex") !== sum) fail(`${name} does not match its hash`);
      if (size !== undefined && statSync(path).size !== size) fail(`${name} does not match its size`);
    }
    const script = buildInstallScript({ baseUrl: parseArgs([]).baseUrl, archiveSha256: m.sha256 });
    if (!readFileSync(`${DIST}/install.sh`).equals(Buffer.from(script))) fail("install.sh is not the one this release builds");
    const body = `${JSON.stringify(signManifest({ ...m, publishedAt: new Date().toISOString() }, pem, id), null, 2)}\n`;
    writeFileSync(FILE, body);
    writeFileSync(`${DIST}/latest.json`, body);'
  notes="$(FILE="$file" node -p 'JSON.parse(require("fs").readFileSync(process.env.FILE, "utf8")).notes')"
  assets=("$dist"/hot-bundle.tar.gz "$dist/$APP_DISPLAY.app.tar.gz" "$dist/$APP_DISPLAY-Installer.dmg" "$dist"/install.sh)
  if [[ -n "${DRY_RUN:-}" ]]; then echo "WOULD PUBLISH $channel $version $sha"; return; fi
  rolling="channel-$channel"
  gh release view "$rolling" >/dev/null 2>&1 || gh release create "$rolling" --target "$sha" --prerelease --latest=false \
    --title "$channel channel" --notes "Rolling files for the $channel update channel."
  # Files first, the manifest last: nobody reads a manifest ahead of its files.
  gh release upload "$rolling" "${assets[@]}" --clobber
  gh release upload "$rolling" "$file" --clobber
  if [[ "$channel" == beta ]]; then
    gh release create "$tag" "${assets[@]}" "$file" --verify-tag --prerelease --latest=false --title "$tag" --notes "$notes"
  elif [[ "$channel" == stable ]]; then
    gh release create "v$version" "${assets[@]}" "$dist/latest.json" --target "$sha" --latest --title "v$version" --notes "$notes"
  fi
  echo "PUBLISHED $channel $version $sha"
}

case "${1:-}" in
  build) shift; build "$@" ;;
  publish) shift; publish "$@" ;;
  *) sed -n '2,12p' "$0"; exit 1 ;;
esac
