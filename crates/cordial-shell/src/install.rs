//! Where the Roblox build is, and how a launch gets it.
//!
//! A launch resolves to a store entry or the developer override, and to nothing
//! else
//! ([ADR-054](../../../docs/adr/ADR-054-cordial-owns-its-roblox-builds.md)):
//! `CORDIAL_APK` (extracted into the old single slot, never filed or updated),
//! else the profile's pin (that entry or a refusal), else the newest complete,
//! signature-recorded entry in the store. Sober's directory and a file chosen
//! in Settings are imports, copied into the store
//! (`cordial_update::provider::import`, [`crate::migration`]).
//!
//! Detection checks the filesystem at each launch; a remembered answer goes
//! stale when the user deletes the build. The override's extracted engine is
//! stamped with its APK ([`cordial_update::cache`], the same stamp `just
//! client` writes), or a new build would leave the old engine in place.

use cordial_shell::i18n::noop;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use cordial_update::store::{self, Choice, Entry, Refusal, Resolved};

/// The engine object. `--lib-dir` names the directory holding it.
pub const LIBRARY: &str = "libroblox.so";

/// Points this run at one APK without touching the saved settings or the
/// store. Set by `just dev --apk <path>`.
pub const APK_OVERRIDE: &str = "CORDIAL_APK";

/// Its path inside whichever APK carries it. From `cordial-update`, so that the
/// crate that extracts the engine and the one that looks for it cannot
/// disagree.
use cordial_update::apk::LIBRARY_IN_APK;

/// Legacy: the APK chosen in Settings. [`crate::migration`] reads it, files it in the
/// store, pins every unpinned profile to the result and clears this field. Nothing
/// else may use it, or it is a launch source again. An old `lib_dir` key in
/// `shell.json` is skipped by serde and dropped at the next save.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RobloxInstall {
    pub apk: Option<PathBuf>,
}

/// A build that has been found and checked: both of these exist right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    pub apk: PathBuf,
    pub lib_dir: PathBuf,
}

/// Why a launch cannot proceed, split by what the user can do about it.
#[derive(Debug)]
pub enum NotFound {
    /// Nothing in the store. The first-run screen is the answer, not an error
    /// dialog -- this is a state rather than a fault, and it has a one-press way
    /// out.
    NoBuild,
    /// Something is there and cannot be run, or the override named a file that
    /// is unusable. Carries something specific enough to act on.
    Unusable(String),
}

/// Sober's copy of the official Android build, for the import. Another
/// application's private directory, never written.
pub fn sober_apk() -> PathBuf {
    sober_apk_under(&std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir))
}

/// Split out from [`sober_apk`] so the path itself can be pinned by a test
/// without a test having to write to `HOME`, which is process-wide and would
/// interleave with every other test in this crate that reads it.
fn sober_apk_under(home: &Path) -> PathBuf {
    // Sober names this segment after the Android ABI, as
    // `cordial_update::apk::HOST_ABI` does. INFERRED for aarch64, not confirmed
    // against a Sober install on ARM; see `cordial_update::provider::import`.
    home.join(format!(
        ".var/app/org.vinegarhq.Sober/data/sober/packages/{}/com.roblox.client/base.apk",
        cordial_update::apk::HOST_ABI
    ))
}

/// Where the engine extracted for the override and for `just client` is kept,
/// the old single slot. Shared with `just dev` so neither re-extracts 115 MB. A
/// launch from the store does not read it.
pub fn engine_cache() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        // Must stay in step with `cordial_update::install::engine_dir`, which
        // is ABI-named for the same reason: two builds for two architectures
        // sharing one home directory must not share one engine cache.
        .join("cordial/lib")
        .join(cordial_update::apk::HOST_ABI)
}

/// The APK `CORDIAL_APK` names for this run, if it is set.
pub fn override_apk() -> Option<PathBuf> {
    std::env::var_os(APK_OVERRIDE).map(PathBuf::from)
}

/// Why updates are off, or `None` when they are on: with `CORDIAL_APK` set, a
/// downloaded build would not be used.
pub fn updates_blocked() -> Option<&'static str> {
    override_apk().map(|_| noop("CORDIAL_APK names the build for this run, so a download would not be used."))
}

