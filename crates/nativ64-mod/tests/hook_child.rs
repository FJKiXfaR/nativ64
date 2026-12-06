//! Runs the hook probe as a child process. The engine writes to live code; if it is wrong the
//! child dies and this test reports the signal, instead of the harness segfaulting.

use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn the_probe_installs_calls_and_restores_a_hook() {
    let probe = env!("CARGO_BIN_EXE_hookprobe");
    let mut child = Command::new(probe)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawns the probe");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match child.try_wait().expect("waits") {
            Some(status) => {
                let out = child.wait_with_output().expect("output");
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert!(
                    status.success(),
                    "the probe failed: {status} stdout: {stdout} stderr: {stderr}"
                );
                assert!(stdout.contains("hookprobe: ok"), "{stdout}");
                return;
            }
            None if Instant::now() > deadline => {
                let _ = child.kill();
                panic!("the probe did not finish in thirty seconds");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}
