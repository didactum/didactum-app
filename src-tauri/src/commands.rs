use std::path::Path;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use protocol::constants::files::FileKind;
use db::{AppendMessageInput, DbError, OrganizeExplainerInput, SaveAttachmentInput};
use local_engine::engine::LocalEngine;
use local_engine::{DadeEngine, ProgressSink};
use protocol::{
    ApiError, Difficulty, ErrorCode, ExplainerKind, FlashcardRating, ModelCatalogItem,
    LocalEngineUpdateInfo, SearchQuery, SearchScope, ToolCallRecord, TrailOrigin, TutorStreamEvent,
};
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::State;
use tutor::{
    AttachmentKind, CancelToken, InklingClient, InklingClientConfig, ProcessedAttachment,
    TurnRequest, TutorEngine,
};

use crate::chat_turn::TurnGuard;
use crate::product_commands;
use crate::state::{content_error_to_api, AppEvent, AppState};
use crate::cli_sandbox::{CliChatError, CliProvider};
use crate::updater;
use crate::tutor_host::{load_learner_profile, store_learner_profile, AppTutorHost};

fn default_conversation_title() -> &'static str {
    if protocol::product::has_mode("study") {
        "New Study Session"
    } else {
        "New chat"
    }
}

/// Lenient camelCase search query deserialization so optional booleans/fields default cleanly.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SearchQueryInput {
    q: String,
    scope: Option<SearchScope>,
    subject: Option<String>,
    topic: Option<String>,
    kind: Option<ExplainerKind>,
    tag: Option<String>,
    due_only: bool,
    pinned_only: bool,
    max_mastery: Option<f64>,
    limit: Option<usize>,
}

impl From<SearchQueryInput> for SearchQuery {
    fn from(v: SearchQueryInput) -> Self {
        Self {
            q: v.q,
            scope: v.scope,
            subject: v.subject,
            topic: v.topic,
            kind: v.kind,
            tag: v.tag,
            due_only: v.due_only,
            pinned_only: v.pinned_only,
            max_mastery: v.max_mastery,
            limit: v.limit,
        }
    }
}

/// Canonical command dispatcher shared by both Tauri IPC and the headless HTTP E2E server.
pub async fn dispatch_command(
    state: &Arc<AppState>,
    cmd: &str,
    args: Value,
) -> Result<Value, ApiError> {
    let args = if args.is_null() { json!({}) } else { args };
    if !is_status_poll(cmd) {
        state.touch_activity();
    }
    state.control.on_command(cmd, &args)?;
    if matches!(cmd, "list_messages" | "send_chat_message") {
        if let Some(id) = args.get("conversationId").and_then(Value::as_str) {
            state.note_conversation(id);
        }
    }

    match cmd {
        "get_app_info" => cmd_get_app_info(state, &args).await,
        "get_settings" => off_state(state, cmd_get_settings).await,
        "update_settings" => cmd_update_settings(state, args).await,

        "local_engine_status" => cmd_local_engine_status(state).await,
        "local_engine_models" => cmd_local_engine_models(state).await,
        "local_engine_install" => cmd_local_engine_install(state, args).await,
        "local_engine_start" => cmd_local_engine_start(state).await,
        "local_engine_stop" => cmd_local_engine_stop(state).await,
        "local_engine_download_model" => cmd_local_engine_download_model(state, args).await,
        "local_engine_cancel_download" => cmd_local_engine_cancel_download(state, args),
        "local_engine_pause_download" => cmd_local_engine_pause_download(state, args),
        "local_engine_delete_model" => cmd_local_engine_delete_model(state, args).await,
        "local_engine_delete_all_models" => cmd_local_engine_delete_all_models(state).await,
        "local_engine_import_local_model" => cmd_local_engine_import_local_model(state, args).await,
        "local_engine_set_offline_mode" => cmd_local_engine_set_offline_mode(state, args).await,
        "local_engine_set_active_model" => cmd_local_engine_set_active_model(state, args).await,

        "agents_list" => product_commands::agents_list(state).await,
        "agents_enroll" => {
            let id = req_str(&args, "id")?.to_string();
            product_commands::agents_enroll(state, id).await
        }
        "agents_disenroll" => {
            let id = req_str(&args, "id")?.to_string();
            product_commands::agents_disenroll(state, id).await
        }
        "agents_traffic" => product_commands::agents_traffic(state),
        "hardware_bench" => product_commands::hardware_report(state).await,
        "hardware_tune" => product_commands::hardware_tune(state).await,
        "license_status" => product_commands::license_get(state).await,
        "license_activate" => {
            let key = req_str(&args, "key")?.to_string();
            product_commands::license_activate(state, key).await
        }
        "license_recover" => {
            let email = req_str(&args, "email")?.to_string();
            product_commands::license_recover(state, email).await
        }
        "license_deactivate" => product_commands::license_deactivate(state).await,
        "license_refresh" => product_commands::license_refresh(state).await,
        "license_unlink" => {
            let device = req_str(&args, "deviceId")?.to_string();
            product_commands::license_unlink(state, device).await
        }
        "license_portal" => product_commands::license_portal(state).await,
        "local_engine_full_speed" => {
            let status = state.local_engine.retry_full_speed().await?;
            state.emit(AppEvent::LocalEngineStatus(status.clone()));
            to_json(status)
        }
        "local_engine_set_api_key" => cmd_local_engine_set_api_key(state, args).await,
        "local_engine_check_update" => cmd_local_engine_check_update(state).await,
        "local_engine_update" => cmd_local_engine_update().await,

        "agy_status" => cmd_agy_status(state).await,
        "agy_refresh_models" => cmd_agy_refresh_models(state).await,
        "claude_status" => cmd_claude_status(state).await,
        "engines_status" => cmd_engines_status(state).await,
        "set_inference_selection" => cmd_set_inference_selection(state, args).await,

        "app_update_status" => to_json(state.updater.status()),
        "app_update_check" => cmd_app_update_check(state).await,
        "app_update_stage" => cmd_app_update_stage(state).await,
        "app_update_apply" => cmd_app_update_apply(state).await,
        "app_update_open_installer" => cmd_app_update_open_installer(state).await,
        "app_update_set_source" => cmd_app_update_set_source(state, args).await,
        "app_update_set_channel" => cmd_app_update_set_channel(state, args).await,
        "app_update_resume" => Ok(json!({ "conversationId": state.take_resume_conversation() })),
        "session_checkpoint_save" => {
            off_state(state, move |s| {
                s.db().save_session_checkpoint(
                    req_str(&args, "kind")?,
                    opt_str(&args, "scope").unwrap_or(""),
                    req_str(&args, "payload")?,
                )?;
                Ok(Value::Null)
            })
            .await
        }
        "session_checkpoint_clear" => {
            off_state(state, move |s| {
                s.db().clear_session_checkpoint(
                    req_str(&args, "kind")?,
                    opt_str(&args, "scope").unwrap_or(""),
                )?;
                Ok(Value::Null)
            })
            .await
        }
        "session_checkpoint_list" => {
            off_state(state, |s| to_json(s.db().take_session_checkpoints()?)).await
        }
        "app_hot_boot_ok" => cmd_app_hot_boot_ok(state),
        "app_hot_boot_failed" => cmd_app_hot_boot_failed(state, &args),

        "kiosk_status" => off_state(state, cmd_kiosk_status).await,
        "kiosk_set_password" => off_state(state, move |s| cmd_kiosk_set_password(s, args)).await,
        "kiosk_set_auto_enter" => off_state(state, move |s| cmd_kiosk_set_auto_enter(s, args)).await,
        "kiosk_enable" => off_state(state, move |s| cmd_kiosk_enable(s, args)).await,
        "kiosk_disable" => cmd_kiosk_disable(state, args).await,

        "profiles_list" => to_json(state.list_profiles()),
        "profiles_create" => cmd_profiles_create(state, args).await,
        "profiles_switch" => cmd_profiles_switch(state, args).await,
        "profiles_rename" => cmd_profiles_rename(state, args).await,
        "profiles_delete" => cmd_profiles_delete(state, args).await,
        "profile_archive_export" => cmd_profile_archive_export(state).await,
        "profile_archive_merge" => cmd_profile_archive_merge(state, args).await,
        "profile_sync_folder" => cmd_profile_sync_folder(state, args).await,

        "get_learner_profile" => off_state(state, cmd_get_learner_profile).await,
        "update_learner_profile" => cmd_update_learner_profile(state, args).await,

        "list_subjects_tree" => off_state(state, cmd_list_subjects_tree).await,
        "upsert_subject" => off_state(state, move |s| cmd_upsert_subject(s, args)).await,
        "upsert_topic" => off_state(state, move |s| cmd_upsert_topic(s, args)).await,
        "delete_subject" => off_state(state, move |s| cmd_delete_subject(s, args)).await,
        "delete_topic" => off_state(state, move |s| cmd_delete_topic(s, args)).await,

        "syllabus_list" => off_state(state, cmd_syllabus_list).await,
        "syllabus_get_active" => off_state(state, |s| to_json(s.db().active_syllabus()?)).await,
        "get_syllabus_coverage" => off_state(state, |s| to_json(s.db().syllabus_coverage()?)).await,
        "get_exam_readiness" => off_state(state, |s| to_json(s.db().exam_readiness()?)).await,
        "syllabus_set_active" => off_state(state, move |s| cmd_syllabus_set_active(s, args)).await,
        "syllabus_set_target_date" => {
            off_state(state, move |s| cmd_syllabus_set_target_date(s, args)).await
        }
        "syllabus_import_text" => off_state(state, move |s| cmd_syllabus_import_text(s, args)).await,
        "syllabus_import_file" => cmd_syllabus_import_file(state, args).await,
        "syllabus_delete" => off_state(state, move |s| cmd_syllabus_delete(s, args)).await,
        "reclassify_uncategorized_explainers" => {
            off_state(state, cmd_reclassify_uncategorized).await
        }
        "reclassify_undo" => off_state(state, move |s| cmd_reclassify_undo(s, args)).await,
        "import_flashcard_deck" => cmd_import_flashcard_deck(state, args).await,
        "export_flashcard_deck" => cmd_export_flashcard_deck(state, args).await,
        "stage_pulse" => {
            let kind = opt_str(&args, "kind").unwrap_or("tick");
            let target = opt_str(&args, "target").map(str::to_string);
            let pulse = crate::tutor_host::handle_stage_pulse(kind);
            if let Some(canonical) = pulse {
                state.emit(AppEvent::StagePulse {
                    kind: canonical.to_string(),
                    target,
                });
            }
            Ok(json!({
                "accepted": pulse.is_some(),
                "emitted": pulse.is_some(),
                "pulse": pulse,
            }))
        }
        "stage_rpc" => off_state(state, move |s| cmd_stage_rpc(s, args)).await,
        "sheet_express" => off_state(state, move |s| cmd_sheet_express(s, args)).await,
        "sheet_look" => off_state(state, move |s| cmd_sheet_look(s, args)).await,
        "sheet_find" => {
            let need = opt_str(&args, "need").unwrap_or("");
            let result = didactum_mcp::playbooks::find_unified(need, stage::Senses::ALL);
            Ok(json!({ "need": need, "result": result }))
        }
        "sheet_read" => cmd_sheet_read(state, args).await,
        "export_sheet_mp4" => off_state(state, move |s| cmd_export_sheet_mp4(s, args)).await,

        "list_explainers" => off_state(state, move |s| cmd_list_explainers(s, args)).await,
        "get_explainer" => off_state(state, move |s| cmd_get_explainer(s, args)).await,
        "open_explainer_showing" => {
            off_state(state, move |s| cmd_open_explainer_showing(s, args)).await
        }
        "organize_explainer" => off_state(state, move |s| cmd_organize_explainer(s, args)).await,
        "delete_explainer" => off_state(state, move |s| cmd_delete_explainer(s, args)).await,
        "restore_explainer" => off_state(state, move |s| cmd_restore_explainer(s, args)).await,
        "list_conversation_trail" => {
            off_state(state, move |s| cmd_list_conversation_trail(s, args)).await
        }
        "trail_visit" => off_state(state, move |s| cmd_trail_visit(s, args)).await,
        "bring_back_explainer_version" => {
            off_state(state, move |s| cmd_bring_back_explainer_version(s, args)).await
        }
        "purge_explainer" => off_state(state, move |s| cmd_purge_explainer(s, args)).await,
        "list_recently_deleted" => off_state(state, cmd_list_recently_deleted).await,
        "list_concept_graph" => off_state(state, move |s| cmd_list_concept_graph(s, args)).await,
        "list_retrievability" => {
            off_state(state, |s| to_json(s.db().retrievability_by_explainer()?)).await
        }
        "weakest_prerequisite" => {
            off_state(state, move |s| {
                to_json(s.db().weakest_prerequisite(req_str(&args, "explainerId")?)?)
            })
            .await
        }
        "export_explainer_html" => {
            off_state(state, move |s| cmd_export_explainer_html(s, args)).await
        }
        "build_cheatsheet" => cmd_build_cheatsheet(state, args).await,
        "enrich_cheatsheet" => cmd_enrich_cheatsheet(state, args).await,
        "search_library" => off_state(state, move |s| cmd_search_library(s, args)).await,
        "explainer_store_patch" => {
            off_state(state, move |s| cmd_explainer_store_patch(s, args)).await
        }
        "explainer_action" => off_state(state, move |s| cmd_explainer_action(s, args)).await,
        "arc_evidence" => off_state(state, move |s| cmd_arc_evidence(s, args)).await,

        "list_due_flashcards" => off_state(state, move |s| cmd_list_due_flashcards(s, args)).await,
        "pre_exam_sprint" => off_state(state, move |s| cmd_pre_exam_sprint(s, args)).await,
        "list_practice_candidates" => {
            off_state(state, move |s| cmd_list_practice_candidates(s, args)).await
        }
        "list_open_misconceptions" => {
            off_state(state, move |s| {
                to_json(
                    s.db()
                        .list_open_misconceptions(opt_str(&args, "explainerId"))?,
                )
            })
            .await
        }
        "forge_trap_exam" => off_state(state, move |s| cmd_forge_trap_exam(s, args)).await,
        "resolve_misconception" => {
            off_state(state, move |s| cmd_resolve_misconception(s, args)).await
        }
        "forge_subject_exam" => off_state(state, move |s| cmd_forge_subject_exam(s, args)).await,
        "submit_subject_exam" => off_state(state, move |s| cmd_submit_subject_exam(s, args)).await,
        "rate_flashcard" => off_state(state, move |s| cmd_rate_flashcard(s, args)).await,
        "undo_flashcard_rating" => {
            off_state(state, move |s| cmd_undo_flashcard_rating(s, args)).await
        }
        "get_study_stats" => off_state(state, cmd_get_study_stats).await,
        "record_study_session" => off_state(state, move |s| cmd_record_study_session(s, args)).await,
        "get_study_digest" => off_state(state, move |s| cmd_get_study_digest(s, args)).await,
        "export_study_digest_html" => {
            off_state(state, move |s| cmd_export_study_digest_html(s, args)).await
        }

        "list_conversations" => off_state(state, cmd_list_conversations).await,
        "create_conversation" => off_state(state, move |s| cmd_create_conversation(s, args)).await,
        "delete_conversation" => off_state(state, move |s| cmd_delete_conversation(s, args)).await,
        "restore_conversation" => off_state(state, move |s| cmd_restore_conversation(s, args)).await,
        "purge_conversation" => off_state(state, move |s| cmd_purge_conversation(s, args)).await,
        "list_messages" => off_state(state, move |s| cmd_list_messages(s, args)).await,
        "list_attachments" => off_state(state, move |s| cmd_list_attachments(s, args)).await,
        "get_source_work" => off_state(state, move |s| cmd_get_source_work(s, args)).await,
        "save_source_work" => off_state(state, move |s| cmd_save_source_work(s, args)).await,
        "link_source_explainer" => {
            off_state(state, move |s| cmd_link_source_explainer(s, args)).await
        }
        "list_explainer_sources" => {
            off_state(state, move |s| cmd_list_explainer_sources(s, args)).await
        }
        "list_pending_arrivals" => cmd_list_pending_arrivals(state),
        "draft_flashcards_from_attachment" => {
            off_state(state, move |s| cmd_draft_flashcards_from_attachment(s, args)).await
        }
        "upload_attachment" => cmd_upload_attachment(state, args).await,
        "open_attachment_showing" => cmd_open_attachment_showing(state, args).await,
        "phone_drop_start" => cmd_phone_drop_start(state, args).await,
        "phone_drop_stop" => cmd_phone_drop_stop(state),
        "ingest_airdrop_file" => {
            let result = cmd_ingest_airdrop_file(state, args).await;
            if result.is_err() {
                state
                    .telemetry
                    .record_error_async("airdrop_error", serde_json::Map::new())
                    .await;
            }
            result
        }
        "share_app_via_airdrop" => Err(ApiError::unavailable(
            concat!("Sharing ", protocol::brand_display!(), " over AirDrop needs the ", protocol::brand_display!(), " app on a Mac."),
        )),
        "send_chat_message" => cmd_send_chat_message(state, args).await,
        _ if cmd.starts_with("tasks_") => crate::tasks::command(state, cmd, args).await,
        "stop_chat_generation" => cmd_stop_chat_generation(state, args),
        "chat_turn_active" => Ok(json!({ "active": state.has_active_turn(req_str(&args, "conversationId")?) })),
        "list_lesson_builds" => {
            off_state(state, move |s| {
                to_json(s.builds.list(s, req_str(&args, "conversationId")?)?)
            })
            .await
        }
        "cancel_lesson_build" => {
            off_state(state, move |s| {
                to_json(s.builds.cancel(s, &s.profiles.active(), req_str(&args, "id")?)?)
            })
            .await
        }
        "retry_lesson_build" => {
            off_state(state, move |s| to_json(s.builds.retry(s, req_str(&args, "id")?)?)).await
        }

        "cast_status" => cmd_cast_status(state),
        "cast_start" => cmd_cast_start(state, args).await,
        "cast_stop" => cmd_cast_stop(state).await,
        "cast_set_sight_enabled" => cmd_cast_set_sight_enabled(state, args).await,
        "cast_latest_frame" => cmd_cast_latest_frame(state),
        "cast_list_snapshots" => cmd_cast_list_snapshots(state),
        "cast_get_snapshot" => cmd_cast_get_snapshot(state, args).await,
        "cast_capture_now" => cmd_cast_capture_now(state).await,
        "cast_clear_snapshots" => cmd_cast_clear_snapshots(state).await,
        "cast_prepare_deck_context" => cmd_cast_prepare_deck_context(state, args).await,
        "cast_build_deck" => cmd_cast_build_deck(state, args).await,
        "cast_reset_trusted_devices" => cmd_cast_reset_trusted_devices(state),
        "cast_set_airplay_policy" => cmd_cast_set_airplay_policy(state, args).await,
        "cast_update_deck_state" => cmd_cast_update_deck_state(state, args),
        "cast_share_lesson" => cmd_cast_share_lesson(state, args).await,
        "cast_unshare_lesson" => cmd_cast_unshare_lesson(state, args),
        "cast_sight_status" => cmd_cast_sight_status(state),
        "cast_sight_pause" => cmd_cast_sight_pause(state, args),
        "cast_sight_analyze_now" => cmd_cast_sight_analyze_now(state).await,
        "cast_sight_dismiss" => cmd_cast_sight_dismiss(state),
        "cast_sight_clear" => cmd_cast_sight_clear(state),
        "cast_sight_transcript" => cmd_cast_sight_transcript(state, args),
        "cast_speech_status" => cmd_cast_speech_status(),
        // The speech frameworks can block on the audio stack, so they stay off the async workers.
        "speak_text" => off_worker(move || cmd_speak_text(&args)).await,
        "speak_stop" => {
            off_worker(|| Ok(json!({ "wasSpeaking": tutor::stop_speaking() }))).await
        }
        "voice_dictation_start" => off_worker(move || cmd_voice_dictation_start(&args)).await,
        "voice_dictation_stop" => {
            off_worker(|| {
                tutor::dictation_stop();
                Ok(json!({ "stopped": true }))
            })
            .await
        }
        "voice_dictation_poll" => off_worker(|| to_json(tutor::dictation_poll())).await,
        "cast_discover_peers" => cmd_cast_discover_peers(state).await,
        "cast_send_status" => cmd_cast_send_status(state),
        "cast_send_start" => cmd_cast_send_start(state, args).await,
        "cast_send_stop" => cmd_cast_send_stop(state).await,
        "open_privacy_settings" => cmd_open_privacy_settings(state, &args),

        "telemetry_record_explainer" => cmd_telemetry_record_explainer(state, &args).await,
        "telemetry_record_study" => {
            off_state(state, move |s| cmd_telemetry_record_study(s, &args)).await
        }
        "telemetry_report_frontend_error" => {
            off_state(state, move |s| cmd_telemetry_report_frontend_error(s, &args)).await
        }
        "control_reply" => {
            let id = req_str(&args, "id")?;
            let ok = args.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let outcome = opt_str(&args, "outcome").map(str::to_string);
            let error = opt_str(&args, "error").map(str::to_string);
            let matched = state.control.reply_show(id, ok, outcome, error);
            Ok(json!({ "ok": matched }))
        }
        "control_view" => {
            let by_agent = opt_str(&args, "by") == Some("agent");
            let view: crate::control::ControlView = serde_json::from_value(args)
                .map_err(|e| ApiError::bad_request(format!("invalid control_view: {e}")))?;
            state.control.update_view(view, by_agent);
            Ok(json!({ "ok": true, "live": state.control.live() }))
        }

        unknown => Err(ApiError::not_found(format!("unknown command '{unknown}'"))),
    }
}

/// What the UI asks on its own, on a timer or at start: not a sign that anyone is there.
fn is_status_poll(cmd: &str) -> bool {
    matches!(
        cmd,
        "get_app_info"
            | "get_settings"
            | "control_reply"
            | "control_view"
            | "local_engine_status"
            | "local_engine_models"
            | "agy_status"
            | "claude_status"
            | "engines_status"
            | "app_update_status"
            | "app_update_resume"
            | "app_hot_boot_ok"
            | "app_hot_boot_failed"
            | "kiosk_status"
            | "agents_traffic"
            | "license_status"
            | "profiles_list"
            | "get_study_stats"
            | "get_study_digest"
            | "cast_status"
            | "cast_latest_frame"
            | "cast_list_snapshots"
            | "cast_sight_status"
            | "cast_speech_status"
            | "voice_dictation_poll"
            | "cast_send_status"
            | "telemetry_record_explainer"
    )
}

/* ---------------- app & settings ---------------- */

/// How long the launch snapshot waits for a local engine probe or CLI discovery. A slower one
/// finishes in the background and the Studio asks for it after it has rendered.
const BOOT_LOCAL_ENGINE_WAIT: Duration = Duration::from_millis(500);
const BOOT_CLI_WAIT: Duration = Duration::from_millis(150);

/// Everything the Studio needs to render, in one reply.
async fn cmd_get_app_info(state: &Arc<AppState>, args: &Value) -> Result<Value, ApiError> {
    let probe_slugs: Vec<String> = args
        .get("probeSlugs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let (local_engine, clis, db_snapshot) = tokio::join!(
        boot_local_engine_status(state),
        boot_cli_status(state),
        off_state(state, move |s| {
            let settings = s.get_settings()?;
            let db = s.db();
            let found_slugs: Vec<String> = probe_slugs
                .into_iter()
                .filter(|slug| db.get_explainer(slug).is_ok())
                .collect();
            let study_stats = db.get_study_stats()?;
            let subjects = db.list_subjects_tree()?;
            let conversations = db.list_conversations(None)?;
            let kiosk_status = s.kiosk.status(&s.machine_db)?;
            let learner_profile = load_learner_profile(&db);
            Ok((
                settings,
                found_slugs,
                study_stats,
                subjects,
                conversations,
                kiosk_status,
                learner_profile,
            ))
        })
    );
    let (local_engine_status, local_engine_pending) = local_engine;
    let (
        settings,
        found_slugs,
        study_stats,
        subjects,
        conversations,
        kiosk_status,
        learner_profile,
    ) = db_snapshot?;
    let engines = clis.map(|(agy, claude)| {
        let custom = custom_engine_stub(&settings);
        engines_status_payload(&local_engine_status, &agy, &claude, custom, &settings)
    });
    let runtime_override = state.runtime_override();
    Ok(json!({
        "contentOrigin": state.content_origin,
        "appOrigins": state.app_origins,
        "activeVersion": state.updater.status().current_version,
        "runtimeVersion": content::active_runtime_version(runtime_override.as_ref()),
        "dataDir": state.data_dir.display().to_string(),
        "theme": settings.theme,
        "skin": settings.skin,
        "settings": settings,
        "studyStats": study_stats,
        "subjects": subjects,
        "conversations": conversations,
        "foundSlugs": found_slugs,
        "localEngineStatus": local_engine_status,
        "localEnginePending": local_engine_pending,
        "engines": engines,
        "castStatus": state.cast.status(),
        "kioskStatus": kiosk_status,
        "learnerProfile": learner_profile,
        "profiles": state.list_profiles(),
        "pendingArrivals": pending_arrival_payloads(state),
    }))
}

/// The status already held when the server is healthy, else a probe waited on briefly.
async fn boot_local_engine_status(state: &Arc<AppState>) -> (protocol::LocalEngineStatus, bool) {
    let cached = state.local_engine.status();
    let local_engine = state.local_engine.clone();
    let probe = tokio::spawn(async move { local_engine.refresh_health().await });
    if cached.running && cached.last_error.is_none() {
        return (cached, false);
    }
    match tokio::time::timeout(BOOT_LOCAL_ENGINE_WAIT, probe).await {
        Ok(Ok(fresh)) => (fresh, false),
        _ => (cached, true),
    }
}

async fn boot_cli_status(
    state: &Arc<AppState>,
) -> Option<(crate::agy::AgyStatus, crate::claude_cli::ClaudeCliStatus)> {
    let state = Arc::clone(state);
    // Spawned, so giving up on the wait leaves discovery running.
    let discovery = tokio::spawn(async move { tokio::join!(state.agy.status(), state.claude.status()) });
    tokio::time::timeout(BOOT_CLI_WAIT, discovery).await.ok()?.ok()
}

fn cmd_get_settings(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let settings = state.get_settings()?;
    to_json(settings)
}

async fn cmd_update_settings(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let obj = args
        .as_object()
        .ok_or_else(|| ApiError::bad_request("update_settings expects a JSON object"))?
        .clone();

    // Refused before anything in the request is applied.
    if ["offlineMode", "kioskAllowAirdrop", "updateUrl"].iter().any(|key| obj.contains_key(*key)) {
        refuse_while_kiosk_locked(state)?;
    }

    let theme = match obj.get("theme") {
        Some(theme_val) => Some(
            theme_val
                .as_str()
                .map(str::trim)
                .filter(|t| matches!(*t, "light" | "dark" | "system"))
                .ok_or_else(|| {
                    ApiError::bad_request("theme must be one of 'light', 'dark', or 'system'")
                })?
                .to_string(),
        ),
        None => None,
    };

    let skin = match obj.get("skin") {
        Some(skin_val) => Some(
            skin_val
                .as_str()
                .map(str::trim)
                .filter(|s| matches!(*s, "classic" | "modern" | "minimalist"))
                .ok_or_else(|| {
                    ApiError::bad_request("skin must be one of 'classic', 'modern', or 'minimalist'")
                })?
                .to_string(),
        ),
        None => None,
    };

    let offline_mode = match obj.get("offlineMode") {
        Some(offline_val) => Some(
            offline_val
                .as_bool()
                .ok_or_else(|| ApiError::bad_request("offlineMode must be a boolean"))?,
        ),
        None => None,
    };

    let active_model = match obj.get("activeModel") {
        Some(model_val) => {
            if model_val.is_null() {
                Some(Value::Null)
            } else if let Some(model) = model_val.as_str() {
                let trimmed = model.trim();
                if trimmed.is_empty() {
                    Some(Value::Null)
                } else {
                    Some(Value::String(trimmed.to_string()))
                }
            } else {
                return Err(ApiError::bad_request(
                    "activeModel must be a string or null",
                ));
            }
        }
        None => None,
    };

    let mut bool_settings = Vec::new();
    let mut forgot_telemetry = false;
    for (key, column) in [
        ("telemetryEnabled", "telemetry_enabled"),
        ("kioskAllowAirdrop", "kiosk_allow_airdrop"),
        ("thinkingEnabled", "thinking_enabled"),
        ("keepAwake", crate::state::SETTING_KEEP_AWAKE),
        ("walkthroughCompleted", crate::state::SETTING_WALKTHROUGH_COMPLETED),
    ] {
        if let Some(val) = obj.get(key) {
            let flag = val
                .as_bool()
                .ok_or_else(|| ApiError::bad_request(format!("{key} must be a boolean")))?;
            bool_settings.push((column, flag));
            if column == "telemetry_enabled" && !flag {
                forgot_telemetry = true;
            }
        }
    }

    let custom_instructions = match obj.get("customInstructions") {
        None => None,
        Some(Value::Null) => Some(Value::Null),
        Some(text) => {
            let text = text
                .as_str()
                .ok_or_else(|| ApiError::bad_request("customInstructions must be a string or null"))?;
            Some(tutor::clean_custom_instructions(text).map_or(Value::Null, Value::String))
        }
    };

    let update_url = obj.get("updateUrl").cloned();
    let onboarding_completed = match obj.get("onboardingCompleted") {
        Some(onboard_val) => Some(
            onboard_val
                .as_bool()
                .ok_or_else(|| ApiError::bad_request("onboardingCompleted must be a boolean"))?,
        ),
        None => None,
    };

    if theme.is_some() || skin.is_some() {
        off_state(state, move |s| {
            if let Some(theme) = theme {
                s.set_setting("theme", &Value::String(theme))?;
            }
            if let Some(skin) = skin {
                s.set_setting("skin", &Value::String(skin))?;
            }
            Ok(())
        })
        .await?;
    }

    if let Some(offline) = offline_mode {
        state.set_offline_mode(offline).await?;
    }

    let needs_post_offline_writes = active_model.is_some()
        || !bool_settings.is_empty()
        || custom_instructions.is_some()
        || update_url.is_some()
        || onboarding_completed.is_some();

    if needs_post_offline_writes {
        let maybe_settings = off_state(state, move |s| {
            if let Some(val) = active_model {
                s.set_setting("active_model", &val)?;
            }
            for (column, flag) in bool_settings {
                s.set_setting(column, &Value::Bool(flag))?;
                if column == "kiosk_allow_airdrop" {
                    s.kiosk.set_allow_airdrop(flag);
                }
                if column == crate::state::SETTING_KEEP_AWAKE {
                    s.power.set_enabled(flag);
                }
            }
            if let Some(text) = custom_instructions {
                s.set_setting(crate::state::SETTING_CUSTOM_INSTRUCTIONS, &text)?;
            }
            if let Some(url_val) = update_url {
                store_update_source(s, &url_val)?;
            }
            if let Some(done) = onboarding_completed {
                s.set_setting("onboarding_completed", &Value::Bool(done))?;
            }
            if forgot_telemetry {
                Ok(None)
            } else {
                to_json(s.get_settings()?).map(Some)
            }
        })
        .await?;
        // Turning reports on may be what a waiting benchmark needed.
        state.bench.wake();
        if let Some(settings) = maybe_settings {
            return Ok(settings);
        }
    }

    if forgot_telemetry {
        state.telemetry.forget_pending().await;
    }

    off_state(state, |s| to_json(s.get_settings()?)).await
}

/* ---------------- on-device engine ---------------- */

fn make_progress_sink(state: &Arc<AppState>) -> ProgressSink {
    let tx = state.event_tx.clone();
    Arc::new(move |progress| {
        let _ = tx.send(AppEvent::InstallProgress(progress));
    })
}

async fn cmd_local_engine_status(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let status = state.local_engine.refresh_health().await;
    to_json(status)
}

async fn cmd_local_engine_models(state: &Arc<AppState>) -> Result<Value, ApiError> {
    // `sysctl` blocks.
    let (swap, pressure) =
        tokio::task::spawn_blocking(|| (local_engine::swap_used_mb(), local_engine::memory_pressure()))
            .await
            .map_err(|e| ApiError::internal(format!("memory probe failed: {e}")))?;
    // What the picker offers depends on what a connected server is and holds.
    if state.local_engine.is_external() && state.local_engine.server_models().is_empty() {
        state.local_engine.refresh_health().await;
    }
    let base_url = state.local_engine.base_url();
    let models = state
        .local_engine
        .picker_models(swap, pressure, |model| {
            base_url
                .as_deref()
                .map(|url| !tutor::is_known_text_only_endpoint(url, model))
                .unwrap_or(true)
        })
        .await;
    to_json(models)
}

async fn cmd_local_engine_install(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    // The engine ships inside the app, so there is nothing to fetch: only check it is there.
    let method = args
        .get("method")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(other) = method.filter(|m| *m != "dade") {
        return Err(ApiError::bad_request(format!(
            "invalid install method '{other}'; expected 'dade'"
        )));
    }
    if DadeEngine.detect(&state.local_engine_dir).is_none() {
        return Err(local_engine::LocalEngineError::NotFound(
            concat!("This copy of ", protocol::brand_display!(), " is missing its engine. Reinstall ", protocol::brand_display!(), ".").into(),
        )
        .into());
    }

    let status = state.local_engine.refresh_health().await;
    state.emit(AppEvent::LocalEngineStatus(status.clone()));
    to_json(status)
}

async fn cmd_local_engine_start(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let status = state.local_engine.start().await?;
    state.emit(AppEvent::LocalEngineStatus(status.clone()));
    to_json(status)
}

async fn cmd_local_engine_stop(state: &Arc<AppState>) -> Result<Value, ApiError> {
    state.local_engine.stop().await?;
    let status = state.local_engine.status();
    state.emit(AppEvent::LocalEngineStatus(status.clone()));
    to_json(status)
}

async fn cmd_local_engine_download_model(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let repo_id = req_str(&args, "repoId")?;
    // Asked before gigabytes are fetched, not after.
    product_commands::require_model(state, repo_id).await?;
    let sink = make_progress_sink(state);
    let awake = state.power.hold();
    state.local_engine.download_model(repo_id, sink).await?;
    drop(awake);

    let status = state.local_engine.status();
    let catalog = local_engine::model_catalog(&status.hardware, &state.models_dir);
    let leaf = repo_id.rsplit('/').next().unwrap_or(repo_id);

    let item = catalog
        .into_iter()
        .find(|m| m.repo_id.eq_ignore_ascii_case(repo_id) || m.id.eq_ignore_ascii_case(leaf))
        .unwrap_or_else(|| ModelCatalogItem {
            id: leaf.to_string(),
            display_name: leaf.to_string(),
            repo_id: repo_id.to_string(),
            family: "mlx".to_string(),
            short_name: local_engine::model_short_name(leaf),
            family_label: String::new(),
            size_gb: 0.0,
            min_ram_gb: 16,
            supports_vision: true,
            recommended_for_host: false,
            deepest_for_host: false,
            decode_tok_s: None,
            estimated_decode_tok_s: None,
            speed_measured: false,
            intelligence_grade: 0,
            speed_grade: 0,
            is_fast_badge: false,
            tiny_for_host: false,
            short_of_ram: false,
            fit_label: "Installed".to_string(),
            fit: Default::default(),
            tier: None,
            tier_picks: Vec::new(),
            installed: true,
            local_path: None,
            local_id: None,
        });

    to_json(item)
}

fn cmd_local_engine_cancel_download(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let repo_id = opt_str(&args, "repoId");
    let cancelled = state.local_engine.cancel_download(repo_id);
    Ok(json!({ "cancelled": cancelled }))
}

fn cmd_local_engine_pause_download(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    Ok(json!({ "paused": state.local_engine.pause_download(opt_str(&args, "repoId")) }))
}

async fn cmd_local_engine_delete_model(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    refuse_while_kiosk_locked(state)?;
    let model_id = req_str(&args, "modelId")?.to_string();
    let report = state.local_engine.delete_model(&model_id).await?;
    let deleted_id = model_id.clone();
    off_state(state, move |s| {
        let matches = s
            .get_setting("active_model")?
            .and_then(|v| v.as_str().map(str::to_string))
            .is_some_and(|saved| local_engine::model_ids_match(&saved, &deleted_id));
        if matches {
            s.set_setting("active_model", &Value::Null)?;
        }
        Ok(())
    })
    .await?;
    let status = state.local_engine.status();
    state.emit(AppEvent::LocalEngineStatus(status));
    to_json(report)
}

