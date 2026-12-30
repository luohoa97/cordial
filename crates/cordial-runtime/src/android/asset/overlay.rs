//! The files plugins and the user put over the APK's own.
//!
//! A plugin or the user may provide a file that resolves in place of the APK's
//! for the same name (ADR-010, and
//! [ADR-021](../../../../../docs/adr/ADR-021-everything-is-a-plugin.md) for why this
//! is an interception rather than a mount). Nothing is copied, so removing a root
//! is just no longer consulting it. An asset already served stays cached for the
//! process, because Roblox holds a pointer into it.
//!
//! The engine also reads assets through libc, from `setAssetFolder`
//! `<cache>/assets/content` (ADR-021). Both routes share this resolver and index, or
//! an overlay applies to a texture reached one way and not the other.
//!
//! `libroblox.so` imports no `openat`, `fstatat`, `statx` or `open64`, so there is
//! no dirfd-relative bypass; re-check when the build moves
//! (`docs/analysis/undefined-symbols.tsv`). `fstat` takes the fd our `open`
//! returned, so it needs no resolver, but every path-taking function in
//! `native/system_paths.cpp`'s table (`open`, `stat`, `lstat`, `access`) must
//! consult it or none may, or sizes and bytes disagree.

use super::report::{record, Served};
use super::MANAGER;
use crate::ffi_util::{borrow_request, write_response};
use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, c_int};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Where an overlaid file came from, mirroring [`crate::flags::Source`], so "why
/// did this asset change" has an answer.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OverlaySource {
    /// A plugin's overlay root, named by the plugin's id. Ordered before `User`
    /// on purpose: the derived `Ord` sorts a shadow report, with the winning
    /// user layer on top.
    Plugin(String),
    /// The user's own overlay root — see [`user_root`].
    User,
}

impl OverlaySource {
    pub fn describe(&self) -> String {
        match self {
            OverlaySource::User => "user".into(),
            OverlaySource::Plugin(id) => format!("plugin:{id}"),
        }
    }
}

/// One overlay root and who owns it: a directory that mirrors the APK's
/// `assets/` layout.
#[derive(Debug, Clone)]
pub(super) struct OverlayLayer {
    pub(super) source: OverlaySource,
    pub(super) root: PathBuf,
}

/// Every plugin-registered overlay root, in registration order. The user's
/// root is not kept here — it has nowhere to be "registered" from, it is
/// always whatever `user_root` resolves to — so this only ever holds plugins.
pub(super) static PLUGIN_OVERLAYS: Mutex<Vec<OverlayLayer>> = Mutex::new(Vec::new());

/// What one name resolves to, and what it beat to get there.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub source: OverlaySource,
    pub path: PathBuf,
    /// Every layer that also offered this name and lost, lowest priority first,
    /// to answer "why did this file not change". Only knowable at index build.
    pub shadowed: Vec<OverlaySource>,
}

/// Every name any layer offers, merged in precedence order, built once. An index
/// rather than a walk per lookup avoids a stat storm on every asset open, and a
/// miss costs one hash probe, so there is no negative cache to keep coherent.
#[derive(Debug, Default)]
pub struct Index {
    pub(super) files: HashMap<String, Resolved>,
    /// The roots this index was built from, so a report can say which layers
    /// were consulted even when they contributed nothing.
    layers: Vec<(OverlaySource, PathBuf)>,
}

impl Index {
    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&Resolved> {
        self.files.get(name)
    }

    /// Every name the overlay stack provides, in sorted order.
    pub fn names(&self) -> Vec<&str> {
        let mut v: Vec<&str> = self.files.keys().map(String::as_str).collect();
        v.sort_unstable();
        v
    }

    /// Every name more than one layer offered, with the winner and the losers.
    /// Sorted, so two runs over the same roots report the same thing.
    pub fn shadowing(&self) -> Vec<(&str, &Resolved)> {
        let mut v: Vec<(&str, &Resolved)> =
            self.files.iter().filter(|(_, r)| !r.shadowed.is_empty()).map(|(n, r)| (n.as_str(), r)).collect();
        v.sort_unstable_by_key(|(n, _)| *n);
        v
    }
}

