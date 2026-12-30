use super::*;

fn pack(major: u32, minor: u32, patch: u32) -> u32 {
    (major << 22) | (minor << 14) | (patch << 6)
}

/// The layout NVIDIA uses, checked against the one line of `vulkaninfo`
/// this project has for it: `driverVersion = 580.82.9.0`.
#[test]
fn nvidia_packs_ten_eight_eight_six_and_not_the_vulkan_ruler() {
    let v = DriverVersion::from_packed(pack(580, 82, 9));
    assert_eq!(v, DriverVersion { major: 580, minor: 82, patch: 9 });
    assert_eq!(v.text(), "580.82.09");
    assert_eq!(DriverVersion::from_packed(pack(550, 120, 0)).text(), "550.120");
}

/// The engine log prints NVIDIA's bits with the standard 10/10/12 ruler.
/// These pairs (the log's figure, then the version the reporter named) come
/// from the Sober corpus.
#[test]
fn the_engine_logs_misread_versions_decode_to_what_reporters_named() {
    // The engine's split: major<<22 | minor<<12 | patch.
    let engine = |a: u32, b: u32, c: u32| (a << 22) | (b << 12) | c;
    assert_eq!(DriverVersion::from_packed(engine(550, 652, 64)).text(), "550.163.01");
    assert_eq!(DriverVersion::from_packed(engine(580, 328, 576)).text(), "580.82.09");
    assert_eq!(DriverVersion::from_packed(engine(610, 172, 128)).text(), "610.43.02");
}

#[test]
fn a_version_round_trips_through_its_text() {
    assert_eq!(DriverVersion::parse("550.163.01"), Some(DriverVersion { major: 550, minor: 163, patch: 1 }));
    assert_eq!(DriverVersion::parse("550.120").map(|v| v.text()), Some("550.120".into()));
    assert_eq!(DriverVersion::parse("550"), None);
    assert_eq!(DriverVersion::parse("550.1.2.3"), None);
    assert_eq!(DriverVersion::parse("abc.def"), None);
}

#[test]
fn only_the_two_reported_series_carry_an_advisory() {
    assert!(driver_advisory(535).is_some());
    assert!(driver_advisory(550).is_some());
    for major in [470, 525, 545, 555, 560, 565, 570, 575, 580, 590, 595, 610] {
        assert!(driver_advisory(major).is_none(), "{major} has no reports behind it");
    }
}

#[test]
fn the_tegra_driver_is_read_as_nvidia_packs_it() {
    assert_eq!(gate(VENDOR_ID, pack(32, 7, 4), None).driver.text(), "32.7.04");
}

#[test]
fn only_nvidias_32_series_has_relaxed_precision_removed() {
    let at = |vendor, major| relaxed_precision_crashes(&gate(vendor, pack(major, 7, 4), None));
    assert!(at(VENDOR_ID, 32));
    assert!(!at(VENDOR_ID, 580));
    assert!(!at(0x1002, 32), "the same number from another vendor means nothing");
}

#[test]
fn relaxed_precision_is_removed_and_nothing_else_is() {
    const HEADER: [u32; 5] = [0x0723_0203, 0x0001_0000, 0, 9, 0];
    let module = |ops: &[&[u32]]| [&HEADER[..], &ops.concat()].concat();
    let relaxed: &[u32] = &[3 << 16 | 71, 4, 0];
    let member_relaxed: &[u32] = &[4 << 16 | 72, 4, 1, 0];
    // `Location 0` and `Offset 0`: a zero operand that is not the decoration.
    let location: &[u32] = &[4 << 16 | 71, 4, 30, 0];
    let offset: &[u32] = &[5 << 16 | 72, 4, 0, 35, 0];
    // Another instruction whose third word is 0, like the decoration's.
    let constant: &[u32] = &[4 << 16 | 43, 2, 0, 0];

    assert_eq!(
        strip_relaxed_precision(&module(&[relaxed, location, member_relaxed, offset, relaxed, constant])),
        Some((module(&[location, offset, constant]), 3))
    );
    assert_eq!(strip_relaxed_precision(&module(&[location, constant])), None, "nothing to remove");
    assert_eq!(strip_relaxed_precision(&module(&[relaxed, &[0]])), None, "a zero length never advances");
    assert_eq!(strip_relaxed_precision(&module(&[relaxed, &[9 << 16 | 71, 4]])), None, "runs past the end");
    assert_eq!(strip_relaxed_precision(&[3 << 16 | 71, 4, 0, 0, 0, 0]), None, "not SPIR-V");
    assert_eq!(strip_relaxed_precision(&HEADER[..3]), None);
}

