//! A client refused its profile says what holds it, and not on a line that log
//! reports send (ADR-101).

#[test]
fn what_holds_the_profile_is_named_outside_log_reports_only() {
    let data = std::env::temp_dir().join(format!("cordial-refusal-{}", std::process::id()));
    let profile = data.join("cordial/profiles/held");
    std::fs::create_dir_all(&profile).unwrap();
    let lock = std::fs::File::create(profile.join(".lock")).unwrap();
    lock.try_lock().unwrap();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cordial-run"))
        .args(["--profile", "held", "--lib-dir", "/nonexistent"])
        .env("XDG_DATA_HOME", &data)
        .env("XDG_CONFIG_HOME", data.join("config"))
        .env("XDG_CACHE_HOME", data.join("cache"))
        .env_remove("CORDIAL_PROFILE_ROOT")
        .env_remove("CORDIAL_LOG")
        .output()
        .unwrap();
    std::fs::remove_dir_all(&data).unwrap();

    let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{said}");
    let named: Vec<&str> = said.lines().filter(|line| line.contains("profile_refusal-")).collect();
    assert!(matches!(named[..], [line] if line.contains("ERROR profile: ")), "{said}");
    assert!(said.contains("WARN launch: the profile could not be opened"), "{said}");
}
