//! The on-disk shape of a flags file, shared by the launcher and the client.
//!
//! **It is in `cordial-plugins` for a dependency reason, so do not move it back** to
//! `cordial_runtime::flags`: `cordial-runtime` depends on `cordial-shell`, so the settings window
//! cannot depend on the runtime. Two implementations would be the bug, a window saying "Saved 40
//! flags" over a game with none.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::de::{Deserializer as _, Error as _, IgnoredAny, MapAccess, Visitor};

/// Where a profile's own flags document lives, defined here so the window and the client name the
/// same file.
///
/// `CORDIAL_FLAGS` makes one file serve every profile. It is a development switch, honoured here
/// because one that half the program obeys is worse than none.
pub fn path_in(profile_dir: &Path) -> PathBuf {
    std::env::var_os("CORDIAL_FLAGS").map(PathBuf::from).unwrap_or_else(|| profile_dir.join("flags.json"))
}

/// Parse the text of a flags document into name/value pairs.
///
/// Bloxstrap exports paste in unchanged. Booleans and numbers become strings, as
/// `cordial_runtime::flags::read_layer` does. An object, array or null is refused **by name and
/// line**. An empty document is `Ok` and empty, which is how the editor clears the file.
pub fn parse(text: &str) -> Result<BTreeMap<String, String>, String> {
    if text.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let parsed: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    let obj =
        parsed.as_object().ok_or_else(|| "the document must be a JSON object of flag names to values".to_string())?;

    let mut values = BTreeMap::new();
    for (key, value) in obj {
        if key.trim().is_empty() {
            return Err(on_its_line(text, key, "a flag with an empty name".to_string()));
        }
        let value = value_text(key, value).map_err(|why| on_its_line(text, key, why))?;
        values.insert(key.clone(), value);
    }
    Ok(values)
}

/// `why` with the line of `text` that `key` is on in front. A parsed document has
/// no positions, so this reads it again and stops with an error right after the
/// name, since an error is what serde_json gives a line to. A repeated name is
/// reported where it comes last, which is the value serde_json keeps.
fn on_its_line(text: &str, key: &str, why: String) -> String {
    struct StopAfter<'a>(&'a str, usize);

    impl<'de> Visitor<'de> for StopAfter<'_> {
        type Value = ();

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object")
        }

        fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<(), A::Error> {
            while let Some(name) = map.next_key::<String>()? {
                if name == self.0 {
                    self.1 -= 1;
                    if self.1 == 0 {
                        return Err(A::Error::custom("found"));
                    }
                }
                map.next_value::<IgnoredAny>()?;
            }
            Ok(())
        }
    }

    // Stops at the first, then the second, until there is no further one.
    let stop = |nth| serde_json::Deserializer::from_str(text).deserialize_map(StopAfter(key, nth)).err();
    match (1..).map_while(stop).last() {
        Some(found) => format!("line {}: {why}", found.line()),
        None => why,
    }
}

/// A JSON value as the string Roblox stores, or why it has none.
fn value_text(key: &str, value: &serde_json::Value) -> Result<String, String> {
    match value {
        serde_json::Value::String(s) => Ok(s.clone()),
        serde_json::Value::Bool(_) | serde_json::Value::Number(_) => Ok(value.to_string()),
        serde_json::Value::Null => Err(format!("{key}: null is not a value. Remove the line to unset it.")),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
            Err(format!("{key}: a flag value must be text, a number or true/false"))
        }
    }
}

/// What a flag's name says its value is. Roblox carries the type in the
/// prefix -- `FFlag` a boolean, `FInt` an integer, `FLog` a log channel,
/// `FString` text -- and each may be `D`- (dynamic) or `S`- (synced) prefixed.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Kind {
    Bool,
    Int,
    /// **Not a number.** A log channel takes a bare verbosity (`"7"`) or a severity with an
    /// optional sub-level (`"Info"`, `"Warning,6"`) depending on its C++ declaration, which
    /// nothing here can see, so it takes anything.
    Log,
    Text,
    /// No recognised prefix. Kept, and reported, since names such as
    /// `Cordial`-prefixed ones ride the same layering and no list of every
    /// legitimate prefix is something this module could keep complete.
    Unknown,
}

/// Endings that make a flag's value a list, such as `True;<place>;<place>`, in
/// place of the one value its prefix promises.
const LISTS: [&str; 4] = ["_PlaceFilter", "_UniverseFilter", "_DataCenterFilter", "_IXP"];

