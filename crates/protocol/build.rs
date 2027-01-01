use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::PathBuf;

/// `section.key -> raw value` for the flat subset of TOML brand.toml uses.
/// Mirrors `scripts/brand-config.mjs`.
fn parse_brand_toml(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut section = String::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(name) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = name.to_string();
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            map.insert(format!("{section}.{}", k.trim()), v.trim().to_string());
        }
    }
    map
}

fn string(raw: &str) -> String {
    raw.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or_else(|| panic!("brand.toml: expected a double-quoted string, got {raw}"))
        .to_string()
}

fn string_list(raw: &str) -> Vec<String> {
    raw.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or_else(|| panic!("brand.toml: expected a list, got {raw}"))
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(string)
        .collect()
}

/// The canonical base64 of exactly 32 bytes: 43 characters and one `=`, no spare bits set.
/// Mirrors `KEY_32` in `scripts/brand-config.mjs`.
fn is_key_32(value: &str) -> bool {
    let Some(body) = value.strip_suffix('=') else {
        return false;
    };
    body.len() == 43
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
        && body.ends_with(|c| "AEIMQUYcgkosw048".contains(c))
}

/// `AB1`: two to six capitals and the format version.
fn is_license_prefix(value: &str) -> bool {
    value.strip_suffix('1').is_some_and(|name| {
        (2..=6).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_uppercase())
    })
}

/// What a build without study mode may offer to make in a chat. Mirrors `PRODUCERS` in
/// `scripts/brand-config.mjs`.
const PRODUCERS: [&str; 5] = ["diagrams", "slides", "cheatsheets", "notebooks", "stage"];