/// The built index, or `None` when the stack has changed and it needs
/// rebuilding. Held behind an `Arc` so a lookup clones a pointer and never
/// holds the lock across a filesystem read.
static INDEX: Mutex<Option<Arc<Index>>> = Mutex::new(None);

/// The user's overlay root: `CORDIAL_OVERLAY`, else
/// `$XDG_CONFIG_HOME/cordial/overlay`, else `$HOME/.config/cordial/overlay`. It
/// mirrors the APK's `assets/` layout, as Sober's `asset_overlay` does, and need
/// not exist.
pub fn user_root() -> PathBuf {
    cordial_plugins::mac_stage::overlay_root()
}

/// Register a plugin's overlay root. Re-registering an id moves it to the end of
/// the stack, so "last registered wins" holds.
pub fn register_plugin_root(id: &str, root: PathBuf) {
    let source = OverlaySource::Plugin(id.to_string());
    if let Ok(mut stack) = PLUGIN_OVERLAYS.lock() {
        stack.retain(|l| l.source != source);
        stack.push(OverlayLayer { source, root });
    }
    invalidate();
}

/// Remove a plugin's overlay root. Everything it was serving falls straight
/// back to whatever would have resolved without it — a lower-priority overlay,
/// or the APK — because nothing was ever written into either to begin with.
pub fn unregister_plugin_root(id: &str) {
    let source = OverlaySource::Plugin(id.to_string());
    if let Ok(mut stack) = PLUGIN_OVERLAYS.lock() {
        stack.retain(|l| l.source != source);
    }
    invalidate();
}

/// Drop the built index so the next lookup rebuilds it.
pub(super) fn invalidate() {
    if let Ok(mut held) = INDEX.lock() {
        *held = None;
        NO_OVERLAY.store(false, Ordering::Relaxed);
    }
}

/// Set once the built index is known to hold nothing, so that the libc route
/// costs someone with no overlay one atomic load and no lock.
static NO_OVERLAY: AtomicBool = AtomicBool::new(false);

/// The layer stack, **lowest first**: plugins in registration order, then the
/// user, whose explicit choice beats anything installed (as in
/// [`crate::flags::resolve`]).
fn layers() -> Vec<OverlayLayer> {
    let mut layers = PLUGIN_OVERLAYS.lock().map(|s| s.clone()).unwrap_or_default();
    layers.push(OverlayLayer { source: OverlaySource::User, root: user_root() });
    layers
}

/// Every file under `root`, as names relative to it with `/` separators. A
/// symlink counts only if it stays inside the root; one that escapes is left out
/// of the index, so nothing later has to check again. A root that does not exist
/// contributes nothing.
pub(super) fn walk_root(root: &Path) -> Vec<(String, PathBuf)> {
    let Ok(root) = root.canonicalize() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stack = vec![root.clone()];
    // Each directory once. A link back to a parent was otherwise walked for
    // ever, with `out` growing all the while.
    let mut seen = HashSet::from([root.clone()]);
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // The containment check: canonicalise so a symlink cannot bring in a
            // file from outside the root.
            let Ok(real) = path.canonicalize() else {
                continue;
            };
            if !real.starts_with(&root) {
                continue;
            }
            if real.is_dir() {
                if seen.insert(real.clone()) {
                    stack.push(real);
                }
                continue;
            }
            // Opening a pipe would wait for a writer for ever.
            if !real.is_file() {
                continue;
            }
            let Ok(rel) = real.strip_prefix(&root) else {
                continue;
            };
            // The engine asks in UTF-8, so a name that is not cannot be asked for.
            if let Some(name) = rel.to_str().filter(|name| !name.is_empty()) {
                out.push((name.to_owned(), real));
            }
        }
    }
    out
}

/// Merge every layer into one map, later layers winning and earlier ones
/// recorded as shadowed.
pub(super) fn build_index(layers: &[OverlayLayer]) -> Index {
    let mut files: HashMap<String, Resolved> = HashMap::new();
    for layer in layers {
        for (name, path) in walk_root(&layer.root) {
            match files.get_mut(&name) {
                Some(existing) => {
                    // The loser is remembered for the shadow report, as the map
                    // keeps only winners.
                    let beaten = std::mem::replace(&mut existing.source, layer.source.clone());
                    existing.shadowed.push(beaten);
                    existing.path = path;
                }
                None => {
                    files.insert(name, Resolved { source: layer.source.clone(), path, shadowed: Vec::new() });
                }
            }
        }
    }
    Index { files, layers: layers.iter().map(|l| (l.source.clone(), l.root.clone())).collect() }
}

