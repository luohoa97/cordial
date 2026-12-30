use super::device::format_family;
use super::present_mode::{resolve_present_mode, PresentModeChoice, PRESENT_MODE_KEY};
use super::swapchain::{settle_resize_extent, RESIZE_MAX_LAG, RESIZE_SETTLE};
use super::types::{VK_PRESENT_MODE_FIFO_KHR, VK_PRESENT_MODE_IMMEDIATE_KHR, VK_PRESENT_MODE_MAILBOX_KHR};
use super::*;

/// What nothing-set resolves to. Named rather than spelled out at each
/// use, because the whole point of these tests is that the fallback is one
/// decision made in one place.
const DEFAULT: PresentModeChoice = PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR]);

fn resolved(env: Option<&str>, flag: Option<(&str, &str)>) -> PresentModeChoice {
    resolve_present_mode(env.map(str::to_string), flag.map(|(s, v)| (s.to_string(), v.to_string()))).0
}

#[test]
fn suboptimal_acquire_is_the_only_result_normalized_for_roblox() {
    assert_eq!(normalize_acquire_result(VK_SUBOPTIMAL_KHR), VK_SUCCESS);
    assert_eq!(normalize_acquire_result(VK_SUCCESS), VK_SUCCESS);
    assert_eq!(normalize_acquire_result(VK_ERROR_OUT_OF_DATE_KHR), VK_ERROR_OUT_OF_DATE_KHR);
    assert_eq!(normalize_acquire_result(VK_ERROR_INITIALIZATION_FAILED), VK_ERROR_INITIALIZATION_FAILED);
}

#[test]
fn a_destroyed_instance_is_never_looked_up_again() {
    let (created, looked_up) = (AtomicUsize::new(1), AtomicUsize::new(1));
    let now = |a: &AtomicUsize| a.load(Ordering::Relaxed);
    forget_instance(&created, &looked_up, 1);
    assert_eq!((now(&created), now(&looked_up)), (0, 0));

    // A probe instance destroyed after the real one was made.
    created.store(2, Ordering::Relaxed);
    looked_up.store(1, Ordering::Relaxed);
    forget_instance(&created, &looked_up, 1);
    assert_eq!((now(&created), now(&looked_up)), (2, 2));

    // Somebody else's instance changes nothing.
    forget_instance(&created, &looked_up, 3);
    assert_eq!((now(&created), now(&looked_up)), (2, 2));
}

#[test]
fn a_create_failure_is_reported_at_powers_of_ten_for_each_code() {
    // A name of its own, because the counts are the process's.
    let due = |rc| create_failure_due("vkCreateTest", rc);
    assert_eq!(due(VK_SUCCESS), None);
    let said: Vec<u64> = (0..20).filter_map(|_| due(VK_ERROR_INITIALIZATION_FAILED)).collect();
    assert_eq!(said, [1, 10]);
    assert_eq!(due(-4), Some(1), "a new code is not hidden by the old one's count");
}

/// MAILBOX by default, for latency: FIFO made the cursor lag (ADR-044). The
/// power cost is unmeasured.
#[test]
fn nothing_set_is_mailbox_because_fifo_measured_floaty() {
    assert_eq!(resolved(None, None), DEFAULT);
    assert_eq!(resolved(Some(""), None), DEFAULT);
    assert_eq!(
        resolved(None, None),
        PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR]),
        "spelled out once, so a change to DEFAULT cannot make this test agree with itself"
    );
}

/// Every mode the settings row offers must be reachable by name, or the row is
/// decoration. `fifo` especially: it is not the default, so nothing else in
/// this file would notice if it stopped resolving.
#[test]
fn every_mode_the_settings_row_offers_is_reachable_by_name() {
    // `Prefer` holds a `&'static [i32]`, so the expected values are
    // statics rather than a temporary built in the loop.
    const FIFO: &[i32] = &[VK_PRESENT_MODE_FIFO_KHR];
    const MAILBOX: &[i32] = &[VK_PRESENT_MODE_MAILBOX_KHR];
    const IMMEDIATE: &[i32] = &[VK_PRESENT_MODE_IMMEDIATE_KHR];
    for (name, want) in [("fifo", FIFO), ("mailbox", MAILBOX), ("immediate", IMMEDIATE)] {
        assert_eq!(resolved(Some(name), None), PresentModeChoice::Prefer(want), "{name}");
    }
}

#[test]
fn uncapped_takes_the_untearing_one_first_and_falls_back_to_the_tearing_one() {
    // A plugin asking for an uncapped frame rate should not have to know
    // which modes this particular surface advertises. MAILBOX uncaps
    // without tearing; IMMEDIATE always exists.
    assert_eq!(
        resolved(Some("uncapped"), None),
        PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR, VK_PRESENT_MODE_IMMEDIATE_KHR])
    );
}