/// The version a profile on Latest launches: the newest entry a launch may run.
/// `None` for an empty store, and while `CORDIAL_APK` overrides it, because the
/// store then says nothing about what runs.
pub fn installed_version() -> Option<String> {
    if override_apk().is_some() {
        return None;
    }
    store::latest(&store::list()).map(|e| e.version.clone())
}

/// The newest build in the store, while Latest passes over it because it is listed as not
/// working (ADR-106).
pub fn held_back_version() -> Option<String> {
    store::held_back(&store::list()).map(|e| e.version.clone())
}

/// What the interface says while an older build is kept for that reason.
pub fn held_back_line(here: &str, broken: &str) -> String {
    format!("Staying on Roblox {here}, because Roblox {broken} is known not to work with this version of Cordial.")
}

/// The entry a profile would launch, for the launcher to name. Nothing is
/// verified here: [`resolve`] does that, and may still refuse.
pub fn selected(profile_dir: Option<&Path>) -> Option<Entry> {
    let entries = store::list();
    let pinned = profile_dir.and_then(cordial_shell::profile::pinned_version);
    let found = match pinned {
        Some(v) => entries.iter().find(|e| e.version == v),
        // An entry nobody has checked yet is checked by the launch itself.
        None => store::latest(&entries).or(entries.first()),
    };
    found.cloned()
}

/// The profile's pin or Latest over a listing, as [`resolve`] decides it but
/// without verifying anything, for the reports that name the build.
pub fn chosen<'a>(entries: &'a [Entry], pinned: Option<&str>) -> Result<&'a Entry, Refusal> {
    match store::resolve(pinned.map_or(Choice::Latest, Choice::Pinned), entries) {
        Resolved::Entry(version) => Ok(entries.iter().find(|e| e.version == version).expect("resolved from this list")),
        Resolved::Refused(refusal) => Err(refusal),
    }
}

/// What a profile's choice comes to on this machine. `CORDIAL_APK` first, then
/// the profile's pin, else Latest. Every entry a launch may run has had its
/// signer checked ([`cordial_update::store::ensure_verified`]).
pub fn resolve(profile_dir: &Path) -> Result<Build, NotFound> {
    if let Some(apk) = override_apk() {
        return locate_override(&apk);
    }
    verify_store();
    let entries = store::list();
    let pinned = cordial_shell::profile::pinned_version(profile_dir);
    let choice = pinned.as_deref().map_or(Choice::Latest, Choice::Pinned);
    pick(&entries, choice, &cordial_update::apk_signature::pinned())
}

/// [`resolve`]'s decision over a given listing and trusted set, for tests. A
/// recorded signer must still be one this build trusts (the pinned set,
/// ADR-033): a pin to another is refused, naming the fingerprint, and Latest
/// passes over it.
fn pick(entries: &[Entry], choice: Choice<'_>, trusted: &[String]) -> Result<Build, NotFound> {
    let trusts = |fingerprint: &str| trusted.iter().any(|t| t.eq_ignore_ascii_case(fingerprint));
    if let Choice::Pinned(version) = choice
        && let Some(fp) = entries.iter().find(|e| e.version == version).and_then(|e| e.signer.as_deref())
        && !trusts(fp)
    {
        return Err(NotFound::Unusable(format!(
            "Roblox {version} was signed by the certificate {fp}, which is not one this Cordial \
                     trusts, so it will not run it. Choose Latest, or download the build again."
        )));
    }
    let usable: Vec<Entry> = entries.iter().filter(|e| e.signer.as_deref().is_none_or(&trusts)).cloned().collect();
    let skipped = entries.len() - usable.len();
    let entries = &usable[..];
    match store::resolve(choice, entries) {
        Resolved::Entry(version) => {
            let entry = entries.iter().find(|e| e.version == version).expect("resolved from this list");
            let apk =
                entry.base_apk().ok_or_else(|| NotFound::Unusable(Refusal::Incomplete(version.clone()).to_string()))?;
            Ok(Build { apk, lib_dir: entry.dir.clone() })
        }
        // Nothing left only because everything was passed over: say so, rather
        // than sending the user to a first-run screen that asks them to
        // download what they already have.
        Resolved::Refused(Refusal::Empty) if skipped > 0 => Err(NotFound::Unusable(format!(
            "Cordial's store holds {skipped} build(s) signed by certificates this Cordial does not \
             trust, so it will not run them. Download Roblox again from Settings."
        ))),
        Resolved::Refused(Refusal::Empty) => Err(NotFound::NoBuild),
        Resolved::Refused(refusal) => Err(NotFound::Unusable(refusal.to_string())),
    }
}

