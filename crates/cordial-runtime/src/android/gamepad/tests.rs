use super::{enabled_for, free_slot, js_node, release_held, withdraw, Pad};

fn pad(id: i32, announced: bool) -> Pad {
    // A real file descriptor that never produces an event; `withdraw` only
    // drops it, which is what letting go of a device is.
    Pad {
        id,
        node: id,
        file: std::fs::File::open("/dev/null").unwrap(),
        announced,
        layout: super::Layout::standard(),
        sticks: super::AxisState::default(),
        held: 0,
    }
}

/// joydev answers an overflowed queue with the pad's state as init records,
/// and a stick let go among the dropped events is said nowhere else.
#[test]
fn a_stick_or_hat_resent_as_an_init_record_is_followed() {
    use std::io::Write;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    let resend = |announced: bool| {
        let (mut kernel, node) = UnixStream::pair().unwrap();
        node.set_nonblocking(true).unwrap();
        // Left stick and D-pad back at rest, right stick pushed: type 0x82.
        for (index, value) in [(0u8, 0i16), (6, 0), (3, 32767)] {
            let v = value.to_le_bytes();
            kernel.write_all(&[0, 0, 0, 0, v[0], v[1], 0x82, index]).unwrap();
        }
        let mut p = Pad { file: std::fs::File::from(OwnedFd::from(node)), ..pad(0, announced) };
        p.sticks.left = (1.0, 0.0);
        p.sticks.hat = (-1.0, 0.0);
        assert!(super::drain(&mut p));
        (p.sticks.left.0, p.sticks.hat.0, p.sticks.right.0)
    };
    assert_eq!(resend(true), (0.0, 0.0, 1.0));
    // Before the announcement an init record only declares the axis.
    assert_eq!(resend(false), (1.0, -1.0, 0.0));
}

/// The case that motivated reading the directory: the one node a launcher
/// left visible is not `js0`..`js3`, and has to be found and given a small
/// engine id regardless.
#[test]
fn a_pad_on_a_high_node_is_a_node_and_gets_a_small_device_id() {
    assert_eq!(js_node("js5"), Some(5));
    assert_eq!(js_node("js12"), Some(12));
    assert_eq!(js_node("js0"), Some(0));
    for not in ["js", "jsx", "js-1", "event5", "mouse0", "js1a", " js1", ""] {
        assert_eq!(js_node(not), None, "{not:?}");
    }

    let mut pads = Vec::new();
    assert_eq!(free_slot(&pads), 0);
    pads.push(Pad { node: 5, ..pad(0, false) });
    assert_eq!(free_slot(&pads), 1, "a second pad takes the next slot, not its node number");
    pads.push(Pad { node: 9, ..pad(1, false) });
    pads.remove(0);
    assert_eq!(free_slot(&pads), 0, "a freed slot is reused, so ids stay small");
}

/// **Switching the controllers off has to tell the engine**, or it keeps
/// pads that never move. Only the pads it was told about get a disconnect.
#[test]
fn switching_off_disconnects_each_announced_pad_once_and_lets_go_of_all() {
    let mut pads = vec![pad(0, true), pad(1, false), pad(2, true)];
    let mut told = Vec::new();
    let n = withdraw(&mut pads, |_, _, _| {}, |id| told.push(id));
    assert_eq!(told, vec![0, 2], "pad 1 was never announced, so the engine has never heard of it");
    assert_eq!(n, 2);
    assert!(pads.is_empty(), "the device files are released, not kept open while off");

    // Control: nothing held, nothing sent. A second tick while still off is
    // a no-op rather than a second disconnect for the same ids.
    let mut again = Vec::new();
    assert_eq!(withdraw(&mut pads, |_, _, _| {}, |id| again.push(id)), 0);
    assert!(again.is_empty());
}

/// An unplug gets releases from the kernel but a settings toggle does not.
/// The release must reach the engine before the disconnect, as the id may be
/// reused.
#[test]
fn a_button_held_when_the_pad_goes_away_is_released_before_the_disconnect() {
    let mut held = pad(3, true);
    // Indices 0 and 2 down, 1 up: only the two down ones may be released.
    held.held = 0b101;
    let mut pads = vec![held];
    // One log behind a `RefCell` because `withdraw` takes both callbacks at
    // once and the ordering between them is the point.
    let log = std::cell::RefCell::new(Vec::<String>::new());
    withdraw(
        &mut pads,
        |id, key, action| log.borrow_mut().push(format!("button {id} {key} {action}")),
        |id| log.borrow_mut().push(format!("disconnect {id}")),
    );
    assert_eq!(
        log.into_inner(),
        vec![
            // The standard layout's buttons 0 and 2 are KEYCODE_BUTTON_A
            // and _C; ACTION_UP is 1.
            "button 3 96 1".to_string(),
            "button 3 98 1".to_string(),
            "disconnect 3".to_string(),
        ],
        "the held buttons are released, once each, before the disconnect"
    );
    assert!(pads.is_empty());
}