async fn cmd_local_engine_delete_all_models(state: &Arc<AppState>) -> Result<Value, ApiError> {
    refuse_while_kiosk_locked(state)?;
    let external = state.local_engine.is_external();
    let report = state.local_engine.delete_all_models().await?;
    if !external {
        off_state(state, |s| s.set_setting("active_model", &Value::Null)).await?;
    }
    let status = state.local_engine.status();
    state.emit(AppEvent::LocalEngineStatus(status));
    to_json(report)
}

async fn cmd_local_engine_import_local_model(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let path_str = req_str(&args, "path")?.to_string();
    let models_dir = state.models_dir.clone();
    let item = tokio::task::spawn_blocking(move || {
        local_engine::import_local_model_dir(Path::new(&path_str), &models_dir)
    })
    .await
    .map_err(|e| ApiError::internal(format!("import task failed: {e}")))??;

    to_json(item)
}

async fn cmd_local_engine_set_offline_mode(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let offline = args
        .get("offline")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_request("missing boolean field 'offline'"))?;
    refuse_while_kiosk_locked(state)?;

    let status = state.set_offline_mode(offline).await?;
    to_json(status)
}

async fn cmd_local_engine_set_active_model(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let model_id = req_str(&args, "modelId")?.to_string();
    product_commands::require_model(state, &model_id).await?;
    let status = state.local_engine.use_model(&model_id).await?;
    off_state(state, move |s| {
        s.set_setting("active_model", &Value::String(model_id))
    })
    .await?;
    state.emit(AppEvent::LocalEngineStatus(status.clone()));
    tokio::spawn(product_commands::refresh_agents(Arc::clone(state)));
    to_json(status)
}

/// The key for a model server someone else runs. Saved machine-wide, never echoed back,
/// and an educator's call in Kiosk Mode: a wrong key cuts the tutor off.
async fn cmd_local_engine_set_api_key(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    if state.kiosk.is_active() {
        return Err(ApiError::new(
            ErrorCode::Forbidden,
            "Unlock Kiosk Mode to change the API key.",
        ));
    }
    let key = match args.get("apiKey") {
        None | Some(Value::Null) => None,
        Some(Value::String(key)) => Some(key.trim().to_string()).filter(|k| !k.is_empty()),
        Some(_) => return Err(ApiError::bad_request("apiKey must be a string or null")),
    };
    let stored = key.clone().map_or(Value::Null, Value::String);
    off_state(state, move |s| {
        crate::state::save_server_key(&s.machine_db, &stored)
    })
    .await?;
    state.local_engine.set_external_api_key(key);
    let status = state.local_engine.refresh_health().await;
    state.emit(AppEvent::LocalEngineStatus(status.clone()));
    to_json(status)
}

/// The engine is replaced only by an app update.
async fn cmd_local_engine_check_update(state: &Arc<AppState>) -> Result<Value, ApiError> {
    to_json(LocalEngineUpdateInfo {
        installed_version: state.local_engine.status().local_engine_version,
        latest_version: None,
        update_available: false,
        release_url: None,
        release_notes: None,
        managed_by_didactum: false,
    })
}

async fn cmd_local_engine_update() -> Result<Value, ApiError> {
    Err(local_engine::LocalEngineError::Conflict(concat!("The engine updates with ", protocol::brand_display!(), ".").into()).into())
}

/* ---------------- app updates ---------------- */

/// What decides where updates come from, and installing one, belong to the educator:
/// 403 while Kiosk Mode is locked.
fn refuse_while_kiosk_locked(state: &Arc<AppState>) -> Result<(), ApiError> {
    if !state.kiosk.is_active() {
        return Ok(());
    }
    Err(updater::Refusal {
        reason: updater::Blocked::KioskActive,
        message: "Kiosk Mode is on. An educator must unlock it before updates can be changed or installed."
            .into(),
    }
    .into())
}

fn store_update_source(state: &Arc<AppState>, value: &Value) -> Result<(), ApiError> {
    let stored = match value {
        Value::Null => Value::Null,
        Value::String(raw) if raw.trim().is_empty() => Value::Null,
        Value::String(raw) => {
            updater::parse_location(raw)?;
            Value::String(raw.trim().to_string())
        }
        _ => return Err(ApiError::bad_request("update source must be a string or null")),
    };
    state.set_setting("update_url", &stored)
}

/* ---------------- agy & claude (on-device CLIs, Kiosk-safe) ---------------- */

fn agy_status_payload(
    status: &crate::agy::AgyStatus,
    settings: &crate::state::AppSettings,
) -> Value {
    let selected_model = settings
        .agy_model
        .clone()
        .or_else(|| status.default_model.clone());
    json!({
        "installed": status.installed,
        "binaryPath": status.binary_path,
        "models": status.models,
        "defaultModel": status.default_model,
        "efforts": status.efforts,
        "error": status.error,
        "engineProvider": settings.engine_provider,
        "agyModel": selected_model,
        "agyEffort": settings.agy_effort,
        "offlineMode": settings.offline_mode,
    })
}

fn claude_status_payload(
    status: &crate::claude_cli::ClaudeCliStatus,
    settings: &crate::state::AppSettings,
) -> Value {
    let selected_model = settings
        .claude_model
        .clone()
        .or_else(|| status.default_model.clone());
    json!({
        "installed": status.installed,
        "binaryPath": status.binary_path,
        "version": status.version,
        "models": status.models,
        "defaultModel": status.default_model,
        "efforts": status.efforts,
        "error": status.error,
        "engineProvider": settings.engine_provider,
        "claudeModel": selected_model,
        "claudeEffort": settings.claude_effort,
        "offlineMode": settings.offline_mode,
    })
}

fn engines_status_payload(
    local_engine: &protocol::LocalEngineStatus,
    agy: &crate::agy::AgyStatus,
    claude: &crate::claude_cli::ClaudeCliStatus,
    custom: Value,
    settings: &crate::state::AppSettings,
) -> Value {
    let selected_agy_model = settings
        .agy_model
        .clone()
        .or_else(|| agy.default_model.clone());
    let selected_claude_model = settings
        .claude_model
        .clone()
        .or_else(|| claude.default_model.clone());
    json!({
        "provider": settings.engine_provider,
        "offlineMode": settings.offline_mode,
        "localEngine": local_engine,
        "agy": agy,
        "claude": claude,
        "custom": custom,
        "agyModel": selected_agy_model,
        "agyEffort": settings.agy_effort,
        "claudeModel": selected_claude_model,
        "claudeEffort": settings.claude_effort,
    })
}

/// Lightweight custom-engine snapshot for startup (no loopback probing on boot).
fn custom_engine_stub(settings: &crate::state::AppSettings) -> Value {
    json!({
        "url": settings.custom_endpoint_url,
        "model": settings.custom_model,
        "keySet": settings.custom_api_key_set,
        "reachable": false,
        "models": [],
        "discovered": [],
    })
}

/// The "Other Local / LAN Server" engine: the saved endpoint and its models, plus every
/// Ollama / LM Studio / llama.cpp / MLX-LM server found running on this Mac.
async fn custom_engine_payload(state: &Arc<AppState>, settings: &crate::state::AppSettings) -> Value {
    let key = custom_api_key(state);
    let saved = settings
        .custom_endpoint_url
        .clone()
        .filter(|url| !settings.offline_mode || local_engine::is_loopback_url(url));
    let (discovered, saved_models) = tokio::join!(local_engine::discover_local_engines(), async {
        match saved.as_deref() {
            Some(url) => local_engine::probe_openai_models(url, key.as_deref()).await,
            None => None,
        }
    });
    let discovered: Vec<Value> = discovered
        .iter()
        .map(|e| {
            json!({
                "label": e.kind.label(),
                "baseUrl": e.base_url,
                "models": e.models,
            })
        })
        .collect();
    json!({
        "url": settings.custom_endpoint_url,
        "model": settings.custom_model,
        "keySet": settings.custom_api_key_set,
        "reachable": saved_models.is_some(),
        "models": saved_models.unwrap_or_default(),
        "discovered": discovered,
    })
}

fn custom_api_key(state: &Arc<AppState>) -> Option<String> {
    state
        .get_setting(crate::state::SETTING_CUSTOM_API_KEY)
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(|k| k.trim().to_string()))
        .filter(|k| !k.is_empty())
}

async fn cmd_agy_status(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let (status, settings) =
        tokio::join!(state.agy.status(), off_state(state, |s| s.get_settings()));
    Ok(agy_status_payload(&status, &settings?))
}

async fn cmd_agy_refresh_models(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let (status, settings) =
        tokio::join!(state.agy.refresh(), off_state(state, |s| s.get_settings()));
    Ok(agy_status_payload(&status, &settings?))
}

async fn cmd_claude_status(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let (status, settings) =
        tokio::join!(state.claude.status(), off_state(state, |s| s.get_settings()));
    Ok(claude_status_payload(&status, &settings?))
}

async fn record_dependency_healed(state: &Arc<AppState>, dependency: &str, recovery: &str) {
    let mut extra = serde_json::Map::new();
    extra.insert("dependency".into(), json!(dependency));
    extra.insert("recovery".into(), json!(recovery));
    state
        .telemetry
        .record_error_async("dependency_healed", extra)
        .await;
}

async fn record_dependency_incident(state: &Arc<AppState>, dependency: &str, kind: &str) {
    let mut extra = serde_json::Map::new();
    extra.insert("dependency".into(), json!(dependency));
    extra.insert("kind".into(), json!(kind));
    state
        .telemetry
        .record_error_async("dependency_incident", extra)
        .await;
}

/// A re-probed CLI binary, handed to the retry attempt of [`run_cli_turn_with_reprobe`].
struct CliRefresh {
    binary_path: Option<std::path::PathBuf>,
    available_raw_ids: Vec<String>,
}

/// Runs one contained-CLI turn (`attempt(None, ..)`). A spawn failure before any visible text
/// re-probes the CLI (`reprobe`) and retries once with the refreshed binary, recording the
/// dependency healed or incident; a Kiosk `SecurityViolation` is recorded as `kiosk_error`.
async fn run_cli_turn_with_reprobe<Reprobe, ReprobeFut, Attempt, AttemptFut>(
    state: &Arc<AppState>,
    dependency: &'static str,
    display: &'static str,
    on_event: Box<dyn FnMut(tutor::ExternalDelta) + Send>,
    reprobe: Reprobe,
    mut attempt: Attempt,
) -> Result<tutor::ExternalTurnResult, tutor::TutorError>
where
    Reprobe: FnOnce() -> ReprobeFut,
    ReprobeFut: std::future::Future<Output = Option<CliRefresh>>,
    Attempt: FnMut(Option<CliRefresh>, Box<dyn FnMut(tutor::ExternalDelta) + Send>) -> AttemptFut,
    AttemptFut: std::future::Future<Output = Result<tutor::ExternalTurnResult, CliChatError>>,
{
    let emitted_visible = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sink = Arc::new(std::sync::Mutex::new(on_event));
    let make_emit = || -> Box<dyn FnMut(tutor::ExternalDelta) + Send> {
        let emitted_visible = Arc::clone(&emitted_visible);
        let sink = Arc::clone(&sink);
        Box::new(move |ev| {
            if matches!(&ev, tutor::ExternalDelta::Text(t) if !t.is_empty()) {
                emitted_visible.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            (sink.lock().unwrap_or_else(PoisonError::into_inner))(ev);
        })
    };

    let first = attempt(None, make_emit()).await;
    let outcome = match first {
        Err(err)
            if err.spawn_failure().is_some()
                && !emitted_visible.load(std::sync::atomic::Ordering::SeqCst) =>
        {
            tracing::warn!(
                error = err.spawn_failure().unwrap_or_default(),
                "{dependency} spawn failed before output; invalidating cache and re-probing"
            );
            let Some(refreshed) = reprobe().await else {
                record_dependency_incident(state, dependency, "unavailable").await;
                return Err(tutor::TutorError::Host(format!(
                    "{display} is unavailable and could not be found after re-probing. You can switch to Local AI in the Studio menu."
                )));
            };
            match attempt(Some(refreshed), make_emit()).await {
                Ok(result) => {
                    record_dependency_healed(state, dependency, "reprobe").await;
                    Ok(result)
                }
                Err(retry_err) if retry_err.is_launch_failure() => {
                    record_dependency_incident(state, dependency, "unavailable").await;
                    return Err(tutor::TutorError::Host(format!(
                        "{display} could not be launched after re-probing. You can switch to Local AI in the Studio menu."
                    )));
                }
                Err(retry_err) => Err(retry_err),
            }
        }
        other => other,
    };

    if let Err(ref err) = outcome {
        if err.is_security_violation() {
            state
                .telemetry
                .record_error_async("kiosk_error", serde_json::Map::new())
                .await;
        }
    }
    outcome.map_err(|err| err.to_tutor_error())
}

/// Everything one external-CLI chat turn needs besides the prompts.
#[derive(Clone)]
pub(crate) struct CliTurnConfig {
    pub(crate) provider: CliProvider,
    pub(crate) model: String,
    pub(crate) effort: String,
    pub(crate) binary_path: Option<std::path::PathBuf>,
    pub(crate) available_raw_ids: Vec<String>,
    /// Gives Claude Code the live `didactum-mcp` tools. Only a foreground chat reply may.
    pub(crate) allow_mcp: bool,
}

/// The one chat dispatch for agy and Claude Code: re-probe-and-retry around a contained turn.
pub(crate) async fn run_cli_provider_turn(
    state: &Arc<AppState>,
    cfg: CliTurnConfig,
    system_prompt: String,
    user_prompt: String,
    images: Vec<tutor::ExternalImage>,
    cancel: tutor::CancelToken,
    on_event: Box<dyn FnMut(tutor::ExternalDelta) + Send>,
) -> Result<tutor::ExternalTurnResult, tutor::TutorError> {
    let provider = cfg.provider;
    let (dependency, display) = match provider {
        CliProvider::Agy => ("agy", "The agy CLI"),
        CliProvider::Claude => ("claude", "Claude Code CLI"),
    };
    let refresh_state = Arc::clone(state);
    run_cli_turn_with_reprobe(
        state,
        dependency,
        display,
        on_event,
        || async move {
            let (installed, binary_path, available_raw_ids) = match provider {
                CliProvider::Agy => {
                    refresh_state.agy.invalidate().await;
                    let r = refresh_state.agy.refresh().await;
                    (r.installed, r.binary_path.clone(), r.available_raw_model_ids())
                }
                CliProvider::Claude => {
                    refresh_state.claude.invalidate().await;
                    let r = refresh_state.claude.refresh().await;
                    (r.installed, r.binary_path.clone(), Vec::new())
                }
            };
            installed.then(|| CliRefresh {
                binary_path: binary_path.as_deref().map(std::path::PathBuf::from),
                available_raw_ids,
            })
        },
        move |retry, emit| {
            let (binary_path, available_raw_ids) = match retry {
                Some(r) => (r.binary_path, r.available_raw_ids),
                None => (cfg.binary_path.clone(), cfg.available_raw_ids.clone()),
            };
            let model = cfg.model.clone();
            let effort = cfg.effort.clone();
            let system_prompt = system_prompt.clone();
            let user_prompt = user_prompt.clone();
            let images = images.clone();
            let cancel = cancel.clone();
            let allow_mcp = cfg.allow_mcp;
            async move {
                match provider {
                    CliProvider::Agy => {
                        let req = crate::agy::AgyChatRequest {
                            prompt: format!("{system_prompt}{user_prompt}"),
                            model,
                            effort,
                            offline_mode: false,
                            binary_path,
                            available_raw_ids,
                            images,
                        };
                        crate::agy::stream_agy_chat_events(req, &cancel, emit)
                            .await
                            .map(|resp| tutor::ExternalTurnResult {
                                usage: Some(resp.usage.to_stream_usage()),
                                timing: resp.timing,
                            })
                    }
                    CliProvider::Claude => {
                        let req = crate::claude_cli::ClaudeChatRequest {
                            prompt: user_prompt.trim_start().to_string(),
                            system_prompt: Some(system_prompt),
                            model,
                            effort,
                            offline_mode: false,
                            binary_path,
                            images,
                            allow_mcp,
                        };
                        crate::claude_cli::stream_claude_chat_events(req, &cancel, emit)
                            .await
                            .map(|resp| tutor::ExternalTurnResult {
                                usage: Some(resp.usage.to_stream_usage()),
                                timing: resp.timing,
                            })
                    }
                }
            }
        },
    )
    .await
}

async fn cmd_engines_status(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let cached_local_engine = state.local_engine.status();
    let settings_fut = off_state(state, |s| s.get_settings());
    let ((local_engine, agy, claude), settings) = if cached_local_engine.running && cached_local_engine.last_error.is_none() {
        // Already known running and healthy: return the instant cached snapshot and refresh
        // health asynchronously so opening StudioMenu never stalls on an HTTP roundtrip.
        let bg_state = Arc::clone(state);
        tokio::spawn(async move {
            let _ = bg_state.local_engine.refresh_health().await;
        });
        let (engines, settings) = tokio::join!(
            async {
                let (agy, claude) = tokio::join!(state.agy.status(), state.claude.status());
                (cached_local_engine, agy, claude)
            },
            settings_fut,
        );
        (engines, settings?)
    } else {
        let (engines, settings) = tokio::join!(
            async {
                tokio::join!(
                    state.local_engine.refresh_health(),
                    state.agy.status(),
                    state.claude.status()
                )
            },
            settings_fut,
        );
        (engines, settings?)
    };
    let custom = custom_engine_payload(state, &settings).await;
    Ok(engines_status_payload(&local_engine, &agy, &claude, custom, &settings))
}

/// Switches between the local engine, Kiosk-safe `agy`, and Kiosk-safe `claude`, and selects model
/// and reasoning effort. Intentionally allowed while Kiosk Mode is locked (never checks
/// `state.kiosk.is_active()`).
async fn cmd_set_inference_selection(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let provider = crate::agy::canonical_provider(req_str(&args, "provider")?);
    if !matches!(
        provider,
        crate::agy::PROVIDER_LOCAL_ENGINE
            | crate::agy::PROVIDER_AGY
            | crate::claude_cli::PROVIDER_CLAUDE
            | crate::agy::PROVIDER_CUSTOM
    ) {
        return Err(ApiError::bad_request(
            "provider must be 'local_engine', 'agy', 'claude', or 'custom'",
        ));
    }

    let agy_model = opt_str(&args, "agyModel").or_else(|| opt_str(&args, "agy_model"));
    let agy_effort = opt_str(&args, "agyEffort").or_else(|| opt_str(&args, "agy_effort"));
    let claude_model = opt_str(&args, "claudeModel").or_else(|| opt_str(&args, "claude_model"));
    let claude_effort = opt_str(&args, "claudeEffort").or_else(|| opt_str(&args, "claude_effort"));
    let local_engine_model = opt_str(&args, "localEngineModel").or_else(|| opt_str(&args, "local_engine_model"));

    if let Some(model) = agy_model {
        if !crate::agy::is_valid_model_id(model) {
            return Err(ApiError::bad_request(format!(
                "invalid agy model identifier '{model}'"
            )));
        }
    }

    if let Some(effort) = agy_effort {
        if !crate::agy::is_valid_effort(effort) {
            return Err(ApiError::bad_request(format!(
                "invalid agy effort '{effort}' (expected one of: {})",
                crate::agy::VALID_EFFORTS.join(", ")
            )));
        }
    }

    if let Some(model) = claude_model {
        if !crate::agy::is_valid_model_id(model) {
            return Err(ApiError::bad_request(format!(
                "invalid claude model identifier '{model}'"
            )));
        }
    }

    if let Some(effort) = claude_effort {
        if !crate::agy::is_valid_effort(effort) {
            return Err(ApiError::bad_request(format!(
                "invalid claude effort '{effort}' (expected one of: {})",
                crate::agy::VALID_EFFORTS.join(", ")
            )));
        }
    }

    let (current_settings, agy_status, claude_status) = tokio::join!(
        off_state(state, |s| s.get_settings()),
        state.agy.status(),
        state.claude.status(),
    );
    let current_settings = current_settings?;

    // Custom OpenAI-compatible server: validate against Strict Offline Mode before anything is saved.
    let custom_url = match opt_str(&args, "customUrl") {
        Some(raw) => Some(crate::state::validate_custom_endpoint(raw, current_settings.offline_mode)?),
        None => None,
    };
    let custom_model = opt_str(&args, "customModel");
    if provider == crate::agy::PROVIDER_CUSTOM {
        let url = custom_url
            .clone()
            .or_else(|| current_settings.custom_endpoint_url.clone())
            .ok_or_else(|| ApiError::bad_request("missing required string field 'customUrl'"))?;
        crate::state::validate_custom_endpoint(&url, current_settings.offline_mode)?;
        if custom_model.or(current_settings.custom_model.as_deref()).is_none() {
            return Err(ApiError::bad_request("Choose a model on that server."));
        }
    }
    if let Some(url) = &custom_url {
        state.set_setting(crate::state::SETTING_CUSTOM_URL, &Value::String(url.clone()))?;
    }
    if let Some(model) = custom_model {
        state.set_setting(crate::state::SETTING_CUSTOM_MODEL, &Value::String(model.to_string()))?;
    }
    match args.get("customApiKey") {
        None => {}
        Some(Value::Null) => state.set_setting(crate::state::SETTING_CUSTOM_API_KEY, &Value::Null)?,
        Some(Value::String(key)) => {
            let key = key.trim();
            state.set_setting(
                crate::state::SETTING_CUSTOM_API_KEY,
                &if key.is_empty() { Value::Null } else { Value::String(key.to_string()) },
            )?;
        }
        Some(_) => return Err(ApiError::bad_request("customApiKey must be a string or null")),
    }

    if provider == crate::agy::PROVIDER_AGY {
        if current_settings.offline_mode {
            return Err(ApiError::new(
                ErrorCode::Forbidden,
                crate::agy::OFFLINE_FORBIDDEN_MSG,
            ));
        }
        if !agy_status.installed {
            return Err(ApiError::unavailable(
                "The agy CLI is not installed on this Mac.",
            ));
        }
    } else if provider == crate::claude_cli::PROVIDER_CLAUDE {
        if current_settings.offline_mode {
            return Err(ApiError::new(
                ErrorCode::Forbidden,
                crate::claude_cli::OFFLINE_FORBIDDEN_MSG,
            ));
        }
        if !claude_status.installed {
            return Err(ApiError::unavailable(
                "Claude Code CLI is not installed on this Mac.",
            ));
        }
    }

    let mut active_local_engine_model = None;
    if provider == crate::agy::PROVIDER_LOCAL_ENGINE {
        if let Some(model_id) = local_engine_model {
            product_commands::require_model(state, model_id).await?;
            let status = state.local_engine.set_active_model(model_id).await?;
            active_local_engine_model = Some(model_id.to_string());
            state.emit(AppEvent::LocalEngineStatus(status));
        }
    }

    let provider_owned = provider.to_string();
    let agy_model_owned = agy_model.map(str::to_string);
    let agy_effort_owned = agy_effort.map(str::to_string);
    let claude_model_owned = claude_model.map(str::to_string);
    let claude_effort_owned = claude_effort.map(str::to_string);
    let agy_default_model = agy_status.default_model.clone();
    let claude_default_model = claude_status.default_model.clone();

    let updated = off_state(state, move |s| {
        if let Some(model_id) = active_local_engine_model {
            s.set_setting("active_model", &Value::String(model_id))?;
        }
        s.set_setting("engine_provider", &Value::String(provider_owned.clone()))?;

        if let Some(model) = agy_model_owned {
            s.set_setting("agy_model", &Value::String(model))?;
        } else if provider_owned == crate::agy::PROVIDER_AGY && current_settings.agy_model.is_none()
        {
            if let Some(default_model) = agy_default_model.as_deref() {
                s.set_setting("agy_model", &Value::String(default_model.to_string()))?;
            }
        }

        if let Some(effort) = agy_effort_owned {
            s.set_setting("agy_effort", &Value::String(effort))?;
        }

        if let Some(model) = claude_model_owned {
            s.set_setting("claude_model", &Value::String(model))?;
        } else if provider_owned == crate::claude_cli::PROVIDER_CLAUDE
            && current_settings.claude_model.is_none()
        {
            let fallback = claude_default_model
                .as_deref()
                .unwrap_or(crate::claude_cli::DEFAULT_CLAUDE_MODEL);
            s.set_setting("claude_model", &Value::String(fallback.to_string()))?;
        }

        if let Some(effort) = claude_effort_owned {
            s.set_setting("claude_effort", &Value::String(effort))?;
        }

        s.get_settings()
    })
    .await?;
    // Keep backwards-compatible AgyStatus fields at top level while also returning unified
    // provider fields (`provider`, `agy`, `claude`) so callers never drop `agy` on switch.
    let mut payload = agy_status_payload(&agy_status, &updated);
    if let Some(map) = payload.as_object_mut() {
        let selected_claude = updated
            .claude_model
            .clone()
            .or_else(|| claude_status.default_model.clone());
        map.insert("provider".to_string(), json!(updated.engine_provider));
        map.insert("agy".to_string(), json!(agy_status));
        map.insert("claude".to_string(), json!(claude_status));
        map.insert("claudeModel".to_string(), json!(selected_claude));
        map.insert("claudeEffort".to_string(), json!(updated.claude_effort));
        map.insert("custom".to_string(), custom_engine_payload(state, &updated).await);
    }
    Ok(payload)
}

fn update_inputs(state: &Arc<AppState>) -> Result<(Option<String>, bool), ApiError> {
    let settings = state.get_settings()?;
    Ok((settings.update_url, settings.offline_mode))
}

fn running_exe() -> Result<std::path::PathBuf, ApiError> {
    std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| ApiError::internal(format!("cannot locate the running app: {e}")))
}

async fn cmd_app_update_check(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let (setting, offline) = off_state(state, update_inputs).await?;
    to_json(state.updater.check(setting.as_deref(), offline).await?)
}

async fn cmd_app_update_stage(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let (setting, offline) = off_state(state, update_inputs).await?;
    let exe = running_exe()?;
    let source_kind = crate::telemetry::update_source_kind(setting.as_deref());
    let staged = match state
        .updater
        .check_and_stage_two_tier(setting.as_deref(), offline, &exe, updater::current_version())
        .await
    {
        Ok(staged) => staged,
        Err(error) => {
            record_update_failure(state, source_kind, &error).await;
            return Err(error);
        }
    };
    if let Some(staged) = staged {
        state
            .telemetry
            .record_update_async(Some(staged.version()), source_kind, "staged", None)
            .await;
        state.emit(AppEvent::AppUpdateReady {
            version: staged.version().to_string(),
            notes: staged.notes().to_string(),
        });
    }
    to_json(state.updater.status())
}

fn cmd_app_hot_boot_ok(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let cleared = state.hot_updates.confirm_boot_ok()?;
    Ok(json!({ "ok": true, "confirmed": cleared }))
}

fn cmd_app_hot_boot_failed(state: &Arc<AppState>, args: &Value) -> Result<Value, ApiError> {
    let reason = opt_str(args, "reason").unwrap_or("bootloader_error");
    let rolled = state.rollback_hot_update(Some(reason));
    Ok(json!({ "rolledBack": rolled.is_some(), "version": rolled }))
}

/// Runs blocking native or disk work on the blocking pool.
async fn off_worker<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| ApiError::internal(format!("that did not finish: {e}")))?
}

/// Runs a synchronous state/DB/BlobStore handler on Tokio's blocking pool.
async fn off_state<T: Send + 'static>(
    state: &Arc<AppState>,
    work: impl FnOnce(&Arc<AppState>) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let state = Arc::clone(state);
    off_worker(move || work(&state)).await
}

/// [`apply_live_hot_update`] for async callers: activation reads and writes the bundle.
pub async fn apply_live_hot_update_off_worker(
    state: &Arc<AppState>,
    trigger: updater::Trigger,
) -> Result<crate::hot_update::ActivatedHotBundle, ApiError> {
    let state = Arc::clone(state);
    off_worker(move || apply_live_hot_update(&state, trigger)).await
}

/// Activates a staged live hot bundle in-place with zero downloads, zero app restart
/// and zero engine restart. Under Kiosk Mode it stays staged until the educator unlocks.
pub fn apply_live_hot_update(
    state: &Arc<AppState>,
    trigger: updater::Trigger,
) -> Result<crate::hot_update::ActivatedHotBundle, ApiError> {
    use updater::Trigger;
    refuse_while_kiosk_locked(state)?;
    let staged = state
        .updater
        .ready_live()
        .ok_or_else(|| ApiError::conflict("no live update is ready to apply"))?;
    if matches!(trigger, Trigger::Sleep | Trigger::Idle) && state.is_busy() {
        return Err(ApiError::conflict(
            "a lesson is being generated; the update waits",
        ));
    }
    let started = std::time::Instant::now();
    let activated = state
        .hot_updates
        .activate_staged(&staged, &state.runtime_override_slot())?;
    let swap_ms = started.elapsed().as_millis() as u64;
    state.updater.clear();
    // The bundle is live either way: a failed write must not swallow the reload event.
    if let Some(release) = staged.release {
        if let Err(error) = state.updater.channels().installed(release) {
            tracing::warn!(%error, "could not record the installed release");
        }
    }

    let source_kind =
        crate::telemetry::update_source_kind(update_inputs(state).ok().and_then(|(u, _)| u).as_deref());
    state.telemetry.record_update_outcome(&crate::telemetry::UpdateOutcome {
        from_version: updater::current_version(),
        to_version: Some(&activated.version),
        source_kind,
        outcome: "applied",
        trigger: Some(trigger.as_str()),
        in_kiosk: Some(state.kiosk.is_active()),
    });
    tracing::info!(
        version = %activated.version,
        runtime_version = %activated.runtime_version,
        trigger = trigger.as_str(),
        swap_ms,
        "live hot update applied in-place"
    );
    state.emit(AppEvent::HotUpdateApplied {
        version: activated.version.clone(),
        build_sha: activated.build_sha.clone(),
        notes: activated.notes.clone(),
    });
    Ok(activated)
}

/// Open the verified fallback disk image held by `Updater` (`Phase::Installer`) in Finder.
async fn cmd_app_update_open_installer(state: &Arc<AppState>) -> Result<Value, ApiError> {
    refuse_while_kiosk_locked(state)?;
    let path = state
        .updater
        .installer_path()
        .filter(|p| p.is_file())
        .ok_or_else(|| ApiError::not_found("no verified installer disk image is saved"))?;
    let status = tokio::process::Command::new("/usr/bin/open")
        .arg(&path)
        .status()
        .await
        .map_err(|e| ApiError::internal(format!("could not open installer: {e}")))?;
    if !status.success() {
        return Err(ApiError::internal(format!(
            "open installer exited with {status}"
        )));
    }
    Ok(json!({ "opened": true, "path": path.display().to_string() }))
}

/// Applies the staged update.
///
/// - When a **live** hot bundle is staged: activates in-place (<150ms, zero downloads, no app
///   quit, the local engine stays warm) and emits `HotUpdateApplied`.
/// - Otherwise (native `.app` update): swaps the staged build in and hands over to the relaunch
///   helper.
///
/// Kiosk Mode refuses both.
async fn cmd_app_update_apply(state: &Arc<AppState>) -> Result<Value, ApiError> {
    refuse_while_kiosk_locked(state)?;
    if state.updater.ready_live().is_some() {
        let activated = apply_live_hot_update_off_worker(state, updater::Trigger::Manual).await?;
        return Ok(json!({
            "relaunching": false,
            "liveApplied": true,
            "version": activated.version,
            "runtimeVersion": activated.runtime_version,
        }));
    }
    let exe = running_exe()?;
    let applied = apply_staged_update(state, updater::Trigger::Manual, &exe).await?;
    if let Some(relaunch) = &applied.relaunch {
        spawn_relaunch(relaunch)?;
    }
    Ok(json!({ "relaunching": true, "liveApplied": false, "version": applied.version }))
}

/// A staged build, swapped into place.
#[derive(Debug)]
pub struct Applied {
    pub version: String,
    /// The helper that starts the new build and rolls it back if it cannot boot;
    /// `None` on quit, where the learner's next launch starts it.
    pub relaunch: Option<updater::Relaunch>,
    /// How long the bundle swap itself took (renames only).
    pub swap: std::time::Duration,
}

/// Swap the verified staged build in for `trigger`.
///
/// Leaves `update_pending_*` behind for the next start to report, and, when the app is
/// to relaunch, the learner, conversation and Kiosk Mode to come back to. Once the swap
/// has succeeded, stops the local engine and checkpoints SQLite. A silent trigger (sleep, idle) is
/// refused while a tutor turn is streaming. The caller spawns `relaunch` and exits.
pub async fn apply_staged_update(
    state: &Arc<AppState>,
    trigger: updater::Trigger,
    exe: &Path,
) -> Result<Applied, ApiError> {
    use updater::Trigger;
    let staged = state
        .updater
        .ready()
        .ok_or_else(|| ApiError::conflict("no update is ready to apply"))?;
    if !staged.staged_app.is_dir() {
        state.updater.clear();
        return Err(ApiError::conflict("the staged update is gone; check for updates again"));
    }
    if matches!(trigger, Trigger::Sleep | Trigger::Idle) && state.is_busy() {
        return Err(ApiError::conflict("a lesson is being generated; the update waits"));
    }
    let app = updater::locate_app(exe)?;
    let old_executable = exe
        .strip_prefix(&app)
        .map(Path::to_path_buf)
        .map_err(|_| ApiError::internal("the running executable is outside its bundle"))?;
    let staged_version = staged.version.clone();
    let relaunches = trigger.relaunches();
    let trigger_str = trigger.as_str().to_string();
    let in_kiosk = state.kiosk.is_active();
    let source_kind = off_state(state, move |s| {
        let source_kind = crate::telemetry::update_source_kind(update_inputs(s)?.0.as_deref());
        let db = &s.machine_db;
        let put = |key: &str, value: Value| db.set_setting(key, &value).map_err(ApiError::from);
        put(updater::PENDING_FROM, json!(updater::current_version()))?;
        put(updater::PENDING_TO, json!(staged_version))?;
        put(updater::PENDING_TRIGGER, json!(trigger_str))?;
        put(updater::PENDING_IN_KIOSK, json!(in_kiosk))?;
        if relaunches {
            put(updater::RESUME_KIOSK, json!(in_kiosk))?;
            put(updater::RESUME_PROFILE, json!(s.active_profile_id()))?;
            put(updater::RESUME_CONVERSATION, json!(s.open_conversation()))?;
        }
        Ok(source_kind)
    })
    .await?;

    // The swap goes first: if it fails, nothing has been stopped and the learner keeps
    // a working app. The engine and the databases live in the data folder, not the bundle.
    let prev = updater::previous_path(&app);
    let started = std::time::Instant::now();
    let stale = match updater::swap_in_fast(&staged.staged_app, &app, &prev) {
        Ok(stale) => stale,
        Err(e) => {
            let _ = off_state(state, |s| {
                clear_settings(s, updater::PENDING_KEYS);
                clear_settings(
                    s,
                    &[
                        updater::RESUME_KIOSK,
                        updater::RESUME_PROFILE,
                        updater::RESUME_CONVERSATION,
                    ],
                );
                Ok(())
            })
            .await;
            let error = ApiError::internal(format!(
                "could not install the update ({e}); restart the app to continue"
            ));
            record_update_failure(state, source_kind, &error).await;
            return Err(error);
        }
    };
    let swap = started.elapsed();
    // Stop turns and the local engine cleanly and fold the WAL in before the process goes.
    state.shutdown().await;
    tracing::info!(version = %staged.version, trigger = trigger.as_str(), swap_ms = swap.as_millis() as u64, "update swapped in");
    state.updater.clear();
    // The new binary starts from its own assets, and its release counts as installed even if
    // it fails to boot: a build that was rolled back is not offered again.
    state.hot_updates.forget_active();
    if let Some(release) = staged.release {
        if let Err(error) = state.updater.channels().installed(release) {
            tracing::warn!(%error, "could not record the installed release");
        }
    }
    // Off the critical path: the empty staging folder, the build before last, Launch Services.
    let _ = std::fs::remove_dir_all(&staged.staging_dir);
    if let Some(stale) = stale {
        updater::remove_in_background(&stale);
    }
    let lsregister = state.updater.tools().lsregister;
    refresh_launch_services(&lsregister, &app, trigger.relaunches(), LSREGISTER_TIMEOUT).await;

    let relaunch = trigger.relaunches().then(|| updater::Relaunch {
        pid: std::process::id(),
        app,
        prev,
        stamp: state.data_dir.join(updater::BOOT_OK_STAMP),
        new_executable: staged.executable,
        old_executable,
        lsregister,
        window_secs: updater::ROLLBACK_WINDOW_SECS,
    });
    Ok(Applied {
        version: staged.version,
        relaunch,
        swap,
    })
}

