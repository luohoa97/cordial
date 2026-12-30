//! Keeping more than one Roblox build, and choosing between them.
//!
//! A Roblox build can regress and the user needs a way back, so
//! `$XDG_DATA_HOME/cordial/builds/<version>/` keeps each build's library, its archives and what
//! proves them, and a launch resolves to an entry
//! ([ADR-054](../../../docs/adr/ADR-054-cordial-owns-its-roblox-builds.md),
//! [ADR-033](../../../docs/adr/ADR-033-roblox-versions-are-a-keyed-store.md)). The old path
//! `~/.cache/cordial/lib/<abi>` is a symlink to the newest entry so `justfile` and `--lib-dir`
//! keep working; a launch no longer reads it.
//!
//! The version is a directory name taken from scanning a binary Cordial did not write, so
//! [`is_valid_version`] is checked at every entry point here. Ordering is numeric per component,
//! never lexicographic: as strings `2.99` sorts after `2.738`.

use crate::sha256::{Hasher, Sha256Hash};
use std::cmp::Ordering;
use std::io;
use std::path::{Path, PathBuf};

/// Where the entries live, under the cache root.
pub const BUILDS: &str = "builds";

/// The Cordial version that last loaded this entry, written beside it.
///
/// Cordial's shim is versioned too: an old Roblox build can import a symbol the current shim does
/// not answer and fail at `dlopen` before any window appears. An entry with no record is still
/// offered, saying so, never hidden.
pub const LOADED_BY: &str = ".loaded-by";

/// A SHA-256 of the entry's own `libroblox.so`, recorded once by [`ensure_content_hash`] and
/// trusted after that.
///
/// The engine and not the APK is hashed because one signed engine arrives in containers of
/// different sizes (ADR-025), which would look like different builds.
/// [ADR-037](../../../docs/adr/ADR-037-one-lock-and-a-content-hash-for-the-build-store.md) says why
/// the directory is still named by version.
pub const CONTENT_SHA256: &str = ".content-sha256";

/// Who signed the entry's `base.apk`, and which bytes that was checked against.
///
/// Same file name as [`crate::cache::SIGNER`], but the second line is the archive's size and mtime
/// without its path, because the store can be moved and must not then turn every build unverified.
/// A record in the slot's format reads as "not checked", which is the safe direction
/// ([ADR-054](../../../docs/adr/ADR-054-cordial-owns-its-roblox-builds.md)).
pub const SIGNER: &str = crate::cache::SIGNER;

/// Where the entry came from: `mirror`, `sober`, `file` or `legacy`, then the
/// time it was filed in seconds since the epoch. Provenance for the interface
/// to quote, so that "imported from Sober" is a fact on disk and not a guess.
pub const SOURCE: &str = ".source";

/// The mirror's `versionCode`, when the source supplied one. Display only: a
/// source that cannot always supply a key is not a key.
pub const VERSION_CODE: &str = ".version-code";

/// Held shared, for as long as it runs, by every client running this entry.
/// Garbage collection takes it exclusively and non-blocking, so a build in use
/// is told apart from one that merely is not pinned.
pub const IN_USE: &str = ".in-use";

/// How many builds besides the newest, the pinned and the running a garbage collection keeps: one,
/// so that yesterday's build is still there when an update regresses (ADR-033).
pub const SPARE: usize = 1;

/// How many builds the Quest store keeps, newest first. It has no pins and no running-client lock
/// (ADR-053 keeps it out of ADR-054's), so a count is all it has.
pub const QUEST_SPARE: usize = 2;

/// `$XDG_DATA_HOME/cordial`, or `~/.local/share/cordial`: where profiles live,
/// and now where the builds do.
pub fn data_root() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cordial")
}

/// `$XDG_DATA_HOME/cordial/builds`.
///
/// Data, not cache: cleaners delete caches, and a pinned build may not be obtainable again. In a
/// Flatpak this is the sandbox's own directory, so nothing is shared with a host install.
pub fn root() -> PathBuf {
    data_root().join(BUILDS)
}

/// Where kept macOS Player builds live, beside the Android store and for the
/// same reason it is data and not cache: Roblox hides old macOS builds, so a
/// kept one may be the only copy (ADR-066).
pub fn macos_root() -> PathBuf {
    data_root().join("macos-builds")
}

/// Where the store was before ADR-054, for [`relocate`] to move out of.
pub fn cache_store() -> PathBuf {
    crate::install::cache_root().join(BUILDS)
}

