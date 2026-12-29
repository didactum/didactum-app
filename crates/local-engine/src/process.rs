//! The managed engine process: spawned under the parent-death watchdog.

use std::io::BufRead;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use crate::error::{LocalEngineError, Result};

const WATCHDOG: &str = include_str!("watchdog.sh");

pub(crate) struct ManagedProcess {
    watchdog: Option<Child>,
    /// Closing this pipe is the shutdown signal.
    stdin: Option<ChildStdin>,
    watchdog_pid: u32,
    /// the engine's pid, which is also its process group.
    child_pid: i32,
}

impl ManagedProcess {
    /// `command` carries the program, arguments and environment of the engine.
    pub fn spawn(command: &Command, log: &Path, grace: Duration) -> Result<Self> {
        let log_file = open_private_log(log)?;
        let ticks = (grace.as_millis() / 100).max(1);

        let mut shell = Command::new("/bin/sh");
        shell
            .arg("-c")
            .arg(WATCHDOG)
            .arg("didactum-engine-watchdog")
            .arg(log)
            .arg(ticks.to_string())
            .arg(command.get_program())
            .args(command.get_args())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(log_file)
            // Terminal signals aimed at Didactum must not hit the watchdog first.
            .process_group(0);
        for (key, value) in command.get_envs() {
            match value {
                Some(value) => shell.env(key, value),
                None => shell.env_remove(key),
            };
        }

        let mut watchdog = shell.spawn().map_err(LocalEngineError::io("start the engine"))?;
        let stdin = watchdog.stdin.take();
        let mut line = String::new();
        let read = watchdog
            .stdout
            .take()
            .map(|out| std::io::BufReader::new(out).read_line(&mut line));
        let child_pid = line.trim().parse::<i32>().ok().filter(|pid| *pid > 1);
        let (Some(Ok(_)), Some(child_pid)) = (read, child_pid) else {
            drop(stdin);
            let _ = watchdog.wait();
            return Err(LocalEngineError::Internal(
                "the engine watchdog did not start".into(),
            ));
        };
        Ok(Self {
            watchdog_pid: watchdog.id(),
            watchdog: Some(watchdog),
            stdin,
            child_pid,
        })
    }

    /// (watchdog pid, engine pid).
    pub fn pids(&self) -> (u32, u32) {
        (self.watchdog_pid, self.child_pid.unsigned_abs())
    }

    pub fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// `Some` once the engine and its group are gone.
    pub fn exited(&mut self) -> Option<ExitStatus> {
        let status = self.watchdog.as_mut()?.try_wait().ok().flatten()?;
        if status.signal().is_some() {
            // The watchdog itself was killed, so nobody else will clean up.
            kill_group(self.child_pid);
        }
        Some(status)
    }

    /// Terminate and wait until no process of the group remains. Blocks.
    pub fn shutdown(mut self, grace: Duration) -> Result<()> {
        self.close_stdin();
        // The watchdog needs up to `grace` before it escalates; allow for that.
        let deadline = Instant::now() + grace * 3 + Duration::from_secs(5);
        while self.exited().is_none() {
            if Instant::now() >= deadline {
                kill_group(self.child_pid);
                if let Some(mut watchdog) = self.watchdog.take() {
                    watchdog
                        .kill()
                        .map_err(LocalEngineError::io("stop the watchdog"))?;
                    watchdog
                        .wait()
                        .map_err(LocalEngineError::io("reap the watchdog"))?;
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.watchdog = None;

        let deadline = Instant::now() + Duration::from_secs(5);
        while group_alive(self.child_pid) {
            if Instant::now() >= deadline {
                return Err(LocalEngineError::Internal(format!(
                    "engine process group {} did not exit",
                    self.child_pid
                )));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
}

impl Drop for ManagedProcess {
    fn drop(&mut self) {
        // Closing the pipe is enough to stop the engine; reap the watchdog off-thread
        // so dropping never blocks.
        self.stdin = None;
        if let Some(mut watchdog) = self.watchdog.take() {
            std::thread::spawn(move || watchdog.wait());
        }
    }
}

// Both take a group id this module created for its own child.
#[allow(unsafe_code)]
fn kill_group(pgid: i32) {
    if pgid > 1 {
        // SAFETY: `kill` has no memory-safety preconditions.
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
    }
}

#[allow(unsafe_code)]
fn group_alive(pgid: i32) -> bool {
    // SAFETY: signal 0 only tests for existence.
    pgid > 1 && unsafe { libc::kill(-pgid, 0) } == 0
}

fn open_private_log(path: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(LocalEngineError::io("create log folder"))?;
    }
    // Truncated per launch so the log cannot grow without bound.
    std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(LocalEngineError::io("open the engine log"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn managed_process_truncates_private_log_and_reaps_stubborn_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("logs/local-engine.log");

        // Child spawns a stubborn descendant in its group that ignores SIGTERM.
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "trap '' TERM; /bin/sleep 60 & echo boot-line >&2; wait",
        ]);
        let mut proc = ManagedProcess::spawn(&cmd, &log, Duration::from_millis(200)).unwrap();
        let (watchdog_pid, child_pid) = proc.pids();
        assert!(watchdog_pid > 1 && child_pid > 1);
        assert!(group_alive(child_pid as i32));
        assert!(proc.exited().is_none());

        let meta = std::fs::metadata(&log).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);

        // Graceful shutdown closes stdin and escalates to SIGKILL on stubborn group members.
        proc.shutdown(Duration::from_millis(200)).unwrap();
        assert!(!group_alive(child_pid as i32));

        // Second launch truncates the previous log and close_stdin() tears down via watchdog EOF.
        std::fs::write(&log, "stale-previous-run\n").unwrap();
        let mut cmd2 = Command::new("/bin/sh");
        cmd2.args(["-c", "exec /bin/sleep 60"]);
        let mut proc2 = ManagedProcess::spawn(&cmd2, &log, Duration::from_millis(100)).unwrap();
        let (_, child_pid2) = proc2.pids();
        let content = std::fs::read_to_string(&log).unwrap();
        assert!(!content.contains("stale-previous-run"));
        proc2.close_stdin();
        let deadline = Instant::now() + Duration::from_secs(5);
        while proc2.exited().is_none() {
            assert!(Instant::now() < deadline, "watchdog did not exit after stdin close");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!group_alive(child_pid2 as i32));
    }
}