/// Check, once, every entry with no record of who signed it, and write the
/// answer down. About half a second at 230 MB, on the main thread. An entry
/// that fails stays unrecorded and is never launched.
fn verify_store() {
    for (version, verdict) in store::ensure_verified(&store::root(), &cordial_update::apk_signature::pinned()) {
        match verdict {
            Ok(fingerprint) => tracing::debug!(target: "update", "checked Roblox {version}: signed by {fingerprint}"),
            Err(why) => tracing::warn!(target: "update", "Roblox {version} was not launchable: {why}"),
        }
    }
}

// ---- the developer override ---------------------------------------------

/// Establish that Roblox signed this archive, at most once per build. The
/// `CORDIAL_APK` override is the one launch path reaching an archive nothing
/// else verified (issue #51). A refusal says whether the file was changed or is
/// intact and not Roblox's.
///
/// When it had to verify, returns the fingerprint and the archive's stamp from
/// before the digest, so the record describes the bytes checked.
/// [`locate_with`] records it only once the engine directory has settled, or it
/// would go into the build an extraction replaces.
fn verified_once(apk: &Path, cache: &Path) -> Result<Option<(String, String)>, NotFound> {
    let pinned = cordial_update::apk_signature::pinned();
    if let Some(known) = cordial_update::cache::recorded_signer(cache, apk)
        && pinned.iter().any(|p| p.eq_ignore_ascii_case(&known))
    {
        return Ok(None);
    }
    let stamp = cordial_update::cache::stamp_for(apk);
    match cordial_update::apk_signature::verify_signed_by(apk, &pinned) {
        Ok(signer) => Ok(stamp.map(|s| (signer.certificate_sha256, s))),
        Err(e) => Err(NotFound::Unusable(format!(
            "Cordial will not run {}: {e}.\n\nThis is the archive CORDIAL_APK named, not one \
             Cordial downloaded. Unset CORDIAL_APK to launch from Cordial's own store.",
            apk.display()
        ))),
    }
}

/// Run the archive `CORDIAL_APK` names: extract its engine into the old slot
/// and launch from there. **Never filed in the store** and never updated.
pub fn locate_override(apk: &Path) -> Result<Build, NotFound> {
    locate_with(apk, verified_once)
}

/// [`locate_override`] with the signature check injected, so the extraction
/// tests can use unsigned plain zips. A separate test drives the real entry
/// point to prove that an unsigned archive is refused.
fn locate_with(
    apk: &Path,
    verify: impl FnOnce(&Path, &Path) -> Result<Option<(String, String)>, NotFound>,
) -> Result<Build, NotFound> {
    if !apk.is_file() {
        return Err(NotFound::Unusable(format!("CORDIAL_APK names {}, and there is no file there.", apk.display())));
    }
    let fresh_signer = verify(apk, &engine_cache())?;
    let build = locate_verified(apk.to_path_buf())?;
    // Not fatal if it cannot be written: the cost is verifying again next
    // launch, which is slow rather than wrong.
    if let Some((fingerprint, stamp)) = fresh_signer
        && let Err(e) = cordial_update::cache::record_signer_stamped(&engine_cache(), &fingerprint, &stamp)
    {
        tracing::warn!(target: "update", "verified {} but could not record it: {e}", build.apk.display());
    }
    Ok(build)
}

