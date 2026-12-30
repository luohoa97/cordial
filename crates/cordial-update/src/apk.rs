//! Getting something out of an APK, on the assumption that it is hostile.
//!
//! ADR-015 applies [ADR-014](../../../docs/adr/ADR-014-plugin-registry-and-unpacking.md)'s
//! extraction rules in full, so this is `cordial_plugins::unpack`'s list applied to a zip. Every
//! rule refuses by name rather than skipping the entry, which would leave a directory subtly
//! unlike what was published and nothing to debug from.
//!
//! An entry with no Unix mode is treated as a regular file, because many zip producers write none
//! and refusing those would refuse most APKs. A mode that says it is something else is refused.
//! Zip cannot express a hard link, so ADR-014's hard-link refusal has no counterpart here.
//!
//! For the phone build exactly one entry is taken, [`LIBRARY_IN_APK`], to a path Cordial chose.
//! The path refusals still run over the whole archive: that is how a hostile APK is noticed at
//! all.

use std::fmt;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

/// The Android ABI this build of Cordial can execute, spelled as an APK spells it.
///
/// The phone build's machine code is never translated (`docs/multiarch.md`), so this is fixed at
/// compile time. The VR mode's Quest build (ADR-053) is stored apart and never passes through it.
///
/// Note the two spellings: the directory in the APK is `lib/arm64-v8a/` with a hyphen, and Play's
/// split archive is `split_config.arm64_v8a.apk` with an underscore.
#[cfg(target_arch = "x86_64")]
pub const HOST_ABI: &str = "x86_64";
#[cfg(target_arch = "aarch64")]
pub const HOST_ABI: &str = "arm64-v8a";

/// The engine, and where it lives inside whichever APK carries it.
#[cfg(target_arch = "x86_64")]
pub const LIBRARY_IN_APK: &str = "lib/x86_64/libroblox.so";
#[cfg(target_arch = "aarch64")]
pub const LIBRARY_IN_APK: &str = "lib/arm64-v8a/libroblox.so";

// A host Roblox ships no build for cannot run at all, so fail at compile time rather than in
// `dlopen`. `docs/multiarch.md` has the table.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!(
    "Cordial executes Roblox's own Android build natively and never translates \
     machine code, so it can only be built for an architecture Roblox ships: \
     x86-64 or aarch64. See docs/multiarch.md."
);

/// How much an archive may be, whatever it says about itself.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_entries: usize,
    pub max_total_bytes: u64,
}

impl Default for Limits {
    /// Not ADR-014's numbers, which are for plugin archives. The build holds a few tens of
    /// thousands of entries and about 115 MB of engine; these are well above that.
    fn default() -> Self {
        Limits { max_entries: 200_000, max_total_bytes: 4 * 1024 * 1024 * 1024 }
    }
}

/// Why an archive was refused. Each of these is a name, not a skipped entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    NotAZip {
        path: String,
        why: String,
    },
    AbsolutePath(String),
    ParentTraversal(String),
    EscapesRoot(String),
    EmptyPath,
    Symlink(String),
    DeviceNode(String),
    Fifo(String),
    Socket(String),
    UnsupportedEntry {
        path: String,
        mode: u32,
    },
    SetuidBit {
        path: String,
        mode: u32,
    },
    TooManyEntries {
        limit: usize,
    },
    TooLarge {
        limit: u64,
    },
    /// The archive is well-formed and does not hold what was wanted.
    NoSuchEntry {
        path: String,
        wanted: String,
        entries: usize,
    },
    Io {
        path: String,
        why: String,
    },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::NotAZip { path, why } => write!(f, "{path} is not a readable zip: {why}"),
            Refusal::AbsolutePath(p) => write!(f, "{p:?} is an absolute path"),
            Refusal::ParentTraversal(p) => write!(f, "{p:?} contains \"..\""),
            Refusal::EscapesRoot(p) => write!(f, "{p:?} lands outside the directory it is being written to"),
            Refusal::EmptyPath => f.write_str("an entry has no path"),
            Refusal::Symlink(p) => write!(f, "{p:?} is a symlink, and no archive Cordial unpacks may hold one"),
            Refusal::DeviceNode(p) => write!(f, "{p:?} is a device node"),
            Refusal::Fifo(p) => write!(f, "{p:?} is a FIFO"),
            Refusal::Socket(p) => write!(f, "{p:?} is a socket"),
            Refusal::UnsupportedEntry { path, mode } => {
                write!(f, "{path:?} carries mode {mode:o}, which is neither a file nor a directory")
            }
            Refusal::SetuidBit { path, mode } => {
                write!(f, "{path:?} carries mode {mode:o}, which is setuid or setgid")
            }
            Refusal::TooManyEntries { limit } => write!(f, "the archive holds more than {limit} entries"),
            Refusal::TooLarge { limit } => write!(f, "the archive unpacks to more than {limit} bytes"),
            Refusal::NoSuchEntry { path, wanted, entries } => {
                write!(f, "{path} has no {wanted} ({entries} entries were checked)")
            }
            Refusal::Io { path, why } => write!(f, "{path}: {why}"),
        }
    }
}

