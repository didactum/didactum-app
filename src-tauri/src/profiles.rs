//! Learner profiles: several learners sharing one (possibly kiosked) Mac.
//!
//! Layout under the data directory:
//! - `machine.db`                       machine-wide settings: Kiosk Mode, oMLX, updates
//! - `profiles.json`                    the registry (`ProfilesState`)
//! - `profiles/<id>/didactum.db`        one learner's knowledge base
//! - `profiles/<id>/blobs/`             that learner's explainers and attachments
//!
//! Kiosk Mode lives only in `machine.db`, so no profile operation can reset or bypass it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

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
pub const PROFILE_SETTINGS: &[&str] = &["theme", "skin", "learner_profile", "implicit_calibration"];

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

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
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

    let now = now_ms();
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
    let path = data_dir.join(REGISTRY_FILE);
    let tmp = data_dir.join(format!(
        ".{REGISTRY_FILE}.tmp-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let bytes = serde_json::to_vec_pretty(registry)
        .map_err(|e| ApiError::internal(format!("failed to encode profiles: {e}")))?;
    std::fs::write(&tmp, bytes).map_err(|e| io_err("failed to write", &tmp, e))?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io_err("failed to write", &path, e));
    }
    Ok(())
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
        let now = now_ms();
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
            entry.last_used_at = now_ms();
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
    // A failed seed leaves an empty shelf, never a failed launch.
    let seeded = db.seed_starter_lessons(|explainer_id, version, html| {
        blobs
            .write_explainer_files(explainer_id, version, &[("index.html".to_string(), html.as_bytes().to_vec())])
            .map(|_| ())
            .map_err(|e| e.to_string())
    });
    if let Err(e) = seeded {
        eprintln!("starter lessons were not seeded: {e}");
    }
    Ok(ActiveProfile {
        id: id.to_string(),
        db,
        blobs,
    })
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
}