/// Move what a pre-ADR-054 store holds from `from` to `to`, once, and return what moved.
///
/// Never overwrites: a name already under `to` stays in `from`, because two entries claiming one
/// version are [`crate::install::file_into_store`]'s to adjudicate by hash. Across filesystems it
/// copies to a hidden name and renames, so a killed move leaves a name [`list_in`] skips and not an
/// entry holding half a build. A copy move turns hard-linked archives into two copies.
pub fn relocate(from: &Path, to: &Path) -> io::Result<Vec<String>> {
    let Ok(read) = std::fs::read_dir(from) else { return Ok(Vec::new()) };
    let mut candidates: Vec<(String, PathBuf)> = read
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| Some((e.file_name().to_str()?.to_string(), e.path())))
        .filter(|(name, _)| is_valid_version(name) || name == crate::quest::ABI)
        .collect();
    candidates.sort();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    std::fs::create_dir_all(to)?;
    let _lock = lock(to)?;
    let mut moved = Vec::new();
    for (name, source) in candidates {
        let dest = to.join(&name);
        if dest.exists() {
            continue;
        }
        match std::fs::rename(&source, &dest) {
            Ok(()) => {}
            Err(_) => {
                let hidden = to.join(format!(".moving.{}.{name}", std::process::id()));
                let _ = std::fs::remove_dir_all(&hidden);
                let copied = copy_tree(&source, &hidden).and_then(|()| std::fs::rename(&hidden, &dest));
                if let Err(e) = copied {
                    let _ = std::fs::remove_dir_all(&hidden);
                    return Err(e);
                }
                std::fs::remove_dir_all(&source)?;
            }
        }
        moved.push(name);
    }
    // Nothing left that is an entry: the lock file and staging folders that
    // remain are this store's own and go with it. Anything else stays.
    let own = |name: &str| [LOCK, FETCHING].contains(&name) || WORKING.iter().any(|w| name.starts_with(w));
    let leftover =
        std::fs::read_dir(from).map(|r| r.flatten().any(|e| !own(&e.file_name().to_string_lossy()))).unwrap_or(false);
    if !leftover {
        let _ = std::fs::remove_dir_all(from);
    }
    Ok(moved)
}

/// Working folders, each named after the process filling it, which removes it unless it is killed.
const WORKING: [&str; 3] = [".filing.", ".moving.", ".pulling."];

/// The next download's folder, kept so that it can resume.
pub(crate) const FETCHING: &str = ".fetching";

const LOCK: &str = ".store.lock";

/// Remove working folders that nobody has touched for a day: a killed one holds hundreds of MB, and
/// [`list_in`] does not show it. By age and not by whether the process lives, because a Flatpak
/// sees only its own process numbers.
fn sweep_abandoned(root: &Path) {
    const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let name = entry.file_name();
        if !WORKING.iter().any(|w| name.to_string_lossy().starts_with(w)) {
            continue;
        }
        // A folder's own date changes only when a file is added, not while one is written.
        let inside = std::fs::read_dir(entry.path()).into_iter().flatten().flatten();
        let dates = inside.map(|e| e.metadata()).chain([entry.metadata()]);
        let touched = dates.filter_map(|m| m.ok()?.modified().ok()).max();
        if touched.and_then(|t| t.elapsed().ok()).is_none_or(|age| age < DAY) {
            continue;
        }
        match std::fs::remove_dir_all(entry.path()) {
            Ok(()) => tracing::info!(target: "update", "removed {}, left by a stopped install", entry.path().display()),
            Err(e) => tracing::warn!(target: "update", "{} could not be removed: {e}", entry.path().display()),
        }
    }
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)?.flatten() {
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        if entry.file_type()?.is_dir() {
            copy_tree(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// Whether `version` may be used as a directory name.
///
/// Digits and dots only, neither end a dot: a whitelist, so no traversal spelling has to be
/// thought of. The length cap is the one [`crate::engine`] applies to a run of digits when it scans.
pub fn is_valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 32
        && !version.starts_with('.')
        && !version.ends_with('.')
        && version.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

/// Order two Roblox version strings, oldest first, numerically per component. A component that
/// does not parse (the empty one in `1..2`) compares as zero rather than panicking.
pub fn compare(a: &str, b: &str) -> Ordering {
    let mut left = a.split('.');
    let mut right = b.split('.');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return Ordering::Equal,
            (l, r) => {
                let l = l.unwrap_or("").parse::<u64>().unwrap_or(0);
                let r = r.unwrap_or("").parse::<u64>().unwrap_or(0);
                match l.cmp(&r) {
                    Ordering::Equal => continue,
                    other => return other,
                }
            }
        }
    }
}

/// Where a build in the store came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Downloaded by Cordial from the mirror.
    Mirror,
    /// Copied out of Sober's package directory by an import.
    Sober,
    /// A file the user chose.
    File,
    /// Found on disk by the migration from before the store was the only
    /// source of a launch, with nothing recording where it came from.
    Legacy,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Mirror => "mirror",
            Source::Sober => "sober",
            Source::File => "file",
            Source::Legacy => "legacy",
        }
    }

    pub fn parse(text: &str) -> Option<Source> {
        match text {
            "mirror" => Some(Source::Mirror),
            "sober" => Some(Source::Sober),
            "file" => Some(Source::File),
            "legacy" => Some(Source::Legacy),
            _ => None,
        }
    }

    /// What an archive at `path` is, judged by where it sits: Sober's package
    /// directory is Sober's, anything else is a file somebody chose.
    pub fn for_path(path: &Path) -> Source {
        let sober = path.components().any(|c| c.as_os_str() == "org.vinegarhq.Sober")
            || path.to_string_lossy().contains("sober/packages/");
        if sober {
            Source::Sober
        } else {
            Source::File
        }
    }
}