impl std::error::Error for Refusal {}

/// What an archive turned out to hold, once every refusal had a chance to fire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub entries: usize,
    /// The sum of what the central directory declares, which is what the
    /// entry-size cap is applied to. What actually comes out of the
    /// decompressor is capped separately, in [`extract`].
    pub declared_bytes: u64,
}

/// Check `path` against every refusal, without writing anything.
pub fn inspect(path: &Path, limits: Limits) -> Result<Summary, Refusal> {
    let file =
        std::fs::File::open(path).map_err(|e| Refusal::Io { path: path.display().to_string(), why: e.to_string() })?;
    let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|e| Refusal::NotAZip { path: path.display().to_string(), why: e.to_string() })?;

    if archive.len() > limits.max_entries {
        return Err(Refusal::TooManyEntries { limit: limits.max_entries });
    }

    let mut declared = 0u64;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| Refusal::NotAZip { path: path.display().to_string(), why: format!("entry {i}: {e}") })?;
        let name = entry
            .name()
            .map_err(|e| Refusal::NotAZip { path: path.display().to_string(), why: format!("entry {i}: {e}") })?
            .into_owned();
        check_path(&name)?;
        check_mode(&name, full_mode(&entry))?;
        declared = declared.saturating_add(entry.size());
        if declared > limits.max_total_bytes {
            return Err(Refusal::TooLarge { limit: limits.max_total_bytes });
        }
    }
    Ok(Summary { entries: archive.len(), declared_bytes: declared })
}

/// Whether `apk` holds `wanted`, without taking anything out of it.
///
/// A split build's `base.apk` has no `lib/x86_64/libroblox.so` and a universal build's does, so
/// [`crate::install`] asks before swapping anything into place and refuses the wrong half.
/// [`inspect`] runs first.
pub fn holds(apk: &Path, wanted: &str) -> Result<bool, Refusal> {
    holds_with(apk, wanted, Limits::default())
}

pub fn holds_with(apk: &Path, wanted: &str, limits: Limits) -> Result<bool, Refusal> {
    inspect(apk, limits)?;
    let file =
        std::fs::File::open(apk).map_err(|e| Refusal::Io { path: apk.display().to_string(), why: e.to_string() })?;
    let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|e| Refusal::NotAZip { path: apk.display().to_string(), why: e.to_string() })?;
    let held = archive.by_name(wanted).is_ok();
    Ok(held)
}

/// Take one named entry out of `apk` and write it into `into`.
///
/// [`inspect`] runs first over the whole archive. The output is written to a `.partial` sibling
/// and renamed, because an interrupted write otherwise leaves a truncated engine that passes
/// `is_file` and gets loaded.
pub fn extract(apk: &Path, wanted: &str, into: &Path) -> Result<PathBuf, Refusal> {
    extract_with(apk, wanted, into, Limits::default())
}

pub fn extract_with(apk: &Path, wanted: &str, into: &Path, limits: Limits) -> Result<PathBuf, Refusal> {
    let summary = inspect(apk, limits)?;

    let file =
        std::fs::File::open(apk).map_err(|e| Refusal::Io { path: apk.display().to_string(), why: e.to_string() })?;
    let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|e| Refusal::NotAZip { path: apk.display().to_string(), why: e.to_string() })?;
    let mut entry = archive.by_name(wanted).map_err(|_| Refusal::NoSuchEntry {
        path: apk.display().to_string(),
        wanted: wanted.to_string(),
        entries: summary.entries,
    })?;

    // Checked again on the entry actually written: `by_name` is a second lookup, so the pass
    // above may have checked something else.
    let name = entry
        .name()
        .map_err(|e| Refusal::NotAZip { path: apk.display().to_string(), why: e.to_string() })?
        .into_owned();
    check_path(&name)?;
    check_mode(&name, full_mode(&entry))?;

    let leaf = Path::new(wanted).file_name().and_then(|n| n.to_str()).ok_or(Refusal::EmptyPath)?.to_string();
    std::fs::create_dir_all(into).map_err(|e| Refusal::Io { path: into.display().to_string(), why: e.to_string() })?;
    let partial = into.join(format!("{leaf}.partial"));
    let target = into.join(&leaf);

    // 0644 regardless of what the archive asked for, exactly as ADR-014 says.
    // Cordial `dlopen`s the engine; nothing ever executes it as a program, so
    // an executable bit could only be useful to something else.
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .open(&partial)
        .map_err(|e| Refusal::Io { path: partial.display().to_string(), why: e.to_string() })?;

    let copied = copy_capped(&mut entry, &mut out, limits.max_total_bytes);
    drop(out);
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }

    std::fs::rename(&partial, &target).map_err(|e| {
        let _ = std::fs::remove_file(&partial);
        Refusal::Io { path: target.display().to_string(), why: e.to_string() }
    })?;
    Ok(target)
}

