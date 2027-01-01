//! Learner profiles: several learners sharing one (possibly kiosked) Mac.
//!
//! Layout under the data directory:
//! - `machine.db`                       machine-wide settings: Kiosk Mode, the local engine, updates
//! - `profiles.json`                    the registry (`ProfilesState`)
//! - `profiles/<id>/didactum.db`        one learner's knowledge base
//! - `profiles/<id>/blobs/`             that learner's explainers and attachments
//!
//! Kiosk Mode lives only in `machine.db`, so no profile operation can reset or bypass it.

use protocol::clock::now_millis;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use content::BlobStore;
use db::DidactumDb;
use protocol::{ApiError, ProfileSummary, ProfilesState};

use crate::state::content_error_to_api;

pub const DEFAULT_PROFILE_ID: &str = "default";
pub const DEFAULT_PROFILE_NAME: &str = "Learner 1";
pub const DEFAULT_PROFILE_COLOR: &str = "#4f46e5";
const MAX_NAME_CHARS: usize = 40;
const REGISTRY_FILE: &str = "profiles.json";
const MACHINE_DB_FILE: &str = "machine.db";
const PROFILE_DB_FILE: &str = "didactum.db";
const PROFILE_BLOBS_DIR: &str = "blobs";

/// Settings that belong to one learner. Every other setting is machine-wide.
pub const PROFILE_SETTINGS: &[&str] = &["theme", "skin", "learner_profile", "implicit_calibration", "custom_instructions"];

/// Settings a single-learner install kept in its one database that are machine-wide now.
const MACHINE_SETTINGS: &[&str] = &[
    "kiosk_password_hash",
    "kiosk_recovery_hash",
    "kiosk_failed_attempts",
    "kiosk_locked_until_ms",
    "kiosk_auto_enter",
    "kiosk_allow_airdrop",
    "offline_mode",
    "active_model",
    "onboarding_completed",
    "update_url",
    crate::updater::CHANNEL_KEY,
    crate::updater::SEQ_HIGHWATER_KEY,
    crate::updater::CHANNEL_SWITCHING_KEY,
    "telemetry_enabled",
    crate::telemetry::SETTING_INSTALL_ID,
    crate::telemetry::SETTING_LAST_HW_TS,
    crate::telemetry::SETTING_LAST_HW_SIG,
    "thinking_enabled",
    "engine_provider",
    "agy_model",
    "agy_effort",
    "claude_model",
    "claude_effort",
];

pub fn is_profile_setting(key: &str) -> bool {
    PROFILE_SETTINGS.contains(&key)
}

/// The learner whose data the app is showing: their database and their files.
#[derive(Debug, Clone)]
pub struct ActiveProfile {
    pub id: String,
    pub db: DidactumDb,
    pub blobs: Arc<BlobStore>,
}

#[derive(Debug)]
pub struct ProfileManager {
    data_dir: PathBuf,
    registry: Mutex<ProfilesState>,
    active: RwLock<ActiveProfile>,
}

fn io_err(what: &str, path: &Path, e: std::io::Error) -> ApiError {
    ApiError::internal(format!("{what} {}: {e}", path.display()))
}