/// `4 Oct 2026`, for a time in seconds since the epoch. Pure and in UTC, so a
/// filing is described by the day it happened and not by the viewer's zone.
pub fn format_date(secs: u64) -> String {
    // Civil-from-days (Hinnant). Days since 1970-01-01 to y/m/d.
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{d} {} {y}", MONTHS[(m - 1) as usize])
}

/// [`Source`] and when it was filed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Provenance {
    pub source: Source,
    /// Seconds since the epoch, if it was recorded.
    pub at: Option<u64>,
}

/// One build in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub version: String,
    pub dir: PathBuf,
    /// The Cordial version that last loaded this build, if one ever has. `None` (never launched,
    /// or older than the record) is not "incompatible" and must not be presented as that.
    pub loaded_by: Option<String>,
    /// What the entry occupies, so a picker can say what deleting it frees. Hard-linked archives
    /// count in full although they share an inode with `build/<abi>`, deliberately: the user wants
    /// the size of the build.
    pub bytes: u64,
    /// Whether this entry holds the APKs as well as the engine, and can therefore be launched.
    ///
    /// An incomplete one is not offered as a pin, because an engine paired with another version's
    /// assets is the mismatch [`crate::cache`] exists to prevent, but it is still listed so the
    /// user can see it.
    pub complete: bool,
    /// A SHA-256 of this entry's `libroblox.so`, if one has been recorded (see
    /// [`CONTENT_SHA256`]). Missing is not fatal to launching it.
    pub content_hash: Option<Sha256Hash>,
    /// The certificate this entry's `base.apk` was verified against, if it was and the file is
    /// still the one that was checked. `None` is "nobody has checked", not "refused": a build that
    /// fails verification is never filed. See [`SIGNER`].
    pub signer: Option<String>,
    /// Where it came from, if that was recorded. See [`SOURCE`].
    pub provenance: Option<Provenance>,
    /// The mirror's `versionCode`, when there was one. See [`VERSION_CODE`].
    pub version_code: Option<u64>,
}

impl Entry {
    /// Whether a launch may run this entry: it holds its own archives, and
    /// somebody has established who signed them.
    pub fn launchable(&self) -> bool {
        self.complete && self.signer.is_some()
    }

    /// The `base.apk` in this entry, if it has one.
    pub fn base_apk(&self) -> Option<PathBuf> {
        let base = self.dir.join(crate::install::BASE_APK);
        base.is_file().then_some(base)
    }
}

/// The directory an entry would occupy, or `None` if the version is not a name
/// this will write.
pub fn entry_dir_in(root: &Path, version: &str) -> Option<PathBuf> {
    is_valid_version(version).then(|| root.join(version))
}

pub fn entry_dir(version: &str) -> Option<PathBuf> {
    entry_dir_in(&root(), version)
}

/// What the store holds, newest first.
///
/// A directory whose name is not a version is skipped: users and packagers poke at this directory,
/// and a stray one is neither a build to offer nor anything a garbage collection may delete.
pub fn list_in(root: &Path) -> Vec<Entry> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found: Vec<Entry> = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(version) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_valid_version(version) {
            continue;
        }
        // An entry with no engine in it is not a build. That is what a killed
        // install leaves behind, and offering it would be offering a launch
        // that fails on a missing file.
        if !dir.join(crate::engine::LIBRARY).is_file() {
            continue;
        }
        found.push(Entry {
            version: version.to_string(),
            loaded_by: loaded_by(&dir),
            bytes: bytes_in(&dir),
            complete: dir.join(crate::install::BASE_APK).is_file(),
            content_hash: content_hash(&dir),
            signer: signer_of(&dir),
            provenance: provenance_of(&dir),
            version_code: version_code_of(&dir),
            dir,
        });
    }
    found.sort_by(|a, b| compare(&b.version, &a.version));
    found
}

pub fn list() -> Vec<Entry> {
    list_in(&root())
}

/// One level, not a walk: an entry holds a handful of files and no
/// subdirectories, and a recursive size of a cache directory is a way to spend
/// a second of somebody's launch on a number shown in a picker.
fn bytes_in(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()
}

