//! A `SIGTERM` is logged with its sender, and ends the process at once only when
//! nothing else would. Each scenario runs this test binary again as a child.
#![allow(unsafe_code)]

use std::io::{BufRead, BufReader, Lines};
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, ChildStderr, Command, Stdio};
use std::time::Duration;

/// Not a test on its own: the body of each scenario, run in a child.
#[test]
fn stop_child() {
    let Ok(scenario) = std::env::var("CORDIAL_STOP_SCENARIO") else { return };
    cordial_runtime::stop_signal::install();
    if scenario == "running" {
        cordial_runtime::stop_signal::hand_to_pump();
    }
    eprintln!("ready");
    for _ in 0..3000 {
        if cordial_runtime::stop_signal::requested() {
            eprintln!("asked to stop");
            std::thread::sleep(Duration::from_secs(30));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::process::exit(99);
}

fn start(scenario: &str) -> (Child, Lines<BufReader<ChildStderr>>) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "stop_child", "--nocapture", "--test-threads=1"])
        .env("CORDIAL_STOP_SCENARIO", scenario)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    assert!(lines.any(|line| line.unwrap() == "ready"), "the child never started");
    (child, lines)
}

fn terminate(child: &Child) {
    // SAFETY: a plain syscall, on a child that has not been waited for.
    assert_eq!(unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) }, 0);
}

/// This process, as the line for log reports has it: no name.
fn from_here() -> String {
    format!("from process {}, child of process ", std::process::id())
}

/// This process, as the line that stays here names it. The kernel cuts a name at 15
/// characters.
fn named_here() -> String {
    format!(" sender: process {} \"stop_signal-", std::process::id())
}

#[test]
fn before_the_pump_it_names_the_sender_and_still_ends_the_process() {
    let (mut child, mut lines) = start("starting");
    terminate(&child);
    let said = lines.next().unwrap().unwrap();
    assert!(said.starts_with(" WARN startup: SIGTERM before Roblox was running, "), "{said}");
    assert!(said.contains(&from_here()) && !said.contains('"'), "{said}");
    let names = lines.next().unwrap().unwrap();
    assert!(names.starts_with(" WARN sender: ") && names.contains(&named_here()), "{names}");
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
}

#[test]
fn with_the_pump_the_first_one_asks_and_the_second_one_ends() {
    let (mut child, mut lines) = start("running");
    terminate(&child);
    // Sorted, as the main thread can speak while the handler is still writing.
    let mut said: Vec<String> = lines.by_ref().take(3).map(Result::unwrap).collect();
    said.sort();
    let [line, names, asked] = &said[..] else { panic!("{said:?}") };
    assert!(line.starts_with(" INFO looper: SIGTERM ") && line.contains(&from_here()), "{line}");
    assert!(!line.contains('"'), "{line}");
    assert!(names.starts_with(" INFO sender: ") && names.contains(&named_here()), "{names}");
    assert_eq!(asked, "asked to stop");
    terminate(&child);
    assert_eq!(child.wait().unwrap().code(), Some(1));
}
