//! Unpacking a plugin, on the assumption that it is hostile. A distribution archive is a
//! `.tar.zst` of the plugin directory's contents; tar because zip's Unix mode bits differ between
//! producers ([ADR-014](../../../docs/adr/ADR-014-plugin-registry-and-unpacking.md)).
//!
//! Every rule refuses by name rather than skipping the entry. Only regular files and directories
//! are allowed: every symlink and hard link is refused even if it looks like it stays inside,
//! because `a -> .` then `a/b` escapes in two entries and telling safe links apart means
//! simulating the filesystem, and device nodes and FIFOs are refused too. A pax global header,
//! which `git archive` writes, names no file and is passed over. A path has no `..`, is
//! not absolute and lands inside the destination once normalised. Setuid and setgid are refused,
//! not stripped, and files are written `0644` and directories `0755` whatever the archive asked,
//! since Cordial executes nothing out of a plugin directory. Entry count and total uncompressed
//! size are capped, because zstd turns gigabytes of zeroes into a few hundred bytes.
//!
//! The content hash is checked **before anything is decompressed**, so a tampered download never
//! reaches the tar parser. Extraction goes into a dot-prefixed staging directory that
//! `manifest::discover` ignores, renamed into place only once the whole archive is read and its
//! manifest matches the index entry.

use crate::manifest;
use crate::registry::{ContentHash, Entry};
use std::fmt;
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// How much an archive may be, whatever it says about itself.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_entries: usize,
    pub max_total_bytes: u64,
}

impl Default for Limits {
    /// Far above anything a plugin has needed and far below what fills a disk. An archive wanting
    /// more wants discussing, not a quietly raised constant.
    fn default() -> Self {
        Limits { max_entries: 4096, max_total_bytes: 64 * 1024 * 1024 }
    }
}

/// Why an archive was not unpacked, always by name: skipping an entry would leave a plugin subtly
/// unlike what was published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    HashMismatch { expected: String, actual: String },
    AbsolutePath(String),
    ParentTraversal(String),
    EscapesRoot(String),
    EmptyPath,
    Symlink(String),
    HardLink(String),
    DeviceNode(String),
    Fifo(String),
    UnsupportedEntry(String),
    SetuidBit { path: String, mode: u32 },
    TooManyEntries { limit: usize },
    TooLarge { limit: u64 },
    NoManifest,
    ManifestMismatch(String),
    Malformed(String),
    Io(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::HashMismatch { expected, actual } => {
                write!(f, "the download hashes to {actual}, and the index says {expected}")
            }
            Refusal::AbsolutePath(p) => write!(f, "{p:?} is an absolute path"),
            Refusal::ParentTraversal(p) => write!(f, "{p:?} contains \"..\""),
            Refusal::EscapesRoot(p) => write!(f, "{p:?} lands outside the plugin directory"),
            Refusal::EmptyPath => f.write_str("an entry has no path"),
            Refusal::Symlink(p) => write!(f, "{p:?} is a symlink, and no plugin archive may hold one"),
            Refusal::HardLink(p) => write!(f, "{p:?} is a hard link, and no plugin archive may hold one"),
            Refusal::DeviceNode(p) => write!(f, "{p:?} is a device node"),
            Refusal::Fifo(p) => write!(f, "{p:?} is a FIFO"),
            Refusal::UnsupportedEntry(p) => write!(f, "{p:?} is neither a file nor a directory"),
            Refusal::SetuidBit { path, mode } => {
                write!(f, "{path:?} carries mode {mode:o}, which is setuid or setgid")
            }
            Refusal::TooManyEntries { limit } => write!(f, "the archive holds more than {limit} entries"),
            Refusal::TooLarge { limit } => {
                write!(f, "the archive unpacks to more than {limit} bytes")
            }
            Refusal::NoManifest => f.write_str("the archive has no plugin.json at its root"),
            Refusal::ManifestMismatch(what) => {
                write!(f, "the archive does not match what the index published: {what}")
            }
            Refusal::Malformed(what) => write!(f, "the archive is not readable: {what}"),
            Refusal::Io(what) => write!(f, "{what}"),
        }
    }
}

