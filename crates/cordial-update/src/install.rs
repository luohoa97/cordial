//! Filing a Roblox build into the store, and where the old layout's pieces are.
//!
//! A launch gets its build only from the store, and every route in files with
//! [`file_into_store`]
//! ([ADR-054](../../../docs/adr/ADR-054-cordial-owns-its-roblox-builds.md)). The old layout's
//! paths remain because the migration reads them.
//!
//! A split build's engine is in `split_config.x86_64.apk`, so both archives are kept, and
//! filing refuses if neither holds [`apk::LIBRARY_IN_APK`].
//!
//! Nothing enters the store until whole: it is gathered in a hidden directory, checked against
//! ADR-014's refusals and renamed to the version, so an interrupted download costs nothing.

use crate::apk;
use crate::cache;
use crate::engine;
use crate::store;
use std::fmt;
use std::path::{Path, PathBuf};

/// The archive the assets come out of.
pub const BASE_APK: &str = "base.apk";

/// The archive with the engine on a split build. **Underscore, not hyphen:** Play writes
/// `split_config.arm64_v8a.apk` while the directory inside is `lib/arm64-v8a/`.
#[cfg(target_arch = "x86_64")]
pub const SPLIT_APK: &str = "split_config.x86_64.apk";
#[cfg(target_arch = "aarch64")]
pub const SPLIT_APK: &str = "split_config.arm64_v8a.apk";

/// Where the store is, and what a garbage collection must keep. Owned, because callers move it
/// to a worker thread. `protect` is the caller's job: pins live in the profiles, which this
/// crate does not read.
#[derive(Debug, Clone)]
pub struct Store {
    /// `$XDG_DATA_HOME/cordial/builds` in production.
    pub root: PathBuf,
    /// Versions no collection may take, whatever their age. Asked when the
    /// collection runs, not before the download, or a build pinned while one
    /// runs is deleted at its end.
    pub protect: fn() -> Vec<String>,
}

impl Store {
    /// The real store, holding what `protect` answers safe from a collection.
    pub fn live(protect: fn() -> Vec<String>) -> Self {
        Store { root: crate::store::root(), protect }
    }
}

/// `$XDG_CACHE_HOME/cordial`, or `~/.cache/cordial`.
pub fn cache_root() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cordial")
}

/// The directory the old layout installed a download into:
/// `~/.cache/cordial/build/<abi>`. Legacy: see [`managed_base`].
pub fn build_dir() -> PathBuf {
    cache_root().join("build").join(crate::apk::HOST_ABI)
}

/// The old single slot, `~/.cache/cordial/lib/<abi>`: a link to the newest entry for `just
/// client` and `--lib-dir`, or the `CORDIAL_APK` override's engine. A launch from the store does
/// not read it. `cordial-shell`'s `install::engine_cache` and `justfile` compute the same path.
pub fn engine_dir() -> PathBuf {
    cache_root().join("lib").join(crate::apk::HOST_ABI)
}

/// The managed `base.apk` of the pre-ADR-054 layout (`build/<abi>/`), if there is one. Read by
/// the migration only; nothing writes there now.
pub fn managed_base() -> Option<PathBuf> {
    managed_base_in(&build_dir())
}

pub fn managed_base_in(dir: &Path) -> Option<PathBuf> {
    let base = dir.join(BASE_APK);
    base.is_file().then_some(base)
}

/// Why filing a build did not finish. Every one of these leaves the store as
/// it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failed {
    /// Something arrived and was not an archive Cordial will unpack.
    Archive(apk::Refusal),
    /// The download succeeded and the engine is not in any of it. The one that
    /// catches the two-APK trap.
    NoEngine {
        fetched: Vec<String>,
    },
    Io {
        path: String,
        why: String,
    },
    /// The store already keeps this version and its engine is not these bytes. Refused rather
    /// than replacing the kept one or silently keeping it over the one just verified (ADR-054).
    Conflict {
        version: String,
    },
    /// The caller asked to stop. Only possible before the entry is renamed into place: after that,
    /// stopping would leave half an entry.
    Cancelled,
}

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failed::Archive(r) => write!(f, "{r}"),
            Failed::NoEngine { fetched } => write!(
                f,
                "None of the downloaded files contains the Roblox engine ({}). \
                 It lives in {SPLIT_APK}, not {BASE_APK}.",
                fetched.join(", ")
            ),
            Failed::Conflict { version } => write!(
                f,
                "Cordial already keeps Roblox {version}, and the engine in this download is not \
                 the same bytes. It will not keep two different engines under one version. If \
                 you want to replace the kept one, remove it in Settings first."
            ),
            Failed::Io { path, why } => write!(f, "{path}: {why}"),
            Failed::Cancelled => write!(f, "the install was stopped before anything was replaced"),
        }
    }
}

impl std::error::Error for Failed {}

impl From<apk::Refusal> for Failed {
    fn from(r: apk::Refusal) -> Self {
        Failed::Archive(r)
    }
}