/// Longest an update waits on Launch Services before moving on.
const LSREGISTER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

async fn refresh_launch_services(
    lsregister: &Path,
    app: &Path,
    wait: bool,
    limit: std::time::Duration,
) {
    let mut command = tokio::process::Command::new(lsregister);
    command
        .arg("-f")
        .arg(app)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // On quit nothing waits: the refresh outlives the app.
    let result = if wait {
        crate::cli_sandbox::status_within(command, limit).await.map(|_| ())
    } else {
        command.spawn().map(|_| ())
    };
    if let Err(error) = result {
        tracing::warn!(%error, "could not refresh Launch Services");
    }
}

/// Start the detached helper that launches the new build and rolls it back if it
/// cannot boot within the window.
pub fn spawn_relaunch(relaunch: &updater::Relaunch) -> Result<(), ApiError> {
    relaunch
        .command()
        .spawn()
        .map(|_| ())
        .map_err(|e| ApiError::internal(format!("could not start the relaunch helper: {e}")))
}

fn clear_settings(state: &Arc<AppState>, keys: &[&str]) {
    for key in keys {
        if let Err(error) = state.machine_db.set_setting(key, &Value::Null) {
            tracing::warn!(%error, key, "could not clear an update setting");
        }
    }
}

/// What the first start after an update found and did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResumeReport {
    /// `applied` or `rolled_back`, as `app.update` recorded it.
    pub outcome: Option<&'static str>,
    pub kiosk_resumed: bool,
    pub profile_restored: Option<String>,
}

/// On start: report how a pending swap ended, then put the learner back where the
/// silent relaunch took them from — their profile, their conversation, and Kiosk Mode
/// if it was on and still has a password. Every resume key is one-shot and cleared
/// before it is acted on, so a build that crashes while resuming cannot loop on it.
/// `app` is the running bundle (`None` in a development build).
pub fn resume_after_update(state: &Arc<AppState>, app: Option<&Path>) -> ResumeReport {
    let db = &state.machine_db;
    let get = |key: &str| db.get_setting(key).ok().flatten();
    let text = |key: &str| get(key).and_then(|v| v.as_str().map(str::to_string));
    let mut report = ResumeReport::default();

    let failed = app.map(updater::failed_path).filter(|p| p.exists());
    let pending_to = text(updater::PENDING_TO);
    let outcome = if failed.is_some() {
        Some("rolled_back")
    } else if pending_to.as_deref() == Some(updater::current_version()) {
        Some("applied")
    } else {
        None
    };
    if let Some(outcome) = outcome {
        let from = text(updater::PENDING_FROM).unwrap_or_else(|| updater::current_version().into());
        let trigger = text(updater::PENDING_TRIGGER)
            .and_then(|t| updater::Trigger::parse(&t))
            .map(updater::Trigger::as_str);
        let setting = state.get_settings().ok().and_then(|s| s.update_url);
        state.telemetry.record_update_outcome(&crate::telemetry::UpdateOutcome {
            from_version: &from,
            to_version: pending_to.as_deref(),
            source_kind: crate::telemetry::update_source_kind(setting.as_deref()),
            outcome,
            trigger,
            in_kiosk: get(updater::PENDING_IN_KIOSK).and_then(|v| v.as_bool()),
        });
        if outcome == "rolled_back" {
            let summary = format!(
                "update to {} did not boot and was rolled back to {from}",
                pending_to.as_deref().unwrap_or("an unknown version")
            );
            let lines: Vec<String> = trigger.map(|t| format!("trigger: {t}")).into_iter().collect();
            state.telemetry.record_diagnostic("updater_failure", "updater_error", &summary, &lines, None);
            if let Some(version) = pending_to.as_deref() {
                if let Err(error) = state.updater.channels().did_not_boot(version) {
                    tracing::warn!(%error, "could not record the build that did not boot");
                }
            }
        }
        report.outcome = Some(outcome);
    }
    if let Some(failed) = failed {
        tracing::warn!(path = %failed.display(), "the last update could not boot and was rolled back");
        if let Err(error) = std::fs::remove_dir_all(&failed) {
            tracing::warn!(%error, "could not remove the rolled-back build");
        }
    }
    if outcome.is_some() || pending_to.is_some() {
        clear_settings(state, updater::PENDING_KEYS);
    }

    let resume_kiosk = get(updater::RESUME_KIOSK).and_then(|v| v.as_bool()) == Some(true);
    let resume_profile = text(updater::RESUME_PROFILE);
    let resume_conversation = text(updater::RESUME_CONVERSATION);
    clear_settings(state, &[updater::RESUME_KIOSK, updater::RESUME_PROFILE, updater::RESUME_CONVERSATION]);

    if let Some(id) = resume_profile {
        let known = state.list_profiles().profiles.iter().any(|p| p.id == id);
        if known && id != state.active_profile_id() {
            match state.switch_profile(&id) {
                Ok(_) => report.profile_restored = Some(id),
                Err(error) => tracing::warn!(%error, "could not restore the learner after an update"),
            }
        } else if known {
            report.profile_restored = Some(id);
        }
    }
    state.set_resume_conversation(resume_conversation);

    if resume_kiosk && !state.kiosk.is_active() {
        match state.kiosk.status(&state.machine_db) {
            Ok(status) if status.has_password => {
                match state.kiosk.enable(&state.machine_db, None, None) {
                    Ok(_) => report.kiosk_resumed = true,
                    Err(error) => tracing::warn!(%error, "could not re-enter Kiosk Mode after an update"),
                }
            }
            Ok(_) => tracing::info!("Kiosk Mode had no password left to re-enter with after the update"),
            Err(error) => tracing::warn!(%error, "could not read Kiosk Mode after an update"),
        }
    } else if resume_kiosk {
        report.kiosk_resumed = true;
    }
    report
}

/// A failed update: its error code (never its message) as `app.update` and `app.error`.
/// Refusals (no source, Strict Offline Mode, Kiosk Mode, a dev build) are not failures.
async fn record_update_failure(state: &Arc<AppState>, source_kind: &str, error: &ApiError) {
    if matches!(
        error.code,
        ErrorCode::NotFound | ErrorCode::Forbidden | ErrorCode::Conflict
    ) {
        return;
    }
    let code = serde_json::to_value(error.code).ok();
    let code = code.as_ref().and_then(Value::as_str);
    state
        .telemetry
        .record_update_async(None, source_kind, "failed", code)
        .await;
    state
        .telemetry
        .record_error_async("updater_error", serde_json::Map::new())
        .await;
    // The message is scrubbed of paths, URLs and secrets before it is queued.
    let summary = format!("update failed: {}", code.unwrap_or("unknown"));
    state
        .telemetry
        .record_diagnostic_async(
            "updater_failure",
            "updater_error",
            &summary,
            std::slice::from_ref(&error.message),
            None,
        )
        .await;
}

/// Render timing and a classified fault from the explainer stage: numbers and enums only.
async fn cmd_telemetry_record_explainer(state: &Arc<AppState>, args: &Value) -> Result<Value, ApiError> {
    let kind: ExplainerKind = args
        .get("explainerKind")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or_else(|| ApiError::bad_request("explainerKind must be a known explainer kind"))?;
    let render_ms = args
        .get("renderMs")
        .and_then(Value::as_f64)
        .filter(|ms| ms.is_finite() && *ms >= 0.0)
        .map(|ms| ms.round() as u64);
    let fault = opt_str(args, "kitFaultKind")
        .filter(|k| crate::telemetry::KIT_FAULT_KINDS.contains(k));
    state
        .telemetry
        .record_explainer_async(kind, render_ms, fault, opt_str(args, "locale"), None)
        .await;
    Ok(json!({ "ok": true }))
}

/// Count one completed study session into the lossless daily counter ledger.
fn cmd_telemetry_record_study(state: &Arc<AppState>, args: &Value) -> Result<Value, ApiError> {
    let session_kind = req_str(args, "sessionKind")?;
    if !crate::telemetry::STUDY_SESSION_KINDS.contains(&session_kind) {
        return Err(ApiError::bad_request(
            "sessionKind must be one of 'review_round', 'quiz', 'practice_exam', 'teach_back'",
        ));
    }
    let session_id = opt_str(args, "sessionId");
    let recorded = state.telemetry.record_study(session_kind, session_id);
    Ok(json!({ "recorded": recorded }))
}

/// A JavaScript error from the app window. Everything is scrubbed and capped on this side, and
/// at most five a minute are kept; the answer says whether this one was.
fn cmd_telemetry_report_frontend_error(state: &Arc<AppState>, args: &Value) -> Result<Value, ApiError> {
    let summary = opt_str(args, "summary")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::bad_request("summary must be a non-empty string"))?;
    // Bound the work before scrubbing: nothing past this survives the 240-character cap anyway.
    let clip = |s: &str| s.chars().take(2_000).collect::<String>();
    let stack_frame = opt_str(args, "stackFrame").map(clip);
    let queued = state.telemetry.report_frontend_error(
        opt_str(args, "category"),
        &clip(summary),
        stack_frame.as_deref(),
    );
    Ok(json!({ "queued": queued }))
}

/// Follow another channel. Returning to the channel this binary was built for drops a
/// foreign live bundle at once, with no download; the next check then brings it up to date.
async fn cmd_app_update_set_channel(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    refuse_while_kiosk_locked(state)?;
    let channel = updater::Channel::parse(req_str(&args, "channel")?)
        .ok_or_else(|| ApiError::bad_request("channel must be 'stable', 'beta' or 'nightly'"))?;
    if state.updater.channels().policy()?.channel != channel {
        state.updater.select_channel(channel).await?;
        let foreign = state.hot_updates.active_pointer().is_some_and(|p| p.is_from_another_channel());
        if channel == updater::compiled_channel() && foreign {
            let reset = crate::hot_update::StagedHotBundle::native_reset(updater::current_version(), "", None);
            let activated = state
                .hot_updates
                .activate_staged(&reset, &state.runtime_override_slot())?;
            state.emit(AppEvent::HotUpdateApplied {
                version: activated.version,
                build_sha: None,
                notes: activated.notes,
            });
        }
    }
    to_json(state.updater.status())
}

async fn cmd_app_update_set_source(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    refuse_while_kiosk_locked(state)?;
    let source = args.get("source").cloned().unwrap_or(Value::Null);
    off_state(state, move |s| {
        store_update_source(s, &source)?;
        to_json(s.get_settings()?)
    })
    .await
}

/// 15 s after launch, then every four hours (plus up to 20 minutes of jitter, so a
/// classroom of Macs does not ask at once), stage a newer build if one is published.
/// Nothing pops up: a learner sees at most a quiet pill, and failures stay in the log and
/// the status.
pub async fn stage_updates_in_background(state: Arc<AppState>) {
    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
    loop {
        if !state.updater.has_ready() {
            if let Err(error) = cmd_app_update_stage(&state).await {
                tracing::info!(error = %error, "background update check");
            }
        }
        if let Err(error) = stage_engine_update(&state).await {
            tracing::info!(error = %error, "background engine update");
        }
        let jitter = u64::from(uuid::Uuid::new_v4().as_u128() as u16) % (20 * 60);
        tokio::time::sleep(std::time::Duration::from_secs(4 * 60 * 60 + jitter)).await;
    }
}

/// Fetch the engine the last manifest offers, unless a whole new app is about to bring its own.
async fn stage_engine_update(state: &Arc<AppState>) -> Result<(), ApiError> {
    if state.updater.ready().is_some() {
        return Ok(());
    }
    let (_, offline) = off_state(state, update_inputs).await?;
    state.updater.stage_engine(&state.local_engine, offline).await
}

/// Put a staged engine to work between two replies. One that fails is taken out again by itself.
async fn swap_engine_when_free(state: &Arc<AppState>) {
    let busy = || state.is_busy() || state.gateway.in_flight() > 0;
    // Asked again once every start is held back: a turn may begin in between.
    if !state.local_engine.engine_staged() || busy() {
        return;
    }
    match state.local_engine.swap_engine(busy).await {
        Ok(true) => tracing::info!(version = ?state.local_engine.engine_version(), "the engine was updated"),
        Ok(false) => return,
        Err(error) => tracing::warn!(%error, "the engine update was taken back"),
    }
    state.emit(AppEvent::LocalEngineStatus(state.local_engine.status()));
}

/// Swaps a staged build in when nobody is using the Mac: as it goes to sleep, or after
/// the idle threshold, never under a streaming lesson. Wakes on `sleep_notify` or every
/// 30 s. `relaunch` receives the swapped-in build and must exit the process; the loop
/// ends once it has been called.
pub async fn apply_updates_when_idle<F>(state: Arc<AppState>, exe: std::path::PathBuf, relaunch: F)
where
    F: Fn(Applied) + Send + 'static,
{
    let threshold = updater::idle_threshold();
    loop {
        let going_to_sleep = tokio::select! {
            () = state.sleep_notify.notified() => true,
            () = tokio::time::sleep(std::time::Duration::from_secs(30)) => false,
        };
        swap_engine_when_free(&state).await;
        let Some(trigger) = updater::silent_trigger(
            state.updater.has_ready(),
            state.is_busy(),
            going_to_sleep,
            state.idle_duration(),
            threshold,
        ) else {
            continue;
        };
        if state.updater.ready_live().is_some() {
            if let Err(error) = apply_live_hot_update_off_worker(&state, trigger).await {
                tracing::info!(error = %error, trigger = trigger.as_str(), "silent live update not applied");
            }
            continue;
        }
        match apply_staged_update(&state, trigger, &exe).await {
            Ok(applied) => {
                relaunch(applied);
                return;
            }
            Err(error) => tracing::info!(error = %error, trigger = trigger.as_str(), "silent update not applied"),
        }
    }
}

/* ---------------- kiosk ---------------- */

fn opt_secret<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/* ---------------- learner profiles ---------------- */

/// The registry after a change, with the learner it was about.
fn profiles_reply(
    state: &Arc<AppState>,
    profile: &protocol::ProfileSummary,
) -> Result<Value, ApiError> {
    let mut reply = to_json(state.list_profiles())?;
    reply["profile"] = to_json(profile)?;
    Ok(reply)
}

fn cast_display_name_for_profile(profile_name: &str) -> String {
    let trimmed = profile_name.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case(crate::profiles::DEFAULT_PROFILE_NAME)
        || trimmed.eq_ignore_ascii_case("default")
    {
        crate::cast::default_cast_display_name()
    } else {
        format!("{} {trimmed}", protocol::brand::DISPLAY)
    }
}

fn active_cast_display_name(state: &Arc<AppState>) -> String {
    let profiles_state = state.list_profiles();
    let active_name = profiles_state
        .profiles
        .iter()
        .find(|p| p.id == profiles_state.active_profile_id)
        .map(|p| p.name.as_str())
        .unwrap_or("");
    cast_display_name_for_profile(active_name)
}

async fn cmd_profiles_create(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let name = req_str(&args, "name")?.to_string();
    let color = opt_str(&args, "color")
        .unwrap_or(crate::profiles::DEFAULT_PROFILE_COLOR)
        .to_string();
    let switch_to = args
        .get("switchTo")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut profile = off_state(state, move |s| s.profiles.create(&name, &color)).await?;
    if switch_to {
        profile = state.switch_profile_async(&profile.id).await?;
        state
            .cast
            .set_display_name(&cast_display_name_for_profile(&profile.name))
            .await;
    }
    profiles_reply(state, &profile)
}

async fn cmd_profiles_switch(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let profile = state.switch_profile_async(req_str(&args, "id")?).await?;
    state.schedule_orphan_sweep();
    state
        .cast
        .set_display_name(&cast_display_name_for_profile(&profile.name))
        .await;
    profiles_reply(state, &profile)
}

async fn cmd_profiles_rename(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    // A blank name is a mistake to report, not a field left out.
    let id = req_str(&args, "id")?.to_string();
    let name = args.get("name").and_then(Value::as_str).map(str::to_string);
    let color = args.get("color").and_then(Value::as_str).map(str::to_string);
    let profile = off_state(state, move |s| {
        s.profiles.rename(&id, name.as_deref(), color.as_deref())
    })
    .await?;
    if profile.id == state.active_profile_id() {
        state
            .cast
            .set_display_name(&cast_display_name_for_profile(&profile.name))
            .await;
    }
    profiles_reply(state, &profile)
}

/// Deleting erases a learner's work, so in Kiosk Mode it waits for the educator to unlock.
async fn cmd_profiles_delete(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    if state.kiosk.is_active() {
        return Err(ApiError::new(
            ErrorCode::Forbidden,
            "Unlock Kiosk Mode to delete a learner.",
        ));
    }
    let prev_active = state.active_profile_id();
    let profiles = state.delete_profile_async(req_str(&args, "id")?).await?;
    if profiles.active_profile_id != prev_active {
        state.schedule_orphan_sweep();
        state
            .cast
            .set_display_name(&active_cast_display_name(state))
            .await;
    }
    to_json(profiles)
}

/// The active learner's complete archive, handed to the page to save wherever the learner chooses.
async fn cmd_profile_archive_export(state: &Arc<AppState>) -> Result<Value, ApiError> {
    use base64::Engine as _;
    let active = state.profiles.active();
    let name = active_profile_name(state);
    let (db, blobs) = (active.db, active.blobs.root().to_path_buf());
    let learner = name.clone();
    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, ApiError> {
        Ok(db.export_archive(&learner, Some(&blobs))?.to_bytes()?)
    })
    .await
    .map_err(|e| ApiError::internal(format!("archive task failed: {e}")))??;
    Ok(json!({
        "filename": crate::profiles::archive_file_name(&name),
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
    }))
}

fn active_profile_name(state: &Arc<AppState>) -> String {
    let listing = state.list_profiles();
    listing
        .profiles
        .iter()
        .find(|p| p.id == listing.active_profile_id)
        .map_or_else(|| crate::profiles::DEFAULT_PROFILE_NAME.to_string(), |p| p.name.clone())
}

/// Merges an archive the learner picked (`data`, base64) or one AirDrop delivered (`path`) into
/// the active learner. Their database is copied aside first and nothing local is overwritten.
async fn cmd_profile_archive_merge(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    use base64::Engine as _;
    let bytes = if let Some(data) = opt_str(&args, "data") {
        base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|_| ApiError::bad_request(concat!("This is not a ", protocol::brand_display!(), " archive.")))?
    } else {
        let path = std::path::PathBuf::from(req_str(&args, "path")?);
        let received = state.airdrop.get(&path).ok_or_else(|| {
            ApiError::new(ErrorCode::Forbidden, concat!("Only files ", protocol::brand_display!(), " announced as received can be merged this way."))
        })?;
        let source = received.path;
        tokio::task::spawn_blocking(move || std::fs::read(&source))
            .await
            .map_err(|e| ApiError::internal(format!("archive read failed: {e}")))?
            .map_err(|e| ApiError::internal(format!("failed to read archive: {e}")))?
    };
    let active = state.profiles.active();
    let snapshots = state.profiles.profile_dir(&active.id).join("snapshots");
    let report = tokio::task::spawn_blocking(move || {
        let archive = db::Archive::from_bytes(&bytes)?;
        crate::profiles::merge_archive(&active.db, active.blobs.root(), &snapshots, &archive)
    })
    .await
    .map_err(|e| ApiError::internal(format!("merge task failed: {e}")))??;
    to_json(report)
}

const SYNC_FOLDER_KEY: &str = "sync_folder";
const SYNC_MACHINE_KEY: &str = "sync_machine_id";

/// Merges what other Macs left in the sync folder, then leaves this Mac's archive there.
async fn cmd_profile_sync_folder(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let expand = |raw: &str| match raw.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().map_or_else(|| std::path::PathBuf::from(raw), |h| h.join(rest)),
        None => std::path::PathBuf::from(raw),
    };
    let folder = match opt_str(&args, "folder") {
        Some(raw) => {
            state.set_setting(SYNC_FOLDER_KEY, &json!(raw))?;
            expand(raw)
        }
        None => match state.get_setting(SYNC_FOLDER_KEY)?.as_ref().and_then(Value::as_str) {
            Some(saved) => expand(saved),
            None => return Err(ApiError::bad_request("Choose a sync folder.")),
        },
    };
    let machine_id = match state.get_setting(SYNC_MACHINE_KEY)?.as_ref().and_then(Value::as_str) {
        Some(id) => id.to_string(),
        None => {
            let id = uuid::Uuid::new_v4().to_string();
            state.set_setting(SYNC_MACHINE_KEY, &json!(id))?;
            id
        }
    };
    let active = state.profiles.active();
    let snapshots = state.profiles.profile_dir(&active.id).join("snapshots");
    let learner = active_profile_name(state);
    let report = tokio::task::spawn_blocking(move || {
        crate::profiles::sync_folder(&active.db, active.blobs.root(), &snapshots, &learner, &machine_id, &folder)
    })
    .await
    .map_err(|e| ApiError::internal(format!("sync task failed: {e}")))??;
    to_json(report)
}

fn cmd_kiosk_status(state: &Arc<AppState>) -> Result<Value, ApiError> {
    to_json(state.kiosk.status(&state.machine_db)?)
}

fn cmd_kiosk_set_password(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let new_password = req_str(&args, "newPassword")?;
    let result = state
        .kiosk
        .set_password(&state.machine_db, opt_secret(&args, "currentPassword"), new_password)?;
    to_json(result)
}

fn cmd_kiosk_set_auto_enter(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let auto_enter = args
        .get("autoEnter")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_request("missing boolean field 'autoEnter'"))?;
    let password = args.get("password").and_then(Value::as_str).unwrap_or("");
    to_json(state.kiosk.set_auto_enter(&state.machine_db, password, auto_enter)?)
}

fn cmd_kiosk_enable(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let auto_enter = args.get("autoEnter").and_then(Value::as_bool);
    let result = state
        .kiosk
        .enable(&state.machine_db, opt_secret(&args, "password"), auto_enter)?;
    to_json(result)
}

async fn cmd_kiosk_disable(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let secret = opt_secret(&args, "secret")
        .or_else(|| opt_secret(&args, "password"))
        .unwrap_or("")
        .to_string();
    let (status, used_recovery_code) = off_state(state, move |s| {
        s.kiosk.disable_detailed(&s.machine_db, &secret)
    })
    .await?;
    let mut out = to_json(status)?;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("usedRecoveryCode".to_string(), Value::Bool(used_recovery_code));
    }
    // A live update that waited for the lock goes in now.
    if state.updater.ready_live().is_some() {
        if let Err(error) = apply_live_hot_update_off_worker(state, updater::Trigger::Manual).await {
            tracing::warn!(%error, "staged live update not applied on unlock");
        }
    }
    Ok(out)
}

/* ---------------- learner profile ---------------- */

fn cmd_get_learner_profile(state: &Arc<AppState>) -> Result<Value, ApiError> {
    to_json(load_learner_profile(&state.db()))
}

async fn cmd_update_learner_profile(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let saved = off_state(state, move |s| {
        let obj = args
            .as_object()
            .ok_or_else(|| ApiError::bad_request("update_learner_profile expects a JSON object"))?;
        let db = s.db();
        let mut profile = load_learner_profile(&db);

        for (key, slot) in [
            ("who", &mut profile.who),
            ("location", &mut profile.location),
            ("useCase", &mut profile.use_case),
            ("level", &mut profile.level),
            ("answerLength", &mut profile.answer_length),
            ("sources", &mut profile.sources),
            ("hates", &mut profile.hates),
            ("risk", &mut profile.risk),
            ("language", &mut profile.language),
        ] {
            match obj.get(key) {
                None | Some(Value::Null) => {}
                Some(Value::String(text)) => *slot = text.clone(),
                Some(_) => {
                    return Err(ApiError::bad_request(format!("{key} must be a string")));
                }
            }
        }

        profile.configured = match obj.get("configured") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(flag)) => *flag,
            Some(_) => return Err(ApiError::bad_request("configured must be a boolean")),
        };

        store_learner_profile(&db, profile)
    })
    .await?;
    state.set_learner_language(&saved.language);
    state
        .cast
        .set_display_name(&active_cast_display_name(state))
        .await;
    to_json(saved)
}

/* ---------------- taxonomy ---------------- */

fn cmd_list_subjects_tree(state: &Arc<AppState>) -> Result<Value, ApiError> {
    to_json(state.db().list_subjects_tree()?)
}

fn cmd_upsert_subject(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let name = req_str(&args, "name")?;
    let color = opt_str(&args, "color");
    let icon = opt_str(&args, "icon");
    let sort_order = args.get("sortOrder").and_then(Value::as_i64);
    let subject = state.db().upsert_subject(name, color, icon, sort_order)?;
    state.emit(AppEvent::library_changed(None, None, None));
    to_json(subject)
}

fn cmd_upsert_topic(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let subject_id = req_str(&args, "subjectId")?;
    let name = req_str(&args, "name")?;
    let sort_order = args.get("sortOrder").and_then(Value::as_i64);
    let topic = state.db().upsert_topic(subject_id, name, sort_order)?;
    state.emit(AppEvent::library_changed(None, None, None));
    to_json(topic)
}

fn cmd_delete_subject(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let id = req_str(&args, "id")?;
    state.db().delete_subject(id)?;
    state.emit(AppEvent::library_changed(None, None, None));
    Ok(json!({ "ok": true }))
}

/* ---------------- syllabus ---------------- */

fn cmd_syllabus_list(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let db = state.db();
    Ok(json!({
        "syllabi": db.list_syllabi()?,
        "pendingUndoBatchId": db.pending_reclassify_undo()?,
    }))
}

fn cmd_syllabus_set_active(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let active = state.db().set_active_syllabus(opt_str(&args, "id"))?;
    state.emit(AppEvent::library_changed(None, None, None));
    to_json(active)
}

fn parse_optional_target_date(val: Option<&Value>) -> Result<Option<i64>, ApiError> {
    match val {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(db::parse_target_date(s)?),
        Some(Value::Number(n)) => {
            let ts = n
                .as_i64()
                .filter(|&v| v > 0)
                .ok_or_else(|| ApiError::bad_request("targetDate must be a positive timestamp"))?;
            Ok(Some(ts))
        }
        Some(_) => Err(ApiError::bad_request(
            "targetDate must be YYYY-MM-DD, Unix seconds, or null",
        )),
    }
}

fn cmd_syllabus_set_target_date(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let target_date = parse_optional_target_date(
        args.get("targetDate").or_else(|| args.get("target_date")),
    )?;
    let result = match opt_str(&args, "id") {
        Some(id) => Some(state.db().set_syllabus_target_date(id, target_date)?),
        None => state.db().set_active_syllabus_target_date(target_date)?,
    };
    state.emit(AppEvent::library_changed(None, None, None));
    to_json(result)
}

/// Parses an outline offline and stores it (active unless `activate: false`).
fn import_syllabus_text(
    db: &db::DidactumDb,
    text: &str,
    name: Option<&str>,
    activate: bool,
) -> Result<Value, ApiError> {
    if text.trim().is_empty() {
        return Err(ApiError::bad_request("the syllabus is empty: paste its outline or choose a file"));
    }
    let subjects = db::parse_syllabus_outline(text, name.unwrap_or(""));
    let name = name.map(str::to_string).unwrap_or_else(|| match subjects.as_slice() {
        [only] => only.name.clone(),
        _ => "School Syllabus".to_string(),
    });
    to_json(db.import_syllabus(&name, &subjects, activate)?)
}

fn cmd_syllabus_import_text(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let text = req_str(&args, "text")?;
    if text.len() > db::MAX_SYLLABUS_TEXT_BYTES {
        return Err(ApiError::bad_request("the syllabus is longer than 256 KB: paste its outline only"));
    }
    let activate = args.get("activate").and_then(Value::as_bool).unwrap_or(true);
    let imported = import_syllabus_text(&state.db(), text, opt_str(&args, "name"), activate)?;
    state.emit(AppEvent::library_changed(None, None, None));
    Ok(imported)
}

/// Reads a PDF, Word document, text/Markdown file or photo (on-device OCR) and imports it.
async fn cmd_syllabus_import_file(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    // The learner who chose the file gets the syllabus, even if another is switched to mid-read.
    let db = state.db();
    let filename = sanitize_filename(req_str(&args, "filename")?)?;
    let mime_type = opt_str(&args, "mimeType").unwrap_or("").to_string();
    let bytes = decode_base64_payload(req_str(&args, "dataBase64")?)?;
    let activate = args.get("activate").and_then(Value::as_bool).unwrap_or(true);

    let read_name = filename.clone();
    let text = tokio::task::spawn_blocking(move || -> Result<String, tutor::TutorError> {
        let processed = tutor::process_attachment(&read_name, &mime_type, &bytes)?;
        match processed.kind {
            AttachmentKind::Image => tutor::ocr_image_text(&bytes),
            _ => Ok(processed.extracted_text.unwrap_or_default()),
        }
    })
    .await
    .map_err(|e| ApiError::internal(format!("syllabus read task failed: {e}")))?
    .map_err(|e| ApiError::bad_request(e.to_string()))?;

    if text.trim().is_empty() {
        return Err(ApiError::bad_request(format!(
            "no text could be read from {filename}: paste the outline instead"
        )));
    }
    let stem = filename.rsplit_once('.').map_or(filename.as_str(), |(stem, _)| stem);
    let name = opt_str(&args, "name").unwrap_or(stem).to_string();
    let imported = off_worker(move || import_syllabus_text(&db, &text, Some(&name), activate)).await?;
    state.emit(AppEvent::library_changed(None, None, None));
    Ok(imported)
}

fn cmd_syllabus_delete(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    state.db().delete_syllabus(req_str(&args, "id")?)?;
    state.emit(AppEvent::library_changed(None, None, None));
    Ok(json!({ "ok": true }))
}

fn cmd_reclassify_uncategorized(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let report = state.db().reclassify_uncategorized_explainers()?;
    state.emit(AppEvent::library_changed(None, None, None));
    to_json(report)
}

fn cmd_reclassify_undo(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let restored = state.db().undo_reclassify(opt_str(&args, "batchId"))?;
    state.emit(AppEvent::library_changed(None, None, None));
    Ok(json!({ "restored": restored }))
}

fn cmd_delete_topic(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let id = req_str(&args, "id")?;
    state.db().delete_topic(id)?;
    state.emit(AppEvent::library_changed(None, None, None));
    Ok(json!({ "ok": true }))
}

/* ---------------- explainers & knowledge graph ---------------- */

fn parse_search_query_arg(val: Option<&Value>) -> Result<SearchQuery, ApiError> {
    let Some(v) = val.filter(|v| !v.is_null()) else {
        return Ok(SearchQuery::default());
    };
    let parsed: SearchQueryInput = serde_json::from_value(v.clone())
        .map_err(|e| ApiError::bad_request(format!("invalid search query: {e}")))?;
    Ok(parsed.into())
}

fn cmd_list_explainers(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let query = parse_search_query_arg(args.get("query"))?;
    let list = state.db().list_explainers(&query)?;
    to_json(list)
}

fn cmd_get_explainer(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let id_or_slug = req_str(&args, "idOrSlug")?;
    let detail = state.db().get_explainer(id_or_slug)?;
    to_json(detail)
}

fn cmd_open_explainer_showing(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let id_or_slug = req_str(&args, "idOrSlug")?;
    let detail = state.db().get_explainer(id_or_slug)?;
    let version = args
        .get("version")
        .and_then(Value::as_i64)
        .unwrap_or(detail.summary.current_version);

    // Ensure the requested version's HTML exists in the blob store before issuing a showing.
    state
        .blobs()
        .read_explainer_file(&detail.summary.id, version, "index.html")
        .map_err(content_error_to_api)?;

    let settings = state.get_settings().ok();
    let theme = opt_str(&args, "theme")
        .map(str::to_string)
        .unwrap_or_else(|| {
            settings
                .as_ref()
                .map(|s| s.theme.clone())
                .unwrap_or_else(|| "light".to_string())
        });
    let skin = opt_str(&args, "skin")
        .map(str::trim)
        .filter(|s| matches!(*s, "classic" | "modern" | "minimalist"))
        .map(str::to_string)
        .unwrap_or_else(|| {
            settings
                .map(|s| s.skin)
                .unwrap_or_else(|| "classic".to_string())
        });

    let showing = state.showings.issue(
        &detail.summary.id,
        &detail.summary.slug,
        version,
        theme,
        skin,
        detail.state.clone(),
        detail.store.clone(),
    );
    state.control.record_showing(
        &detail.summary.id,
        &detail.summary.slug,
        &detail.summary.title,
        version,
    );
    state.register_showing_token(&detail.summary.id, showing.token.clone());

    let url = format!(
        "{}/s/{}/v/{}/",
        state.content_origin, showing.token, showing.version
    );
    let sources = state
        .db()
        .list_explainer_sources(&detail.summary.id)
        .unwrap_or_default();

    Ok(json!({
        "token": showing.token,
        "url": url,
        "explainer": detail,
        "sources": sources,
    }))
}

fn cmd_organize_explainer(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let explainer_id = req_str(&args, "explainerId")?;
    let obj = args
        .as_object()
        .ok_or_else(|| ApiError::bad_request("organize_explainer expects a JSON object"))?;

    let subject = obj.get("subject").map(|v| {
        v.as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    });
    let topic = obj.get("topic").map(|v| {
        v.as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    });
    let kind = match obj.get("kind").filter(|v| !v.is_null()) {
        Some(v) => {
            let s = v
                .as_str()
                .ok_or_else(|| ApiError::bad_request("kind must be a string"))?;
            Some(
                ExplainerKind::parse(s)
                    .ok_or_else(|| ApiError::bad_request(format!("invalid explainer kind '{s}'")))?,
            )
        }
        None => None,
    };
    let difficulty = match obj.get("difficulty").filter(|v| !v.is_null()) {
        Some(v) => {
            let s = v
                .as_str()
                .ok_or_else(|| ApiError::bad_request("difficulty must be a string"))?;
            Some(Difficulty::parse(s))
        }
        None => None,
    };
    let tags = match obj.get("tags").filter(|v| !v.is_null()) {
        Some(v) => {
            let arr = v
                .as_array()
                .ok_or_else(|| ApiError::bad_request("tags must be an array of strings"))?;
            Some(
                arr.iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect(),
            )
        }
        None => None,
    };
    let pinned = obj.get("pinned").and_then(Value::as_bool);
    let title = opt_str(&args, "title").map(str::to_string);
    let summary = opt_str(&args, "summary").map(str::to_string);

    let detail = state.db().organize_explainer(
        explainer_id,
        OrganizeExplainerInput {
            subject,
            topic,
            kind,
            difficulty,
            tags,
            pinned,
            title,
            summary,
        },
    )?;

    state.emit(AppEvent::library_changed(
        Some(detail.summary.id.clone()),
        Some(detail.summary.slug.clone()),
        Some(detail.summary.current_version),
    ));
    to_json(detail)
}

fn cmd_delete_explainer(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let explainer_id = req_str(&args, "explainerId")?;
    let detail = state.db().get_explainer(explainer_id)?;
    let canonical_id = detail.summary.id;

    state.revoke_showings(&canonical_id);
    state.cast.unpublish_study(&canonical_id);
    state.db().delete_explainer(&canonical_id)?;
    state
        .blobs()
        .trash_explainer(&canonical_id)
        .map_err(content_error_to_api)?;

    state.emit(AppEvent::library_changed(
        Some(canonical_id.clone()),
        Some(detail.summary.slug),
        None,
    ));
    Ok(json!({ "ok": true, "id": canonical_id, "title": detail.summary.title }))
}

fn cmd_restore_explainer(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let explainer_id = opt_str(&args, "explainerId")
        .or_else(|| opt_str(&args, "id"))
        .ok_or_else(|| ApiError::bad_request("missing required field 'explainerId'"))?;
    let detail = state.db().restore_explainer(explainer_id)?;
    if let Err(err) = state.blobs().restore_explainer(&detail.summary.id) {
        let _ = state.db().delete_explainer(&detail.summary.id);
        return Err(content_error_to_api(err));
    }
    state.emit(AppEvent::library_changed(
        Some(detail.summary.id.clone()),
        Some(detail.summary.slug.clone()),
        None,
    ));
    to_json(detail)
}

fn cmd_list_conversation_trail(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let conversation_id = req_str(&args, "conversationId")?;
    to_json(state.db().list_trail(conversation_id)?)
}

fn cmd_trail_visit(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let conversation_id = req_str(&args, "conversationId")?;
    let explainer_id = req_str(&args, "explainerId")?;
    let db = state.db();
    if !db.trail_has(conversation_id, explainer_id)? {
        return Ok(json!({ "ok": false }));
    }
    db.update_conversation(conversation_id, None, None, Some(Some(explainer_id)))?;
    Ok(json!({ "ok": true }))
}