/// The size of every file under `dir`. A walk, unlike [`list_in`]'s one-level count, because an
/// entry's extracted assets are most of its disk after the first launch.
pub fn tree_bytes(dir: &Path) -> u64 {
    let Ok(read) = std::fs::read_dir(dir) else { return 0 };
    read.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => tree_bytes(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

/// The Cordial version that last loaded the build in `dir`.
pub fn loaded_by(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(LOADED_BY)).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// The content hash recorded for the entry in `dir`, if there is one.
pub fn content_hash(dir: &Path) -> Option<Sha256Hash> {
    let text = std::fs::read_to_string(dir.join(CONTENT_SHA256)).ok()?;
    Sha256Hash::parse(text.trim()).ok()
}

/// What a filing route knows about a build it is putting in the store.
///
/// Every route that creates an entry writes all of it, so that an entry proves
/// who signed it, says how it arrived and (when the source knew) which
/// `versionCode` it was. ADR-054.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filing {
    pub source: Source,
    /// The certificate the archives verified against, lowercase hex.
    pub signer: String,
    pub version_code: Option<u64>,
}

/// Write [`Filing`]'s records into the entry at `dir`. The signer is recorded
/// against the `base.apk` that is in `dir` now, so call it after the archives
/// have landed.
pub fn write_records(dir: &Path, filing: &Filing) -> io::Result<()> {
    record_signer(dir, &filing.signer)?;
    record_source(dir, filing.source)?;
    if let Some(code) = filing.version_code {
        record_version_code(dir, code)?;
    }
    Ok(())
}

/// "size mtime", the identity of an archive that survives being moved.
fn archive_identity(path: &Path) -> Option<String> {
    use std::time::UNIX_EPOCH;
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(format!("{} {}", meta.len(), mtime))
}

/// The certificate fingerprint recorded for the entry in `dir`, if the record
/// still describes the `base.apk` that is there now.
pub fn signer_of(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(SIGNER)).ok()?;
    let mut lines = text.lines();
    let fingerprint = lines.next()?.trim();
    let vouched_for = lines.next()?.trim();
    let now = archive_identity(&dir.join(crate::install::BASE_APK))?;
    (now == vouched_for && !fingerprint.is_empty()).then(|| fingerprint.to_ascii_lowercase())
}

/// Record that the `base.apk` in `dir` verified against `fingerprint`, as it is
/// right now. Call it on the archive that is kept, after the check, never on
/// the one that was checked: a copy does not keep its mtime.
pub fn record_signer(dir: &Path, fingerprint: &str) -> io::Result<()> {
    let identity = archive_identity(&dir.join(crate::install::BASE_APK)).ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, format!("{} has no base.apk to record a signer for", dir.display()))
    })?;
    std::fs::write(dir.join(SIGNER), format!("{}\n{identity}\n", fingerprint.trim().to_ascii_lowercase()))
}

pub fn provenance_of(dir: &Path) -> Option<Provenance> {
    let text = std::fs::read_to_string(dir.join(SOURCE)).ok()?;
    let mut words = text.split_whitespace();
    let source = Source::parse(words.next()?)?;
    Some(Provenance { source, at: words.next().and_then(|w| w.parse().ok()) })
}

/// Record where the entry in `dir` came from, and now. An existing record is
/// kept: the first filing is the one that says how it arrived.
pub fn record_source(dir: &Path, source: Source) -> io::Result<()> {
    if provenance_of(dir).is_some() {
        return Ok(());
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    std::fs::write(dir.join(SOURCE), format!("{} {now}\n", source.as_str()))
}

pub fn version_code_of(dir: &Path) -> Option<u64> {
    std::fs::read_to_string(dir.join(VERSION_CODE)).ok()?.trim().parse().ok()
}

pub fn record_version_code(dir: &Path, code: u64) -> io::Result<()> {
    std::fs::write(dir.join(VERSION_CODE), code.to_string())
}

/// Record `hash` as `dir`'s content hash.
fn record_content_hash(dir: &Path, hash: &Sha256Hash) -> io::Result<()> {
    std::fs::write(dir.join(CONTENT_SHA256), hash.to_string())
}

/// A streamed SHA-256 of `path`, read a block at a time so a 100+ MB engine is
/// never held whole -- the same reason [`crate::sha256::Hasher`] exists rather
/// than `Sha256Hash::of` being used directly.
pub(crate) fn hash_file(path: &Path) -> io::Result<Sha256Hash> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finish())
}

/// The recorded content hash of `entry`, computing and recording it first if there is none, so it
/// is cheap to call wherever a build is filed
/// ([ADR-037](../../../docs/adr/ADR-037-one-lock-and-a-content-hash-for-the-build-store.md)).
/// Failure is not fatal: an entry with no recorded hash still launches.
pub fn ensure_content_hash(entry: &Path) -> Option<Sha256Hash> {
    if let Some(existing) = content_hash(entry) {
        return Some(existing);
    }
    let library = entry.join(crate::engine::LIBRARY);
    if !library.is_file() {
        return None;
    }
    let hash = hash_file(&library).ok()?;
    record_content_hash(entry, &hash).ok()?;
    Some(hash)
}

/// The entry under `root` whose recorded content hash is `hash`, if any, so that
/// [`crate::install::file_into_store`] files a byte-identical engine into it instead of
/// duplicating it (ADR-054).
pub fn find_by_content_hash(root: &Path, hash: &Sha256Hash) -> Option<Entry> {
    list_in(root).into_iter().find(|e| e.content_hash.as_ref() == Some(hash))
}