/// `pub mod product`: the `[product]` table as constants.
fn product_module(cfg: &BTreeMap<String, String>) -> String {
    let get = |key: &str| cfg.get(&format!("product.{key}")).map(String::as_str);
    let text = |key: &str, default: &str| get(key).map_or_else(|| default.to_string(), string);
    let url = |key: &str| {
        let value = text(key, "").trim_end_matches('/').to_string();
        assert!(
            value.is_empty() || value.starts_with("https://"),
            "product.{key} must be https"
        );
        value
    };
    let profile = text("profile", "education");
    let (preset_modes, preset_default, preset_tagline): (&[&str], &str, &str) = match profile.as_str() {
        "education" => (&["study", "chat", "code"], "study", "A teacher at the board, offline."),
        "personal" => (&["chat", "code"], "chat", "Your models, on your Mac."),
        other => panic!("product.profile must be education or personal, got {other}"),
    };
    let modes = get("modes").map_or_else(
        || preset_modes.iter().map(|m| (*m).to_string()).collect(),
        string_list,
    );
    assert!(
        modes.iter().any(|m| m == "chat")
            && modes.iter().all(|m| ["study", "chat", "tasks", "code"].contains(&m.as_str())),
        "product.modes must include chat and name only study, chat, tasks, code"
    );
    let default_mode = text("default_mode", preset_default);
    assert!(
        modes.contains(&default_mode),
        "product.default_mode must be one of product.modes"
    );
    let license_enabled = match get("license_enabled").unwrap_or("false") {
        "true" => true,
        "false" => false,
        other => panic!("product.license_enabled must be true or false, got {other}"),
    };
    let key = text("license_public_key_b64", "");
    assert!(
        is_key_32(&key) || (key.is_empty() && !license_enabled),
        "product.license_public_key_b64 must be the base64 of a 32-byte Ed25519 key"
    );
    let license_prefix = text("license_prefix", "");
    assert!(
        license_prefix.is_empty() || is_license_prefix(&license_prefix),
        "product.license_prefix must match ^[A-Z]{{2,6}}1$"
    );
    let port: u16 = get("gateway_port")
        .unwrap_or("18420")
        .parse()
        .expect("product.gateway_port must be a port number");
    assert!(port >= 1024, "product.gateway_port must be 1024..65535");
    let producers = get("optional_producers").map_or_else(Vec::new, string_list);
    assert!(
        producers.iter().all(|p| PRODUCERS.contains(&p.as_str())),
        "product.optional_producers must name only {}",
        PRODUCERS.join(", ")
    );
    let fast_badge_tok_s: u32 = get("fast_badge_tok_s")
        .unwrap_or("100")
        .parse()
        .expect("product.fast_badge_tok_s must be a whole number");
    assert!(fast_badge_tok_s > 0, "product.fast_badge_tok_s must be above 0");
    let fast_badge_label = text("fast_badge_label", "Fast");
    assert!(
        (1..=24).contains(&fast_badge_label.chars().count()),
        "product.fast_badge_label must be 1..=24 characters"
    );

    let mut out = String::from("pub mod product {\n");
    for (name, value) in [
        ("PROFILE", profile),
        ("DEFAULT_MODE", default_mode),
        ("LICENSE_PUBLIC_KEY_B64", key),
        ("LICENSE_PREFIX", license_prefix),
        ("API_BASE", url("api_base")),
        ("RELEASE_CHANNEL_BASE", url("release_channel_base")),
        ("TAGLINE", text("tagline", preset_tagline)),
        ("TELEMETRY_URL", url("telemetry_url")),
        ("SYSTEM_PROMPT", text("system_prompt", "").trim().to_string()),
        ("PORTAL_URL", url("portal_url")),
        ("FAST_BADGE_LABEL", fast_badge_label),
    ] {
        out.push_str(&format!(
            "    pub const {name}: &str = \"{}\";\n",
            escape_rust(&value)
        ));
    }
    let quoted: Vec<String> = modes.iter().map(|m| format!("\"{m}\"")).collect();
    out.push_str(&format!(
        "    pub const MODES: &[&str] = &[{}];\n",
        quoted.join(", ")
    ));
    out.push_str(&format!("    pub const LICENSE_ENABLED: bool = {license_enabled};\n"));
    out.push_str(&format!("    pub const GATEWAY_PORT: u16 = {port};\n"));
    let quoted: Vec<String> = producers.iter().map(|p| format!("\"{p}\"")).collect();
    out.push_str(&format!(
        "    pub const OPTIONAL_PRODUCERS: &[&str] = &[{}];\n",
        quoted.join(", ")
    ));
    out.push_str(&format!("    pub const FAST_BADGE_TOK_S: u32 = {fast_badge_tok_s};\n"));
    out.push_str("    pub fn has_mode(mode: &str) -> bool {\n        MODES.contains(&mode)\n    }\n");
    out.push_str("}\n");
    out
}

/// The Bonjour service of this brand's own cast. A service name has at most 15 characters.
/// Mirrors `castService` in `scripts/brand-config.mjs`.
fn cast_service(slug: &str) -> String {
    let name = slug[..slug.len().min(10)].trim_end_matches('-');
    format!("_{name}-cast._tcp")
}

fn validate_slug(s: &str) {
    assert!(
        (2..=32).contains(&s.len()),
        "brand.slug length must be 2..=32"
    );
    let mut chars = s.chars();
    let first = chars.next().expect("non-empty slug");
    assert!(first.is_ascii_lowercase(), "brand.slug must start with a-z");
    assert!(
        chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
        "brand.slug must match ^[a-z][a-z0-9-]{{1,31}}$"
    );
}

fn validate_env_prefix(s: &str) {
    assert!(
        (2..=32).contains(&s.len()),
        "brand.env_prefix length must be 2..=32"
    );
    let mut chars = s.chars();
    let first = chars.next().expect("non-empty env_prefix");
    assert!(
        first.is_ascii_uppercase(),
        "brand.env_prefix must start with A-Z"
    );
    assert!(
        chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
        "brand.env_prefix must match ^[A-Z][A-Z0-9_]{{1,31}}$"
    );
}