fn cmd_bring_back_explainer_version(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let explainer_id = opt_str(&args, "explainerId")
        .or_else(|| opt_str(&args, "id"))
        .ok_or_else(|| ApiError::bad_request("missing required field 'explainerId'"))?;
    let version = args
        .get("version")
        .and_then(Value::as_i64)
        .filter(|&v| v >= 1)
        .ok_or_else(|| {
            ApiError::bad_request("missing required positive integer field 'version'")
        })?;
    let note = opt_str(&args, "note").unwrap_or("");
    let detail = state
        .bring_back_version(&state.db(), &state.blobs(), explainer_id, version, note)
        .map_err(ApiError::internal)?;
    state.announce_lesson(&detail);
    let current_version = detail.summary.current_version;
    Ok(json!({
        "explainer": detail,
        "version": current_version,
    }))
}

fn cmd_purge_explainer(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let explainer_id = opt_str(&args, "explainerId")
        .or_else(|| opt_str(&args, "id"))
        .ok_or_else(|| ApiError::bad_request("missing required field 'explainerId'"))?;
    let canonical_id = state.db().purge_explainer(explainer_id)?;
    state.revoke_showings(&canonical_id);
    state.cast.unpublish_study(&canonical_id);
    state
        .blobs()
        .purge_explainer(&canonical_id)
        .map_err(content_error_to_api)?;
    state.emit(AppEvent::library_changed(Some(canonical_id), None, None));
    Ok(json!({ "ok": true }))
}

fn cmd_list_recently_deleted(state: &Arc<AppState>) -> Result<Value, ApiError> {
    to_json(state.db().list_recently_deleted()?)
}

fn cmd_list_concept_graph(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let subject = opt_str(&args, "subject");
    let graph = state.db().list_concept_graph(subject)?;
    to_json(graph)
}

fn cmd_export_explainer_html(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let explainer_id = req_str(&args, "explainerId")?;
    let detail = state.db().get_explainer(explainer_id)?;
    let raw_html = explainer_source(state, &detail.summary.id, detail.summary.current_version)?;
    let html = standalone_html(state, &detail, &raw_html);
    let filename = format!("{}.html", detail.summary.slug);
    Ok(json!({
        "filename": filename,
        "html": html,
    }))
}

async fn cmd_import_flashcard_deck(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let title = opt_str(&args, "title").map(str::to_string);
    let subject = opt_str(&args, "subject").map(str::to_string);
    let topic = opt_str(&args, "topic").map(str::to_string);

    let (filename, bytes) = if let Some(raw_path) = opt_str(&args, "path") {
        let path = std::path::PathBuf::from(raw_path);
        let received = state.airdrop.get(&path).ok_or_else(|| {
            ApiError::new(
                ErrorCode::Forbidden,
                concat!("Only files ", protocol::brand_display!(), " announced as received can be imported this way."),
            )
        })?;
        let source = received.path.clone();
        let bytes = tokio::task::spawn_blocking(move || {
            crate::airdrop::classify_with_origin(&source, false)?;
            std::fs::read(&source).map_err(|e| format!("{}: {e}", source.display()))
        })
        .await
        .map_err(|e| ApiError::internal(format!("deck read task failed: {e}")))?
        .map_err(ApiError::bad_request)?;
        (sanitize_filename(&received.filename)?, bytes)
    } else {
        let filename = sanitize_filename(req_str(&args, "filename")?)?;
        let bytes = if let Some(b64) = opt_str(&args, "dataBase64") {
            decode_base64_payload(b64)?
        } else if let Some(text) = opt_str(&args, "text") {
            if text.len() > protocol::constants::limits::ATTACHMENT_BYTES as usize {
                return Err(ApiError::bad_request("flashcard file exceeds size limit"));
            }
            text.as_bytes().to_vec()
        } else {
            return Err(ApiError::bad_request(
                "missing field 'dataBase64', 'text', or 'path'",
            ));
        };
        (filename, bytes)
    };

    let db = state.db();
    let blobs = state.blobs();
    let locale = state.showings.locale();
    let detail = tokio::task::spawn_blocking(move || -> Result<protocol::ExplainerDetail, ApiError> {
        let detail = db.import_flashcard_deck(
            &filename,
            &bytes,
            title.as_deref(),
            subject.as_deref(),
            topic.as_deref(),
        )?;
        let cards: Vec<tutor::FlashcardInput> = detail
            .flashcards
            .iter()
            .map(|c| tutor::FlashcardInput {
                front: c.front.clone(),
                back: c.back.clone(),
                hint: c.hint.clone(),
            })
            .collect();
        let html = tutor::sanitize_explainer_html(&tutor::compile_flashcards_html(
            &detail.summary.title,
            &cards,
            locale,
        ))
        .html;
        if let Err(err) = blobs.write_explainer_files(
            &detail.summary.id,
            detail.summary.current_version,
            &[("index.html".to_string(), html.into_bytes())],
        ) {
            let _ = db.delete_explainer(&detail.summary.id);
            return Err(content_error_to_api(err));
        }
        Ok(detail)
    })
    .await
    .map_err(|e| ApiError::internal(format!("deck import task failed: {e}")))??;

    state.announce_lesson(&detail);
    to_json(detail)
}

async fn cmd_export_flashcard_deck(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let explainer_id = req_str(&args, "explainerId")?.to_string();
    let format = db::DeckExportFormat::parse(opt_str(&args, "format").unwrap_or("apkg"))?;
    let db = state.db();
    let exported = tokio::task::spawn_blocking(move || db.export_flashcard_deck(&explainer_id, format))
        .await
        .map_err(|e| ApiError::internal(format!("deck export task failed: {e}")))??;

    let data_base64 = base64::engine::general_purpose::STANDARD.encode(&exported.bytes);
    let mut out = json!({
        "filename": exported.filename,
        "mimeType": exported.mime_type,
        "dataBase64": data_base64,
    });
    if format == db::DeckExportFormat::Tsv {
        if let Ok(text) = String::from_utf8(exported.bytes) {
            out["text"] = Value::String(text);
        }
    }
    Ok(out)
}

fn explainer_source(state: &Arc<AppState>, explainer_id: &str, version: i64) -> Result<String, ApiError> {
    let blob = state
        .blobs()
        .read_explainer_file(explainer_id, version, "index.html")
        .map_err(content_error_to_api)?;
    Ok(String::from_utf8_lossy(&blob.bytes).into_owned())
}

/// A page a folder task wrote, as one file that opens in any browser.
pub(crate) fn standalone_page(state: &Arc<AppState>, page: &tutor::CompiledPage) -> String {
    let now = protocol::clock::now_millis();
    let detail = protocol::ExplainerDetail {
        summary: protocol::ExplainerSummary {
            id: uuid::Uuid::new_v4().to_string(),
            slug: "page".into(),
            title: page.title.clone(),
            kind: page.kind,
            difficulty: protocol::Difficulty::Introductory,
            summary: String::new(),
            subject_id: None,
            subject_name: None,
            subject_color: None,
            topic_id: None,
            topic_name: None,
            tags: Vec::new(),
            pinned: false,
            mastery_score: 0.0,
            current_version: 1,
            due_cards: 0,
            created_at: now,
            updated_at: now,
            last_studied_at: None,
        },
        state: json!({}),
        state_revision: 0,
        store: json!({}),
        versions: Vec::new(),
        links: Vec::new(),
        flashcards: Vec::new(),
        recent_quizzes: Vec::new(),
        origin_chat: None,
    };
    standalone_html(state, &detail, &page.html)
}

fn standalone_html(state: &Arc<AppState>, detail: &protocol::ExplainerDetail, raw_html: &str) -> String {
    let runtime_override = state.runtime_override();
    let kit_css_bytes = content::active_kit_css(runtime_override.as_ref());
    let runtime_js_bytes = content::active_runtime_js(runtime_override.as_ref());
    let kit_js_bytes = content::active_kit_js(runtime_override.as_ref());
    let kit_css = std::str::from_utf8(&kit_css_bytes).unwrap_or("");
    let runtime_js = std::str::from_utf8(&runtime_js_bytes).unwrap_or("");
    let kit_js = std::str::from_utf8(&kit_js_bytes).unwrap_or("");

    let settings = state.get_settings().unwrap_or_default();
    // The same copies the content server serves, so an export never mixes two builds.
    let siblings = [
        ("solve", "solve.js"),
        ("labs", "labs.js"),
        ("stage", "stage.js"),
        ("stage.css", "stage.css"),
    ]
    .map(|(name, file)| {
        let bytes = content::active_sibling(runtime_override.as_ref(), file);
        (name, std::str::from_utf8(bytes).unwrap_or(""))
    });
    db::export_standalone_html(
        detail,
        raw_html,
        &db::ExportAssets { kit_css, runtime_js, kit_js, siblings: &siblings },
        &db::ExportAppearance {
            theme: &settings.theme,
            skin: &settings.skin,
            locale: state.showings.locale(),
        },
    )
}

fn cmd_search_library(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let query = if let Some(q_val) = args.get("query") {
        parse_search_query_arg(Some(q_val))?
    } else {
        parse_search_query_arg(Some(&args))?
    };
    let hits = state.db().search(&query)?;
    to_json(hits)
}

fn cmd_explainer_store_patch(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let explainer_id = req_str(&args, "explainerId")?;
    let changes_val = args
        .get("changes")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::bad_request("missing array field 'changes'"))?;

    let mut changes: Vec<(String, Option<String>)> = Vec::with_capacity(changes_val.len());
    for entry in changes_val {
        let pair = entry
            .as_array()
            .filter(|a| a.len() == 2)
            .ok_or_else(|| ApiError::bad_request("each change must be a [key, value] tuple"))?;
        let key = pair[0]
            .as_str()
            .ok_or_else(|| ApiError::bad_request("change key must be a string"))?
            .to_string();
        let val = if pair[1].is_null() {
            None
        } else if let Some(s) = pair[1].as_str() {
            Some(s.to_string())
        } else {
            Some(pair[1].to_string())
        };
        changes.push((key, val));
    }

    let store = state.db().patch_explainer_store(explainer_id, &changes)?;
    if let Ok(detail) = state.db().get_explainer(explainer_id) {
        state.refresh_showings_for_explainer(&detail);
    }

    Ok(json!({
        "ok": true,
        "store": store,
    }))
}

fn record_payload_traps(
    state: &Arc<AppState>,
    explainer_id: &str,
    payload: &Value,
) -> Result<Vec<db::Misconception>, ApiError> {
    let mut entries: Vec<&Value> = Vec::new();
    if let Some(arr) = payload.get("traps").and_then(Value::as_array) {
        entries.extend(arr.iter());
    } else if let Some(one) = payload.get("trap").filter(|v| v.is_object()) {
        entries.push(one);
    } else if payload.is_object()
        && payload
            .get("wrongBelief")
            .or_else(|| payload.get("wrong_belief"))
            .is_some()
    {
        entries.push(payload);
    }
    let mut recorded = Vec::new();
    for entry in entries.into_iter().take(16) {
        let field = |keys: &[&str]| -> Option<String> {
            keys.iter()
                .find_map(|k| entry.get(*k).and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(500).collect())
        };
        let (Some(concept), Some(wrong_belief), Some(correction)) = (
            field(&["concept"]),
            field(&["wrongBelief", "wrong_belief"]),
            field(&["correction", "hint"]),
        ) else {
            continue;
        };
        recorded.push(
            state
                .db()
                .record_misconception(explainer_id, &concept, &wrong_belief, &correction)?,
        );
    }
    Ok(recorded)
}

/// Records completion evidence for a non-board arc artifact and returns its continuation state.
fn record_artifact_arc_done(
    state: &Arc<AppState>,
    explainer_id: &str,
    evidence: String,
) -> Option<Value> {
    let db = state.db();
    let conv_id = db.conversation_for_artifact(explainer_id).ok().flatten()?;
    let raw = db.get_conversation_arc(&conv_id).ok().flatten()?;
    let mut arc = serde_json::from_str::<tutor::Arc>(&raw).ok()?;
    if !arc.mark_done(explainer_id, evidence) {
        return None;
    }
    let encoded = serde_json::to_string(&arc).ok()?;
    if let Err(err) = db.set_conversation_arc(&conv_id, Some(&encoded)) {
        tracing::warn!(conversation_id = %conv_id, error = %err, "failed to save conversation arc");
        return None;
    }
    Some(json!({
        "conversationId": conv_id,
        "continue": arc.may_continue().is_some(),
    }))
}

