#!/usr/bin/env bash
# Release a channel from our own Macs, with the rules of .github/workflows/release-channels.yml.
#
#   release-local.sh build   <nightly|beta|stable> [vX.Y.Z-beta.N]   on the build Mac, in a clean checkout
#   release-local.sh publish <dist folder> <signing key file>        on the Mac that holds the key
#
# The key never goes to the build Mac: it writes an unsigned manifest, and `publish` checks every
# file against that manifest before signing and uploading.
# DIDACTUM_RELEASE_PUBKEY (keyId=base64) must be set for both.
set -euo pipefail
cd "$(dirname "$0")/.."
die() { echo "release: $*" >&2; exit 1; }
[[ -n "${DIDACTUM_RELEASE_PUBKEY:-}" ]] || die "DIDACTUM_RELEASE_PUBKEY is not set"
# The macOS SDK the released app reports. It decides how macOS draws and treats the app, so it
# changes on purpose, never because the build Mac was updated.
APP_SDK=15.5
BETA_RE='^v([0-9]+\.[0-9]+\.[0-9]+)-beta\.[0-9]+$'

build() {
  local channel="$1" tag="${2:-}" base version seq min=()
  [[ -z "$(git status --porcelain)" ]] || die "the checkout is not clean"
  [[ "$(node -v)" == v22.* ]] || die "Node 22 is required, found $(node -v)"
  seq="$(date +%s)"
  case "$channel" in
    nightly)
      base="$(node -p "require('./src-tauri/tauri.conf.json').version.split('-')[0]")"
      version="$(node -p "const [a,b,c]='$base'.split('.').map(Number); [a,b,c+1].join('.')")-nightly.$seq" ;;
    beta|stable)
      [[ "$tag" =~ $BETA_RE ]] || die "not a beta tag: $tag"
      version="${tag#v}"
      if [[ "$channel" == stable ]]; then version="${BASH_REMATCH[1]}"; min=(--min-native "$version"); fi
      [[ "$(git rev-parse HEAD)" == "$(git rev-parse "$tag^{commit}")" ]] || die "HEAD is not $tag" ;;
    *) die "unknown channel: $channel" ;;
  esac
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
  local app=target/release/bundle/macos/Didactum.app bin
  for bin in "$app"/Contents/MacOS/*; do
    local min_os; min_os="$(xcrun vtool -show-build "$bin" | awk '/minos/{print $2; exit}')"
    xcrun vtool -set-build-version macos "$min_os" "$APP_SDK" -replace -output "$bin.sdk" "$bin"
    chmod +x "$bin.sdk"; mv "$bin.sdk" "$bin"
  done
  rm -rf dist
  # Signs the changed binaries again and packages them.
  node scripts/distribute-local.mjs --dist --skip-build --out dist --channel "$channel" --seq "$seq" \
    --notes "$(git log -1 --format=%s)" ${min[@]+"${min[@]}"}
  codesign --verify --deep --strict "$app"
  for bin in "$app"/Contents/MacOS/*; do
    [[ "$(xcrun vtool -show-build "$bin" | awk '/sdk/{print $2; exit}')" == "$APP_SDK" ]] || die "$bin does not report SDK $APP_SDK"
  done
  git rev-parse HEAD > dist/commit
  [[ -z "$tag" ]] || echo "$tag" > dist/tag
  echo "BUILT $channel $version $(cat dist/commit)"
}

stable_gate() {
  local tag="$1" last soak last_tag
  last="$(gh release list --exclude-drafts --exclude-pre-releases --limit 1 --json tagName,publishedAt)"
  soak="$(gh release view "$tag" --json publishedAt || echo '{}')"
  last_tag="$(node -p "($last)[0]?.tagName ?? ''")"
  SUBJECTS="$(git log --format=%s "${last_tag:+$last_tag..}$tag")" LAST="$last" SOAK="$soak" node --input-type=module -e '
    import { countUserFacing, stablePromotionGate } from "./scripts/distribute-local.mjs";
    const hours = (iso) => (Date.now() - Date.parse(iso)) / 3_600_000;
    const last = JSON.parse(process.env.LAST)[0];
    const v = stablePromotionGate({
      emergencyHotfix: false,
      daysSinceStable: last ? hours(last.publishedAt) / 24 : Infinity,
      userFacingChanges: countUserFacing(process.env.SUBJECTS.split("\n")),
      betaSoakHours: hours(JSON.parse(process.env.SOAK).publishedAt),
    });
    console.log(`Promotion gate: ${v.ok ? "PASS" : "REFUSED"} (${v.reason})`);
    process.exit(v.ok ? 0 : 1);'
}

publish() {
  local dist="$1" key="$2" file channel version sha tag="" rolling assets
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
  DIST="$dist" FILE="$file" KEY="$key" SHA="$sha" node --input-type=module -e '
    import { readFileSync, statSync, writeFileSync } from "node:fs";
    import { createHash } from "node:crypto";
    import { publicKeyBase64, signManifest } from "./scripts/distribute-local.mjs";
    const { DIST, FILE, KEY, SHA, DIDACTUM_RELEASE_PUBKEY: trusted, DIDACTUM_RELEASE_KEY_ID: id = "didactum-release-1" } = process.env;
    const pem = readFileSync(KEY, "utf8");
    const m = JSON.parse(readFileSync(FILE, "utf8"));
    const fail = (why) => { console.error(`release: ${why}`); process.exit(1); };
    if (!trusted.split(",").includes(`${id}=${publicKeyBase64(pem)}`)) fail("the app does not trust this key");
    if (!SHA.startsWith(m.buildSha)) fail(`manifest is for ${m.buildSha}, not ${SHA}`);
    for (const [name, sum, size] of [[m.url, m.sha256, m.size], [m.dmgUrl, m.dmgSha256], [m.hotUrl, m.hotSha256, m.hotSize]]) {
      const path = `${DIST}/${name}`;
      if (createHash("sha256").update(readFileSync(path)).digest("hex") !== sum) fail(`${name} does not match its hash`);
      if (size !== undefined && statSync(path).size !== size) fail(`${name} does not match its size`);
    }
    const body = `${JSON.stringify(signManifest({ ...m, publishedAt: new Date().toISOString() }, pem, id), null, 2)}\n`;
    writeFileSync(FILE, body);
    writeFileSync(`${DIST}/latest.json`, body);'
  version="$(node -p "JSON.parse(require('fs').readFileSync('$file','utf8')).version")"
  if [[ "$channel" == stable ]]; then
    # OWNER_SHIPS_NOW=<version>: the owner's word for this one version, instead of the 24 h in Beta.
    if [[ "${OWNER_SHIPS_NOW:-}" == "$version" ]]; then echo "Promotion gate: skipped for $version on the owner's word"; else stable_gate "$tag"; fi
  fi
  assets=("$dist"/hot-bundle.tar.gz "$dist"/Didactum.app.tar.gz "$dist"/Didactum-Installer.dmg "$dist"/install.sh)
  if [[ -n "${DRY_RUN:-}" ]]; then echo "WOULD PUBLISH $channel $version $sha"; return; fi
  rolling="channel-$channel"
  gh release view "$rolling" >/dev/null 2>&1 || gh release create "$rolling" --target "$sha" --prerelease --latest=false \
    --title "$channel channel" --notes "Rolling files for the $channel update channel."
  # Files first, the manifest last: nobody reads a manifest ahead of its files.
  gh release upload "$rolling" "${assets[@]}" --clobber
  gh release upload "$rolling" "$file" --clobber
  if [[ "$channel" == beta ]]; then
    gh release create "$tag" "${assets[@]}" "$file" --verify-tag --prerelease --latest=false --title "$tag" --notes "$(git log -1 --format=%s "$sha")"
  elif [[ "$channel" == stable ]]; then
    gh release create "v$version" "${assets[@]}" "$dist/latest.json" --target "$sha" --latest --title "v$version" --generate-notes
  fi
  echo "PUBLISHED $channel $version $sha"
}

case "${1:-}" in
  build) shift; build "$@" ;;
  publish) shift; publish "$@" ;;
  *) sed -n '2,10p' "$0"; exit 1 ;;
esac
