//! `AAssetManager`: Roblox's assets, read out of the APK (a zip, under
//! `assets/`). The engine loads every shader, font and texture through it.
//!
//! Roblox uses the whole-buffer half of the API (`AAsset_getBuffer`,
//! `AAsset_getLength`) rather than streaming `AAsset_read`, so an asset is just
//! its decompressed bytes. Every lookup consults the overlay stack first
//! ([ADR-010](../../../../docs/adr/ADR-010-plugin-asset-overlays.md)): plugins
//! and the user may provide files that resolve in place of the APK's, without
//! Cordial writing into the APK or anything extracted from it.

use crate::ffi_util::{borrow_request, drop_handle, handle_mut, handle_ref, into_handle, store_out, write_response};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{c_char, c_int, c_void};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// One opened asset. The pointer handed back to Roblox is a `Box::into_raw` of
/// this, which is what an `AAsset*` is as far as the engine is concerned.
struct Asset {
    /// Borrowed from the cache, not copied. Roblox opens the same assets
    /// repeatedly; copying each time would double the memory for no benefit,
    /// since the cached bytes already live for the process.
    bytes: &'static [u8],
}

/// A reader over the APK that is cheap to clone and safe to use from any thread.
/// `ZipArchive<R>` keeps the parsed central directory behind an `Arc`, so with
/// `R: Clone` (which `File` is not) it is parsed once, not once per asset.
///
/// **Positioned reads, not a shared seek offset.** Each read is a `pread` at this
/// handle's own `pos`, so clones cannot move each other's cursor, which would
/// serve one asset the bytes of another.
#[derive(Clone)]
struct ApkReader {
    file: Arc<File>,
    pos: u64,
    len: u64,
}

impl ApkReader {
    fn open(path: &Path) -> std::io::Result<ApkReader> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(ApkReader { file: Arc::new(file), pos: 0, len })
    }
}

impl Read for ApkReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.file.read_at(buf, self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for ApkReader {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        // The zip reader seeks backwards from the end to find the central
        // directory, so `End(-22)` is ordinary and a negative result is an
        // error rather than a wrap.
        let next = match from {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::End(n) => self.len as i64 + n,
            SeekFrom::Current(n) => self.pos as i64 + n,
        };
        if next < 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before the start of the APK"));
        }
        self.pos = next as u64;
        Ok(self.pos)
    }
}

struct Manager {
    apk: PathBuf,
    /// The archive with its central directory parsed, cloned per read. Built
    /// lazily, so an unreadable file fails at the read rather than at startup.
    /// `None` is reported as a miss. Not a `Mutex<ZipArchive<_>>`: `by_name`
    /// needs `&mut`, so the lock would be held across the inflate, serialising
    /// the twenty-odd threads the engine asks from.
    archive: OnceLock<Option<zip::ZipArchive<ApkReader>>>,
    /// Contents, keyed by path inside `assets/`: heap copies, or slices of
    /// [`Self::mapped`]. The engine reopens the same assets, and callers assume
    /// an `AAsset_getBuffer` pointer stays valid after the close.
    cache: Mutex<HashMap<String, &'static [u8]>>,
    /// Whether [`may_map`] allowed this APK.
    map_apk: bool,
    /// The whole APK, mapped from the descriptor `archive` reads, so the offsets
    /// cannot belong to a file renamed over it since.
    mapped: OnceLock<&'static [u8]>,
}

/// A `base.apk` its store entry still vouches for. Its signature was checked
/// when it was filed, so the zip's CRC is not checked again, and the store only
/// renames over it (ADR-054), so a mapping of it is not cut short. Anything
/// else, such as `CORDIAL_APK`, may be rewritten in place and is copied.
fn may_map(apk: &Path) -> bool {
    apk.file_name() == Some(cordial_update::install::BASE_APK.as_ref())
        && apk.parent().and_then(cordial_update::store::signer_of).is_some()
}

/// Map `file` for the life of the process. Writable and private, like the heap
/// copy it stands in for: a write by the engine copies the page and never
/// reaches the file.
fn map_for_ever(file: &File, len: u64) -> Option<&'static [u8]> {
    let len = usize::try_from(len).ok().filter(|&n| n > 0)?;
    let prot = libc::PROT_READ | libc::PROT_WRITE;
    let flags = libc::MAP_PRIVATE | libc::MAP_NORESERVE;
    // SAFETY: a new mapping at an address the kernel chooses.
    let at = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, flags, file.as_raw_fd(), 0) };
    // SAFETY: `len` readable bytes, never unmapped.
    (at != libc::MAP_FAILED).then(|| unsafe { std::slice::from_raw_parts(at.cast::<u8>(), len) })
}

impl Manager {
    /// A private archive handle sharing the one parsed central directory, or
    /// `None` if the APK could not be read.
    fn archive(&self) -> Option<zip::ZipArchive<ApkReader>> {
        self.archive
            .get_or_init(|| {
                let reader = ApkReader::open(&self.apk).ok()?;
                if self.map_apk {
                    match map_for_ever(&reader.file, reader.len) {
                        Some(map) => _ = self.mapped.set(map),
                        None => tracing::warn!(target: "assets", "could not map the APK; assets are copied"),
                    }
                }
                let zip = zip::ZipArchive::new(reader).ok()?;
                if trace_assets_enabled() {
                    tracing::trace!(target: "assets",
                        "indexed {} entries in {}",
                        zip.len(),
                        self.apk.display()
                    );
                }
                Some(zip)
            })
            .clone()
    }
}

static MANAGER: OnceLock<Manager> = OnceLock::new();

/// Point the asset manager at an APK. Must be called before Roblox asks for
/// anything; `AAssetManager_open` fails cleanly until it is.
pub fn set_apk(path: &Path) -> Result<(), String> {
    // Fail now, with a path in the message, rather than at the first asset.
    File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    MANAGER.set(Manager::new(path)).map_err(|_| "an APK is already set".to_string())
}

/// Read `assets/<name>` as the engine's `AAssetManager_open` does, overlays and
/// all, for Cordial's own needs such as the editor font.
pub fn read_asset(name: &str) -> Option<&'static [u8]> {
    MANAGER.get()?.read(name)
}

/// `CORDIAL_LOG=assets=trace`. Not gated on `CORDIAL_TRACE`, which aborts the
/// engine (AGENTS.md), so anything behind it cannot be seen.
fn trace_assets_enabled() -> bool {
    tracing::enabled!(target: "assets", tracing::Level::TRACE)
}

impl Manager {
    fn new(apk: &Path) -> Manager {
        Manager {
            apk: apk.to_path_buf(),
            archive: OnceLock::new(),
            cache: Mutex::new(HashMap::new()),
            map_apk: may_map(apk),
            mapped: OnceLock::new(),
        }
    }