/// The release loop is driven by the bitmask, not by the layout, so an
/// index the layout cannot name is skipped rather than sent as a wrong key.
#[test]
fn release_held_sends_one_up_per_named_button_and_clears_the_mask() {
    let mut p = pad(1, true);
    p.held = (1 << 20) | 1; // index 0, and one past the standard table's 15
    let mut calls: Vec<(i32, i32, i32)> = Vec::new();
    release_held(&mut p, &mut |id, key, action| calls.push((id, key, action)));
    assert_eq!(calls, vec![(1, 96, super::ACTION_UP)], "only the named button is sent");
    assert_eq!(p.held, 0, "cleared, so a second path cannot release the same button twice");

    // Control: nothing held, nothing sent.
    let mut again = Vec::new();
    release_held(&mut p, &mut |id, key, action| again.push((id, key, action)));
    assert!(again.is_empty());
}

/// The bitmask has to follow the events the engine is sent, in both
/// directions, or the release on the way out names the wrong buttons.
#[test]
fn a_button_bit_follows_the_press_and_the_release() {
    use super::track_button;
    let mut held = 0u32;
    track_button(&mut held, 0, true);
    assert_eq!(held, 1, "button 0 down is bit 0");
    track_button(&mut held, 3, true);
    assert_eq!(held, 0b1001);
    track_button(&mut held, 0, false);
    assert_eq!(held, 0b1000, "only the button that came up is cleared");
    track_button(&mut held, 3, false);
    assert_eq!(held, 0);
    // Control: an index past the mask cannot set a bit, and must not wrap
    // into one that a release would then send for the wrong button.
    track_button(&mut held, 32, true);
    track_button(&mut held, 255, true);
    assert_eq!(held, 0);
}

/// The init burst is the pad's state at open, and the pressed buttons are
/// the part of it that has to reach the engine -- a pad re-opened under a
/// finger must not be out of step with it. Zero values and axes are dropped.
#[test]
fn an_init_burst_replays_only_the_buttons_that_are_down() {
    use super::{replay_init, JS_EVENT_BUTTON};
    assert_eq!(replay_init(0, 2, 1), Some((JS_EVENT_BUTTON, 2, 1)));
    assert_eq!(replay_init(0, 2, 0), None, "a button that is up at open needs no release sent");
}

/// joydev drops its queue on overflow and sends the pad's state again as init
/// records. A release lost that way is only in that second burst.
#[test]
fn a_release_lost_to_a_joydev_overflow_is_taken_from_the_resent_state() {
    use super::{drain, JS_EVENT_BUTTON, JS_EVENT_INIT};
    use std::io::Write;
    let (ours, mut kernel) = std::os::unix::net::UnixStream::pair().unwrap();
    ours.set_nonblocking(true).unwrap();
    let mut p = pad(0, false);
    p.file = std::fs::File::from(std::os::fd::OwnedFd::from(ours));
    let mut send = |kind: u8, index: u8, value: i16| {
        let v = value.to_ne_bytes();
        kernel.write_all(&[0, 0, 0, 0, v[0], v[1], kind, index]).unwrap();
    };

    send(JS_EVENT_BUTTON | JS_EVENT_INIT, 0, 0);
    send(JS_EVENT_BUTTON | JS_EVENT_INIT, 1, 0);
    assert!(drain(&mut p));
    assert!(p.announced);
    send(JS_EVENT_BUTTON, 0, 1);
    assert!(drain(&mut p));
    assert_eq!(p.held, 0b01, "control: an ordinary press is recorded");

    // Button 0 came up and button 1 went down while nobody was reading.
    send(JS_EVENT_BUTTON | JS_EVENT_INIT, 0, 0);
    send(JS_EVENT_BUTTON | JS_EVENT_INIT, 1, 1);
    assert!(drain(&mut p));
    assert_eq!(p.held, 0b10, "both changes are taken from the re-sent state");
}