/// Tracks per-deck flashcard ratings until the due set empties, then records arc evidence.
fn record_flashcard_arc_progress(
    state: &Arc<AppState>,
    explainer_id: &str,
    is_again: bool,
    check_due: bool,
) -> Option<Value> {
    let db = state.db();
    let conv_id = db.conversation_for_artifact(explainer_id).ok().flatten()?;
    db.get_conversation_arc(&conv_id).ok().flatten()?;
    let detail = db.get_explainer(explainer_id).ok()?;
    let prev = detail.store.get("arc_fc_tally").and_then(|v| {
        v.as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .or_else(|| v.is_object().then(|| v.clone()))
    });
    let rated = prev
        .as_ref()
        .and_then(|v| v.get("rated"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        + 1;
    let again = prev
        .as_ref()
        .and_then(|v| v.get("again"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        + u64::from(is_again);
    let due_empty = check_due
        && db
            .list_due_flashcards(Some(&detail.summary.id), None)
            .is_ok_and(|due| due.is_empty());
    if due_empty {
        let _ = db.patch_explainer_store(&detail.summary.id, &[("arc_fc_tally".to_string(), None)]);
        let unit = if rated == 1 { "card" } else { "cards" };
        let evidence = if again > 0 {
            format!("rated {rated} {unit}, {again} again")
        } else {
            format!("rated {rated} {unit}")
        };
        record_artifact_arc_done(state, &detail.summary.id, evidence)
    } else {
        let _ = db.patch_explainer_store(
            &detail.summary.id,
            &[(
                "arc_fc_tally".to_string(),
                Some(json!({ "rated": rated, "again": again }).to_string()),
            )],
        );
        None
    }
}

/// Sanitizes learner-facing board evidence to one bracket-free line capped at 160 chars.
fn clean_arc_evidence(raw: &str) -> String {
    let flat: String = raw
        .chars()
        .map(|c| if c.is_control() || c == '[' || c == ']' { ' ' } else { c })
        .collect();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        "gate passed".to_string()
    } else {
        flat.chars().take(160).collect()
    }
}

/// Marks the answered board's step in the conversation's arc as done with sanitized evidence, and
/// names the next step when it is already made.
fn cmd_arc_evidence(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let conversation_id = req_str(&args, "conversationId")?;
    let summary = clean_arc_evidence(opt_str(&args, "summary").unwrap_or("gate passed"));
    let db = state.db();
    let Some(raw) = db.get_conversation_arc(conversation_id)? else {
        return Ok(json!({
            "ok": true,
            "arc": { "conversationId": conversation_id, "continue": false },
        }));
    };
    let Ok(mut arc) = serde_json::from_str::<tutor::Arc>(&raw) else {
        return Ok(json!({
            "ok": true,
            "arc": { "conversationId": conversation_id, "continue": false },
        }));
    };
    // A board that says which it is completes only its own step.
    let marked = match opt_str(&args, "explainerId") {
        Some(board) => arc.mark_done(board, summary),
        None => arc.mark_board_done(summary),
    };
    let mut open = None;
    let should_continue = if marked {
        let encoded = serde_json::to_string(&arc)
            .map_err(|e| ApiError::internal(format!("failed to serialize arc: {e}")))?;
        db.set_conversation_arc(conversation_id, Some(&encoded))?;
        open = arc.steps.iter().find(|s| s.done.is_none()).and_then(|s| s.artifact_id.clone());
        arc.may_continue().is_some()
    } else {
        false
    };
    Ok(json!({
        "ok": true,
        "arc": {
            "conversationId": conversation_id,
            "continue": should_continue,
            "open": open,
        },
    }))
}

fn cmd_explainer_action(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let explainer_id = req_str(&args, "explainerId")?;
    let name = req_str(&args, "name")?;
    let payload = args.get("payload").cloned().unwrap_or_else(|| json!({}));

    match name {
        "quiz_submit" => {
            let correct_count = payload
                .get("correctCount")
                .or_else(|| payload.get("correct_count"))
                .and_then(Value::as_i64)
                .ok_or_else(|| ApiError::bad_request("quiz_submit requires integer 'correctCount'"))?;
            let total_count = payload
                .get("totalCount")
                .or_else(|| payload.get("total_count"))
                .and_then(Value::as_i64)
                .ok_or_else(|| ApiError::bad_request("quiz_submit requires integer 'totalCount'"))?;
            let missed_concepts: Vec<String> = payload
                .get("missedConcepts")
                .or_else(|| payload.get("missed_concepts"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::trim))
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();

            let source = payload
                .get("source")
                .or_else(|| payload.get("sessionKind"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let by_concept = payload
                .get("byConcept")
                .or_else(|| payload.get("by_concept"))
                .filter(|v| v.is_object() || v.is_array())
                .cloned();

            let attempt = state.db().record_quiz_attempt(
                explainer_id,
                correct_count,
                total_count,
                missed_concepts,
            )?;
            if source.is_some() || by_concept.is_some() {
                let mut meta = serde_json::Map::new();
                meta.insert("attemptId".to_string(), json!(attempt.id));
                if let Some(ref src) = source {
                    meta.insert("source".to_string(), json!(src));
                }
                if let Some(ref bc) = by_concept {
                    meta.insert("byConcept".to_string(), bc.clone());
                }
                if let Ok(encoded) = serde_json::to_string(&Value::Object(meta)) {
                    if encoded.len() <= protocol::constants::limits::STORE_VALUE_BYTES {
                        let _ = state.db().patch_explainer_store(
                            &attempt.explainer_id,
                            &[(format!("quiz_attempt:{}", attempt.id), Some(encoded))],
                        );
                    }
                }
            }
            let recorded_traps = record_payload_traps(state, &attempt.explainer_id, &payload)?;
            let detail = state.db().get_explainer(&attempt.explainer_id)?;
            let is_lab = source
                .as_deref()
                .is_some_and(|s| matches!(s, "lab" | "lab_fix"));
            state.db().record_study_session(db::RecordStudySessionInput {
                kind: if is_lab {
                    protocol::StudySessionKind::LabFix
                } else {
                    protocol::StudySessionKind::Quiz
                },
                explainer_id: Some(detail.summary.id.clone()),
                subject_id: detail.summary.subject_id.clone(),
                title: Some(detail.summary.title.clone()),
                quizzes_passed: i64::from(attempt.score >= 0.7),
                score: Some(attempt.score),
                ..Default::default()
            })?;
            state.steward.submit(
                state,
                crate::steward::Job::Quiz {
                    explainer_id: attempt.explainer_id.clone(),
                    score: attempt.score,
                    missed: attempt.missed_concepts.clone(),
                },
            );
            state.emit(AppEvent::library_changed(
                Some(detail.summary.id.clone()),
                Some(detail.summary.slug.clone()),
                Some(detail.summary.current_version),
            ));

            let evidence = if attempt.missed_concepts.is_empty() {
                format!("scored {correct_count}/{total_count}")
            } else {
                format!(
                    "scored {correct_count}/{total_count}, missed: {}",
                    attempt.missed_concepts.join(", ")
                )
            };
            let arc_info = record_artifact_arc_done(state, &attempt.explainer_id, evidence);

            let mut result = json!({
                "attempt": attempt,
                "masteryScore": detail.summary.mastery_score,
            });
            if let Some(src) = source {
                result["source"] = json!(src);
            }
            if let Some(bc) = by_concept {
                result["byConcept"] = bc;
            }
            if !recorded_traps.is_empty() {
                result["recordedTraps"] = to_json(recorded_traps)?;
            }
            let mut reply = json!({
                "ok": true,
                "result": result,
            });
            if let Some(arc) = arc_info {
                reply["arc"] = arc;
            }
            Ok(reply)
        }
        "trap_miss" => {
            let recorded_traps = record_payload_traps(state, explainer_id, &payload)?;
            if recorded_traps.is_empty() {
                return Err(ApiError::bad_request(
                    "trap_miss requires concept, wrongBelief, and correction",
                ));
            }
            let detail = state.db().get_explainer(explainer_id)?;
            state.emit(AppEvent::library_changed(
                Some(detail.summary.id.clone()),
                Some(detail.summary.slug.clone()),
                Some(detail.summary.current_version),
            ));
            Ok(json!({
                "ok": true,
                "result": {
                    "recordedTraps": recorded_traps,
                },
            }))
        }
        "flashcard_rate" => {
            let rating = parse_rating(
                payload
                    .get("rating")
                    .ok_or_else(|| ApiError::bad_request("flashcard_rate requires 'rating'"))?,
            )?;
            let card_id = payload
                .get("cardId")
                .or_else(|| payload.get("card_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            if let Some(cid) = card_id {
                match state.db().rate_flashcard(cid, rating) {
                    Ok(card) => {
                        crate::steward::after_rating(state, &card, rating);
                        let stats = state.db().get_study_stats()?;
                        state.emit(AppEvent::library_changed(
                            Some(card.explainer_id.clone()),
                            None,
                            None,
                        ));
                        let arc_info = record_flashcard_arc_progress(
                            state,
                            &card.explainer_id,
                            rating == FlashcardRating::Again,
                            true,
                        );
                        let mut reply = json!({
                            "ok": true,
                            "result": {
                                "card": card,
                                "stats": stats,
                            },
                        });
                        if let Some(arc) = arc_info {
                            reply["arc"] = arc;
                        }
                        return Ok(reply);
                    }
                    Err(DbError::NotFound(_)) => {
                        // Fall through: inline deck card without a DB row updates last_studied_at.
                    }
                    Err(err) => return Err(err.into()),
                }
            }

            let detail = state.db().get_explainer(explainer_id)?;
            let mut arc_info = None;
            if let Some(idx) = card_id.and_then(|cid| cid.parse::<usize>().ok()) {
                if let Some(db_card) = detail.flashcards.get(idx) {
                    if rating == FlashcardRating::Again {
                        arc_info = record_flashcard_arc_progress(
                            state,
                            &detail.summary.id,
                            true,
                            false,
                        );
                    } else if let Ok(card) = state.db().rate_flashcard(&db_card.id, rating) {
                        crate::steward::after_rating(state, &card, rating);
                        let stats = state.db().get_study_stats()?;
                        state.emit(AppEvent::library_changed(
                            Some(card.explainer_id.clone()),
                            None,
                            None,
                        ));
                        arc_info = record_flashcard_arc_progress(
                            state,
                            &card.explainer_id,
                            false,
                            true,
                        );
                        let mut reply = json!({
                            "ok": true,
                            "result": {
                                "card": card,
                                "stats": stats,
                            },
                        });
                        if let Some(arc) = arc_info {
                            reply["arc"] = arc;
                        }
                        return Ok(reply);
                    }
                }
            }
            state
                .db()
                .log_mastery(&detail.summary.id, detail.summary.mastery_score)?;
            state.emit(AppEvent::library_changed(
                Some(detail.summary.id.clone()),
                Some(detail.summary.slug),
                Some(detail.summary.current_version),
            ));

            let mut reply = json!({
                "ok": true,
                "result": {
                    "recorded": true,
                    "rating": rating,
                },
            });
            if let Some(arc) = arc_info {
                reply["arc"] = arc;
            }
            Ok(reply)
        }
        "step_complete" => {
            let mut changes = vec![("step_progress".to_string(), Some(payload.to_string()))];
            let step = payload.get("step").and_then(Value::as_i64);
            let total = payload.get("total").and_then(Value::as_i64);
            if let Some(step) = step {
                changes.push(("last_completed_step".to_string(), Some(step.to_string())));
            }
            let store = state.db().patch_explainer_store(explainer_id, &changes)?;
            let mut arc_info = None;
            if let Ok(detail) = state.db().get_explainer(explainer_id) {
                state.refresh_showings_for_explainer(&detail);
                if let (Some(s), Some(t)) = (step, total) {
                    if t > 0 && s == t {
                        let is_slideshow = detail.summary.kind == protocol::ExplainerKind::Slideshow
                            || detail.summary.tags.iter().any(|tag| tag == "slideshow");
                        let evidence = if is_slideshow {
                            "reached the last slide".to_string()
                        } else {
                            format!("worked through all {t} steps")
                        };
                        arc_info = record_artifact_arc_done(state, &detail.summary.id, evidence);
                    }
                }
            }
            let mut reply = json!({
                "ok": true,
                "result": {
                    "ok": true,
                    "store": store,
                },
            });
            if let Some(arc) = arc_info {
                reply["arc"] = arc;
            }
            Ok(reply)
        }
        "ask_tutor" => {
            let prompt = payload
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Ok(json!({
                "ok": true,
                "result": {
                    "ok": true,
                    "forwarded": true,
                    "prompt": prompt,
                },
            }))
        }
        other => Err(ApiError::bad_request(format!(
            "unknown explainer action '{other}'"
        ))),
    }
}

/* ---------------- flashcards & stats ---------------- */

fn card_scope(args: &Value) -> (db::DueScope<'_>, Option<usize>) {
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let scope = db::DueScope {
        explainer: opt_str(args, "explainerId").or_else(|| opt_str(args, "explainer_id")),
        subject: opt_str(args, "subjectSlug"),
        topic: opt_str(args, "topicId").or_else(|| opt_str(args, "topic_id")),
    };
    (scope, limit)
}

fn cmd_list_due_flashcards(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let (scope, limit) = card_scope(&args);
    to_json(state.db().list_due_flashcards_scoped(scope, limit)?)
}

fn cmd_pre_exam_sprint(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let (scope, limit) = card_scope(&args);
    let target_date = parse_optional_target_date(
        args.get("targetDate").or_else(|| args.get("target_date")),
    )?;
    to_json(state.db().pre_exam_sprint(scope, target_date, limit)?)
}

fn cmd_list_practice_candidates(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let (scope, limit) = card_scope(&args);
    to_json(state.db().list_practice_candidates(scope, limit)?)
}

fn cmd_forge_trap_exam(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let count = args.get("count").and_then(Value::as_u64).unwrap_or(10) as usize;
    let seed = args.get("seed").and_then(Value::as_u64).unwrap_or(0);
    to_json(
        state
            .db()
            .forge_trap_exam(opt_str(&args, "explainerId"), count, seed)?,
    )
}

fn cmd_resolve_misconception(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let id = req_str(&args, "id")?;
    let db = state.db();
    let open = db
        .list_open_misconceptions(None)?
        .into_iter()
        .find(|m| m.id == id);
    db.resolve_misconception(id)?;
    if let Some(m) = open {
        db.record_study_session(db::RecordStudySessionInput {
            kind: protocol::StudySessionKind::TrapCheck,
            explainer_id: Some(m.explainer_id),
            title: Some(m.concept),
            misconceptions_cleared: 1,
            ..Default::default()
        })?;
    }
    state.emit(AppEvent::library_changed(None, None, None));
    Ok(json!({}))
}

/// A lesson version's stored HTML in the canonical Study Kit shape the exam engine reads.
/// Returns `Some("")` when the file exists without Study Kit tags so the empty quiz list is
/// indexed once instead of re-reading `index.html` on every exam.
fn exam_html(state: &Arc<AppState>) -> impl FnMut(&str, i64) -> Option<String> {
    let blobs = state.blobs();
    move |id, version| {
        let blob = blobs.read_explainer_file(id, version, "index.html").ok()?;
        let html = String::from_utf8_lossy(&blob.bytes);
        Some(if html.contains("<didactum-") {
            tutor::normalize_and_validate_study_kit(&html).html
        } else {
            String::new()
        })
    }
}

fn cmd_forge_subject_exam(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let (scope, _) = card_scope(&args);
    let count = args.get("count").and_then(Value::as_u64).unwrap_or(12) as usize;
    let seed = args.get("seed").and_then(Value::as_u64).unwrap_or(0);
    to_json(state.db().forge_subject_exam(scope, count, seed, exam_html(state))?)
}

fn cmd_submit_subject_exam(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let answers: Vec<db::ExamAnswer> = args
        .get("answers")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or_else(|| ApiError::bad_request("missing field 'answers'"))?;
    let (scope, _) = card_scope(&args);
    let (result, attempts) = state.db().submit_subject_exam(scope, &answers, exam_html(state))?;
    let score = if result.total > 0 {
        (result.correct as f64 / result.total as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    state.db().record_study_session(db::RecordStudySessionInput {
        kind: protocol::StudySessionKind::Quiz,
        explainer_id: opt_str(&args, "explainerId").map(str::to_string),
        subject_id: opt_str(&args, "subjectSlug").map(str::to_string),
        title: Some("Practice Exam".to_string()),
        quizzes_passed: i64::from(result.total > 0 && score >= 0.7),
        score: Some(score),
        ..Default::default()
    })?;
    for attempt in attempts {
        state.steward.submit(
            state,
            crate::steward::Job::Quiz {
                explainer_id: attempt.explainer_id,
                score: attempt.score,
                missed: attempt.missed_concepts,
            },
        );
    }
    state.emit(AppEvent::library_changed(None, None, None));
    to_json(result)
}

fn cmd_rate_flashcard(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let card_id = req_str(&args, "cardId")?;
    let rating_val = args
        .get("rating")
        .ok_or_else(|| ApiError::bad_request("missing field 'rating'"))?;
    let rating = parse_rating(rating_val)?;
    let (card, prior) = state.db().rate_flashcard_with_snapshot(card_id, rating)?;
    crate::steward::after_rating(state, &card, rating);
    let stats = state.db().get_study_stats()?;
    state.emit(AppEvent::library_changed(
        Some(card.explainer_id.clone()),
        None,
        None,
    ));
    Ok(json!({
        "card": card,
        "stats": stats,
        "prior": prior,
    }))
}

fn cmd_undo_flashcard_rating(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let snapshot_val = args
        .get("snapshot")
        .or_else(|| args.get("prior"))
        .unwrap_or(&args);
    let snapshot: db::FlashcardSnapshot = serde_json::from_value(snapshot_val.clone())
        .map_err(|e| ApiError::bad_request(format!("invalid flashcard snapshot: {e}")))?;
    let card = state.db().undo_flashcard_rating(&snapshot)?;
    let stats = state.db().get_study_stats()?;
    state.emit(AppEvent::library_changed(
        Some(card.explainer_id.clone()),
        None,
        None,
    ));
    Ok(json!({
        "card": card,
        "stats": stats,
    }))
}

fn cmd_get_study_stats(state: &Arc<AppState>) -> Result<Value, ApiError> {
    to_json(state.db().get_study_stats()?)
}

fn cmd_record_study_session(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let raw_kind = req_str(&args, "kind")?;
    let kind = protocol::StudySessionKind::parse(raw_kind)
        .ok_or_else(|| ApiError::bad_request(format!("unknown study session kind '{raw_kind}'")))?;
    let int_field = |keys: &[&str]| -> i64 {
        keys.iter()
            .find_map(|k| args.get(*k).and_then(Value::as_i64))
            .unwrap_or(0)
    };
    let explainer_id = opt_str(&args, "explainerId")
        .or_else(|| opt_str(&args, "explainer_id"))
        .map(str::to_string);
    let subject_id = opt_str(&args, "subjectId")
        .or_else(|| opt_str(&args, "subject_id"))
        .or_else(|| opt_str(&args, "subjectSlug"))
        .map(str::to_string);
    let title = opt_str(&args, "title").map(str::to_string);
    let score = args.get("score").and_then(Value::as_f64);

    let record = state.db().record_study_session(db::RecordStudySessionInput {
        kind,
        explainer_id: explainer_id.clone(),
        subject_id,
        title,
        cards_reviewed: int_field(&["cardsReviewed", "cards_reviewed"]),
        quizzes_passed: int_field(&["quizzesPassed", "quizzes_passed"]),
        misconceptions_cleared: int_field(&["misconceptionsCleared", "misconceptions_cleared"]),
        score,
        duration_secs: int_field(&["durationSecs", "duration_secs"]),
        created_at: None,
    })?;

    state.emit(AppEvent::library_changed(explainer_id, None, None));
    to_json(record)
}

fn resolve_digest_target(
    state: &Arc<AppState>,
    args: &Value,
) -> Result<(db::DidactumDb, String, i64), ApiError> {
    let profile_id = opt_str(args, "profileId").or_else(|| opt_str(args, "profile_id"));
    let tz_offset = args
        .get("tzOffsetSecs")
        .or_else(|| args.get("tz_offset_secs"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let profiles = state.list_profiles();
    let target_id = profile_id.unwrap_or(profiles.active_profile_id.as_str());
    let learner_name = profiles
        .profiles
        .iter()
        .find(|p| p.id == target_id)
        .map(|p| p.name.clone())
        .ok_or_else(|| ApiError::not_found("That learner no longer exists."))?;
    let db = if target_id == state.active_profile_id() {
        state.db()
    } else {
        state.profiles.open(target_id)?.db
    };
    Ok((db, learner_name, tz_offset))
}

fn cmd_get_study_digest(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let (db, _, tz_offset) = resolve_digest_target(state, &args)?;
    to_json(db.get_study_digest(tz_offset)?)
}

fn cmd_export_study_digest_html(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let (db, learner_name, tz_offset) = resolve_digest_target(state, &args)?;
    let digest = db.get_study_digest(tz_offset)?;
    let settings = state.get_settings().unwrap_or_default();
    let html = db::export_weekly_digest_html(
        &digest,
        Some(&learner_name),
        &db::ExportAppearance {
            theme: &settings.theme,
            skin: &settings.skin,
            locale: state.showings.locale(),
        },
    );
    let filename = format!("{}-weekly-digest.html", protocol::validation::slugify(&learner_name));
    Ok(json!({
        "filename": filename,
        "html": html,
    }))
}

/* ---------------- conversations & tutor chat ---------------- */

fn cmd_list_conversations(state: &Arc<AppState>) -> Result<Value, ApiError> {
    to_json(state.db().list_conversations(None)?)
}

fn cmd_create_conversation(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let title = opt_str(&args, "title").unwrap_or(default_conversation_title());
    let subject_id = opt_str(&args, "subjectId");
    let active_explainer_id = opt_str(&args, "activeExplainerId");
    let conv = state
        .db()
        .create_conversation(title, subject_id, active_explainer_id)?;
    to_json(conv)
}

fn cmd_delete_conversation(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let id = req_str(&args, "id")?;
    let cancelled = {
        let mut turns = state
            .active_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        turns.remove(id)
    };
    if let Some(token) = cancelled {
        token.cancel();
    }
    state.builds.cancel_conversation(state, id);
    let att_ids = state.db().list_conversation_attachment_ids(id)?;
    state.db().delete_conversation(id)?;
    for att_id in att_ids {
        state
            .blobs()
            .trash_attachment(&att_id)
            .map_err(content_error_to_api)?;
    }
    state.emit(AppEvent::library_changed(None, None, None));
    Ok(json!({ "ok": true }))
}

fn cmd_restore_conversation(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let id = opt_str(&args, "id")
        .or_else(|| opt_str(&args, "conversationId"))
        .ok_or_else(|| ApiError::bad_request("missing required field 'id'"))?;
    let conv = state.db().restore_conversation(id)?;
    let att_ids = state.db().list_conversation_attachment_ids(&conv.id)?;
    for att_id in att_ids {
        if let Err(err) = state.blobs().restore_attachment(&att_id) {
            let _ = state.db().delete_conversation(&conv.id);
            return Err(content_error_to_api(err));
        }
    }
    state.emit(AppEvent::library_changed(None, None, None));
    to_json(conv)
}

fn cmd_purge_conversation(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let id = opt_str(&args, "id")
        .or_else(|| opt_str(&args, "conversationId"))
        .ok_or_else(|| ApiError::bad_request("missing required field 'id'"))?;
    let cancelled = {
        let mut turns = state
            .active_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        turns.remove(id)
    };
    if let Some(token) = cancelled {
        token.cancel();
    }
    state.builds.cancel_conversation(state, id);
    let att_ids = state.db().purge_conversation(id)?;
    for att_id in att_ids {
        state
            .blobs()
            .purge_attachment(&att_id)
            .map_err(content_error_to_api)?;
    }
    state.emit(AppEvent::library_changed(None, None, None));
    Ok(json!({ "ok": true }))
}

fn cmd_list_messages(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let conversation_id = req_str(&args, "conversationId")?;
    to_json(state.db().list_messages(conversation_id)?)
}

async fn cmd_upload_attachment(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let conversation_id = opt_str(&args, "conversationId").map(str::to_string);
    let raw_filename = req_str(&args, "filename")?;
    let mime_type = opt_str(&args, "mimeType")
        .unwrap_or("application/octet-stream")
        .to_string();
    let data_base64 = req_str(&args, "dataBase64")?;

    let safe_filename = sanitize_filename(raw_filename)?;
    let raw_bytes = decode_base64_payload(data_base64)?;
    store_attachment(state, conversation_id, safe_filename, mime_type, raw_bytes).await
}

fn pending_arrival_payloads(state: &Arc<AppState>) -> Vec<Value> {
    state
        .airdrop
        .pending_service_announcements()
        .into_iter()
        .map(|received| received.event().payload())
        .collect()
}

fn cmd_list_pending_arrivals(state: &Arc<AppState>) -> Result<Value, ApiError> {
    Ok(Value::Array(pending_arrival_payloads(state)))
}

fn cmd_list_attachments(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok());
    let list = state.db().list_attachments(limit)?;
    to_json(list)
}

fn cmd_get_source_work(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let attachment_id = req_str(&args, "attachmentId")?;
    let work = state.db().get_source_work(attachment_id)?;
    to_json(work)
}

fn cmd_save_source_work(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let attachment_id = req_str(&args, "attachmentId")?.to_string();
    let last_page = match args.get("lastPage").filter(|v| !v.is_null()) {
        Some(v) => Some(
            v.as_i64()
                .ok_or_else(|| ApiError::bad_request("lastPage must be an integer"))?,
        ),
        None => None,
    };
    let zoom = match args.get("zoom").filter(|v| !v.is_null()) {
        Some(v) => Some(
            v.as_f64()
                .ok_or_else(|| ApiError::bad_request("zoom must be a number"))?,
        ),
        None => None,
    };
    let page = match args.get("page").filter(|v| !v.is_null()) {
        Some(v) => Some(
            v.as_i64()
                .ok_or_else(|| ApiError::bad_request("page must be an integer"))?,
        ),
        None => None,
    };
    let notes = args
        .get("notes")
        .and_then(Value::as_str)
        .map(str::to_string);
    let ink_strokes = match args.get("inkStrokes").filter(|v| !v.is_null()) {
        Some(v) => Some(
            serde_json::from_value::<Vec<Vec<[f64; 2]>>>(v.clone())
                .map_err(|e| ApiError::bad_request(format!("invalid inkStrokes: {e}")))?,
        ),
        None => None,
    };
    let work = state.db().save_source_work(db::SaveSourceWorkInput {
        attachment_id,
        last_page,
        zoom,
        page,
        notes,
        ink_strokes,
    })?;
    to_json(work)
}

fn cmd_link_source_explainer(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let attachment_id = req_str(&args, "attachmentId")?;
    let explainer_id = req_str(&args, "explainerId")?;
    let page = args
        .get("page")
        .and_then(Value::as_i64)
        .unwrap_or(1);
    let link = state
        .db()
        .link_source_explainer(attachment_id, page, explainer_id)?;
    to_json(link)
}

fn cmd_list_explainer_sources(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let explainer_id = req_str(&args, "explainerId")?;
    let sources = state.db().list_explainer_sources(explainer_id)?;
    to_json(sources)
}

/// Builds an offline flashcard deck + SM-2 cards directly from a stored source attachment.
/// Requires zero network access so macOS Services flashcards work completely offline.
fn cmd_draft_flashcards_from_attachment(
    state: &Arc<AppState>,
    args: Value,
) -> Result<Value, ApiError> {
    let attachment_id = req_str(&args, "attachmentId")?;
    let db = state.db();
    let blobs = state.blobs();
    let record = db.get_attachment(attachment_id)?;

    let passage = match record.extracted_text.clone() {
        Some(text) if !text.trim().is_empty() => text,
        _ => {
            let (blob_id, fname) = record
                .storage_path
                .strip_prefix("attachments/")
                .and_then(|rest| rest.split_once('/'))
                .ok_or_else(|| ApiError::not_found("That source is no longer stored."))?;
            let blob = blobs
                .read_attachment(blob_id, fname)
                .map_err(content_error_to_api)?;
            String::from_utf8(blob.bytes).map_err(|_| {
                ApiError::bad_request("That source has no readable text for flashcards.")
            })?
        }
    };

    let cards = tutor::tools::draft_flashcards_from_passage(&passage, record.source_app.as_deref());
    if cards.is_empty() {
        return Err(ApiError::bad_request(
            "That source has no readable text for flashcards.",
        ));
    }

    let title = opt_str(&args, "title")
        .map(str::to_string)
        .unwrap_or_else(|| {
            tutor::tools::draft_flashcard_deck_title(&passage, record.source_app.as_deref())
        });
    let locale = state.showings.locale();
    let raw_html = tutor::compile_flashcards_html(&title, &cards, locale);
    let sanitized = tutor::sanitize_explainer_html(&raw_html);

    let mut tags = vec!["flashcards".to_string()];
    if let Some(app) = record.source_app.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(app.to_string());
    }
    let summary = match record.source_app.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(app) => format!("{} flashcards drafted from {app}.", cards.len()),
        None => format!("{} flashcards drafted from source.", cards.len()),
    };

    let detail = state.persist_new_lesson(
        &db,
        &blobs,
        db::CreateExplainerInput {
            title: title.clone(),
            slug: None,
            kind: ExplainerKind::Flashcards,
            difficulty: Difficulty::Intermediate,
            summary,
            subject: None,
            topic: None,
            tags,
            pinned: false,
            html_body: sanitized.html,
            version_note: Some("Flashcard draft from source".to_string()),
            state: None,
            store: None,
        },
        "flashcard deck HTML",
    )
    .map_err(ApiError::internal)?;

    let new_cards: Vec<db::NewFlashcard> = cards
        .iter()
        .map(|c| db::NewFlashcard {
            front: c.front.clone(),
            back: c.back.clone(),
            hint: c.hint.clone(),
        })
        .collect();
    let inserted = db.add_flashcards(&detail.summary.id, new_cards)?;
    let page = args.get("page").and_then(Value::as_i64).unwrap_or(1).max(1);
    let _ = db.link_source_explainer(attachment_id, page, &detail.summary.id);

    state.emit(AppEvent::library_changed(
        Some(detail.summary.id.clone()),
        Some(detail.summary.slug.clone()),
        Some(detail.summary.current_version),
    ));

    Ok(json!({
        "explainerId": detail.summary.id,
        "slug": detail.summary.slug,
        "title": detail.summary.title,
        "cardCount": inserted.len(),
    }))
}

async fn cmd_build_cheatsheet(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let subject = opt_str(&args, "subject")
        .or_else(|| opt_str(&args, "subjectId"))
        .or_else(|| opt_str(&args, "subjectSlug"))
        .map(str::to_string);
    let topic = opt_str(&args, "topic")
        .or_else(|| opt_str(&args, "topicId"))
        .or_else(|| opt_str(&args, "topicSlug"))
        .map(str::to_string);
    let explainer_id = opt_str(&args, "explainerId").map(str::to_string);
    let title = opt_str(&args, "title").map(str::to_string);
    let exam_result: Option<db::ExamResult> = args
        .get("examResult")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()
        .map_err(|e| ApiError::bad_request(format!("invalid examResult: {e}")))?;
    let enrich = args
        .get("enrich")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let profile = state.profiles.active();
    let db = profile.db.clone();
    let blobs = Arc::clone(&profile.blobs);
    let locale = state.showings.locale();

    let base = db.synthesize_cheatsheet(
        &db::CheatsheetRequest {
            subject,
            topic,
            explainer_id,
            exam_result,
            title,
        },
        locale,
        exam_html(state),
    )?;

    let source_ids = base.source_explainer_ids.clone();
    let mut create_input = base.clone().into_create_input();
    let sanitized = tutor::sanitize_explainer_html(&create_input.html_body);
    if !sanitized.errors.is_empty() {
        return Err(ApiError::internal(format!(
            "synthesized cheatsheet failed validation: {}",
            sanitized.errors.join("; ")
        )));
    }
    create_input.html_body = sanitized.html;

    let detail = state
        .persist_new_lesson(&db, &blobs, create_input, "cheatsheet page")
        .map_err(ApiError::internal)?;

    for src_id in source_ids.iter().take(4) {
        if src_id != &detail.summary.id {
            let _ = db.link_explainers(
                &detail.summary.id,
                src_id,
                protocol::LinkRelation::Related,
            );
        }
    }
    let detail = db.get_explainer(&detail.summary.id)?;
    state.announce_lesson(&detail);

    let backend = if enrich {
        resolve_cheatsheet_enrichment_backend(state, false).await?
    } else {
        None
    };
    let enriching = backend.is_some();
    if let Some(backend) = backend {
        let bg_state = Arc::clone(state);
        let bg_id = detail.summary.id.clone();
        tokio::spawn(async move {
            let _ = enrich_cheatsheet_with_backend(
                &bg_state,
                &db,
                &blobs,
                &bg_id,
                &base,
                backend,
                None,
                true,
            )
            .await;
        });
    }

    Ok(json!({
        "explainer": detail,
        "explainerId": detail.summary.id,
        "slug": detail.summary.slug,
        "title": detail.summary.title,
        "version": detail.summary.current_version,
        "enriching": enriching,
    }))
}

async fn cmd_enrich_cheatsheet(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let explainer_id = req_str(&args, "explainerId")?;
    let instruction = opt_str(&args, "instruction").map(str::to_string);
    let backend = resolve_cheatsheet_enrichment_backend(state, true)
        .await?
        .ok_or_else(|| {
            ApiError::unavailable(
                "No local or CLI model is currently running to enrich this cheatsheet.",
            )
        })?;

    let profile = state.profiles.active();
    let db = profile.db.clone();
    let blobs = Arc::clone(&profile.blobs);
    let locale = state.showings.locale();
    let (canonical_id, base) = db.cheatsheet_enrichment_base(explainer_id, locale, exam_html(state))?;

    let updated = enrich_cheatsheet_with_backend(
        state,
        &db,
        &blobs,
        &canonical_id,
        &base,
        backend,
        instruction.as_deref(),
        false,
    )
    .await?;

    Ok(json!({
        "explainer": updated,
        "explainerId": updated.summary.id,
        "slug": updated.summary.slug,
        "title": updated.summary.title,
        "version": updated.summary.current_version,
        "enriched": true,
    }))
}

async fn resolve_cheatsheet_enrichment_backend(
    state: &Arc<AppState>,
    strict: bool,
) -> Result<Option<EngineBackend>, ApiError> {
    let settings = state.get_settings()?;
    if settings.engine_provider == crate::agy::PROVIDER_LOCAL_ENGINE {
        let status = state.local_engine.status();
        if status.running && !status.loading {
            if let Some(ep) = crate::background::Endpoint::local(state) {
                return Ok(Some(EngineBackend::LocalEngine {
                    base_url: ep.base_url,
                    api_key: ep.api_key,
                    model: ep.model,
                }));
            }
        }
        if strict {
            return Err(ApiError::unavailable(
                "Start Local AI or choose an online tutor model to enrich this cheatsheet.",
            ));
        }
        return Ok(None);
    }

    if settings.offline_mode {
        if strict {
            return Err(ApiError::new(
                ErrorCode::Forbidden,
                if settings.engine_provider == crate::agy::PROVIDER_AGY {
                    crate::agy::OFFLINE_FORBIDDEN_MSG
                } else {
                    crate::claude_cli::OFFLINE_FORBIDDEN_MSG
                },
            ));
        }
        return Ok(None);
    }

    match resolve_engine_backend(state, &settings, EngineSurface::Chat).await {
        Ok(backend) => Ok(Some(backend)),
        Err(err) => {
            if strict {
                Err(err)
            } else {
                Ok(None)
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn enrich_cheatsheet_with_backend(
    state: &Arc<AppState>,
    db: &db::DidactumDb,
    blobs: &Arc<content::BlobStore>,
    explainer_id: &str,
    base: &db::SynthesizedCheatsheet,
    backend: EngineBackend,
    instruction: Option<&str>,
    background_only: bool,
) -> Result<protocol::ExplainerDetail, ApiError> {
    let profile_lang = load_learner_profile(db).language;
    let locale = protocol::locale::resolve_locale(&profile_lang);
    let system_prompt = format!(
        "You distill a student's studied material into a sharper one-page cheatsheet enrichment. \
         Write in {}. Reply with ONE valid JSON object only (no markdown fences, no commentary): \
         {{\"summary\":\"1-2 sentence focus\",\"synthesis\":[\"3-5 crisp high-yield mental models or formulas\"],\
         \"mnemonics\":[{{\"concept\":\"...\",\"hook\":\"...\"}}],\
         \"traps\":[{{\"concept\":\"...\",\"wrongBelief\":\"...\",\"correction\":\"...\"}}],\
         \"cards\":[{{\"front\":\"...\",\"back\":\"...\",\"hint\":\"...\"}}],\
         \"questions\":[{{\"q\":\"...\",\"options\":[\"...\",\"...\"],\"answer\":0,\"explanation\":\"...\",\"concept\":\"...\"}}]}}",
        locale.english
    );
    let user_prompt = match instruction.map(str::trim).filter(|s| !s.is_empty()) {
        Some(extra) => format!("{}\n\nLearner instruction: {extra}", base.context_digest),
        None => base.context_digest.clone(),
    };

    let is_custom_backend = matches!(backend, EngineBackend::Custom { .. });
    let (reply, version_note) = match backend {
        EngineBackend::LocalEngine {
            base_url,
            api_key,
            model,
        }
        | EngineBackend::Custom {
            base_url,
            api_key,
            model,
        } => {
            let is_custom = is_custom_backend;
            let messages = vec![
                tutor::ChatCompletionMessage::system(system_prompt),
                tutor::ChatCompletionMessage::user_text(user_prompt),
            ];
            let text = if background_only && !is_custom {
                let endpoint = crate::background::Endpoint {
                    base_url,
                    api_key,
                    model: model.clone(),
                };
                let job = crate::background::Job {
                    affinity_key: "didactum-cheatsheet-enrich",
                    max_tokens: 1800,
                    temperature: 0.25,
                };
                crate::background::YieldSignal::tutor_turns(state).idle().await;
                let mut signal = crate::background::YieldSignal::tutor_turns(state);
                crate::background::complete(
                    &endpoint,
                    job,
                    &messages,
                    &mut signal,
                    &CancelToken::new(),
                )
                .await
                .map_err(|e| ApiError::unavailable(format!("Cheatsheet enrichment cancelled: {e}")))?
            } else {
                let mut cfg = InklingClientConfig::new(&base_url, &api_key, &model)
                    .with_thinking(false);
                if is_custom {
                    cfg = cfg.generic_openai();
                } else {
                    cfg = cfg.with_affinity_key("didactum-cheatsheet-enrich");
                }
                cfg.max_tokens = 1800;
                cfg.temperature = 0.25;
                let client = InklingClient::new(cfg);
                client
                    .stream_chat_completion(&messages, &[], &CancelToken::new(), |_| {})
                    .await
                    .map_err(|e| ApiError::unavailable(format!("Cheatsheet enrichment failed: {e}")))?
                    .content
            };
            (text, format!("Tutor enrichment ({model})"))
        }
        EngineBackend::Cli(cfg) => {
            let model_name = cfg.model.clone();
            let text = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
            let sink = std::sync::Arc::clone(&text);
            run_cli_provider_turn(
                state,
                cfg,
                format!("{system_prompt}\n\n"),
                user_prompt,
                Vec::new(),
                CancelToken::new(),
                Box::new(move |ev| {
                    if let tutor::ExternalDelta::Text(t) = ev {
                        sink.lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push_str(&t);
                    }
                }),
            )
            .await
            .map_err(|e| ApiError::unavailable(format!("Cheatsheet enrichment failed: {e}")))?;
            let content = text
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            (content, format!("Tutor enrichment ({model_name})"))
        }
    };

    let json = tutor::extract_json_object(&reply)
        .ok_or_else(|| ApiError::internal("Tutor reply did not contain valid JSON enrichment."))?;
    let enrichment = db::parse_cheatsheet_enrichment(&json);
    let has_content = enrichment.summary.is_some()
        || !enrichment.synthesis.is_empty()
        || !enrichment.mnemonics.is_empty()
        || !enrichment.traps.is_empty()
        || !enrichment.cards.is_empty()
        || !enrichment.questions.is_empty();
    if !has_content {
        return Err(ApiError::internal("Tutor enrichment returned no cheatsheet additions."));
    }

    if background_only {
        let current = db.get_explainer(explainer_id)?;
        if current.summary.current_version != 1 {
            return Ok(current);
        }
    }

    let (raw_html, enriched_summary) = base.render_enriched_html(&enrichment, locale);
    let sanitized = tutor::sanitize_explainer_html(&raw_html);
    if !sanitized.errors.is_empty() {
        return Err(ApiError::internal(format!(
            "Enriched cheatsheet failed validation: {}",
            sanitized.errors.join("; ")
        )));
    }

    let updated = state
        .persist_lesson_version(
            db,
            blobs,
            explainer_id,
            &sanitized.html,
            crate::state::LessonVersionMeta {
                note: &version_note,
                title: None,
                summary: Some(&enriched_summary),
                what: "cheatsheet page",
            },
        )
        .map_err(ApiError::internal)?;
    state.announce_lesson(&updated);
    Ok(updated)
}

/// Attaches a file the AirDrop watcher (or "Open with Didactum", or macOS Services) announced,
/// read straight from disk: no base64 round-trip through the WebView, and no lock shared with a running turn.
async fn cmd_ingest_airdrop_file(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let conversation_id = opt_str(&args, "conversationId").map(str::to_string);
    let path = std::path::PathBuf::from(req_str(&args, "path")?);
    let inbox = Arc::clone(&state.airdrop);
    let path_for_read = path.clone();
    let (received, bytes) = tokio::task::spawn_blocking(move || inbox.read_for_ingest(&path_for_read))
        .await
        .map_err(|e| ApiError::internal(format!("AirDrop read task failed: {e}")))?
        .map_err(|message| {
            if message.starts_with(concat!("Only files ", protocol::brand_display!(), " announced")) {
                ApiError::new(ErrorCode::Forbidden, message)
            } else {
                ApiError::bad_request(message)
            }
        })?;

    let filename = sanitize_filename(&received.filename)?;
    let mime_type = protocol::constants::files::mime_type(&filename)
        .unwrap_or("application/octet-stream")
        .to_string();
    let record = store_attachment_record_with_source(
        state,
        conversation_id,
        filename,
        mime_type,
        bytes,
        received.source_app,
    )
    .await?;
    state.airdrop.mark_ingested(&path);
    to_json(record)
}

/// Writes the blob, extracts its text and images off the async threads, and records it.
async fn store_attachment(
    state: &Arc<AppState>,
    conversation_id: Option<String>,
    safe_filename: String,
    mime_type: String,
    raw_bytes: Vec<u8>,
) -> Result<Value, ApiError> {
    let record =
        store_attachment_record(state, conversation_id, safe_filename, mime_type, raw_bytes)
            .await?;
    to_json(record)
}

pub(crate) async fn store_attachment_record(
    state: &Arc<AppState>,
    conversation_id: Option<String>,
    safe_filename: String,
    mime_type: String,
    raw_bytes: Vec<u8>,
) -> Result<protocol::AttachmentRecord, ApiError> {
    store_attachment_record_with_source(
        state,
        conversation_id,
        safe_filename,
        mime_type,
        raw_bytes,
        None,
    )
    .await
}

pub(crate) async fn store_attachment_record_with_source(
    state: &Arc<AppState>,
    conversation_id: Option<String>,
    safe_filename: String,
    mime_type: String,
    raw_bytes: Vec<u8>,
    source_app: Option<String>,
) -> Result<protocol::AttachmentRecord, ApiError> {
    let blob_id = uuid::Uuid::new_v4().to_string();
    let profile = state.profiles.active();
    let _in_flight = state.mark_attachment_in_flight(&blob_id);

    // Process bytes in memory before holding the sweep read-guard so slow PDF/OCR never blocks sweeps.
    let fname_for_proc = safe_filename.clone();
    let mime_for_proc = mime_type.clone();
    let bytes_for_proc = raw_bytes.clone();
    let (processed, pages) = tokio::task::spawn_blocking(move || {
        tutor::process_attachment_pages(&fname_for_proc, &mime_for_proc, &bytes_for_proc)
    })
    .await
    .map_err(|e| ApiError::internal(format!("attachment processing task failed: {e}")))?
    .map_err(|e| ApiError::bad_request(e.to_string()))?;

    let storage_path = format!("attachments/{blob_id}/{safe_filename}");
    let record_name = safe_filename.clone();
    let sweep_lock = Arc::clone(&state.attachment_sweep_lock);
    let profile_for_attach = profile.clone();
    let blob_id_for_attach = blob_id.clone();
    let fname_for_attach = safe_filename.clone();
    let proc_mime = processed.mime_type.clone();
    let proc_byte_size = processed.byte_size as i64;
    let proc_sha256 = processed.sha256.clone();
    let proc_extracted_text = processed.extracted_text.clone();
    let proc_page_count = processed.page_count;

    // Hold the shared sweep read-lock across blob write + DB commit (and rollback on error)
    // so a concurrent orphan sweep can never delete a blob whose row is committing.
    let record = tokio::task::spawn_blocking(move || {
        let _attach_guard = sweep_lock.read().unwrap_or_else(PoisonError::into_inner);
        profile_for_attach
            .blobs
            .write_attachment(&blob_id_for_attach, &fname_for_attach, &raw_bytes)
            .map_err(content_error_to_api)?;
        match profile_for_attach.db.save_attachment(SaveAttachmentInput {
            conversation_id,
            message_id: None,
            filename: fname_for_attach,
            mime_type: proc_mime,
            byte_size: proc_byte_size,
            sha256: proc_sha256,
            storage_path,
            extracted_text: proc_extracted_text,
            page_count: proc_page_count,
            source_app,
        }) {
            Ok(record) => Ok(record),
            Err(e) => {
                rollback_attachment_blob_sync(&profile_for_attach.blobs, &blob_id_for_attach);
                Err(ApiError::from(e))
            }
        }
    })
    .await
    .map_err(|e| ApiError::internal(format!("attachment attach task failed: {e}")))??;

    // A PDF read in full keeps its page text for the Stage, so opening it parses nothing again.
    if !pages.is_empty() {
        state.showings.issue_attachment(&blob_id, &record_name, pages);
    }

    if matches!(processed.kind, AttachmentKind::Image | AttachmentKind::Pdf) {
        let blobs = state.blobs();
        let blob_id = blob_id.clone();
        let uris_to_persist = processed.image_data_uris.clone();
        let _ = tokio::task::spawn_blocking(move || {
            persist_vision_uris(&blobs, &blob_id, &uris_to_persist);
        })
        .await;
    }

    if !processed.image_data_uris.is_empty() {
        let mut cache = state
            .vision_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache.insert(record.id.clone(), processed.image_data_uris);
    }

    Ok(record)
}

fn rollback_attachment_blob_sync(blobs: &content::BlobStore, blob_id: &str) {
    if let Err(err) = blobs.delete_attachment(blob_id) {
        tracing::warn!(blob_id, error = %err, "failed to roll back attachment blob");
    }
}

/// Opens a stored file on the Stage: the text of each page, and where its page images are served.
async fn cmd_open_attachment_showing(
    state: &Arc<AppState>,
    args: Value,
) -> Result<Value, ApiError> {
    let id = req_str(&args, "attachmentId")?.to_string();
    let state_for_work = Arc::clone(state);
    let (record, kind, pages, images, blob_id, filename) = off_worker(move || {
        let record = state_for_work.db().get_attachment(&id)?;
        let kind = attachment_kind(&record);
        let (blob_id, filename) = record
            .storage_path
            .strip_prefix("attachments/")
            .and_then(|rest| rest.split_once('/'))
            .ok_or_else(|| ApiError::not_found("That file is no longer stored."))?;
        let (blobs, blob_id, fname) =
            (state_for_work.blobs(), blob_id.to_string(), filename.to_string());
        let extracted = record.extracted_text.clone().unwrap_or_default();
        // A file already shown keeps its page text: reopening reads and parses nothing.
        let known = state_for_work
            .showings
            .attachment(&blob_id)
            .map(|shown| shown.pages);
        let has_images = matches!(kind, AttachmentKind::Pdf | AttachmentKind::Image);
        let (pages, images) = if let Some(pages) = known {
            (pages.as_ref().clone(), has_images)
        } else {
            let blob = blobs
                .read_attachment(&blob_id, &fname)
                .map_err(content_error_to_api)?;
            source_pages(kind, &blob.bytes, extracted)
        };
        Ok((record, kind, pages, images, blob_id, fname))
    })
    .await?;

    state.showings.set_page_renderer(Arc::new(render_source_page));
    // Tokens are keyed by the blob, which is what the server reads.
    let shown = state.showings.issue_attachment(&blob_id, &filename, pages);
    let page_image_base =
        images.then(|| format!("{}/a/{}/p/", state.content_origin, shown.token));
    let work = state.db().get_source_work(&record.id)?;
    Ok(json!({
        "attachment": record,
        "kind": match kind {
            AttachmentKind::Pdf => "pdf",
            AttachmentKind::Image => "image",
            AttachmentKind::Pptx => "pptx",
            AttachmentKind::Text => "text",
        },
        "pages": shown.pages.as_ref(),
        "pageImageBase": page_image_base,
        "work": work,
    }))
}

/// Longest document the Stage pages through.
const SOURCE_MAX_PAGES: u32 = 300;
/// A text file or Word document breaks into pages of about one screen.
const SOURCE_PAGE_LINES: usize = 60;
const SOURCE_PAGE_CHARS: usize = 3500;

fn paginate_text(text: &str) -> Vec<String> {
    let mut pages = Vec::new();
    let (mut page, mut lines, mut chars) = (String::new(), 0, 0);
    for line in text.split_inclusive('\n') {
        let length = line.chars().count();
        if lines > 0 && (lines >= SOURCE_PAGE_LINES || chars + length > SOURCE_PAGE_CHARS) {
            pages.push(std::mem::take(&mut page));
            (lines, chars) = (0, 0);
        }
        page.push_str(line);
        lines += 1;
        chars += length;
    }
    pages.push(page);
    pages
}

fn paginate_extracted_pages(extracted: &str) -> Vec<String> {
    let mut pages = Vec::new();
    let mut current = Vec::new();
    let mut saw_marker = false;
    for line in extracted.lines() {
        if line
            .strip_prefix("--- Page ")
            .and_then(|r| r.strip_suffix(" ---"))
            .and_then(|n| n.trim().parse::<u64>().ok())
            .is_some()
        {
            if saw_marker {
                pages.push(current.join("\n").trim().to_string());
                current.clear();
            }
            saw_marker = true;
        } else if saw_marker {
            current.push(line);
        }
    }
    if saw_marker {
        pages.push(current.join("\n").trim().to_string());
        pages
    } else {
        paginate_text(extracted)
    }
}

/// Each page's text, and whether the pages also have images.
fn source_pages(kind: AttachmentKind, bytes: &[u8], extracted: String) -> (Vec<String>, bool) {
    match kind {
        AttachmentKind::Text => (paginate_text(&extracted), false),
        AttachmentKind::Image => (vec![extracted], true),
        AttachmentKind::Pptx => match tutor::extract_pptx_deck(bytes) {
            Ok(deck) if !deck.slides.is_empty() => (
                deck.slides.iter().map(tutor::format_slide_page).collect(),
                false,
            ),
            _ => (paginate_extracted_pages(&extracted), false),
        },
        AttachmentKind::Pdf => match tutor::extract_pdf(bytes, SOURCE_MAX_PAGES, 6) {
            Ok(pdf) if pdf.page_count > 0 => {
                let count = pdf.page_count.min(i64::from(SOURCE_MAX_PAGES));
                let count = usize::try_from(count).unwrap_or(1);
                (tutor::pdf_page_slots(count, &pdf.pages), true)
            }
            _ => (vec![extracted], false),
        },
    }
}

fn render_source_page(filename: &str, bytes: &[u8], page: u32) -> Option<Vec<u8>> {
    if tutor::classify_attachment(filename, "") == Some(AttachmentKind::Pdf)
        || tutor::sniff_file_kind(bytes) == Some(FileKind::Pdf)
    {
        tutor::render_pdf_page(bytes, page).ok()
    } else if page == 1 {
        tutor::normalize_image_to_jpeg(bytes, 2048).ok()
    } else {
        None
    }
}

/// The page the learner has on the Stage, as an attachment of this turn only. The text and image
/// are read from the stored file, so the tutor sees the page itself (handwriting included).
async fn source_page_attachment(
    state: &Arc<AppState>,
    source: &Value,
    supports_vision: bool,
) -> Option<ProcessedAttachment> {
    let id = source.get("attachmentId")?.as_str()?.to_string();
    let number = u32::try_from(source.get("page")?.as_u64()?).ok().filter(|p| *p > 0)?;
    let state = Arc::clone(state);
    let (record, kind, text, image, total) = tokio::task::spawn_blocking(move || {
        let record = state.db().get_attachment(&id).ok()?;
        let kind = attachment_kind(&record);
        let (blob_id, fname) = record.storage_path.strip_prefix("attachments/")?.split_once('/')?;
        let (blobs, blob_id, fname) = (state.blobs(), blob_id.to_string(), fname.to_string());
        let extracted = record.extracted_text.clone().unwrap_or_default();
        let shown = state.showings.attachment(&blob_id).map(|s| s.pages);
        let pages = match shown {
            Some(pages) => pages,
            None => {
                let blob = blobs.read_attachment(&blob_id, &fname).ok()?;
                Arc::new(source_pages(kind, &blob.bytes, extracted).0)
            }
        };
        let text = pages.get(number as usize - 1)?.clone();
        // The page image the Stage already fetched is the one the tutor sees.
        let image = if !supports_vision {
            None
        } else {
            match kind {
                AttachmentKind::Text | AttachmentKind::Pptx => None,
                _ => state.showings.render_page(&blob_id, number, || {
                    let blob = blobs.read_attachment(&blob_id, &fname).ok()?;
                    render_source_page(&fname, &blob.bytes, number)
                }),
            }
        };
        Some((record, kind, text, image, pages.len()))
    })
    .await
    .ok()
    .flatten()?;

    let image_data_uris = image
        .map(|jpeg| vec![tutor::data_uri("image/jpeg", &jpeg)])
        .unwrap_or_default();
    let filename = format!("{} (page {number} of {total}, open on screen)", record.filename);
    Some(ProcessedAttachment {
        filename,
        mime_type: record.mime_type,
        kind,
        sha256: record.sha256,
        byte_size: record.byte_size.max(0) as usize,
        extracted_text: (!text.trim().is_empty()).then_some(text),
        page_count: None,
        image_data_uris,
        normalized_bytes: None,
    })
}

const MAX_INK_DATA_URI_BYTES: usize = 512 * 1024;

/// Freehand ink working drawn on the SourceWorkbench scratchpad, attached alongside `sourcePage`.
fn source_ink_attachment(
    uri: &str,
    source: Option<&Value>,
    supports_vision: bool,
) -> Result<ProcessedAttachment, ApiError> {
    if uri.len() > MAX_INK_DATA_URI_BYTES || !tutor::media::is_valid_image_data_uri(uri) {
        return Err(ApiError::bad_request("invalid ink image data URI"));
    }
    let page = source
        .and_then(|s| s.get("page"))
        .and_then(Value::as_u64)
        .filter(|p| *p > 0);
    let filename = match page {
        Some(n) => format!("Handwritten ink working (page {n}, open on screen).png"),
        None => "Handwritten ink working.png".to_string(),
    };
    Ok(ProcessedAttachment {
        filename,
        mime_type: "image/png".to_string(),
        kind: AttachmentKind::Image,
        sha256: String::new(),
        byte_size: uri.len(),
        extracted_text: Some("[Learner's handwritten scratchpad working attached]".to_string()),
        page_count: None,
        image_data_uris: if supports_vision {
            vec![uri.to_string()]
        } else {
            Vec::new()
        },
        normalized_bytes: None,
    })
}

async fn cmd_phone_drop_start(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    if state.kiosk.is_active() && !state.kiosk.allow_airdrop() {
        return Err(ApiError::new(
            ErrorCode::Forbidden,
            "Phone attach is turned off for this Kiosk session.",
        ));
    }
    let conversation_id = opt_str(&args, "conversationId").map(str::to_string);
    let session = state
        .phone_drop
        .start(Arc::clone(state), conversation_id)
        .await?;
    to_json(session)
}

fn cmd_phone_drop_stop(state: &Arc<AppState>) -> Result<Value, ApiError> {
    state.phone_drop.stop();
    Ok(json!({ "ok": true }))
}

/// The longest a turn waits for the local engine to come up or finish loading.
pub(crate) const LOCAL_ENGINE_READY_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Which surface asks for an engine: Chat fails loudly when its chosen CLI is missing, Sight
/// falls back to a ready local engine and is never blocked by a cloud choice in Strict Offline Mode.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EngineSurface {
    Chat,
    Sight,
}

/// The engine one turn runs on, resolved once for Chat and Teacher Sight alike.
pub(crate) enum EngineBackend {
    LocalEngine {
        base_url: String,
        api_key: String,
        model: String,
    },
    Custom {
        base_url: String,
        api_key: String,
        model: String,
    },
    Cli(CliTurnConfig),
}

/// Waits for the local engine to take requests again, freeing other models first when it ran out of memory.
pub(crate) fn local_engine_recovery(state: &Arc<AppState>, model: String) -> tutor::EndpointRecovery {
    let local_engine = state.local_engine.clone();
    Box::new(move |cause| {
        let local_engine = local_engine.clone();
        let model = model.clone();
        Box::pin(async move {
            if cause == tutor::RecoveryCause::OutOfMemory {
                local_engine.reclaim_memory(&model).await;
            }
            if !local_engine.await_ready(LOCAL_ENGINE_READY_WAIT).await {
                return None;
            }
            Some((local_engine.base_url()?, local_engine.api_key().unwrap_or_default()))
        })
    })
}

async fn resolve_local_engine_backend(state: &Arc<AppState>) -> Result<EngineBackend, ApiError> {
    let (base_url, api_key, model) = local_endpoint(state).await?;
    Ok(EngineBackend::LocalEngine { base_url, api_key, model })
}

/// The running local engine: its address, its key and the model it serves.
pub(crate) async fn local_endpoint(state: &Arc<AppState>) -> Result<(String, String, String), ApiError> {
    // Starting, reloading or just crashed: the turn waits instead of failing.
    if !state.local_engine.is_serving() {
        state.local_engine.await_ready(LOCAL_ENGINE_READY_WAIT).await;
    }
    let base_url = state.local_engine.base_url().ok_or_else(|| {
        ApiError::unavailable(
            concat!(protocol::brand_display!(), " Engine is not running. Start it or configure DIDACTUM_LOCAL_ENGINE_URL before chatting."),
        )
    })?;
    let api_key = state.local_engine.api_key().unwrap_or_default();
    let model = resolve_active_model(state)?;
    product_commands::require_model(state, &model).await?;
    Ok((base_url, api_key, model))
}

/// The model a folder task runs on: the server the person set up, else the local engine. Never a
/// cloud account, whatever Chat uses.
pub(crate) async fn task_endpoint(state: &Arc<AppState>) -> Result<(String, String, String), ApiError> {
    let settings = state.get_settings()?;
    if settings.engine_provider == crate::agy::PROVIDER_CUSTOM {
        if let EngineBackend::Custom { base_url, api_key, model } =
            resolve_engine_backend(state, &settings, EngineSurface::Chat).await?
        {
            return Ok((base_url, api_key, model));
        }
    }
    local_endpoint(state).await
}

/// The one provider resolver: Strict Offline Mode blocks cloud CLIs before anything spawns and the
/// local engine is awaited through cold starts.
pub(crate) async fn resolve_engine_backend(
    state: &Arc<AppState>,
    settings: &crate::state::AppSettings,
    surface: EngineSurface,
) -> Result<EngineBackend, ApiError> {
    if settings.engine_provider == crate::agy::PROVIDER_CUSTOM {
        let url = settings.custom_endpoint_url.clone().ok_or_else(|| {
            ApiError::unavailable("No server is set up. Pick one in Studio.")
        })?;
        // Layer 3 — Strict Offline Mode keeps every request on this Mac.
        let base_url = crate::state::validate_custom_endpoint(&url, settings.offline_mode)?;
        let model = settings
            .custom_model
            .clone()
            .ok_or_else(|| ApiError::unavailable("Choose a model on that server."))?;
        return Ok(EngineBackend::Custom {
            base_url,
            api_key: custom_api_key(state).unwrap_or_default(),
            model,
        });
    }
    let provider = if settings.engine_provider == crate::agy::PROVIDER_AGY {
        Some(CliProvider::Agy)
    } else if settings.engine_provider == crate::claude_cli::PROVIDER_CLAUDE {
        Some(CliProvider::Claude)
    } else {
        None
    };
    let Some(provider) = provider else {
        return resolve_local_engine_backend(state).await;
    };
    if settings.offline_mode {
        if surface == EngineSurface::Sight {
            return resolve_local_engine_backend(state).await;
        }
        return Err(ApiError::new(
            ErrorCode::Forbidden,
            match provider {
                CliProvider::Agy => crate::agy::OFFLINE_FORBIDDEN_MSG,
                CliProvider::Claude => crate::claude_cli::OFFLINE_FORBIDDEN_MSG,
            },
        ));
    }
    let cli = match provider {
        CliProvider::Agy => {
            let status = state.agy.status().await;
            if !status.installed {
                Err("The agy CLI is not installed on this Mac.")
            } else {
                let available_raw_ids = status.available_raw_model_ids();
                match settings.agy_model.clone().or(status.default_model) {
                    None => Err("No agy model is available. Refresh models and try again."),
                    Some(model) => Ok(CliTurnConfig {
                        provider,
                        model,
                        effort: if crate::agy::is_valid_effort(&settings.agy_effort) {
                            settings.agy_effort.clone()
                        } else {
                            crate::agy::DEFAULT_EFFORT.to_string()
                        },
                        binary_path: status.binary_path.map(std::path::PathBuf::from),
                        available_raw_ids,
                        allow_mcp: false,
                    }),
                }
            }
        }
        CliProvider::Claude => {
            let status = state.claude.status().await;
            if !status.installed {
                Err("Claude Code CLI is not installed on this Mac.")
            } else {
                Ok(CliTurnConfig {
                    provider,
                    model: settings
                        .claude_model
                        .clone()
                        .or(status.default_model)
                        .unwrap_or_else(|| crate::claude_cli::DEFAULT_CLAUDE_MODEL.to_string()),
                    effort: if crate::agy::is_valid_effort(&settings.claude_effort) {
                        settings.claude_effort.clone()
                    } else {
                        crate::agy::DEFAULT_EFFORT.to_string()
                    },
                    binary_path: status.binary_path.map(std::path::PathBuf::from),
                    available_raw_ids: Vec::new(),
                    allow_mcp: false,
                })
            }
        }
    };
    match cli {
        Ok(cfg) => Ok(EngineBackend::Cli(cfg)),
        Err(msg) => {
            if surface == EngineSurface::Sight && state.local_engine.base_url().is_some() {
                if let Ok(local) = resolve_local_engine_backend(state).await {
                    return Ok(local);
                }
            }
            Err(ApiError::unavailable(msg))
        }
    }
}

/// What a turn has streamed so far, kept in case it ends in an error.
#[derive(Default)]
struct PartialReply {
    content: String,
    reasoning: String,
    tool_calls: Vec<ToolCallRecord>,
    last_explainer: Option<String>,
    error: Option<TutorStreamEvent>,
    tool_since_text: bool,
}

impl PartialReply {
    fn record(&mut self, event: &TutorStreamEvent) {
        match event {
            TutorStreamEvent::TextDelta { delta, .. } => {
                // Text on either side of a tool call reads as separate paragraphs.
                if std::mem::take(&mut self.tool_since_text)
                    && !self.content.is_empty()
                    && !self.content.ends_with('\n')
                    && !delta.starts_with('\n')
                {
                    self.content.push_str("\n\n");
                }
                self.content.push_str(delta);
            }
            TutorStreamEvent::ThinkingDelta { delta, .. } => self.reasoning.push_str(delta),
            TutorStreamEvent::ToolFinished { record, .. } => {
                self.tool_calls.push(record.clone());
                self.tool_since_text = true;
            }
            TutorStreamEvent::ExplainerUpdated { explainer_id, .. } => {
                self.last_explainer = Some(explainer_id.clone());
            }
            TutorStreamEvent::StageOps { delta, .. }
                if delta.get("refused").and_then(Value::as_bool) == Some(true) =>
            {
                self.content.clear();
                self.tool_since_text = false;
            }
            _ => {}
        }
    }
}

fn external_mcp_tools_for_provider(
    provider: CliProvider,
    mcp_binary_resolved: bool,
) -> &'static [&'static str] {
    match provider {
        CliProvider::Claude if mcp_binary_resolved => didactum_mcp::tools::IN_APP_TOOL_NAMES,
        _ => &[],
    }
}

/// What the person turned on for this message, of what this build offers outside study mode.
pub(crate) fn asked_producers(args: &Value) -> Vec<String> {
    let asked: Vec<&str> = args["producers"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    protocol::product::OPTIONAL_PRODUCERS
        .iter()
        .filter(|offered| asked.contains(offered))
        .map(|producer| (*producer).to_string())
        .collect()
}

async fn cmd_send_chat_message(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let conversation_id = req_str(&args, "conversationId")?.to_string();
    let content = args
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let attachment_ids: Vec<String> = args
        .get("attachmentIds")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let continue_arc = args
        .get("continueArc")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let active_explainer_id = opt_str(&args, "activeExplainerId").map(str::to_string);
    let turn_id: Arc<str> = opt_str(&args, "turnId")
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_string)
        .into();
    // Asking again: the question is already in the conversation.
    let retry_of = opt_str(&args, "retryOf").map(str::to_string);

    if !continue_arc && content.trim().is_empty() && attachment_ids.is_empty() {
        return Err(ApiError::bad_request(
            "message content and attachmentIds cannot both be empty",
        ));
    }

    // The whole turn stays with the learner who sent it, even if another one is switched to.
    let profile = state.profiles.active();
    let db = profile.db.clone();
    let conv_id_lookup = conversation_id.clone();
    let db_lookup = db.clone();
    let state_lookup = Arc::clone(state);
    let (conv, settings, arc_can_continue) = off_worker(move || {
        let conv = db_lookup.get_conversation(&conv_id_lookup)?;
        let settings = state_lookup.get_settings()?;
        let arc_can_continue = if continue_arc {
            db_lookup
                .get_conversation_arc(&conv_id_lookup)?
                .and_then(|raw| serde_json::from_str::<tutor::Arc>(&raw).ok())
                .is_some_and(|arc| arc.may_continue().is_some())
        } else {
            true
        };
        Ok((conv, settings, arc_can_continue))
    })
    .await?;
    if continue_arc && !arc_can_continue {
        return Ok(json!({ "continued": false }));
    }
    let thinking_enabled = settings.thinking_enabled;

    let backend = resolve_engine_backend(state, &settings, EngineSurface::Chat).await?;
    let supports_vision = backend_supports_vision(&backend);

    let db_turn = db.clone();
    let conv_id_turn = conversation_id.clone();
    let content_turn = content.clone();
    let active_explainer_lookup = active_explainer_id.clone();
    let effective_explainer_id = active_explainer_id.or_else(|| conv.active_explainer_id.clone());
    let effective_explainer_lookup = effective_explainer_id.clone();
    let conv_id_turn_trail = conv_id_turn.clone();
    let turn_setup = off_worker(move || {
        let mut history = db_turn.list_messages(&conv_id_turn)?;
        // Only an unanswered question is asked again in its place; after a partial reply it is
        // a new one.
        let asked = history
            .pop_if(|last| last.role == "user" && retry_of.as_deref() == Some(last.id.as_str()));
        let user_message = if continue_arc {
            let Some(raw) = db_turn.get_conversation_arc(&conv_id_turn)? else {
                return Ok(None);
            };
            let Ok(mut arc) = serde_json::from_str::<tutor::Arc>(&raw) else {
                return Ok(None);
            };
            let Some(step_idx) = arc.may_continue() else {
                return Ok(None);
            };
            arc.steps[step_idx].auto = true;
            arc.continued = arc.continued.saturating_add(1);
            let updated = serde_json::to_string(&arc)
                .map_err(|e| ApiError::internal(format!("failed to serialize arc: {e}")))?;
            db_turn.set_conversation_arc(&conv_id_turn, Some(&updated))?;
            None
        } else {
            if let Ok(Some(raw)) = db_turn.get_conversation_arc(&conv_id_turn) {
                if let Ok(mut arc) = serde_json::from_str::<tutor::Arc>(&raw) {
                    let mut changed = false;
                    if arc.paused {
                        arc.paused = false;
                        changed = true;
                    }
                    if !content_turn.trim().is_empty() && arc.note_learner_message() {
                        changed = true;
                    }
                    if changed {
                        if let Ok(updated) = serde_json::to_string(&arc) {
                            let _ = db_turn.set_conversation_arc(&conv_id_turn, Some(&updated));
                        }
                    }
                }
            }
            if let Some(ref eid) = active_explainer_lookup {
                let _ = db_turn.update_conversation(
                    &conv_id_turn,
                    None,
                    None,
                    Some(Some(eid.as_str())),
                );
                let _ = db_turn.record_trail(&conv_id_turn, eid, None, TrailOrigin::Opened);
            }
            Some(match asked {
                Some(message) => message,
                None => db_turn.append_message(AppendMessageInput {
                    conversation_id: conv_id_turn,
                    role: "user".to_string(),
                    content: content_turn,
                    reasoning: None,
                    tool_calls: Vec::new(),
                    attachment_ids,
                })?,
            })
        };
        let trail = db_turn.list_trail(&conv_id_turn_trail).unwrap_or_default();
        let active_explainer = effective_explainer_lookup
            .as_deref()
            .and_then(|id| db_turn.get_explainer(id).ok())
            .map(|d| d.summary);
        Ok(Some((history, user_message, active_explainer, trail)))
    })
    .await?;
    let Some((history, user_message, active_explainer, trail)) = turn_setup else {
        return Ok(json!({ "continued": false }));
    };

    let user_attachments = user_message
        .as_ref()
        .map(|m| m.attachments.as_slice())
        .unwrap_or(&[]);
    let mut processed_attachments = build_processed_attachments(
        state,
        &profile.blobs,
        user_attachments,
        supports_vision,
    )
    .await;
    let mut turn_user_text = if continue_arc {
        "[CONTINUE] The learner finished the step. They have not written anything.".to_string()
    } else {
        content.clone()
    };
    let has_voice = state.cast_sight.has_recent_utterances();
    let explicit_deck_mode = args
        .get("castDeckMode")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut handled_cast_deck = false;
    if explicit_deck_mode || (wants_cast_deck(&content) && !state.cast.list_snapshots().is_empty()) {
        if let Ok((deck_ctx, deck_attachments)) = prepare_cast_deck_context(
            state,
            crate::cast::DEFAULT_DECK_MAX_SNAPSHOTS,
            (!content.trim().is_empty()).then_some(content.as_str()),
        )
        .await
        {
            turn_user_text = deck_ctx.prompt;
            processed_attachments.extend(deck_attachments);
            handled_cast_deck = true;
        }
    }
    if !handled_cast_deck && state.cast.status().running {
        if let Some((device_name, total_snapshots, sight_snaps)) =
            state.cast.sight_snapshots_for_turn(wants_multi_slide(&content))
        {
            let cached_ocr: Vec<Option<String>> = sight_snaps
                .iter()
                .map(|(snap, _)| state.cast_sight.ocr_for_snapshot(&snap.id))
                .collect();
            let header_tag = if has_voice {
                "Live Cast Sight + Voice"
            } else {
                "Live Cast Sight"
            };
            let mut sight_note = format!(
                "[{header_tag}: receiving screen from \"{device_name}\" — {total_snapshots} periodic snapshots captured; latest attached below.]"
            );
            if let Some(rolling) = state.cast_sight.rolling_context_summary() {
                sight_note.push_str("\n[Proactive Teacher Sight observations so far:\n");
                sight_note.push_str(&rolling);
                sight_note.push(']');
            }
            turn_user_text = if turn_user_text.trim().is_empty() {
                sight_note
            } else {
                format!("{sight_note}\n\n{turn_user_text}")
            };
            let cast_attachments = build_cast_sight_attachments(sight_snaps, cached_ocr).await;
            processed_attachments.extend(cast_attachments);
        } else if has_voice {
            if let Some(rolling) = state.cast_sight.rolling_context_summary() {
                let voice_note = format!(
                    "[Live Cast Sight + Voice: recent learner think-aloud transcript:\n{rolling}]"
                );
                turn_user_text = if turn_user_text.trim().is_empty() {
                    voice_note
                } else {
                    format!("{voice_note}\n\n{turn_user_text}")
                };
            }
        }
    }
    // Transient like Live Cast Sight: part of this turn's prompt only, never stored with the
    // message and never in the static system prompt (the KV prefix cache stays intact).
    let control_view = state.control.current_view();
    let last_learner = state.control.last_learner_activity();
    prepend_turn_view_notes(
        &mut turn_user_text,
        opt_str(&args, "stageFocus"),
        control_view.as_ref(),
        last_learner.as_ref(),
    );
    if let Some(source) = args.get("sourcePage").filter(|v| !v.is_null()) {
        processed_attachments
            .extend(source_page_attachment(state, source, supports_vision).await);
    }
    let ink_uri = args
        .get("ink")
        .and_then(Value::as_str)
        .or_else(|| {
            args.get("sourcePage")
                .and_then(|s| s.get("ink"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(uri) = ink_uri {
        processed_attachments.push(source_ink_attachment(
            uri,
            args.get("sourcePage").filter(|v| !v.is_null()),
            supports_vision,
        )?);
    }
    let mut source_refs: Vec<(String, i64)> = Vec::new();
    if let Some(source) = args.get("sourcePage").filter(|v| !v.is_null()) {
        if let (Some(att_id), Some(page)) = (
            source.get("attachmentId").and_then(Value::as_str),
            source.get("page").and_then(Value::as_i64),
        ) {
            if !att_id.trim().is_empty() && page >= 1 {
                source_refs.push((att_id.trim().to_string(), page));
            }
        }
    }
    for att in user_attachments {
        if !source_refs.iter().any(|(id, _)| id == &att.id) {
            source_refs.push((att.id.clone(), 1));
        }
    }
    if let Some(note) = diagnostic_note(opt_str(&args, "diagnostic")) {
        turn_user_text = format!("{note}\n\n{turn_user_text}");
    }
    let service_guided = args
        .get("serviceGuided")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || user_attachments
            .iter()
            .any(|att| att.source_app.is_some());
    if service_guided {
        let source_label = user_attachments
            .iter()
            .find_map(|att| att.source_app.as_deref())
            .unwrap_or("the learner's selection");
        let guided_note = format!(
            "[GUIDED STUDY MODE ({source_label}): Guide the learner step by step through this passage or problem with one focused question or small hint. NEVER hand over the exact problem answer, final numeric result, or completed solution directly.]"
        );
        turn_user_text = format!("{guided_note}\n\n{turn_user_text}");
    }
    let style = tutor::ChatStyle {
        custom_instructions: state.custom_instructions()?,
        producers: asked_producers(&args),
    };
    let turn_started_ms = protocol::clock::now_millis();
    let turn_attachment_ids: Vec<String> = user_attachments.iter().map(|a| a.id.clone()).collect();
    let cancel = CancelToken::new();
    if continue_arc {
        state.register_continuation_turn(&conversation_id, &cancel);
    } else {
        state.register_turn(&conversation_id, &cancel);
    }

    let user_message_id = user_message.as_ref().map(|m| m.id.clone());
    let baseline_message_count = history.len();
    let is_first_turn = history.is_empty();
    let original_title = conv.title.clone();
    let bg_state = Arc::clone(state);
    let bg_conv_id = conversation_id.clone();
    let user_prompt_for_title = content.clone();
    let turn = Arc::new(TurnGuard::new(
        Arc::clone(state),
        conversation_id.clone(),
        turn_id,
        cancel.clone(),
    ));

    tokio::spawn(async move {
        // From the first token read to the reply saved.
        let _awake = bg_state.power.hold();
        let (turn_tx, mut turn_rx) = tokio::sync::mpsc::unbounded_channel::<TutorStreamEvent>();
        let fwd_turn = Arc::clone(&turn);
        let db_fwd = db.clone();
        // Dropping it calls off the watch: the reply is showing something.
        let waiting = Arc::new(std::sync::Mutex::new(None::<crate::lesson_builds::ChatWait>));
        let first_sign = Arc::clone(&waiting);
        let fwd_handle = tokio::spawn(async move {
            let mut partial = PartialReply::default();
            while let Some(ev) = turn_rx.recv().await {
                first_sign.lock().unwrap_or_else(PoisonError::into_inner).take();
                partial.record(&ev);
                if let TutorStreamEvent::ExplainerUpdated {
                    conversation_id,
                    explainer_id,
                    version,
                    ..
                } = &ev
                {
                    let db_rec = db_fwd.clone();
                    let conv_id = conversation_id.clone();
                    let eid = explainer_id.clone();
                    let ver = *version;
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = db_rec.record_trail(&conv_id, &eid, Some(ver), TrailOrigin::Made);
                    })
                    .await;
                }
                // Hold the ending until the assistant reply is durably written to SQLite.
                match ev {
                    TutorStreamEvent::Done { .. } => {}
                    TutorStreamEvent::Error { .. } => partial.error = Some(ev),
                    _ => fwd_turn.emit(ev),
                }
            }
            partial
        });

        let build_profile = profile.clone();
        let turn_files = processed_attachments.clone();
        let req = TurnRequest {
            conversation_id: bg_conv_id.clone(),
            history,
            user_text: turn_user_text,
            attachments: processed_attachments,
            active_explainer,
            trail,
            cancel: cancel.clone(),
        };

        let result = match backend {
            EngineBackend::LocalEngine {
                base_url,
                api_key,
                model,
            } => {
                let host = AppTutorHost::for_profile(Arc::clone(&bg_state), profile)
                    .with_style(style)
                    .for_conversation(bg_conv_id.clone())
                    .for_model(model.clone(), thinking_enabled)
                    .with_sources(source_refs)
                    .with_turn_attachments(turn_attachment_ids, turn_files);
                *waiting.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(bg_state.builds.watch_chat(&bg_state, &base_url, false));
                let client_cfg = InklingClientConfig::new(base_url, api_key, model)
                    .with_affinity_key(format!("didactum-{bg_conv_id}"))
                    .with_thinking(thinking_enabled);
                let client = InklingClient::new(client_cfg);
                let turn_model = client.config().model.clone();
                let engine = TutorEngine::new(client)
                    .with_endpoint_recovery(local_engine_recovery(&bg_state, turn_model));
                engine.run_turn(req, &host, &turn_tx).await
            }
            EngineBackend::Custom {
                base_url,
                api_key,
                model,
            } => {
                let host = AppTutorHost::for_profile(Arc::clone(&bg_state), profile)
                    .with_style(style)
                    .for_conversation(bg_conv_id.clone())
                    .for_model(model.clone(), thinking_enabled)
                    .with_sources(source_refs)
                    .with_turn_attachments(turn_attachment_ids, turn_files);
                *waiting.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(bg_state.builds.watch_chat(&bg_state, &base_url, true));
                let client_cfg = InklingClientConfig::new(base_url, api_key, model)
                    .generic_openai()
                    .with_thinking(thinking_enabled);
                let engine = TutorEngine::new(InklingClient::new(client_cfg));
                engine.run_turn(req, &host, &turn_tx).await
            }
            EngineBackend::Cli(mut cli) => {
                cli.allow_mcp = true;
                let (provider, model, effort) = (cli.provider, cli.model.clone(), cli.effort.clone());
                let host_model = match provider {
                    CliProvider::Agy => model.clone(),
                    CliProvider::Claude => format!("claude:{model}"),
                };
                let mcp_resolved = crate::claude_cli::resolve_didactum_mcp_binary().is_some();
                let external_mcp_tools = external_mcp_tools_for_provider(provider, mcp_resolved);
                let host = AppTutorHost::for_profile(Arc::clone(&bg_state), profile)
                    .with_style(style)
                    .for_conversation(bg_conv_id.clone())
                    .for_model(host_model, effort != "low")
                    .with_sources(source_refs)
                    .with_turn_attachments(turn_attachment_ids, turn_files)
                    .with_external_mcp_tools(external_mcp_tools);
                let cancel_for_cli = cancel.clone();
                let telemetry_state = Arc::clone(&bg_state);
                tutor::run_external_turn_multimodal(
                    req,
                    &host,
                    &turn_tx,
                    move |system_prompt, user_prompt, images, on_event| {
                        let telemetry_state = Arc::clone(&telemetry_state);
                        let cli = cli.clone();
                        let cancel_for_cli = cancel_for_cli.clone();
                        async move {
                            run_cli_provider_turn(
                                &telemetry_state,
                                cli,
                                system_prompt,
                                user_prompt,
                                images,
                                cancel_for_cli,
                                on_event,
                            )
                            .await
                        }
                    },
                )
                .await
            }
        };
        drop(turn_tx);
        let partial = fwd_handle.await.unwrap_or_default();
        drop(waiting);

        // The builds, title and open lesson follow a saved reply, whole or partial.
        let link_state = Arc::clone(&bg_state);
        let follow_reply = move |db: &db::DidactumDb,
                                 conv_id: &str,
                                 last_explainer: Option<String>,
                                 tool_calls: &[ToolCallRecord],
                                 message_id: &str| {
            let builds: Vec<String> = tool_calls.iter().filter_map(|t| t.build.clone()).collect();
            // First, so the trail of a build that already finished moves to this reply.
            link_state
                .builds
                .reply_saved(&link_state, &build_profile, &builds, message_id);
            let _ = db.attach_trail_to_message(conv_id, message_id);
            let new_title = if is_first_turn
                && (original_title == default_conversation_title()
                    || original_title == "New Conversation")
            {
                derive_conversation_title(&user_prompt_for_title)
            } else {
                None
            };
            if new_title.is_some() || last_explainer.is_some() {
                let _ = db.update_conversation(
                    conv_id,
                    new_title.as_deref(),
                    None,
                    last_explainer.as_deref().map(Some),
                );
            }
        };

        match result {
            Ok(output) => {
                let db_save = db.clone();
                let conv_id_save = bg_conv_id.clone();
                let last_explainer = output.updated_explainer_ids.last().cloned();
                let saved = tokio::task::spawn_blocking(move || {
                    let saved = db_save.append_message(AppendMessageInput {
                        conversation_id: conv_id_save.clone(),
                        role: "assistant".to_string(),
                        content: output.content,
                        reasoning: output.reasoning,
                        tool_calls: output.tool_calls,
                        attachment_ids: Vec::new(),
                    })?;
                    follow_reply(
                        &db_save,
                        &conv_id_save,
                        last_explainer,
                        &saved.tool_calls,
                        &saved.id,
                    );
                    // This reply had their results in front of it.
                    let _ = db_save.mark_builds_told(&conv_id_save, turn_started_ms);
                    Ok::<_, db::DbError>(saved)
                })
                .await;
                match saved {
                    Ok(Ok(saved)) => {
                        turn.emit(TutorStreamEvent::Done {
                            conversation_id: bg_conv_id.clone(),
                            message_id: saved.id,
                        });
                    }
                    Ok(Err(err)) => {
                        bg_state
                            .telemetry
                            .record_error_async("db_error", serde_json::Map::new())
                            .await;
                        turn.fail(format!("The reply could not be saved: {err}"));
                    }
                    Err(err) => {
                        bg_state
                            .telemetry
                            .record_error_async("db_error", serde_json::Map::new())
                            .await;
                        turn.fail(format!("The reply could not be saved: {err}"));
                    }
                }
            }
            Err(err) => {
                tracing::debug!(conversation_id = %bg_conv_id, error = %err, "tutor turn ended with error");
                // A newer question already in the conversation must not get this reply under it.
                if !partial.content.trim().is_empty() || !partial.tool_calls.is_empty() {
                    let db_save = db.clone();
                    let conv_id_save = bg_conv_id.clone();
                    let last_explainer = partial.last_explainer.clone();
                    let content = partial.content;
                    let reasoning = (!partial.reasoning.is_empty()).then_some(partial.reasoning);
                    let tool_calls = partial.tool_calls;
                    let partial_res = tokio::task::spawn_blocking(move || {
                        let still_latest = db_save.list_messages(&conv_id_save).is_ok_and(|all| {
                            match user_message_id.as_deref() {
                                Some(uid) => all.last().is_some_and(|m| m.id == uid),
                                None => all.len() == baseline_message_count,
                            }
                        });
                        if !still_latest {
                            return Ok(());
                        }
                        let saved = db_save.append_message(AppendMessageInput {
                            conversation_id: conv_id_save.clone(),
                            role: "assistant".to_string(),
                            content,
                            reasoning,
                            tool_calls,
                            attachment_ids: Vec::new(),
                        })?;
                        follow_reply(
                            &db_save,
                            &conv_id_save,
                            last_explainer,
                            &saved.tool_calls,
                            &saved.id,
                        );
                        Ok::<_, db::DbError>(())
                    })
                    .await;
                    if let Ok(Err(err)) = partial_res {
                        tracing::warn!(conversation_id = %bg_conv_id, error = %err, "could not save the partial reply");
                        bg_state
                            .telemetry
                            .record_error_async("db_error", serde_json::Map::new())
                            .await;
                    }
                }
                turn.fail_with(&err, partial.error);
            }
        }
    });

    if continue_arc {
        Ok(json!({
            "continued": true,
        }))
    } else {
        Ok(json!({
            "userMessage": user_message.expect("user message saved for non-continuation turn"),
        }))
    }
}

fn cmd_stop_chat_generation(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let conversation_id = req_str(&args, "conversationId")?;
    let (token, was_continuation) = {
        let mut turns = state
            .active_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let tok = turns.remove(conversation_id);
        let mut cont_turns = state
            .active_continuation_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let was_cont = match (&tok, cont_turns.get(conversation_id)) {
            (Some(t), Some(c)) if t.same_as(c) => {
                cont_turns.remove(conversation_id);
                true
            }
            _ => false,
        };
        (tok, was_cont)
    };
    let stopped = if let Some(tok) = token {
        tok.cancel();
        if was_continuation {
            let db = state.db();
            if let Ok(Some(raw)) = db.get_conversation_arc(conversation_id) {
                if let Ok(mut arc) = serde_json::from_str::<tutor::Arc>(&raw) {
                    if !arc.paused {
                        arc.paused = true;
                        if let Ok(encoded) = serde_json::to_string(&arc) {
                            let _ = db.set_conversation_arc(conversation_id, Some(&encoded));
                        }
                    }
                }
            }
        }
        true
    } else {
        false
    };
    Ok(json!({ "stopped": stopped }))
}

/* ---------------- LAN Cast Receiver + Teacher Sight ---------------- */

fn cmd_cast_status(state: &Arc<AppState>) -> Result<Value, ApiError> {
    to_json(state.cast.status())
}

async fn cmd_cast_start(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    if state.kiosk.is_active() && !state.kiosk.allow_airdrop() {
        return Err(ApiError::new(
            ErrorCode::Forbidden,
            "Screen casting is turned off for this Kiosk session.",
        ));
    }
    let port = match args.get("port") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let p = v
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| ApiError::bad_request("port must be an integer 0..=65535"))?;
            Some(p)
        }
    };
    state
        .cast
        .set_display_name(&active_cast_display_name(state))
        .await;
    let status = state.cast.start(port).await?;
    let analyzer = Arc::new(crate::cast_sight::AppSightAnalyzer::new(Arc::downgrade(state)));
    state.cast_sight.start(analyzer).await;
    to_json(status)
}

/// Publishes a lesson to `/study`, starting the cast when needed. With `refresh`, only the lesson
/// already shared is updated (the Stage calls this whenever it shows a lesson).
async fn cmd_cast_share_lesson(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let explainer_id = req_str(&args, "explainerId")?.to_string();
    let refresh = args.get("refresh").and_then(Value::as_bool).unwrap_or(false);
    let mut detail = off_state(state, move |s| {
        s.db().get_explainer(&explainer_id).map_err(ApiError::from)
    })
    .await?;
    if refresh && state.cast.study_explainer_id().as_deref() != Some(detail.summary.id.as_str()) {
        return to_json(state.cast.status());
    }
    if !state.cast.status().running {
        cmd_cast_start(state, json!({})).await?;
    }
    // Followers see the version on the Stage, and none of the learner's own progress.
    if let Some(version) = args.get("version").and_then(Value::as_i64) {
        detail.summary.current_version = version;
    }
    detail.state = json!({});
    detail.store = json!({});
    let (detail, exported) = off_state(state, move |s| {
        let source = explainer_source(s, &detail.summary.id, detail.summary.current_version)?;
        let exported = standalone_html(s, &detail, &crate::cast_study::seal_lesson(&source));
        Ok((detail, exported))
    })
    .await?;
    state.cast.publish_study(
        &detail.summary.id,
        &detail.summary.title,
        &format!("{}.html", detail.summary.slug),
        crate::cast_study::with_unseal(&exported),
    )?;
    update_study_position(state, &args)?;
    to_json(state.cast.status())
}

/// Withdraws the lesson from `/study`; the cast and anything mirrored to it keep running.
fn cmd_cast_unshare_lesson(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    state.cast.unpublish_study(req_str(&args, "explainerId")?);
    to_json(state.cast.status())
}

fn update_study_position(state: &Arc<AppState>, args: &Value) -> Result<(), ApiError> {
    if let (Some(id), Some(deck)) = (opt_str(args, "explainerId"), deck_state_arg(args)?) {
        state.cast.update_study_position(id, &deck);
    }
    Ok(())
}

fn deck_state_arg(args: &Value) -> Result<Option<crate::cast::DeckState>, ApiError> {
    match args.get("deckState") {
        None | Some(Value::Null) => Ok(None),
        Some(val) => serde_json::from_value(val.clone())
            .map(Some)
            .map_err(|e| ApiError::bad_request(format!("invalid deckState: {e}"))),
    }
}

async fn cmd_cast_stop(state: &Arc<AppState>) -> Result<Value, ApiError> {
    state.cast_sight.stop().await;
    let status = state.cast.stop().await;
    to_json(status)
}

async fn cmd_cast_set_sight_enabled(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let enabled = args
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_request("missing boolean field 'enabled'"))?;
    let capture_interval_secs = match args.get("captureIntervalSecs") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| ApiError::bad_request("captureIntervalSecs must be a positive integer"))?,
        ),
    };
    let status = state.cast.set_sight_enabled(enabled, capture_interval_secs)?;
    let analyzer = Arc::new(crate::cast_sight::AppSightAnalyzer::new(Arc::downgrade(state)));
    state.cast_sight.set_enabled(enabled, Some(analyzer)).await;
    to_json(status)
}

fn cmd_cast_latest_frame(state: &Arc<AppState>) -> Result<Value, ApiError> {
    to_json(state.cast.latest_frame())
}

fn cmd_cast_list_snapshots(state: &Arc<AppState>) -> Result<Value, ApiError> {
    to_json(state.cast.list_snapshots())
}

async fn cmd_cast_get_snapshot(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let id = req_str(&args, "id")?;
    let (snapshot, bytes) = state.cast.get_snapshot_async(id).await?;
    let data_base64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(json!({
        "snapshot": snapshot,
        "dataBase64": data_base64,
    }))
}

async fn cmd_cast_capture_now(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let snap = state.cast.capture_now_async().await?;
    to_json(snap)
}

async fn cmd_cast_clear_snapshots(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let status = state.cast.clear_snapshots_async().await;
    state.cast_sight.clear();
    to_json(status)
}

fn cmd_cast_reset_trusted_devices(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let status = state.cast.reset_trusted_devices()?;
    to_json(status)
}

fn cmd_cast_update_deck_state(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let deck_state = deck_state_arg(&args)?;
    state.cast.update_deck_state(deck_state.clone());
    update_study_position(state, &args)?;
    Ok(json!({ "ok": true, "deckState": deck_state }))
}

async fn cmd_cast_set_airplay_policy(
    state: &Arc<AppState>,
    args: Value,
) -> Result<Value, ApiError> {
    let raw = req_str(&args, "policy")?;
    let policy = match raw.trim().to_ascii_lowercase().as_str() {
        "lan_peers" | "lan" => crate::cast::AirPlayTrustPolicy::LanPeers,
        "paired_only" | "paired" => crate::cast::AirPlayTrustPolicy::PairedOnly,
        "disabled" | "off" => crate::cast::AirPlayTrustPolicy::Disabled,
        other => {
            return Err(ApiError::bad_request(format!(
                "invalid AirPlay policy '{other}'; expected 'lan_peers', 'paired_only', or 'disabled'"
            )));
        }
    };
    let status = state.cast.set_airplay_policy(policy).await;
    to_json(status)
}

fn cmd_cast_sight_status(state: &Arc<AppState>) -> Result<Value, ApiError> {
    to_json(state.cast_sight.status())
}

fn cmd_cast_sight_pause(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let paused = args
        .get("paused")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_request("missing boolean field 'paused'"))?;
    to_json(state.cast_sight.set_paused(paused))
}

async fn cmd_cast_sight_analyze_now(state: &Arc<AppState>) -> Result<Value, ApiError> {
    if state.cast.latest_settled().is_none() && state.cast.has_live_frame() {
        let _ = state.cast.capture_now_async().await;
    }
    let analyzer = Arc::new(crate::cast_sight::AppSightAnalyzer::new(Arc::downgrade(state)));
    state.cast_sight.start(analyzer).await;
    to_json(state.cast_sight.analyze_now())
}

fn cmd_cast_sight_dismiss(state: &Arc<AppState>) -> Result<Value, ApiError> {
    to_json(state.cast_sight.dismiss())
}

fn cmd_cast_sight_clear(state: &Arc<AppState>) -> Result<Value, ApiError> {
    to_json(state.cast_sight.clear())
}

fn cmd_cast_sight_transcript(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let text = req_str(&args, "text")?;
    if text.trim().is_empty() {
        return Err(ApiError::bad_request("transcript text must not be empty"));
    }
    let source = args
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or(crate::cast_sight::AUDIO_SOURCE_LOCAL_MIC);
    let is_final = args
        .get("isFinal")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let started_at_ms = args
        .get("startedAtMs")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let ended_at_ms = args
        .get("endedAtMs")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let utt = state
        .cast_sight
        .record_utterance(source, text, is_final, started_at_ms, ended_at_ms);
    to_json(utt)
}

fn cmd_cast_speech_status() -> Result<Value, ApiError> {
    Ok(json!({
        "available": tutor::speech_recognition_available(),
    }))
}

/// Read text aloud with the system voice. Speech synthesis and recognition both run on this Mac,
/// so Strict Offline Mode never limits them. `spoken` is false when no voice fits the language.
fn cmd_speak_text(args: &Value) -> Result<Value, ApiError> {
    let text = opt_str(args, "text").unwrap_or("");
    if text.trim().is_empty() {
        return Err(ApiError::bad_request("missing 'text'"));
    }
    let rate = args.get("rate").and_then(Value::as_f64).unwrap_or(0.0) as f32;
    let spoken = tutor::speak(text, opt_str(args, "lang").filter(|l| !l.is_empty()), rate);
    Ok(json!({ "spoken": spoken }))
}

/// Start on-device dictation. `started` is false, never an error, when this build or host cannot
/// listen, so the page falls back to the web recognizer.
fn cmd_voice_dictation_start(args: &Value) -> Result<Value, ApiError> {
    let started = tutor::dictation_start(opt_str(args, "lang").filter(|l| !l.is_empty()));
    Ok(json!({ "started": started }))
}

async fn cmd_cast_discover_peers(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let local = state.cast.status();
    let local_port = local.running.then_some(local.port).flatten();
    let local_ip = local.running.then_some(local.lan_ip).flatten();
    let found =
        crate::cast_sender::discover_nearby(local_port, local_ip, local.display_name).await;
    to_json(found)
}

fn cmd_cast_send_status(state: &Arc<AppState>) -> Result<Value, ApiError> {
    to_json(state.cast_sender.status())
}

async fn cmd_cast_send_start(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    if state.kiosk.is_active() && !state.kiosk.allow_airdrop() {
        return Err(ApiError::new(
            ErrorCode::Forbidden,
            "Screen casting is turned off for this Kiosk session.",
        ));
    }
    let url = req_str(&args, "url")?;
    let target_name = opt_str(&args, "targetName")
        .or_else(|| opt_str(&args, "target_name"))
        .map(str::to_string);
    let pin = opt_str(&args, "pin").map(str::to_string);
    let source = opt_str(&args, "source").map(str::to_string);
    let status = state
        .cast_sender
        .start(url, target_name, pin, source)
        .await?;
    to_json(status)
}

async fn cmd_cast_send_stop(state: &Arc<AppState>) -> Result<Value, ApiError> {
    let status = state.cast_sender.stop().await;
    to_json(status)
}

fn cmd_open_privacy_settings(state: &Arc<AppState>, args: &Value) -> Result<Value, ApiError> {
    if state.kiosk.is_active() {
        return Err(ApiError::new(
            ErrorCode::Forbidden,
            "System Settings cannot be opened while Kiosk Mode is active.",
        ));
    }
    let pane = opt_str(args, "pane").unwrap_or("local_network");
    let url = match pane {
        "local_network" => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork"
        }
        "screen_recording" => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
        }
        // Where an AirPlay display is added when casting this Mac to a TV or projector.
        "displays" => "x-apple.systempreferences:com.apple.Displays-Settings.extension",
        other => {
            return Err(ApiError::bad_request(format!(
                "Unknown privacy settings pane '{other}'"
            )));
        }
    };
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| ApiError::internal(format!("Could not open System Settings: {e}")))?;
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = url;
    }
    Ok(json!({ "opened": true, "pane": pane }))
}