    /// A stored entry's bytes where they lie in the mapping, or `None` to copy
    /// it out.
    fn mapped_entry(&self, entry: &zip::read::ZipFile<'_, ApkReader>) -> Option<&'static [u8]> {
        let map: &'static [u8] = self.mapped.get()?;
        if entry.compression() != zip::CompressionMethod::Stored || entry.size() != entry.compressed_size() {
            return None;
        }
        let start = usize::try_from(entry.data_start()?).ok()?;
        let len = usize::try_from(entry.size()).ok()?;
        map.get(start..start.checked_add(len)?)
    }

    /// Read `assets/<name>`, the overlay stack before the APK, caching whichever
    /// wins. Misses are traced too.
    fn read(&self, name: &str) -> Option<&'static [u8]> {
        if let Some(bytes) = self.cache.lock().ok()?.get(name) {
            if trace_assets_enabled() {
                tracing::trace!(target: "assets", "hit (cache): {name}");
            }
            // Not re-recorded: the first request for this name already
            // recorded which layer answered it, and overwriting that with
            // "cache" would erase the one fact the recorder exists to keep.
            return Some(bytes);
        }

        if let Some((source, path)) = resolve_overlay(name) {
            // A file removed between indexing and now (it races
            // `unregister_plugin_root`) falls through to the APK.
            if let Ok(bytes) = std::fs::read(&path) {
                // The one way to see that an overlay applied (ADR-010).
                if trace_assets_enabled() {
                    tracing::trace!(target: "assets", "hit (overlay): {name} from {}", source.describe());
                }
                record(name, Served::Overlay(source));
                let leaked: &'static [u8] = Vec::leak(bytes);
                self.cache.lock().ok()?.insert(name.to_string(), leaked);
                return Some(leaked);
            }
        }

        let Some(bytes) = (|| -> Option<&'static [u8]> {
            // `archive()` parses the central directory once for the process
            // and hands back a clone that shares it; this used to open the
            // APK and re-index all 1,835 entries here, per asset.
            let mut zip = self.archive()?;
            let mut entry = zip.by_name(&format!("assets/{name}")).ok()?;
            if let Some(bytes) = self.mapped_entry(&entry) {
                return Some(bytes);
            }
            let mut bytes = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut bytes).ok()?;
            // Deliberately leaked: the engine is careless about asset lifetimes, a
            // dangling buffer costs far more, and the total is bounded by the APK.
            Some(Vec::leak(bytes))
        })() else {
            if trace_assets_enabled() {
                tracing::trace!(target: "assets", "miss: {name}");
            }
            record(name, Served::Missing);
            return None;
        };

        if trace_assets_enabled() {
            tracing::trace!(target: "assets", "hit (apk): {name}");
        }
        record(name, Served::Apk);
        self.cache.lock().ok()?.insert(name.to_string(), bytes);
        Some(bytes)
    }
}

// ---------------------------------------------------------------- the overlay
//
// A plugin or the user may provide a file that resolves in place of the APK's
// for the same name (ADR-010, and
// [ADR-021](../../../../docs/adr/ADR-021-everything-is-a-plugin.md) for why this
// is an interception rather than a mount). Nothing is copied, so removing a root
// is just no longer consulting it. An asset already served stays cached for the
// process, because Roblox holds a pointer into it.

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
struct OverlayLayer {
    source: OverlaySource,
    root: PathBuf,
}