pub fn kind_of(name: &str) -> Kind {
    let bare = name.strip_prefix('D').or_else(|| name.strip_prefix('S')).unwrap_or(name);
    let kind = if bare.starts_with("FFlag") {
        Kind::Bool
    } else if bare.starts_with("FInt") {
        Kind::Int
    } else if bare.starts_with("FLog") {
        Kind::Log
    } else if bare.starts_with("FString") {
        Kind::Text
    } else {
        Kind::Unknown
    };
    // Only with a real prefix, so that a misspelt one is still listed as unrecognised.
    if kind != Kind::Unknown && LISTS.iter().any(|ending| name.ends_with(ending)) {
        Kind::Text
    } else {
        kind
    }
}

/// `name` as the engine's own table spells it: without the `FFlag`/`DFInt`/... prefix, and without a
/// list ending, which `libroblox.so` does not store either. A name with no such prefix is unchanged.
fn bare_name(name: &str) -> &str {
    let typed = name.strip_prefix('D').or_else(|| name.strip_prefix('S')).unwrap_or(name);
    let Some(bare) = ["FFlag", "FInt", "FLog", "FString"].iter().find_map(|prefix| typed.strip_prefix(prefix)) else {
        return name;
    };
    LISTS.iter().find_map(|ending| bare.strip_suffix(ending)).unwrap_or(bare)
}

/// The names that are in neither `engine`, the bytes of `libroblox.so`, nor `settings`, Roblox's own
/// client settings document. A hint that a name is misspelt or retired, never proof either way.
///
/// **The library alone is not enough.** Most flags in Roblox's settings are absent from it, among
/// them numbered ones that do work (`FFlagGraphicsVulkanExtendedDynamicState2`), so a document that
/// cannot be read yields no names rather than a long wrong list. Both lookups are of whole names.
pub fn not_found<'a>(names: impl IntoIterator<Item = &'a str>, engine: &[u8], settings: &str) -> Vec<String> {
    let Ok(document) = serde_json::from_str::<serde_json::Value>(settings) else { return Vec::new() };
    let Some(listed) = document["applicationSettings"].as_object() else { return Vec::new() };
    let listed: HashSet<&str> = listed.keys().map(|name| bare_name(name)).collect();
    let mut wanted: Vec<&str> = names
        .into_iter()
        // Cordial's own names, which no engine table holds.
        .filter(|name| !name.starts_with("Cordial") && *name != "FFlagUserLaunchedWithBloxstrap")
        .filter(|name| !listed.contains(bare_name(name)))
        .collect();
    let mut unseen: HashSet<&[u8]> = wanted.iter().map(|name| bare_name(name).as_bytes()).collect();
    // One pass over the library however many names there are.
    for word in engine.split(|&byte| byte == 0) {
        if unseen.is_empty() {
            break;
        }
        unseen.remove(word);
    }
    wanted.retain(|name| unseen.contains(bare_name(name).as_bytes()));
    wanted.into_iter().map(str::to_string).collect()
}

/// The value to store for `raw` under `name`, or why it cannot be.
///
/// Booleans come out as `True`/`False`, as Roblox and Bloxstrap spell them; an integer flag takes
/// a whole number (`144.0` becomes `144`); anything else is kept as given. Shared by the settings
/// page, the client's loader and `--import-flags`, so what one accepts the others read.
pub fn check(name: &str, raw: &str) -> Result<String, String> {
    reason_to_refuse(name, raw).map_or_else(|| Ok(normalise(name, raw)), |why| Err(format!("{name}: {why}")))
}

/// Why `raw` cannot be `name`'s value, worded to follow the name, or `None`.
fn reason_to_refuse(name: &str, raw: &str) -> Option<String> {
    if name.trim().is_empty() {
        return Some("a flag needs a name".to_string());
    }
    if name.chars().any(char::is_whitespace) {
        return Some("a flag name has no spaces in it".to_string());
    }
    let value = raw.trim();
    match kind_of(name) {
        Kind::Bool if !matches!(value.to_ascii_lowercase().as_str(), "true" | "false") => {
            Some(format!("a boolean flag, so it takes True or False, not {value:?}"))
        }
        Kind::Int if whole_number(value).is_none() => {
            Some(format!("a number flag, so it takes a whole number, not {value:?}"))
        }
        _ => None,
    }
}