/// An advisory lock over every write to the store at `root`, held for one mutation.
///
/// It lives inside the writers ([`crate::install::file_into_store`], [`gc_in`], [`remove_in`],
/// [`relocate`]) rather than at each caller
/// ([ADR-037](../../../docs/adr/ADR-037-one-lock-and-a-content-hash-for-the-build-store.md)).
/// Blocking, unlike [`crate::provider::exclusive`]: this guards a few local renames and one pass
/// over a 100+ MB file, and refusing would fail a launch for a reason nobody could act on.
pub(crate) fn lock(root: &Path) -> io::Result<std::fs::File> {
    std::fs::create_dir_all(root)?;
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(root.join(LOCK))?;
    rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive).map_err(io::Error::from)?;
    Ok(file)
}

/// The store entry `path` resolves to, if it is one, following the `lib/<abi>` symlink.
///
/// `None` for anything outside the store (an engine beside the APK, a hand-set `--lib-dir`, a
/// build of unknown version in the old slot), and nothing is recorded against those.
pub fn entry_at(path: &Path) -> Option<PathBuf> {
    entry_at_in(&root(), path)
}

/// [`entry_at`] against a given store root, so the answer can be tested
/// without the machine's real store.
pub fn entry_at_in(root: &Path, path: &Path) -> Option<PathBuf> {
    let resolved = std::fs::canonicalize(path).ok()?;
    let root = std::fs::canonicalize(root).ok()?;
    let name = resolved.file_name()?.to_str()?;
    (resolved.parent() == Some(root.as_path()) && is_valid_version(name)).then_some(resolved)
}

/// Record that this Cordial loaded the build in `dir`. Call it only after a load has succeeded:
/// written on the way in, it could not tell a build that runs from one that does not.
pub fn record_loaded_by(dir: &Path, cordial: &str) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(LOADED_BY), cordial.trim())
}

/// Point `live`, the old single-slot path, at the entry for `version`.
///
/// Makes a symlink under a temporary name and renames it over `live`: unlinking first would leave
/// a window with no engine at all, and a launch in it would fail on a missing file. It refuses when
/// `live` is a real directory, which may be an engine somebody is running (`CORDIAL_APK`'s, or
/// `just client`'s).
pub fn point_current_at(live: &Path, entry: &Path) -> io::Result<()> {
    use std::os::unix::fs::symlink;

    if let Ok(meta) = std::fs::symlink_metadata(live)
        && meta.is_dir()
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} is a directory holding an engine, not a link into the store", live.display()),
        ));
    }
    if let Some(parent) = live.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = live.with_file_name(format!(
        ".{}.linking.{}",
        live.file_name().and_then(|n| n.to_str()).unwrap_or("current"),
        std::process::id()
    ));
    let _ = std::fs::remove_file(&temporary);
    symlink(entry, &temporary)?;
    match std::fs::rename(&temporary, live) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&temporary);
            Err(e)
        }
    }
}

/// Which entry `live` currently points at, if it points at one at all.
pub fn current_in(root: &Path, live: &Path) -> Option<String> {
    let target = std::fs::read_link(live).ok()?;
    let resolved = if target.is_absolute() { target } else { live.parent()?.join(target) };
    // By name under the root rather than canonicalising both: `canonicalize` needs the target to
    // exist, and a stale link to a pruned entry still has to be answered.
    let name = resolved.file_name()?.to_str()?.to_string();
    (resolved.parent() == Some(root) && is_valid_version(&name)).then_some(name)
}

/// Break the link at `live` and leave an empty directory in its place.
///
/// Call it before an install. While `live` is a symlink into an entry, everything written to it
/// lands in that entry, so extracting a new `libroblox.so` would overwrite the build the user is
/// keeping. The entry itself is left untouched.
pub fn detach(live: &Path) -> io::Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(live)
        && meta.file_type().is_symlink()
    {
        std::fs::remove_file(live)?;
    }
    std::fs::create_dir_all(live)
}

impl Provenance {
    /// What the interface says about how the entry arrived: a fact read off the
    /// disk, never a guess.
    pub fn label(&self) -> String {
        let on = self.at.map(|t| format!(" on {}", format_date(t))).unwrap_or_default();
        match self.source {
            Source::Mirror => format!("Downloaded{on}"),
            Source::Sober => format!("Imported from Sober{on}"),
            Source::File => format!("Imported from a file{on}"),
            Source::Legacy => format!("Found on disk by an earlier Cordial, filed{on}"),
        }
    }
}

/// Where an entry's extracted assets live: inside the entry, so two profiles on two versions never
/// re-extract over each other and removing an entry takes its assets with it. The runtime derives
/// it from [`entry_at`] of its `--lib-dir` (ADR-054).
pub const ASSETS: &str = "assets";

pub fn assets_dir(entry: &Path) -> PathBuf {
    entry.join(ASSETS)
}

