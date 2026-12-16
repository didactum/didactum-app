use protocol::constants::{PROTOCOL_VERSION, STORE_KEY};
use protocol::types::ExplainerDetail;

/// Exports an interactive explainer into a single 100% offline self-contained `.html` file.
///
/// Inlines `kit_css`, `kit_js`, `window.__DIDACTUM__` bootstrap state/store, and a
/// `file://`-safe `localStorage` shim so exported files never make external requests
/// or fail under opaque/restricted origins.
pub fn export_standalone_html(
    detail: &ExplainerDetail,
    raw_html: &str,
    kit_css: &str,
    kit_js: &str,
    theme: &str,
    skin: &str,
) -> String {
    export_standalone_html_with_siblings(detail, raw_html, kit_css, kit_js, &[], theme, skin)
}

/// Lazy sibling bundles a page can need: `(name, tags that need it)`.
pub const LAZY_SIBLING_TAGS: [(&str, &[&str]); 2] = [
    ("solve", &["<didactum-solve", "<didactum-scratchpad"]),
    ("labs", &["<didactum-lab"]),
];

/// Like [`export_standalone_html`], inlining each `(name, js)` sibling the page's tags need,
/// so the export runs the same active elements with no network.
pub fn export_standalone_html_with_siblings(
    detail: &ExplainerDetail,
    raw_html: &str,
    kit_css: &str,
    kit_js: &str,
    siblings: &[(&str, &str)],
    theme: &str,
    skin: &str,
) -> String {
    let active_theme = normalize_theme(theme);
    let active_skin = normalize_skin(skin);
    let bootstrap_json = build_safe_bootstrap_json(detail, active_theme, active_skin);
    let safe_css = escape_style_end_tags(kit_css);
    let safe_kit_js = escape_script_end_tags(kit_js);
    let safe_title = escape_html_text(&detail.summary.title);
    let storage_prefix = format!("didactum.export.{}.", detail.summary.slug);
    let prefix_json = escape_json_for_script(&serde_json::to_string(&storage_prefix).unwrap_or_else(|_| "\"didactum.export.\"".to_string()));

    let shim_script = build_offline_shim(&bootstrap_json, &prefix_json, STORE_KEY);

    let lower = raw_html.to_ascii_lowercase();
    let mut lazy = String::new();
    for (name, js) in siblings {
        let needed = LAZY_SIBLING_TAGS
            .iter()
            .any(|(n, tags)| n == name && tags.iter().any(|t| lower.contains(t)));
        if needed {
            lazy.push_str(&format!(
                "\n<script data-didactum-kit data-didactum-lazy=\"{name}\">\n{}\n</script>",
                escape_script_end_tags(js)
            ));
        }
    }

    let injection = format!(
        "<meta charset=\"utf-8\">\n\
         <style data-didactum-kit>\n{safe_css}\n</style>\n\
         <script data-didactum-offline>\n{shim_script}\n</script>\n\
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
        format!(
            "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<title>{safe_title}</title>\n{injection}\n</head>\n<body>\n{raw_html}\n</body>\n</html>"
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

fn build_safe_bootstrap_json(detail: &ExplainerDetail, theme: Option<&str>, skin: &str) -> String {
    let payload = serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "offline": true,
        "explainerId": detail.summary.id,
        "slug": detail.summary.slug,
        "title": detail.summary.title,
        "summary": detail.summary.summary,
        "version": detail.summary.current_version,
        "theme": theme.unwrap_or(""),
        "skin": skin,
        "state": detail.state,
        "store": detail.store,
    });
    let raw = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
    escape_json_for_script(&raw)
}

fn build_offline_shim(bootstrap_json: &str, prefix_json: &str, store_key: &str) -> String {
    // Mirrors `runtime/src/sdk.ts`: store values are JSON text on the wire and parsed values in
    // the page, so a kit element written against the live SDK behaves the same in an export.
    format!(
        r#"(function() {{
  var boot = {bootstrap_json};
  window.__DIDACTUM__ = boot;
  if (typeof document !== 'undefined' && document.documentElement) {{
    if (boot && (boot.theme === 'light' || boot.theme === 'dark')) {{
      document.documentElement.setAttribute('data-theme', boot.theme);
    }}
    if (boot && (boot.skin === 'classic' || boot.skin === 'modern' || boot.skin === 'minimalist')) {{
      document.documentElement.setAttribute('data-skin', boot.skin);
    }}
  }}
  var prefix = {prefix_json};
  var mem = Object.create(null);
  var initialStore = (boot && boot.store && typeof boot.store === 'object') ? boot.store : {{}};
  Object.keys(initialStore).forEach(function(k) {{
    var v = initialStore[k];
    if (v !== null && v !== undefined) mem[k] = JSON.stringify(v);
  }});
  var nativeStorage = null;
  try {{
    var probe = '__didactum_probe__';
    window.localStorage.setItem(probe, '1');
    window.localStorage.removeItem(probe);
    nativeStorage = window.localStorage;
  }} catch (_e) {{
    nativeStorage = null;
  }}
  function readKey(k) {{
    if (nativeStorage) {{
      try {{
        var raw = nativeStorage.getItem(prefix + k);
        if (raw !== null) return raw;
      }} catch (_e) {{}}
    }}
    return Object.prototype.hasOwnProperty.call(mem, k) ? mem[k] : null;
  }}
  function writeKey(k, text) {{
    mem[k] = text;
    if (nativeStorage) {{
      try {{ nativeStorage.setItem(prefix + k, text); }} catch (_e) {{}}
    }}
  }}
  function deleteKey(k) {{
    delete mem[k];
    if (nativeStorage) {{
      try {{ nativeStorage.removeItem(prefix + k); }} catch (_e) {{}}
    }}
  }}
  function decode(text) {{
    if (text === null || text === undefined) return undefined;
    try {{ return JSON.parse(text); }} catch (_e) {{ return text; }}
  }}
  var shimStorage = {{
    get length() {{ return Object.keys(mem).length; }},
    key: function(i) {{ var ks = Object.keys(mem); return (i >= 0 && i < ks.length) ? ks[i] : null; }},
    getItem: function(k) {{ return readKey(String(k)); }},
    setItem: function(k, v) {{ writeKey(String(k), String(v)); }},
    removeItem: function(k) {{ deleteKey(String(k)); }},
    clear: function() {{ Object.keys(mem).forEach(deleteKey); }}
  }};
  if (!nativeStorage) {{
    try {{
      Object.defineProperty(window, 'localStorage', {{ value: shimStorage, writable: true, configurable: true }});
    }} catch (_e) {{}}
  }}
  var listeners = [];
  var stateObj = (boot && boot.state && typeof boot.state === 'object') ? Object.assign({{}}, boot.state) : {{}};
  function pageStore() {{
    var page = {{}};
    Object.keys(mem).forEach(function(k) {{ page[k] = decode(readKey(k)); }});
    return page;
  }}
  function currentState() {{
    return Object.assign({{}}, stateObj, {{ {store_key}: pageStore() }});
  }}
  function notify() {{
    var snap = currentState();
    listeners.slice().forEach(function(fn) {{ try {{ fn(snap); }} catch (_e) {{}} }});
  }}
  function subscribe(fn, immediate) {{
    if (typeof fn !== 'function') return function() {{}};
    listeners.push(fn);
    if (immediate) {{
      Promise.resolve().then(function() {{
        if (listeners.indexOf(fn) >= 0) {{ try {{ fn(currentState()); }} catch (_e) {{}} }}
      }});
    }}
    return function() {{ listeners = listeners.filter(function(x) {{ return x !== fn; }}); }};
  }}
  var actionCount = 0;
  function action(name, payload) {{
    actionCount += 1;
    // An exported page has no app to hand progress to: accept it so the page carries on.
    return Promise.resolve({{ ok: true, id: 'offline-' + actionCount, result: {{ offline: true }} }});
  }}
  function setKey(k, v) {{
    k = String(k);
    if (v === null || v === undefined) {{ deleteKey(k); }} else {{ writeKey(k, JSON.stringify(v)); }}
    notify();
  }}
  if (!window.Didactum) {{
    window.Didactum = {{
      id: boot.explainerId,
      slug: boot.slug,
      version: boot.version,
      theme: boot.theme || '',
      skin: boot.skin || 'classic',
      revision: 0,
      get state() {{ return currentState(); }},
      store: {{
        get: function(k) {{ return decode(readKey(String(k))); }},
        set: function(k, v) {{ setKey(k, v); }},
        delete: function(k) {{ setKey(k, null); }},
        remove: function(k) {{ setKey(k, null); }},
        all: function() {{ return pageStore(); }}
      }},
      onState: function(fn) {{ return subscribe(fn, true); }},
      onStateChange: function(fn) {{ return subscribe(fn, false); }},
      action: action,
      reportProgress: function(report) {{ return action(report && report.kind, report); }},
      askTutor: function() {{
        return Promise.reject(new Error('The tutor is not available in an exported page'));
      }},
      reportFault: function(message) {{
        try {{ console.warn('[didactum]', String(message)); }} catch (_e) {{}}
      }}
    }};
  }}
}})();"#,
        bootstrap_json = bootstrap_json,
        prefix_json = prefix_json,
        store_key = store_key,
    )
}

