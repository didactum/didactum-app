use protocol::constants::{LAZY_ELEMENTS, PROTOCOL_VERSION};
use protocol::escape::{escape_html, escape_script_end_tags, escape_style_end_tags};
use protocol::locale::Locale;
use protocol::markup::{
    bootstrap_script_tag, contains_start_tag, normalize_html_theme, normalize_skin, HtmlDocument,
};
use protocol::types::{ExplainerDetail, StudyDigest, StudySessionKind};
use protocol::validation::offline_csp;
use crate::sm2::{format_utc_date, SECONDS_PER_DAY};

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
    let has_stage = needs_stage_bundle(raw_html);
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
         <style data-didactum-kit>\n{safe_css}\n.dkx-ask,.dkx-ask-pill{{display:none!important}}\n</style>\n\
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

fn safe_hex_color(color: &str) -> &str {
    let trimmed = color.trim();
    if trimmed.len() == 7
        && trimmed.starts_with('#')
        && trimmed[1..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        trimmed
    } else {
        "#8a6848"
    }
}

fn session_kind_label(kind: StudySessionKind) -> &'static str {
    match kind {
        StudySessionKind::Quiz => "Quiz",
        StudySessionKind::Flashcards => "Flashcards",
        StudySessionKind::LabFix => "Lab Fix",
        StudySessionKind::TrapCheck => "Trap Check",
        StudySessionKind::CastRecap => "Cast Recap",
    }
}

fn pct(score: f64) -> i64 {
    (score.clamp(0.0, 1.0) * 100.0).round() as i64
}