/// A path with no `..`, not absolute, and inside its destination once normalised. The third is
/// redundant and kept for whoever decides a cancelling `..` is harmless.
fn check_path(name: &str) -> Result<(), Refusal> {
    if name.is_empty() {
        return Err(Refusal::EmptyPath);
    }
    // A backslash is a separator on the system that wrote the archive and an
    // ordinary character here, which is how `..\..\x` gets past a check written
    // in terms of components.
    let normalised = name.replace('\\', "/");
    let path = Path::new(&normalised);
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir => return Err(Refusal::ParentTraversal(name.to_string())),
            Component::RootDir | Component::Prefix(_) => return Err(Refusal::AbsolutePath(name.to_string())),
        }
    }
    if out.as_os_str().is_empty() {
        // `./` and `/` both normalise away to nothing, and a directory entry
        // named `/` is not a directory entry.
        return Err(Refusal::EmptyPath);
    }
    if !within(Path::new(""), &out) {
        return Err(Refusal::EscapesRoot(name.to_string()));
    }
    Ok(())
}

/// Whether `path` stays inside `root`, lexically: `canonicalize` cannot answer for files that do
/// not exist yet, and would follow a symlink.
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

const S_IFMT: u32 = 0o170_000;
const S_IFSOCK: u32 = 0o140_000;
const S_IFLNK: u32 = 0o120_000;
const S_IFREG: u32 = 0o100_000;
const S_IFBLK: u32 = 0o060_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFCHR: u32 = 0o020_000;
const S_IFIFO: u32 = 0o010_000;

/// The entry's Unix mode with its setuid and setgid bits. `zip` 9 clears both in `unix_mode`, which
/// would leave [`check_mode`] nothing to refuse.
fn full_mode<R: Read>(entry: &zip::read::ZipFile<'_, R>) -> Option<u32> {
    entry.unix_mode().map(|mode| mode | ((entry.external_attributes() >> 16) & 0o6000))
}

/// An entry is a regular file or a directory with no setuid or setgid bit; nothing else is
/// accepted. `None` (no Unix attributes) is a regular file, so a zip can only be checked for what
/// it claims.
fn check_mode(name: &str, mode: Option<u32>) -> Result<(), Refusal> {
    let Some(mode) = mode else { return Ok(()) };
    if mode & 0o6000 != 0 {
        return Err(Refusal::SetuidBit { path: name.to_string(), mode });
    }
    match mode & S_IFMT {
        S_IFLNK => Err(Refusal::Symlink(name.to_string())),
        S_IFBLK | S_IFCHR => Err(Refusal::DeviceNode(name.to_string())),
        S_IFIFO => Err(Refusal::Fifo(name.to_string())),
        S_IFSOCK => Err(Refusal::Socket(name.to_string())),
        S_IFREG | S_IFDIR => Ok(()),
        // Zero means the extension field held permission bits and no file type,
        // which several Android build tools produce. Anything else is a type
        // this does not know, and an unknown type is not a file.
        0 => Ok(()),
        _ => Err(Refusal::UnsupportedEntry { path: name.to_string(), mode }),
    }
}

/// Copy at most `budget` bytes, refusing rather than truncating. The declared size was already
/// checked, so this fires only when the header lied, and truncating would hand the loader an
/// engine quietly unlike the one in the archive.
fn copy_capped(from: &mut impl Read, to: &mut impl Write, budget: u64) -> Result<u64, Refusal> {
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        let n =
            from.read(&mut buf).map_err(|e| Refusal::Io { path: "the archive entry".into(), why: e.to_string() })?;
        if n == 0 {
            return Ok(total);
        }
        total += n as u64;
        if total > budget {
            return Err(Refusal::TooLarge { limit: budget });
        }
        to.write_all(&buf[..n]).map_err(|e| Refusal::Io { path: "the extracted file".into(), why: e.to_string() })?;
    }
}

#[cfg(test)]
mod tests;
