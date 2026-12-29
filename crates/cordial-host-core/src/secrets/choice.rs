//! The choice Settings saves, and moving what is already stored when it changes.
//!
//! It is a file of its own, `$XDG_CONFIG_HOME/cordial/secret-store`, and not a
//! key in `shell.json`, because [`super::configured`] reads it in the client too,
//! including a `cordial-run` started by hand.
//!
//! A change copies everything to the new store, saves the choice, and only then
//! deletes the old copies, so a failure part-way leaves what worked in place.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use super::file::{read_file, shred, write_private};
use super::keyring::{ask, encode_keyring, read_keyring, read_keyring_with, service, Answer, Ask};
use super::migration::login_behind;
use super::{
    attributes, decide, is_marker, settle_owed, usable, Kind, Store, CALL_TIMEOUT, LOCAL_STORAGE_FILE,
    LOCAL_STORAGE_SCHEMA, SETTING,
};

pub(crate) const KINDS: [Kind; 3] = [Kind::Cookies, Kind::Identity, Kind::WebCookies];

/// The engine's secure values as their file holds them: account, then name.
type Values = BTreeMap<String, BTreeMap<String, String>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Choice {
    /// The keyring when it is usable, otherwise the file.
    #[default]
    Automatic,
    Keyring,
    File,
}

impl Choice {
    /// The word [`SETTING`] uses for it.
    pub fn as_str(self) -> &'static str {
        match self {
            Choice::Automatic => "auto",
            Choice::Keyring => "keyring",
            Choice::File => "file",
        }
    }
}

/// [`SETTING`], when it is set to anything. It wins over the saved choice.
pub fn overridden() -> Option<String> {
    std::env::var(SETTING).ok().filter(|v| !v.is_empty())
}

/// The word in force: [`overridden`], or what Settings saved. Everything that
/// reports or uses the choice asks here, so none of them knows only half of it.
pub fn requested() -> String {
    overridden().unwrap_or_else(|| saved().as_str().to_string())
}

fn saved_path() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|config| config.join("cordial/secret-store"))
}

/// What Settings last saved. Missing or unrecognised is `Automatic`.
pub fn saved() -> Choice {
    match saved_path().and_then(|p| std::fs::read_to_string(p).ok()).as_deref().map(str::trim) {
        Some("keyring") => Choice::Keyring,
        Some("file") => Choice::File,
        _ => Choice::Automatic,
    }
}

fn save_choice(path: &Path, choice: Choice) -> Result<(), String> {
    let written = match choice {
        Choice::Automatic => match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
        _ => path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(path, choice.as_str())),
    };
    written.map_err(|e| format!("the setting could not be saved to {} ({e})", path.display()))
}

/// Save `choice` and move the sign-in of every profile in `profiles` to where it
/// now belongs. The caller holds each profile's claim: a running client has
/// already decided where it writes.
///
/// On `Err` nothing has been deleted and the saved choice is what it was.
pub fn change(choice: Choice, profiles: &[PathBuf]) -> Result<(), String> {
    let path = saved_path().ok_or("there is no home directory to save the setting in")?;
    change_with(choice, saved(), &path, profiles, usable)
}

pub(super) fn change_with(
    choice: Choice,
    before: Choice,
    path: &Path,
    profiles: &[PathBuf],
    probe: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    let store = |c: Choice| decide(c.as_str(), Path::new("cookies"), &probe).0;
    // A keyring that is not usable is neither read nor emptied: there is nothing
    // to move from it, and `keyring` without one keeps the file and ignores it.
    let into = match (store(before), store(choice)) {
        (Store::Keyring, Store::File) => Store::File,
        (Store::File, Store::Keyring) => Store::Keyring,
        _ => return save_choice(path, choice),
    };

    for dir in profiles {
        // Or a deleted profile's items would be copied into the new one's files.
        for kind in KINDS {
            settle_owed(dir, kind);
        }
        let copied = match into {
            Store::Keyring => copy_to_keyring(dir, &service),
            _ => copy_to_files(dir),
        };
        copied.map_err(|why| format!("{}: {why}", dir.display()))?;
    }
    save_choice(path, choice)?;
    for dir in profiles {
        if let Err(why) = remove_old(dir, into) {
            tracing::warn!(target: "secrets", "{}: moved, but the old copy is still there ({why})", dir.display());
        }
    }
    Ok(())
}