fn io_err(e: io::Error) -> Refusal {
    Refusal::Io(e.to_string())
}

/// Verify `archive` against `entry` and install it under `root`, returning the installed
/// directory. Nothing here fetches: downloading is Cordial's to do (ADR-007), and it keeps every
/// refusal testable without a network.
pub fn install(archive: &[u8], entry: &Entry, root: &Path) -> Result<PathBuf, Refusal> {
    install_with(archive, entry, root, Limits::default())
}

pub fn install_with(archive: &[u8], entry: &Entry, root: &Path, limits: Limits) -> Result<PathBuf, Refusal> {
    // Before anything is decompressed: "never written" is a much stronger statement than
    // "deleted again".
    let actual = ContentHash::of(archive);
    if actual != entry.hash {
        return Err(Refusal::HashMismatch { expected: entry.hash.to_string(), actual: actual.to_string() });
    }

    let staging = staging_path(root, &entry.id);
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(io_err)?;

    let result = (|| {
        extract_into(archive, &staging, limits)?;
        check_manifest(&staging, entry)?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }

    let target = root.join(&entry.id);
    match swap_into_place(&staging, &target) {
        Ok(()) => Ok(target),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            Err(e)
        }
    }
}

/// Unpack an archive the user supplied directly, with no index entry to check it against.
///
/// Only the hash check is absent; everything [`extract_into`] enforces applies. Returns the
/// manifest so a caller can show what the plugin requests before granting anything: nothing is
/// written to `plugin-grants.json` (ADR-003's default deny).
pub fn install_local(archive: &[u8], root: &Path) -> Result<(manifest::Plugin, PathBuf), Refusal> {
    install_local_with(archive, root, Limits::default())
}

pub fn install_local_with(archive: &[u8], root: &Path, limits: Limits) -> Result<(manifest::Plugin, PathBuf), Refusal> {
    // A nonce, because the id is unknown until the manifest has been read from disk.
    // `swap_into_place` reaches the id-named directory only once the manifest is good.
    let staging = staging_path(root, "local-install");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(io_err)?;

    let result = (|| {
        extract_into(archive, &staging, limits)?;
        read_manifest(&staging)
    })();
    let plugin = match result {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };

    let target = root.join(&plugin.manifest.id);
    match swap_into_place(&staging, &target) {
        Ok(()) => {
            // Re-read at its final location, because `Plugin::entry_path` is relative to the
            // directory and the caller must not get the staging one.
            let plugin = read_manifest(&target).inspect_err(|_| {
                let _ = std::fs::remove_dir_all(&target);
            })?;
            Ok((plugin, target))
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            Err(e)
        }
    }
}

/// Remove an installed plugin's directory, and nothing else.
///
/// Grants, enablement and the plugin's settings live in profiles and are left, deliberately
/// (ADR-013): reinstalling the same id finds them waiting.
pub fn uninstall(root: &Path, id: &str) -> Result<(), String> {
    if !manifest::is_valid_id(id) {
        return Err(format!("{id:?} is not a usable plugin id"));
    }
    let target = root.join(id);
    // `is_valid_id` already stops `root.join(id)` escaping. `is_dir` also refuses a bare file or
    // a symlink standing in for a plugin.
    if !target.is_dir() {
        // Already gone is not a failure: a settings UI offering "remove" on
        // a plugin that raced its own removal should not have to distinguish
        // that from success.
        return Ok(());
    }
    std::fs::remove_dir_all(&target).map_err(|e| format!("{}: {e}", target.display()))
}

/// Where a half-built install lives until it is whole.
///
/// The leading dot matters: a killed process removes nothing, leaving a real `plugin.json` beside
/// a truncated entry module, and `discover` skips dot names. `is_valid_id` forbids a dot, so it
/// cannot collide with a plugin's directory.
fn staging_path(root: &Path, id: &str) -> PathBuf {
    root.join(format!(".{}-{}", id, nonce()))
}

