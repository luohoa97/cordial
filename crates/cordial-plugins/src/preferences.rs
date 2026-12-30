//! What a plugin declares it wants asked, and the answers Cordial keeps.
//!
//! A plugin's code has no display (ADR-003), so it lays its page out in `plugin.json` and Cordial
//! builds the widgets ([ADR-096](../../../docs/adr/ADR-096-plugin-pages.md)).
//!
//! ```json
//! {
//!   "id": "example",
//!   "entry": "main.ts",
//!   "preferences": [
//!     { "key": "loud", "type": "bool", "title": "Be loud", "default": false },
//!     { "key": "level", "type": "int", "title": "Level", "default": 3,
//!       "minimum": 1, "maximum": 10, "group": "Tuning" }
//!   ]
//! }
//! ```
//!
//! A plugin has a page exactly when it declares a field; there is no separate flag to disagree.
//!
//! **Cordial is the only writer, and this is not `settings.json`.** [`crate::settings`] is
//! replaced whole by the plugin's `settings.set`, which would lose what a user typed. Preferences
//! live beside it at `<profile>/plugins/<id>/preferences.json` (ADR-013) with deliberately no
//! `preferences.set`: a plugin that rewrote them could show its own choice back as the user's.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// How many fields one plugin may declare: a longer page is unusable, and a generated manifest
/// must not have the GTK thread build ten thousand widgets.
pub const MAX_FIELDS: usize = 64;

/// How long a `text` answer may be, so one paste cannot make the document megabytes. Not a
/// security boundary: the whole document is capped at `MAX_BYTES` as well.
pub const MAX_TEXT_BYTES: usize = 4 * 1024;

/// How many items a `list` answer may hold, for the same reason as [`MAX_FIELDS`].
pub const MAX_ITEMS: usize = 32;

/// How large a preview file may be. It is read and drawn on the GTK thread.
pub const MAX_PREVIEW_BYTES: u64 = 256 * 1024;

/// One declared field, as it appears in `plugin.json`.
///
/// `title` and `description` are the author's words shown in Cordial's own window, so
/// [`Declaration::check`] refuses control characters: a row that can draw outside itself is what
/// ADR-020 exists to prevent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Declaration {
    pub key: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Which `AdwPreferencesGroup` this row joins. Fields with no group go in
    /// an untitled group at the top, which is what libadwaita does with a
    /// group that has no title anyway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Show this row only while an earlier one has a given answer.
    #[serde(default, rename = "show-when", skip_serializing_if = "Option::is_none")]
    pub show_when: Option<ShowWhen>,
    #[serde(flatten)]
    pub field: Field,
}

/// The answer another row must have for a row to be on the page.
///
/// `key` names a row declared **earlier**, so two rows cannot wait for each other.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShowWhen {
    pub key: String,
    pub is: serde_json::Value,
}

/// A picture at the top of the page: an SVG file the plugin ships, redrawn as answers change.
///
/// `{{key}}` in the file becomes that row's answer ([`fill`]). It is only ever drawn, so nothing in
/// it can be pressed or typed into.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preview {
    /// Inside the plugin's own directory; see [`crate::manifest::Plugin::preview_path`].
    pub file: String,
    /// What the picture shows, for somebody who cannot see it.
    pub description: String,
    /// Example values for `{name}` written inside a text answer, for a plugin that fills such names
    /// in itself. Empty, braces are drawn as typed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub samples: BTreeMap<String, String>,
}

/// The five shapes a field can have, and the row each becomes. Adding one changes this enum and
/// the renderer together, or a field would silently not appear.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Field {
    /// `AdwSwitchRow`.
    Bool {
        #[serde(default)]
        default: bool,
    },
    /// `AdwSpinRow`. `minimum` and `maximum` bound it; without them the row
    /// still needs an adjustment, so [`Field::bounds`] supplies a range rather
    /// than leaving the renderer to invent one per call site. With `slider` it is a slider, which
    /// needs both.
    Int {
        #[serde(default)]
        default: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        minimum: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        maximum: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<i64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        slider: bool,
    },
    /// `AdwComboRow`, one entry per option.
    Choice { default: String, options: Vec<Choice> },
    /// `AdwEntryRow`.
    Text {
        #[serde(default)]
        default: String,
    },
    /// `AdwExpanderRow` holding one row per item, which the user adds to and removes from. Items
    /// are short lines of text, no two alike.
    List {
        #[serde(default)]
        default: Vec<String>,
    },
}