fn escape_rust(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    println!("cargo:rerun-if-env-changed=BRAND_TOML");
    let brand_path = env::var_os("BRAND_TOML")
        .map_or_else(|| manifest_dir.join("../../brand.toml"), PathBuf::from);
    println!("cargo:rerun-if-changed={}", brand_path.display());

    let raw = fs::read_to_string(&brand_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", brand_path.display()));
    let cfg = parse_brand_toml(&raw);

    let optional = |key: &str| cfg.get(key).map_or_else(String::new, |raw| string(raw));
    let brand = |key: &str| {
        string(
            cfg.get(&format!("brand.{key}"))
                .unwrap_or_else(|| panic!("brand.{key} missing")),
        )
    };
    let (slug, display, env_prefix, reverse_dns, domain_invalid) = (
        brand("slug"),
        brand("display"),
        brand("env_prefix"),
        brand("reverse_dns"),
        brand("domain_invalid"),
    );
    let (slug, display, env_prefix, reverse_dns, domain_invalid) = (
        slug.as_str(),
        display.as_str(),
        env_prefix.as_str(),
        reverse_dns.as_str(),
        domain_invalid.as_str(),
    );

    validate_slug(slug);
    validate_env_prefix(env_prefix);
    assert!(
        !display.is_empty() && display.len() <= 40,
        "brand.display must be 1..=40 chars"
    );
    assert!(
        reverse_dns.contains('.'),
        "brand.reverse_dns must contain a dot"
    );
    assert!(
        domain_invalid.ends_with(".invalid"),
        "brand.domain_invalid must end with .invalid"
    );

    let mut out = String::new();
    out.push_str("// @generated by protocol/build.rs from brand.toml — DO NOT EDIT\n");
    out.push_str("pub mod brand {\n");

    let pairs: Vec<(&str, String)> = vec![
        ("SLUG", slug.to_string()),
        ("DISPLAY", display.to_string()),
        ("ENV_PREFIX", env_prefix.to_string()),
        ("REVERSE_DNS", reverse_dns.to_string()),
        ("DOMAIN_INVALID", domain_invalid.to_string()),
        ("HOME_DIR_NAME", format!(".{slug}")),
        ("SQLITE_FILE", format!("{slug}.sqlite")),
        ("LOG_FILE", format!("{slug}.log")),
        ("HEADER_SITE", format!("x-{slug}-site")),
        ("HEADER_SHA256", format!("x-{slug}-sha256")),
        ("HEADER_OFFSET", format!("x-{slug}-offset")),
        ("HEADER_TOKEN", format!("x-{slug}-token")),
        ("HEADER_NONCE", format!("x-{slug}-nonce")),
        ("HEADER_MAC", format!("x-{slug}-mac")),
        ("COOKIE_PREFIX", format!("{slug}_session_")),
        ("AUDIENCE_MACHINE", format!("{slug}-machine")),
        ("AUDIENCE_BROWSER", format!("{slug}-browser")),
        ("AUDIENCE_TICKET", format!("{slug}-content")),
        ("AUDIENCE_SIGNOUT", format!("{slug}-signout")),
        ("AUDIENCE_UPLOAD", format!("{slug}-upload")),
        ("AUDIENCE_DOWNLOAD", format!("{slug}-download")),
        ("RUNTIME_GLOBAL", display.to_string()),
        ("RUNTIME_BOOT_GLOBAL", format!("__{env_prefix}__")),
        ("RUNTIME_PATH_PREFIX", format!("/__{slug}")),
        ("MSG_PREFIX", format!("{slug}:")),
        ("DATA_ATTR_PREFIX", format!("data-{slug}-")),
        ("MARK", format!("[{display}]")),
        ("FAULT_ACTION", format!("{slug}:fault")),
        ("MESSAGE_ACTION", format!("{slug}:message")),
        ("ADDON_PLUGIN", format!("{slug}-bridge")),
        ("ADDON_MARKET", slug.to_string()),
        ("ADDON_HOME_FILE", format!("{slug}-home.json")),
        ("CODEX_RULES_FILE", format!("{slug}.rules")),
        ("LAUNCHD_LABEL", reverse_dns.to_string()),
        ("SYSTEMD_UNIT", format!("{slug}.service")),
        ("WIN_SERVICE_CMD", format!("{slug}-service.cmd")),
        ("WIN_REG_KEY", format!("Software\\{display}")),
        ("MAILTO_PUSH", format!("mailto:push@{domain_invalid}")),
        ("EXPORT_PREFIX", format!("{slug}-export-")),
        ("HEALTH_KEY", slug.to_string()),
        ("STORAGE_KEY_PREFIX", format!("{slug}.")),
        ("IDB_NAME", format!("{slug}-outbox")),
        ("HOT_SCHEME", format!("{slug}-hot")),
        ("CAST_SERVICE", cast_service(slug)),
        ("UPDATE_REPO", optional("brand.update_repo")),
        ("RELEASE_KEY_1", format!("{slug}-release-1")),
        ("RELEASE_KEY_2", format!("{slug}-release-2")),
        ("AUDIO_WORKLET_PROCESSOR", format!("{slug}-sound-pieces")),
        ("SHELL_ENV_MARK", format!("{slug}-env-7c1d9e42")),
        ("ZSH_PROBE_MARK", format!("{slug}-zdotdir-56e730c1")),
        ("LINGER_MARKER", format!("linger-by-{slug}")),
        ("ENV_HOME", format!("{env_prefix}_HOME")),
        ("ENV_PORT", format!("{env_prefix}_PORT")),
        ("ENV_HARNESS", format!("{env_prefix}_HARNESS")),
        ("ENV_SESSION", format!("{env_prefix}_SESSION")),
        ("ENV_RUN", format!("{env_prefix}_RUN")),
        ("ENV_PAGES_GB", format!("{env_prefix}_PAGES_GB")),
        ("ENV_ACTION_FILES_GB", format!("{env_prefix}_ACTION_FILES_GB")),
        ("ENV_KEEP_FREE_GB", format!("{env_prefix}_KEEP_FREE_GB")),
        ("ENV_URL", format!("{env_prefix}_URL")),
        ("ENV_SITE_URL", format!("{env_prefix}_SITE_URL")),
        ("ENV_CONNECTOR_PORT", format!("{env_prefix}_CONNECTOR_PORT")),
        ("ENV_RESOLVING_ENV", format!("{env_prefix}_RESOLVING_ENVIRONMENT")),
        ("ENV_EXPERIMENTAL", format!("{env_prefix}_EXPERIMENTAL")),
        ("ENV_HARNESSES", format!("{env_prefix}_HARNESSES")),
        ("ENV_SHELL_ENV", format!("{env_prefix}_SHELL_ENV")),
        ("ENV_PI_SESSION", format!("{env_prefix}_PI_SESSION")),
    ];

    for (name, val) in &pairs {
        out.push_str(&format!(
            "    pub const {name}: &str = \"{}\";\n",
            escape_rust(val)
        ));
    }

    out.push_str("    pub const fn all_constants() -> &'static [(&'static str, &'static str)] {\n");
    out.push_str("        &[\n");
    for (name, _) in &pairs {
        out.push_str(&format!("            (\"{name}\", {name}),\n"));
    }
    out.push_str("        ]\n");
    out.push_str("    }\n");
    out.push_str("}\n");
    out.push_str(&product_module(&cfg));
    // `concat!` takes literals only, so text built from the brand comes from macros.
    out.push_str(&format!(
        "/// The app's name, for `concat!`.\n#[macro_export]\nmacro_rules! brand_display {{\n    () => {{ \"{}\" }};\n}}\n",
        escape_rust(display)
    ));
    out.push_str(&format!(
        "/// `{slug}:<name>`: an event or message of this brand.\n#[macro_export]\nmacro_rules! brand_msg {{\n    ($name:literal) => {{ concat!(\"{slug}:\", $name) }};\n}}\n"
    ));
    out.push_str(&format!(
        "/// `{env_prefix}_<NAME>`: an environment variable of this brand.\n#[macro_export]\nmacro_rules! brand_env {{\n    ($name:literal) => {{ concat!(\"{env_prefix}_\", $name) }};\n}}\n"
    ));

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    fs::write(out_dir.join("brand_generated.rs"), out).expect("write brand_generated.rs");
}