/// The current index, building it if the stack has changed since the last one.
pub fn index() -> Arc<Index> {
    // Built under the lock, or two threads would each walk every root. Roots are
    // walked at startup, so nobody waits.
    let mut held = INDEX.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(index) = held.as_ref() {
        return Arc::clone(index);
    }
    let built = Arc::new(build_index(&layers()));
    // Allowed on both routes, as the `AAssetManager` one always has, but never
    // quietly: whatever reads it by this name believes the servers it lists. The
    // engine's own HTTPS opens `exe/cacert.pem`, a link this does not redirect.
    if let Some(ca) = built.get("ssl/cacert.pem") {
        tracing::warn!(
            target: "assets",
            "overlay replaces the CA bundle ssl/cacert.pem, from {} ({}); \
             the engine's exe/cacert.pem link still reads the original",
            ca.source.describe(),
            ca.path.display()
        );
    }
    NO_OVERLAY.store(built.is_empty(), Ordering::Relaxed);
    *held = Some(Arc::clone(&built));
    built
}

/// What a reload achieved. `already_cached` counts names the new index provides
/// that were already served: the engine holds pointers into those bytes, so they
/// change only at the next launch. Saying "reloaded" without that would be a
/// stub that lies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reload {
    pub files: usize,
    pub layers: usize,
    pub already_cached: usize,
}

/// Rebuild the overlay index from the roots as they are on disk now.
pub fn reload() -> Reload {
    invalidate();
    let index = index();
    let already_cached = MANAGER
        .get()
        .and_then(|m| m.cache.lock().ok().map(|c| index.files.keys().filter(|n| c.contains_key(*n)).count()))
        .unwrap_or(0);
    Reload { files: index.len(), layers: index.layers.len(), already_cached }
}

/// A cheap fingerprint of every root: file count and newest modification time.
/// Polled rather than inotify'd, because watches must be re-armed per new
/// subdirectory and getting that wrong stops reloads silently. It misses a change
/// that keeps both numbers; the explicit reload covers that.
pub(super) fn roots_signature() -> (usize, std::time::SystemTime) {
    let mut count = 0usize;
    let mut newest = std::time::SystemTime::UNIX_EPOCH;
    for layer in layers() {
        for (_, path) in walk_root(&layer.root) {
            count += 1;
            if let Ok(modified) = std::fs::metadata(&path).and_then(|m| m.modified())
                && modified > newest
            {
                newest = modified;
            }
        }
    }
    (count, newest)
}

/// Start the overlay watcher if `CORDIAL_OVERLAY_WATCH=1`, returning whether one
/// was started. It is never joined or stopped: it holds no lock between polls.
pub fn start_watcher() -> bool {
    if !watch_enabled() {
        return false;
    }
    std::thread::Builder::new()
        .name("overlay-watch".into())
        .spawn(|| {
            let mut last = roots_signature();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                if let Some(report) = watch_tick(&mut last) {
                    // Said on every reload, or names already served read as the
                    // reload having failed.
                    tracing::debug!(
                        target: "assets",
                        "overlay: reloaded, {} file(s) across {} layer(s); {} already loaded \
                         and unchanged until the next launch",
                        report.files, report.layers, report.already_cached
                    );
                }
            }
        })
        .is_ok()
}

/// One poll: reload if the roots changed since `last`. Apart from the thread so
/// it can be tested.
pub(super) fn watch_tick(last: &mut (usize, std::time::SystemTime)) -> Option<Reload> {
    let now = roots_signature();
    if now == *last {
        return None;
    }
    *last = now;
    Some(reload())
}

/// Whether to watch the overlay roots. **Off unless
/// `CORDIAL_OVERLAY_WATCH=1`**, so an overlay nobody is editing costs no
/// wakeups; reload is otherwise an explicit call.
pub fn watch_enabled() -> bool {
    std::env::var_os("CORDIAL_OVERLAY_WATCH").is_some_and(|v| v != "0")
}