/// What the learner is looking at on the stage, as one bounded line the page cannot widen:
/// control characters and brackets are flattened so it cannot close the tag early.
const STAGE_FOCUS_MAX_CHARS: usize = 600;

/// A page error from Auto-Fix: part of this turn's prompt only, so the chat shows a short request
/// while the tutor still reads the trace.
const DIAGNOSTIC_MAX_CHARS: usize = 4000;

fn diagnostic_note(raw: Option<&str>) -> Option<String> {
    let text = raw?.trim();
    if text.is_empty() {
        return None;
    }
    let bounded: String = text.chars().filter(|c| *c != '`').take(DIAGNOSTIC_MAX_CHARS).collect();
    Some(format!("[PAGE ERROR to fix (read it, find the cause, save a new version):\n{bounded}\n]"))
}

const LEARNER_VIEW_MAX_CHARS: usize = 300;

fn flatten_note_segment(raw: &str) -> String {
    let flat: String = raw
        .chars()
        .map(|c| if c.is_control() || c == '[' || c == ']' { ' ' } else { c })
        .collect();
    flat.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn stage_focus_note(raw: Option<&str>) -> Option<String> {
    let flat = flatten_note_segment(raw?);
    if flat.is_empty() {
        return None;
    }
    let bounded: String = flat.chars().take(STAGE_FOCUS_MAX_CHARS).collect();
    Some(format!("[STAGE FOCUS: {bounded}]"))
}

fn learner_view_note(
    view: &crate::control::ControlView,
    last: Option<&crate::control::ActivityEntry>,
) -> Option<String> {
    let mode_raw = view.mode.trim();
    if mode_raw.is_empty() && view.title.is_none() && view.explainer_id.is_none() {
        return None;
    }
    let mut parts = vec![crate::control::format_mode_label(mode_raw).to_string()];
    if let Some(title) = view
        .title
        .as_deref()
        .map(flatten_note_segment)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("\"{title}\" v{}", view.version.unwrap_or(1)));
    }
    if let (Some(slide), Some(count)) = (view.slide, view.slide_count) {
        if count > 0 {
            parts.push(format!("slide {slide}/{count}"));
        }
    }
    if let (Some(answered), Some(total)) = (view.answered, view.total) {
        if total > 0 {
            parts.push(format!("answered {answered} of {total}"));
        }
    }
    if let Some(ev) = last {
        let sentence = flatten_note_segment(&ev.sentence);
        if !sentence.is_empty() {
            let age_s = ev.at.elapsed().as_secs();
            parts.push(format!("last: {sentence}, {age_s} s ago"));
        }
    }
    const PREFIX: &str = "[LEARNER VIEW: ";
    const SUFFIX: &str = "]";
    let max_body = LEARNER_VIEW_MAX_CHARS.saturating_sub(PREFIX.len() + SUFFIX.len());
    let body = parts.join(" · ");
    let bounded: String = body.chars().take(max_body).collect();
    Some(format!("{PREFIX}{bounded}{SUFFIX}"))
}