#[test]
fn the_override_reads_every_spelling_and_ignores_rubbish() {
    let nv = |d| Some(VendorOverride { vendor_id: 0x10de, driver: d });
    assert_eq!(parse_override("0x10de"), nv(None));
    assert_eq!(parse_override("0X10DE"), nv(None));
    assert_eq!(parse_override("10de"), nv(None));
    assert_eq!(parse_override("4318"), nv(None), "four digits and no letter is decimal");
    assert_eq!(parse_override("nvidia"), nv(None));
    assert_eq!(parse_override("0x10de@550.163.01"), nv(Some(DriverVersion { major: 550, minor: 163, patch: 1 })));
    assert_eq!(parse_override("0x1002").map(|o| o.vendor_id), Some(0x1002));
    assert_eq!(parse_override("banana"), None);
    assert_eq!(parse_override("0x10de@x"), None);
    assert_eq!(parse_override(""), None);
}

/// The gate follows the device unless told otherwise, and says when it was
/// told.
#[test]
fn the_gate_reads_the_real_device_and_marks_an_override() {
    let intel = gate(0x8086, pack(25, 0, 0), None);
    assert!(!intel.nvidia() && !intel.overridden);
    let real_nv = gate(0x10de, pack(580, 82, 9), None);
    assert!(real_nv.nvidia() && !real_nv.overridden);
    let forced = gate(0x8086, pack(25, 0, 0), parse_override("nvidia"));
    assert!(forced.nvidia() && forced.overridden);
    let forced_v = gate(0x8086, pack(25, 0, 0), parse_override("nvidia@550.163.01"));
    assert_eq!(forced_v.driver.major, 550);
    // An override that names the vendor the device already has changes
    // nothing and does not claim to.
    assert!(!gate(0x10de, pack(580, 82, 9), parse_override("nvidia")).overridden);
}

#[test]
fn the_identity_line_round_trips_the_vendor_the_gate_used() {
    // Mesa 26.3.3, as Vulkan packs it. NVIDIA's split would read 26.0.192.
    let mesa = (26 << 22) | (3 << 12) | 3;
    for (name, vendor) in [("AMD Radeon RX 6800 XT (RADV NAVI21)", 0x1002), ("NVIDIA (NVK AD107)", 0x10de)] {
        let line = identity_line(name, vendor, 0x73bf, &gate(vendor, mesa, None));
        assert_eq!(vendor_from_identity_line(&line), Some(vendor));
        assert!(line.ends_with(" device 0x73bf driver 26.3.3"), "{line}");
    }

    let nv = gate(0x10de, pack(550, 163, 1), None);
    let line = identity_line("NVIDIA GeForce RTX 4060", 0x10de, 0x2882, &nv);
    assert_eq!(vendor_from_identity_line(&line), Some(0x10de));
    assert!(line.contains("driver 550.163.01"), "{line}");

    // A forced one reads back as the forced vendor, and says it is a test.
    let forced = gate(0x8086, pack(25, 0, 0), parse_override("nvidia@550.163.01"));
    let line = identity_line("Intel(R) Graphics", 0x8086, 0xa7a0, &forced);
    assert_eq!(vendor_from_identity_line(&line), Some(0x10de));
    assert!(line.contains("test only") && line.contains("vendor 0x8086"), "{line}");
    assert_eq!(vendor_from_identity_line("nothing to see"), None);
}

#[test]
fn only_the_reported_codes_are_retried() {
    for rc in [-13, -3, -1_000_000_000] {
        assert!(retryable_present_modes_error(rc), "{rc}");
    }
    // success, incomplete, out of host memory, out of device memory,
    // device lost, out of date.
    for rc in [0, 5, -1, -2, -4, -1_000_001_004] {
        assert!(!retryable_present_modes_error(rc), "{rc}");
    }
}

