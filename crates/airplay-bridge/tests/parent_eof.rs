use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn airplay_bridge_exits_cleanly_within_one_second_on_parent_stdin_eof() {
    let bin = env!("CARGO_BIN_EXE_didactum-airplay-bridge");
    let sock_path = format!("/tmp/dact-ab-eof-{}.sock", std::process::id());
    let mut child = Command::new(bin)
        .args(["--port", "0", "--socket", &sock_path])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn didactum-airplay-bridge");

    let stderr = child.stderr.take().expect("piped stderr");
    let mut reader = BufReader::new(stderr);
    let mut line = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut advertised = false;
    while Instant::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if line.contains("advertising") {
            advertised = true;
            break;
        }
    }
    assert!(advertised, "bridge failed to start advertising; last line: {line}");
    assert!(
        child.try_wait().expect("try_wait").is_none(),
        "bridge must stay alive while piped stdin is open"
    );

    // Simulate parent crash by dropping the piped stdin write handle.
    let closed_at = Instant::now();
    drop(child.stdin.take());

    loop {
        if let Some(status) = child.try_wait().expect("try_wait after stdin EOF") {
            assert!(
                status.success(),
                "bridge must exit cleanly (0) on stdin EOF, got {status}"
            );
            assert!(
                closed_at.elapsed() < Duration::from_secs(1),
                "bridge took {:?} to exit after stdin EOF",
                closed_at.elapsed()
            );
            break;
        }
        if closed_at.elapsed() >= Duration::from_secs(1) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("didactum-airplay-bridge stayed alive >1s after parent stdin EOF");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
