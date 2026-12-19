//! Crash-safe atomic JSON state persistence.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

use crate::ApiError;

static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Unix permission mode applied when creating a JSON state file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JsonFileMode {
    /// Inherit the process umask (standard state files, registries, and pointers).
    #[default]
    Standard,
    /// Restrict the file to owner read/write (`0o600` on Unix) for tokens and secrets.
    Private0600,
}

struct TempFileGuard<'a> {
    path: &'a Path,
    armed: bool,
}

impl Drop for TempFileGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(self.path);
        }
    }
}

/// Atomically persists `value` as pretty-printed JSON at `path`.
///
/// Creates any missing parent directories, writes to a unique sibling temp file
/// (`O_CREAT | O_EXCL`), optionally restricts permissions to `0o600` on Unix,
/// syncs file data to disk, and renames into place. Any failure after temp-file
/// creation unlinks the temp file before returning.
#[cfg_attr(not(unix), allow(unused_variables))]
pub fn write_json_atomic<T: Serialize + ?Sized>(
    path: &Path,
    value: &T,
    mode: JsonFileMode,
) -> Result<(), ApiError> {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| {
            ApiError::internal(format!(
                "cannot resolve target file name for {}",
                path.display()
            ))
        })?;

    let payload = serde_json::to_vec_pretty(value)
        .map_err(|e| ApiError::internal(format!("cannot serialize {}: {e}", path.display())))?;

    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(dir) = parent {
        fs::create_dir_all(dir)
            .map_err(|e| ApiError::internal(format!("cannot create {}: {e}", dir.display())))?;
    }

    let (tmp_path, mut file) = create_unique_temp(parent, &file_name, mode)?;
    let mut guard = TempFileGuard {
        path: &tmp_path,
        armed: true,
    };

    file.write_all(&payload)
        .map_err(|e| ApiError::internal(format!("cannot write {}: {e}", tmp_path.display())))?;

    #[cfg(unix)]
    if mode == JsonFileMode::Private0600 {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| {
                ApiError::internal(format!(
                    "cannot set 0600 permissions on {}: {e}",
                    tmp_path.display()
                ))
            })?;
    }

    file.sync_all()
        .map_err(|e| ApiError::internal(format!("cannot sync {}: {e}", tmp_path.display())))?;
    drop(file);

    fs::rename(&tmp_path, path)
        .map_err(|e| ApiError::internal(format!("cannot commit {}: {e}", path.display())))?;
    guard.armed = false;

    Ok(())
}

#[cfg_attr(not(unix), allow(unused_variables))]
fn create_unique_temp(
    parent: Option<&Path>,
    file_name: &str,
    mode: JsonFileMode,
) -> Result<(PathBuf, fs::File), ApiError> {
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".{file_name}.tmp-{pid}-{seq}");
        let tmp_path = match parent {
            Some(dir) => dir.join(tmp_name),
            None => PathBuf::from(tmp_name),
        };
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        if mode == JsonFileMode::Private0600 {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        match opts.open(&tmp_path) {
            Ok(file) => return Ok((tmp_path, file)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(ApiError::internal(format!(
                    "cannot create temp file {}: {err}",
                    tmp_path.display()
                )));
            }
        }
    }
    Err(ApiError::internal(format!(
        "exhausted unique temp file names for {file_name}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "didactum-protocol-fs-{tag}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create test dir");
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn creates_missing_parents_atomically_overwrites_and_sets_0600() {
        let dir = TestDir::new("atomic-0600");
        let target = dir.0.join("nested").join("dir").join("secret.json");

        write_json_atomic(&target, &json!({"step": 1}), JsonFileMode::Private0600).unwrap();
        let first: serde_json::Value =
            serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
        assert_eq!(first["step"], 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        write_json_atomic(&target, &json!({"step": 2}), JsonFileMode::Private0600).unwrap();
        let second: serde_json::Value =
            serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
        assert_eq!(second["step"], 2);

        let leftovers: Vec<_> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name != "secret.json")
            .collect();
        assert!(leftovers.is_empty(), "unexpected leftover files: {leftovers:?}");
    }

    #[test]
    fn failed_rename_unlinks_temp_file_without_leaking() {
        let dir = TestDir::new("cleanup-on-rename-err");
        let target_is_dir = dir.0.join("state.json");
        fs::create_dir(&target_is_dir).unwrap();

        let err = write_json_atomic(&target_is_dir, &json!({"ok": true}), JsonFileMode::Standard)
            .expect_err("renaming a file over a directory must fail");
        assert!(err.message.contains("cannot commit"), "unexpected error: {err}");

        let entries: Vec<_> = fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["state.json"]);
    }
}