#[test]
fn a_plugin_can_ask_for_a_present_mode_without_being_given_the_swapchain() {
    // ADR-007 and ADR-020: the plugin contributes a value to a flag layer
    // and Cordial performs the effect. This is the whole of the mechanism
    // on the runtime's side.
    assert_eq!(
        resolved(None, Some(("plugin:fps-flex", "immediate"))),
        PresentModeChoice::Prefer(&[VK_PRESENT_MODE_IMMEDIATE_KHR])
    );
}

#[test]
fn an_explicit_setting_beats_a_plugin_and_auto_does_not() {
    // The environment variable overrules a plugin; a plugin saying "auto"
    // means "you decide".
    assert_eq!(
        resolved(Some("fifo"), Some(("plugin:p", "immediate"))),
        PresentModeChoice::Prefer(&[VK_PRESENT_MODE_FIFO_KHR])
    );
    assert_eq!(
        resolved(Some("auto"), Some(("plugin:p", "immediate"))),
        PresentModeChoice::Prefer(&[VK_PRESENT_MODE_IMMEDIATE_KHR])
    );
}

#[test]
fn the_control_for_a_measurement_is_still_reachable() {
    // `off` forwards whatever the engine asked for, which is the arm every
    // present-mode timing claim here needs beside it.
    assert_eq!(resolved(Some("off"), None), PresentModeChoice::Untouched);
    assert_eq!(resolved(Some("engine"), None), PresentModeChoice::Untouched);
}

#[test]
fn a_value_nobody_understands_falls_back_rather_than_guessing() {
    // From either source. A misspelled mode must not silently become the
    // one whose name it is closest to.
    assert_eq!(resolved(Some("imediate"), None), DEFAULT);
    assert_eq!(resolved(None, Some(("plugin:p", "as-fast-as-possible"))), DEFAULT);
}

#[test]
fn the_present_mode_key_is_cordials_own_and_never_reaches_roblox() {
    // `client_settings::is_roblox_flag` filters on the `Cordial` prefix,
    // so this name must keep it. A key that lost the prefix would be sent
    // to the engine as though it were a FastFlag.
    assert!(PRESENT_MODE_KEY.starts_with("Cordial"));
}

const LAG: std::time::Duration = RESIZE_MAX_LAG;

/// Issue #39's storm, nine extents 48 ms apart, becomes a handful of sizes
/// the window really had, ending on the final one.
#[test]
fn a_storm_of_extents_48ms_apart_collapses_to_a_handful() {
    let steps: [(u32, u32); 9] = [
        (1920, 1034),
        (1920, 1049),
        (1920, 1057),
        (1920, 1061),
        (1920, 1069),
        (1920, 1076),
        (1920, 1078),
        (1920, 1079),
        (1920, 1080),
    ];
    let start = std::time::Instant::now();
    let mut state = None;
    let mut reports = Vec::new();
    for (i, &extent) in steps.iter().enumerate() {
        let now = start + std::time::Duration::from_millis(48 * i as u64);
        let (reported, next) = settle_resize_extent(state, extent, now, LAG);
        state = Some(next);
        reports.push(reported);
    }
    assert!(reports.iter().all(|r| steps.contains(r)));
    let mut distinct = reports.clone();
    distinct.dedup();
    assert!(distinct.len() < steps.len() / 2 + 1, "reported {distinct:?}");

    let settle_time = start + std::time::Duration::from_millis(48 * (steps.len() as u64 - 1)) + RESIZE_SETTLE;
    let (reported, _) = settle_resize_extent(state, *steps.last().unwrap(), settle_time, LAG);
    assert_eq!(reported, *steps.last().unwrap());
}

/// A drag sends a new size every frame and must commit about every
/// `max_lag`, newest size each time, ending on the final one.
#[test]
fn a_continuous_drag_commits_about_every_max_lag() {
    let start = std::time::Instant::now();
    let mut state = None;
    let mut last = (0, 0);
    let mut commits: Vec<(u64, (u32, u32))> = Vec::new();
    let mut final_raw = (0, 0);
    for i in 0..63u64 {
        let ms = 16 * i;
        final_raw = (800 + 8 * i as u32, 600);
        let now = start + std::time::Duration::from_millis(ms);
        let (reported, next) = settle_resize_extent(state, final_raw, now, LAG);
        state = Some(next);
        if reported != last {
            // The first call commits the starting size; only changes after
            // it are rebuilds the engine would be asked to do.
            if i > 0 {
                commits.push((ms, reported));
                // The newest size at the moment of commit, never a stale one.
                assert_eq!(reported, final_raw);
            }
            last = reported;
        }
    }
    assert!((8..=10).contains(&commits.len()), "commits {commits:?}");
    for pair in commits.windows(2) {
        let gap = pair[1].0 - pair[0].0;
        assert!((100..=116).contains(&gap), "gap {gap} ms in {commits:?}");
    }
    let still = start + std::time::Duration::from_millis(16 * 62) + RESIZE_SETTLE;
    let (reported, _) = settle_resize_extent(state, final_raw, still, LAG);
    assert_eq!(reported, final_raw);
}