/// Replace `target` with `staged`, keeping the old copy aside until the new one is in place so a
/// failed rename has something to put back.
fn swap_into_place(staged: &Path, target: &Path) -> Result<(), Refusal> {
    if !target.exists() {
        return std::fs::rename(staged, target).map_err(io_err);
    }
    let displaced = target.with_file_name(format!(
        ".{}-replaced-{}",
        target.file_name().and_then(|n| n.to_str()).unwrap_or("plugin"),
        nonce()
    ));
    std::fs::rename(target, &displaced).map_err(io_err)?;
    match std::fs::rename(staged, target) {
        Ok(()) => {
            let _ = std::fs::remove_dir_all(&displaced);
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::rename(&displaced, target);
            Err(io_err(e))
        }
    }
}

/// Enough to keep two installs running at once out of each other's way. Not a
/// security property: the staging directory is inside a root the user owns, and
/// the name only has to be unlikely to collide.
fn nonce() -> String {
    let pid = std::process::id();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{pid}-{now}")
}

/// Read and parse the `plugin.json` an extraction produced, with no index entry to hold it to.
///
/// Split out of [`check_manifest`] for [`install_local`], which has no [`Entry`].
fn read_manifest(dir: &Path) -> Result<manifest::Plugin, Refusal> {
    let path = dir.join("plugin.json");
    let text = std::fs::read_to_string(&path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => Refusal::NoManifest,
        _ => Refusal::Malformed(format!("plugin.json cannot be read: {e}")),
    })?;
    manifest::parse(&text, dir).map_err(Refusal::ManifestMismatch)
}

/// What the archive says it is has to be what the index said. The index's capabilities and
/// dependencies are what the user was shown, and an entry approved for `log` must not unpack a
/// manifest requesting `assets.override`.
fn check_manifest(dir: &Path, entry: &Entry) -> Result<(), Refusal> {
    let plugin = read_manifest(dir)?;
    if plugin.manifest.id != entry.id {
        return Err(Refusal::ManifestMismatch(format!(
            "it calls itself {:?}, published as {:?}",
            plugin.manifest.id, entry.id
        )));
    }
    match &plugin.version {
        Some(v) if v == &entry.version => {}
        Some(v) => {
            return Err(Refusal::ManifestMismatch(format!(
                "it calls itself version {v}, published as {}",
                entry.version
            )))
        }
        None => return Err(Refusal::ManifestMismatch("it declares no version, and a published plugin must".into())),
    }
    if plugin.requested != entry.capabilities {
        return Err(Refusal::ManifestMismatch(format!(
            "it requests {:?}, published as requesting {:?}",
            plugin.requested.iter().map(|c| c.name()).collect::<Vec<_>>(),
            entry.capabilities.iter().map(|c| c.name()).collect::<Vec<_>>()
        )));
    }
    if plugin.dependencies != entry.dependencies {
        return Err(Refusal::ManifestMismatch(format!(
            "it depends on {:?}, published as depending on {:?}",
            plugin.dependencies.iter().map(|d| d.to_string()).collect::<Vec<_>>(),
            entry.dependencies.iter().map(|d| d.to_string()).collect::<Vec<_>>()
        )));
    }
    Ok(())
}