/// An `flock` that is released by unlocking, not only by closing.
///
/// The lock belongs to the open file description, and a process being spawned on another thread
/// holds a copy of the descriptor until it execs, so a lock that was only closed stays held for
/// that moment and the next non-blocking claim is refused (which made garbage collection skip a
/// build its own probe had just looked at). A process that dies still releases it.
#[derive(Debug)]
pub struct Held(pub(crate) std::fs::File);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(&self.0, rustix::fs::FlockOperation::Unlock);
    }
}

/// Mark the entry at `dir` as in use, for as long as the returned lock lives.
///
/// A shared, non-blocking `flock` on [`IN_USE`]: any number of clients may run one build, and
/// [`gc_in`] and [`remove_in`] ask for the same file exclusively. A killed client releases it,
/// which a pid file would not. Refuses rather than waits when the entry is being removed, since a
/// client started in it would only fail later.
pub fn hold_in_use(dir: &Path) -> io::Result<Held> {
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(IN_USE))?;
    rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockShared)
        .map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, format!("{} is being removed", dir.display())))?;
    Ok(Held(file))
}

/// Take the entry exclusively, which succeeds only when no client holds it.
/// The caller keeps the lock for as long as it needs the answer to stay true.
fn claim_unused(dir: &Path) -> Option<Held> {
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(IN_USE)).ok()?;
    rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive).ok()?;
    Some(Held(file))
}

/// Whether any client is running the entry at `dir` right now.
pub fn is_in_use(dir: &Path) -> bool {
    claim_unused(dir).is_none() && dir.is_dir()
}

/// Remove what [`gc_plan`] says nothing needs, and return what went.
///
/// Each victim is claimed exclusively and held while it is deleted, so a client that started
/// between the plan and the delete keeps its entry. Run after a filing and from the store view,
/// never at launch with a window open
/// ([ADR-054](../../../docs/adr/ADR-054-cordial-owns-its-roblox-builds.md)).
pub fn gc_in(root: &Path, pins: &[String], spare: usize) -> Vec<String> {
    let Ok(_lock) = lock(root) else { return Vec::new() };
    sweep_abandoned(root);
    let entries = list_in(root);
    let running: Vec<String> = entries.iter().filter(|e| is_in_use(&e.dir)).map(|e| e.version.clone()).collect();
    let mut removed = Vec::new();
    for version in gc_plan(&entries, pins, &running, spare) {
        let Some(dir) = entry_dir_in(root, &version) else { continue };
        let Some(_held) = claim_unused(&dir) else { continue };
        if std::fs::remove_dir_all(&dir).is_ok() {
            removed.push(version);
        }
    }
    removed
}

/// Remove one entry because somebody asked to, from the store view.
///
/// Refuses the newest launchable entry (a profile on Latest would have nothing to launch),
/// anything in `protect` (a profile nobody touched would start failing its pin) and an entry a
/// client is running. Only the entry's own copies go, never the Sober directory an import came from.
pub fn remove_in(root: &Path, version: &str, protect: &[String]) -> Result<(), String> {
    let Some(dir) = entry_dir_in(root, version) else {
        return Err(format!("{version:?} is not a Roblox version"));
    };
    let _lock = lock(root).map_err(|e| format!("could not lock the build store: {e}"))?;
    if latest(&list_in(root)).is_some_and(|e| e.version == version) {
        return Err(format!(
            "Roblox {version} is the newest build, which profiles on Latest launch. Removing it would leave them nothing."
        ));
    }
    if protect.iter().any(|p| p == version) {
        return Err(format!("A profile is pinned to Roblox {version}. Clear that pin first."));
    }
    if !dir.is_dir() {
        return Err(format!("Roblox {version} is not here any more."));
    }
    let Some(_held) = claim_unused(&dir) else {
        return Err(format!("Roblox {version} is running in a client. Close it first."));
    };
    std::fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))
}

/// Check the archives an entry holds against `trusted`, as a filing would have, for an entry
/// older than ADR-054's records. Every archive is checked and all must share one certificate, the
/// rule [`crate::provider`] applies to a download: halves signed by different keys are not one
/// build.
pub fn verify_entry(dir: &Path, trusted: &[String]) -> Result<String, String> {
    let mut found: Vec<PathBuf> = Vec::new();
    for name in [crate::install::BASE_APK, crate::install::SPLIT_APK] {
        let path = dir.join(name);
        if path.is_file() {
            found.push(path);
        }
    }
    if found.is_empty() {
        return Err("it holds no archive to check".into());
    }
    let mut certificate: Option<String> = None;
    for path in &found {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("archive");
        let signer = crate::apk_signature::verify_signed_by(path, trusted).map_err(|e| format!("{name}: {e}"))?;
        match &certificate {
            None => certificate = Some(signer.certificate_sha256),
            Some(first) if *first != signer.certificate_sha256 => {
                return Err(format!("{name}: the two halves of this build were signed by different certificates"));
            }
            Some(_) => {}
        }
    }
    certificate.ok_or_else(|| "nothing was checked".into())
}