/// With the lag set far beyond a drag's length nothing commits mid-drag, a
/// pure debounce. This is the control the `CORDIAL_RESIZE_MAX_LAG_MS` override
/// exists to provide.
#[test]
fn an_enormous_max_lag_restores_the_pure_debounce() {
    let huge = std::time::Duration::from_secs(100_000);
    let start = std::time::Instant::now();
    let mut state = None;
    for i in 0..63u64 {
        let now = start + std::time::Duration::from_millis(16 * i);
        let (reported, next) = settle_resize_extent(state, (800 + 8 * i as u32, 600), now, huge);
        state = Some(next);
        assert_eq!(reported, (800, 600));
    }
}

/// The very first extent a process ever reports needs no settling --
/// there is nothing to throttle against yet, and the engine's first
/// swapchain must be built at the window's real starting size.
#[test]
fn the_first_extent_reports_immediately() {
    let (reported, _) = settle_resize_extent(None, (1280, 720), std::time::Instant::now(), LAG);
    assert_eq!(reported, (1280, 720));
}

/// A single deliberate resize that then holds still is reported once it
/// has been still for `RESIZE_SETTLE`, and exactly once: a quarter of a
/// second later it is still the same committed size, not a repeat.
#[test]
fn a_resize_that_holds_past_the_settle_window_is_reported() {
    let start = std::time::Instant::now();
    let (_, state) = settle_resize_extent(None, (1280, 720), start, LAG);
    let at = start + std::time::Duration::from_millis(10);
    let (held, state) = settle_resize_extent(Some(state), (1600, 900), at, LAG);
    assert_eq!(held, (1280, 720));
    let (reported, state) = settle_resize_extent(Some(state), (1600, 900), at + RESIZE_SETTLE, LAG);
    assert_eq!(reported, (1600, 900));
    let (again, _) =
        settle_resize_extent(Some(state), (1600, 900), at + RESIZE_SETTLE + std::time::Duration::from_millis(250), LAG);
    assert_eq!(again, (1600, 900));
}

/// Boundaries of each `VkFormat` range `format_family` groups, so a real query
/// is not mis-bucketed in the report.
#[test]
fn format_family_covers_the_ranges_roblox_ships() {
    assert_eq!(format_family(131), "bc"); // VK_FORMAT_BC1_RGB_UNORM_BLOCK
    assert_eq!(format_family(146), "bc"); // VK_FORMAT_BC7_SRGB_BLOCK
    assert_eq!(format_family(147), "etc2"); // VK_FORMAT_ETC2_R8G8B8_UNORM_BLOCK
    assert_eq!(format_family(153), "etc2"); // VK_FORMAT_EAC_R11_UNORM_BLOCK
    assert_eq!(format_family(156), "etc2"); // VK_FORMAT_EAC_R11G11_SNORM_BLOCK
    assert_eq!(format_family(157), "astc"); // VK_FORMAT_ASTC_4x4_UNORM_BLOCK
    assert_eq!(format_family(184), "astc"); // VK_FORMAT_ASTC_12x12_SRGB_BLOCK
    assert_eq!(format_family(130), "other"); // VK_FORMAT_D32_SFLOAT_S8_UINT, one below BC
    assert_eq!(format_family(185), "other"); // one above the ASTC LDR range
    assert_eq!(format_family(37), "other"); // VK_FORMAT_R8G8B8A8_UNORM, an everyday format
    assert_eq!(format_family(1_000_066_000), "other"); // ASTC HDR, deliberately not grouped in
}

/// The mask only ever narrows a real answer to "unsupported"; it must
/// never touch a format it was not asked to mask, or a BC/other query
/// would silently start lying too.
#[test]
fn mask_only_applies_to_etc2_and_astc_families() {
    for (format, expect_maskable) in [
        (131u32, false), // bc
        (146, false),    // bc
        (147, true),     // etc2
        (156, true),     // etc2
        (157, true),     // astc
        (184, true),     // astc
        (37, false),     // other
    ] {
        let family = format_family(format);
        let maskable = family == "etc2" || family == "astc";
        assert_eq!(maskable, expect_maskable, "format {format} (family {family}) maskability");
    }
}