/// Decompress and unpack `archive` into `dest`, which must exist and should be empty. Separate
/// from [`install`] so refusals can be tested without an index entry.
pub fn extract_into(archive_bytes: &[u8], dest: &Path, limits: Limits) -> Result<(), Refusal> {
    let decoder = zstd::stream::read::Decoder::new(io::Cursor::new(archive_bytes)).map_err(io_err)?;
    // A second cap on what actually leaves the decompressor. The per-entry budget trusts what each
    // header declares, so lying headers run into this one.
    let mut capped = Capped::new(decoder, limits.max_total_bytes.saturating_add(SLACK));
    let mut archive = tar::Archive::new(&mut capped);

    // Decided before a byte is written, from its own pass over the archive.
    let prefix = wrapper_dir(archive_bytes, limits);

    let mut count = 0usize;
    let mut written = 0u64;
    let entries = archive.entries().map_err(|e| Refusal::Malformed(e.to_string()))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| Refusal::Malformed(e.to_string()))?;

        count += 1;
        if count > limits.max_entries {
            return Err(Refusal::TooManyEntries { limit: limits.max_entries });
        }

        let header = entry.header().clone();
        let declared = entry.path().map_err(|e| Refusal::Malformed(e.to_string()))?.into_owned();
        let shown = declared.display().to_string();

        let kind = header.entry_type();
        if kind.is_symlink() {
            return Err(Refusal::Symlink(shown));
        }
        if kind.is_hard_link() {
            return Err(Refusal::HardLink(shown));
        }
        if kind.is_fifo() {
            return Err(Refusal::Fifo(shown));
        }
        if kind.is_character_special() || kind.is_block_special() {
            return Err(Refusal::DeviceNode(shown));
        }
        // Holds the commit id when `git archive` made the tar. The `tar` crate applies nothing
        // from it to later entries, so passing it over changes none of the checks below.
        if kind.is_pax_global_extensions() {
            continue;
        }
        if !kind.is_file() && !kind.is_dir() {
            return Err(Refusal::UnsupportedEntry(shown));
        }

        let mode = header.mode().map_err(|e| Refusal::Malformed(e.to_string()))?;
        if mode & 0o6000 != 0 {
            return Err(Refusal::SetuidBit { path: shown, mode });
        }

        // `tar -C dir .`, which `plugins/README.md` gives for packaging, writes `./` first: the
        // archive's root, which is `dest`. Only a directory; a file with no path is malformed.
        if is_archive_root(kind, &declared) {
            continue;
        }
        let relative = safe_relative(&declared)?;
        // Applied after sanitising, never before: the traversal, absolute-path
        // and escape checks all run against what the archive actually declared,
        // and stripping only removes a component that survived them.
        let Some(relative) = strip_prefix(&relative, prefix.as_deref()) else {
            // The prefix directory's own entry. Nothing left to write.
            continue;
        };
        let out = dest.join(&relative);
        // Redundant given `safe_relative`, and kept for whoever decides a cancelling `..` is
        // harmless. `within` is unit-tested directly for the same reason.
        if !within(dest, &out) {
            return Err(Refusal::EscapesRoot(shown));
        }

        if kind.is_dir() {
            std::fs::create_dir_all(&out).map_err(io_err)?;
            std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o755)).map_err(io_err)?;
            continue;
        }

        let size = header.size().map_err(|e| Refusal::Malformed(e.to_string()))?;
        if written.saturating_add(size) > limits.max_total_bytes {
            return Err(Refusal::TooLarge { limit: limits.max_total_bytes });
        }

        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(io_err)?;
        }
        // `create_new`: the staging directory starts empty, so a second entry for one path is
        // refused rather than replacing a checked file.
        let mut file =
            std::fs::OpenOptions::new().write(true).create_new(true).mode(0o644).open(&out).map_err(io_err)?;
        let copied = copy_capped(&mut entry, &mut file, limits.max_total_bytes - written)?;
        written += copied;
    }

    if capped.tripped {
        return Err(Refusal::TooLarge { limit: limits.max_total_bytes });
    }
    Ok(())
}

/// Room for tar's headers and padding on top of the payload budget. A generous backstop; the
/// per-entry budget gives the precise answer.
const SLACK: u64 = 8 * 1024 * 1024;

