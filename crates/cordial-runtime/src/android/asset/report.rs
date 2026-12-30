//! What was read and from where, and which overlay files no longer do anything.
//!
//! Every distinct name the engine asks for, with what answered it: the
//! ground-truth list both orphan signals are computed against. Always on, and a
//! set rather than a log, so a name already seen costs one hash lookup.
//!
//! Two signals that must never be merged into one count. *Stale* is an overlay
//! file with no counterpart in the APK, so it can never apply: a defect (a mod
//! shipping `ouch.ogg` where this build reads `oof.ogg`). *Unrequested* exists in
//! the APK but was not asked for this session, perhaps because the feature was
//! never opened: only an observation.

use super::overlay::{index, OverlaySource};
use super::MANAGER;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// What answered a request. Kept apart because a miss is a different fact from
/// a hit and reporting them as one is how a broken overlay looks healthy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Served {
    Overlay(OverlaySource),
    Apk,
    Missing,
}

impl Served {
    pub fn describe(&self) -> String {
        match self {
            Served::Overlay(source) => source.describe(),
            Served::Apk => "apk".into(),
            Served::Missing => "missing".into(),
        }
    }
}

pub(super) static REQUESTED: Mutex<Option<BTreeMap<String, Served>>> = Mutex::new(None);

pub(super) fn record(name: &str, served: Served) {
    if let Ok(mut held) = REQUESTED.lock() {
        held.get_or_insert_with(BTreeMap::new).insert(name.to_string(), served);
    }
}

/// Every distinct asset name requested so far, with what answered it.
pub fn requested() -> BTreeMap<String, Served> {
    REQUESTED.lock().ok().and_then(|h| h.clone()).unwrap_or_default()
}

/// Where the request trace is written: `$XDG_DATA_HOME/cordial/asset-trace.log`,
/// so a run with its own data root keeps its own trace.
pub fn trace_path() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cordial/asset-trace.log")
}

/// Write the request trace, one `name<TAB>source` line per distinct name,
/// sorted. Sorted on the way out so `sort -u` on it is idempotent and two
/// runs can be diffed without preprocessing.
pub fn write_trace(path: &Path) -> std::io::Result<usize> {
    let requested = requested();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut text = String::new();
    for (name, served) in &requested {
        text.push_str(name);
        text.push('\t');
        text.push_str(&served.describe());
        text.push('\n');
    }
    std::fs::write(path, text)?;
    Ok(requested.len())
}

/// An overlay file that matches nothing in the APK's asset tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stale {
    pub name: String,
    pub source: OverlaySource,
}

/// Every name in the APK's `assets/` tree, relative to it. Reads only the zip's
/// central directory.
pub fn apk_asset_names() -> Result<BTreeSet<String>, String> {
    let manager = MANAGER.get().ok_or("no APK is set")?;
    let zip = manager.archive().ok_or_else(|| format!("cannot read {}", manager.apk.display()))?;
    Ok(zip
        .file_names()
        .flatten()
        .filter_map(|n| n.strip_prefix("assets/").map(str::to_string))
        .filter(|n| !n.is_empty() && !n.ends_with('/'))
        .collect())
}

/// The Roblox client version of this APK, as `2.734.917`, or `None`.
///
/// A scan, not a parser: `versionName` sits in the UTF-16 string pool of the
/// binary `AndroidManifest.xml`, and this takes something shaped like a Roblox
/// version from it. An ambiguous scan returns `None`, because a wrong version in
/// a stale-overlay report is worse than none.
pub fn client_version() -> Option<String> {
    let manager = MANAGER.get()?;
    let mut zip = manager.archive()?;
    let mut entry = zip.by_name("AndroidManifest.xml").ok()?;
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry.read_to_end(&mut bytes).ok()?;

    // UTF-16LE with the high byte zero for ASCII, so the ASCII characters sit
    // at even offsets with NULs between them. Pulling those out gives a
    // readable ribbon of the whole pool without decoding it properly.
    let ribbon: String = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .filter(|c| c[1] == 0)
        .map(|c| if c[0].is_ascii_graphic() { c[0] as char } else { '\n' })
        .collect();
    ribbon.split('\n').find(|token| is_client_version(token)).map(str::to_string)
}

/// Whether a token looks like a Roblox client version, three dotted numbers with
/// a three-digit middle. Narrow so a library version in the same string pool does
/// not match.
pub(super) fn is_client_version(token: &str) -> bool {
    let parts: Vec<&str> = token.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && parts[1].len() == 3
}

/// Overlay files that match nothing in `apk`. Sorted, so a report is stable.
pub fn stale(apk: &BTreeSet<String>) -> Vec<Stale> {
    let index = index();
    let mut out: Vec<Stale> = index
        .files
        .iter()
        .filter(|(name, _)| !apk.contains(*name))
        .map(|(name, r)| Stale { name: name.clone(), source: r.source.clone() })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Overlay files that `apk` has and the engine never asked for in this session.
/// Weaker than [`stale`], and wherever it is shown that caveat must come with it:
/// a run that never joins an experience leaves almost everything unrequested.
pub fn unrequested(apk: &BTreeSet<String>) -> Vec<Stale> {
    let asked = requested();
    let index = index();
    let mut out: Vec<Stale> = index
        .files
        .iter()
        .filter(|(name, _)| apk.contains(*name) && !asked.contains_key(*name))
        .map(|(name, r)| Stale { name: name.clone(), source: r.source.clone() })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// A one-line summary per plugin of stale overlay files, naming the client build
/// because "no longer matches anything" means nothing without one.
pub fn stale_report(apk: &BTreeSet<String>, build: &str) -> Vec<String> {
    let mut per_source: BTreeMap<String, usize> = BTreeMap::new();
    for orphan in stale(apk) {
        *per_source.entry(orphan.source.describe()).or_default() += 1;
    }
    per_source
        .into_iter()
        .map(|(source, count)| {
            let (files, verb) = if count == 1 { ("file", "matches") } else { ("files", "match") };
            format!("{source}: {count} {files} no longer {verb} anything in client {build}")
        })
        .collect()
}

/// Which layer beat which, for every name more than one layer offered.
///
/// `user:my-fonts wins over plugin:retro-ui   content/fonts/…`
pub fn shadow_report() -> Vec<String> {
    let index = index();
    index
        .shadowing()
        .into_iter()
        .map(|(name, resolved)| {
            let losers: Vec<String> = resolved.shadowed.iter().map(OverlaySource::describe).collect();
            format!("{} wins over {}   {name}", resolved.source.describe(), losers.join(", "))
        })
        .collect()
}