/// Exports a 100% offline, self-contained HTML Weekly Progress Digest for parents or teachers.
///
/// Includes verified subject mastery, completed study sessions, 7-day rhythm, and repaired
/// misconceptions without exposing any raw tutor chat transcripts or messages.
pub fn export_weekly_digest_html(
    digest: &StudyDigest,
    learner_name: Option<&str>,
    appearance: &ExportAppearance<'_>,
) -> String {
    let active_theme = normalize_html_theme(appearance.theme).unwrap_or("light");
    let active_skin = normalize_skin(appearance.skin);
    let csp = offline_csp();
    let learner = learner_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Learner");
    let report_date = format_utc_date(digest.generated_at.div_euclid(SECONDS_PER_DAY));
    let title = format!("{learner} — Weekly Progress Digest");

    let max_day = digest
        .days
        .iter()
        .map(|d| d.sessions_completed)
        .max()
        .unwrap_or(1)
        .max(1);

    let mut rhythm_html = String::new();
    for day in &digest.days {
        let height_pct = if day.sessions_completed <= 0 {
            10
        } else {
            ((day.sessions_completed * 100) / max_day).clamp(22, 100)
        };
        let active_cls = if day.sessions_completed > 0 { " is-active" } else { "" };
        let short_day = day.date.get(5..).unwrap_or(&day.date);
        rhythm_html.push_str(&format!(
            "<div class=\"day-col{active_cls}\">\
             <div class=\"day-track\"><span class=\"day-fill\" style=\"height:{height_pct}%\"></span></div>\
             <span class=\"day-count\">{}</span>\
             <span class=\"day-date\">{}</span>\
             </div>\n",
            day.sessions_completed,
            escape_html(short_day)
        ));
    }

    let subjects_html = if digest.subjects.is_empty() {
        "<p class=\"muted\">No subjects recorded yet.</p>".to_string()
    } else {
        let mut rows = String::new();
        for sub in &digest.subjects {
            let color = safe_hex_color(&sub.subject_color);
            rows.push_str(&format!(
                "<tr>\
                 <td><span class=\"dot\" style=\"background:{color}\"></span>{}</td>\
                 <td class=\"num\">{}</td>\
                 <td class=\"num\">{}</td>\
                 <td class=\"num\"><strong>{}%</strong></td>\
                 </tr>\n",
                escape_html(&sub.subject_name),
                sub.lesson_count,
                sub.sessions_completed,
                pct(sub.average_mastery),
            ));
        }
        format!(
            "<table>\
             <thead><tr><th>Subject</th><th class=\"num\">Lessons</th><th class=\"num\">Sessions (30d)</th><th class=\"num\">Verified Mastery</th></tr></thead>\
             <tbody>{rows}</tbody>\
             </table>"
        )
    };

    let repaired_html = if digest.repaired_misconceptions.is_empty() {
        "<p class=\"muted\">No repaired misconceptions recorded in the past 30 days.</p>".to_string()
    } else {
        let mut items = String::new();
        for m in &digest.repaired_misconceptions {
            let date = format_utc_date(m.resolved_at.div_euclid(SECONDS_PER_DAY));
            let scope = match m.subject_name.as_deref().filter(|s| !s.is_empty()) {
                Some(sub) => format!("{} · {}", escape_html(sub), escape_html(&m.explainer_title)),
                None => escape_html(&m.explainer_title),
            };
            items.push_str(&format!(
                "<li>\
                 <div class=\"item-head\"><strong>{}</strong><span class=\"muted\">{date}</span></div>\
                 <p>{}</p>\
                 <span class=\"meta\">{scope}</span>\
                 </li>\n",
                escape_html(&m.concept),
                escape_html(&m.correction),
            ));
        }
        format!("<ul class=\"clean-list\">{items}</ul>")
    };

    let sessions_html = if digest.recent_sessions.is_empty() {
        "<p class=\"muted\">No completed study sessions recorded in the past 30 days.</p>".to_string()
    } else {
        let mut rows = String::new();
        for s in &digest.recent_sessions {
            let date = format_utc_date(s.created_at.div_euclid(SECONDS_PER_DAY));
            let mut details = Vec::new();
            if s.cards_reviewed > 0 {
                details.push(format!("{} cards", s.cards_reviewed));
            }
            if let Some(score) = s.score {
                details.push(format!("{}%", pct(score)));
            }
            if s.misconceptions_cleared > 0 {
                details.push(format!("{} cleared", s.misconceptions_cleared));
            }
            let detail_text = if details.is_empty() {
                "Completed".to_string()
            } else {
                details.join(" · ")
            };
            let subject_label = s.subject_name.as_deref().unwrap_or("—");
            rows.push_str(&format!(
                "<tr>\
                 <td class=\"muted\">{date}</td>\
                 <td>{}</td>\
                 <td>{}</td>\
                 <td class=\"muted\">{}</td>\
                 <td class=\"num\">{}</td>\
                 </tr>\n",
                escape_html(session_kind_label(s.kind)),
                escape_html(&s.title),
                escape_html(subject_label),
                escape_html(&detail_text),
            ));
        }
        format!(
            "<table>\
             <thead><tr><th>Date</th><th>Activity</th><th>Topic</th><th>Subject</th><th class=\"num\">Outcome</th></tr></thead>\
             <tbody>{rows}</tbody>\
             </table>"
        )
    };

    let css = r#"
:root{--bg:#f5f1e8;--panel:#fffdf8;--ink:#15251f;--muted:#4e6259;--line:rgba(107,79,55,.22);--accent:#8a6118;--good:#1b6b46}
:root[data-theme='dark']{--bg:#15251f;--panel:#1c3028;--ink:#f5f1e8;--muted:#b9c5bc;--line:rgba(245,241,232,.14);--accent:#f7d16c;--good:#6ee7b7}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--ink);font:14px/1.55 -apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;padding:32px 20px}
main{max-width:780px;margin:0 auto;background:var(--panel);border:1px solid var(--line);border-radius:10px;padding:28px 30px}
header{border-bottom:1px solid var(--line);padding-bottom:16px;margin-bottom:22px;display:flex;flex-wrap:wrap;justify-content:space-between;gap:12px;align-items:baseline}
h1{margin:0;font:700 22px/1.25 'Iowan Old Style',Palatino,Georgia,serif}
h2{margin:24px 0 10px;font:700 15px/1.3 'Iowan Old Style',Palatino,Georgia,serif;border-top:1px solid var(--line);padding-top:16px}
.muted{color:var(--muted);font-size:12.5px}
.summary-table,.digest-table,table{width:100%;border-collapse:collapse;font-variant-numeric:tabular-nums}
th,td{padding:8px 6px;border-bottom:1px solid var(--line);text-align:start;vertical-align:top}
th{font-size:12px;color:var(--muted);font-weight:600}
.num{text-align:end;white-space:nowrap}
.dot{display:inline-block;width:9px;height:9px;border-radius:50%;margin-inline-end:8px;vertical-align:middle}
.rhythm{display:grid;grid-template-columns:repeat(7,minmax(0,1fr));gap:10px;padding:8px 0 4px;font-variant-numeric:tabular-nums}
.day-col{display:grid;justify-items:center;gap:4px}
.day-track{width:100%;max-width:34px;height:52px;display:flex;align-items:flex-end;justify-content:center;border-bottom:1px solid var(--line);padding-bottom:3px}
.day-fill{width:16px;border-radius:3px 3px 0 0;background:var(--line)}
.day-col.is-active .day-fill{background:var(--good)}
.day-count{font-size:12px;font-weight:600}
.day-date{font-size:11px;color:var(--muted)}
.clean-list{list-style:none;margin:0;padding:0;display:grid;gap:12px}
.clean-list li{padding-bottom:10px;border-bottom:1px solid var(--line)}
.clean-list p{margin:3px 0}
.item-head{display:flex;justify-content:space-between;gap:12px}
.meta{font-size:12px;color:var(--muted)}
footer{margin-top:24px;padding-top:14px;border-top:1px solid var(--line);font-size:12px;color:var(--muted)}
@media print{body{background:#fff;padding:0}main{border:0;padding:0;max-width:none}:root,:root[data-theme='dark']{--bg:#fff;--panel:#fff;--ink:#111;--muted:#555;--line:#ddd;--good:#1b6b46}}
"#;

    format!(
        "<!DOCTYPE html>\n\
         <html lang=\"{lang}\" dir=\"{dir}\" data-theme=\"{theme}\" data-skin=\"{skin}\">\n\
         <head>\n\
         <meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\">\n\
         <title>{escaped_title}</title>\n\
         <style>{css}</style>\n\
         </head>\n\
         <body>\n\
         <main>\n\
         <header>\n\
           <div>\n\
             <h1>{escaped_title}</h1>\n\
             <p class=\"muted\">Offline progress record · Generated {report_date}</p>\n\
           </div>\n\
           <span class=\"muted\">Didactum Local Ledger</span>\n\
         </header>\n\
         <table class=\"summary-table\">\n\
           <thead><tr><th>Metric</th><th class=\"num\">Last 7 Days</th><th class=\"num\">Last 30 Days</th></tr></thead>\n\
           <tbody>\n\
             <tr><td>Sessions completed</td><td class=\"num\"><strong>{w_sess}</strong></td><td class=\"num\">{m_sess}</td></tr>\n\
             <tr><td>Active study days</td><td class=\"num\"><strong>{w_days} / 7</strong></td><td class=\"num\">{m_days} / 30</td></tr>\n\
             <tr><td>Flashcards reviewed</td><td class=\"num\"><strong>{w_cards}</strong></td><td class=\"num\">{m_cards}</td></tr>\n\
             <tr><td>Quizzes passed</td><td class=\"num\"><strong>{w_quiz}</strong></td><td class=\"num\">{m_quiz}</td></tr>\n\
             <tr><td>Misconceptions cleared</td><td class=\"num\"><strong>{w_misc}</strong></td><td class=\"num\">{m_misc}</td></tr>\n\
           </tbody>\n\
         </table>\n\
         <h2>7-Day Study Rhythm</h2>\n\
         <div class=\"rhythm\">{rhythm_html}</div>\n\
         <h2>Verified Subject Mastery</h2>\n\
         {subjects_html}\n\
         <h2>Repaired Misconceptions</h2>\n\
         {repaired_html}\n\
         <h2>Completed Study Sessions</h2>\n\
         {sessions_html}\n\
         <footer>Generated offline from local SQLite study records. Private tutor chat transcripts are excluded.</footer>\n\
         </main>\n\
         </body>\n\
         </html>\n",
        lang = escape_html(appearance.locale.code),
        dir = escape_html(appearance.locale.dir()),
        theme = escape_html(active_theme),
        skin = escape_html(active_skin),
        escaped_title = escape_html(&title),
        w_sess = digest.week.sessions_completed,
        m_sess = digest.month.sessions_completed,
        w_days = digest.week.active_days,
        m_days = digest.month.active_days,
        w_cards = digest.week.cards_reviewed,
        m_cards = digest.month.cards_reviewed,
        w_quiz = digest.week.quizzes_passed,
        m_quiz = digest.month.quizzes_passed,
        w_misc = digest.week.misconceptions_cleared,
        m_misc = digest.month.misconceptions_cleared,
    )
}

fn needs_stage_bundle(html: &str) -> bool {
    contains_start_tag(html, "didactum-stage")
        || contains_start_tag(html, "didactum-kinetic")
        || contains_start_tag(html, "didactum-stack")
        || contains_start_tag(html, "didactum-motion")
        || contains_start_tag(html, "didactum-scene3d")
}

#[cfg(test)]
mod tests {
    use super::{export_standalone_html, needs_stage_bundle, ExportAppearance, ExportAssets};
    use protocol::locale::DEFAULT_LOCALE;
    use protocol::types::{Difficulty, ExplainerDetail, ExplainerKind, ExplainerSummary};

    #[test]
    fn injects_stage_bundle_for_stage_kinetic_and_stack_tags() {
        assert!(needs_stage_bundle("<didactum-stage></didactum-stage>"));
        assert!(needs_stage_bundle("<didactum-kinetic></didactum-kinetic>"));
        assert!(needs_stage_bundle("<didactum-stack></didactum-stack>"));
        assert!(needs_stage_bundle("<didactum-motion></didactum-motion>"));
        assert!(needs_stage_bundle("<didactum-scene3d></didactum-scene3d>"));
        assert!(!needs_stage_bundle("<didactum-quiz></didactum-quiz>"));
        assert!(!needs_stage_bundle("<p>didactum-stack in text</p>"));
    }

    #[test]
    fn exported_board_escapes_html_comment_before_script_tag_in_inlined_stage_js() {
        let detail = ExplainerDetail {
            summary: ExplainerSummary {
                id: "exp-board".into(),
                slug: "export-board".into(),
                title: "Export Board".into(),
                kind: ExplainerKind::Board,
                difficulty: Difficulty::Intermediate,
                summary: "Stage board".into(),
                subject_id: None,
                subject_name: None,
                subject_color: None,
                topic_id: None,
                topic_name: None,
                tags: vec!["stage".into()],
                pinned: false,
                mastery_score: 0.0,
                current_version: 1,
                due_cards: 0,
                created_at: 0,
                updated_at: 0,
                last_studied_at: None,
            },
            state: serde_json::json!({}),
            state_revision: 0,
            store: serde_json::json!({}),
            versions: vec![],
            links: vec![],
            flashcards: vec![],
            recent_quizzes: vec![],
            origin_chat: None,
        };
        let raw_html = "<!doctype html><html><head><title>Board</title></head><body><didactum-stage data-ir=\"1\"><script type=\"application/json\">[]</script></didactum-stage></body></html>";
        let fake_stage_js = r#"function esc(s){return s.replace(/<!--/g,"\\u003c!--");}const t=`<script>${x}</script>`;"#;
        let exported = export_standalone_html(
            &detail,
            raw_html,
            &ExportAssets {
                kit_css: "",
                runtime_js: "",
                kit_js: "",
                siblings: &[("stage", fake_stage_js)],
            },
            &ExportAppearance {
                theme: "light",
                skin: "modern",
                locale: DEFAULT_LOCALE,
            },
        );
        let stage_tag = "<script data-didactum-kit data-didactum-lazy=\"stage\">";
        let start = exported.find(stage_tag).expect("inlined stage script");
        let rest = &exported[start + stage_tag.len()..];
        let end = rest.find("</script>").expect("closing stage script tag");
        let inlined = &rest[..end];
        assert!(!inlined.contains("<!--"), "raw <!-- puts HTML parser into double-escaped script state");
        assert!(inlined.contains("<\\u0021--"), "escaped comment preserves JS string/regex semantics");
        assert!(!inlined.contains("</script"), "raw </script must stay escaped");
        assert!(exported[start + stage_tag.len() + end..].contains("<didactum-stage"));
    }
}
