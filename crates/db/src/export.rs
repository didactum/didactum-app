use protocol::constants::{LAZY_ELEMENTS, PROTOCOL_VERSION};
use protocol::escape::{escape_script_end_tags, escape_style_end_tags};
use protocol::locale::Locale;
use protocol::markup::{
    bootstrap_script_tag, contains_start_tag, normalize_html_theme, normalize_skin, HtmlDocument,
};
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
    let active_theme = normalize_html_theme(appearance.theme);
    let active_skin = normalize_skin(appearance.skin);
    let bootstrap_tag = build_bootstrap_script_tag(detail, active_theme, active_skin, appearance.locale);
    let safe_css = escape_style_end_tags(assets.kit_css);
    let safe_runtime_js = escape_script_end_tags(assets.runtime_js);
    let safe_kit_js = escape_script_end_tags(assets.kit_js);
    let csp = offline_csp();

    let mut lazy = String::new();
    let has_stage = contains_start_tag(raw_html, "didactum-stage");
    for (name, js) in assets.siblings {
        if *name == "stage.css" {
            if has_stage && !js.is_empty() {
                lazy.push_str(&format!(
                    "\n<style data-didactum-kit data-didactum-lazy=\"stage\">\n{}\n</style>",
                    escape_style_end_tags(js)
                ));
            }
            continue;
        }
        if *name == "stage" {
            if has_stage && !js.is_empty() {
                lazy.push_str(&format!(
                    "\n<script data-didactum-kit data-didactum-lazy=\"stage\">\n{}\n</script>",
                    escape_script_end_tags(js)
                ));
            }
            continue;
        }
        let needed = LAZY_ELEMENTS
            .iter()
            .any(|(tag, bundle)| bundle == name && contains_start_tag(raw_html, tag));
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
         {bootstrap_tag}\n\
         <script data-didactum-kit>\n{safe_runtime_js}\n</script>\n\
         <script data-didactum-kit>\n{safe_kit_js}\n</script>{lazy}"
    );

    let mut doc = HtmlDocument::from_html(raw_html);
    doc.ensure_head_and_insert(&detail.summary.title, &injection);
    // No `lang`: the runtime fills in the learner's language and direction.
    doc.apply_appearance(active_theme, Some(active_skin), None, None);
    doc.into_html()
}

fn build_bootstrap_script_tag(
    detail: &ExplainerDetail,
    theme: Option<&str>,
    skin: &str,
    locale: Locale,
) -> String {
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
    bootstrap_script_tag(&payload, Some("data-didactum-offline"))
}