/// The setting switches in both directions, and the launch environment only
/// seeds it.
#[test]
fn the_switch_can_be_turned_off_and_back_on_after_it_was_seeded() {
    use super::{current_enabled, set_enabled, SWITCH, SWITCH_UNSET, TEST_GUARD};
    use std::sync::atomic::Ordering;
    let _g = TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    SWITCH.store(SWITCH_UNSET, Ordering::Relaxed);
    let seeded = current_enabled();
    set_enabled(!seeded);
    assert_eq!(current_enabled(), !seeded, "the seed must not win over a later change");
    set_enabled(seeded);
    assert_eq!(current_enabled(), seeded);
    // Leave it on, the default, for anything that runs after.
    set_enabled(true);
}

/// The masks are real, from `/sys/class/input/*/capabilities/key`. `keyd
/// virtual pointer` declares only `BTN_LEFT..BTN_TASK` (0x110..0x117).
#[test]
fn a_virtual_mouse_that_became_a_js_node_is_not_a_controller() {
    use super::declares_a_gamepad_button;
    // keyd virtual pointer: 0xff0000 in the 0x100..0x13f word.
    assert!(!declares_a_gamepad_button("ff0000 0 0 0 0"));
    // An ordinary keyboard: KEY_A and friends, nothing above 0xff.
    assert!(!declares_a_gamepad_button("10000 0 0 0 0 0 0 ffffffffffffffff fffffffffffffffe"));
    // Nothing at all.
    assert!(!declares_a_gamepad_button("0 0 0 0 0"));
    assert!(!declares_a_gamepad_button(""));
}

#[test]
fn a_motherboards_lighting_chip_is_not_a_controller() {
    use super::{is_known_not_a_controller, DeviceId};
    assert!(is_known_not_a_controller(&DeviceId { vendor: 0x26ce, product: 0x01a2, version: 0x0110 }));
    assert!(!is_known_not_a_controller(&DeviceId { vendor: 0x045e, product: 0x028e, version: 0x0114 }));
}

/// joydev indexes what a pad declares, not what a standard pad has (#113).
/// The masks are what the kernel publishes for each shape of pad.
#[test]
fn indices_follow_what_the_pad_declares_not_the_standard_layout() {
    use super::{axis_code, button_keycode, Layout};
    // An xpad-style Xbox pad: X Y Z RX RY RZ and the hat; no BTN_C, no BTN_Z.
    //   abs 0x3003f = bits 0-5 and 16-17.
    //   key: bits 0x130,0x131,0x133,0x134,0x136,0x137,0x13a-0x13e.
    let xbox_abs = "3003f";
    let xbox_key = {
        // Bits 0x100..0x13f live in the fifth 64-bit word from the bottom.
        let mut word = 0u64;
        for b in [0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13a, 0x13b, 0x13c, 0x13d, 0x13e] {
            word |= 1 << (b - 0x100);
        }
        format!("0 0 {word:x} 0 0 0 0")
    };
    let xbox = Layout::from_capabilities(&xbox_key, xbox_abs);
    assert_eq!(xbox.axes, [0, 1, 17, 11, 14, 18, 15, 16].map(Some), "a full pad is the standard axis order");
    assert_eq!(
        xbox.buttons,
        [96, 97, 99, 100, 102, 103, 109, 108, 110, 106, 107].map(Some),
        "without BTN_C the third button is X"
    );
    // The standard-pad table calls index 2 BUTTON_C, which is wrong for this pad.
    assert_eq!(button_keycode(2), Some(98));
    assert_ne!(xbox.button(2), button_keycode(2));

    // A pad with digital triggers: no ABS_Z, no ABS_RZ. Right stick is 2 and 3.
    //   abs: X Y RX RY and the hat = bits 0,1,3,4,16,17 = 0x3001b.
    let digital = Layout::from_capabilities(&xbox_key, "3001b");
    assert_eq!(digital.axis(2), Some(11), "the right stick's horizontal axis is AXIS_Z");
    assert_eq!(digital.axis(3), Some(14), "and its vertical axis is AXIS_RZ");
    assert_eq!(digital.axis(4), Some(15));
    // The standard-pad table would send that stick into the left trigger.
    assert_eq!(axis_code(2), Some(17));
}