/// The schedule, watched without waiting for it.
#[test]
fn a_failure_is_asked_again_after_each_delay_until_it_clears() {
    let mut results = vec![-13, -13, 0].into_iter();
    let mut slept = Vec::new();
    let r = retry(|| results.next().unwrap(), |ms| slept.push(ms), retryable_present_modes_error);
    assert_eq!(r, Retried { rc: 0, attempts: 3 });
    assert_eq!(slept, vec![100, 250]);
}

#[test]
fn success_on_the_first_call_never_sleeps() {
    let mut slept = 0;
    let r = retry(|| 0, |_| slept += 1, retryable_present_modes_error);
    assert_eq!(r, Retried { rc: 0, attempts: 1 });
    assert_eq!(slept, 0);
}

#[test]
fn a_failure_that_will_not_clear_stops_after_the_schedule_and_reports_it() {
    let mut calls = 0;
    let mut total = 0;
    let r = retry(
        || {
            calls += 1;
            -13
        },
        |ms| total += ms,
        retryable_present_modes_error,
    );
    assert_eq!(r, Retried { rc: -13, attempts: 5 });
    assert_eq!(calls, 5);
    assert_eq!(total, 1850);
}

#[test]
fn an_error_a_retry_cannot_help_is_returned_at_once() {
    let mut slept = 0;
    let r = retry(|| -4, |_| slept += 1, retryable_present_modes_error);
    assert_eq!(r, Retried { rc: -4, attempts: 1 });
    assert_eq!(slept, 0);
}

#[test]
fn the_kernel_module_version_reads_from_both_spellings() {
    let closed =
        "NVRM version: NVIDIA UNIX x86_64 Kernel Module  550.163.01  Tue Jul  1 12:00:00 UTC 2025\nGCC version:  gcc";
    assert_eq!(parse_kernel_module_version(closed).as_deref(), Some("550.163.01"));
    let open = "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  580.65.06  Release Build  (dvs-builder@U22-I3-B12-04-2)  Tue Jul";
    assert_eq!(parse_kernel_module_version(open).as_deref(), Some("580.65.06"));
    let two = "NVRM version: NVIDIA UNIX x86_64 Kernel Module  550.120  Fri Sep 13 10:10:01 UTC 2024";
    assert_eq!(parse_kernel_module_version(two).as_deref(), Some("550.120"));
    assert_eq!(parse_kernel_module_version("garbage"), None);
    assert_eq!(parse_kernel_module_version(""), None);
}

#[test]
fn a_boolean_module_parameter_is_read_and_anything_else_is_not_guessed() {
    assert_eq!(parse_modeset("Y\n"), Some(true));
    assert_eq!(parse_modeset("1"), Some(true));
    assert_eq!(parse_modeset("N\n"), Some(false));
    assert_eq!(parse_modeset(" 0 "), Some(false));
    assert_eq!(parse_modeset(""), None);
    assert_eq!(parse_modeset("-1"), None);
}

#[test]
fn the_extension_is_named_the_way_flatpak_names_it() {
    assert_eq!(extension_ref("580.65.06"), "org.freedesktop.Platform.GL.nvidia-580-65-06");
    assert_eq!(dashed("550.120"), "550-120");
}