fn escape_json_for_script(raw: &str) -> String {
    raw.replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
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

fn escape_html_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    /// Runs the real shim under node with a stubbed `window` and returns what the page sees.
    fn run_shim(page_script: &str) -> String {
        let boot = r#"{"explainerId":"e1","slug":"s","version":2,"state":{"a":1},"store":{"done":"true","step":2}}"#;
        let shim = build_offline_shim(boot, "\"p.\"", "_page");
        let script = format!(
            "globalThis.window = globalThis; globalThis.localStorage = undefined;\n{shim}\n(async () => {{ {page_script} }})().then(v => console.log(JSON.stringify(v)));"
        );
        let mut child = Command::new("node")
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("node is required to test the export shim");
        child.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "node: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn shim_stores_json_like_the_live_sdk() {
        let seen = run_shim(
            r#"
            const D = window.Didactum, log = [];
            const stop = D.onState((s) => log.push(Object.keys(s._page).sort().join()));
            await Promise.resolve();
            D.store.set('step', 3);
            D.store.set('obj', {n: [1, 2]});
            const got = [D.store.get('step'), D.store.get('done'), D.store.get('obj'), D.store.get('none')];
            D.store.delete('done');
            D.store.remove('obj');
            stop();
            D.store.set('late', 1);
            const progress = await D.reportProgress({kind: 'step_complete', step: 1, total: 2});
            const tutor = await D.askTutor('hi').then(() => 'ok', (e) => e.message);
            D.reportFault('boom');
            return {got, all: D.store.all(), log, progress: progress.ok, tutor,
                    raw: window.localStorage.getItem('step')};
            "#,
        );
        let v: serde_json::Value = serde_json::from_str(&seen).unwrap();
        assert_eq!(v["got"], serde_json::json!([3, "true", {"n": [1, 2]}, null]));
        assert_eq!(v["all"], serde_json::json!({"step": 3, "late": 1}));
        assert_eq!(v["raw"], "3", "values travel as JSON text");
        assert_eq!(v["progress"], true);
        assert_eq!(v["tutor"], "The tutor is not available in an exported page");
        assert_eq!(v["log"].as_array().unwrap().len(), 5, "initial + set, set, delete, remove: {v}");
    }
}