/// The stored spelling of a value [`reason_to_refuse`] accepted.
fn normalise(name: &str, raw: &str) -> String {
    let value = raw.trim();
    match kind_of(name) {
        Kind::Bool => if value.eq_ignore_ascii_case("true") { "True" } else { "False" }.to_string(),
        Kind::Int => whole_number(value).unwrap_or_else(|| value.to_string()),
        Kind::Log | Kind::Text | Kind::Unknown => raw.to_string(),
    }
}

fn whole_number(value: &str) -> Option<String> {
    let digits = value.strip_prefix('-').unwrap_or(value);
    if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
        return value.parse::<i64>().ok().map(|n| n.to_string());
    }
    // `144.0`, which is what a JSON writer emits for a float that happens to be
    // whole. Anything with a fraction, an exponent or text is not a whole number.
    let (whole, fraction) = value.split_once('.')?;
    let whole_digits = whole.strip_prefix('-').unwrap_or(whole);
    let ok = !whole_digits.is_empty()
        && whole_digits.chars().all(|c| c.is_ascii_digit())
        && !fraction.is_empty()
        && fraction.chars().all(|c| c == '0');
    ok.then(|| whole.parse::<i64>().ok()).flatten().map(|n| n.to_string())
}

/// One entry an import did not take, and why. Named, because "2 skipped" is a
/// number somebody has to go and find.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub name: String,
    pub why: String,
}

/// Which shape a document turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// A flat object of name to value: Bloxstrap's and Fishstrap's
    /// `ClientAppSettings.json`, and what the editor has always taken.
    Flat,
    /// Sober's `config.json`, whose FastFlags are its `fflags` object.
    Sober,
}

/// The result of reading a document to import, entry by entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    pub format: Format,
    /// The entries that passed [`check`], with values normalised.
    pub flags: BTreeMap<String, String>,
    pub skipped: Vec<Skipped>,
    /// Accepted names with no FastFlag prefix. Written anyway; listed so a
    /// typo in a name is visible.
    pub unrecognised: Vec<String>,
}

/// Read a flag list from another launcher, **per entry**.
///
/// A flat object of flags is taken as it is; a Sober `config.json` contributes only its `fflags`
/// object, minus the `FFlagExample` placeholder. One bad entry is reported in `skipped` and the
/// rest are kept. A document that is not JSON or not an object is an error.
pub fn import(text: &str) -> Result<Imported, String> {
    let parsed: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    let object =
        parsed.as_object().ok_or_else(|| "the document must be a JSON object of flag names to values".to_string())?;

    let (format, entries) = match object.get("fflags") {
        Some(serde_json::Value::Object(inner)) => (Format::Sober, inner),
        Some(_) => return Err("its \"fflags\" is not an object".to_string()),
        None => (Format::Flat, object),
    };

    let mut out = Imported { format, flags: BTreeMap::new(), skipped: Vec::new(), unrecognised: Vec::new() };
    for (name, value) in entries {
        if format == Format::Sober && name == "FFlagExample" {
            continue;
        }
        // The reasons follow the name and do not repeat it: the list that shows
        // them already has the name in front.
        let raw = match value_text(name, value) {
            Ok(raw) => raw,
            Err(why) => {
                let why = why.strip_prefix(&format!("{name}: ")).unwrap_or(&why).to_string();
                out.skipped.push(Skipped { name: name.clone(), why });
                continue;
            }
        };
        match reason_to_refuse(name, &raw) {
            None => {
                if kind_of(name) == Kind::Unknown {
                    out.unrecognised.push(name.clone());
                }
                out.flags.insert(name.clone(), normalise(name, &raw));
            }
            Some(why) => out.skipped.push(Skipped { name: name.clone(), why }),
        }
    }
    Ok(out)
}

/// Add `incoming` to `into`, replacing a flag already there. Returns how many
/// were new and how many changed a value that was set.
pub fn merge(into: &mut BTreeMap<String, String>, incoming: &BTreeMap<String, String>) -> (usize, usize) {
    let (mut added, mut changed) = (0, 0);
    for (name, value) in incoming {
        match into.insert(name.clone(), value.clone()) {
            None => added += 1,
            Some(old) if old != *value => changed += 1,
            Some(_) => {}
        }
    }
    (added, changed)
}