#[test]
fn extension_versions_are_read_off_the_sandbox_directory_names() {
    let dir = std::env::temp_dir().join(format!("cordial-nvidia-gl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for name in ["default", "nvidia-580-65-06", "nvidia-550-120", "vulkan", "nvidia-", "nvidia-x-y", "nvidia-580"] {
        std::fs::create_dir_all(dir.join(name)).unwrap();
    }
    assert_eq!(sandbox_extension_versions(&dir), vec!["550.120".to_string(), "580.65.06".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(sandbox_extension_versions(&dir).is_empty(), "a missing directory is empty, not a panic");
}

#[test]
fn the_flatpak_check_only_speaks_when_there_is_a_mismatch() {
    let found = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(flatpak_gl(false, Some("580.65.06"), &[]), FlatpakGl::NotFlatpak);
    assert_eq!(flatpak_gl(true, None, &found(&["580.65.06"])), FlatpakGl::NoNvidiaModule);
    assert_eq!(flatpak_gl(true, Some("580.65.06"), &found(&["580.65.06"])), FlatpakGl::Matches("580.65.06".into()));
    assert_eq!(flatpak_gl(true, Some("580.65.06"), &[]), FlatpakGl::Missing { host: "580.65.06".into() });
    assert_eq!(
        flatpak_gl(true, Some("580.95.05"), &found(&["580.65.06"])),
        FlatpakGl::Different { host: "580.95.05".into(), found: found(&["580.65.06"]) }
    );
    // The comparison is on Flatpak's spelling, not the dots.
    assert!(matches!(flatpak_gl(true, Some("550.120"), &found(&["550.120"])), FlatpakGl::Matches(_)));

    assert!(FlatpakGl::NotFlatpak.advice().is_none());
    assert!(FlatpakGl::NoNvidiaModule.advice().is_none());
    assert!(FlatpakGl::Matches("580.65.06".into()).advice().is_none());
    let text = FlatpakGl::Missing { host: "580.65.06".into() }.advice().unwrap();
    assert!(text.contains("org.freedesktop.Platform.GL.nvidia-580-65-06"), "{text}");
}

#[test]
fn the_diagnostics_line_says_unknown_things_plainly_and_never_blank() {
    assert_eq!(graphics_line_for(None, &FlatpakGl::NoNvidiaModule), "no NVIDIA kernel module loaded");
    assert_eq!(graphics_line_for(Some("580.65.06"), &FlatpakGl::NotFlatpak), "NVIDIA 580.65.06 (kernel module)");
    let line = graphics_line_for(Some("580.65.06"), &FlatpakGl::Missing { host: "580.65.06".into() });
    assert!(line.contains("NO matching"), "{line}");
    let line = graphics_line_for(Some("550.163.01"), &FlatpakGl::NotFlatpak);
    assert!(line.contains("reported to crash"), "{line}");
    assert!(!graphics_line_for(Some("580.65.06"), &FlatpakGl::NotFlatpak).contains("reported to crash"));
}

fn client_output(vendor: u32, extra: &str) -> String {
    let g = gate(vendor, pack(550, 163, 1), None);
    format!("noise\n{}\n{extra}\nmore noise\n", identity_line("some gpu", vendor, 0x1234, &g))
}

/// **The hint is silent for anyone whose renderer was not NVIDIA's**, however
/// alarming the rest of the log is.
#[test]
fn the_crash_hint_is_gated_on_the_device_the_client_reported() {
    let oom = "RBXCRASH: OutOfMemoryGraphics";
    assert!(crash_hint(&client_output(0x10de, oom)).is_some());
    assert_eq!(crash_hint(&client_output(0x8086, oom)), None);
    assert_eq!(crash_hint(&client_output(0x1002, oom)), None);
    assert_eq!(crash_hint(&format!("{oom}\n")), None, "no identity line, no hint");
}

#[test]
fn each_signature_gets_its_own_sentence_and_a_quiet_log_gets_none() {
    assert_eq!(crash_hint(&client_output(0x10de, "nothing wrong")), None);
    let a = crash_hint(&client_output(0x10de, ADVISORY_MARKER)).unwrap();
    assert!(a.contains("535 and 550"), "{a}");
    let p = crash_hint(&client_output(0x10de, PRESENT_MODES_GAVE_UP_MARKER)).unwrap();
    assert!(p.contains("present modes"), "{p}");
    // The engine's own line is enough on its own: a log from a build without
    // the retry, or one where it never ran, reads the same.
    let e = crash_hint(&client_output(
        0x10de,
        "[FLog::Graphics] VULKAN ERROR: vkGetPhysicalDeviceSurfacePresentModesKHR(physicalDevice, wd.presentationSurface, &modeCount, nullptr) returned -13 (Unhandled error)",
    ))
    .unwrap();
    assert!(e.contains("present modes"), "{e}");
    let o = crash_hint(&client_output(0x10de, "RBXCRASH: OutOfMemory (Failed to allocate)")).unwrap();
    assert!(o.contains("graphics memory"), "{o}");
    assert!(a.contains(DOC_URL) && p.contains(DOC_URL) && o.contains(DOC_URL));
}