/// The AYN Odin 3's own pad (#113): six axes in the Linux convention, so the
/// masks already give the right answer, and a D-pad of four buttons with no
/// hat.
#[test]
fn a_pad_with_a_button_dpad_and_no_hat_gets_dpad_keys() {
    use super::Layout;
    // Bits 0x130.. in the fifth word from the bottom, 0x220.. in the ninth.
    let mut words = [0u64; 9];
    for b in [0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13a, 0x13b, 0x13c, 0x13d, 0x13e] {
        words[b / 64] |= 1 << (b % 64);
    }
    for b in [0x220, 0x221, 0x222, 0x223] {
        words[b / 64] |= 1 << (b % 64);
    }
    let key = words.iter().rev().map(|w| format!("{w:x}")).collect::<Vec<_>>().join(" ");
    let odin = Layout::from_capabilities(&key, "3f");
    assert_eq!(
        odin.buttons,
        [96, 97, 99, 100, 102, 103, 109, 108, 110, 106, 107, 19, 20, 21, 22].map(Some),
        "the D-pad follows the face and shoulder buttons in joydev's order"
    );
    assert_eq!(odin.axes, [0, 1, 17, 11, 14, 18].map(Some), "the sticks were already right");
}

/// A four-axis pad has no triggers to put on Z and RZ.
#[test]
fn z_and_rz_are_the_right_stick_when_rx_and_ry_are_absent() {
    use super::Layout;
    // X Y Z RZ and a hat: bits 0, 1, 2, 5, 16, 17.
    let old_style = Layout::from_capabilities("", "30027");
    assert_eq!(old_style.axes, [0, 1, 11, 14, 15, 16].map(Some));
    // Control: add RX and RY and the same two axes are the triggers again.
    let full = Layout::from_capabilities("", "3003f");
    assert_eq!(full.axes[2], Some(17));
    assert_eq!(full.axes[5], Some(18));
}

/// An Xbox Series pad over Bluetooth reports its triggers as the brake and
/// accelerator pedals, with the right stick on Z and RZ.
#[test]
fn triggers_reported_as_gas_and_brake_are_triggers() {
    use super::Layout;
    // X Y Z RZ, GAS, BRAKE and a hat: bits 0, 1, 2, 5, 9, 10, 16, 17.
    let layout = Layout::from_capabilities("", "30627");
    assert_eq!(layout.axes, [0, 1, 11, 14, 18, 17, 15, 16].map(Some), "GAS is the right trigger, BRAKE the left");
    // With RX and RY the triggers are Z and RZ, and the pedals are left out.
    let both = Layout::from_capabilities("", "3063f");
    assert_eq!(both.axes, [Some(0), Some(1), Some(17), Some(11), Some(14), Some(18), None, None, Some(15), Some(16)]);
}

/// The one table entry, and the version that decides which driver's layout
/// it is.
#[test]
fn a_dualshock_4_on_the_old_driver_has_its_right_stick_on_z_and_rz() {
    use super::layout::quirk_for;
    use super::{DeviceId, Layout};
    let sony = |version| DeviceId { vendor: 0x054c, product: 0x05c4, version };
    let quirk = quirk_for(&sony(0x0111)).expect("hid-sony reports version 0x0111");
    let mut layout = Layout::from_capabilities("", "3003f");
    assert_eq!(layout.axes[2], Some(17), "before the entry, Z is a trigger");
    assert!(!quirk.axes.is_empty());
    layout.apply_ids(&sony(0x0111));
    assert_eq!(layout.axes, [0, 1, 11, 17, 18, 14, 15, 16].map(Some), "Z/RZ are the stick, RX/RY the triggers");
    assert!(quirk_for(&sony(0x8111)).is_none(), "hid-playstation uses the Linux convention");
    assert!(quirk_for(&DeviceId { vendor: 0x045e, product: 0x028e, version: 0x0114 }).is_none());
    assert!(quirk_for(&DeviceId { vendor: 0x054c, product: 0x0ce6, version: 0x0111 }).is_none());
}

