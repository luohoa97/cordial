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

mod overlay;
mod report;
use overlay::resolve_overlay;
use report::{Served, record};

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

// -------------------------------------------------------------- the recorder
//
// Every distinct name the engine asks for, with what answered it: the
// ground-truth list both orphan signals are computed against. Always on, and a
// set rather than a log, so a name already seen costs one hash lookup.

// ---------------------------------------------------------------- the orphans
//
// Two signals that must never be merged into one count. *Stale* is an overlay
// file with no counterpart in the APK, so it can never apply: a defect (a mod
// shipping `ouch.ogg` where this build reads `oof.ogg`). *Unrequested* exists in
// the APK but was not asked for this session, perhaps because the feature was
// never opened: only an observation.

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
mod overlay_tests;