/// The skipped entries, one per line, for a dialog or a terminal.
pub fn describe_skipped(imported: &Imported) -> String {
    imported.skipped.iter().map(|s| format!("{}: {}", s.name, s.why)).collect::<Vec<_>>().join("\n")
}

/// Where Sober keeps its `config.json`, in the order to look: the Flatpak's config directory, then
/// the XDG one. **INFERRED** for the second; no native Sober install has been looked at.
pub fn sober_config_candidates() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
    vec![home.join(".var/app/org.vinegarhq.Sober/config/sober/config.json"), config.join("sober/config.json")]
}

/// A sentence for what an import did, for a toast or a terminal.
pub fn summary(imported: &Imported, added: usize, changed: usize) -> String {
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    let mut text = format!(
        "Imported {} flag{}: {added} new, {changed} changed.",
        imported.flags.len(),
        plural(imported.flags.len())
    );
    if !imported.skipped.is_empty() {
        text.push_str(&format!(" Skipped {}.", imported.skipped.len()));
    }
    text
}

/// Write a flags document to `path`, through a temporary and a rename: the client ignores a
/// half-written one, losing every flag.
///
/// An empty set writes `{}` rather than deleting: "somebody cleared it" differs from "never
/// written" when a flag stops working.
pub fn write(path: &Path, values: &BTreeMap<String, String>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(values).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.new");
    std::fs::write(&tmp, format!("{text}\n")).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Where the flags switched off are kept, beside `flags`, the ones in use. Nothing that starts
/// Roblox reads it, which is what switches them off.
pub fn off_path(flags: &Path) -> PathBuf {
    flags.with_file_name("flags-off.json")
}

/// The flags in the file at `path`: none when there is no file.
pub fn read(path: &Path) -> Result<BTreeMap<String, String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.to_string()),
    }
}

/// Save `values` as the flags in use. One of them that was switched off leaves that list, since
/// being in use wins. A switched-off list that does not parse is left as it is.
pub fn save(flags: &Path, values: &BTreeMap<String, String>) -> Result<(), String> {
    write(flags, values)?;
    let off_path = off_path(flags);
    if let Ok(mut off) = read(&off_path) {
        let before = off.len();
        off.retain(|name, _| !values.contains_key(name));
        if off.len() != before {
            // A name left in both files is in use, so failing here loses nothing.
            let _ = write(&off_path, &off);
        }
    }
    Ok(())
}