/// Ids name directories, so only our own shapes are accepted: `default` or a UUID.
fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn normalize_name(name: &str) -> Result<String, ApiError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("A learner needs a name."));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(ApiError::bad_request(format!(
            "A learner's name can be at most {MAX_NAME_CHARS} characters."
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(ApiError::bad_request("A learner's name cannot contain control characters."));
    }
    Ok(name.to_string())
}

pub fn normalize_color(color: &str) -> Result<String, ApiError> {
    let color = color.trim();
    let ok = color.len() == 7
        && color.starts_with('#')
        && color[1..].bytes().all(|b| b.is_ascii_hexdigit());
    if !ok {
        return Err(ApiError::bad_request("color must look like #4f46e5"));
    }
    Ok(color.to_ascii_lowercase())
}

/// Opens the machine-wide database, moving a single-learner install into the `default`
/// profile first if this is the first launch with profiles.
pub fn open_machine_db(data_dir: &Path) -> Result<DidactumDb, ApiError> {
    let machine = DidactumDb::open(&data_dir.join(MACHINE_DB_FILE))?;
    if !data_dir.join(REGISTRY_FILE).exists() {
        migrate_single_learner(data_dir, &machine)?;
    }
    Ok(machine)
}

/// Every step is idempotent and `profiles.json` is written last, so an interrupted migration
/// simply runs again at the next launch.
fn migrate_single_learner(data_dir: &Path, machine: &DidactumDb) -> Result<(), ApiError> {
    let default_dir = data_dir.join("profiles").join(DEFAULT_PROFILE_ID);
    std::fs::create_dir_all(&default_dir)
        .map_err(|e| io_err("failed to create", &default_dir, e))?;

    let legacy_db = data_dir.join(PROFILE_DB_FILE);
    let profile_db = default_dir.join(PROFILE_DB_FILE);
    if legacy_db.exists() && !profile_db.exists() {
        // The WAL holds committed rows not yet checkpointed: it moves with its database.
        for suffix in ["-wal", "-shm", ""] {
            let from = data_dir.join(format!("{PROFILE_DB_FILE}{suffix}"));
            if from.exists() {
                let to = default_dir.join(format!("{PROFILE_DB_FILE}{suffix}"));
                std::fs::rename(&from, &to).map_err(|e| io_err("failed to move", &from, e))?;
            }
        }
    }
    let legacy_blobs = data_dir.join(PROFILE_BLOBS_DIR);
    let profile_blobs = default_dir.join(PROFILE_BLOBS_DIR);
    if legacy_blobs.exists() && !profile_blobs.exists() {
        std::fs::rename(&legacy_blobs, &profile_blobs)
            .map_err(|e| io_err("failed to move", &legacy_blobs, e))?;
    }

    if profile_db.exists() {
        let learner = DidactumDb::open(&profile_db)?;
        for key in MACHINE_SETTINGS {
            if machine.get_setting(key)?.is_none() {
                if let Some(value) = learner.get_setting(key)? {
                    machine.set_setting(key, &value)?;
                }
            }
        }
        // Only once every value is safely in machine.db: a learner database holds no Kiosk state.
        for key in MACHINE_SETTINGS {
            learner.delete_setting(key)?;
        }
        // Unsent telemetry is machine-wide too. Each batch is deleted only once it is in
        // machine.db, so an interrupted move resumes at the next launch.
        loop {
            let rows = learner.peek_telemetry(100)?;
            if rows.is_empty() {
                break;
            }
            for row in &rows {
                machine.enqueue_telemetry(&row.event_type, &row.payload_json, row.created_at)?;
            }
            let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
            learner.delete_telemetry(&ids)?;
        }
    }

    let now = now_millis();
    write_registry(
        data_dir,
        &ProfilesState {
            active_profile_id: DEFAULT_PROFILE_ID.to_string(),
            profiles: vec![ProfileSummary {
                id: DEFAULT_PROFILE_ID.to_string(),
                name: DEFAULT_PROFILE_NAME.to_string(),
                color: DEFAULT_PROFILE_COLOR.to_string(),
                created_at: now,
                last_used_at: now,
            }],
        },
    )
}

fn write_registry(data_dir: &Path, registry: &ProfilesState) -> Result<(), ApiError> {
    protocol::fs::write_json_atomic(
        &data_dir.join(REGISTRY_FILE),
        registry,
        protocol::fs::JsonFileMode::Standard,
    )
}

fn read_registry(data_dir: &Path) -> Result<ProfilesState, ApiError> {
    let path = data_dir.join(REGISTRY_FILE);
    let bytes = std::fs::read(&path).map_err(|e| io_err("failed to read", &path, e))?;
    let mut registry: ProfilesState = serde_json::from_slice(&bytes)
        .map_err(|e| ApiError::internal(format!("{} is not valid: {e}", path.display())))?;
    registry.profiles.retain(|p| valid_id(&p.id));
    if registry.profiles.is_empty() {
        return Err(ApiError::internal(format!("{} lists no learners", path.display())));
    }
    if !registry.profiles.iter().any(|p| p.id == registry.active_profile_id) {
        registry.active_profile_id = registry.profiles[0].id.clone();
    }
    Ok(registry)
}

impl ProfileManager {
    /// Loads the registry and opens the active learner. Call after [`open_machine_db`].
    pub fn load(data_dir: &Path) -> Result<Self, ApiError> {
        let registry = read_registry(data_dir)?;
        let active = open_profile(data_dir, &registry.active_profile_id)?;
        Ok(Self {
            data_dir: data_dir.to_path_buf(),
            registry: Mutex::new(registry),
            active: RwLock::new(active),
        })
    }

    pub fn active(&self) -> ActiveProfile {
        self.active
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn list(&self) -> ProfilesState {
        self.registry().clone()
    }

    pub fn profile_dir(&self, id: &str) -> PathBuf {
        self.data_dir.join("profiles").join(id)
    }

    /// Registers a learner and creates their empty database and file store.
    pub fn create(&self, name: &str, color: &str) -> Result<ProfileSummary, ApiError> {
        let name = normalize_name(name)?;
        let color = normalize_color(color)?;
        let id = uuid::Uuid::new_v4().to_string();
        open_profile(&self.data_dir, &id)?;
        let now = now_millis();
        let summary = ProfileSummary {
            id,
            name,
            color,
            created_at: now,
            last_used_at: now,
        };
        let mut registry = self.registry();
        let mut next = registry.clone();
        next.profiles.push(summary.clone());
        write_registry(&self.data_dir, &next)?;
        *registry = next;
        Ok(summary)
    }

    /// Opens a registered learner's database and files without making them active.
    pub fn open(&self, id: &str) -> Result<ActiveProfile, ApiError> {
        self.find(id)?;
        open_profile(&self.data_dir, id)
    }

    /// Makes an opened learner the active one and records the switch.
    pub fn activate(&self, profile: ActiveProfile) -> Result<ProfileSummary, ApiError> {
        let mut registry = self.registry();
        let mut next = registry.clone();
        next.active_profile_id = profile.id.clone();
        let summary = {
            let entry = next
                .profiles
                .iter_mut()
                .find(|p| p.id == profile.id)
                .ok_or_else(|| ApiError::not_found("That learner no longer exists."))?;
            entry.last_used_at = now_millis();
            entry.clone()
        };
        write_registry(&self.data_dir, &next)?;
        *registry = next;
        *self.active.write().unwrap_or_else(PoisonError::into_inner) = profile;
        Ok(summary)
    }

    pub fn rename(
        &self,
        id: &str,
        name: Option<&str>,
        color: Option<&str>,
    ) -> Result<ProfileSummary, ApiError> {
        let name = name.map(normalize_name).transpose()?;
        let color = color.map(normalize_color).transpose()?;
        let mut registry = self.registry();
        let mut next = registry.clone();
        let entry = next
            .profiles
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| ApiError::not_found("That learner no longer exists."))?;
        if let Some(name) = name {
            entry.name = name;
        }
        if let Some(color) = color {
            entry.color = color;
        }
        let summary = entry.clone();
        write_registry(&self.data_dir, &next)?;
        *registry = next;
        Ok(summary)
    }

    /// Forgets an inactive learner and deletes their data. Refuses the active and the last one.
    pub fn remove(&self, id: &str) -> Result<(), ApiError> {
        let mut registry = self.registry();
        if !registry.profiles.iter().any(|p| p.id == id) {
            return Err(ApiError::not_found("That learner no longer exists."));
        }
        if registry.profiles.len() <= 1 {
            return Err(ApiError::bad_request("The last learner cannot be deleted."));
        }
        if registry.active_profile_id == id {
            return Err(ApiError::bad_request("Switch to another learner before deleting this one."));
        }
        let mut next = registry.clone();
        next.profiles.retain(|p| p.id != id);
        write_registry(&self.data_dir, &next)?;
        *registry = next;
        drop(registry);
        let dir = self.profile_dir(id);
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(|e| io_err("failed to delete", &dir, e))?;
        }
        Ok(())
    }

    fn find(&self, id: &str) -> Result<ProfileSummary, ApiError> {
        self.registry()
            .profiles
            .iter()
            .find(|p| p.id == id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("That learner no longer exists."))
    }

    fn registry(&self) -> std::sync::MutexGuard<'_, ProfilesState> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The active learner's database file, resolved from `profiles.json` without opening or
/// migrating anything. `None` when the registry or the file is absent.
pub fn active_profile_db_path(data_dir: &Path) -> Option<PathBuf> {
    let registry = read_registry(data_dir).ok()?;
    let path = data_dir
        .join("profiles")
        .join(&registry.active_profile_id)
        .join(PROFILE_DB_FILE);
    path.is_file().then_some(path)
}

fn open_profile(data_dir: &Path, id: &str) -> Result<ActiveProfile, ApiError> {
    if !valid_id(id) {
        return Err(ApiError::bad_request("invalid learner id"));
    }
    let dir = data_dir.join("profiles").join(id);
    let db = DidactumDb::open(&dir.join(PROFILE_DB_FILE))?;
    let blobs = Arc::new(BlobStore::open(dir.join(PROFILE_BLOBS_DIR)).map_err(content_error_to_api)?);
    // A failed seed leaves an empty shelf, never a failed launch. Without study mode there is no
    // shelf, and the Dock must not offer lessons or reviews.
    if protocol::product::has_mode("study") {
        let seeded = db.seed_starter_lessons(|explainer_id, version, html| {
            blobs
                .write_explainer_files(explainer_id, version, &[("index.html".to_string(), html.as_bytes().to_vec())])
                .map(|_| ())
                .map_err(|e| e.to_string())
        });
        if let Err(e) = seeded {
            eprintln!("starter lessons were not seeded: {e}");
        }
    }
    Ok(ActiveProfile {
        id: id.to_string(),
        db,
        blobs,
    })
}

/* ---------------- portable archives and folder sync ---------------- */

/// Largest archive read into memory.
const MAX_ARCHIVE_BYTES: u64 = 1 << 30;
const SNAPSHOTS_KEPT: usize = 5;

/// `Maya.didactum-archive`: what an exported learner is called on disk.
pub fn archive_file_name(learner: &str) -> String {
    format!("{}.{}", protocol::validation::slugify(learner), db::ARCHIVE_EXTENSION)
}

fn trim_snapshots(dir: &Path) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<_> = read.flatten().map(|e| e.path()).collect();
    files.sort();
    let excess = files.len().saturating_sub(SNAPSHOTS_KEPT);
    for old in files.into_iter().take(excess) {
        let _ = std::fs::remove_file(old);
    }
}