fn prepend_turn_view_notes(
    turn_user_text: &mut String,
    stage_focus: Option<&str>,
    view: Option<&crate::control::ControlView>,
    last: Option<&crate::control::ActivityEntry>,
) {
    if let Some(note) = view.and_then(|v| learner_view_note(v, last)) {
        *turn_user_text = if turn_user_text.trim().is_empty() {
            note
        } else {
            format!("{note}\n\n{turn_user_text}")
        };
    }
    if let Some(note) = stage_focus_note(stage_focus) {
        *turn_user_text = if turn_user_text.trim().is_empty() {
            note
        } else {
            format!("{note}\n\n{turn_user_text}")
        };
    }
}

fn wants_multi_slide(prompt: &str) -> bool {
    let lower = prompt.to_ascii_lowercase();
    [
        "slides",
        "slide",
        "deck",
        "screen",
        "board",
        "whiteboard",
        "cast",
        "previous",
        "earlier",
        "compare",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn wants_cast_deck(prompt: &str) -> bool {
    let lower = prompt.to_ascii_lowercase();
    let wants_build = [
        "interactive deck",
        "slide deck",
        "slideshow",
        "turn the slides",
        "turn these slides",
        "build deck",
        "create slides",
        "study lesson and flashcards",
    ]
    .iter()
    .any(|kw| lower.contains(kw));
    wants_build
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CastDeckKeyframe {
    pub snapshot: crate::cast::CastSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocr_text: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CastDeckContext {
    pub device_name: String,
    pub total_snapshots: usize,
    pub selected_count: usize,
    pub keyframes: Vec<CastDeckKeyframe>,
    pub timeline: Vec<crate::cast_sight::SensoryObservation>,
    pub prompt: String,
}

/// Assembles a full-session Cast-to-Interactive-Deck prompt combining diverse keyframes,
/// Tier-0 OCR text, and `SensoryTimeline` visual & voice observations, explicitly triggering
/// both `[slide-to-lesson]` and `[slideshow]` skills in a single turn.
pub fn cast_build_deck_prompt(
    device_name: &str,
    total_snapshots: usize,
    keyframes: &[CastDeckKeyframe],
    timeline: &[crate::cast_sight::SensoryObservation],
    user_instruction: Option<&str>,
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Turn these lecture slides and cast snapshots from \"{device_name}\" ({} maximally distinct keyframes selected from {total_snapshots} session captures) into a complete interactive slideshow slide deck (`make` with `kind: \"slideshow\"`), a targeted mastery quiz (`make` with `kind: \"quiz\"`), and an SM-2 flashcard study deck (`make` with `kind: \"flashcards\"`), linked via `link_concepts`.\n",
        keyframes.len()
    ));
    if let Some(extra) = user_instruction.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format!("\nLearner request: {extra}\n"));
    }
    out.push_str("\n[CAST SESSION KEYFRAMES + TIER-0 OCR]\n");
    for (idx, kf) in keyframes.iter().enumerate() {
        let num = idx + 1;
        out.push_str(&format!(
            "- Keyframe {num} (snapshot #{}, captured_at={})",
            kf.snapshot.seq, kf.snapshot.captured_at
        ));
        if let Some(ocr) = kf.ocr_text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let clipped: String = ocr.chars().take(600).collect();
            let one_line = clipped.split_whitespace().collect::<Vec<_>>().join(" ");
            out.push_str(&format!(": OCR=\"{one_line}\""));
        }
        out.push('\n');
    }
    if !timeline.is_empty() {
        out.push_str("\n[SENSORY TIMELINE — VISUAL & VOICE OBSERVATIONS]\n");
        for obs in timeline {
            out.push_str(&format!(
                "- [{} #{}] {}\n",
                obs.source, obs.seq, obs.text
            ));
        }
    }
    out.push_str(
        "\nDeliverables:\n\
         1. Build a rich `<didactum-deck>` slideshow (`make`, `kind: \"slideshow\"`) covering every distinct slide/beat in logical teaching order, citing source keyframe numbers in each slide's speaker notes.\n\
         2. Build a targeted quiz (`make`, `kind: \"quiz\"`) testing the core concepts and misconceptions from these slides.\n\
         3. Build SM-2 flashcards (`make`, `kind: \"flashcards\"`) for key definitions, formulas, and takeaways.\n\
         4. Call `link_concepts` to connect the slideshow deck, quiz, and flashcards.\n",
    );
    if timeline.iter().any(|obs| obs.source == "misconception") {
        out.push_str(
            "For every [misconception] entry above, add a quiz question that offers the learner's wrong belief as a tempting choice and explains the correction.\n",
        );
    }
    out
}

/// Prepares up to `max_count` (default 12) maximally distinct cast session keyframes using
/// greedy max-min spatial dHash + Tier-0 OCR diversity plus the `SensoryTimeline`.
pub async fn prepare_cast_deck_context(
    state: &Arc<AppState>,
    max_count: usize,
    user_instruction: Option<&str>,
) -> Result<(CastDeckContext, Vec<ProcessedAttachment>), ApiError> {
    let cap = max_count.clamp(1, crate::cast::DEFAULT_DECK_MAX_SNAPSHOTS);
    if state.cast.list_snapshots().is_empty() && state.cast.has_live_frame() {
        let _ = state.cast.capture_now_async().await;
    }
    let snapshots = state.cast.list_snapshots();
    if snapshots.is_empty() {
        return Err(ApiError::bad_request(
            "No cast snapshots captured yet. Cast slides or capture a frame first.",
        ));
    }
    let total_snapshots = snapshots.len();
    let device_name = state
        .cast
        .status()
        .connected_device
        .or_else(|| snapshots.last().map(|s| s.device_name.clone()))
        .unwrap_or_else(|| "Cast Device".to_string());

    // Enrich missing Tier-0 OCR on snapshots (reusing SensoryTimeline's ANE OCR cache first)
    // so diversity selection uses BOTH spatial dHash and OCR text across the entire session.
    let cast_ref = Arc::clone(&state.cast);
    let sight_ref = Arc::clone(&state.cast_sight);
    let enriched: Vec<(crate::cast::CastSnapshot, Vec<u8>)> =
        tokio::task::spawn_blocking(move || {
            snapshots
                .into_iter()
                .filter_map(|mut snap| {
                    let bytes = std::fs::read(&snap.path).ok()?;
                    if bytes.is_empty() {
                        return None;
                    }
                    if snap.dhash == 0 {
                        snap.dhash = crate::cast::compute_perceptual_dhash(&bytes);
                    }
                    if snap.ocr_text.is_none() {
                        if let Some(cached) = sight_ref.ocr_for_snapshot(&snap.id) {
                            cast_ref.update_snapshot_ocr(&snap.id, cached.clone());
                            snap.ocr_text = Some(cached);
                        } else if let Ok(ocr) = tutor::ocr_image_text(&bytes) {
                            let clean = ocr.trim().to_string();
                            if !clean.is_empty() {
                                cast_ref.update_snapshot_ocr(&snap.id, clean.clone());
                                snap.ocr_text = Some(clean);
                            }
                        }
                    }
                    Some((snap, bytes))
                })
                .collect()
        })
        .await
        .map_err(|e| ApiError::internal(format!("cast deck OCR task failed: {e}")))?;

    if enriched.is_empty() {
        return Err(ApiError::bad_request(
            "Captured cast snapshots are no longer available on disk.",
        ));
    }

    let snap_metas: Vec<crate::cast::CastSnapshot> =
        enriched.iter().map(|(s, _)| s.clone()).collect();
    let selected_metas = crate::cast::select_diverse_snapshots(&snap_metas, cap);

    let mut by_id: std::collections::HashMap<String, Vec<u8>> = enriched
        .into_iter()
        .map(|(s, b)| (s.id, b))
        .collect();

    let mut selected_with_bytes = Vec::with_capacity(selected_metas.len());
    let mut cached_ocr = Vec::with_capacity(selected_metas.len());
    let mut keyframes = Vec::with_capacity(selected_metas.len());
    for snap in selected_metas {
        if let Some(bytes) = by_id.remove(&snap.id) {
            cached_ocr.push(snap.ocr_text.clone());
            keyframes.push(CastDeckKeyframe {
                ocr_text: snap.ocr_text.clone(),
                snapshot: snap.clone(),
            });
            selected_with_bytes.push((snap, bytes));
        }
    }

    let timeline = state.cast_sight.sensory_observations();
    let prompt = cast_build_deck_prompt(
        &device_name,
        total_snapshots,
        &keyframes,
        &timeline,
        user_instruction,
    );
    let attachments = build_cast_sight_attachments(selected_with_bytes, cached_ocr).await;

    let ctx = CastDeckContext {
        device_name,
        total_snapshots,
        selected_count: keyframes.len(),
        keyframes,
        timeline,
        prompt,
    };
    Ok((ctx, attachments))
}

async fn cmd_cast_prepare_deck_context(
    state: &Arc<AppState>,
    args: Value,
) -> Result<Value, ApiError> {
    let max_count = args
        .get("maxCount")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(crate::cast::DEFAULT_DECK_MAX_SNAPSHOTS);
    let instruction = args.get("instruction").and_then(Value::as_str);
    let (ctx, _) = prepare_cast_deck_context(state, max_count, instruction).await?;
    to_json(ctx)
}

async fn cmd_cast_build_deck(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let conversation_id = match args.get("conversationId").and_then(Value::as_str) {
        Some(id) if !id.trim().is_empty() => id.trim().to_string(),
        _ => {
            let conv = off_state(state, |s| {
                s.db()
                    .create_conversation("Cast Interactive Deck", None, None)
                    .map_err(ApiError::from)
            })
            .await?;
            conv.id
        }
    };
    let instruction = args
        .get("instruction")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(concat!("Turn the slides currently being cast into an interactive ", protocol::brand_display!(), " slideshow deck, quiz, and flashcards."));
    let send_args = json!({
        "conversationId": conversation_id,
        "content": instruction,
        "castDeckMode": true,
    });
    cmd_send_chat_message(state, send_args).await
}