/// One entry of a [`Field::Choice`]. `value` is what is stored and the plugin compares against;
/// `label` is prose, and changing it must not reset anyone's choice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

impl Field {
    /// The value this field takes when nothing has been saved, or when what was
    /// saved no longer fits the declaration.
    pub fn default_value(&self) -> serde_json::Value {
        match self {
            Field::Bool { default } => serde_json::Value::Bool(*default),
            Field::Int { default, .. } => serde_json::Value::from(*default),
            Field::Choice { default, .. } => serde_json::Value::String(default.clone()),
            Field::Text { default } => serde_json::Value::String(default.clone()),
            Field::List { default } => serde_json::Value::from(default.clone()),
        }
    }

    /// The spin range for an `Int`, with the declared default inside it; `None` for every other
    /// shape.
    ///
    /// Decided here rather than in the renderer so that what a row can produce and what a plugin
    /// can be handed agree. A missing bound is wide but keeps the arithmetic within `i32`.
    pub fn bounds(&self) -> Option<(i64, i64)> {
        let Field::Int { default, minimum, maximum, .. } = self else {
            return None;
        };
        let low = minimum.unwrap_or(i64::from(i32::MIN)).min(*default);
        let high = maximum.unwrap_or(i64::from(i32::MAX)).max(*default);
        Some((low, high))
    }

    /// Whether `value` is something this field could have produced. Strict about JSON types,
    /// because the plugin assumes the type it declared.
    pub fn accepts(&self, value: &serde_json::Value) -> bool {
        match self {
            Field::Bool { .. } => value.is_boolean(),
            Field::Int { minimum, maximum, .. } => {
                let Some(n) = value.as_i64() else { return false };
                minimum.is_none_or(|lo| n >= lo) && maximum.is_none_or(|hi| n <= hi)
            }
            Field::Choice { options, .. } => value.as_str().is_some_and(|s| options.iter().any(|o| o.value == s)),
            Field::Text { .. } => value.as_str().is_some_and(|s| s.len() <= MAX_TEXT_BYTES),
            Field::List { .. } => value.as_array().is_some_and(|items| {
                let mut seen = BTreeSet::new();
                items.len() <= MAX_ITEMS
                    && items.iter().all(|i| i.as_str().is_some_and(|s| is_drawable(s) && seen.insert(s)))
            }),
        }
    }

    /// The name used in errors and in the manifest, so a message about a bad
    /// declaration quotes the word the author actually typed.
    pub fn type_name(&self) -> &'static str {
        match self {
            Field::Bool { .. } => "bool",
            Field::Int { .. } => "int",
            Field::Choice { .. } => "choice",
            Field::Text { .. } => "text",
            Field::List { .. } => "list",
        }
    }
}

/// Whether a string may be a preference key: the [`crate::manifest::is_valid_id`] alphabet, for
/// legibility. A key never becomes a path component.
pub fn is_valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 64 && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Text that can be drawn in a row without escaping. Refused at parse rather than stripped at
/// render, so the author is told.
fn is_drawable(text: &str) -> bool {
    !text.is_empty() && text.len() <= 200 && !text.chars().any(|c| c.is_control())
}