#[test]
fn the_axis_override_names_a_pair_per_comma_and_says_what_it_cannot_read() {
    use super::layout::parse_axis_overrides as parse;
    use super::Layout;
    assert_eq!(parse("z=rz, rz=z").unwrap(), vec![(2, Some(14)), (5, Some(11))]);
    assert_eq!(parse("rx=ltrigger,0x10=none,4=18").unwrap(), vec![(3, Some(17)), (16, None), (4, Some(18))]);
    assert_eq!(parse("").unwrap(), vec![]);
    assert!(parse("z").unwrap_err().contains("abs=android"));
    assert!(parse("q=x").unwrap_err().contains("not a Linux axis"));
    assert!(parse("x=banana").unwrap_err().contains("not an Android axis"));

    let mut layout = Layout::from_capabilities("", "3f");
    for (abs, to) in parse("z=rz,rz=z").unwrap() {
        layout.remap_axis(abs, to);
    }
    assert_eq!(layout.axes, [0, 1, 14, 11, 14, 11].map(Some), "applied by Linux code, Z and RZ now both sticks");
    layout.remap_axis(0x30, Some(5));
    assert_eq!(layout.axes.len(), 6, "an axis the pad does not have is ignored");
}

/// Unreadable capabilities must not turn a pad into nothing.
#[test]
fn an_unreadable_capability_mask_falls_back_to_the_standard_layout() {
    use super::Layout;
    let standard = Layout::standard();
    assert_eq!(standard.buttons.len(), 15);
    assert_eq!(standard.axes.len(), 8);
    assert_eq!(standard.button(0), Some(96));
    assert_eq!(standard.axis(3), Some(11));
    // A mask that parses to nothing is an empty pad, not a crash.
    let none = Layout::from_capabilities("", "");
    assert!(none.buttons.is_empty() && none.axes.is_empty());
}

/// BTN_SOUTH (0x130) is what a modern gamepad declares and BTN_TRIGGER
/// (0x120) what an old joystick does. Ignoring a real pad is the worse
/// failure, as it looks like gamepad support not working.
#[test]
fn a_real_pad_passes_from_either_end_of_the_range() {
    use super::declares_a_gamepad_button;
    // bit 0x130 == 304 == word 4 from the end, bit 48.
    assert!(declares_a_gamepad_button("1000000000000 0 0 0 0"));
    // bit 0x120 == 288 == word 4 from the end, bit 32.
    assert!(declares_a_gamepad_button("100000000 0 0 0 0"));
    // bit 0x13f == 319, the top of the range.
    assert!(declares_a_gamepad_button("8000000000000000 0 0 0 0"));
    // A pad that also declares mouse buttons is still a pad: BTN_SOUTH at
    // bit 48 alongside BTN_LEFT..BTN_TASK at 16..23, in the same word.
    assert!(declares_a_gamepad_button("1000000ff0000 0 0 0 0"));
}

/// A short or malformed mask must not panic: this runs in the input pump.
#[test]
fn a_mask_that_makes_no_sense_is_simply_not_a_gamepad() {
    use super::declares_a_gamepad_button;
    for mask in ["0", "zzz", "0 0", "   ", "ffffffffffffffffff"] {
        assert!(!declares_a_gamepad_button(mask), "{mask:?} must not read as a pad");
    }
}

/// On by default is a shipping decision (possibly wrong glyphs, against no
/// controller support at all), pinned so that reverting it changes a test.
#[test]
fn gamepad_is_on_unless_explicitly_switched_off() {
    assert!(enabled_for(None), "absent means on");
    assert!(!enabled_for(Some("0")), "0 means off");
}

/// Anything that is not exactly "0" leaves it on, including the values
/// somebody would reach for expecting them to work.
#[test]
fn only_zero_switches_it_off() {
    for on in ["1", "", "true", "yes", "off", "false", "no"] {
        assert!(enabled_for(Some(on)), "CORDIAL_GAMEPAD={on:?} should leave it on");
    }
}

/// Square is the left button and Triangle the top one, whatever the driver
/// calls them. The mask is hid-playstation's: every code from `BTN_SOUTH` to
/// `BTN_THUMBR` but `BTN_C` and `BTN_Z`. Control: the same mask with an Xbox
/// vendor keeps xpad's order.
#[test]
fn pads_that_report_by_position_have_x_on_the_left_and_y_on_top() {
    use super::{DeviceId, Layout};
    const NORTH: usize = 2; // joydev index, with BTN_C absent
    const WEST: usize = 3;
    let buttons = |vendor, product| {
        let mut pad = Layout::from_capabilities("7fdb000000000000 0 0 0 0", "3003f");
        pad.apply_ids(&DeviceId { vendor, product, version: 0x8100 });
        assert_eq!(pad.buttons.len(), 13);
        assert_eq!(pad.buttons[..2], [96, 97].map(Some), "A and B are the same on every pad");
        (pad.buttons[WEST], pad.buttons[NORTH])
    };
    for (vendor, product) in [(0x054c, 0x09cc), (0x054c, 0x0ce6), (0x057e, 0x2009)] {
        assert_eq!(buttons(vendor, product), (Some(99), Some(100)), "{vendor:04x}:{product:04x}");
    }
    assert_eq!(buttons(0x045e, 0x028e), (Some(100), Some(99)), "xpad sends X as BTN_NORTH");
}