/// File a build in the store without making it the build in use; nothing is written outside
/// `root`. **`fetched` must already have passed the signature check.** An archive already under
/// `root` is moved, anything else copied, because it is somebody else's file.
///
/// Returns the version read out of the engine, which is the store's key.
pub fn file_into_store(
    fetched: &[(&'static str, PathBuf)],
    root: &Path,
    filing: &store::Filing,
    cancel: &crate::provider::Cancel,
) -> Result<String, Failed> {
    for (_, path) in fetched {
        apk::inspect(path, apk::Limits::default())?;
    }
    let mut carrier = None;
    for (_, path) in fetched {
        if apk::holds(path, apk::LIBRARY_IN_APK)? {
            carrier = Some(path.clone());
            break;
        }
    }
    let Some(carrier) = carrier else {
        return Err(Failed::NoEngine { fetched: fetched.iter().map(|(n, _)| n.to_string()).collect() });
    };
    if cancel.stopped() {
        return Err(Failed::Cancelled);
    }

    let io = |path: &Path, e: std::io::Error| Failed::Io { path: path.display().to_string(), why: e.to_string() };
    let land = |from: &Path, to: &Path| -> Result<(), Failed> {
        if from.starts_with(root) {
            std::fs::rename(from, to).map_err(|e| io(to, e))
        } else {
            std::fs::copy(from, to).map(|_| ()).map_err(|e| io(to, e))
        }
    };

    let gathering = root.join(format!(".filing.{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&gathering);
    std::fs::create_dir_all(&gathering).map_err(|e| io(&gathering, e))?;

    let result = (|| -> Result<String, Failed> {
        let engine = apk::extract(&carrier, apk::LIBRARY_IN_APK, &gathering)?;
        let version = engine::version_of(&engine).filter(|v| store::is_valid_version(v)).ok_or_else(|| Failed::Io {
            path: engine.display().to_string(),
            why: "the engine carries no version Cordial can read, so it cannot be kept under one".into(),
        })?;
        if cancel.stopped() {
            return Err(Failed::Cancelled);
        }
        let incoming = store::hash_file(&engine).map_err(|e| io(&engine, e))?;

        // Held from here so that both branches below are covered
        // ([ADR-037](../../../docs/adr/ADR-037-one-lock-and-a-content-hash-for-the-build-store.md)).
        let _lock = store::lock(root).map_err(|e| io(root, e))?;

        // The engine's bytes decide which entry this is, then the version: identical bytes are
        // this build whatever it is called, and different bytes under an existing version name are
        // refused (ADR-054).
        let entry = match store::find_by_content_hash(root, &incoming) {
            Some(kept) => kept.dir,
            None => store::entry_dir_in(root, &version).expect("checked by is_valid_version above"),
        };
        let version = entry.file_name().and_then(|n| n.to_str()).unwrap_or(&version).to_string();

        if entry.join(engine::LIBRARY).is_file() {
            if store::ensure_content_hash(&entry).as_ref() != Some(&incoming) {
                return Err(Failed::Conflict { version });
            }
            // The recorded hash does not show later damage, so hash the file. Renamed over, so
            // a running client keeps the old one.
            let library = entry.join(engine::LIBRARY);
            if store::hash_file(&library).ok().as_ref() != Some(&incoming) {
                std::fs::rename(&engine, &library).map_err(|e| io(&library, e))?;
            }
            // A vouched-for `base.apk` is kept, never re-vouched with another file's signature;
            // only missing archives are added. With nothing vouching, the archives just checked
            // replace what is there, records and all.
            if store::signer_of(&entry).is_some() {
                for (name, path) in fetched {
                    let target = entry.join(name);
                    if !target.exists() {
                        land(path, &target)?;
                    }
                }
                let _ = store::record_source(&entry, filing.source);
                return Ok(version);
            }
            // Every copy is made before the first rename, so a full disk leaves
            // the entry as it was.
            for (name, path) in fetched {
                land(path, &gathering.join(name))?;
            }
            for (name, _) in fetched {
                let target = entry.join(name);
                std::fs::rename(gathering.join(name), &target).map_err(|e| io(&target, e))?;
            }
            // The other half of an older download is not half of this one.
            for name in [BASE_APK, SPLIT_APK] {
                if !fetched.iter().any(|(n, _)| *n == name) {
                    let _ = std::fs::remove_file(entry.join(name));
                }
            }
            store::write_records(&entry, filing).map_err(|e| io(&entry, e))?;
            return Ok(version);
        }

        for (name, path) in fetched {
            land(path, &gathering.join(name))?;
        }
        cache::record_version(&gathering, &version).map_err(|e| io(&gathering, e))?;
        // Records go in with the entry, so no entry ever exists that a launch would call
        // unchecked. A rename keeps the size and mtime the record names.
        store::write_records(&gathering, filing).map_err(|e| io(&gathering, e))?;
        // A directory under the version's name with no engine in it is what a
        // killed install leaves, and `list_in` already ignores it; it is in
        // the way of the rename and holds nothing worth keeping.
        let _ = std::fs::remove_dir_all(&entry);
        std::fs::rename(&gathering, &entry).map_err(|e| io(&entry, e))?;
        store::ensure_content_hash(&entry);
        Ok(version)
    })();
    let _ = std::fs::remove_dir_all(&gathering);
    result
}

#[cfg(test)]
mod tests;