impl Declaration {
    /// Whether this one declaration is coherent on its own. Uniqueness is [`check_all`]'s job.
    pub fn check(&self) -> Result<(), String> {
        if !is_valid_key(&self.key) {
            return Err(format!(
                "preference key {:?} may only contain letters, digits, dashes and underscores",
                self.key
            ));
        }
        if !is_drawable(&self.title) {
            return Err(format!(
                "preference {:?} needs a title of at most 200 characters and no line breaks",
                self.key
            ));
        }
        if !self.description.is_empty() && !is_drawable(&self.description) {
            return Err(format!(
                "preference {:?} has a description with a line break or control character in it",
                self.key
            ));
        }
        if let Some(group) = &self.group
            && !is_drawable(group)
        {
            return Err(format!(
                "preference {:?} names a group with a line break or control character in it",
                self.key
            ));
        }
        match &self.field {
            Field::Int { default, minimum, maximum, step, slider } => {
                if *slider && (minimum.is_none() || maximum.is_none()) {
                    return Err(format!("preference {:?} is a slider, so it needs a minimum and a maximum", self.key));
                }
                if let (Some(lo), Some(hi)) = (minimum, maximum)
                    && lo > hi
                {
                    return Err(format!("preference {:?} has minimum {lo} above maximum {hi}", self.key));
                }
                // A default outside its range would show an impossible value, or clamp and save
                // one the author never chose.
                if !self.field.accepts(&serde_json::Value::from(*default)) {
                    return Err(format!(
                        "preference {:?} defaults to {default}, which is outside its own range",
                        self.key
                    ));
                }
                if let Some(step) = step
                    && *step <= 0
                {
                    return Err(format!("preference {:?} has a step of {step}; it must be positive", self.key));
                }
            }
            Field::Choice { default, options } => {
                if options.is_empty() {
                    return Err(format!("preference {:?} is a choice with no options", self.key));
                }
                let mut seen = BTreeSet::new();
                for option in options {
                    if !seen.insert(&option.value) {
                        return Err(format!("preference {:?} offers {:?} twice", self.key, option.value));
                    }
                    if !is_drawable(&option.label) {
                        return Err(format!(
                            "preference {:?} has an option label with a line break or control \
                             character in it",
                            self.key
                        ));
                    }
                }
                if !options.iter().any(|o| &o.value == default) {
                    return Err(format!(
                        "preference {:?} defaults to {default:?}, which is not one of its options",
                        self.key
                    ));
                }
            }
            Field::Text { default } => {
                if default.len() > MAX_TEXT_BYTES {
                    return Err(format!("preference {:?} has a default longer than {MAX_TEXT_BYTES} bytes", self.key));
                }
                if default.chars().any(|c| c.is_control()) {
                    return Err(format!("preference {:?} has a control character in its default", self.key));
                }
            }
            Field::List { default } => {
                if !self.field.accepts(&self.field.default_value()) {
                    return Err(format!(
                        "preference {:?} has a default list of {} items; it may hold {MAX_ITEMS}, no two the same, \
                         each at most 200 characters with no line breaks",
                        self.key,
                        default.len()
                    ));
                }
            }
            Field::Bool { .. } => {}
        }
        Ok(())
    }
}

/// Whether a whole declaration list is usable. A bad field refuses the plugin rather than being
/// pruned, which would leave a page quietly missing a row.
pub fn check_all(fields: &[Declaration]) -> Result<(), String> {
    if fields.len() > MAX_FIELDS {
        return Err(format!("{} preferences declared; the limit is {MAX_FIELDS}", fields.len()));
    }
    let mut seen: BTreeMap<&str, &Field> = BTreeMap::new();
    for field in fields {
        field.check()?;
        if let Some(when) = &field.show_when {
            let Some(other) = seen.get(when.key.as_str()) else {
                return Err(format!(
                    "preference {:?} is shown when {:?} has an answer, but no earlier preference has that key",
                    field.key, when.key
                ));
            };
            // A row waiting for an answer nobody can give would never appear.
            if !other.accepts(&when.is) {
                return Err(format!(
                    "preference {:?} is shown when {:?} is {}, which it can never be",
                    field.key, when.key, when.is
                ));
            }
        }
        if seen.insert(&field.key, &field.field).is_some() {
            return Err(format!("preference key {:?} is declared twice", field.key));
        }
    }
    Ok(())
}

/// The keys of the rows that are on the page, given the answers. A row that waits for one that is
/// itself hidden is hidden too.
///
/// Only the page asks. A hidden row keeps its answer and the plugin still gets it, or turning a
/// switch off and on would lose what was set behind it.
pub fn shown<'a>(fields: &'a [Declaration], values: &BTreeMap<String, serde_json::Value>) -> BTreeSet<&'a str> {
    let mut out = BTreeSet::new();
    for field in fields {
        let on = field
            .show_when
            .as_ref()
            .is_none_or(|when| out.contains(when.key.as_str()) && values.get(&when.key) == Some(&when.is));
        if on {
            out.insert(field.key.as_str());
        }
    }
    out
}

