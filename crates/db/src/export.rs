use protocol::brand;
use protocol::constants::{LAZY_ELEMENTS, PROTOCOL_VERSION};
use protocol::escape::{escape_html, escape_script_json};
use protocol::locale::Locale;
use protocol::types::ExplainerDetail;
use protocol::validation::offline_csp;

/// The built runtime files an export inlines.
pub struct ExportAssets<'a> {
    pub kit_css: &'a str,
    pub runtime_js: &'a str,
    pub kit_js: &'a str,
    /// `(bundle, js)` for each lazy sibling of the kit.
    pub siblings: &'a [(&'a str, &'a str)],
}

/// How the learner sees the app, carried into the file.
pub struct ExportAppearance<'a> {
    pub theme: &'a str,
    pub skin: &'a str,
    pub locale: Locale,
}

/// Exports an interactive explainer into a single 100% offline self-contained `.html` file.
///
/// The page runs the same runtime and Study Kit as in the app, booted with `offline: true`, under
/// a policy that lets it fetch nothing. Lazy siblings are inlined when the page's tags need them.
pub fn export_standalone_html(
    detail: &ExplainerDetail,
    raw_html: &str,
    assets: &ExportAssets<'_>,
    appearance: &ExportAppearance<'_>,
) -> String {
    let active_theme = normalize_theme(appearance.theme);
    let active_skin = normalize_skin(appearance.skin);
    let bootstrap_json = build_safe_bootstrap_json(detail, active_theme, active_skin, appearance.locale);
    let safe_css = escape_style_end_tags(assets.kit_css);
    let safe_runtime_js = escape_script_end_tags(assets.runtime_js);
    let safe_kit_js = escape_script_end_tags(assets.kit_js);
    let safe_title = escape_html(&detail.summary.title);
    let csp = offline_csp();
    let boot_global = brand::RUNTIME_BOOT_GLOBAL;

    let lower = raw_html.to_ascii_lowercase();
    let mut lazy = String::new();
    for (name, js) in assets.siblings {
        let needed = LAZY_ELEMENTS
            .iter()
            .any(|(tag, bundle)| bundle == name && lower.contains(&format!("<{tag}")));
        if needed {
            lazy.push_str(&format!(
                "\n<script data-didactum-kit data-didactum-lazy=\"{name}\">\n{}\n</script>",
                escape_script_end_tags(js)
            ));
        }
    }

    // There is no tutor behind a file, so its buttons would do nothing.
    let injection = format!(
        "<meta charset=\"utf-8\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\">\n\
         <style data-didactum-kit>\n{safe_css}\n.dk-ask,.dk-ask-pill{{display:none!important}}\n</style>\n\
         <script data-didactum-offline>window.{boot_global}={bootstrap_json};</script>\n\
         <script data-didactum-kit>\n{safe_runtime_js}\n</script>\n\
         <script data-didactum-kit>\n{safe_kit_js}\n</script>{lazy}"
    );

    let assembled = if let Some((insert_idx, _)) = find_head_open_end(raw_html) {
        let mut out = String::with_capacity(raw_html.len() + injection.len() + 32);
        out.push_str(&raw_html[..insert_idx]);
        out.push('\n');
        out.push_str(&injection);
        out.push('\n');
        out.push_str(&raw_html[insert_idx..]);
        out
    } else if let Some(body_idx) = find_tag_start_ci(raw_html, "<body") {
        let mut out = String::with_capacity(raw_html.len() + injection.len() + 64);
        out.push_str(&raw_html[..body_idx]);
        out.push_str(&format!("<head>\n<title>{safe_title}</title>\n{injection}\n</head>\n"));
        out.push_str(&raw_html[body_idx..]);
        out
    } else {
        // No `lang`: the runtime fills in the learner's language and direction.
        format!(
            "<!DOCTYPE html>\n<html>\n<head>\n<title>{safe_title}</title>\n{injection}\n</head>\n<body>\n{raw_html}\n</body>\n</html>"
        )
    };
    inject_html_appearance_attrs(&assembled, active_theme, active_skin)
}

fn normalize_theme(theme: &str) -> Option<&'static str> {
    match theme.trim() {
        "light" => Some("light"),
        "dark" => Some("dark"),
        _ => None,
    }
}

fn normalize_skin(skin: &str) -> &'static str {
    match skin.trim() {
        "modern" => "modern",
        "minimalist" => "minimalist",
        _ => "classic",
    }
}

fn inject_html_appearance_attrs(html: &str, theme: Option<&str>, skin: &str) -> String {
    let Some(start) = find_tag_start_ci(html, "<html") else {
        return html.to_string();
    };
    let Some(rel_end) = html[start..].find('>') else {
        return html.to_string();
    };
    let end = start + rel_end;
    let tag_lower = html[start..end].to_ascii_lowercase();
    let mut attrs = String::new();
    if let Some(t) = theme {
        if !tag_lower.contains("data-theme") {
            attrs.push_str(&format!(" data-theme=\"{t}\""));
        }
    }
    if !tag_lower.contains("data-skin") {
        attrs.push_str(&format!(" data-skin=\"{skin}\""));
    }
    if attrs.is_empty() {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len() + attrs.len());
    out.push_str(&html[..end]);
    out.push_str(&attrs);
    out.push_str(&html[end..]);
    out
}

fn build_safe_bootstrap_json(detail: &ExplainerDetail, theme: Option<&str>, skin: &str, locale: Locale) -> String {
    let payload = serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "offline": true,
        "appOrigins": [],
        "explainerId": detail.summary.id,
        "slug": detail.summary.slug,
        "title": detail.summary.title,
        "summary": detail.summary.summary,
        "version": detail.summary.current_version,
        "theme": theme.unwrap_or(""),
        "skin": skin,
        "locale": locale.code,
        "dir": locale.dir(),
        "state": detail.state,
        "store": detail.store,
    });
    let raw = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
    escape_script_json(&raw)
}

fn escape_script_end_tags(js: &str) -> String {
    escape_end_tag_ci(js, "</script", "<\\/script")
}

fn escape_style_end_tags(css: &str) -> String {
    escape_end_tag_ci(css, "</style", "<\\/style")
}

fn escape_end_tag_ci(input: &str, needle_lower: &str, replacement: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut last = 0usize;
    for (idx, _) in lower.match_indices(needle_lower) {
        out.push_str(&input[last..idx]);
        out.push_str(replacement);
        last = idx + needle_lower.len();
    }
    out.push_str(&input[last..]);
    out
}

fn find_tag_start_ci(html: &str, prefix_lower: &str) -> Option<usize> {
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find(prefix_lower) {
        let idx = from + rel;
        let next = bytes.get(idx + prefix_lower.len()).copied();
        if next.is_none_or(|b| b == b'>' || b.is_ascii_whitespace()) {
            return Some(idx);
        }
        from = idx + prefix_lower.len();
    }
    None
}

fn find_head_open_end(html: &str) -> Option<(usize, usize)> {
    let start = find_tag_start_ci(html, "<head")?;
    let rel_close = html[start..].find('>')?;
    Some((start + rel_close + 1, start))
}