/// Every plugin-registered overlay root, in registration order. The user's
/// root is not kept here — it has nowhere to be "registered" from, it is
/// always whatever `user_root` resolves to — so this only ever holds plugins.
static PLUGIN_OVERLAYS: Mutex<Vec<OverlayLayer>> = Mutex::new(Vec::new());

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
    files: HashMap<String, Resolved>,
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
    std::env::var_os("CORDIAL_OVERLAY").map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(std::env::temp_dir)
            .join("cordial/overlay")
    })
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
fn invalidate() {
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
fn walk_root(root: &Path) -> Vec<(String, PathBuf)> {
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
fn build_index(layers: &[OverlayLayer]) -> Index {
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
fn roots_signature() -> (usize, std::time::SystemTime) {
    let mut count = 0usize;
    let mut newest = std::time::SystemTime::UNIX_EPOCH;
    for layer in layers() {
        for (_, path) in walk_root(&layer.root) {
            count += 1;
            if let Ok(modified) = std::fs::metadata(&path).and_then(|m| m.modified()) {
                if modified > newest {
                    newest = modified;
                }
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
fn watch_tick(last: &mut (usize, std::time::SystemTime)) -> Option<Reload> {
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
fn resolve_overlay(name: &str) -> Option<(OverlaySource, PathBuf)> {
    index().get(name).map(|r| (r.source.clone(), r.path.clone()))
}

/// Which layer serves `name` now (`"user"`, `"plugin:<id>"`, or `None` for the
/// APK). Diagnostic: an asset cached before the stack changed may differ.
pub fn explain(name: &str) -> Option<String> {
    resolve_overlay(name).map(|(source, _)| source.describe())
}

// ------------------------------------------------------- the filesystem route
//
// The engine also reads assets through libc, from `setAssetFolder`
// <cache>/assets/content (ADR-021). Both routes share this resolver and index, or
// an overlay applies to a texture reached one way and not the other.
//
// `libroblox.so` imports no `openat`, `fstatat`, `statx` or `open64`, so there is
// no dirfd-relative bypass; re-check when the build moves
// (`docs/analysis/undefined-symbols.tsv`). `fstat` takes the fd our `open`
// returned, so it needs no resolver, but every path-taking function in
// `native/system_paths.cpp`'s table (`open`, `stat`, `lstat`, `access`) must
// consult it or none may, or sizes and bytes disagree.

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

/// Whether these `open` flags mean the caller intends to write. Creating and
/// truncating flags count too, so `O_RDONLY|O_CREAT` is not a read.
pub fn is_write_intent(flags: i32) -> bool {
    const O_WRONLY: i32 = 0o1;
    const O_RDWR: i32 = 0o2;
    const O_CREAT: i32 = 0o100;
    const O_TRUNC: i32 = 0o1000;
    const O_APPEND: i32 = 0o2000;
    let access = flags & 0o3;
    access == O_WRONLY || access == O_RDWR || flags & (O_CREAT | O_TRUNC | O_APPEND) != 0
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

// -------------------------------------------------------------- the recorder
//
// Every distinct name the engine asks for, with what answered it: the
// ground-truth list both orphan signals are computed against. Always on, and a
// set rather than a log, so a name already seen costs one hash lookup.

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

static REQUESTED: Mutex<Option<BTreeMap<String, Served>>> = Mutex::new(None);

fn record(name: &str, served: Served) {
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

// ---------------------------------------------------------------- the orphans
//
// Two signals that must never be merged into one count. *Stale* is an overlay
// file with no counterpart in the APK, so it can never apply: a defect (a mod
// shipping `ouch.ogg` where this build reads `oof.ogg`). *Unrequested* exists in
// the APK but was not asked for this session, perhaps because the feature was
// never opened: only an observation.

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
        .chunks_exact(2)
        .filter(|c| c[1] == 0)
        .map(|c| if c[0].is_ascii_graphic() { c[0] as char } else { '\n' })
        .collect();
    ribbon.split('\n').find(|token| is_client_version(token)).map(str::to_string)
}

/// Whether a token looks like a Roblox client version, three dotted numbers with
/// a three-digit middle. Narrow so a library version in the same string pool does
/// not match.
fn is_client_version(token: &str) -> bool {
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

/// Extract `assets/` to a real directory and return its path. Needed because
/// some of the engine wants a filesystem path: curl's `CURLOPT_CAINFO` for
/// `ssl/cacert.pem`, without which TLS has no roots.
///
/// Skipped when the destination is stamped with this exact APK
/// (`cordial_update::cache`). The stamp is written after the last file, so an
/// interrupted extraction runs again. Each file is written to a temporary and
/// renamed, because the engine `mmap`s some of them. The tree is overwritten
/// rather than deleted first, so a failure leaves something.
///
/// **Known gap:** a file in the old APK but not the new one is not removed, and
/// the filesystem route would still serve it.
pub fn extract_to(dir: &Path) -> Result<PathBuf, String> {
    let manager = MANAGER.get().ok_or("no APK is set")?;
    if cordial_update::cache::is_current(dir, &manager.apk) {
        return Ok(dir.to_path_buf());
    }
    let zip = manager.archive().ok_or_else(|| format!("cannot read {}", manager.apk.display()))?;
    extract_archive_to(dir, &manager.apk, zip)
}

/// The half of [`extract_to`] that needs no `MANAGER`, which is set at most once
/// per process, so tests can use an archive built in memory.
fn extract_archive_to<R: Read + Seek>(dir: &Path, apk: &Path, mut zip: zip::ZipArchive<R>) -> Result<PathBuf, String> {
    // Said out loud, because until now this was silent either way and a user
    // whose first launch after an update took an extra second had nothing to
    // attribute it to.
    tracing::info!(target: "assets", "{} is not extracted from {}; extracting", dir.display(), apk.display());

    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut written = 0usize;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let Some(name) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            // `enclosed_name` is None for entries that escape the destination
            // (`../`, absolute paths). Skipping them is the whole defence
            // against a zip-slip write outside `dir`.
            continue;
        };
        let Ok(rel) = name.strip_prefix("assets") else {
            continue;
        };
        // An empty `rel` is a file named just `assets`, which would be `dir` itself.
        if entry.is_dir() || rel.as_os_str().is_empty() {
            continue;
        }
        let out = dir.join(rel);
        // No `out.exists()` skip any more. That skip was the staleness bug:
        // once the APK has changed, an existing file with the right name is
        // the *wrong* file, and keeping it is the whole failure.
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        write_atomically(&out, &bytes)?;
        written += 1;
    }

    // Last, and only on success. Everything above can fail and leave a tree
    // that is merely unstamped, which the check at the top of this function
    // treats as "extract again" -- the recoverable direction.
    cordial_update::cache::write_stamp(dir, apk)
        .map_err(|e| format!("extracted {written} assets but could not stamp {}: {e}", dir.display()))?;
    tracing::debug!(target: "assets", "extracted {written} files into {}", dir.display());
    Ok(dir.to_path_buf())
}

/// Write `bytes` to `out` through a temporary in the same directory, so the
/// rename is atomic. The temporary carries the pid, because the cache is shared
/// between processes (profiles are locked, the cache is not).
fn write_atomically(out: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = out.with_extension(format!("cordial-{}", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    match std::fs::rename(&tmp, out) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(format!("{}: {e}", out.display()))
        }
    }
}

// ------------------------------------------------------------------- the API

extern "C" fn asset_manager_from_java(_env: *mut c_void, _obj: *mut c_void) -> *mut c_void {
    super::trace(format_args!("AAssetManager_fromJava"));
    // There is one asset manager per process and the Java object is Cordial's
    // own, so there is nothing to look up. Returning a non-null token matters:
    // Roblox checks it.
    MANAGER.get().map_or(std::ptr::null_mut(), |m| m as *const Manager as *mut c_void)
}

extern "C" fn asset_manager_open(_mgr: *mut c_void, filename: *const c_char, _mode: c_int) -> *mut c_void {
    let Some(manager) = MANAGER.get() else {
        tracing::warn!(target: "assets", "open before an APK was set — pass --apk");
        return std::ptr::null_mut();
    };
    // SAFETY: the API contract is a NUL-terminated path.
    let Some(name) = (unsafe { borrow_request(filename) }) else {
        return std::ptr::null_mut();
    };
    open_asset(manager, &name.to_string_lossy()).map_or(std::ptr::null_mut(), into_handle)
}

/// Not an error worth failing on: Android's asset manager returns null for a
/// missing asset and callers probe for optional files. `read` already traced
/// the miss (under `CORDIAL_LOG=assets=trace`) with the name.
fn open_asset(manager: &Manager, name: &str) -> Option<Asset> {
    manager.read(name).map(|bytes| Asset { bytes })
}

extern "C" fn asset_get_buffer(asset: *mut c_void) -> *const c_void {
    // SAFETY: `asset` is null or came from asset_manager_open and has not been
    // closed.
    unsafe { handle_ref::<Asset>(asset) }.map_or(std::ptr::null(), |a| a.bytes.as_ptr() as *const c_void)
}

extern "C" fn asset_get_length(asset: *mut c_void) -> i64 {
    // SAFETY: as above.
    unsafe { handle_ref::<Asset>(asset) }.map_or(0, |a| a.bytes.len() as i64)
}

extern "C" fn asset_close(asset: *mut c_void) {
    // SAFETY: `asset` is null or came from asset_manager_open and is closed
    // exactly once, per the API contract.
    unsafe { drop_handle::<Asset>(asset) };
}

/// Android gives a file descriptor because assets are stored uncompressed in the
/// APK. Cordial's may be decompressed or overlaid bytes, so this returns a
/// `memfd` of whatever the buffer holds.
extern "C" fn asset_open_file_descriptor(asset: *mut c_void, out_start: *mut i64, out_length: *mut i64) -> c_int {
    // SAFETY: `asset` is null or came from asset_manager_open.
    let Some(a) = (unsafe { handle_ref::<Asset>(asset) }) else {
        return -1;
    };
    let Some(fd) = memfd_with(a.bytes) else {
        return -1;
    };
    // SAFETY: the caller's out-parameters, each valid or null.
    unsafe {
        store_out(out_start, 0);
        store_out(out_length, a.bytes.len() as i64);
    }
    fd.into_raw_fd()
}

/// A fresh `memfd` holding exactly `bytes`, positioned at the start. The `File`
/// closes it on any failure.
fn memfd_with(bytes: &[u8]) -> Option<OwnedFd> {
    // SAFETY: a literal name and no flags.
    let raw = unsafe { libc::memfd_create(c"cordial-asset".as_ptr(), 0) };
    if raw < 0 {
        return None;
    }
    // SAFETY: `raw` is a descriptor this function just created and nothing else
    // owns.
    let mut file = File::from(unsafe { OwnedFd::from_raw_fd(raw) });
    file.write_all(bytes).ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    Some(file.into())
}

// ------------------------------------------------------------- directories
//
// The Quest build's OpenXR loader, in `libroblox.so`'s `DT_NEEDED`, imports
// `AAssetManager_openDir` and its companions, and the bionic linker binds every
// import at load, so without these the engine does not load at all.

/// An open `AAssetDir`. It holds the `CString`s so that the pointer
/// `AAssetDir_getNextFileName` returns stays valid until the next call or
/// `close`, which the NDK promises.
struct AssetDir {
    names: Vec<std::ffi::CString>,
    next: usize,
}

impl AssetDir {
    /// The next name, or null at the end. The pointer is into `self`, so it
    /// stays valid until the next call or `close`, as the NDK promises.
    fn next_name(&mut self) -> *const c_char {
        match self.names.get(self.next) {
            Some(name) => {
                self.next += 1;
                name.as_ptr()
            }
            None => std::ptr::null(),
        }
    }
}

/// The file names directly inside `assets/<dir>/`, sorted as Android's
/// `AssetDir` is. Subdirectories are skipped, as `AAssetDir_getNextFileName`
/// does. `dir` may have surrounding slashes, and "" is the root. Overlays are not
/// consulted: they replace files and are not known to add any.
fn list_dir<'a>(
    entries: impl Iterator<Item = zip::result::ZipResult<std::borrow::Cow<'a, str>>>,
    dir: &str,
) -> Vec<String> {
    let dir = dir.trim_matches('/');
    let prefix = if dir.is_empty() { "assets/".to_string() } else { format!("assets/{dir}/") };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.strip_prefix(&prefix).map(str::to_string))
        .filter(|rest| !rest.is_empty() && !rest.contains('/'))
        .collect();
    names.sort();
    names.dedup();
    names
}

extern "C" fn asset_manager_open_dir(_mgr: *mut c_void, dir_name: *const c_char) -> *mut c_void {
    let Some(manager) = MANAGER.get() else {
        tracing::warn!(target: "assets", "openDir before an APK was set — pass --apk");
        return std::ptr::null_mut();
    };
    // SAFETY: the API contract is a NUL-terminated path.
    let Some(dir) = (unsafe { borrow_request(dir_name) }) else {
        return std::ptr::null_mut();
    };
    open_dir(manager, &dir.to_string_lossy()).map_or(std::ptr::null_mut(), into_handle)
}

/// NULL is the failure value, so an unreadable APK returns `None`. A directory
/// the APK lacks is an empty listing, as Android's AssetManager gives (INFERRED
/// from its `openDir`, not measured on a device).
fn open_dir(manager: &Manager, dir: &str) -> Option<AssetDir> {
    let zip = manager.archive()?;
    let names: Vec<std::ffi::CString> =
        list_dir(zip.file_names(), dir).into_iter().filter_map(|n| std::ffi::CString::new(n).ok()).collect();
    if trace_assets_enabled() {
        tracing::trace!(target: "assets", "openDir: {dir:?} -> {} files", names.len());
    }
    Some(AssetDir { names, next: 0 })
}

extern "C" fn asset_dir_get_next_file_name(dir: *mut c_void) -> *const c_char {
    // SAFETY: `dir` is null or came from asset_manager_open_dir and has not been
    // closed; the engine reads one directory from one thread.
    unsafe { handle_mut::<AssetDir>(dir) }.map_or(std::ptr::null(), AssetDir::next_name)
}

extern "C" fn asset_dir_close(dir: *mut c_void) {
    // SAFETY: `dir` is null or came from asset_manager_open_dir and is closed
    // exactly once, per the API contract.
    unsafe { drop_handle::<AssetDir>(dir) };
}

/// Everything this module provides, for the symbol table.
pub fn overrides() -> Vec<(&'static str, *mut c_void)> {
    macro_rules! f {
        ($name:literal, $fn:expr) => {
            ($name, $fn as *const () as *mut c_void)
        };
    }
    vec![
        f!("AAssetManager_fromJava", asset_manager_from_java),
        f!("AAssetManager_open", asset_manager_open),
        f!("AAsset_getBuffer", asset_get_buffer),
        f!("AAsset_getLength", asset_get_length),
        f!("AAsset_close", asset_close),
        f!("AAsset_openFileDescriptor", asset_open_file_descriptor),
        f!("AAssetManager_openDir", asset_manager_open_dir),
        f!("AAssetDir_getNextFileName", asset_dir_get_next_file_name),
        f!("AAssetDir_close", asset_dir_close),
    ]
}

/// Open an asset through the C entry points Roblox uses and report its size,
/// which exercises the pointer handling across the FFI boundary.
pub fn probe(name: &str) -> Result<usize, String> {
    let c = std::ffi::CString::new(name).map_err(|e| e.to_string())?;
    let mgr = asset_manager_from_java(std::ptr::null_mut(), std::ptr::null_mut());
    if mgr.is_null() {
        return Err("no APK configured".into());
    }
    let asset = asset_manager_open(mgr, c.as_ptr(), 0);
    if asset.is_null() {
        return Err(format!("asset not found: {name}"));
    }
    let len = asset_get_length(asset) as usize;
    let buf = asset_get_buffer(asset);
    if buf.is_null() {
        asset_close(asset);
        return Err("asset opened but its buffer is null".into());
    }
    // Touch the first and last byte: a length without readable memory behind it
    // is exactly the failure this probe exists to catch.
    // SAFETY: `buf` points at `len` bytes owned by the asset, still open.
    let bytes = unsafe { std::slice::from_raw_parts(buf as *const u8, len) };
    let checksum = bytes.first().copied().unwrap_or(0) as usize + bytes.last().copied().unwrap_or(0) as usize;
    std::hint::black_box(checksum);
    asset_close(asset);
    Ok(len)
}

#[cfg(test)]
mod overlay_tests {
    use super::*;
    use std::ffi::CStr;

    /// The overlay stack, index and recorder are process-wide, so every test
    /// that touches one takes this first.
    static GLOBAL: Mutex<()> = Mutex::new(());

    /// Write `contents` at `dir/rel`, creating whatever directories are needed
    /// to mirror the APK's own tree structure.
    fn write(dir: &Path, rel: &str, contents: &[u8]) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cordial-overlay-test-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_link_back_to_a_parent_does_not_walk_for_ever() {
        let dir = scratch("link-loop");
        write(&dir, "content/a.txt", b"a");
        std::os::unix::fs::symlink("..", dir.join("content/back")).unwrap();
        // Nor is anything but a file indexed: opening a pipe can wait for ever.
        let _socket = std::os::unix::net::UnixListener::bind(dir.join("content/socket")).unwrap();
        let (done, walked) = std::sync::mpsc::channel();
        let root = dir.clone();
        std::thread::spawn(move || done.send(walk_root(&root)));
        let found = walked.recv_timeout(std::time::Duration::from_secs(2)).expect("the walk never ended");
        let names: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["content/a.txt"]);
    }

    // ------------------------------------------------- extraction and the zip

    /// A zip with `assets/<name>` entries, in memory, `Stored` so the test does
    /// not depend on the crate's compression features.
    fn apk_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut out = std::io::Cursor::new(Vec::new());
        let mut w = zip::ZipWriter::new(&mut out);
        let opts: zip::write::SimpleFileOptions =
            zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, bytes) in entries {
            w.start_file(*name, opts).unwrap();
            w.write_all(bytes).unwrap();
        }
        w.finish().unwrap();
        out.into_inner()
    }

    fn archive_of(bytes: &[u8]) -> zip::ZipArchive<std::io::Cursor<Vec<u8>>> {
        zip::ZipArchive::new(std::io::Cursor::new(bytes.to_vec())).unwrap()
    }

    /// Stand-in for a real APK on disk, so `cordial_update::cache` has
    /// something to stat. Its size and mtime are what the stamp is made of.
    fn fake_apk(dir: &Path, name: &str, contents: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn a_directory_listing_is_its_files_only_one_level_deep() {
        let apk = apk_with(&[
            ("assets/openxr/1/manifest.json", b"{}"),
            ("assets/openxr/1/deeper/skip.json", b"{}"),
            ("assets/openxr/other.json", b"{}"),
            ("assets/root.txt", b"x"),
            ("lib/arm64-v8a/libroblox.so", b"not an asset"),
        ]);
        let zip = archive_of(&apk);
        assert_eq!(list_dir(zip.file_names(), "openxr/1"), ["manifest.json"]);
        // Surrounding slashes are the caller's business, not a different dir.
        assert_eq!(list_dir(zip.file_names(), "/openxr/1/"), ["manifest.json"]);
        // `deeper/` is a subdirectory and `1/` is one too; neither is a file.
        assert_eq!(list_dir(zip.file_names(), "openxr"), ["other.json"]);
        assert_eq!(list_dir(zip.file_names(), ""), ["root.txt"]);
        assert!(list_dir(zip.file_names(), "absent").is_empty());
    }

    // ------------------------------------------------- the C entry points

    /// An `AAsset*` holding `bytes`, as `asset_manager_open` would hand out.
    fn handle_to(bytes: &'static [u8]) -> *mut c_void {
        into_handle(Asset { bytes })
    }

    #[test]
    fn the_asset_entry_points_answer_a_null_handle_with_their_failure_value() {
        // The engine probes; a null `AAsset*` is the miss it already handles.
        assert!(asset_get_buffer(std::ptr::null_mut()).is_null());
        assert_eq!(asset_get_length(std::ptr::null_mut()), 0);
        assert_eq!(asset_open_file_descriptor(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), -1);
        asset_close(std::ptr::null_mut());
    }

    #[test]
    fn an_open_asset_reports_its_bytes_and_closes() {
        let a = handle_to(b"hello");
        assert_eq!(asset_get_length(a), 5);
        let p = asset_get_buffer(a);
        // SAFETY: five bytes owned by the asset, which is still open.
        assert_eq!(unsafe { std::slice::from_raw_parts(p as *const u8, 5) }, b"hello");
        asset_close(a);
    }

    #[test]
    fn a_file_descriptor_holds_the_asset_from_its_first_byte() {
        let a = handle_to(b"0123456789");
        let (mut start, mut length) = (-1i64, -1i64);
        let fd = asset_open_file_descriptor(a, &mut start, &mut length);
        assert!(fd >= 0);
        assert_eq!((start, length), (0, 10));
        // SAFETY: a descriptor this call just handed over, owned from here on.
        let mut file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let mut got = Vec::new();
        file.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"0123456789", "the descriptor must be positioned at the start");
        // Both out-parameters are optional.
        let again = asset_open_file_descriptor(a, std::ptr::null_mut(), std::ptr::null_mut());
        assert!(again >= 0);
        // SAFETY: as above.
        drop(unsafe { OwnedFd::from_raw_fd(again) });
        asset_close(a);
    }

    #[test]
    fn a_large_asset_survives_the_trip_through_a_memfd() {
        // Large enough that a single `write` is allowed to be short, which the
        // first version of this treated as failure and leaked the descriptor.
        let big: Vec<u8> = (0..16 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
        let fd = memfd_with(&big).expect("a memfd");
        let mut file = File::from(fd);
        let mut got = Vec::new();
        file.read_to_end(&mut got).unwrap();
        assert!(got == big, "the bytes read back are not the bytes written");
    }

    #[test]
    fn an_overlay_redirect_is_nul_terminated_and_refused_when_it_does_not_fit() {
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        isolate("resolve-c");
        let root = scratch("resolve-c-assets");
        std::fs::create_dir_all(root.join("content")).unwrap();
        let overlay = scratch("resolve-c-overlay");
        write(&overlay, "content/a.bin", b"overlay");
        register_plugin_root("resolver", overlay);
        set_asset_root(&root);
        let target = std::ffi::CString::new(root.join("content/a.bin").to_string_lossy().as_bytes()).unwrap();

        let mut buf = vec![0x7fu8; 4096];
        // SAFETY: `target` is NUL-terminated and `buf` is 4096 writable bytes.
        let hit = unsafe { cordial_overlay_resolve(target.as_ptr(), 0, buf.as_mut_ptr() as *mut c_char, buf.len()) };
        assert_eq!(hit, 1);
        let end = buf.iter().position(|b| *b == 0).expect("a NUL terminator");
        assert!(String::from_utf8_lossy(&buf[..end]).ends_with("content/a.bin"));

        // Too small: refused, and not a byte of it written.
        let mut small = vec![0x7fu8; 8];
        // SAFETY: as above with an 8-byte buffer.
        let miss =
            unsafe { cordial_overlay_resolve(target.as_ptr(), 0, small.as_mut_ptr() as *mut c_char, small.len()) };
        assert_eq!(miss, 0);
        assert_eq!(small, vec![0x7fu8; 8], "a refused answer must not be partly written");

        // A write is not redirected, and the degenerate arguments are no-ops.
        // SAFETY: as above.
        unsafe {
            assert_eq!(cordial_overlay_resolve(target.as_ptr(), 1, buf.as_mut_ptr() as *mut c_char, buf.len()), 0);
            assert_eq!(cordial_overlay_resolve(std::ptr::null(), 0, buf.as_mut_ptr() as *mut c_char, buf.len()), 0);
            assert_eq!(cordial_overlay_resolve(target.as_ptr(), 0, std::ptr::null_mut(), 16), 0);
            assert_eq!(cordial_overlay_resolve(target.as_ptr(), 0, buf.as_mut_ptr() as *mut c_char, 0), 0);
        }
        unregister_plugin_root("resolver");
    }

    /// The engine's own route: the entries of `cordial_system_symbols`, called the
    /// way it calls them.
    #[test]
    fn the_libc_wrappers_agree_on_the_overlaid_file() {
        type Stat = unsafe extern "C" fn(*const c_char, *mut libc::stat) -> c_int;
        type Open = unsafe extern "C" fn(*const c_char, c_int, ...) -> c_int;
        type Open2 = unsafe extern "C" fn(*const c_char, c_int) -> c_int;
        type Fopen = unsafe extern "C" fn(*const c_char, *const c_char) -> *mut libc::FILE;
        type Access = unsafe extern "C" fn(*const c_char, c_int) -> c_int;
        type Realpath = unsafe extern "C" fn(*const c_char, *mut c_char) -> *mut c_char;

        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        isolate("wrappers");
        let root = scratch("wrappers-assets");
        let overlay = scratch("wrappers-overlay");
        write(&root, "content/a.bin", b"original");
        write(&overlay, "content/a.bin", b"a longer overlay file");
        write(&overlay, "content/added.bin", b"new");
        register_plugin_root("wrappers", overlay.clone());
        set_asset_root(&root);

        let table: HashMap<_, _> = crate::bionic::system_path_overrides().into_iter().collect();
        // SAFETY: each pointer is cast to the signature system_paths.cpp gives it.
        let (stat, lstat, open, open_2, fopen, access, realpath) = unsafe {
            (
                std::mem::transmute::<*mut c_void, Stat>(table["stat"]),
                std::mem::transmute::<*mut c_void, Stat>(table["lstat"]),
                std::mem::transmute::<*mut c_void, Open>(table["open"]),
                std::mem::transmute::<*mut c_void, Open2>(table["__open_2"]),
                std::mem::transmute::<*mut c_void, Fopen>(table["fopen"]),
                std::mem::transmute::<*mut c_void, Access>(table["access"]),
                std::mem::transmute::<*mut c_void, Realpath>(table["realpath"]),
            )
        };
        let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).unwrap();
        let size = |f: Stat, p: &Path| {
            // SAFETY: a NUL-terminated path and a zeroed out-struct.
            unsafe {
                let mut st: libc::stat = std::mem::zeroed();
                (f(c(p).as_ptr(), &mut st) == 0).then_some(st.st_size)
            }
        };
        let opened = |p: &Path, flags: c_int| {
            // SAFETY: a NUL-terminated path; the fd is owned by the `File`.
            let fd = unsafe { open(c(p).as_ptr(), flags) };
            assert!(fd >= 0, "open {}", p.display());
            unsafe { File::from_raw_fd(fd) }
        };
        let fopened = |p: &Path, mode: &CStr| {
            // SAFETY: NUL-terminated arguments; the stream is closed here.
            unsafe {
                let f = fopen(c(p).as_ptr(), mode.as_ptr());
                assert!(!f.is_null());
                let mut buf = [0u8; 64];
                let n = libc::fread(buf.as_mut_ptr().cast(), 1, buf.len(), f);
                libc::fclose(f);
                buf[..n].to_vec()
            }
        };

        let target = root.join("content/a.bin");
        let want = b"a longer overlay file".len() as i64;
        assert_eq!(size(stat, &target), Some(want));
        assert_eq!(size(lstat, &target), Some(want));
        let mut file = opened(&target, libc::O_RDONLY);
        assert_eq!(file.metadata().unwrap().len() as i64, want, "fstat of our own fd");
        let mut got = Vec::new();
        file.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"a longer overlay file");
        assert_eq!(fopened(&target, c"rb"), b"a longer overlay file");
        // The fortified spelling reads the overlay and leaves writes with the original.
        for (flags, len) in [(libc::O_RDONLY, want), (libc::O_WRONLY, b"original".len() as i64)] {
            // SAFETY: a NUL-terminated path; the fd is owned by the `File`.
            let file = unsafe { File::from_raw_fd(open_2(c(&target).as_ptr(), flags)) };
            assert_eq!(file.metadata().unwrap().len() as i64, len, "__open_2 with {flags:#o}");
        }

        // Writes reach the original, through both calls.
        for mode in [c"r+", c"a+"] {
            assert_eq!(fopened(&target, mode), b"original", "{mode:?}");
        }
        opened(&target, libc::O_WRONLY).write_all(b"O").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"Original");
        assert_eq!(std::fs::read(overlay.join("content/a.bin")).unwrap(), b"a longer overlay file");
        // SAFETY: NUL-terminated paths throughout.
        unsafe {
            let added = root.join("content/added.bin");
            assert_eq!(access(c(&added).as_ptr(), libc::R_OK), 0);
            assert_eq!(access(c(&added).as_ptr(), libc::W_OK), -1);

            // `realpath` never names the overlay.
            let mut buf = vec![0 as c_char; libc::PATH_MAX as usize];
            for p in [&target, &added] {
                assert!(!realpath(c(p).as_ptr(), buf.as_mut_ptr()).is_null());
                let answer = CStr::from_ptr(buf.as_ptr()).to_str().unwrap();
                assert!(!answer.contains("wrappers-overlay"), "{answer}");
            }
        }

        // A file asked for as a folder stays the original's answer.
        assert_eq!(size(stat, &root.join("content/added.bin/")), None);

        // A missing name and a path outside the folder are untouched.
        assert_eq!(size(stat, &root.join("content/none.bin")), None);
        let outside = scratch("wrappers-outside");
        write(&outside, "content/a.bin", b"outside");
        assert_eq!(size(stat, &outside.join("content/a.bin")), Some(7));
        unregister_plugin_root("wrappers");
    }

    #[test]
    fn a_vouched_for_apk_is_mapped_and_a_write_to_it_stays_private() {
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        isolate("mapped");
        let dir = scratch("mapped-apk");
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let deflated = b"deflated ".repeat(100);
        for (name, bytes, method) in [
            ("assets/stored.bin", b"stored bytes".as_slice(), zip::CompressionMethod::Stored),
            ("assets/deflated.bin", deflated.as_slice(), zip::CompressionMethod::Deflated),
        ] {
            let options = zip::write::SimpleFileOptions::default().compression_method(method);
            zip.start_file(name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        let zip = zip.finish().unwrap().into_inner();
        let apk = fake_apk(&dir, "base.apk", &zip);

        // With no signature record it is copied.
        let copying = Manager::new(&apk);
        cordial_update::store::record_signer(&dir, "ab").unwrap();
        let mapping = Manager::new(&apk);
        for name in ["stored.bin", "deflated.bin"] {
            let copied = copying.read(name).expect(name);
            assert_eq!(mapping.read(name), Some(copied), "{name}");
        }
        assert!(copying.mapped.get().is_none());
        let map = mapping.mapped.get().expect("mapped").as_ptr_range();
        let stored = mapping.read("stored.bin").unwrap();
        assert!(map.contains(&stored.as_ptr()));
        assert!(!map.contains(&mapping.read("deflated.bin").unwrap().as_ptr()));

        // The engine was handed a writable heap copy before, so it may write.
        // SAFETY: the mapping is writable, and nothing else reads this byte.
        unsafe { stored.as_ptr().cast_mut().write_volatile(b'S') };
        assert_eq!(std::fs::read(&apk).unwrap(), zip, "the write reached the file");
    }

    #[test]
    fn get_next_file_name_walks_the_listing_once_then_answers_null() {
        let names = ["a.json", "b.json"].iter().map(|n| std::ffi::CString::new(*n).unwrap()).collect();
        let dir = Box::into_raw(Box::new(AssetDir { names, next: 0 })) as *mut c_void;
        let mut seen = Vec::new();
        loop {
            let p = asset_dir_get_next_file_name(dir);
            if p.is_null() {
                break;
            }
            // SAFETY: a pointer into the listing, which is still open.
            seen.push(unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_string());
        }
        assert_eq!(seen, ["a.json", "b.json"]);
        // Exhausted stays exhausted rather than wrapping round.
        assert!(asset_dir_get_next_file_name(dir).is_null());
        asset_dir_close(dir);
        // A null handle is refused rather than dereferenced.
        assert!(asset_dir_get_next_file_name(std::ptr::null_mut()).is_null());
        asset_dir_close(std::ptr::null_mut());
    }

    #[test]
    fn a_clone_of_the_apk_reader_has_its_own_position() {
        // Sharing one parsed central directory is only safe if clones cannot
        // move each other's cursor.
        let dir = scratch("apk-reader");
        let path = fake_apk(&dir, "base.apk", b"0123456789");
        let mut a = ApkReader::open(&path).unwrap();
        let mut b = a.clone();

        let mut first = [0u8; 4];
        a.read_exact(&mut first).unwrap();
        assert_eq!(&first, b"0123");

        // `b` has not moved, even though `a` has.
        let mut second = [0u8; 4];
        b.read_exact(&mut second).unwrap();
        assert_eq!(&second, b"0123");

        // And seeking from the end works, which is how the zip reader finds
        // the end-of-central-directory record in the first place.
        assert_eq!(b.seek(SeekFrom::End(-2)).unwrap(), 8);
        let mut tail = [0u8; 2];
        b.read_exact(&mut tail).unwrap();
        assert_eq!(&tail, b"89");
    }

    #[test]
    fn an_apk_reader_refuses_to_seek_before_the_start() {
        let dir = scratch("apk-reader-underflow");
        let path = fake_apk(&dir, "base.apk", b"abc");
        let mut r = ApkReader::open(&path).unwrap();
        assert!(r.seek(SeekFrom::End(-99)).is_err());
        // The failed seek must not have moved it -- a position quietly
        // clamped to zero would read the wrong entry rather than fail.
        assert_eq!(r.stream_position().unwrap(), 0);
    }

    #[test]
    fn extraction_writes_the_assets_and_stamps_only_at_the_end() {
        let dir = scratch("extract-basic");
        let apk = fake_apk(&dir, "base.apk", b"apk-v1");
        let zip = apk_with(&[
            ("assets/content/a.txt", b"one"),
            ("assets/ssl/cacert.pem", b"pem"),
            // Not under `assets/`, so not ours to extract.
            ("lib/x86_64/libroblox.so", b"elf"),
            ("assets", b"a file with the folder's name"),
        ]);
        let out = dir.join("assets");

        extract_archive_to(&out, &apk, archive_of(&zip)).unwrap();

        assert_eq!(std::fs::read(out.join("content/a.txt")).unwrap(), b"one");
        assert_eq!(std::fs::read(out.join("ssl/cacert.pem")).unwrap(), b"pem");
        assert!(!out.join("lib/x86_64/libroblox.so").exists());
        // The stamp is the completion marker, so it has to be there now.
        assert!(cordial_update::cache::is_current(&out, &apk));
        // And no temporary is left behind.
        let leftovers: Vec<_> = std::fs::read_dir(out.join("content"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("cordial-"))
            .collect();
        assert!(leftovers.is_empty(), "left a temporary behind: {leftovers:?}");
    }

    #[test]
    fn a_new_roblox_build_re_extracts_rather_than_serving_the_old_builds_assets() {
        // The defect this replaces: the test was `out.exists()` per file, so a
        // new APK left every asset from the old build exactly where it was and
        // the engine ran the new build against the old build's content.
        let dir = scratch("extract-stale");
        let out = dir.join("assets");

        let old_apk = fake_apk(&dir, "old.apk", b"apk-v1");
        extract_archive_to(&out, &old_apk, archive_of(&apk_with(&[("assets/x.txt", b"old")]))).unwrap();
        assert_eq!(std::fs::read(out.join("x.txt")).unwrap(), b"old");

        let new_apk = fake_apk(&dir, "new.apk", b"apk-v2-longer");
        assert!(!cordial_update::cache::is_current(&out, &new_apk));
        extract_archive_to(&out, &new_apk, archive_of(&apk_with(&[("assets/x.txt", b"new")]))).unwrap();
        assert_eq!(std::fs::read(out.join("x.txt")).unwrap(), b"new");
        assert!(cordial_update::cache::is_current(&out, &new_apk));
    }

    #[test]
    fn an_unchanged_apk_is_current_and_needs_no_second_extraction() {
        let dir = scratch("extract-unchanged");
        let out = dir.join("assets");
        let apk = fake_apk(&dir, "base.apk", b"apk-v1");
        extract_archive_to(&out, &apk, archive_of(&apk_with(&[("assets/x.txt", b"one")]))).unwrap();
        // `extract_to`'s early return keys on exactly this, and it is the one
        // thing standing between a launch and re-unpacking ninety megabytes.
        assert!(cordial_update::cache::is_current(&out, &apk));
    }

    #[test]
    fn an_interrupted_extraction_is_not_mistaken_for_a_finished_one() {
        // A partial tree, as an extraction killed part way leaves. The stamp is
        // written last, so it is not current whatever is in it.
        let dir = scratch("extract-partial");
        let out = dir.join("assets");
        let apk = fake_apk(&dir, "base.apk", b"apk-v1");
        write(&out, "content/a.txt", b"half");
        assert!(out.join("content/a.txt").exists());
        assert!(!cordial_update::cache::is_current(&out, &apk));

        extract_archive_to(
            &out,
            &apk,
            archive_of(&apk_with(&[("assets/content/a.txt", b"whole"), ("assets/b.txt", b"b")])),
        )
        .unwrap();
        // The half-written file is replaced rather than skipped.
        assert_eq!(std::fs::read(out.join("content/a.txt")).unwrap(), b"whole");
        assert_eq!(std::fs::read(out.join("b.txt")).unwrap(), b"b");
        assert!(cordial_update::cache::is_current(&out, &apk));
    }

    #[test]
    fn an_entry_that_escapes_the_destination_is_not_written() {
        // `enclosed_name` is the whole zip-slip defence and it is easy to
        // delete by accident while editing the loop around it.
        let dir = scratch("extract-slip");
        let out = dir.join("assets");
        let apk = fake_apk(&dir, "base.apk", b"apk-v1");
        extract_archive_to(
            &out,
            &apk,
            archive_of(&apk_with(&[("assets/../../escaped.txt", b"no"), ("assets/kept.txt", b"yes")])),
        )
        .unwrap();
        assert!(out.join("kept.txt").exists());
        assert!(!dir.parent().unwrap().join("escaped.txt").exists());
        assert!(!dir.join("escaped.txt").exists());
    }

    fn layer(source: OverlaySource, root: &Path) -> OverlayLayer {
        OverlayLayer { source, root: root.to_path_buf() }
    }

    /// Point the user's root at an empty directory and clear the global state,
    /// so a test of the live stack cannot be decided by whatever the developer
    /// happens to have in `~/.config/cordial/overlay`.
    fn isolate(tag: &str) -> PathBuf {
        let empty = scratch(&format!("{tag}-user"));
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::set_var("CORDIAL_OVERLAY", &empty) };
        if let Ok(mut stack) = PLUGIN_OVERLAYS.lock() {
            stack.clear();
        }
        if let Ok(mut held) = REQUESTED.lock() {
            *held = None;
        }
        invalidate();
        empty
    }

    #[test]
    fn the_user_root_beats_a_plugin_root() {
        // The user beats anything installed, the rule flags.rs has for
        // FastFlags.
        let dir = scratch("user-beats-plugin");
        let plugin_dir = dir.join("plugin");
        let user_dir = dir.join("user");
        write(&plugin_dir, "content/textures/wood.png", b"plugin-version");
        write(&user_dir, "content/textures/wood.png", b"user-version");

        let index = build_index(&[
            layer(OverlaySource::Plugin("themer".into()), &plugin_dir),
            layer(OverlaySource::User, &user_dir),
        ]);
        let hit = index.get("content/textures/wood.png").unwrap();
        assert_eq!(hit.source, OverlaySource::User);
        assert_eq!(std::fs::read(&hit.path).unwrap(), b"user-version");
    }

    #[test]
    fn the_last_registered_plugin_wins() {
        // Two plugins wanting one asset are settled by registration order, not
        // directory iteration order.
        let dir = scratch("last-plugin-wins");
        let a = dir.join("a");
        let b = dir.join("b");
        write(&a, "content/sounds/click.ogg", b"a");
        write(&b, "content/sounds/click.ogg", b"b");

        let index =
            build_index(&[layer(OverlaySource::Plugin("a".into()), &a), layer(OverlaySource::Plugin("b".into()), &b)]);
        let hit = index.get("content/sounds/click.ogg").unwrap();
        assert_eq!(hit.source, OverlaySource::Plugin("b".into()));
        assert_eq!(std::fs::read(&hit.path).unwrap(), b"b");
    }

    #[test]
    fn the_loser_of_a_collision_is_named_rather_than_dropped() {
        // The losers only exist at merge time, so the index must record them.
        let dir = scratch("shadow");
        let a = dir.join("retro-ui");
        let b = dir.join("my-fonts");
        write(&a, "content/fonts/SourceSansPro-Regular.ttf", b"retro");
        write(&b, "content/fonts/SourceSansPro-Regular.ttf", b"mine");

        let index = build_index(&[layer(OverlaySource::Plugin("retro-ui".into()), &a), layer(OverlaySource::User, &b)]);
        let shadowing = index.shadowing();
        assert_eq!(shadowing.len(), 1);
        let (name, resolved) = shadowing[0];
        assert_eq!(name, "content/fonts/SourceSansPro-Regular.ttf");
        assert_eq!(resolved.source.describe(), "user");
        assert_eq!(
            resolved.shadowed.iter().map(OverlaySource::describe).collect::<Vec<_>>(),
            vec!["plugin:retro-ui".to_string()]
        );
    }

    #[test]
    fn a_name_nothing_provides_is_absent_from_the_index() {
        // A miss must mean "keep looking", so that `Manager::read` goes on to
        // the zip.
        let dir = scratch("miss");
        write(&dir, "content/textures/other.png", b"unrelated");

        let index = build_index(&[layer(OverlaySource::Plugin("x".into()), &dir)]);
        assert!(index.get("content/textures/wood.png").is_none());
        assert!(index.get("content/textures/other.png").is_some());
    }

    #[test]
    fn a_symlink_leaving_the_root_never_enters_the_index() {
        // A symlinked component escapes without any "..". The entry must be
        // absent from the index, not refused later.
        let dir = scratch("symlink");
        let outside = std::env::temp_dir().join("cordial-overlay-test-symlink-target");
        std::fs::write(&outside, b"outside").unwrap();
        write(&dir, "content/legit.png", b"inside");
        std::os::unix::fs::symlink(&outside, dir.join("content/escape.png")).unwrap();

        let index = build_index(&[layer(OverlaySource::Plugin("x".into()), &dir)]);
        assert!(index.get("content/escape.png").is_none(), "a symlink out of the root must not be indexed");
        assert!(
            index.get("content/legit.png").is_some(),
            "the defence is about leaving the root, not refusing everything"
        );
    }

    #[test]
    fn a_root_that_does_not_exist_contributes_nothing_rather_than_failing() {
        // The overwhelmingly common case is a user with no overlay directory
        // at all. It has to be free and silent, not an error path.
        let index = build_index(&[layer(OverlaySource::User, Path::new("/nonexistent/cordial-overlay"))]);
        assert!(index.is_empty());
    }

    #[test]
    fn removing_a_root_restores_the_original_with_no_cleanup_step() {
        // Removing a plugin is just ceasing to consult its directory: the asset
        // underneath was never touched.
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        isolate("removal");
        let dir = scratch("removal-plugin");
        write(&dir, "content/fonts/custom.ttf", b"overlay-font");

        register_plugin_root("overlay-removal-test", dir.clone());
        assert_eq!(
            resolve_overlay("content/fonts/custom.ttf").map(|(s, _)| s),
            Some(OverlaySource::Plugin("overlay-removal-test".into()))
        );

        unregister_plugin_root("overlay-removal-test");
        // Nothing else provides it, so this is exactly what a real lookup
        // would see: no overlay hit, fall through to the APK.
        assert!(resolve_overlay("content/fonts/custom.ttf").is_none());
    }

    #[test]
    fn registering_a_root_invalidates_an_index_already_built() {
        // Registration must drop the index, or an installed plugin does nothing.
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        isolate("invalidate");
        assert!(index().is_empty(), "isolated: nothing registered yet");

        let dir = scratch("invalidate-plugin");
        write(&dir, "content/textures/new.png", b"new");
        register_plugin_root("late", dir);
        assert!(index().get("content/textures/new.png").is_some(), "the index must have been rebuilt");

        unregister_plugin_root("late");
    }

    #[test]
    fn a_reload_says_how_many_names_it_could_not_affect() {
        // Nothing has been served, so `already_cached` is zero.
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        isolate("reload");
        let dir = scratch("reload-plugin");
        write(&dir, "content/textures/a.png", b"a");
        write(&dir, "content/textures/b.png", b"b");
        register_plugin_root("reloadable", dir);

        let report = reload();
        assert_eq!(report.files, 2);
        assert_eq!(report.layers, 2, "the plugin root and the user root");
        assert_eq!(report.already_cached, 0);

        unregister_plugin_root("reloadable");
    }

    #[test]
    fn watching_is_off_unless_asked_for() {
        // Watching a directory tree costs wakeups, and a texture pack nobody
        // is editing must not cost one. Reload is an explicit call by default.
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::remove_var("CORDIAL_OVERLAY_WATCH") };
        assert!(!watch_enabled());
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::set_var("CORDIAL_OVERLAY_WATCH", "1") };
        assert!(watch_enabled());
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::set_var("CORDIAL_OVERLAY_WATCH", "0") };
        assert!(!watch_enabled(), "an explicit 0 must mean off, not merely 'set'");
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::remove_var("CORDIAL_OVERLAY_WATCH") };
    }

    #[test]
    fn a_write_is_never_redirected_to_an_overlay() {
        // Reads resolve to the overlay, writes go to the original (ADR-021).
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        isolate("write");
        let root = scratch("write-assets");
        std::fs::create_dir_all(root.join("content")).unwrap();
        let overlay = scratch("write-overlay");
        write(&overlay, "content/cache.bin", b"overlay");
        register_plugin_root("writer", overlay);
        set_asset_root(&root);

        let target = root.join("content/cache.bin").to_string_lossy().into_owned();
        assert!(resolve_asset_path(&target, false).is_some(), "a read must find the overlay");
        assert!(resolve_asset_path(&target, true).is_none(), "a write must fall through to the real file");

        unregister_plugin_root("writer");
    }

    #[test]
    fn write_intent_is_read_off_the_open_flags() {
        // O_RDONLY is 0, so a naive `flags != 0` would call an O_CLOEXEC read a
        // write.
        const O_RDONLY: i32 = 0;
        const O_WRONLY: i32 = 0o1;
        const O_RDWR: i32 = 0o2;
        const O_CREAT: i32 = 0o100;
        const O_CLOEXEC: i32 = 0o2000000;
        assert!(!is_write_intent(O_RDONLY));
        assert!(!is_write_intent(O_RDONLY | O_CLOEXEC));
        assert!(is_write_intent(O_WRONLY));
        assert!(is_write_intent(O_RDWR));
        assert!(is_write_intent(O_RDONLY | O_CREAT));
    }

    #[test]
    fn a_path_outside_the_asset_root_is_left_alone() {
        // Fails closed outside the asset root (ADR-007), `ssl/cacert.pem`
        // included.
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        isolate("outside");
        let root = scratch("outside-assets");
        let overlay = scratch("outside-overlay");
        write(&overlay, "content/textures/wood.png", b"overlay");
        register_plugin_root("outsider", overlay);
        set_asset_root(&root);

        assert!(resolve_asset_path("/etc/passwd", false).is_none());
        assert!(
            resolve_asset_path("content/textures/wood.png", false).is_none(),
            "a relative path is not under the root"
        );
        assert!(
            resolve_asset_path(&root.join("content/textures/wood.png").to_string_lossy(), false).is_some(),
            "a path genuinely under the asset root still resolves"
        );

        unregister_plugin_root("outsider");
    }

    #[test]
    fn the_recorder_keeps_which_layer_answered_each_name() {
        // A set, so a repeated name is counted once.
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        isolate("recorder");
        record("content/textures/wood.png", Served::Overlay(OverlaySource::Plugin("retro-ui".into())));
        record("content/sounds/oof.ogg", Served::Apk);
        record("content/textures/absent.png", Served::Missing);

        let asked = requested();
        assert_eq!(asked.len(), 3);
        assert_eq!(asked["content/textures/wood.png"].describe(), "plugin:retro-ui");
        assert_eq!(asked["content/sounds/oof.ogg"].describe(), "apk");
        assert_eq!(asked["content/textures/absent.png"].describe(), "missing");

        let out = scratch("recorder-out").join("asset-trace.log");
        assert_eq!(write_trace(&out).unwrap(), 3);
        let text = std::fs::read_to_string(&out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        // Sorted on the way out, so `sort -u` on it is idempotent and two
        // runs diff without preprocessing.
        assert_eq!(lines[0], "content/sounds/oof.ogg\tapk");
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn a_stale_overlay_file_is_the_one_that_matches_nothing_in_the_build() {
        // The common case: a mod ships `content/sounds/ouch.ogg`, this build
        // reads `oof.ogg`, and the mod silently does nothing.
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        isolate("stale");
        let overlay = scratch("stale-overlay");
        write(&overlay, "content/sounds/ouch.ogg", b"classic oof");
        write(&overlay, "content/sounds/oof.ogg", b"the one that lands");
        register_plugin_root("retro-ui", overlay);

        let apk: BTreeSet<String> = ["content/sounds/oof.ogg".to_string()].into_iter().collect();
        let orphans = stale(&apk);
        assert_eq!(orphans.len(), 1);
        assert_eq!(orphans[0].name, "content/sounds/ouch.ogg");
        assert_eq!(orphans[0].source, OverlaySource::Plugin("retro-ui".into()));

        let report = stale_report(&apk, "2.7xx");
        assert_eq!(report, vec!["plugin:retro-ui: 1 file no longer matches anything in client 2.7xx".to_string()]);

        unregister_plugin_root("retro-ui");
    }

    #[test]
    fn unrequested_is_a_different_claim_from_stale() {
        // Stale can never apply; unrequested only did not apply this run.
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        isolate("unrequested");
        let overlay = scratch("unrequested-overlay");
        write(&overlay, "content/textures/asked.png", b"a");
        write(&overlay, "content/textures/never.png", b"b");
        write(&overlay, "content/textures/gone.png", b"c");
        register_plugin_root("pack", overlay);

        let apk: BTreeSet<String> =
            ["content/textures/asked.png".to_string(), "content/textures/never.png".to_string()].into_iter().collect();
        assert_eq!(stale(&apk).len(), 1, "gone.png is the only name the build lacks");

        record("content/textures/asked.png", Served::Overlay(OverlaySource::Plugin("pack".into())));
        let quiet = unrequested(&apk);
        assert_eq!(quiet.len(), 1);
        assert_eq!(quiet[0].name, "content/textures/never.png");

        unregister_plugin_root("pack");
    }

    #[test]
    fn the_signature_notices_a_file_appearing() {
        // What the watcher polls: it must tell one state from another.
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        isolate("signature");
        let dir = scratch("signature-plugin");
        write(&dir, "content/textures/a.png", b"a");
        register_plugin_root("watched", dir.clone());

        let before = roots_signature();
        write(&dir, "content/textures/b.png", b"b");
        let after = roots_signature();
        assert_ne!(before, after, "a new file must change the signature");
        assert_eq!(after.0, before.0 + 1);

        unregister_plugin_root("watched");
    }

    #[test]
    fn a_tick_reloads_only_when_something_changed() {
        // A tick must reload on a change and only then.
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        isolate("tick");
        let dir = scratch("tick-plugin");
        write(&dir, "content/textures/a.png", b"a");
        register_plugin_root("ticker", dir.clone());

        let mut last = roots_signature();
        assert!(watch_tick(&mut last).is_none(), "nothing changed, so nothing to do");

        write(&dir, "content/textures/b.png", b"b");
        let report = watch_tick(&mut last).expect("a new file must trigger a reload");
        assert_eq!(report.files, 2);
        assert!(watch_tick(&mut last).is_none(), "the signature must be carried forward");

        unregister_plugin_root("ticker");
    }

    #[test]
    fn no_watcher_is_started_unless_asked_for() {
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::remove_var("CORDIAL_OVERLAY_WATCH") };
        assert!(!start_watcher(), "a texture pack nobody is editing must not cost a wakeup");
    }

    #[test]
    fn a_version_shaped_token_is_told_from_a_library_version() {
        // The string pool also holds AndroidX library versions, which must not
        // be taken for the client's.
        assert!(is_client_version("2.734.917"));
        assert!(!is_client_version("7.1.1"), "a library version must not be mistaken for the client's");
        assert!(!is_client_version("1.2"));
        assert!(!is_client_version("2.734.917-beta"));
        assert!(!is_client_version(""));
    }

    #[test]
    fn the_shadow_report_names_the_winner_first() {
        // The line a user reads. It has to say who won, because the whole
        // point is answering "why is my file not the one being used".
        let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        let user = isolate("shadow-report");
        write(&user, "content/fonts/x.ttf", b"mine");
        let plugin = scratch("shadow-report-plugin");
        write(&plugin, "content/fonts/x.ttf", b"theirs");
        register_plugin_root("retro-ui", plugin);
        invalidate();

        let report = shadow_report();
        assert_eq!(report, vec!["user wins over plugin:retro-ui   content/fonts/x.ttf".to_string()]);

        unregister_plugin_root("retro-ui");
    }
}
