//! Shared macOS bundle swap, quarantine clearing, and bounded subprocess helpers.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use crate::error::{LocalEngineError, Result};

pub const DEFAULT_XATTR_CMD: &str = "/usr/bin/xattr";
pub const QUARANTINE_ATTR: &str = "com.apple.quarantine";
const QUARANTINE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const QUARANTINE_CLEAR_TIMEOUT: Duration = Duration::from_secs(120);
const CODESIGN_TIMEOUT: Duration = Duration::from_secs(600);

const WATCH_EVERY: Duration = Duration::from_millis(100);

/// Run a tool with stdin closed, bounded by `limit`, and return its stdout.
pub async fn run_bounded(program: &Path, args: &[&OsStr], limit: Duration) -> Result<String> {
    run_watched(program, args, limit, |_| ()).await
}

/// [`run_bounded`], showing `watch` the process a few times a second while it runs.
pub async fn run_watched(program: &Path, args: &[&OsStr], limit: Duration, watch: impl FnMut(u32)) -> Result<String> {
    run_watched_without_env(program, args, &[], limit, watch).await
}

/// [`run_watched`], stripping `remove_env` variables from the spawned child environment.
pub async fn run_watched_without_env(
    program: &Path,
    args: &[&OsStr],
    remove_env: &[&str],
    limit: Duration,
    mut watch: impl FnMut(u32),
) -> Result<String> {
    let name = program.file_name().unwrap_or_default().to_string_lossy();
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in remove_env {
        command.env_remove(key);
    }
    let running = async {
        let child = command.spawn()?;
        let pid = child.id();
        let output = child.wait_with_output();
        tokio::pin!(output);
        loop {
            tokio::select! {
                done = &mut output => return done,
                () = tokio::time::sleep(WATCH_EVERY) => {
                    if let Some(pid) = pid {
                        watch(pid);
                    }
                }
            }
        }
    };
    let output = tokio::time::timeout(limit, running)
        .await
        .map_err(|_| LocalEngineError::Unavailable(format!("{name} timed out")))?
        .map_err(LocalEngineError::io(format!("run {name}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<&str> = stderr.trim().lines().rev().take(4).collect();
        return Err(LocalEngineError::Unavailable(format!(
            "{name} failed ({}): {}",
            output.status,
            tail.into_iter().rev().collect::<Vec<_>>().join(" / ")
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Who has to have signed code before it is run or swapped in.
#[derive(Debug, Clone)]
pub struct CodeSign {
    /// `/usr/bin/codesign`; tests put a stub here.
    pub tool: PathBuf,
    /// The Developer ID team a build is pinned to. Without one any whole signature will do.
    pub team_id: Option<String>,
}

impl CodeSign {
    /// `codesign --verify --strict` on each of `paths`, and on what is nested in them if `deep`.
    pub async fn verify(&self, paths: &[&Path], deep: bool) -> Result<()> {
        let requirement = match self.team_id.as_deref() {
            // The team id goes into the requirement language: nothing but an id is let in.
            Some(team) if team.len() == 10 && team.bytes().all(|b| b.is_ascii_alphanumeric()) => Some(format!(
                "=anchor apple generic and certificate leaf[subject.OU] = \"{team}\""
            )),
            Some(_) => return Err(LocalEngineError::Integrity("this build has a malformed Developer ID team".into())),
            None => None,
        };
        let mut args: Vec<&OsStr> = vec!["--verify".as_ref(), "--strict".as_ref()];
        if deep {
            args.push("--deep".as_ref());
        }
        if let Some(requirement) = &requirement {
            args.extend::<[&OsStr; 2]>(["-R".as_ref(), requirement.as_ref()]);
        }
        args.extend(paths.iter().map(|path| path.as_os_str()));
        run_bounded(&self.tool, &args, CODESIGN_TIMEOUT)
            .await
            .map(|_| ())
            .map_err(|e| LocalEngineError::Integrity(format!("the update's code signature does not verify: {e}")))
    }
}

/// Clear `com.apple.quarantine` recursively from `bundle` using `xattr_cmd`.
pub async fn clear_quarantine(xattr_cmd: &Path, bundle: &Path) -> Result<()> {
    run_bounded(
        xattr_cmd,
        &["-dr".as_ref(), QUARANTINE_ATTR.as_ref(), bundle.as_os_str()],
        QUARANTINE_CLEAR_TIMEOUT,
    )
    .await?;
    Ok(())
}

async fn has_quarantine(xattr_cmd: &Path, target: &Path) -> bool {
    run_bounded(
        xattr_cmd,
        &["-p".as_ref(), QUARANTINE_ATTR.as_ref(), target.as_os_str()],
        QUARANTINE_PROBE_TIMEOUT,
    )
    .await
    .is_ok()
}

/// Clear `com.apple.quarantine` from `bundle` when `bundle` or `also_probe` carries it.
/// Returns `Ok(true)` if clearing was invoked, `Ok(false)` when neither path was quarantined.
pub async fn clear_quarantine_if_present(
    xattr_cmd: &Path,
    bundle: &Path,
    also_probe: &Path,
) -> Result<bool> {
    if !has_quarantine(xattr_cmd, bundle).await && !has_quarantine(xattr_cmd, also_probe).await {
        return Ok(false);
    }
    clear_quarantine(xattr_cmd, bundle).await?;
    Ok(true)
}

/// Move `staged` into `target`, setting any existing `target` aside at `backup`.
///
/// Both renames stay on one volume so each is atomic. Any older `backup` is renamed aside
/// rather than deleted on the critical path, and returned for the caller to remove when
/// convenient. If moving `staged` into `target` fails, any previous `target` (and displaced
/// `backup`) is restored.
pub fn swap_bundle_fast(
    staged: &Path,
    target: &Path,
    backup: &Path,
) -> std::io::Result<Option<PathBuf>> {
    let stale = backup.with_file_name(format!(
        "{}.stale-{:016x}",
        backup
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or(".bundle.prev"),
        rand::random::<u64>()
    ));
    let stale = match std::fs::rename(backup, &stale) {
        Ok(()) => Some(stale),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let had_previous = match std::fs::rename(target, backup) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            if let Some(stale) = &stale {
                let _ = std::fs::rename(stale, backup);
            }
            return Err(e);
        }
    };
    if let Err(error) = std::fs::rename(staged, target) {
        if had_previous {
            std::fs::rename(backup, target)?;
        }
        if let Some(stale) = &stale {
            let _ = std::fs::rename(stale, backup);
        }
        return Err(error);
    }
    Ok(stale)
}

/// [`swap_bundle_fast`], deleting any displaced older `backup` before returning.
pub fn swap_bundle(staged: &Path, target: &Path, backup: &Path) -> std::io::Result<()> {
    if let Some(stale) = swap_bundle_fast(staged, target, backup)? {
        match std::fs::remove_dir_all(&stale) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn write_script(path: &Path, body: &str) {
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn swap_bundle_handles_first_install_update_and_rollback() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("App.app");
        let backup = root.path().join(".App.app.prev");

        // First install: no existing target or backup.
        let staged_v1 = root.path().join(".stage-1/App.app");
        std::fs::create_dir_all(&staged_v1).unwrap();
        std::fs::write(staged_v1.join("ver"), "1").unwrap();
        swap_bundle(&staged_v1, &target, &backup).unwrap();
        assert_eq!(std::fs::read_to_string(target.join("ver")).unwrap(), "1");
        assert!(!backup.exists());

        // Update with stale backup: stale is displaced and removed; failed swap restores both.
        std::fs::create_dir_all(backup.join("stale")).unwrap();
        let staged_v2 = root.path().join(".stage-2/App.app");
        std::fs::create_dir_all(&staged_v2).unwrap();
        std::fs::write(staged_v2.join("ver"), "2").unwrap();
        swap_bundle(&staged_v2, &target, &backup).unwrap();
        assert_eq!(std::fs::read_to_string(target.join("ver")).unwrap(), "2");
        assert_eq!(std::fs::read_to_string(backup.join("ver")).unwrap(), "1");
        assert!(!backup.join("stale").exists());

        let missing = root.path().join("missing/App.app");
        assert!(swap_bundle(&missing, &target, &backup).is_err());
        assert_eq!(std::fs::read_to_string(target.join("ver")).unwrap(), "2");
        assert_eq!(std::fs::read_to_string(backup.join("ver")).unwrap(), "1");

        // swap_bundle_fast leaves the displaced stale backup on disk for caller cleanup.
        let staged_v3 = root.path().join(".stage-3/App.app");
        std::fs::create_dir_all(&staged_v3).unwrap();
        std::fs::write(staged_v3.join("ver"), "3").unwrap();
        let stale = swap_bundle_fast(&staged_v3, &target, &backup)
            .unwrap()
            .expect("old backup should be returned as stale");
        assert_eq!(std::fs::read_to_string(stale.join("ver")).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(target.join("ver")).unwrap(), "3");
    }

    #[tokio::test]
    async fn run_bounded_enforces_timeout_and_clear_quarantine_if_present_probes_first() {
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("xattr.log");
        let xattr = root.path().join("xattr");
        write_script(
            &xattr,
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$1\" in\n-p) [ -f \"$3.q\" ] ;;\n-dr) exit 0 ;;\nesac\n",
                log.display()
            ),
        );
        let bundle = root.path().join("App.app");
        let exe = bundle.join("Contents/MacOS/app");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "").unwrap();

        assert!(!clear_quarantine_if_present(&xattr, &bundle, &exe).await.unwrap());
        assert!(!log.read_to_string_or_empty().contains("-dr"));

        std::fs::write(format!("{}.q", exe.display()), "").unwrap();
        assert!(clear_quarantine_if_present(&xattr, &bundle, &exe).await.unwrap());
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.contains(&format!("-dr com.apple.quarantine {}", bundle.display())));

        let sleeper = root.path().join("slow");
        write_script(&sleeper, "#!/bin/sh\nsleep 5\n");
        let err = run_bounded(&sleeper, &[], Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(matches!(err, LocalEngineError::Unavailable(ref m) if m.contains("timed out")));

        let failing = root.path().join("fail");
        write_script(&failing, "#!/bin/sh\nprintf 'l1\\nl2\\nl3\\nl4\\nl5\\n' >&2\nexit 7\n");
        let err = run_bounded(&failing, &[], Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(
            matches!(err, LocalEngineError::Unavailable(ref m) if m.contains("l2 / l3 / l4 / l5") && !m.contains("l1")),
            "{err}"
        );
    }

    trait ReadOrEmpty {
        fn read_to_string_or_empty(&self) -> String;
    }

    impl ReadOrEmpty for PathBuf {
        fn read_to_string_or_empty(&self) -> String {
            std::fs::read_to_string(self).unwrap_or_default()
        }
    }
}