/// #276: over Bluetooth the name says nothing, and the vendor does.
#[test]
fn a_dualshock_4_over_bluetooth_is_a_playstation_pad() {
    use super::{family_of, type_for, DeviceId, Family};
    let ids = |vendor| Some(DeviceId { vendor, product: 0x09cc, version: 0x8100 });
    let name = Some("Wireless Controller");
    assert_eq!(family_of(ids(0x054c), name), Some(Family::PlayStation));
    assert_eq!(family_of(ids(0x1234), name), Some(Family::Unrecognised), "the name alone");
    assert_eq!(family_of(None, Some("DualSense Wireless Controller")), Some(Family::PlayStation));
    assert_eq!(family_of(None, None), None);
    assert_eq!(type_for(Family::PlayStation, ids(0x054c), name), 1);
}

/// #770: the numbers Roblox's Android app sends.
#[test]
fn each_pad_is_announced_with_the_apps_number() {
    use super::{family_of, type_for, DeviceId, Family};
    for (vendor, product, name, want) in [
        (0x045e, 0x028e, "Microsoft X-Box 360 pad", 3),
        (0x045e, 0x0b13, "Xbox Wireless Controller", 3),
        (0x054c, 0x05c4, "Wireless Controller", 1),
        (0x054c, 0x09cc, "Wireless Controller", 1),
        (0x054c, 0x0ce6, "Wireless Controller", 2),
        (0x054c, 0x0df2, "Wireless Controller", 2),
        (0x1234, 0x0001, "PS5 Controller", 2),
        (0x1234, 0x0001, "PS4 Controller", 1),
        (0x057e, 0x2009, "Nintendo Switch Pro Controller", 0),
        (0x1234, 0x0001, "Generic USB Joystick", 0),
    ] {
        let ids = Some(DeviceId { vendor, product, version: 0 });
        let family = family_of(ids, Some(name)).unwrap_or(Family::Unrecognised);
        assert_eq!(type_for(family, ids, Some(name)), want, "{vendor:04x}:{product:04x} {name}");
    }
}

/// The names Linux's own drivers report, classified.
///
/// The failure this catches: somebody adds a substring that is too greedy
/// and swallows a family it should not. "Controller" alone would match every
/// pad ever made; "pro" would match "Xbox Elite Wireless Controller Pro".
/// Each string below is one a real driver emits.
#[test]
fn real_pad_names_land_in_the_right_family() {
    use super::{classify, Family};
    for (name, want) in [
        ("Microsoft X-Box 360 pad", Family::Xbox),
        ("Xbox Wireless Controller", Family::Xbox),
        ("Microsoft Xbox Series S|X Controller", Family::Xbox),
        ("Sony Interactive Entertainment Wireless Controller", Family::PlayStation),
        ("Sony Computer Entertainment Wireless Controller", Family::PlayStation),
        ("DualSense Wireless Controller", Family::PlayStation),
        ("PS5 Controller", Family::PlayStation),
        ("Nintendo Switch Pro Controller", Family::Nintendo),
        ("Nintendo Switch Left Joy-Con", Family::Nintendo),
        ("8BitDo SN30 Pro", Family::Unrecognised),
        ("Generic USB Joystick", Family::Unrecognised),
    ] {
        assert_eq!(classify(name), want, "{name}");
    }
}

/// Case must not decide a family.
///
/// Drivers are inconsistent about it -- "X-Box" and "Xbox" both occur, and a
/// third-party pad imitating one may capitalise differently. A classifier
/// that works on the exact strings above and fails on a shouted one would
/// pass the test above and still be wrong in the field.
#[test]
fn case_does_not_decide_a_family() {
    use super::{classify, Family};
    assert_eq!(classify("SONY WIRELESS CONTROLLER"), Family::PlayStation);
    assert_eq!(classify("xbox wireless controller"), Family::Xbox);
    assert_eq!(classify("NINTENDO SWITCH PRO CONTROLLER"), Family::Nintendo);
}

