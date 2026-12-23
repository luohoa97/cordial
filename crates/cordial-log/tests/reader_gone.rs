//! A client whose launcher died keeps running: neither a log line nor a plain
//! `eprintln!` after it may panic on the broken pipe.

use std::process::{Command, Stdio};

const CHILD: &str = "CORDIAL_TEST_READER_GONE";

#[test]
fn a_log_line_after_the_reader_is_gone_does_not_panic() {
    if std::env::var_os(CHILD).is_some() {
        cordial_log::init(false);
        // Returns once the parent has closed the other end of stderr.
        let _ = std::io::stdin().read_line(&mut String::new());
        tracing::info!(target: "cordial", "nobody reads this");
        eprintln!("nor this");
        return;
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_log_line_after_the_reader_is_gone_does_not_panic", "--nocapture"])
        .env(CHILD, "1")
        .env_remove("CORDIAL_LOG")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stderr.take());
    drop(child.stdin.take());
    let status = child.wait().unwrap();
    assert!(status.success(), "{status}");
}