/// What is wrong with the files of the entry at `dir`, or `None` if they are still the ones filed.
///
/// Reads all of it, so it is for somebody asking for the build again and not for a launch: a
/// damaged file can keep the size and time the signer record names, and the engine's hash is
/// written only once. An engine with no recorded hash is not judged.
pub fn damage(dir: &Path, trusted: &[String]) -> Option<String> {
    if let Some(recorded) = content_hash(dir) {
        match hash_file(&dir.join(crate::engine::LIBRARY)) {
            Ok(now) if now == recorded => {}
            Ok(_) => return Some(format!("{} is not the file that was kept", crate::engine::LIBRARY)),
            Err(e) => return Some(format!("{}: {e}", crate::engine::LIBRARY)),
        }
    }
    verify_entry(dir, trusted).err()
}

/// Forget who signed the entry at `dir`, so that the next filing replaces its
/// archives and a launch before then checks them again.
pub fn forget_signer(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(SIGNER));
}

/// Check every complete entry that has no signer record, and record the ones
/// that pass. Returns what was checked and how each came out, for the caller
/// to say: an entry that fails stays unrecorded and is never launched.
pub fn ensure_verified(root: &Path, trusted: &[String]) -> Vec<(String, Result<String, String>)> {
    let mut out = Vec::new();
    for entry in list_in(root) {
        if !entry.complete || entry.signer.is_some() {
            continue;
        }
        let verdict = verify_entry(&entry.dir, trusted).and_then(|fingerprint| {
            record_signer(&entry.dir, &fingerprint).map_err(|e| format!("could not record it: {e}"))?;
            let _ = record_source(&entry.dir, Source::Legacy);
            Ok(fingerprint)
        });
        out.push((entry.version, verdict));
    }
    out
}

// ---- planning ----------------------------------------------------------
//
// Pure functions of what is on disk, handed in: a launch, a garbage collection and the migration
// decide something destructive or refuse to start a client, and must be testable without building
// a store (ADR-054).

/// What a profile asks of the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice<'a> {
    /// The newest build in the store, whatever it is when the client starts.
    Latest,
    /// One build, by the engine's version.
    Pinned(&'a str),
}

/// Why a launch cannot take a build from the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Nothing in the store. The first-run screen is the answer, not an error.
    Empty,
    /// Something is there and none of it can be run: kept without its
    /// archives, or never checked for a signature.
    NothingUsable {
        incomplete: Vec<String>,
        unsigned: Vec<String>,
    },
    Missing(String),
    Incomplete(String),
    Unsigned(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Empty => write!(f, "Cordial has no Roblox build yet."),
            Refusal::NothingUsable { incomplete, unsigned } => {
                write!(f, "Cordial's store holds Roblox builds it cannot run.")?;
                if !unsigned.is_empty() {
                    write!(
                        f,
                        " Cordial could not establish who signed {}, so it will not run {}.",
                        unsigned.join(", "),
                        if unsigned.len() == 1 { "it" } else { "them" }
                    )?;
                }
                if !incomplete.is_empty() {
                    write!(f, " {} kept without the APK it came from, so its assets are gone.", incomplete.join(", "))?;
                }
                write!(f, " Download Roblox again from Settings.")
            }
            Refusal::Missing(v) => write!(
                f,
                "This profile is pinned to Roblox {v}, and that build is not in Cordial's store. \
                 Open Settings and choose another version, or choose Latest."
            ),
            Refusal::Incomplete(v) => write!(
                f,
                "This profile is pinned to Roblox {v}, and Cordial kept that build's engine \
                 without the APK it came from, so its assets are gone and it cannot be run on its \
                 own. Choose Latest, or pin a build Cordial has downloaded since."
            ),
            Refusal::Unsigned(v) => write!(
                f,
                "This profile is pinned to Roblox {v}, and Cordial has not established who signed \
                 that build, so it will not run it. Choose Latest, or download the build again."
            ),
        }
    }
}

/// The outcome of [`resolve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    Entry(String),
    Refused(Refusal),
}

/// The newest entry a launch may run: complete, with a recorded signer. Ordered by [`compare`],
/// not by the caller's order.
pub fn latest(entries: &[Entry]) -> Option<&Entry> {
    entries.iter().filter(|e| e.launchable()).max_by(|a, b| compare(&a.version, &b.version))
}