/// An unreadable name and an unrecognised one are different facts.
///
/// `Unrecognised` says the host named a pad this table does not cover, which
/// is evidence the table needs a row. A missing `/sys` entry says nothing
/// about the table at all. Collapsing them would make the first invisible.
#[test]
fn an_empty_name_is_unrecognised_rather_than_a_family() {
    use super::{classify, Family};
    assert_eq!(classify(""), Family::Unrecognised);
    assert_eq!(classify("   "), Family::Unrecognised);
}

use super::*;

/// The packet layout, which is the one thing here that can be checked
/// without a device. Little-endian u32 time, i16 value, u8 type, u8 index.
#[test]
fn decodes_a_js_event() {
    // time = 1, value = -32767, type = JS_EVENT_AXIS | JS_EVENT_INIT, index = 3.
    let buf = [0x01, 0x00, 0x00, 0x00, 0x01, 0x80, 0x82, 0x03];
    let (kind, index, value) = decode(&buf);
    assert_eq!(kind, JS_EVENT_AXIS | JS_EVENT_INIT);
    assert_eq!(index, 3);
    assert_eq!(value, -32767);
    assert!(kind & JS_EVENT_INIT != 0);
    assert_eq!(kind & !JS_EVENT_INIT, JS_EVENT_AXIS);
}

#[test]
fn a_button_press_decodes_as_a_button() {
    let buf = [0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00];
    let (kind, index, value) = decode(&buf);
    assert_eq!(kind, JS_EVENT_BUTTON);
    assert_eq!(index, 0);
    assert_eq!(value, 1);
}

/// An index past the table is reported as unknown rather than folded onto a
/// real button. A pad with more buttons than the standard layout would
/// otherwise send presses that the engine attributes to the wrong control.
#[test]
fn unknown_indices_stay_unknown() {
    assert_eq!(button_keycode(0), Some(96));
    assert_eq!(button_keycode(14), Some(107));
    assert_eq!(button_keycode(15), None);
    assert_eq!(axis_code(0), Some(0));
    assert_eq!(axis_code(7), Some(16));
    assert_eq!(axis_code(8), None);
}

/// No two indices may share a keycode or an axis code. A duplicate would
/// make two physical controls indistinguishable to the engine, which is the
/// kind of mistake a hand-written table acquires silently.
#[test]
fn the_tables_have_no_duplicates() {
    let keys: Vec<i32> = (0..15).filter_map(button_keycode).collect();
    let mut sorted = keys.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), keys.len(), "duplicate keycode in button_keycode");

    let axes: Vec<i32> = (0..8).filter_map(axis_code).collect();
    let mut sorted = axes.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), axes.len(), "duplicate axis in axis_code");
}

/// The Odin 3's six axes (#113), as the capability mask lays them out:
/// X, Y, LTRIGGER, Z, RZ, RTRIGGER at joydev indices 0..5.
fn odin_axes() -> super::Layout {
    super::Layout::from_capabilities("", "3f")
}

/// The engine takes a stick's whole position from one call, so an axis sent
/// alone as `(value, 0, 0)` turns a push down into a push right. Vertical is
/// negated, the engine's y being positive up, and the other axis is remembered.
#[test]
fn a_stick_is_one_call_carrying_both_axes_with_y_up_positive() {
    use super::{axis_call, AxisCall, AxisState};
    let layout = odin_axes();
    let mut s = AxisState::default();

    // Pushed straight down: Linux ABS_Y = +max.
    let down = axis_call(&layout, &mut s, 1, 32767).unwrap();
    assert_eq!(down, AxisCall { axis: 0, x: 0.0, y: -1.0, z: 0.0 });

    // Then sideways while still down: the call carries both.
    let half_right = axis_call(&layout, &mut s, 0, 16384).unwrap();
    assert_eq!(half_right.axis, 0);
    assert!((half_right.x - 16384.0 / 32767.0).abs() < 1e-6);
    assert_eq!(half_right.y, -1.0, "the vertical axis is remembered, not zeroed");

    // Up is positive in the engine.
    let up = axis_call(&layout, &mut s, 1, -32767).unwrap();
    assert_eq!(up.y, 1.0);

    // Released.
    axis_call(&layout, &mut s, 0, 0);
    let rest = axis_call(&layout, &mut s, 1, 0).unwrap();
    assert_eq!(rest, AxisCall { axis: 0, x: 0.0, y: 0.0, z: 0.0 });
}