/// The single directory every entry sits inside, when stripping it is all that stands between
/// this archive and a valid plugin, as with `tar` of a folder or a GitHub tag tarball.
///
/// Narrow, so no archive that installs without it behaves differently: no `plugin.json` at the
/// root, every entry sharing one first component (so nothing is merged), and `plugin.json` at the
/// root after stripping. Otherwise `None` and the caller refuses.
fn wrapper_dir(archive_bytes: &[u8], limits: Limits) -> Option<PathBuf> {
    let decoder = zstd::stream::read::Decoder::new(io::Cursor::new(archive_bytes)).ok()?;
    let mut capped = Capped::new(decoder, limits.max_total_bytes.saturating_add(SLACK));
    let mut archive = tar::Archive::new(&mut capped);

    let mut first: Option<PathBuf> = None;
    let mut inner_manifest = false;
    let mut count = 0usize;

    for entry in archive.entries().ok()? {
        let entry = entry.ok()?;
        count += 1;
        if count > limits.max_entries {
            return None;
        }
        let path = entry.path().ok()?;
        // What the extraction passes over is not a top-level name.
        let kind = entry.header().entry_type();
        if kind.is_pax_global_extensions() || is_archive_root(kind, &path) {
            continue;
        }
        // Sanitised here too. A path this rejects is one the extraction is
        // about to refuse anyway, and it must not influence the prefix.
        let relative = safe_relative(&path).ok()?;

        if relative == Path::new("plugin.json") {
            return None; // Already a valid root. Nothing to strip.
        }

        let mut components = relative.components();
        let head = PathBuf::from(components.next()?.as_os_str());
        match &first {
            None => first = Some(head),
            Some(seen) if *seen == head => {}
            Some(_) => return None, // More than one top-level name.
        }
        if components.as_path() == Path::new("plugin.json") {
            inner_manifest = true;
        }
    }

    inner_manifest.then_some(first?)
}

/// `relative` with `prefix` removed, or `None` if nothing would be left.
fn strip_prefix(relative: &Path, prefix: Option<&Path>) -> Option<PathBuf> {
    let Some(prefix) = prefix else { return Some(relative.to_path_buf()) };
    let stripped = relative.strip_prefix(prefix).unwrap_or(relative);
    (!stripped.as_os_str().is_empty()).then(|| stripped.to_path_buf())
}

/// Whether an entry is the archive's own root, `./`, which both passes over it skip.
fn is_archive_root(kind: tar::EntryType, path: &Path) -> bool {
    kind.is_dir() && path.components().all(|c| matches!(c, Component::CurDir))
}

/// The relative path an entry may be written to, or why it may not.
fn safe_relative(path: &Path) -> Result<PathBuf, Refusal> {
    let shown = path.display().to_string();
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Normal(part) => out.push(part),
            // `./plugin.json` is what several tars emit for an ordinary file
            // and means nothing; dropping it is not a normalisation with
            // consequences.
            Component::CurDir => {}
            Component::ParentDir => return Err(Refusal::ParentTraversal(shown)),
            Component::RootDir | Component::Prefix(_) => return Err(Refusal::AbsolutePath(shown)),
        }
    }
    if out.as_os_str().is_empty() {
        return Err(Refusal::EmptyPath);
    }
    Ok(out)
}

/// Whether `path` is inside `root`, lexically: `canonicalize` cannot answer for files that do not
/// exist yet, and would follow a symlink.
fn within(root: &Path, path: &Path) -> bool {
    let mut normalised = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                if !normalised.pop() {
                    return false;
                }
            }
            Component::CurDir => {}
            other => normalised.push(other),
        }
    }
    normalised.starts_with(root)
}

/// Copy at most `budget` bytes, refusing rather than truncating. The declared size was already
/// checked, so this fires only when the header lied, and truncating would install something that
/// was not published.
fn copy_capped(from: &mut impl Read, to: &mut impl Write, budget: u64) -> Result<u64, Refusal> {
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = from.read(&mut buf).map_err(io_err)?;
        if n == 0 {
            return Ok(total);
        }
        total += n as u64;
        if total > budget {
            return Err(Refusal::TooLarge { limit: budget });
        }
        to.write_all(&buf[..n]).map_err(io_err)?;
    }
}

/// A reader that stops at a byte count and records that it did, in a flag because the tar parser
/// may turn an error into "unexpected end of archive", reporting a zstd bomb as a corrupt file.
struct Capped<R> {
    inner: R,
    left: u64,
    tripped: bool,
}

impl<R: Read> Capped<R> {
    fn new(inner: R, limit: u64) -> Self {
        Capped { inner, left: limit, tripped: false }
    }
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            self.tripped = true;
            return Ok(0);
        }
        let want = buf.len().min(self.left as usize);
        let n = self.inner.read(&mut buf[..want])?;
        self.left -= n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests;