/// The live resolution `Manager::read` uses: one probe into the built index.
pub(super) fn resolve_overlay(name: &str) -> Option<(OverlaySource, PathBuf)> {
    index().get(name).map(|r| (r.source.clone(), r.path.clone()))
}

/// Which layer serves `name` now (`"user"`, `"plugin:<id>"`, or `None` for the
/// APK). Diagnostic: an asset cached before the stack changed may differ.
pub fn explain(name: &str) -> Option<String> {
    resolve_overlay(name).map(|(source, _)| source.describe())
}

/// The extracted asset root the engine was given. Until the loader sets it,
/// `resolve_asset_path` redirects nothing, failing closed: the first real path
/// the engine resolves is `ssl/cacert.pem`, and getting that wrong shows up as
/// an unrelated-looking TLS failure.
static ASSET_ROOT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Record the directory `assetFolderPath` points at — the extraction root,
/// **not** its `content` subdirectory, because overlay names are relative to
/// `assets/` and `content/…` is part of the name.
pub fn set_asset_root(dir: &Path) {
    if let Ok(mut held) = ASSET_ROOT.lock() {
        // Both spellings: the engine is handed `dir` as written, and `realpath`
        // gives it the canonical one.
        *held = vec![dir.to_path_buf()];
        held.extend(dir.canonicalize().ok().filter(|c| c != dir));
    }
}

/// Where a path under the extracted asset tree should be read from, or `None` to
/// use it unchanged.
///
/// **Writes are never redirected**, so the engine can never scribble on a
/// plugin's file. Nor is anything outside the asset root: the overlay must not
/// become a general filesystem redirect (ADR-007).
pub fn resolve_asset_path(path: &str, write: bool) -> Option<PathBuf> {
    // A trailing slash asks for a folder, which the index never holds, and `Path`
    // would drop it and answer with a file.
    if write || path.ends_with('/') {
        return None;
    }
    let candidate = Path::new(path);
    // Lexical containment, since `canonicalize` fails on a file not yet
    // extracted. It is enough because the name then goes through the index,
    // which holds only names from inside a root.
    let rel = ASSET_ROOT.lock().ok()?.iter().find_map(|root| candidate.strip_prefix(root).ok())?;
    let name = rel.components().filter_map(|c| c.as_os_str().to_str()).collect::<Vec<_>>().join("/");
    if name.is_empty() || rel.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return None;
    }
    let (source, file) = resolve_overlay(&name)?;
    // Or `unrequested` reports a file as never asked for while the engine reads it.
    record(&name, Served::Overlay(source));
    Some(file)
}

/// The C ABI that every path-taking function in `native/system_paths.cpp` calls,
/// all of them so that sizes and contents agree.
///
/// Writes `out` as a NUL-terminated path and returns 1 when the caller should use
/// it, 0 to use the original. A buffer too small returns 0, never a truncated
/// path.
///
/// # Safety
///
/// `path` is a NUL-terminated C string; `out` points at `out_len` writable
/// bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cordial_overlay_resolve(
    path: *const c_char,
    for_write: c_int,
    out: *mut c_char,
    out_len: usize,
) -> c_int {
    // Before the lookup, not after: resolving records the request, and a call
    // with nowhere to put an answer should not leave one behind.
    if out.is_null() || out_len == 0 {
        return 0;
    }
    // SAFETY: the function's own contract requires `path` be NUL-terminated
    // when it is not null, and a null one is refused by the helper.
    let Some(name) = (unsafe { borrow_request(path) }) else { return 0 };
    if NO_OVERLAY.load(Ordering::Relaxed) {
        return 0;
    }
    let Some(answer) = redirect_bytes(&name.to_string_lossy(), for_write != 0) else {
        return 0;
    };
    // A buffer too small is refused whole rather than truncated, which the
    // helper guarantees: a truncated path names a different file.
    c_int::from(write_response(&answer, out, out_len))
}

/// The redirect for `name` as NUL-terminated bytes, or `None` to use the path
/// as given. Everything `cordial_overlay_resolve` does that is not a pointer.
fn redirect_bytes(name: &str, for_write: bool) -> Option<Vec<u8>> {
    let resolved = resolve_asset_path(name, for_write)?;
    let mut bytes = resolved.as_os_str().as_encoded_bytes().to_vec();
    bytes.push(0);
    Some(bytes)
}