/// The right stick is one call too, under `AXIS_Z`, because the engine's
/// table sends both `AXIS_Z` and `AXIS_RZ` to the same input. INFERRED for
/// the engine's side: nothing on the screen the landing page shows reads it.
#[test]
fn the_right_stick_is_one_call_under_axis_z() {
    use super::{axis_call, AxisCall, AxisState};
    let layout = odin_axes();
    let mut s = AxisState::default();
    // In the Odin's layout joydev index 3 is ABS_RX, given AXIS_Z, and
    // index 4 is ABS_RY, given AXIS_RZ.
    let x = axis_call(&layout, &mut s, 3, 32767).unwrap();
    assert_eq!(x, AxisCall { axis: 11, x: 1.0, y: 0.0, z: 0.0 });
    let y = axis_call(&layout, &mut s, 4, 32767).unwrap();
    assert_eq!(y, AxisCall { axis: 11, x: 1.0, y: -1.0, z: 0.0 });
}

/// A released trigger is joydev's minimum and Android's 0.0, and the travel
/// is read from z. INFERRED for the engine's side, as above.
#[test]
fn a_trigger_is_zero_to_one_in_z() {
    use super::{axis_call, AxisState};
    let layout = odin_axes();
    let mut s = AxisState::default();
    // Index 2 is the left trigger (AXIS_LTRIGGER, 17), index 5 the right (18).
    let released = axis_call(&layout, &mut s, 2, -32767).unwrap();
    assert_eq!((released.axis, released.x, released.y, released.z), (17, 0.0, 0.0, 0.0));
    let half = axis_call(&layout, &mut s, 2, 0).unwrap();
    assert!((half.z - 0.5).abs() < 1e-6);
    let full = axis_call(&layout, &mut s, 5, 32767).unwrap();
    assert_eq!((full.axis, full.z), (18, 1.0));
    // joydev's -32768 is not a value the scale has; it must not leave 0..1.
    let over = axis_call(&layout, &mut s, 5, -32768).unwrap();
    assert_eq!(over.z, 0.0);
}

/// The four hat directions, each as the engine answered it on the landing
/// screen: z carries the direction, right and up positive, and the hat's own
/// x and y ride beside it. Vertical up with both of those zero did nothing.
#[test]
fn a_hat_goes_out_in_z_with_its_own_x_and_y_beside_it() {
    use super::{axis_call, AxisCall, AxisState};
    let layout = super::Layout::standard();
    // Standard-layout indices 6 and 7 are the hat's two axes.
    let mut s = AxisState::default();
    let right = axis_call(&layout, &mut s, 6, 32767).unwrap();
    assert_eq!(right, AxisCall { axis: 15, x: 1.0, y: 0.0, z: 1.0 });
    let left = axis_call(&layout, &mut s, 6, -32767).unwrap();
    assert_eq!(left, AxisCall { axis: 15, x: -1.0, y: 0.0, z: -1.0 });
    axis_call(&layout, &mut s, 6, 0);

    // Linux and Android report down as +1; the engine wants z negative.
    let down = axis_call(&layout, &mut s, 7, 32767).unwrap();
    assert_eq!(down, AxisCall { axis: 16, x: 0.0, y: 1.0, z: -1.0 });
    let up = axis_call(&layout, &mut s, 7, -32767).unwrap();
    assert_eq!(up, AxisCall { axis: 16, x: 0.0, y: -1.0, z: 1.0 });
    assert!(up.x != 0.0 || up.y != 0.0, "up with x and y both zero was ignored");

    // Released: the all-zero call that lets go of both directions.
    let rest = axis_call(&layout, &mut s, 7, 0).unwrap();
    assert_eq!(rest, AxisCall { axis: 16, x: 0.0, y: 0.0, z: 0.0 });
}

/// `AXIS_RX` and `AXIS_RY` are absent from the engine's table, so a call for
/// them would be dropped there; none is made.
#[test]
fn axes_the_engine_has_no_input_for_make_no_call() {
    use super::AxisState;
    let mut s = AxisState::default();
    assert_eq!(s.apply(12, 1.0), None);
    assert_eq!(s.apply(13, 1.0), None);
    assert_eq!(s.apply(-1, 1.0), None);
}