fn read_archive(path: &Path) -> Result<db::Archive, ApiError> {
    let meta = std::fs::metadata(path).map_err(|e| io_err("failed to read", path, e))?;
    if meta.len() > MAX_ARCHIVE_BYTES {
        return Err(ApiError::bad_request("That archive is too large to merge."));
    }
    let bytes = std::fs::read(path).map_err(|e| io_err("failed to read", path, e))?;
    Ok(db::Archive::from_bytes(&bytes)?)
}

/// Merges an archive into a learner, saving a rollback copy of their database first.
pub fn merge_archive(
    learner_db: &DidactumDb,
    blobs_root: &Path,
    snapshot_dir: &Path,
    archive: &db::Archive,
) -> Result<db::MergeReport, ApiError> {
    let report = learner_db.merge_archive(archive, Some(blobs_root), Some(snapshot_dir))?;
    trim_snapshots(snapshot_dir);
    Ok(report)
}

#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    pub merge: db::MergeReport,
    /// Archives from other Macs that were merged.
    pub archives_merged: u32,
    /// Files in the folder that were not a readable archive of this learner.
    pub archives_skipped: u32,
    pub written: String,
}

/// Merges every other Mac's archive of this learner found in `folder`, then writes this Mac's
/// own archive back so the next Mac can do the same.
pub fn sync_folder(
    learner_db: &DidactumDb,
    blobs_root: &Path,
    snapshot_dir: &Path,
    learner: &str,
    machine_id: &str,
    folder: &Path,
) -> Result<SyncReport, ApiError> {
    std::fs::create_dir_all(folder).map_err(|e| io_err("failed to create", folder, e))?;
    let own_name = format!(
        "{}-{}.{}",
        protocol::validation::slugify(learner),
        machine_id.chars().take(8).collect::<String>(),
        db::ARCHIVE_EXTENSION
    );
    let mut theirs: Vec<PathBuf> = std::fs::read_dir(folder)
        .map_err(|e| io_err("failed to read", folder, e))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n != own_name && !n.starts_with('.') && n.ends_with(&format!(".{}", db::ARCHIVE_EXTENSION))
            })
        })
        .collect();
    theirs.sort();

    let mut report = SyncReport::default();
    let mut incoming = Vec::new();
    for path in theirs {
        match read_archive(&path) {
            Ok(a) if a.learner.trim().eq_ignore_ascii_case(learner.trim()) => incoming.push(a),
            _ => report.archives_skipped += 1,
        }
    }
    if !incoming.is_empty() {
        report.merge.snapshot = Some(learner_db.snapshot_to(snapshot_dir)?.display().to_string());
        trim_snapshots(snapshot_dir);
    }
    for archive in &incoming {
        // One damaged peer file must not stop the healthy ones or this Mac's own archive.
        match learner_db.merge_archive(archive, Some(blobs_root), None) {
            Ok(one) => {
                report.merge.absorb(&one);
                report.archives_merged += 1;
            }
            Err(_) => report.archives_skipped += 1,
        }
    }

    let bytes = learner_db.export_archive(learner, Some(blobs_root))?.to_bytes()?;
    let target = folder.join(&own_name);
    let tmp = folder.join(format!(".{own_name}.tmp"));
    std::fs::write(&tmp, bytes).map_err(|e| io_err("failed to write", &tmp, e))?;
    std::fs::rename(&tmp, &target).map_err(|e| io_err("failed to write", &target, e))?;
    report.written = target.display().to_string();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("didactum-profiles-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_single_learner_install_moves_into_default_with_kiosk_state_kept_machine_wide() {
        let dir = temp_dir("migrate");
        {
            let legacy = DidactumDb::open(&dir.join("didactum.db")).unwrap();
            legacy.set_setting("kiosk_password_hash", &json!("hash")).unwrap();
            legacy.set_setting("kiosk_failed_attempts", &json!(3)).unwrap();
            legacy.set_setting("theme", &json!("dark")).unwrap();
            legacy.set_setting(crate::telemetry::SETTING_INSTALL_ID, &json!("install-1")).unwrap();
            legacy.enqueue_telemetry("error", "{}", 1).unwrap();
            legacy.create_conversation("Fractions", None, None).unwrap();
            let blobs = BlobStore::open(dir.join("blobs")).unwrap();
            blobs
                .write_explainer_files("e1", 1, &[("index.html".into(), b"<p>hi</p>".to_vec())])
                .unwrap();
        }

        let machine = open_machine_db(&dir).unwrap();
        let profiles = ProfileManager::load(&dir).unwrap();
        let state = profiles.list();
        assert_eq!(state.active_profile_id, DEFAULT_PROFILE_ID);
        assert_eq!(state.profiles.len(), 1);

        assert_eq!(machine.get_setting("kiosk_password_hash").unwrap(), Some(json!("hash")));
        assert_eq!(machine.get_setting("kiosk_failed_attempts").unwrap(), Some(json!(3)));
        assert_eq!(
            machine.get_setting(crate::telemetry::SETTING_INSTALL_ID).unwrap(),
            Some(json!("install-1"))
        );
        assert_eq!(machine.telemetry_queue_len().unwrap(), 1);
        let active = profiles.active();
        assert_eq!(active.db.telemetry_queue_len().unwrap(), 0);
        assert_eq!(active.db.get_setting("kiosk_password_hash").unwrap(), None);
        assert_eq!(active.db.get_setting("theme").unwrap(), Some(json!("dark")));
        assert_eq!(active.db.list_conversations(None).unwrap().len(), 1);
        assert!(active.blobs.read_explainer_file("e1", 1, "index.html").is_ok());
        assert!(!dir.join("didactum.db").exists() && !dir.join("blobs").exists());

        // A second launch changes nothing.
        drop((machine, profiles));
        let machine = open_machine_db(&dir).unwrap();
        assert_eq!(machine.get_setting("kiosk_password_hash").unwrap(), Some(json!("hash")));
        assert_eq!(ProfileManager::load(&dir).unwrap().active().db.list_conversations(None).unwrap().len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn names_colors_and_ids_are_validated() {
        assert_eq!(normalize_name("  Maya ").unwrap(), "Maya");
        assert!(normalize_name("   ").is_err());
        assert!(normalize_name(&"x".repeat(41)).is_err());
        assert_eq!(normalize_color("#AABBCC").unwrap(), "#aabbcc");
        assert!(normalize_color("red").is_err());
        assert!(valid_id("default") && valid_id(&uuid::Uuid::new_v4().to_string()));
        assert!(!valid_id("../machine") && !valid_id(""));
    }

    #[test]
    fn two_macs_sync_through_a_shared_folder_without_losing_either_side() {
        use db::{CreateExplainerInput, NewFlashcard};
        let root = temp_dir("sync");
        let folder = root.join("cloud");
        let mac = |name: &str| {
            let d = DidactumDb::open_in_memory().unwrap();
            let blobs = root.join(name).join("blobs");
            std::fs::create_dir_all(&blobs).unwrap();
            (d, blobs, root.join(name).join("snapshots"))
        };
        let (home, home_blobs, home_snaps) = mac("home");
        let (school, school_blobs, school_snaps) = mac("school");
        for (d, b, quiz) in [(&home, &home_blobs, (1, 2)), (&school, &school_blobs, (2, 2))] {
            let title = if quiz.0 == 1 { "Waves" } else { "Optics" };
            d.create_explainer(CreateExplainerInput { title: title.into(), html_body: "<p>x</p>".into(), ..Default::default() }).unwrap();
            let slug = protocol::validation::slugify(title);
            d.add_flashcards(&slug, vec![NewFlashcard { front: format!("{title}?"), back: "yes".into(), hint: None }]).unwrap();
            d.record_quiz_attempt(&slug, quiz.0, quiz.1, vec![]).unwrap();
            std::fs::write(b.join(format!("{slug}.txt")), title).unwrap();
        }
        sync_folder(&home, &home_blobs, &home_snaps, "Maya", "aaaaaaaa", &folder).unwrap();
        let school_report = sync_folder(&school, &school_blobs, &school_snaps, "maya", "bbbbbbbb", &folder).unwrap();
        assert_eq!((school_report.archives_merged, school_report.merge.lessons_added), (1, 1));
        let home_report = sync_folder(&home, &home_blobs, &home_snaps, "Maya", "aaaaaaaa", &folder).unwrap();
        assert_eq!((home_report.archives_merged, home_report.merge.quiz_attempts_added), (1, 1));

        let (h, s) = (home.export_archive("Maya", Some(&home_blobs)).unwrap(), school.export_archive("Maya", Some(&school_blobs)).unwrap());
        assert_eq!(serde_json::to_value(&h).unwrap(), serde_json::to_value(&s).unwrap());
        assert_eq!((h.explainers.len(), h.flashcards.len(), h.quiz_attempts.len(), h.blobs.len()), (2, 2, 2, 2));
        assert!(std::fs::read_dir(&home_snaps).unwrap().count() >= 1, "a rollback copy was saved before merging");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sync_skips_damaged_and_foreign_peer_files_but_still_merges_the_healthy_one_and_writes_its_own() {
        let root = temp_dir("sync-skip");
        let folder = root.join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        let blobs = root.join("blobs");
        let snaps = root.join("snaps");
        let mine = DidactumDb::open_in_memory().unwrap();

        let peer = |title: &str| {
            let d = DidactumDb::open_in_memory().unwrap();
            d.create_explainer(db::CreateExplainerInput { title: title.into(), html_body: "<p>x</p>".into(), ..Default::default() }).unwrap();
            d
        };
        let write_archive = |name: &str, a: &db::Archive| std::fs::write(folder.join(name), a.to_bytes().unwrap()).unwrap();
        write_archive("good.didactum-archive", &peer("Optics").export_archive("Maya", None).unwrap());
        // A parseable archive whose file is damaged (hash does not match its bytes).
        let mut damaged = peer("Chemistry").export_archive("Maya", None).unwrap();
        damaged.blobs.push(db::ArchiveBlob { path: "a.txt".into(), sha256: "00".repeat(32), size: 1, data: "eA==".into() });
        write_archive("damaged.didactum-archive", &damaged);
        // Another learner's archive never enters this learner's library.
        write_archive("zed.didactum-archive", &peer("Poetry").export_archive("Zed", None).unwrap());

        let report = sync_folder(&mine, &blobs, &snaps, "Maya", "aaaaaaaa", &folder).unwrap();
        assert_eq!((report.archives_merged, report.archives_skipped), (1, 2));
        let slugs: Vec<String> = mine.export_archive("Maya", None).unwrap().explainers.iter().map(|e| e["slug"].as_str().unwrap().to_string()).collect();
        assert_eq!(slugs, vec!["optics".to_string()]);
        assert!(folder.join(format!("maya-aaaaaaaa.{}", db::ARCHIVE_EXTENSION)).is_file(), "this Mac's own archive is still written");
        std::fs::remove_dir_all(root).unwrap();
    }
}