/// What a profile's choice comes to, given the store.
///
/// A pin refuses and never falls back to Latest: that would silently run the build the user
/// pinned away from (ADR-033).
pub fn resolve(choice: Choice<'_>, entries: &[Entry]) -> Resolved {
    match choice {
        Choice::Latest => match latest(entries) {
            Some(entry) => Resolved::Entry(entry.version.clone()),
            None if entries.is_empty() => Resolved::Refused(Refusal::Empty),
            None => Resolved::Refused(Refusal::NothingUsable {
                incomplete: entries.iter().filter(|e| !e.complete).map(|e| e.version.clone()).collect(),
                unsigned: entries
                    .iter()
                    .filter(|e| e.complete && e.signer.is_none())
                    .map(|e| e.version.clone())
                    .collect(),
            }),
        },
        Choice::Pinned(version) => match entries.iter().find(|e| e.version == version) {
            None => Resolved::Refused(Refusal::Missing(version.to_string())),
            Some(e) if !e.complete => Resolved::Refused(Refusal::Incomplete(version.to_string())),
            Some(e) if e.signer.is_none() => Resolved::Refused(Refusal::Unsigned(version.to_string())),
            Some(e) => Resolved::Entry(e.version.clone()),
        },
    }
}

/// Which builds a garbage collection removes.
///
/// Kept: the newest entry, the newest launchable one ([`latest`]), every pinned one, every one in
/// use, and the `spare` newest of the rest. A pinned build does not count against `spare`, or two
/// pins would evict the build before the newest. Returns only names that are versions and are in
/// `entries`, so nothing it returns can be a path outside the store.
pub fn gc_plan(entries: &[Entry], pins: &[String], in_use: &[String], spare: usize) -> Vec<String> {
    let mut by_age: Vec<&Entry> = entries.iter().filter(|e| is_valid_version(&e.version)).collect();
    by_age.sort_by(|a, b| compare(&b.version, &a.version));
    let newest = by_age.first().map(|e| e.version.clone());
    let runnable = latest(entries).map(|e| e.version.clone());
    let mut spared = 0usize;
    let mut doomed = Vec::new();
    for entry in by_age {
        let v = &entry.version;
        if Some(v) == newest.as_ref() || Some(v) == runnable.as_ref() || pins.contains(v) || in_use.contains(v) {
            continue;
        }
        if spared < spare {
            spared += 1;
            continue;
        }
        doomed.push(v.clone());
    }
    doomed
}

/// What the slot at `lib/<abi>` was before this release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slot {
    Absent,
    /// A link into the store: the build it names is an entry already.
    LinkIntoStore,
    /// A real directory holding an engine, which no entry corresponds to.
    Directory,
}

/// What the first launch after the upgrade finds on disk.
#[derive(Debug, Clone)]
pub struct Legacy {
    pub store_has_complete_entry: bool,
    pub slot: Slot,
    /// The archive the slot's `.from` stamp names, if it is still there.
    pub slot_archive: Option<PathBuf>,
    /// The archive named by the `.from` stamp of the newest entry the store holds without its
    /// archives, if it is still there, else Sober's when such an entry exists.
    ///
    /// 0.24.1's Flatpak could not hard link from Sober's read-only mount (`EXDEV`), so it kept an
    /// entry with the engine and no `base.apk`. `relocate` moves that entry and leaves the slot
    /// link dangling, so nothing else in the plan names the missing archives.
    pub orphan_archive: Option<PathBuf>,
    /// `build/<abi>/base.apk`, which only a build Cordial installed has.
    pub managed_apk: Option<PathBuf>,
    pub sober_apk: Option<PathBuf>,
    /// The APK chosen in Settings, which was a launch source before.
    pub settings_apk: Option<PathBuf>,
}

/// One thing the migration does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Verify these archives, copy them into the store and file them.
    File { apk: PathBuf, source: Source },
    /// The same for a file the user chose, and every profile with no pin is
    /// pinned to the result: somebody who chose a file meant that file, and
    /// Latest would otherwise move them off it.
    ImportChosen { apk: PathBuf },
}

/// What the migration does, in order. `CORDIAL_APK` is a per-run override and is never read as a
/// build.
///
/// Sober's directory alone is no reason to file anything, so nothing re-imports silently: a
/// machine with Sober and no slot gets the first-run screen. Sober's build is filed only when the
/// old launch was running it, which always left a real directory at `lib/<abi>`, and then only
/// after the archive the slot's stamp names. A Settings APK is imported even over a non-empty
/// store, because it outranked every other legacy source and the user chose it.
pub fn migration_plan(legacy: &Legacy) -> Vec<Step> {
    if let Some(apk) = &legacy.settings_apk {
        return vec![Step::ImportChosen { apk: apk.clone() }];
    }
    if legacy.store_has_complete_entry {
        return Vec::new();
    }
    let candidate = match legacy.slot {
        Slot::Directory => legacy.slot_archive.as_ref().or(legacy.managed_apk.as_ref()).or(legacy.sober_apk.as_ref()),
        // No slot: only a build Cordial installed itself, or an entry the old Flatpak kept without
        // its archives, shows what the old launch ran. Sober's directory alone does not.
        _ => legacy.managed_apk.as_ref().or(legacy.orphan_archive.as_ref()),
    };
    match candidate {
        Some(apk) => {
            let source = match Source::for_path(apk) {
                Source::Sober => Source::Sober,
                _ => Source::Legacy,
            };
            vec![Step::File { apk: apk.clone(), source }]
        }
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests;