/// A preview file with every `{{key}}` replaced by that answer, and `{{key|other}}` by `other` while
/// the answer is empty.
///
/// Answers are escaped, so what somebody typed cannot add an element, and never searched for more
/// `{{key}}`. With `samples`, a `{name}` in a text answer is replaced by its sample, and an answer
/// naming something else counts as empty. A switch is `1` or `0`, to use as an `opacity`. A key
/// nothing declares is left as written, so a typo shows in the picture.
pub fn fill(
    template: &str,
    values: &BTreeMap<String, serde_json::Value>,
    samples: &BTreeMap<String, String>,
) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some((before, after)) = rest.split_once("{{") {
        out.push_str(before);
        let found = after.split_once("}}").and_then(|(inside, tail)| {
            let (key, other) = inside.split_once('|').map_or((inside, None), |(k, o)| (k, Some(o)));
            Some((values.get(key.trim())?, other, tail))
        });
        match found {
            Some((value, other, tail)) => {
                let sampled = value
                    .as_str()
                    .filter(|_| !samples.is_empty())
                    .map(|text| serde_json::Value::from(sample(text, samples).unwrap_or_default()));
                let value = sampled.as_ref().unwrap_or(value);
                match other {
                    // The fallback is the file's own text, so it is already XML.
                    Some(other) if value.as_str() == Some("") => out.push_str(other),
                    _ => escape_into(&mut out, value),
                }
                rest = tail;
            }
            None => {
                out.push_str("{{");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `text` with every `{name}` replaced by its sample, or `None` when one has no sample.
fn sample(text: &str, samples: &BTreeMap<String, String>) -> Option<String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('{') {
        out.push_str(before);
        match after.split_once('}') {
            Some((name, tail)) if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => {
                out.push_str(samples.get(name)?);
                rest = tail;
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Some(out)
}

fn escape_into(out: &mut String, value: &serde_json::Value) {
    let text = match value {
        serde_json::Value::Bool(on) => u8::from(*on).to_string(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(items) => items.iter().filter_map(|i| i.as_str()).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    };
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // XML has no way to write most of them, and one makes the file unreadable.
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
}

/// The complete, valid set of answers for `fields`, given whatever is saved: every declared key is
/// present and fits, so a plugin never has to default or type-check.
///
/// A saved value that no longer fits (a narrowed range, a renamed option) falls back to the
/// default and is **reported**, since a silent revert looks like one that never saved. Keys that
/// nothing declares are dropped.
pub fn effective(
    fields: &[Declaration],
    saved: &serde_json::Value,
    report: &mut dyn FnMut(&str),
) -> BTreeMap<String, serde_json::Value> {
    let mut out = BTreeMap::new();
    for field in fields {
        let value = match saved.get(&field.key) {
            Some(v) if field.field.accepts(v) => v.clone(),
            Some(v) => {
                report(&format!(
                    "{:?} was saved as {v}, which no longer fits its {} declaration; using the \
                     default instead",
                    field.key,
                    field.field.type_name()
                ));
                field.field.default_value()
            }
            None => field.field.default_value(),
        };
        out.insert(field.key.clone(), value);
    }
    out
}

/// Cordial's hold on every plugin's answers within one profile. Shaped like
/// [`crate::settings::Store`] but with a different writer: that one is the plugin's.
#[derive(Debug, Clone)]
pub struct Store {
    profile_dir: PathBuf,
}

/// How large a preferences document may be. The fields are bounded by construction; this is the
/// backstop for a hand-edited or stale file, so opening a page never parses something huge on the
/// GTK thread.
const MAX_BYTES: usize = 512 * 1024;

impl Store {
    pub fn new(profile_dir: impl Into<PathBuf>) -> Self {
        Store { profile_dir: profile_dir.into() }
    }

    pub fn profile_dir(&self) -> &Path {
        &self.profile_dir
    }

    /// Where `plugin_id`'s answers live, refusing an id that could name anything else. Checked in
    /// the function that turns the string into a path, so no caller can skip it.
    pub fn path_for(&self, plugin_id: &str) -> Result<PathBuf, String> {
        if !crate::manifest::is_valid_id(plugin_id) {
            return Err(format!("{plugin_id:?} is not a usable plugin id, so it has no preferences"));
        }
        Ok(self.profile_dir.join("plugins").join(plugin_id).join("preferences.json"))
    }

    /// What is saved for this plugin, or an empty document.
    ///
    /// A missing file is a first launch. A present but unreadable one is an error, because "nothing
    /// saved" invites the caller to write over what the user had.
    pub fn read(&self, plugin_id: &str) -> Result<serde_json::Value, String> {
        let path = self.path_for(plugin_id)?;
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(serde_json::json!({})),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        if text.len() > MAX_BYTES {
            return Err(format!("{} is {} bytes; the limit is {MAX_BYTES}", path.display(), text.len()));
        }
        match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(v) if v.is_object() => Ok(v),
            Ok(_) => Err(format!("{} is not a JSON object", path.display())),
            Err(e) => Err(format!("{} is not usable ({e})", path.display())),
        }
    }

    /// The answers a plugin should be handed: saved where valid, defaults elsewhere. The renderer
    /// and the plugin host both use this, so the page and the plugin cannot disagree.
    pub fn effective_for(
        &self,
        plugin_id: &str,
        fields: &[Declaration],
    ) -> Result<BTreeMap<String, serde_json::Value>, String> {
        let saved = self.read(plugin_id)?;
        let mut out = Vec::new();
        let values = effective(fields, &saved, &mut |line| out.push(line.to_string()));
        for line in out {
            tracing::warn!(target: "plugins", "plugin {plugin_id}: preference {line}");
        }
        Ok(values)
    }

    /// Save one answer, leaving every other key alone: the writer is one row and knows one key,
    /// so replacing the document would discard the rest.
    ///
    /// Refuses a value the declaration would not accept.
    pub fn set(
        &self,
        plugin_id: &str,
        fields: &[Declaration],
        key: &str,
        value: serde_json::Value,
    ) -> Result<(), String> {
        let Some(field) = fields.iter().find(|f| f.key == key) else {
            return Err(format!("{plugin_id:?} declares no preference called {key:?}"));
        };
        if !field.field.accepts(&value) {
            return Err(format!(
                "{value} is not a usable value for the {} preference {key:?}",
                field.field.type_name()
            ));
        }

        // Read the file, not a cached copy: writing back a stale map would lose an answer.
        let mut document = match self.read(plugin_id) {
            Ok(d) => d,
            // An unparseable document is replaced, or the page would be unusable until somebody
            // deleted the file. Logged so it is not discovered as data loss.
            Err(why) => {
                tracing::warn!(target: "plugins", "plugin {plugin_id}: starting a fresh preferences document ({why})");
                serde_json::json!({})
            }
        };
        let Some(object) = document.as_object_mut() else {
            return Err("preferences must be a JSON object".into());
        };
        object.insert(key.to_string(), value);

        // Undeclared keys are dropped on write, or the file grows with every field the plugin
        // ever had.
        let declared: BTreeSet<&str> = fields.iter().map(|f| f.key.as_str()).collect();
        object.retain(|k, _| declared.contains(k.as_str()));

        self.write_document(plugin_id, &document)
    }

    /// Forget every answer for this plugin.
    ///
    /// Deletes the file rather than writing the defaults, so a plugin that later changes a default
    /// still governs what the user never set.
    pub fn reset(&self, plugin_id: &str) -> Result<(), String> {
        let path = self.path_for(plugin_id)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    fn write_document(&self, plugin_id: &str, document: &serde_json::Value) -> Result<(), String> {
        let text = serde_json::to_string_pretty(document).map_err(|e| e.to_string())?;
        if text.len() > MAX_BYTES {
            return Err(format!("preferences are {} bytes; the limit is {MAX_BYTES}", text.len()));
        }
        let path = self.path_for(plugin_id)?;
        let dir = path.parent().expect("path_for always joins at least one component");
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // Written alongside and renamed, the same as every other per-plugin
        // document here: a launcher killed mid-write must leave the previous
        // valid answers rather than a half-file that reads back as malformed.
        let tmp = path.with_extension("json.new");
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// Answer one already-authorised `preferences.get`.
///
/// There is no `preferences.set` and there will not be one (module documentation); writing is
/// [`Store::set`], reached only from a row the user touched. `plugin_id` is Cordial's record of
/// which process is on the pipe, never a field of the request.
pub fn serve(
    store: Option<&Store>,
    fields: &[Declaration],
    plugin_id: &str,
    req: &crate::protocol::Request,
) -> crate::protocol::Response {
    use crate::protocol::Response;
    match req.method.as_str() {
        "preferences.get" => {
            let Some(store) = store else {
                // Answering `{}` with no profile behind it would tell the
                // plugin the user had chosen every default, which is a claim
                // and not a reading. `settings.rs` refuses the same way.
                return Response::Error {
                    id: req.id,
                    message: format!("{} needs an open profile; this Cordial has nowhere to keep answers", req.method),
                };
            };
            match store.effective_for(plugin_id, fields) {
                Ok(values) => Response::Ok { id: req.id, result: serde_json::to_value(values).unwrap_or_default() },
                Err(message) => Response::Error { id: req.id, message },
            }
        }
        other => Response::Error { id: req.id, message: format!("{other:?} is not a preferences method") },
    }
}

#[cfg(test)]
mod tests;
