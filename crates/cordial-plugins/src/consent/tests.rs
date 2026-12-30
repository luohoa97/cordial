use super::*;
use crate::manifest;
use crate::scratch;
use std::path::PathBuf;

fn parse(json: &str) -> Plugin {
    manifest::parse(json, &PathBuf::from("/plugins/example")).unwrap()
}

#[test]
fn a_plugin_that_is_only_data_is_installed_without_a_prompt() {
    // Nothing to run or reach, and prompting anyway is what makes the real prompts reflexive.
    let pack = parse(r#"{"id":"retro-ui","name":"Retro UI"}"#);
    assert!(!pack.has_code());
    assert_eq!(verdict(&pack), Verdict::Silent);
}

#[test]
fn a_plugin_with_code_is_asked_about_even_with_no_capabilities() {
    // Nothing brokered is still something running. It gets the shorter
    // dialog rather than none, because "starts switched off" is a fact the
    // user needs and there is nowhere else to put it.
    let p = parse(r#"{"id":"quiet","name":"Quiet","entry":"main.ts"}"#);
    let Verdict::Ask(prompt) = verdict(&p) else { panic!("code must be asked about") };
    assert!(prompt.effects.is_empty());
    assert!(prompt.heading().contains("asks for no permissions"));
    assert!(prompt.footer().contains("starts switched off"));
}

#[test]
fn data_that_asks_for_a_capability_is_still_asked_about() {
    // Capabilities with no entry module is a contradiction a hostile author might try; ask.
    let p = parse(r#"{"id":"odd","capabilities":["presence.set"]}"#);
    assert!(!p.has_code());
    let Verdict::Ask(prompt) = verdict(&p) else { panic!("a capability must be asked about") };
    assert_eq!(prompt.effects.len(), 1);
    // Nothing to start, so the footer must not promise it starts off.
    assert!(!prompt.footer().contains("starts switched off"));
}

#[test]
fn the_ways_out_are_named_once_each_and_only_when_there_are_any() {
    assert_eq!(outbound([Capability::SettingsRead, Capability::Log, Capability::NotifySend]), None);
    let one = outbound([Capability::PresenceSet, Capability::SettingsRead]).unwrap();
    assert!(one.ends_with("out through your Discord status."), "{one}");
    let all = outbound(Capability::all().iter().copied()).unwrap();
    assert!(
        all.ends_with(
            "Roblox's own settings, your Discord status, web pages it opens in your browser and messages to \
             other plugins."
        ),
        "{all}"
    );
}

#[test]
fn the_prompt_lists_effects_and_never_capability_names() {
    // "This plugin wants flags.write, allow?" is the failure this whole
    // module exists to avoid: it is accurate, unreadable, and answered yes
    // by everybody.
    let p = parse(
        r#"{"id":"tweaks","name":"FPS Tweaks","entry":"main.ts",
                "capabilities":["flags.write","presence.set"]}"#,
    );
    let Verdict::Ask(prompt) = verdict(&p) else { panic!() };
    assert_eq!(prompt.effects.len(), 2);
    for effect in &prompt.effects {
        assert!(!effect.description.is_empty());
        assert!(
            !effect.description.contains(effect.capability.name()),
            "the wire name must not be what the user reads: {:?}",
            effect.description
        );
    }
}

#[test]
fn flags_write_is_described_as_changing_cordial_itself() {
    // The same capability sets the graphics backend and present mode (ADR-020), so "change
    // some Roblox settings" would mislead.
    let p = parse(r#"{"id":"t","entry":"m.ts","capabilities":["flags.write"]}"#);
    let Verdict::Ask(prompt) = verdict(&p) else { panic!() };
    let text = prompt.effects[0].description;
    assert!(text.contains("Cordial"), "{text:?}");
    assert!(text.contains("graphics backend") && text.contains("present mode"), "{text:?}");
}

#[test]
fn effects_are_listed_in_the_enums_order_not_the_manifests() {
    // A manifest that could choose the order could bury the alarming
    // permission under two harmless ones, or list them differently from
    // the next plugin so nothing is recognisable at a glance.
    let a = parse(r#"{"id":"a","entry":"m.ts","capabilities":["presence.set","flags.read","log"]}"#);
    let b = parse(r#"{"id":"b","entry":"m.ts","capabilities":["log","flags.read","presence.set"]}"#);
    let (Verdict::Ask(pa), Verdict::Ask(pb)) = (verdict(&a), verdict(&b)) else { panic!() };
    let names = |p: &Prompt| p.effects.iter().map(|e| e.capability.name()).collect::<Vec<_>>();
    assert_eq!(names(&pa), names(&pb));
    assert_eq!(names(&pa), vec!["flags.read", "log", "presence.set"]);
}

#[test]
fn code_starts_disabled_and_data_does_not() {
    // Consent and enablement are separate acts. An install dialog's OK
    // must not both grant the capabilities and start the process.
    let code = parse(r#"{"id":"c","entry":"m.ts","capabilities":["log"]}"#);
    let data = parse(r#"{"id":"d","name":"Textures"}"#);
    assert!(starts_disabled(&code));
    assert!(!starts_disabled(&data), "there is nothing to start, so a switch would have no argument");
}

#[test]
fn nobody_has_been_asked_before_the_file_exists() {
    let dir = scratch("fresh");
    assert!(!has_been_asked(&seen_path_in(&dir), "discord-presence"));
}

#[test]
fn marking_a_plugin_asked_makes_it_stick() {
    let dir = scratch("mark");
    let path = seen_path_in(&dir);
    mark_asked(&path, "discord-presence").unwrap();
    assert!(has_been_asked(&path, "discord-presence"));
    assert!(!has_been_asked(&path, "some-other-plugin"), "one plugin's record must not answer for another");
}

#[test]
fn marking_the_same_plugin_twice_is_harmless() {
    let dir = scratch("idempotent");
    let path = seen_path_in(&dir);
    mark_asked(&path, "discord-presence").unwrap();
    mark_asked(&path, "discord-presence").unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches("discord-presence").count(), 1, "{text}");
}

#[test]
fn a_malformed_file_reads_as_nobody_asked_rather_than_erroring() {
    // Reading an unreadable file as "everybody asked" would suppress the prompt for good.
    let dir = scratch("malformed");
    let path = seen_path_in(&dir);
    std::fs::write(&path, "{not json").unwrap();
    assert!(!has_been_asked(&path, "discord-presence"));
}

/// The four plugins Cordial ships, read from the repository rather than
/// re-typed, so a fifth built-in or a changed capability list is tested
/// by the rule below and not by a fixture that has drifted from it.
fn shipped() -> Vec<Plugin> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let found = manifest::discover(&root);
    assert!(found.len() >= 4, "the built-ins did not load from {}", root.display());
    found
}

fn due_ids(
    plugins: &[Plugin],
    enabled: impl Fn(&str) -> bool,
    granted: &BTreeSet<Capability>,
    asked: &BTreeSet<String>,
) -> Vec<String> {
    plugins
        .iter()
        .filter(|p| {
            let id = p.manifest.id.as_str();
            builtin_due(p, enabled(id), granted, asked.contains(id)).is_some()
        })
        .map(|p| p.manifest.id.clone())
        .collect()
}

#[test]
fn a_fresh_profile_is_asked_only_about_the_built_ins_that_are_switched_on() {
    // The reported bug: opening Settings on a fresh profile presented a
    // dialog for every built-in, `fps-flex` included, which ships off.
    let plugins = shipped();
    let due = due_ids(&plugins, crate::enablement::default_for, &BTreeSet::new(), &BTreeSet::new());
    assert!(!due.is_empty());
    assert!(
        !due.contains(&"fps-flex".to_string()),
        "a built-in that ships switched off must not be asked about until it is switched on: {due:?}"
    );
    // Switch it on and the same question is now due, for it alone.
    let on = due_ids(&plugins, |_| true, &BTreeSet::new(), &due.iter().cloned().collect());
    assert_eq!(on, vec!["fps-flex".to_string()]);
}

#[test]
fn a_built_in_that_has_been_asked_is_not_asked_again_however_it_was_answered() {
    let plugins = shipped();
    let asked: BTreeSet<String> = plugins.iter().map(|p| p.manifest.id.clone()).collect();
    assert!(due_ids(&plugins, |_| true, &BTreeSet::new(), &asked).is_empty());
}

#[test]
fn nothing_is_asked_about_what_is_already_allowed_or_never_requested() {
    let p = parse(r#"{"id":"x","entry":"main.ts","capabilities":["log","presence.set"]}"#);
    let some: BTreeSet<_> = [Capability::Log].into();
    let all: BTreeSet<_> = [Capability::Log, Capability::PresenceSet].into();
    assert!(builtin_due(&p, true, &some, false).is_some(), "one still ungranted");
    assert!(builtin_due(&p, true, &all, false).is_none(), "everything already granted");
    let quiet = parse(r#"{"id":"q","entry":"main.ts"}"#);
    assert!(builtin_due(&quiet, true, &BTreeSet::new(), false).is_none(), "nothing to grant");
}

#[test]
fn a_switched_off_plugin_asks_nothing_whatever_it_requests() {
    let p = parse(r#"{"id":"x","entry":"main.ts","capabilities":["flags.write"]}"#);
    assert!(builtin_due(&p, false, &BTreeSet::new(), false).is_none());
}