/// Switch one flag on or off by moving it between the two files. The file it goes to is written
/// first, so a failure in between leaves it in both, which counts as on, and never in neither.
pub fn switch(flags: &Path, name: &str, on: bool) -> Result<(), String> {
    let off_path = off_path(flags);
    let named = |path: &Path| read(path).map_err(|e| format!("{}: {e}", path.display()));
    let (mut used, mut off) = (named(flags)?, named(&off_path)?);
    if on {
        let Some(value) = off.remove(name) else { return Ok(()) };
        used.entry(name.to_string()).or_insert(value);
        write(flags, &used)?;
        write(&off_path, &off)
    } else {
        let Some(value) = used.remove(name) else { return Ok(()) };
        off.insert(name.to_string(), value);
        write(&off_path, &off)?;
        write(flags, &used)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory with `flags.json` and `flags-off.json` holding what is given.
    fn pair(used: &str, off: &str) -> (PathBuf, PathBuf) {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let nth = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("cordial-flagsoff-{}-{nth}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let flags = dir.join("flags.json");
        std::fs::write(&flags, used).unwrap();
        std::fs::write(off_path(&flags), off).unwrap();
        (dir, flags)
    }

    #[test]
    fn switching_moves_one_flag_between_the_two_files() {
        let (dir, flags) = pair(r#"{"FFlagA": "True", "FIntB": "1"}"#, "{}");
        switch(&flags, "FFlagA", false).unwrap();
        assert_eq!(read(&flags).unwrap(), parse(r#"{"FIntB": "1"}"#).unwrap());
        assert_eq!(read(&off_path(&flags)).unwrap(), parse(r#"{"FFlagA": "True"}"#).unwrap());

        switch(&flags, "FFlagA", true).unwrap();
        assert_eq!(read(&flags).unwrap(), parse(r#"{"FFlagA": "True", "FIntB": "1"}"#).unwrap());
        assert!(read(&off_path(&flags)).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The second of the two writes fails, because a directory is where its temporary goes.
    #[test]
    fn a_failure_between_the_two_writes_loses_nothing() {
        let (dir, flags) = pair(r#"{"FFlagA": "True"}"#, "{}");
        std::fs::create_dir(dir.join("flags.json.new")).unwrap();
        assert!(switch(&flags, "FFlagA", false).is_err());
        assert_eq!(read(&flags).unwrap()["FFlagA"], "True", "still in use");
        assert_eq!(read(&off_path(&flags)).unwrap()["FFlagA"], "True");
        let _ = std::fs::remove_dir_all(dir);

        let (dir, flags) = pair("{}", r#"{"FFlagA": "True"}"#);
        std::fs::create_dir(dir.join("flags-off.json.new")).unwrap();
        assert!(switch(&flags, "FFlagA", true).is_err());
        assert_eq!(read(&flags).unwrap()["FFlagA"], "True");
        assert_eq!(read(&off_path(&flags)).unwrap()["FFlagA"], "True");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_flag_put_back_in_use_leaves_the_switched_off_list() {
        let (dir, flags) = pair("{}", r#"{"FFlagA": "True", "FIntB": "1"}"#);
        save(&flags, &parse(r#"{"FFlagA": "False"}"#).unwrap()).unwrap();
        assert_eq!(read(&flags).unwrap()["FFlagA"], "False");
        assert_eq!(read(&off_path(&flags)).unwrap(), parse(r#"{"FIntB": "1"}"#).unwrap());
        // Clearing what is in use keeps what is switched off.
        save(&flags, &BTreeMap::new()).unwrap();
        assert_eq!(read(&off_path(&flags)).unwrap(), parse(r#"{"FIntB": "1"}"#).unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// In both files means in use, so switching off takes the value in use.
    #[test]
    fn the_value_in_use_wins_over_a_switched_off_one() {
        let (dir, flags) = pair(r#"{"FIntB": "2"}"#, r#"{"FIntB": "1"}"#);
        switch(&flags, "FIntB", true).unwrap();
        assert_eq!(read(&flags).unwrap()["FIntB"], "2");
        std::fs::write(off_path(&flags), r#"{"FIntB": "1"}"#).unwrap();
        switch(&flags, "FIntB", false).unwrap();
        assert_eq!(read(&off_path(&flags)).unwrap()["FIntB"], "2");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_damaged_switched_off_list_is_never_written_over() {
        let broken = r#"{"FFlagKeep": "True",}"#;
        let (dir, flags) = pair(r#"{"FFlagA": "True"}"#, broken);
        let e = switch(&flags, "FFlagA", false).unwrap_err();
        assert!(e.contains("flags-off.json"), "{e}");
        save(&flags, &parse(r#"{"FFlagKeep": "False"}"#).unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(off_path(&flags)).unwrap(), broken);
        assert_eq!(read(&flags).unwrap()["FFlagKeep"], "False", "saving what is in use still works");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Whole names only, every prefix and list ending removed first, and Cordial's own left alone.
    #[test]
    fn only_names_neither_the_engine_nor_roblox_knows_are_not_found() {
        let engine = b"\0DebugDisplayFPS\0TargetFpsLimit\0Channel\0Label\0Synced\0";
        let settings = r#"{"applicationSettings": {"FFlagLuaOnly": "True", "FFlagState2": "True"}}"#;
        let known = [
            "FFlagDebugDisplayFPS",
            "DFFlagDebugDisplayFPS",
            "SFFlagSynced",
            "FIntTargetFpsLimit",
            "DFIntTargetFpsLimit",
            "FLogChannel",
            "DFLogChannel",
            "FStringLabel",
            "DFStringLabel",
            "FFlagDebugDisplayFPS_PlaceFilter",
            "DFIntTargetFpsLimit_UniverseFilter",
            "FStringLabel_DataCenterFilter",
            "FFlagDebugDisplayFPS_IXP",
            "FFlagLuaOnly",
            "FFlagState2",
            "CordialPresentMode",
            "FFlagUserLaunchedWithBloxstrap",
        ];
        assert_eq!(not_found(known, engine, settings), Vec::<String>::new());

        // Part of a stored name, a longer one, and a misspelt prefix.
        let unknown = ["FFlagDebugDisplay", "FFlagDisplayFPS", "FIntTargetFpsLimit2", "FFLagSynced"];
        assert_eq!(not_found(unknown, engine, settings), unknown);

        // Without Roblox's document nothing is said.
        assert!(not_found(unknown, engine, "{}").is_empty());
        assert!(not_found(unknown, engine, "<Error>").is_empty());
    }

    /// **A Bloxstrap export pastes in unchanged.** That is the whole point of
    /// the editor, and it is a claim about someone else's format, so it gets a
    /// test rather than a comment.
    #[test]
    fn a_bloxstrap_style_document_parses() {
        let text = r#"{
            "DFIntTaskSchedulerTargetFps": "180",
            "FFlagDebugDisplayFPS": "False",
            "DFIntTextureQualityOverride": "3"
        }"#;
        let values = parse(text).expect("a Bloxstrap export must parse");
        assert_eq!(values.get("DFIntTaskSchedulerTargetFps").map(String::as_str), Some("180"));
        assert_eq!(values.get("FFlagDebugDisplayFPS").map(String::as_str), Some("False"));
        assert_eq!(values.len(), 3);
    }

    /// JSON types are converted, matching what the loader has always done.
    #[test]
    fn the_editor_accepts_everything_the_loader_does() {
        let values = parse(r#"{"A": true, "B": 7, "C": "x"}"#).unwrap();
        assert_eq!(values.get("A").map(String::as_str), Some("true"));
        assert_eq!(values.get("B").map(String::as_str), Some("7"));
        assert_eq!(values.get("C").map(String::as_str), Some("x"));
    }

    /// A refusal names the flag it choked on.
    #[test]
    fn a_value_with_no_string_form_is_refused_by_name() {
        let e = parse(r#"{"Good": "1", "Bad": {"nested": 1}}"#).unwrap_err();
        assert!(e.contains("Bad"), "{e}");
        let e = parse(r#"{"Nulled": null}"#).unwrap_err();
        assert!(e.contains("Nulled"), "{e}");
        let e = parse(r#"{"Listy": [1,2]}"#).unwrap_err();
        assert!(e.contains("Listy"), "{e}");
    }

    /// The name alone still leaves a long paste to be searched.
    #[test]
    fn every_refusal_says_which_line() {
        for (text, line) in [
            ("{\n  \"Good\": \"1\",\n  \"Bad\": {\n    \"nested\": 1\n  },\n  \"Last\": \"2\"\n}", "line 3"),
            ("{\n  \"Good\": \"1\",\n\n  \"Bad\": null\n}", "line 4"),
            ("{\"Bad\": [\n1, 2]}", "line 1"),
            ("{\n  \" \": \"1\"\n}", "line 2"),
            ("{\n  \"Good\": \"1\",\n  \"Bad\": True\n}", "line 3"),
            ("{\n  \"Twice\": \"1\",\n  \"Twice\": null\n}", "line 3"),
        ] {
            let e = parse(text).unwrap_err();
            assert!(e.contains(line), "{text}\n{e}");
        }
    }

    /// Clearing is not a parse failure.
    #[test]
    fn an_empty_document_clears_rather_than_failing() {
        assert!(parse("").unwrap().is_empty());
        assert!(parse("   \n  ").unwrap().is_empty());
        assert!(parse("{}").unwrap().is_empty());
    }

    /// Not an object is refused before anything else looks at it.
    #[test]
    fn a_document_that_is_not_an_object_is_refused() {
        for text in ["[1,2,3]", "\"a string\"", "42", "true", "{oops"] {
            assert!(parse(text).is_err(), "{text} must be refused");
        }
    }

    /// **The bug in the fork's version of this check**: `FLog`/`DFLog` were
    /// treated as integers, and Roblox's own settings document has
    /// `FLogAudio = "Info"` and `DFLogWebSocketTraceError = "Warning,6"`.
    #[test]
    fn log_channels_take_severity_names_as_well_as_numbers() {
        assert_eq!(kind_of("FLogAudio"), Kind::Log);
        assert_eq!(kind_of("DFLogWebSocketTraceError"), Kind::Log);
        assert_eq!(check("FLogAudio", "Info").unwrap(), "Info");
        assert_eq!(check("DFLogWebSocketTraceError", "Warning,6").unwrap(), "Warning,6");
        assert_eq!(check("FLogNetwork", "7").unwrap(), "7");
        assert_eq!(check("FLogNativeDM", "Verbose").unwrap(), "Verbose");
    }

    #[test]
    fn the_prefix_decides_the_type_with_or_without_d_and_s() {
        assert_eq!(kind_of("FFlagDebugDisplayFPS"), Kind::Bool);
        assert_eq!(kind_of("DFFlagX"), Kind::Bool);
        assert_eq!(kind_of("SFFlagX"), Kind::Bool);
        assert_eq!(kind_of("DFIntTaskSchedulerTargetFps"), Kind::Int);
        assert_eq!(kind_of("FStringGraphicsTextureManager2DenyPattern2"), Kind::Text);
        assert_eq!(kind_of("CordialSomething"), Kind::Unknown);
        assert_eq!(kind_of("Dx"), Kind::Unknown);
    }

    #[test]
    fn booleans_are_normalised_to_the_spelling_roblox_uses() {
        assert_eq!(check("FFlagA", "true").unwrap(), "True");
        assert_eq!(check("FFlagA", "FALSE").unwrap(), "False");
        assert_eq!(check("DFFlagA", " True ").unwrap(), "True");
        assert!(check("FFlagA", "yes").is_err());
        assert!(check("FFlagA", "1").is_err());
    }

    #[test]
    fn numbers_must_be_whole_numbers() {
        assert_eq!(check("DFIntX", "144").unwrap(), "144");
        assert_eq!(check("FIntX", "-1").unwrap(), "-1");
        assert_eq!(check("FIntX", "144.0").unwrap(), "144", "a whole float is a whole number");
        for bad in ["", "-", "1.5", "fast", "1e3", "99999999999999999999", "144.", ".5", "true"] {
            assert!(check("FIntX", bad).is_err(), "{bad:?} must be refused");
        }
    }

    #[test]
    fn text_and_unknown_flags_take_anything_and_a_bad_name_is_refused() {
        assert_eq!(check("FStringX", ".*").unwrap(), ".*");
        assert_eq!(check("CordialX", "anything at all").unwrap(), "anything at all");
        assert!(check("", "1").is_err());
        assert!(check("FFlag A", "True").is_err());
    }

    /// Bloxstrap's and Fishstrap's `ClientAppSettings.json`.
    #[test]
    fn a_bloxstrap_client_app_settings_file_imports() {
        let text = r#"{
            "DFIntTaskSchedulerTargetFps": "144",
            "FFlagDebugDisplayFPS": "true",
            "FIntRenderShadowIntensity": 0,
            "FLogAudio": "Info",
            "DFLogWebSocketTraceError": "Warning,6"
        }"#;
        let got = import(text).unwrap();
        assert_eq!(got.format, Format::Flat);
        assert!(got.skipped.is_empty(), "{:?}", got.skipped);
        assert_eq!(got.flags.len(), 5);
        assert_eq!(got.flags["FFlagDebugDisplayFPS"], "True");
        assert_eq!(got.flags["FIntRenderShadowIntensity"], "0");
        assert_eq!(got.flags["FLogAudio"], "Info");
        assert_eq!(got.flags["DFLogWebSocketTraceError"], "Warning,6");
    }

    /// Roblox's own settings have several hundred of these, and the value is a list
    /// whatever the prefix says.
    #[test]
    fn a_filtered_flag_keeps_its_list() {
        let text = r#"{
            "FFlagA_PlaceFilter": "True;1818;606849621",
            "DFIntB_DataCenterFilter": "5;101",
            "DFFlagC_UniverseFilter": "False;13058",
            "FFlagD_IXP": "1;Layer.Name;flagbank"
        }"#;
        let got = import(text).unwrap();
        assert!(got.skipped.is_empty(), "{:?}", got.skipped);
        assert_eq!(got.flags, parse(text).unwrap());
        assert_eq!(kind_of("FFalgA_PlaceFilter"), Kind::Unknown);
        // Only as a suffix.
        assert!(check("FFlagPlaceFilter", "True;1818").is_err());
    }

    /// Sober's config: only `fflags`, JSON bools and numbers allowed, and the
    /// placeholder a stock install carries is not a flag anybody set.
    #[test]
    fn a_sober_config_contributes_only_its_fflags() {
        let text = r#"{
            "use_opengl": false,
            "discord_rpc_enabled": true,
            "fflags": {
                "FFlagExample": true,
                "DFIntTaskSchedulerTargetFps": 144,
                "FFlagDebugDisplayFPS": true,
                "FLogAudio": "Info"
            }
        }"#;
        let got = import(text).unwrap();
        assert_eq!(got.format, Format::Sober);
        assert_eq!(got.flags.len(), 3, "{:?}", got.flags);
        assert_eq!(got.flags["DFIntTaskSchedulerTargetFps"], "144");
        assert_eq!(got.flags["FFlagDebugDisplayFPS"], "True");
        assert!(!got.flags.contains_key("FFlagExample"));
        assert!(got.skipped.is_empty());

        assert!(import(r#"{"fflags": {"FFlagExample": true}}"#).unwrap().flags.is_empty());
        assert!(import(r#"{"fflags": []}"#).is_err(), "an fflags that is not an object is named");
        // No `fflags` at all is a flat document, not a Sober config.
        assert_eq!(import(r#"{"use_opengl": true}"#).unwrap().format, Format::Flat);
    }

    /// **Per entry.** One bad value skips itself and is named; the rest land.
    #[test]
    fn a_bad_entry_is_skipped_by_name_and_the_rest_are_kept() {
        let text = r#"{
            "FFlagGood": "True",
            "FFlagBad": "maybe",
            "DFIntBad": "fast",
            "DFIntGood": "5",
            "FStringNested": {"a": 1},
            "FStringNull": null,
            "FLogAudio": "Info"
        }"#;
        let got = import(text).unwrap();
        let kept: Vec<&str> = got.flags.keys().map(String::as_str).collect();
        assert_eq!(kept, ["DFIntGood", "FFlagGood", "FLogAudio"]);
        let skipped: Vec<&str> = got.skipped.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(skipped, ["DFIntBad", "FFlagBad", "FStringNested", "FStringNull"]);
        for s in &got.skipped {
            assert!(!s.why.is_empty() && !s.why.starts_with(&s.name), "{s:?}");
        }
    }

    #[test]
    fn a_document_that_is_not_an_object_is_an_error_and_a_prefixless_name_is_kept_and_noted() {
        assert!(import("[1]").is_err());
        assert!(import("{oops").is_err());
        let got = import(r#"{"CordialX": "1", "FFlagA": "True"}"#).unwrap();
        assert_eq!(got.unrecognised, ["CordialX"]);
        assert_eq!(got.flags.len(), 2);
    }

    #[test]
    fn merging_says_what_was_new_and_what_changed() {
        let mut have = parse(r#"{"FFlagA": "True", "FIntB": "1", "FIntSame": "3"}"#).unwrap();
        let incoming = parse(r#"{"FFlagA": "False", "FIntC": "2", "FIntSame": "3"}"#).unwrap();
        assert_eq!(merge(&mut have, &incoming), (1, 1));
        assert_eq!(have.len(), 4);
        assert_eq!(have["FFlagA"], "False");
        assert_eq!(have["FIntB"], "1", "what the import did not mention stays");
    }

    /// The imported document round-trips through the same writer and parser the
    /// client's loader uses.
    #[test]
    fn an_import_written_out_reads_back_identically() {
        let got = import(r#"{"FFlagA": true, "FLogAudio": "Info", "DFIntX": 7.0}"#).unwrap();
        let dir = std::env::temp_dir().join(format!("cordial-flagimport-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("flags.json");
        write(&path, &got.flags).unwrap();
        assert_eq!(parse(&std::fs::read_to_string(&path).unwrap()).unwrap(), got.flags);
        assert_eq!(got.flags["DFIntX"], "7");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The write is atomic in the sense that matters: no reader ever sees the
    /// destination half-written, because it is renamed into place.
    #[test]
    fn writing_replaces_rather_than_appends() {
        let dir = std::env::temp_dir().join(format!("cordial-flagdoc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("flags.json");

        write(&path, &parse(r#"{"A": "1", "B": "2"}"#).unwrap()).unwrap();
        write(&path, &parse(r#"{"C": "3"}"#).unwrap()).unwrap();

        let back = parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back.len(), 1, "the second write must replace the first");
        assert_eq!(back.get("C").map(String::as_str), Some("3"));
        assert!(!dir.join("flags.json.new").exists(), "the temporary must not be left behind");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