pub(super) fn local_attributes(dir: &Path) -> HashMap<String, String> {
    HashMap::from([
        ("xdg:schema".to_string(), LOCAL_STORAGE_SCHEMA.to_string()),
        ("application".to_string(), "cordial".to_string()),
        ("profile".to_string(), dir.display().to_string()),
    ])
}

pub(super) fn local_label(dir: &Path, key: &str) -> String {
    let profile = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    format!("Cordial: Roblox local storage ({key}) for profile {profile:?}")
}

fn file_values(dir: &Path) -> Result<Values, String> {
    let path = dir.join(LOCAL_STORAGE_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).map_err(|_| format!("{} is not readable", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Values::new()),
        Err(e) => Err(format!("{} could not be read ({e})", path.display())),
    }
}

/// Write an item and ask for it back: `adopt_file`'s rule that a write which
/// reported success is not yet grounds for deleting the other copy.
fn store_item(
    ask: &dyn Fn(Ask) -> Answer,
    attrs: HashMap<String, String>,
    label: String,
    stored: String,
    plain: &str,
) -> Result<(), String> {
    ask(Ask::Write { attrs: attrs.clone(), label, body: stored })?;
    match read_keyring_with(ask, &attrs)? {
        Some(back) if back == plain => Ok(()),
        _ => Err("the secret service did not hand back what it was given".to_string()),
    }
}

pub(super) fn copy_to_keyring(dir: &Path, ask: &dyn Fn(Ask) -> Answer) -> Result<(), String> {
    for kind in KINDS {
        // A sign-out's marker is not a body. `load` acts on it.
        if let Some(body) = read_file(&dir.join(kind.name())).filter(|body| !body.is_empty()) {
            // Signed out, over a login: see `login_behind`.
            if login_behind(dir, kind, &body, ask)?.is_some() {
                continue;
            }
            store_item(ask, attributes(dir, kind), kind.label(dir), encode_keyring(&body), &body)?;
        }
    }
    for (user, values) in file_values(dir)? {
        for (key, value) in values {
            let mut attrs = local_attributes(dir);
            attrs.insert("user".to_string(), user.clone());
            attrs.insert("key".to_string(), key.clone());
            // Unencoded, as the client writes these.
            store_item(ask, attrs, local_label(dir, &key), value.clone(), &value)?;
        }
    }
    Ok(())
}

fn copy_to_files(dir: &Path) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("the file could not be written ({e})");
    for kind in KINDS {
        // A file already there is newer than the keyring item: see `load`.
        if dir.join(kind.name()).exists() {
            continue;
        }
        if let Some(body) = read_keyring(&attributes(dir, kind))? {
            write_private(dir, kind.name(), &body).map_err(failed)?;
        }
    }
    let listed = ask(Ask::List(local_attributes(dir)), CALL_TIMEOUT)?.unwrap_or_default();
    let listed: Vec<(HashMap<String, String>, String)> =
        serde_json::from_str(&listed).map_err(|_| "the stored values could not be listed".to_string())?;
    if listed.is_empty() {
        return Ok(());
    }
    let mut values = file_values(dir)?;
    for (attrs, value) in listed {
        if let (Some(user), Some(key)) = (attrs.get("user"), attrs.get("key")) {
            values.entry(user.clone()).or_default().insert(key.clone(), value);
        }
    }
    let body = serde_json::to_string(&values).map_err(|_| "the values could not be written".to_string())?;
    write_private(dir, LOCAL_STORAGE_FILE, &body).map_err(failed)
}

pub(super) fn remove_old(dir: &Path, into: Store) -> Result<(), String> {
    if into == Store::Keyring {
        for name in KINDS.map(Kind::name).into_iter().chain([LOCAL_STORAGE_FILE]) {
            let file = dir.join(name);
            if file.exists() && !is_marker(&file) {
                shred(&file).map_err(|e| format!("{} could not be destroyed ({e})", file.display()))?;
            }
        }
        return Ok(());
    }
    for attrs in KINDS.map(|kind| attributes(dir, kind)).into_iter().chain([local_attributes(dir)]) {
        ask(Ask::Remove(attrs), CALL_TIMEOUT)?;
    }
    Ok(())
}