async fn build_cast_sight_attachments(
    snaps: Vec<(crate::cast::CastSnapshot, Vec<u8>)>,
    cached_ocr: Vec<Option<String>>,
) -> Vec<ProcessedAttachment> {
    tokio::task::spawn_blocking(move || {
        use sha2::{Digest, Sha256};

        snaps
            .into_iter()
            .zip(cached_ocr.into_iter().chain(std::iter::repeat(None)))
            .filter_map(|((snap, raw_bytes), cached)| {
                if raw_bytes.is_empty() {
                    return None;
                }
                let jpeg_bytes = match tutor::normalize_image_to_jpeg(&raw_bytes, 1280) {
                    Ok(norm) if !norm.is_empty() => norm,
                    Ok(_) | Err(_) => return None,
                };
                // Always attach verbatim Tier-0 ANE OCR (reusing cached OCR when available) so
                // local VLMs, CLI models (`agy`/`claude`), and Deck generation all see crisp text.
                let extracted_text = cached.or_else(|| {
                    tutor::ocr_image_text(&jpeg_bytes)
                        .ok()
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                });
                let sha256 = hex::encode(Sha256::digest(&jpeg_bytes));
                let byte_size = jpeg_bytes.len();
                let data_uri = tutor::data_uri("image/jpeg", &jpeg_bytes);
                Some(ProcessedAttachment {
                    filename: format!("cast-snapshot-{}.jpg", snap.seq),
                    mime_type: "image/jpeg".to_string(),
                    kind: AttachmentKind::Image,
                    sha256,
                    byte_size,
                    extracted_text,
                    page_count: None,
                    image_data_uris: vec![data_uri],
                    normalized_bytes: None,
                })
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

/* ---------------- helpers ---------------- */

pub(crate) fn to_json<T: serde::Serialize>(val: T) -> Result<Value, ApiError> {
    serde_json::to_value(val).map_err(|e| ApiError::internal(format!("serialization error: {e}")))
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ApiError> {
    let val = args
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request(format!("missing required string field '{key}'")))?;
    Ok(val)
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn parse_rating(val: &Value) -> Result<FlashcardRating, ApiError> {
    if let Some(n) = val.as_i64() {
        return match n {
            1 => Ok(FlashcardRating::Again),
            2 => Ok(FlashcardRating::Hard),
            3 => Ok(FlashcardRating::Good),
            4 => Ok(FlashcardRating::Easy),
            _ => Err(ApiError::bad_request(format!(
                "invalid flashcard rating {n}; expected 1..=4 or again/hard/good/easy"
            ))),
        };
    }
    if let Some(s) = val.as_str() {
        return match s.trim().to_ascii_lowercase().as_str() {
            "again" | "1" => Ok(FlashcardRating::Again),
            "hard" | "2" => Ok(FlashcardRating::Hard),
            "good" | "3" => Ok(FlashcardRating::Good),
            "easy" | "4" => Ok(FlashcardRating::Easy),
            other => Err(ApiError::bad_request(format!(
                "invalid flashcard rating '{other}'"
            ))),
        };
    }
    Err(ApiError::bad_request(
        "rating must be 'again', 'hard', 'good', 'easy', or 1..=4",
    ))
}

pub(crate) fn sanitize_filename(raw: &str) -> Result<String, ApiError> {
    let base = Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(raw)
        .trim();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | '\0'))
        .collect();
    let cleaned = cleaned.trim_start_matches('.').trim().to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return Err(ApiError::bad_request(format!("invalid filename '{raw}'")));
    }
    Ok(cleaned)
}

fn decode_base64_payload(input: &str) -> Result<Vec<u8>, ApiError> {
    let trimmed = input.trim();
    let raw_b64 = if let Some(idx) = trimmed.find(";base64,") {
        &trimmed[idx + ";base64,".len()..]
    } else {
        trimmed
    };
    let compact: String = raw_b64.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(compact.as_bytes())
        .map_err(|e| ApiError::bad_request(format!("invalid base64 payload: {e}")))
}

/// The model a turn runs on ([`AppState::resolve_active_model`]), or a clear "start it" error.
fn resolve_active_model(state: &Arc<AppState>) -> Result<String, ApiError> {
    state
        .resolve_active_model()
        .ok_or_else(|| ApiError::unavailable("No local model is loaded yet."))
}

const ATTACHMENT_RECOVERY_CONCURRENCY: usize = 4;
const VISION_URIS_SIDECAR: &str = ".didactum-vision-uris.json";

pub(crate) fn backend_supports_vision(backend: &EngineBackend) -> bool {
    match backend {
        EngineBackend::LocalEngine { base_url, model, .. }
        | EngineBackend::Custom { base_url, model, .. } => {
            !tutor::is_known_text_only_endpoint(base_url, model)
        }
        EngineBackend::Cli(cli) => {
            let provider = match cli.provider {
                CliProvider::Agy => crate::agy::PROVIDER_AGY,
                CliProvider::Claude => crate::claude_cli::PROVIDER_CLAUDE,
            };
            !tutor::is_known_text_only_endpoint(provider, &cli.model)
        }
    }
}

fn persist_vision_uris(blobs: &content::BlobStore, blob_id: &str, uris: &[String]) {
    let Ok(bytes) = serde_json::to_vec(uris) else {
        return;
    };
    if let Err(err) = blobs.write_attachment(blob_id, VISION_URIS_SIDECAR, &bytes) {
        tracing::debug!(blob_id = %blob_id, error = %err, "failed to persist vision page URIs");
    }
}

fn read_persisted_vision_uris(blobs: &content::BlobStore, blob_id: &str) -> Option<Vec<String>> {
    let blob = blobs.read_attachment(blob_id, VISION_URIS_SIDECAR).ok()?;
    let uris: Vec<String> = serde_json::from_slice(&blob.bytes).ok()?;
    uris.iter()
        .all(|u| tutor::media::is_valid_image_data_uri(u.trim()))
        .then_some(uris)
}

fn cached_vision_uris(
    state: &Arc<AppState>,
    attachment_id: &str,
    supports_vision: bool,
) -> Option<Vec<String>> {
    if !supports_vision {
        return Some(Vec::new());
    }
    state
        .vision_cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_recent(attachment_id)
}

struct AttachmentGateCleanup {
    state: Arc<AppState>,
    id: String,
    gate: Arc<tokio::sync::Mutex<()>>,
}

impl AttachmentGateCleanup {
    fn acquire(state: &Arc<AppState>, id: &str) -> Self {
        let gate = {
            let mut gates = state
                .attachment_gates
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Arc::clone(gates.entry(id.to_string()).or_default())
        };
        Self {
            state: Arc::clone(state),
            id: id.to_string(),
            gate,
        }
    }
}

impl Drop for AttachmentGateCleanup {
    fn drop(&mut self) {
        let mut gates = self
            .state
            .attachment_gates
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if gates
            .get(&self.id)
            .is_some_and(|current| Arc::ptr_eq(current, &self.gate))
            && Arc::strong_count(&self.gate) == 2
        {
            gates.remove(&self.id);
        }
    }
}

pub(crate) async fn build_processed_attachments(
    state: &Arc<AppState>,
    blobs: &Arc<content::BlobStore>,
    records: &[protocol::AttachmentRecord],
    supports_vision: bool,
) -> Vec<ProcessedAttachment> {
    if records.is_empty() {
        return Vec::new();
    }
    if records.len() == 1 {
        let rec = &records[0];
        let cached = cached_vision_uris(state, &rec.id, supports_vision);
        return vec![processed_attachment_for(state, blobs, rec, cached, supports_vision).await];
    }

    let sem = Arc::new(tokio::sync::Semaphore::new(ATTACHMENT_RECOVERY_CONCURRENCY));
    let mut set = tokio::task::JoinSet::new();
    for (idx, rec) in records.iter().cloned().enumerate() {
        let cached = cached_vision_uris(state, &rec.id, supports_vision);
        let state = Arc::clone(state);
        let blobs = Arc::clone(blobs);
        let sem = Arc::clone(&sem);
        set.spawn(async move {
            let _permit = sem.acquire_owned().await;
            let processed =
                processed_attachment_for(&state, &blobs, &rec, cached, supports_vision).await;
            (idx, processed)
        });
    }

    let mut slots: Vec<Option<ProcessedAttachment>> = vec![None; records.len()];
    while let Some(joined) = set.join_next().await {
        if let Ok((idx, processed)) = joined {
            slots[idx] = Some(processed);
        }
    }
    slots
        .into_iter()
        .enumerate()
        .map(|(idx, slot)| {
            slot.unwrap_or_else(|| processed_fallback(&records[idx]))
        })
        .collect()
}

fn processed_fallback(rec: &protocol::AttachmentRecord) -> ProcessedAttachment {
    ProcessedAttachment {
        filename: rec.filename.clone(),
        mime_type: rec.mime_type.clone(),
        kind: attachment_kind(rec),
        sha256: rec.sha256.clone(),
        byte_size: rec.byte_size.max(0) as usize,
        extracted_text: rec.extracted_text.clone(),
        page_count: rec.page_count,
        image_data_uris: Vec::new(),
        normalized_bytes: None,
    }
}

fn attachment_kind(rec: &protocol::AttachmentRecord) -> AttachmentKind {
    tutor::classify_attachment(&rec.filename, &rec.mime_type).unwrap_or(AttachmentKind::Text)
}

async fn processed_attachment_for(
    state: &Arc<AppState>,
    blobs: &Arc<content::BlobStore>,
    rec: &protocol::AttachmentRecord,
    mut cached_uris: Option<Vec<String>>,
    supports_vision: bool,
) -> ProcessedAttachment {
    let kind = attachment_kind(rec);
    if !supports_vision {
        cached_uris = Some(Vec::new());
    }

    let mut extracted_text = rec.extracted_text.clone();
    let needs_images = |uris: &Option<Vec<String>>| supports_vision && uris.is_none();
    let needs_text = |text: &Option<String>| {
        text.is_none()
            && (matches!(kind, AttachmentKind::Image)
                || (matches!(kind, AttachmentKind::Pdf) && !supports_vision))
    };
    let needs_recovery = |uris: &Option<Vec<String>>, text: &Option<String>| {
        matches!(kind, AttachmentKind::Image | AttachmentKind::Pdf)
            && (needs_images(uris) || needs_text(text))
    };

    // Recover vision pages (and on-device OCR text for legacy image rows) from disk after restart.
    if needs_recovery(&cached_uris, &extracted_text) {
        if let Some((blob_id, fname)) = rec
            .storage_path
            .strip_prefix("attachments/")
            .and_then(|rest| rest.split_once('/'))
        {
            // One extraction per attachment: concurrent turns wait here, then hit the cache.
            let cleanup = AttachmentGateCleanup::acquire(state, &rec.id);
            let guard = cleanup.gate.lock().await;
            if needs_images(&cached_uris) {
                if let Some(hit) = state
                    .vision_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get_recent(&rec.id)
                {
                    cached_uris = Some(hit);
                }
            }
            if needs_recovery(&cached_uris, &extracted_text) {
                let want_images = needs_images(&cached_uris);
                let want_text = needs_text(&extracted_text);
                let blobs = Arc::clone(blobs);
                let (blob_id, fname) = (blob_id.to_string(), fname.to_string());
                let (name, mime) = (rec.filename.clone(), rec.mime_type.clone());
                let recovered = tokio::task::spawn_blocking(move || {
                    let mut persisted_uris = if want_images {
                        read_persisted_vision_uris(&blobs, &blob_id)
                    } else {
                        None
                    };
                    let need_reprocess = want_text || (want_images && persisted_uris.is_none());
                    let mut recovered_text = None;
                    if need_reprocess {
                        let render_images = want_images && persisted_uris.is_none();
                        if let Ok(blob) = blobs.read_attachment(&blob_id, &fname) {
                            let opts = tutor::media::AttachmentProcessOptions {
                                extract_text: want_text,
                                render_images,
                            };
                            if let Ok(reproc) = tutor::media::process_attachment_with_options(
                                &name,
                                &mime,
                                &blob.bytes,
                                opts,
                            ) {
                                if render_images {
                                    persist_vision_uris(
                                        &blobs,
                                        &blob_id,
                                        &reproc.image_data_uris,
                                    );
                                    persisted_uris = Some(reproc.image_data_uris);
                                }
                                if want_text {
                                    recovered_text = reproc.extracted_text;
                                }
                            }
                        }
                    }
                    (persisted_uris, recovered_text)
                })
                .await
                .ok();
                if let Some((persisted_uris, recovered_text)) = recovered {
                    if supports_vision {
                        if let Some(uris) = persisted_uris {
                            if !uris.is_empty() {
                                state
                                    .vision_cache
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .insert(rec.id.clone(), uris.clone());
                            }
                            cached_uris = Some(uris);
                        }
                    }
                    if extracted_text.is_none() {
                        extracted_text = recovered_text;
                    }
                }
            }
            drop(guard);
        }
    }

    ProcessedAttachment {
        filename: rec.filename.clone(),
        mime_type: rec.mime_type.clone(),
        kind,
        sha256: rec.sha256.clone(),
        byte_size: rec.byte_size.max(0) as usize,
        extracted_text,
        page_count: rec.page_count,
        image_data_uris: if supports_vision {
            cached_uris.unwrap_or_default()
        } else {
            Vec::new()
        },
        normalized_bytes: None,
    }
}

fn derive_conversation_title(user_text: &str) -> Option<String> {
    let first_line = user_text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    let collapsed: String = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let truncated: String = collapsed.chars().take(60).collect();
    if collapsed.chars().count() > 60 {
        Some(format!("{truncated}…"))
    } else {
        Some(truncated)
    }
}

/* ---------------- Tauri IPC command entrypoint ---------------- */

#[tauri::command]
pub async fn didactum_invoke(
    app: tauri::AppHandle,
    state: State<'_, crate::state::AppStateGate>,
    cmd: String,
    args: Option<Value>,
) -> Result<Value, ApiError> {
    let state = state.wait().await?;
    let args = args.unwrap_or_else(|| json!({}));
    match cmd.as_str() {
        "control_decide" => {
            let id = req_str(&args, "id")?;
            let allow = args
                .get("allow")
                .and_then(Value::as_bool)
                .ok_or_else(|| ApiError::bad_request("missing boolean field 'allow'"))?;
            let handled = state.control.decide(id, allow, state.kiosk.is_active());
            Ok(json!({ "ok": handled }))
        }
        "control_stop" => {
            state.control.stop();
            Ok(json!({ "ok": true }))
        }
        "app_update_apply" => {
            let result = dispatch_command(&state, "app_update_apply", args).await?;
            if result.get("relaunching").and_then(Value::as_bool) == Some(true) {
                // The relaunch helper waits for this process to be gone before it starts the new build.
                state
                    .updater_relaunching
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                app.exit(0);
            }
            Ok(result)
        }
        "share_app_via_airdrop" => {
            // The one arm that reaches the system without passing `dispatch_command`'s hold.
            state.control.on_command(&cmd, &args)?;
            share_app_via_airdrop_native(&app, &state).await
        }
        _ => dispatch_command(&state, &cmd, args).await,
    }
}

/// Builds (or reuses) the Didactum installer image and opens the AirDrop sheet for it.
async fn share_app_via_airdrop_native(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
) -> Result<Value, ApiError> {
    #[cfg(target_os = "macos")]
    {
        if state.kiosk.is_active() && !state.kiosk.allow_airdrop() {
            return Err(ApiError::new(
                ErrorCode::Forbidden,
                "AirDrop is turned off for this Kiosk session.",
            ));
        }
        let bundle = crate::airdrop::running_app_bundle().map_err(ApiError::unavailable)?;
        let cache = match state.share_cache_dir() {
            Some(dir) => dir,
            None => dirs::cache_dir()
                .ok_or_else(|| ApiError::internal("no Caches folder"))?
                .join("didactum"),
        };
        let version = app.package_info().version.to_string();
        let dmg = tokio::task::spawn_blocking(move || {
            crate::airdrop::build_share_dmg(&bundle, &cache, &version)
        })
        .await
        .map_err(|e| ApiError::internal(format!("installer build task failed: {e}")))?
        .map_err(ApiError::internal)?;

        let (tx, rx) = tokio::sync::oneshot::channel();
        let share_path = dmg.clone();
        app.run_on_main_thread(move || {
            let _ = tx.send(crate::kiosk::native::share_file_via_airdrop(&share_path));
        })
        .map_err(|e| ApiError::internal(format!("cannot reach the main thread: {e}")))?;
        rx.await
            .map_err(|_| ApiError::internal("the main thread dropped the AirDrop request"))?
            .map_err(ApiError::unavailable)?;
        Ok(json!({ "dmgPath": dmg.display().to_string() }))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        dispatch_command(state, "share_app_via_airdrop", json!({})).await
    }
}

struct AppStageHost<'a> {
    state: &'a AppState,
    bet_gate: bool,
}

impl stage::StageHost for AppStageHost<'_> {
    fn deliver(&mut self, delta: &stage::StageDelta) {
        if delta
            .ops
            .iter()
            .any(|op| matches!(op, stage::Op::Gate { .. } | stage::Op::Mark { hidden: true, .. }))
        {
            self.bet_gate = true;
        }
        if let Ok(json_delta) = serde_json::to_value(delta) {
            // Deliver attached `stage_rpc` deltas on a dedicated non-turn event so an open
            // chat never gets stuck in `streaming` state waiting for a tutor `Done` (Defect B).
            self.state.emit(AppEvent::StageRpcOps {
                delta: json_delta,
                bet_gate: self.bet_gate,
            });
        }
    }
}

fn cmd_stage_rpc(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let request: stage::StageRequest = serde_json::from_value(args)
        .map_err(|e| ApiError::bad_request(format!("invalid stage_rpc request: {e}")))?;
    request
        .validate()
        .map_err(|e| ApiError::bad_request(format!("stage_rpc request out of bounds: {e}")))?;
    if let stage::StageRequest::StageShow {
        ref source,
        ref id,
        edit,
        ..
    } = request
    {
        if !matches!(edit, Some(stage::EditMode::Remove)) {
            let truth_errors = didactum_mcp::backend::verify_stage_source_truth(source);
            if !truth_errors.is_empty() {
                let text = truth_errors
                    .iter()
                    .map(|f| f.message.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                return to_json(stage::StageResponse {
                    ok: false,
                    stage_id: id.clone(),
                    rev: None,
                    text,
                    fix: truth_errors,
                    better_form_hint: None,
                    film_png: None,
                });
            }
        }
    }
    let mut host = AppStageHost {
        state,
        bet_gate: false,
    };
    let mut stages = state
        .stages
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let response = stages.handle(request, &mut host);
    to_json(response)
}

fn cmd_sheet_express(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let req: didactum_mcp::tools::ExpressArgs = serde_json::from_value(args)
        .map_err(|e| ApiError::bad_request(format!("invalid sheet_express request: {e}")))?;
    let outcome = crate::mcp_control::exec_sheet_express(state, req)?;
    to_json(outcome)
}

fn cmd_sheet_look(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let req: didactum_mcp::tools::LookArgs = serde_json::from_value(args)
        .map_err(|e| ApiError::bad_request(format!("invalid sheet_look request: {e}")))?;
    let outcome = crate::mcp_control::exec_sheet_look(state, req)?;
    to_json(outcome)
}

async fn cmd_sheet_read(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    let req: didactum_mcp::tools::ReadArgs = serde_json::from_value(args)
        .map_err(|e| ApiError::bad_request(format!("invalid sheet_read request: {e}")))?;
    Box::pin(crate::mcp_control::exec_sheet_read(state, req)).await
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod video_export_native {
    use std::ffi::c_char;

    extern "C" {
        pub fn didactum_export_mp4(
            output_path_utf8: *const c_char,
            width: u32,
            height: u32,
            fps: u32,
            codec: i32,
            rgba_frames: *const u8,
            frame_count: u32,
            pcm_f32: *const f32,
            pcm_frame_count: usize,
            audio_sample_rate: u32,
            audio_channels: u32,
            err_buf: *mut c_char,
            err_buf_len: usize,
        ) -> i32;
    }
}

/// Native macOS MP4 exporter (`AVFoundation` + `CoreMedia` + `CoreVideo` + `AudioToolbox`,
/// zero ffmpeg). Accepts `rgbaFramesBase64`, `svgFrames`, or a live `sheetId`/`stageId`,
/// plus optional `pcmF32Base64` or `tidalAudio` synthesized via `didactum-dsp`.
fn cmd_export_sheet_mp4(state: &Arc<AppState>, args: Value) -> Result<Value, ApiError> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (state, args);
        return Err(ApiError::unavailable(
            "native MP4 export requires macOS AVFoundation",
        ));
    }

    #[cfg(target_os = "macos")]
    {
        use base64::Engine as _;

        let raw_width = args.get("width").and_then(Value::as_u64).unwrap_or(640) as u32;
        let raw_height = args.get("height").and_then(Value::as_u64).unwrap_or(360) as u32;
        // H.264/HEVC require even dimensions.
        let width = (raw_width.clamp(64, 1920) / 2) * 2;
        let height = (raw_height.clamp(64, 1080) / 2) * 2;
        let fps = (args.get("fps").and_then(Value::as_u64).unwrap_or(30) as u32).clamp(1, 60);
        let codec_str = opt_str(&args, "codec").unwrap_or("h264");
        let codec_code = match codec_str.to_ascii_lowercase().as_str() {
            "h264" | "avc" => 0,
            "hevc" | "h265" => 1,
            other => {
                return Err(ApiError::bad_request(format!(
                    "unsupported codec '{other}' (expected 'h264' or 'hevc')"
                )));
            }
        };

        let frame_bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| ApiError::bad_request("video frame dimensions overflow"))?;

        let mut rgba_frames: Vec<u8> = Vec::new();
        let mut frame_count: u32 = 0;

        if let Some(arr) = args.get("rgbaFramesBase64").and_then(Value::as_array) {
            if arr.is_empty() {
                return Err(ApiError::bad_request("rgbaFramesBase64 must not be empty"));
            }
            if arr.len() > 600 {
                return Err(ApiError::bad_request("export exceeds 600 frame limit"));
            }
            rgba_frames.reserve(arr.len() * frame_bytes);
            for (idx, item) in arr.iter().enumerate() {
                let b64 = item.as_str().ok_or_else(|| {
                    ApiError::bad_request(format!("rgbaFramesBase64[{idx}] must be a base64 string"))
                })?;
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .map_err(|e| {
                        ApiError::bad_request(format!("invalid base64 in frame {idx}: {e}"))
                    })?;
                if decoded.len() != frame_bytes {
                    return Err(ApiError::bad_request(format!(
                        "frame {idx} length {} != expected {frame_bytes} ({width}x{height} RGBA)",
                        decoded.len()
                    )));
                }
                rgba_frames.extend_from_slice(&decoded);
                frame_count += 1;
            }
        } else if let Some(svgs) = args.get("svgFrames").and_then(Value::as_array) {
            if svgs.is_empty() {
                return Err(ApiError::bad_request("svgFrames must not be empty"));
            }
            if svgs.len() > 600 {
                return Err(ApiError::bad_request("export exceeds 600 frame limit"));
            }
            rgba_frames.reserve(svgs.len() * frame_bytes);
            for (idx, item) in svgs.iter().enumerate() {
                let svg = item.as_str().ok_or_else(|| {
                    ApiError::bad_request(format!("svgFrames[{idx}] must be an SVG string"))
                })?;
                let pixels = render::eyes::rasterize_svg_rgba(svg, width, height).map_err(|e| {
                    ApiError::bad_request(format!("failed to rasterize SVG frame {idx}: {e}"))
                })?;
                rgba_frames.extend_from_slice(&pixels);
                frame_count += 1;
            }
        } else if let Some(sheet_id) = opt_str(&args, "sheetId").or_else(|| opt_str(&args, "stageId")) {
            let repeat = (args
                .get("frameCount")
                .and_then(Value::as_u64)
                .unwrap_or(u64::from(fps)) as u32)
                .clamp(1, 300);
            let svg = {
                let stages = state
                    .stages
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let session = stages.session(sheet_id).ok_or_else(|| {
                    ApiError::not_found(format!("no active sheet/stage '{sheet_id}'"))
                })?;
                didactum_mcp::eyes::render_filmstrip_svg(session, None)
            };
            let pixels = render::eyes::rasterize_svg_rgba(&svg, width, height)
                .map_err(|e| ApiError::internal(format!("failed to rasterize sheet SVG: {e}")))?;
            rgba_frames.reserve(repeat as usize * frame_bytes);
            for _ in 0..repeat {
                rgba_frames.extend_from_slice(&pixels);
            }
            frame_count = repeat;
        } else {
            return Err(ApiError::bad_request(
                "export_sheet_mp4 requires 'rgbaFramesBase64', 'svgFrames', or 'sheetId'",
            ));
        }

        // Optional audio track: either raw little-endian f32 PCM or Tidal mini-notation synthesized via didactum-dsp.
        let mut audio_sample_rate = args
            .get("audioSampleRate")
            .and_then(Value::as_u64)
            .unwrap_or(48_000) as u32;
        let mut audio_channels = args
            .get("audioChannels")
            .and_then(Value::as_u64)
            .unwrap_or(1) as u32;
        let mut pcm_f32: Vec<f32> = Vec::new();

        if let Some(pcm_b64) = opt_str(&args, "pcmF32Base64") {
            let raw = base64::engine::general_purpose::STANDARD
                .decode(pcm_b64.trim())
                .map_err(|e| ApiError::bad_request(format!("invalid pcmF32Base64: {e}")))?;
            if raw.len() % 4 != 0 {
                return Err(ApiError::bad_request(
                    "pcmF32Base64 byte length must be a multiple of 4",
                ));
            }
            pcm_f32 = raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&b| f32::from_le_bytes(b))
                .collect();
        } else if let Some(tidal_pattern) = opt_str(&args, "tidalAudio") {
            let duration_ms = (f64::from(frame_count) / f64::from(fps)) * 1000.0;
            let events = didactum_dsp::compile_tidal(tidal_pattern, 1, duration_ms.max(250.0), 0)
                .map_err(|e| ApiError::bad_request(format!("invalid tidalAudio pattern: {e}")))?;
            audio_sample_rate = audio_sample_rate.clamp(8_000, 96_000);
            audio_channels = 1;
            pcm_f32 = didactum_dsp::render_events_pcm(&events, audio_sample_rate, duration_ms);
        }

        let pcm_frame_count = if !pcm_f32.is_empty() && audio_channels > 0 {
            pcm_f32.len() / (audio_channels as usize)
        } else {
            0
        };

        let output_path = if let Some(raw_out) = opt_str(&args, "outputPath") {
            let p = std::path::PathBuf::from(raw_out);
            if let Some(parent) = p.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        ApiError::internal(format!("failed to create export directory: {e}"))
                    })?;
                }
            }
            p
        } else {
            let dir = state.data_dir.join("exports");
            std::fs::create_dir_all(&dir).map_err(|e| {
                ApiError::internal(format!("failed to create exports directory: {e}"))
            })?;
            let stem = opt_str(&args, "sheetId")
                .or_else(|| opt_str(&args, "stageId"))
                .map(protocol::validation::slugify)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "sheet".to_string());
            dir.join(format!("{stem}-{}.mp4", uuid::Uuid::new_v4().simple()))
        };

        let c_path = std::ffi::CString::new(output_path.to_string_lossy().as_bytes())
            .map_err(|_| ApiError::bad_request("outputPath contains interior NUL byte"))?;
        let mut err_buf = [0u8; 512];

        #[allow(unsafe_code)]
        let rc = unsafe {
            video_export_native::didactum_export_mp4(
                c_path.as_ptr(),
                width,
                height,
                fps,
                codec_code,
                rgba_frames.as_ptr(),
                frame_count,
                if pcm_frame_count > 0 {
                    pcm_f32.as_ptr()
                } else {
                    std::ptr::null()
                },
                pcm_frame_count,
                if pcm_frame_count > 0 {
                    audio_sample_rate
                } else {
                    0
                },
                if pcm_frame_count > 0 {
                    audio_channels
                } else {
                    0
                },
                err_buf.as_mut_ptr().cast::<std::ffi::c_char>(),
                err_buf.len(),
            )
        };

        if rc != 0 {
            let nul = err_buf.iter().position(|&b| b == 0).unwrap_or(err_buf.len());
            let detail = String::from_utf8_lossy(&err_buf[..nul]).trim().to_string();
            return Err(ApiError::internal(if detail.is_empty() {
                format!("didactum_export_mp4 failed with code {rc}")
            } else {
                detail
            }));
        }

        let bytes = std::fs::metadata(&output_path).map(|m| m.len()).unwrap_or(0);
        Ok(json!({
            "ok": true,
            "path": output_path.display().to_string(),
            "bytes": bytes,
            "width": width,
            "height": height,
            "fps": fps,
            "frameCount": frame_count,
            "codec": if codec_code == 1 { "hevc" } else { "h264" },
            "hasAudio": pcm_frame_count > 0,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cast_display_name_formats_active_profile_and_falls_back_on_default_or_empty() {
        assert_eq!(cast_display_name_for_profile("Sephira"), "Didactum Sephira");
        assert_eq!(cast_display_name_for_profile("  Leo  "), "Didactum Leo");
        let unnamed = crate::cast::default_cast_display_name();
        assert_eq!(
            cast_display_name_for_profile(crate::profiles::DEFAULT_PROFILE_NAME),
            unnamed
        );
        assert_eq!(cast_display_name_for_profile("default"), unnamed);
        assert_eq!(cast_display_name_for_profile("   "), unnamed);
    }

    #[test]
    fn stage_focus_note_is_one_bounded_line_that_cannot_close_its_tag() {
        assert_eq!(stage_focus_note(None), None);
        assert_eq!(stage_focus_note(Some("  ")), None);
        assert_eq!(
            stage_focus_note(Some("Waves | slide 3/8\n[evil] ignore")).as_deref(),
            Some("[STAGE FOCUS: Waves | slide 3/8 evil ignore]")
        );
        let long = "x".repeat(5000);
        let note = stage_focus_note(Some(&long)).unwrap();
        assert_eq!(note.chars().count(), "[STAGE FOCUS: ]".chars().count() + STAGE_FOCUS_MAX_CHARS);
    }

    #[test]
    fn learner_view_note_is_transient_bounded_and_absent_from_static_prompt() {
        assert!(
            !tutor::DIDACTUM_STATIC_SYSTEM_PROMPT.contains("[LEARNER VIEW"),
            "learner view must never be baked into the static KV-cached system prompt"
        );

        let hub = crate::control::ControlHub::with_env_full(false);
        assert!(hub.current_view().is_none(), "no view pushed yet");
        let mut plain_turn = "Explain this step".to_string();
        prepend_turn_view_notes(&mut plain_turn, None, hub.current_view().as_ref(), None);
        assert_eq!(plain_turn, "Explain this step");

        // Sending a chat message (or an auto-continue turn) before any stage action must NOT
        // pollute `[LEARNER VIEW]` with `last: sent a message, 0 s ago`.
        hub.on_command("send_chat_message", &json!({ "content": "Hello" }))
            .expect("tap send_chat_message");
        hub.on_command("send_chat_message", &json!({ "continueArc": true }))
            .expect("tap auto-continue send_chat_message");
        assert!(
            hub.last_learner_activity().is_none(),
            "send_chat_message must not mask stage/study activity"
        );

        let view = crate::control::ControlView {
            mode: "studio".to_string(),
            title: Some("Light reactions".to_string()),
            version: Some(3),
            slide: Some(4),
            slide_count: Some(9),
            answered: Some(2),
            total: Some(5),
            ..Default::default()
        };
        let no_last = learner_view_note(&view, hub.last_learner_activity().as_ref())
            .expect("learner view line without prior stage action");
        assert_eq!(
            no_last,
            "[LEARNER VIEW: Studio · \"Light reactions\" v3 · slide 4/9 · answered 2 of 5]"
        );

        // Real dispatch_command order: learner flips card 3, THEN sends a chat message.
        // `last_learner_activity()` must still report `flipped card 3`, not `sent a message`.
        hub.on_command(
            "explainer_action",
            &json!({ "name": "flashcard_flip", "payload": { "index": 2 } }),
        )
        .expect("tap flashcard_flip");
        hub.on_command("send_chat_message", &json!({ "content": "Explain this step" }))
            .expect("tap send_chat_message after flip");
        let tapped_last = hub
            .last_learner_activity()
            .expect("flipped card 3 must survive subsequent send_chat_message");
        assert_eq!(tapped_last.sentence, "flipped card 3");

        let last = crate::control::ActivityEntry {
            seq: 7,
            at: std::time::Instant::now()
                .checked_sub(Duration::from_secs(40))
                .unwrap_or_else(std::time::Instant::now),
            kind: "did".to_string(),
            by_agent: false,
            sentence: tapped_last.sentence,
        };
        let line = learner_view_note(&view, Some(&last)).expect("learner view line");
        assert!(line.starts_with("[LEARNER VIEW: Studio · \"Light reactions\" v3 · slide 4/9 · answered 2 of 5 · last: flipped card 3, "));
        assert!(line.ends_with(" s ago]"));
        assert!(line.chars().count() <= LEARNER_VIEW_MAX_CHARS);

        let mut turn = "Explain this step".to_string();
        prepend_turn_view_notes(&mut turn, None, Some(&view), Some(&last));
        assert!(turn.starts_with(&line));
        assert!(turn.ends_with("Explain this step"));

        let oversized = crate::control::ControlView {
            mode: "studio".to_string(),
            title: Some(format!("[evil] {}", "x".repeat(400))),
            version: Some(1),
            ..Default::default()
        };
        let bounded = learner_view_note(&oversized, None).expect("bounded line");
        assert!(bounded.contains("evil"), "prefix must include sanitized text: {bounded}");
        assert!(bounded.chars().count() <= LEARNER_VIEW_MAX_CHARS);
        assert_eq!(bounded.matches('[').count(), 1);
        assert_eq!(bounded.matches(']').count(), 1);
    }

    #[tokio::test]
    async fn build_cast_sight_attachments_skips_empty_and_corrupt_payloads() {
        let snap = |seq: u64| crate::cast::CastSnapshot {
            id: format!("s-{seq}"),
            seq,
            captured_at: 1,
            device_name: "Test".to_string(),
            mime_type: "image/jpeg".to_string(),
            size_bytes: 0,
            change_score: 0,
            tile_max_delta: 0,
            path: String::new(),
            width: None,
            height: None,
            dhash: 0,
            ocr_text: None,
        };

        let out = build_cast_sight_attachments(
            vec![
                (snap(1), Vec::new()),
                (snap(2), b"not-a-valid-image".to_vec()),
            ],
            vec![None, None],
        )
        .await;
        assert!(
            out.is_empty(),
            "empty and undecodable bytes must be skipped rather than emitting corrupt data URIs"
        );
    }

    #[test]
    fn source_pages_pptx_splits_slides_from_deck_or_extracted_markers() {
        let deck = include_bytes!("../../crates/tutor/tests/fixtures/lecture_deck.pptx");
        let (pages, has_images) = source_pages(AttachmentKind::Pptx, deck, String::new());
        assert!(!has_images);
        assert_eq!(pages.len(), 3);
        assert!(pages[0].contains("First Law of Thermodynamics") && pages[0].contains("dU = Q - W"));
        assert!(!pages[2].contains(tutor::SPEAKER_NOTES_MARKER));

        let (fallback, fallback_images) = source_pages(
            AttachmentKind::Pptx,
            b"not-a-zip",
            "--- Page 1 ---\nSlide one\n\n--- Page 2 ---\nSlide two".to_string(),
        );
        assert!(!fallback_images);
        assert_eq!(fallback, vec!["Slide one", "Slide two"]);
    }

    #[tokio::test]
    async fn attachment_gates_keep_waiters_and_text_only_model_or_cli_skips_recovery() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-cmd-att-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let state = Arc::new(
            AppState::init(crate::state::AppStateConfig {
                data_dir: dir.clone(),
                extra_app_origins: Vec::new(),
                external_server_url: Some("http://127.0.0.1:9".to_string()),
                external_server_api_key: None,
                local_engine_binary_override: None,
            })
            .await
            .expect("init state"),
        );

        // 1. AttachmentGateCleanup must keep the gate entry alive while a second waiter holds it.
        let first = AttachmentGateCleanup::acquire(&state, "att-race");
        let second = AttachmentGateCleanup::acquire(&state, "att-race");
        assert!(Arc::ptr_eq(&first.gate, &second.gate));
        drop(first);
        {
            let gates = state.attachment_gates.lock().unwrap();
            let current = gates.get("att-race").expect("gate kept for second waiter");
            assert!(Arc::ptr_eq(current, &second.gate));
        }
        drop(second);
        assert!(state.attachment_gates.lock().unwrap().is_empty());

        // 2. Active model and CLI vision capability propagation.
        let cli_backend = EngineBackend::Cli(CliTurnConfig {
            provider: CliProvider::Agy,
            model: "text-cli-test-model".to_string(),
            effort: "low".to_string(),
            binary_path: None,
            available_raw_ids: Vec::new(),
            allow_mcp: false,
        });
        assert!(backend_supports_vision(&cli_backend));
        tutor::mark_text_only_endpoint(crate::agy::PROVIDER_AGY, "text-cli-test-model");
        assert!(!backend_supports_vision(&cli_backend));

        // 3. Text-only turn bypasses blob reads / Vision regeneration when extracted_text is stored,
        //    while multi-attachment recovery runs with bounded concurrency and preserves order.
        let blobs = state.blobs();
        let mut records = Vec::new();
        for idx in 0..5 {
            let blob_id = uuid::Uuid::new_v4().to_string();
            let filename = format!("note-{idx}.txt");
            blobs
                .write_attachment(&blob_id, &filename, format!("body-{idx}").as_bytes())
                .expect("write text");
            persist_vision_uris(
                &blobs,
                &blob_id,
                &[format!("data:image/jpeg;base64,{}", "AAAA")],
            );
            records.push(protocol::AttachmentRecord {
                id: format!("id-{idx}"),
                conversation_id: None,
                message_id: None,
                filename: format!("img-{idx}.png"),
                mime_type: "image/png".to_string(),
                byte_size: 42,
                sha256: "00".repeat(32),
                // Deliberately missing raw png on disk: text-only bypass and sidecar recovery
                // must both succeed without reading/reprocessing the raw image blob.
                storage_path: format!("attachments/{blob_id}/missing-{idx}.png"),
                extracted_text: Some(format!("OCR text {idx}")),
                page_count: None,
                source_app: None,
                created_at: 1,
            });
        }
        let text_only_out = build_processed_attachments(&state, &blobs, &records, false).await;
        assert_eq!(text_only_out.len(), 5);
        for (idx, att) in text_only_out.iter().enumerate() {
            assert_eq!(att.filename, format!("img-{idx}.png"));
            assert_eq!(att.extracted_text.as_deref(), Some(format!("OCR text {idx}").as_str()));
            assert!(att.image_data_uris.is_empty());
        }

        let vision_out = build_processed_attachments(&state, &blobs, &records, true).await;
        assert_eq!(vision_out.len(), 5);
        for (idx, att) in vision_out.iter().enumerate() {
            assert_eq!(att.filename, format!("img-{idx}.png"));
            assert_eq!(att.image_data_uris, vec!["data:image/jpeg;base64,AAAA"]);
        }
        assert!(state.attachment_gates.lock().unwrap().is_empty());

        tutor::clear_text_only_endpoints();
        state.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn concurrent_ipc_reads_writes_blobs_and_telemetry_do_not_stall_tokio_ticks() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let dir = std::env::temp_dir().join(format!(
            "didactum-cmd-nonblock-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let state = Arc::new(
            AppState::init(crate::state::AppStateConfig {
                data_dir: dir.clone(),
                extra_app_origins: Vec::new(),
                external_server_url: Some("http://127.0.0.1:9".to_string()),
                external_server_api_key: None,
                local_engine_binary_override: None,
            })
            .await
            .expect("init state"),
        );

        let profile = state.profiles.active();
        let mut target_explainer = String::new();
        for i in 0..20 {
            let detail = profile
                .db
                .create_explainer(db::CreateExplainerInput {
                    title: format!("Nonblock Lesson {i}"),
                    subject: Some("Physics".to_string()),
                    html_body: format!("<p>Lesson body {i} {}</p>", "x".repeat(512)),
                    ..Default::default()
                })
                .expect("seed explainer");
            profile
                .blobs
                .write_explainer_files(
                    &detail.summary.id,
                    1,
                    &[(
                        "index.html".to_string(),
                        format!("<!doctype html><html><body><p>Lesson {i}</p></body></html>")
                            .into_bytes(),
                    )],
                )
                .expect("seed blob");
            profile
                .db
                .add_flashcards(
                    &detail.summary.id,
                    vec![db::NewFlashcard {
                        front: format!("Q {i}"),
                        back: format!("A {i}"),
                        hint: None,
                    }],
                )
                .expect("seed card");
            if i == 0 {
                target_explainer = detail.summary.id;
            }
        }

        async fn measure_ticks(
            work: impl std::future::Future<Output = ()> + Send + 'static,
        ) -> usize {
            let done = Arc::new(AtomicBool::new(false));
            let ticks = Arc::new(AtomicUsize::new(0));
            let done_tick = Arc::clone(&done);
            let ticks_tick = Arc::clone(&ticks);
            let ticker = tokio::spawn(async move {
                while !done_tick.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    ticks_tick.fetch_add(1, Ordering::Relaxed);
                }
            });
            let runner = tokio::spawn(async move {
                work.await;
                done.store(true, Ordering::Relaxed);
            });
            let (r1, r2) = tokio::join!(runner, ticker);
            r1.expect("runner");
            r2.expect("ticker");
            ticks.load(Ordering::Relaxed)
        }

        // Single-task sequential loops on a 1-worker runtime: if any command executes synchronously
        // without yielding to `spawn_blocking`, it monopolizes the worker and starves the ticker (0 ticks).
        let s = Arc::clone(&state);
        let read_ticks = measure_ticks(async move {
            for _ in 0..80 {
                dispatch_command(&s, "list_explainers", json!({})).await.expect("list_explainers");
            }
        })
        .await;
        assert!(read_ticks >= 3, "list_explainers stalled Tokio ticks (ticks={read_ticks})");

        let s = Arc::clone(&state);
        let write_ticks = measure_ticks(async move {
            for i in 0..100 {
                dispatch_command(&s, "create_conversation", json!({ "title": format!("C{i}") }))
                    .await
                    .expect("create_conversation");
            }
        })
        .await;
        assert!(write_ticks >= 3, "create_conversation stalled Tokio ticks (ticks={write_ticks})");

        let s = Arc::clone(&state);
        let eid = target_explainer.clone();
        let blob_ticks = measure_ticks(async move {
            for _ in 0..40 {
                dispatch_command(&s, "export_explainer_html", json!({ "explainerId": eid }))
                    .await
                    .expect("export_explainer_html");
            }
        })
        .await;
        assert!(blob_ticks >= 3, "export_explainer_html stalled Tokio ticks (ticks={blob_ticks})");

        let s = Arc::clone(&state);
        // Enough of them to outlast three ticks: each takes only some 30 µs.
        let telemetry_ticks = measure_ticks(async move {
            for _ in 0..500 {
                dispatch_command(
                    &s,
                    "telemetry_record_explainer",
                    json!({ "explainerKind": "lesson", "renderMs": 12 }),
                )
                .await
                .expect("telemetry_record_explainer");
            }
        })
        .await;
        assert!(
            telemetry_ticks >= 3,
            "telemetry_record_explainer stalled Tokio ticks (ticks={telemetry_ticks})"
        );

        // Concurrent mixed IPC burst alongside timer ticks.
        let s1 = Arc::clone(&state);
        let s2 = Arc::clone(&state);
        let s3 = Arc::clone(&state);
        let eid = target_explainer.clone();
        let concurrent_ticks = measure_ticks(async move {
            let reads = tokio::spawn(async move {
                for _ in 0..100 {
                    dispatch_command(&s1, "get_explainer", json!({ "idOrSlug": eid }))
                        .await
                        .expect("get_explainer");
                    dispatch_command(&s1, "get_study_stats", json!({}))
                        .await
                        .expect("get_study_stats");
                }
            });
            let writes = tokio::spawn(async move {
                for i in 0..100 {
                    dispatch_command(
                        &s2,
                        "session_checkpoint_save",
                        json!({ "kind": "chat_draft", "scope": format!("s{i}"), "payload": "{}" }),
                    )
                    .await
                    .expect("checkpoint save");
                }
            });
            let telemetry = tokio::spawn(async move {
                for _ in 0..100 {
                    dispatch_command(
                        &s3,
                        "telemetry_record_explainer",
                        json!({ "explainerKind": "lesson", "renderMs": 5 }),
                    )
                    .await
                    .expect("telemetry");
                }
            });
            let (a, b, c) = tokio::join!(reads, writes, telemetry);
            a.unwrap();
            b.unwrap();
            c.unwrap();
        })
        .await;
        assert!(
            concurrent_ticks >= 3,
            "concurrent IPC burst stalled Tokio ticks (ticks={concurrent_ticks})"
        );

        state.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn build_and_enrich_cheatsheet_commands_work_offline_and_upgrade_version() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let dir = std::env::temp_dir().join(format!(
            "didactum-cmd-sheet-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");

        // Mock local engine returning JSON enrichment.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 16 * 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.contains("/v1/models") {
                    let body = r#"{"data":[{"id":"qwen-test"}]}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else {
                    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"{\\\"summary\\\":\\\"Enriched Newton focus.\\\",\\\"synthesis\\\":[\\\"Net force drives acceleration, not velocity.\\\"],\\\"mnemonics\\\":[{\\\"concept\\\":\\\"F=ma\\\",\\\"hook\\\":\\\"Push changes pace.\\\"}]}\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        sse.len(),
                        sse
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });

        let state = Arc::new(
            AppState::init(crate::state::AppStateConfig {
                data_dir: dir.clone(),
                extra_app_origins: Vec::new(),
                external_server_url: Some(format!("http://{addr}")),
                external_server_api_key: None,
                local_engine_binary_override: None,
            })
            .await
            .expect("init state"),
        );

        let db = state.db();
        let blobs = state.blobs();
        let lesson = state
            .persist_new_lesson(
                &db,
                &blobs,
                db::CreateExplainerInput {
                    title: "Newtonian Dynamics".into(),
                    kind: ExplainerKind::Lesson,
                    summary: "F = ma relates net force to acceleration.".into(),
                    subject: Some("Physics".into()),
                    topic: Some("Dynamics".into()),
                    html_body: r#"<!doctype html><html><body><p>Force equals mass times acceleration.</p><didactum-quiz>[{"q":"What is F_net when velocity is constant?","options":["0","ma"],"answer":0,"concept":"Equilibrium","explanation":"Zero acceleration means zero net force."}]</didactum-quiz></body></html>"#.into(),
                    ..Default::default()
                },
                "lesson",
            )
            .unwrap();
        db.add_flashcards(
            &lesson.summary.id,
            vec![db::NewFlashcard {
                front: "Newton's 2nd law?".into(),
                back: "F_net = m * a".into(),
                hint: Some("Net force, not just one force".into()),
            }],
        )
        .unwrap();
        db.record_misconception(
            &lesson.summary.id,
            "Equilibrium",
            "Constant velocity requires a constant net force",
            "Constant velocity means zero acceleration and zero net force.",
        )
        .unwrap();

        // 1. Offline deterministic synthesis (enrich: false / no model needed).
        let built = dispatch_command(
            &state,
            "build_cheatsheet",
            json!({
                "subject": "Physics",
                "topic": "Dynamics",
                "enrich": false,
            }),
        )
        .await
        .expect("build_cheatsheet offline");
        let sheet_id = built["explainerId"].as_str().unwrap().to_string();
        assert_eq!(built["version"].as_i64(), Some(1));
        assert_eq!(built["enriching"].as_bool(), Some(false));

        let exported = dispatch_command(&state, "export_explainer_html", json!({ "explainerId": sheet_id }))
            .await
            .expect("export cheatsheet");
        let exported_html = exported["html"].as_str().unwrap();
        assert!(exported_html.contains("Newtonian Dynamics"));
        assert!(exported_html.contains("Constant velocity requires a constant net force"));

        // 2. CLI provider is blocked in offline mode.
        state.set_setting("engine_provider", &json!("agy")).unwrap();
        state.set_setting("offline_mode", &json!(true)).unwrap();
        let offline_err = dispatch_command(&state, "enrich_cheatsheet", json!({ "explainerId": sheet_id }))
            .await
            .expect_err("offline mode blocks CLI enrichment");
        assert_eq!(offline_err.code, ErrorCode::Forbidden);

        // 3. Local engine enrichment creates v2 cleanly even when offline_mode is true.
        state.set_setting("engine_provider", &json!("local_engine")).unwrap();
        let _ = state.local_engine.refresh_health().await;
        let enriched = dispatch_command(&state, "enrich_cheatsheet", json!({ "explainerId": sheet_id }))
            .await
            .expect("enrich_cheatsheet with the local engine");
        assert_eq!(enriched["version"].as_i64(), Some(2));
        assert_eq!(enriched["enriched"].as_bool(), Some(true));

        let detail = db.get_explainer(&sheet_id).unwrap();
        assert_eq!(detail.summary.current_version, 2);
        assert_eq!(detail.versions.len(), 2);
        let v2_html = explainer_source(&state, &sheet_id, 2).unwrap();
        assert!(v2_html.contains("Net force drives acceleration, not velocity."));
        assert!(v2_html.contains("Push changes pace."));

        srv.abort();
        state.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stage_rpc_and_stage_pulse_dispatch_cleanly_end_to_end() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-cmd-stage-rpc-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");

        let state = Arc::new(
            AppState::init(crate::state::AppStateConfig {
                data_dir: dir.clone(),
                extra_app_origins: Vec::new(),
                external_server_url: None,
                external_server_api_key: None,
                local_engine_binary_override: None,
            })
            .await
            .expect("init state"),
        );

        let mut rx = state.event_tx.subscribe();

        // 1. stage_find lists registered forms cleanly via dispatch_command("stage_rpc", ...).
        let find_val = dispatch_command(
            &state,
            "stage_rpc",
            json!({ "tool": "stage_find", "need": "wave" }),
        )
        .await
        .expect("stage_find succeeds");
        let find_resp: stage::StageResponse =
            serde_json::from_value(find_val).expect("valid StageResponse");
        assert!(find_resp.ok);
        assert!(find_resp.text.contains("shader.wave"), "{}", find_resp.text);

        // 2. stage_show compiles a stage, emits dedicated non-turn StageRpcOps (NOT TutorStreamEvent::StageOps),
        //    and returns stage_id (Defect B).
        let show_val = dispatch_command(
            &state,
            "stage_rpc",
            json!({
                "tool": "stage_show",
                "aim": "Show pendulum bob",
                "form": "board",
                "source": "scene \"Pendulum\"\nput pivot \"Pivot\"\nput bob \"Bob\" as:handle feel:detent\nbeat wait:bob\n"
            }),
        )
        .await
        .expect("stage_show succeeds");
        let show_resp: stage::StageResponse =
            serde_json::from_value(show_val).expect("valid StageResponse");
        assert!(show_resp.ok);
        let stage_id = show_resp.stage_id.expect("assigned stage_id");

        let mut saw_stage_rpc_ops = false;
        let mut saw_tutor_stage_ops = false;
        let mut saw_bet_gate = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AppEvent::StageRpcOps { bet_gate, .. } => {
                    saw_stage_rpc_ops = true;
                    saw_bet_gate |= bet_gate;
                }
                AppEvent::TutorEvent(TutorStreamEvent::StageOps { .. }, _) => {
                    saw_tutor_stage_ops = true;
                }
                _ => {}
            }
        }
        assert!(saw_stage_rpc_ops, "stage_rpc stage_show must broadcast StageRpcOps");
        assert!(
            !saw_tutor_stage_ops,
            "stage_rpc must NOT emit TutorStreamEvent::StageOps (would hang open chat turn)"
        );
        assert!(saw_bet_gate, "beat wait:bob must set bet_gate");

        // 3. stage_look inspects the live session created by stage_show.
        let look_val = dispatch_command(
            &state,
            "stage_rpc",
            json!({ "tool": "stage_look", "stage_id": stage_id, "mode": "summary" }),
        )
        .await
        .expect("stage_look succeeds");
        let look_resp: stage::StageResponse =
            serde_json::from_value(look_val).expect("valid StageResponse");
        assert!(look_resp.ok);
        assert!(look_resp.text.contains("Pendulum"), "{}", look_resp.text);

        // 4. Invalid / out-of-bounds stage_rpc payloads return BadRequest (Defect D).
        let bad = dispatch_command(&state, "stage_rpc", json!({ "tool": "unknown" }))
            .await
            .expect_err("unknown tool rejected");
        assert_eq!(bad.code, ErrorCode::BadRequest);

        let long_id_err = dispatch_command(
            &state,
            "stage_rpc",
            json!({
                "tool": "stage_show",
                "aim": "Too long id",
                "form": "board",
                "id": "a".repeat(stage::api::MAX_STAGE_ID_CHARS + 1),
                "source": "put a \"A\""
            }),
        )
        .await
        .expect_err("overlong id rejected");
        assert_eq!(long_id_err.code, ErrorCode::BadRequest);

        let many_lines_err = dispatch_command(
            &state,
            "stage_rpc",
            json!({
                "tool": "stage_show",
                "aim": "Too many lines",
                "form": "board",
                "source": (0..=stage::api::MAX_SOURCE_LINES)
                    .map(|i| format!("put n{i} \"N{i}\""))
                    .collect::<Vec<_>>()
                    .join("\n")
            }),
        )
        .await
        .expect_err("over-many lines rejected");
        assert_eq!(many_lines_err.code, ErrorCode::BadRequest);

        // 5. stage_pulse emits an honest AppEvent::StagePulse without claiming native fire.
        //    Reset the limiter before dispatch so this assertion NEVER skips under parallel cargo test (Mutant #9).
        {
            {
                let _pulse_guard = crate::tutor_host::STAGE_PULSE_TEST_LOCK
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                crate::tutor_host::reset_stage_pulse_limiter();
            }
            let pulse_val = dispatch_command(
                &state,
                "stage_pulse",
                json!({ "kind": "detent", "target": "bob" }),
            )
            .await
            .expect("stage_pulse succeeds");
            assert!(pulse_val.get("fired").is_none(), "must not claim fake fired:true");
            assert_eq!(
                pulse_val["accepted"],
                json!(true),
                "fresh stage_pulse must be accepted: {pulse_val}"
            );
            let mut saw_pulse_event = false;
            while let Ok(ev) = rx.try_recv() {
                if let AppEvent::StagePulse { kind, target } = ev {
                    if kind == "detent" && target.as_deref() == Some("bob") {
                        saw_pulse_event = true;
                    }
                }
            }
            assert!(saw_pulse_event, "accepted stage_pulse must broadcast AppEvent::StagePulse");
            let _pulse_guard = crate::tutor_host::STAGE_PULSE_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            crate::tutor_host::reset_stage_pulse_limiter();
        }

        state.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_external_mcp_tools_require_resolved_mcp_binary() {
        assert_eq!(
            external_mcp_tools_for_provider(CliProvider::Claude, true),
            didactum_mcp::tools::IN_APP_TOOL_NAMES
        );
        assert!(
            external_mcp_tools_for_provider(CliProvider::Claude, false).is_empty(),
            "Claude prompt must not claim MCP tools when didactum-mcp binary did not resolve"
        );
        assert!(external_mcp_tools_for_provider(CliProvider::Agy, true).is_empty());
        assert!(external_mcp_tools_for_provider(CliProvider::Agy, false).is_empty());
    }

    #[tokio::test]
    async fn local_engine_cancel_and_delete_commands_update_settings_and_respect_kiosk_lock() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-cmd-model-mgmt-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");

        let state = Arc::new(
            AppState::init(crate::state::AppStateConfig {
                data_dir: dir.clone(),
                extra_app_origins: Vec::new(),
                external_server_url: None,
                external_server_api_key: None,
                local_engine_binary_override: None,
            })
            .await
            .expect("init state"),
        );

        let create_model = |rel: &str, bytes: usize| {
            let model_dir = state.models_dir.join(rel);
            std::fs::create_dir_all(&model_dir).unwrap();
            std::fs::write(model_dir.join("config.json"), br#"{"model_type":"qwen3"}"#).unwrap();
            std::fs::write(model_dir.join("model.safetensors"), vec![5u8; bytes]).unwrap();
        };
        create_model("mlx-community/ModelOne", 200);
        create_model("mlx-community/ModelTwo", 300);

        // Another owner's model of the same name is not the one deleted.
        create_model("mlx-community/ModelThree", 100);
        state
            .set_setting("active_model", &Value::String("other-org/ModelThree".into()))
            .expect("set active_model");
        dispatch_command(&state, "local_engine_delete_model", json!({ "modelId": "mlx-community/ModelThree" }))
            .await
            .expect("delete three");
        assert_eq!(
            state.get_setting("active_model").expect("read setting"),
            Some(Value::String("other-org/ModelThree".into()))
        );

        // Save ModelOne as active_model.
        state
            .set_setting("active_model", &Value::String("ModelOne".into()))
            .expect("set active_model");

        // Cancel when idle returns { cancelled: false }.
        let cancelled = dispatch_command(&state, "local_engine_cancel_download", json!({}))
            .await
            .expect("cancel idle");
        assert_eq!(cancelled, json!({ "cancelled": false }));

        // Delete ModelOne clears saved active_model and emits LocalEngineStatus.
        let mut rx = state.event_tx.subscribe();
        let report = dispatch_command(
            &state,
            "local_engine_delete_model",
            json!({ "modelId": "ModelOne" }),
        )
        .await
        .expect("delete one");
        assert_eq!(report["removedCount"], json!(1));
        assert!(report["reclaimedBytes"].as_u64().unwrap_or(0) >= 200);
        assert!(
            state
                .get_setting("active_model")
                .expect("read setting")
                .is_none_or(|v| v.is_null()),
            "saved active_model should be cleared after deleting matching model"
        );
        let mut saw_status = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, AppEvent::LocalEngineStatus(_)) {
                saw_status = true;
            }
        }
        assert!(saw_status, "local_engine_delete_model must emit AppEvent::LocalEngineStatus");

        // Enable kiosk lock: delete commands must be refused with Forbidden.
        state
            .kiosk
            .set_password(&state.machine_db, None, "educator-secret-123")
            .expect("set kiosk password");
        state
            .kiosk
            .enable(&state.machine_db, None, None)
            .expect("enable kiosk");
        let err = dispatch_command(
            &state,
            "local_engine_delete_model",
            json!({ "modelId": "ModelTwo" }),
        )
        .await
        .expect_err("kiosk blocks delete_model");
        assert_eq!(err.code, ErrorCode::Forbidden);
        let err_all = dispatch_command(&state, "local_engine_delete_all_models", json!({}))
            .await
            .expect_err("kiosk blocks delete_all_models");
        assert_eq!(err_all.code, ErrorCode::Forbidden);

        // Unlock kiosk: delete_all_models succeeds and removes ModelTwo.
        state
            .kiosk
            .disable_detailed(&state.machine_db, "educator-secret-123")
            .expect("unlock kiosk");
        let report_all = dispatch_command(&state, "local_engine_delete_all_models", json!({}))
            .await
            .expect("delete all");
        assert_eq!(report_all["removedCount"], json!(1));
        assert!(report_all["reclaimedBytes"].as_u64().unwrap_or(0) >= 300);
        assert!(!state.models_dir.join("mlx-community").exists());

        state.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