/// The rest of [`locate_with`], once the archive's signature is established.
fn locate_verified(apk: PathBuf) -> Result<Build, NotFound> {
    // Beside the APK, which is where it lands if you unzip in place.
    if let Some(beside) = apk.parent().map(|d| d.join("lib").join(cordial_update::apk::HOST_ABI))
        && beside.join(LIBRARY).is_file()
    {
        return Ok(Build { apk, lib_dir: beside });
    }

    // Only the cache holds what Cordial itself put there, and only for the APK
    // it was extracted from, so an unstamped cache is stale. The stale engine
    // is not deleted first: extraction renames over it, and a failed one must
    // not leave the user with none.
    let cache = engine_cache();
    let stale = cache.join(LIBRARY).is_file() && !cordial_update::cache::is_current(&cache, &apk);
    if stale {
        tracing::info!(
            target: "update",
            "{} was extracted from a different {}; re-extracting",
            cache.display(),
            apk.display()
        );
    } else if cache.join(LIBRARY).is_file() {
        return Ok(Build { apk, lib_dir: cache });
    }

    // Detach first: the cache path may be a symlink into the store, and
    // extracting through it would write inside a kept build. The outgoing
    // engine is not filed, because an override run leaves no store entry.
    if let Err(e) = store::detach(&cache) {
        return Err(NotFound::Unusable(format!("{}: {e}", cache.display())));
    }

    match extract_engine(&apk, &cache) {
        Ok(from) => {
            // Stamped only once the engine is on disk. A stamp written first
            // and an extraction that then failed would claim a cache that is
            // not there, which is the same class of lie in the other direction.
            if let Err(e) = cordial_update::cache::write_stamp(&cache, &apk) {
                tracing::warn!(target: "update", "extracted {LIBRARY} but could not stamp the cache: {e}");
            }
            // The extracted engine, not the archive `from` names: scanning the archive finds
            // no version.
            match cordial_update::engine::version_of(&cache.join(LIBRARY)) {
                Some(version) => {
                    if let Err(e) = cordial_update::cache::record_version(&cache, &version) {
                        tracing::warn!(target: "update", "extracted {LIBRARY} but could not record its version: {e}");
                    }
                }
                None => tracing::warn!(target: "update", "could not read a version out of the extracted {LIBRARY}"),
            }
            tracing::debug!(target: "update", "extracted {LIBRARY} from {} into {}", from.display(), cache.display());
            Ok(Build { apk, lib_dir: cache })
        }
        Err(e) => Err(NotFound::Unusable(e)),
    }
}

/// Candidate archives, in the order the justfile tries them: the APK named
/// first, then its `split_config*` siblings.
fn engine_candidates(apk: &Path) -> Vec<PathBuf> {
    let mut candidates = vec![apk.to_path_buf()];
    if let Some(dir) = apk.parent()
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        let mut splits: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("split_config") && n.ends_with(".apk"))
            })
            .collect();
        splits.sort();
        candidates.extend(splits);
    }
    candidates
}

/// Pull [`LIBRARY_IN_APK`] out of the first archive that has it. Written to a
/// temporary name and renamed, or an interrupted launch would leave a truncated
/// engine that passes the `is_file` check.
fn extract_engine(apk: &Path, into: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(into).map_err(|e| format!("{}: {e}", into.display()))?;

    let mut tried = Vec::new();
    for candidate in engine_candidates(apk) {
        let Ok(file) = std::fs::File::open(&candidate) else { continue };
        let Ok(mut archive) = zip::ZipArchive::new(std::io::BufReader::new(file)) else {
            continue;
        };
        let Ok(mut entry) = archive.by_name(LIBRARY_IN_APK) else {
            tried.push(candidate);
            continue;
        };

        let partial = into.join(format!("{LIBRARY}.partial"));
        let mut out = std::fs::File::create(&partial).map_err(|e| format!("{}: {e}", partial.display()))?;
        std::io::copy(&mut entry, &mut out).map_err(|e| format!("{}: {e}", partial.display()))?;
        drop(out);
        std::fs::rename(&partial, into.join(LIBRARY)).map_err(|e| format!("{}: {e}", into.display()))?;
        return Ok(candidate);
    }

    Err(format!(
        "No {LIBRARY_IN_APK} in {} or its split_config siblings ({} tried). \
         On a split build the engine is in {}, not base.apk, so that file has to sit \
         in the same folder as base.apk.",
        apk.display(),
        tried.len(),
        cordial_update::install::SPLIT_APK
    ))
}

#[cfg(test)]
mod tests;
