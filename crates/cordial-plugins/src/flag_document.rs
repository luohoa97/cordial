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
mod tests;
