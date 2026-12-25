//! Where the Roblox build comes from, as a set of interchangeable sources.
//!
//! [ADR-015](../../../docs/adr/ADR-015-fetching-the-roblox-build.md) permits Cordial to download
//! the official build to the user's own machine and never to ship one. Roblox publishes no
//! Android download, so [ADR-025](../../../docs/adr/ADR-025-fetching-from-a-third-party-mirror.md)
//! permits a distributor who is not Roblox on one condition: the archive is worthless until
//! [`crate::apk_signature`] says Roblox's certificate signed those exact bytes. A mirror can still
//! go down, lie about versions or watch who asks, so the choice of source is the user's.
//!
//! The same protocol on another host is configuration (`CORDIAL_MIRROR_URL`, read by [`mirror`]).
//! A different protocol is a new [`Provider`]: a file in this directory and a line in [`all`].
//!
//! **A provider returns bytes. It never returns trust.** It does not verify a signature, decide
//! what is installable or write outside the directory it was handed: [`obtain`] checks whatever
//! comes back, from every source. A provider that checks its own download invites a later refactor
//! to delete [`obtain`]'s check as duplicate, so
//! `a_hostile_provider_cannot_get_anything_past_the_check` tests against a hostile one.
//!
//! [`all`] is the mirror alone, and Sober is not a source. A build already on the disk is an
//! *import* ([`import`]): verified like a download, copied into the store and forgotten. Reading
//! Sober's copy in place made Cordial's builds change when Sober's did
//! ([ADR-054](../../../docs/adr/ADR-054-cordial-owns-its-roblox-builds.md)).

use crate::Unreachable;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Somewhere for a caller to say "stop": a download of a few hundred megabytes has to be
/// abandonable.
///
/// Checked between chunks rather than by killing the thread, which owns a partly written file and
/// a socket. A cancelled fetch removes what it wrote, as a failed one does.
#[derive(Debug, Default)]
pub struct Cancel(AtomicBool);

impl Cancel {
    pub fn new() -> Self {
        Cancel(AtomicBool::new(false))
    }
    pub fn stop(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn stopped(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
    /// `Err` if the caller has asked to stop, for use with `?`.
    pub fn check(&self) -> Result<(), Unreachable> {
        if self.stopped() {
            return Err(Unreachable::Cancelled);
        }
        Ok(())
    }
}

pub mod import;
pub mod mirror;

/// A version a provider says it can supply. The code is Android's monotonic `versionCode`, which
/// orders builds; the name is what a message can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Available {
    pub name: String,
    pub code: u64,
}

/// The archives a build is made of, once they are on disk.
///
/// `base` and `split` are often the same path: Roblox splits assets from engine, mirrors often
/// serve one APK with both. [`crate::install`] checks for the contents, not the file names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archives {
    pub base: PathBuf,
    pub split: PathBuf,
}

impl Archives {
    /// The distinct files, so a caller verifying signatures does not verify a
    /// monolithic 150 MB archive twice to satisfy the shape of a rule.
    pub fn distinct(&self) -> Vec<&Path> {
        if self.base == self.split {
            vec![self.base.as_path()]
        } else {
            vec![self.base.as_path(), self.split.as_path()]
        }
    }
}

/// How far along a fetch is, for a progress bar that is not a lie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Asking a source what it has. Cheap, and worth showing because a
    /// provider being down looks like a hang otherwise.
    Asking { provider: &'static str },
    /// Bytes arriving. `total` is absent when the source did not say, which is
    /// common enough that a bar assuming otherwise shows nonsense.
    Fetching { file: String, done: u64, total: Option<u64> },
    /// Checking the signature. On a 150 MB archive this is seconds of full-tilt
    /// hashing with no network traffic, which reads as a stall unless it is
    /// named.
    Verifying { file: String },
}

/// A source of the Roblox Android build.
pub trait Provider {
    /// A short name, for messages. Appears in failures, so it is the word the
    /// user will search for.
    fn name(&self) -> &'static str;

    /// Whether using this source makes network requests.
    fn needs_network(&self) -> bool;

    /// The newest build this source can supply.
    fn newest(&self, progress: &mut dyn FnMut(Progress)) -> Result<Available, Unreachable>;

    /// Put the archives for `version` into `into`, and say where they landed.
    ///
    /// `into` must exist and be empty. A fetch that fails part way leaves nothing behind: a half
    /// build mistaken for a whole one later pairs assets from one release with an engine from
    /// another.
    fn fetch(
        &self,
        version: &Available,
        cancel: &Cancel,
        into: &Path,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Archives, Unreachable>;
}

/// Why a build is being obtained, which decides how the sources are ordered.
///
/// With one source the two coincide; a second source would make "cheapest" against "newest" real
/// again. With a free local source tried first, "Download Roblox" reinstalled what the user had
/// and never got a newer build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// Any usable build. Cheapest first.
    Any,
    /// The newest available. Compares across sources.
    Newest,
}

/// Every source, in the order they should be tried: the mirror.
///
/// Sober's copy is not a source. See the module documentation and [`import`].
pub fn all() -> Vec<Box<dyn Provider>> {
    vec![Box::new(mirror::ApkPure)]
}

/// The source named `name`, for a user who has chosen one.
pub fn named(name: &str) -> Option<Box<dyn Provider>> {
    all().into_iter().find(|p| p.name().eq_ignore_ascii_case(name))
}

/// Sort the sources newest-first, leaving ones that cannot answer at the back.
///
/// One that fails to answer is only deprioritised: it may still be the only one that delivers.
/// Compared by [`crate::version::major_and_build`], not by raw digits, because sources disagree
/// on shape: as digit vectors `2.734.0.917` and `2.734.917`, the same build, differ (0 against
/// 917).
fn order_by_version(
    sources: Vec<Box<dyn Provider>>,
    progress: &mut dyn FnMut(Progress),
    absent: &mut Vec<String>,
) -> Vec<Box<dyn Provider>> {
    let mut scored: Vec<(Option<(u64, u64)>, usize, Box<dyn Provider>)> = Vec::new();
    for (position, source) in sources.into_iter().enumerate() {
        let version = match source.newest(progress) {
            Ok(v) => crate::version::major_and_build(&v.name),
            Err(Unreachable::NoSource { why }) => {
                absent.push(format!("{}: {why}", source.name()));
                None
            }
            // Not fatal: one source being down must not hide another, and the
            // real attempt below reports it if it matters.
            Err(e) => {
                absent.push(format!("{}: {e}", source.name()));
                None
            }
        };
        scored.push((version, position, source));
    }
    // Newest first; ties and unanswerables keep `all()`'s order.
    scored.sort_by(|a, b| match (&a.0, &b.0) {
        (Some(x), Some(y)) => y.cmp(x).then(a.1.cmp(&b.1)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.1.cmp(&b.1),
    });
    scored.into_iter().map(|(_, _, s)| s).collect()
}

/// Free bytes on the filesystem holding `path`, or `None` if it cannot be asked. `None` must not
/// refuse a download: a check that wrongly refuses is worse than the write error it replaces.
fn free_bytes(path: &Path) -> Option<u64> {
    // The nearest existing ancestor: the build directory may not exist yet on
    // a first run, and statvfs on a missing path answers nothing useful.
    let mut probe = path.to_path_buf();
    while !probe.exists() {
        probe = probe.parent()?.to_path_buf();
    }
    let output = std::process::Command::new("df").args(["-k", "--output=avail"]).arg(&probe).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    text.lines().nth(1)?.trim().parse::<u64>().ok().map(|kb| kb * 1024)
}

/// The newest build any source can actually supply, as a version string.
///
/// Not the newest Roblox announced: a release can exist for ARM and not for x86-64, and comparing
/// against the announcement would nag about an update nobody can get. Sources that cannot answer
/// are skipped, and `None` means "unknown", never "nothing newer".
pub fn newest_obtainable() -> Option<String> {
    let mut best: Option<String> = None;
    for source in all() {
        let Ok(available) = source.newest(&mut |_| {}) else { continue };
        let better = match &best {
            None => true,
            Some(have) => crate::version::is_newer(&available.name, have),
        };
        if better {
            best = Some(available.name);
        }
    }
    best
}

/// A build that was obtained and checked.
#[derive(Debug, Clone)]
pub struct Obtained {
    pub archives: Archives,
    pub version: Available,
    /// Which source it came from, for the message that follows.
    pub provider: &'static str,
    /// The certificate that signed it, so a caller can say whose build this is
    /// rather than merely that a check passed.
    pub certificate_sha256: String,
}

/// Get the build, from the first source that has it, and verify it.
///
/// The signature check is inside this function because a non-Roblox source is acceptable only
/// when the archive is verified
/// ([ADR-025](../../../docs/adr/ADR-025-fetching-from-a-third-party-mirror.md)), and an API
/// returning unverified paths would make forgetting it easy.
///
/// [`Unreachable::NoSource`] means a source has nothing, and the next one is tried. **Anything
/// else stops.** A signature refusal above all is never a reason to try elsewhere: it is the one
/// event this design exists to notice.
pub fn obtain(
    preferred: Option<&str>,
    want: Want,
    cancel: &Cancel,
    into: &Path,
    progress: &mut dyn FnMut(Progress),
) -> Result<Obtained, Unreachable> {
    cancel.check()?;
    let sources = match preferred {
        Some(name) => vec![named(name).ok_or_else(|| Unreachable::NoSource {
            why: format!(
                "there is no source called {name}. Cordial knows: {}",
                all().iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")
            ),
        })?],
        None => all(),
    };

    obtain_from(sources, want, cancel, &crate::apk_signature::pinned(), into, progress)
}

/// [`obtain`], with the sources and the trusted set handed in, so that a test can supply a source
/// this crate does not contain: the guarantee worth testing is about the next one somebody adds.
pub(crate) fn obtain_from(
    sources: Vec<Box<dyn Provider>>,
    want: Want,
    cancel: &Cancel,
    trusted: &[String],
    into: &Path,
    progress: &mut dyn FnMut(Progress),
) -> Result<Obtained, Unreachable> {
    let mut absent: Vec<String> = Vec::new();

    // For Newest, ask everybody first and put the winner in front. Asking is
    // one small request per source and no bytes; the alternative is the pin
    // described on `Want`.
    let sources = match want {
        Want::Any => sources,
        Want::Newest => order_by_version(sources, progress, &mut absent),
    };

    for source in sources {
        let version = match source.newest(progress) {
            Ok(v) => v,
            Err(Unreachable::NoSource { why }) => {
                absent.push(format!("{}: {why}", source.name()));
                continue;
            }
            Err(e) => return Err(e),
        };

        cancel.check()?;
        let archives = match source.fetch(&version, cancel, into, progress) {
            Ok(a) => a,
            Err(Unreachable::NoSource { why }) => {
                absent.push(format!("{}: {why}", source.name()));
                continue;
            }
            Err(e) => return Err(e),
        };

        let certificate = verify_archives(&archives, cancel, trusted, progress)?;

        return Ok(Obtained { archives, version, provider: source.name(), certificate_sha256: certificate });
    }

    Err(Unreachable::NoSource { why: format!("no source had a Roblox build.\n  {}", absent.join("\n  ")) })
}

/// The signature check on every distinct file a source returned, and the certificate they all
/// share. One function so every route runs the identical check and no copy can end up weaker.
fn verify_archives(
    archives: &Archives,
    cancel: &Cancel,
    trusted: &[String],
    progress: &mut dyn FnMut(Progress),
) -> Result<String, Unreachable> {
    // Every distinct file, and only once each: a monolithic APK is not
    // hashed twice to satisfy the shape of the rule.
    let mut certificate: Option<String> = None;
    for file in archives.distinct() {
        // Verification hashes a few hundred megabytes; a user who has asked
        // to stop should not wait through it.
        cancel.check()?;
        progress(Progress::Verifying { file: file.file_name().unwrap_or_default().to_string_lossy().to_string() });
        let signer = crate::apk_signature::verify_signed_by(file, trusted).map_err(|e| Unreachable::Refused {
            what: file.file_name().unwrap_or_default().to_string_lossy().to_string(),
            why: e.to_string(),
        })?;
        // The halves must share a certificate, not merely each be signed by some pinned key: two
        // archives from different releases would pass alone and pair one's engine with the
        // other's assets. Android's installer enforces the same.
        match &certificate {
            None => certificate = Some(signer.certificate_sha256),
            Some(first) if *first != signer.certificate_sha256 => {
                return Err(Unreachable::Refused {
                    what: file.file_name().unwrap_or_default().to_string_lossy().to_string(),
                    why: "the two halves of this build were signed by different \
                          certificates, so they are not two halves of one build"
                        .into(),
                })
            }
            Some(_) => {}
        }
    }
    certificate.ok_or_else(|| Unreachable::NoSource { why: "the source returned no archives at all".into() })
}

/// Refuse before any network activity when there is no room for a build, rather than fail with an
/// IO error a few hundred megabytes in.
fn ensure_room(dir: &Path) -> Result<(), Unreachable> {
    if let Some(free) = free_bytes(dir) {
        // The largest archive the mirror may serve plus the engine that comes out of it. Generous,
        // but refusing a fetch that would have fitted is worse than one that fails honestly.
        const NEEDED: u64 = 700 * 1024 * 1024;
        if free < NEEDED {
            return Err(Unreachable::NoSource {
                why: format!(
                    "there is not enough room to install a build: about {} MB free where {} MB \
                     is needed. Nothing was downloaded.",
                    free / 1_048_576,
                    NEEDED / 1_048_576
                ),
            });
        }
    }
    Ok(())
}

/// An advisory lock on `path`, refused at once rather than waited for, so a second attempt says so
/// instead of queueing behind a download the user cannot see. Released when the lock is dropped
/// (see [`crate::store::Held`]).
///
/// `rustix` and not `File::try_lock`, which needs Rust 1.89 where the workspace pins 1.75 for the
/// Flatpak runtime ([ADR-036](../../../docs/adr/ADR-036-unsafe-is-a-boundary-not-a-convention.md)).
pub(crate) fn exclusive(path: &Path, busy: &str) -> Result<crate::store::Held, Unreachable> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|e| Unreachable::NoSource { why: e.to_string() })?;
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)
        .map_err(|_| Unreachable::NoSource { why: busy.into() })?;
    Ok(crate::store::Held(lock))
}

/// The archives under the names a build directory and a store entry use. A monolithic archive is
/// named once, or it would be copied twice and take double the disk.
fn archive_names(archives: &Archives) -> Vec<(&'static str, PathBuf)> {
    let mut named = vec![(crate::install::BASE_APK, archives.base.clone())];
    if archives.split != archives.base {
        named.push((crate::install::SPLIT_APK, archives.split.clone()));
    }
    named
}

/// **A cancel is named, not folded into `NoSource`.** It still has to come back
/// as `Unreachable::Cancelled`, the one string `cordial-shell`'s buttons match
/// on to show "stopped" rather than a red failure.
fn from_install(e: crate::install::Failed) -> Unreachable {
    match e {
        crate::install::Failed::Cancelled => Unreachable::Cancelled,
        other => Unreachable::NoSource { why: other.to_string() },
    }
}

/// Download one named build from the mirror and keep it in the store, leaving the build in use
/// alone, for the Version page
/// ([ADR-033](../../../docs/adr/ADR-033-roblox-versions-are-a-keyed-store.md)).
///
/// Same signature check as every fetch, then [`crate::install::file_into_store`], so nothing any
/// profile launches changes. Returns the version the engine reads as, which is the store's key and
/// what a pin names (four components, where the mirror's name has three).
pub fn obtain_into_store(
    version: &Available,
    root: &Path,
    cancel: &Cancel,
    progress: &mut dyn FnMut(Progress),
) -> Result<String, Unreachable> {
    obtain_into_store_from(&mirror::ApkPure, version, root, &crate::apk_signature::pinned(), cancel, progress)
}

pub(crate) fn obtain_into_store_from(
    source: &dyn Provider,
    version: &Available,
    root: &Path,
    trusted: &[String],
    cancel: &Cancel,
    progress: &mut dyn FnMut(Progress),
) -> Result<String, Unreachable> {
    cancel.check()?;
    std::fs::create_dir_all(root).map_err(|e| Unreachable::NoSource { why: format!("{}: {e}", root.display()) })?;
    ensure_room(root)?;
    // Its own lock rather than the install's: this writes only under `root`,
    // and a download for the store should not stop an update from running.
    let _lock = exclusive(
        &root.join(".downloading"),
        "another Cordial window is already downloading a Roblox build. Wait for it to finish.",
    )?;

    let staging = root.join(".fetching");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| Unreachable::NoSource { why: e.to_string() })?;

    let outcome = (|| {
        let archives = source.fetch(version, cancel, &staging, progress)?;
        let certificate = verify_archives(&archives, cancel, trusted, progress)?;
        // Filed with who signed it and where it came from, so the entry proves
        // itself and a launch need not check it again (ADR-054). The mirror's
        // `versionCode` rides along for display only.
        let filing = crate::store::Filing {
            source: crate::store::Source::Mirror,
            signer: certificate,
            version_code: Some(version.code).filter(|c| *c != 0),
        };
        crate::install::file_into_store(&archive_names(&archives), root, &filing, cancel).map_err(from_install)
    })();

    let _ = std::fs::remove_dir_all(&staging);
    outcome
}

/// [`import_into_store`] into `store`, then what follows any filing: the old slot follows the
/// newest entry and what nothing needs is collected. The migration, which runs before there is a
/// window to tidy for, calls the bare filing instead.
pub fn import_and_tidy(
    found: &import::Found,
    source: crate::store::Source,
    store: &crate::install::Store,
    cancel: &Cancel,
    progress: &mut dyn FnMut(Progress),
) -> Result<String, Unreachable> {
    let version = import_into_store(found, source, &store.root, cancel, progress)?;
    after_filing(store, &version, &crate::install::engine_dir());
    Ok(version)
}

/// Download the newest build from the mirror into the store: it files, it does not install.
///
/// Nothing is swapped into a live slot, so a pinned profile and a running client are untouched,
/// and a profile on Latest moves at its next launch. Afterwards the old slot link follows the
/// newest entry (best effort, for `just client`) and [`crate::store::gc_in`] removes what nothing
/// needs.
///
/// A build already kept is not downloaded again ([`crate::version::same_build`] matches the
/// mirror's name to the engine's). It is read through first, and a damaged one is downloaded
/// again: pressing Download is what somebody does about a build that does not start. Returns the
/// store's key for the build.
pub fn update_store(
    store: &crate::install::Store,
    cancel: &Cancel,
    progress: &mut dyn FnMut(Progress),
) -> Result<String, Unreachable> {
    update_store_from(
        &mirror::ApkPure,
        store,
        &crate::apk_signature::pinned(),
        &crate::install::engine_dir(),
        &|dir| crate::store::damage(dir, &crate::apk_signature::pinned()),
        cancel,
        progress,
    )
}

/// `damage` is a parameter because no test can sign an archive that passes the real one, and
/// `slot` so that a test re-points a scratch link and not the developer's own `lib/<abi>`.
pub(crate) fn update_store_from(
    source: &dyn Provider,
    store: &crate::install::Store,
    trusted: &[String],
    slot: &Path,
    damage: &dyn Fn(&Path) -> Option<String>,
    cancel: &Cancel,
    progress: &mut dyn FnMut(Progress),
) -> Result<String, Unreachable> {
    cancel.check()?;
    let newest = source.newest(progress)?;
    let kept = crate::store::list_in(&store.root);
    let have = kept.iter().find(|e| e.launchable() && crate::version::same_build(&newest.name, &e.version));
    let sound = have.filter(|e| {
        progress(Progress::Verifying { file: format!("Roblox {}", e.version) });
        let Some(why) = damage(&e.dir) else { return true };
        tracing::warn!(target: "update", "the kept Roblox {} is damaged, downloading it again: {why}", e.version);
        crate::store::forget_signer(&e.dir);
        false
    });
    let version = match sound {
        Some(have) => have.version.clone(),
        None => obtain_into_store_from(source, &newest, &store.root, trusted, cancel, progress)?,
    };
    after_filing(store, &version, slot);
    Ok(version)
}

/// What follows a build landing in the store: the old slot follows the newest
/// entry, and what nothing needs is collected. Both best effort and both said.
///
/// `version` itself is kept through this collection however old it is: somebody
/// just asked for it, and a profile can only be pinned to it once it is here.
fn after_filing(store: &crate::install::Store, version: &str, slot: &Path) {
    // Only a slot that is absent or already a link is free to be pointed: a real
    // directory is somebody's engine (the override's, `just client`'s).
    let free = match std::fs::symlink_metadata(slot) {
        Ok(m) => m.file_type().is_symlink(),
        Err(_) => true,
    };
    if free {
        let newest = crate::store::list_in(&store.root)
            .into_iter()
            .filter(|e| e.complete)
            .max_by(|a, b| crate::store::compare(&a.version, &b.version));
        if let Some(entry) = newest {
            if let Err(e) = crate::store::point_current_at(slot, &entry.dir) {
                tracing::warn!(target: "update", "could not point {} at Roblox {}: {e}", slot.display(), entry.version);
            }
        }
    }
    let mut keep = (store.protect)();
    keep.push(version.to_string());
    let dropped = crate::store::gc_in(&store.root, &keep, crate::store::SPARE);
    if !dropped.is_empty() {
        tracing::info!(target: "update", "filed Roblox {version}; removed builds nothing uses: {}", dropped.join(", "));
    }
}

/// The check an import takes: [`verify_archives`], the one every download takes.
fn check_import(
    found: &import::Found,
    trusted: &[String],
    cancel: &Cancel,
    progress: &mut dyn FnMut(Progress),
) -> Result<String, Unreachable> {
    verify_archives(&found.archives, cancel, trusted, progress)
}

/// File a build already on this machine in the store, after the same signature check a download
/// gets, and leave everything else alone.
///
/// It touches nothing outside `root`, makes no build current and takes the store's `.downloading`
/// lock, so it cannot interleave with a download. The archives are copied and the original is
/// never written. Returns the version the engine reads as.
pub fn import_into_store(
    found: &import::Found,
    source: crate::store::Source,
    root: &Path,
    cancel: &Cancel,
    progress: &mut dyn FnMut(Progress),
) -> Result<String, Unreachable> {
    import_into_store_trusting(found, source, root, &crate::apk_signature::pinned(), cancel, progress)
}

pub fn import_into_store_trusting(
    found: &import::Found,
    source: crate::store::Source,
    root: &Path,
    trusted: &[String],
    cancel: &Cancel,
    progress: &mut dyn FnMut(Progress),
) -> Result<String, Unreachable> {
    cancel.check()?;
    std::fs::create_dir_all(root).map_err(|e| Unreachable::NoSource { why: format!("{}: {e}", root.display()) })?;
    ensure_room(root)?;
    let _lock = exclusive(
        &root.join(".downloading"),
        "another Cordial window is already filing a Roblox build. Wait for it to finish.",
    )?;
    let certificate = check_import(found, trusted, cancel, progress)?;
    let filing = crate::store::Filing { source, signer: certificate, version_code: None };
    crate::install::file_into_store(&archive_names(&found.archives), root, &filing, cancel).map_err(from_install)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ADR-054: Sober's copy is not a source. It used to be tried first, so a
    /// machine with Sober never reached the mirror and a "download" copied
    /// Sober's archives; the mirror is first, and alone.
    #[test]
    fn the_mirror_is_the_only_source_and_nothing_local_is_offered() {
        let providers = all();
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].name(), "apkpure");
        assert!(providers[0].needs_network());
        assert!(named("local").is_none(), "Sober's directory is an import, not a source");
        // An import is a function that takes a build somebody already chose,
        // and it goes through the signature check like a download: an
        // unsigned archive on disk is refused, not trusted for being local.
        let dir = std::env::temp_dir().join(format!("cordial-import-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let apk = dir.join("base.apk");
        let mut w = zip::ZipWriter::new(std::fs::File::create(&apk).unwrap());
        {
            use std::io::Write;
            w.start_file("lib/x86_64/libroblox.so", zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(b"\x7fELF unsigned").unwrap();
        }
        w.finish().unwrap();
        let found = import::Found {
            dir: dir.clone(),
            archives: Archives { base: apk.clone(), split: apk },
            version: "2.738.0.1397".into(),
            bytes: 1,
        };
        let trusted = vec!["44932ea35a17a267372d71b54d1a0cb3da0dca5113e94406ae2fe18090ba1477".to_string()];
        let refused = check_import(&found, &trusted, &Cancel::new(), &mut |_| {}).unwrap_err();
        assert!(matches!(refused, Unreachable::Refused { .. }), "{refused}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `df` refuses `-P` beside `--output`, so this answered "unknown" for
    /// every path and [`ensure_room`] never refused anything.
    #[test]
    fn free_space_can_actually_be_asked() {
        assert!(free_bytes(&std::env::temp_dir().join("not-made-yet")).is_some());
    }

    fn kept_entry(root: &Path, version: &str) -> PathBuf {
        let dir = root.join(version);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("libroblox.so"), version).unwrap();
        std::fs::write(dir.join("base.apk"), format!("apk {version}")).unwrap();
        crate::store::record_signer(&dir, &"ab".repeat(32)).unwrap();
        dir
    }

    /// After a filing the old slot moves to the newest entry and collection runs: the pinned build,
    /// the one a client holds and the one before the newest survive.
    #[test]
    fn after_a_filing_a_pinned_build_and_a_running_one_survive_and_the_rest_is_collected() {
        let dir = std::env::temp_dir().join(format!("cordial-after-filing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("builds");
        for v in ["2.742.0.9", "2.740.0.5", "2.738.0.1397", "2.736.0.1408", "2.700.0.1", "2.690.0.1"] {
            kept_entry(&root, v);
        }
        let running = crate::store::hold_in_use(&root.join("2.736.0.1408")).unwrap();
        let slot = dir.join("lib/x86_64");
        let store = crate::install::Store { root: root.clone(), protect: || vec!["2.700.0.1".into()] };

        after_filing(&store, "2.742.0.9", &slot);

        let left: Vec<String> = crate::store::list_in(&root).into_iter().map(|e| e.version).collect();
        // Newest, the spare (2.740), the pin (2.700) and the running one (2.736).
        assert_eq!(left, ["2.742.0.9", "2.740.0.5", "2.736.0.1408", "2.700.0.1"]);
        assert_eq!(crate::store::current_in(&root, &slot).as_deref(), Some("2.742.0.9"));
        drop(running);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An import may be older than every build already kept. Reporting it as
    /// installed and collecting it in the same call leaves nothing to pin.
    #[test]
    fn the_build_just_filed_is_not_collected_for_being_old() {
        let dir = std::env::temp_dir().join(format!("cordial-after-filing-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("builds");
        for v in ["2.742.0.9", "2.740.0.5", "2.736.0.1408", "2.700.0.1"] {
            kept_entry(&root, v);
        }
        after_filing(&crate::install::Store { root: root.clone(), protect: Vec::new }, "2.700.0.1", &dir.join("slot"));
        let left: Vec<String> = crate::store::list_in(&root).into_iter().map(|e| e.version).collect();
        // Newest, the spare and the one just filed; 2.736 is still collected.
        assert_eq!(left, ["2.742.0.9", "2.740.0.5", "2.700.0.1"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A slot that is a real directory is somebody's engine and is not replaced.
    #[test]
    fn after_a_filing_a_real_slot_directory_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("cordial-after-filing-slot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("builds");
        kept_entry(&root, "2.742.0.9");
        let slot = dir.join("lib/x86_64");
        std::fs::create_dir_all(&slot).unwrap();
        std::fs::write(slot.join("libroblox.so"), b"the override's engine").unwrap();
        after_filing(&crate::install::Store { root, protect: Vec::new }, "2.742.0.9", &slot);
        assert_eq!(std::fs::read(slot.join("libroblox.so")).unwrap(), b"the override's engine");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fake mirror that answers a version and must never be asked to fetch.
    struct Never(&'static str);
    impl Provider for Never {
        fn name(&self) -> &'static str {
            "never"
        }
        fn needs_network(&self) -> bool {
            false
        }
        fn newest(&self, _: &mut dyn FnMut(Progress)) -> Result<Available, Unreachable> {
            Ok(Available { name: self.0.to_string(), code: 1 })
        }
        fn fetch(
            &self,
            _: &Available,
            _: &Cancel,
            _: &Path,
            _: &mut dyn FnMut(Progress),
        ) -> Result<Archives, Unreachable> {
            panic!("a build the store already keeps must not be downloaded again")
        }
    }

    #[test]
    fn an_update_for_a_build_the_store_already_keeps_downloads_nothing() {
        let dir = std::env::temp_dir().join(format!("cordial-update-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("builds");
        kept_entry(&root, "2.738.0.1397");
        let store = crate::install::Store { root: root.clone(), protect: Vec::new };
        // The mirror says three components, the store keeps four: one build.
        let slot = dir.join("lib/x86_64");
        let version =
            update_store_from(&Never("2.738.1397"), &store, &[], &slot, &|_| None, &Cancel::new(), &mut |_| {})
                .unwrap();
        assert_eq!(version, "2.738.0.1397");
        assert!(std::fs::symlink_metadata(&slot).is_ok(), "the scratch slot was the one pointed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A mirror that answers a version and says when it is asked for the files.
    struct Asked(&'static str);
    impl Provider for Asked {
        fn name(&self) -> &'static str {
            "asked"
        }
        fn needs_network(&self) -> bool {
            false
        }
        fn newest(&self, _: &mut dyn FnMut(Progress)) -> Result<Available, Unreachable> {
            Ok(Available { name: self.0.to_string(), code: 1 })
        }
        fn fetch(
            &self,
            _: &Available,
            _: &Cancel,
            _: &Path,
            _: &mut dyn FnMut(Progress),
        ) -> Result<Archives, Unreachable> {
            Err(Unreachable::NoSource { why: "asked to fetch".into() })
        }
    }

    /// The control is the test above. The entry's archive also stops being
    /// vouched for, which is what lets the filing replace it.
    #[test]
    fn a_damaged_build_the_store_keeps_is_downloaded_again() {
        let dir = std::env::temp_dir().join(format!("cordial-update-damaged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("builds");
        let entry = kept_entry(&root, "2.738.0.1397");
        crate::store::ensure_content_hash(&entry).unwrap();
        std::fs::write(entry.join("libroblox.so"), "2.738.0.1398").unwrap();
        assert!(crate::store::list_in(&root)[0].launchable(), "no record shows the damage");
        let store = crate::install::Store { root: root.clone(), protect: Vec::new };
        let damage = |dir: &Path| crate::store::damage(dir, &[]);
        assert!(damage(&entry).unwrap().contains("libroblox.so"));

        let e = update_store_from(
            &Asked("2.738.1397"),
            &store,
            &[],
            &dir.join("lib/x86_64"),
            &damage,
            &Cancel::new(),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(e.to_string().contains("asked to fetch"), "{e}");
        assert!(crate::store::signer_of(&entry).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An import files an unsigned archive nowhere: refused over its signature,
    /// and the store holds nothing afterwards, not even a staging directory.
    #[test]
    fn an_unsigned_import_leaves_the_store_empty() {
        let dir = std::env::temp_dir().join(format!("cordial-import-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let apk = dir.join("base.apk");
        let mut w = zip::ZipWriter::new(std::fs::File::create(&apk).unwrap());
        {
            use std::io::Write;
            w.start_file("lib/x86_64/libroblox.so", zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(b"\x7fELF unsigned").unwrap();
        }
        w.finish().unwrap();
        let found = import::Found {
            dir: dir.clone(),
            archives: Archives { base: apk.clone(), split: apk },
            version: "2.738.0.1397".into(),
            bytes: 1,
        };
        let root = dir.join("builds");
        let trusted = vec!["44932ea35a17a267372d71b54d1a0cb3da0dca5113e94406ae2fe18090ba1477".to_string()];
        let refused = import_into_store_trusting(
            &found,
            crate::store::Source::Sober,
            &root,
            &trusted,
            &Cancel::new(),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(refused, Unreachable::Refused { .. }), "{refused}");
        assert!(crate::store::list_in(&root).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The comparison a string sort gets wrong, both ways.
    #[test]
    fn versions_compare_as_numbers_and_not_as_text() {
        use crate::version::numeric;
        assert!(numeric("2.734.917") > numeric("2.734.916"));
        // Lexically "2.734.9" beats "2.734.10". Numerically it does not.
        assert!(numeric("2.734.10") > numeric("2.734.9"));
        // The two sources disagree on shape: the engine reads four components
        // and the mirror says three. Comparing what is there is the honest
        // answer; inventing the missing one is not.
        assert_eq!(numeric("2.734.0.917"), vec![2, 734, 0, 917]);
        assert_eq!(numeric("2.734.917"), vec![2, 734, 917]);
    }

    /// A provider that answers a fixed version and is never asked to fetch —
    /// `order_by_version` only calls `newest`, and a test of it that could
    /// reach `fetch` at all would be testing more than it means to.
    struct Fixed(&'static str, &'static str);
    impl Provider for Fixed {
        fn name(&self) -> &'static str {
            self.0
        }
        fn needs_network(&self) -> bool {
            false
        }
        fn newest(&self, _: &mut dyn FnMut(Progress)) -> Result<Available, Unreachable> {
            Ok(Available { name: self.1.to_string(), code: 0 })
        }
        fn fetch(
            &self,
            _: &Available,
            _: &Cancel,
            _: &Path,
            _: &mut dyn FnMut(Progress),
        ) -> Result<Archives, Unreachable> {
            unreachable!("order_by_version does not fetch")
        }
    }

    /// The same build in the engine's four components and the mirror's three must tie and keep
    /// `all()`'s order, not be ranked by the padding zero.
    #[test]
    fn order_by_version_does_not_let_a_padding_zero_decide() {
        let sources: Vec<Box<dyn Provider>> =
            vec![Box::new(Fixed("four-part", "2.734.0.917")), Box::new(Fixed("three-part", "2.734.917"))];
        let mut absent = Vec::new();
        let ordered = order_by_version(sources, &mut |_| {}, &mut absent);
        let names: Vec<&str> = ordered.iter().map(|p| p.name()).collect();
        assert_eq!(
            names,
            vec!["four-part", "three-part"],
            "the same build named in two shapes must not reorder the sources: {names:?}"
        );
    }

    /// The control for the test above: a genuinely newer build must still win, in whichever shape
    /// either source reports it.
    #[test]
    fn order_by_version_still_prefers_a_genuinely_newer_build() {
        let sources: Vec<Box<dyn Provider>> =
            vec![Box::new(Fixed("older", "2.734.0.917")), Box::new(Fixed("newer", "2.735.1"))];
        let mut absent = Vec::new();
        let ordered = order_by_version(sources, &mut |_| {}, &mut absent);
        assert_eq!(ordered[0].name(), "newer");
        // And the reverse input order does not launder the answer either.
        let sources: Vec<Box<dyn Provider>> =
            vec![Box::new(Fixed("newer", "2.735.1")), Box::new(Fixed("older", "2.734.0.917"))];
        let ordered = order_by_version(sources, &mut |_| {}, &mut absent);
        assert_eq!(ordered[0].name(), "newer");
    }

    /// A source as bad as one can be: it claims a version high enough to win any comparison and
    /// writes a good ZIP with the engine path and no signature, as a compromised mirror or a
    /// hostile extra provider would.
    struct Hostile;

    impl Provider for Hostile {
        fn name(&self) -> &'static str {
            "hostile"
        }
        fn needs_network(&self) -> bool {
            false
        }
        fn newest(&self, _: &mut dyn FnMut(Progress)) -> Result<Available, Unreachable> {
            Ok(Available { name: "9999.9.9".into(), code: u64::MAX })
        }
        fn fetch(
            &self,
            _: &Available,
            _: &Cancel,
            into: &Path,
            _: &mut dyn FnMut(Progress),
        ) -> Result<Archives, Unreachable> {
            let path = into.join("base.apk");
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            w.start_file("lib/x86_64/libroblox.so", zip::write::SimpleFileOptions::default()).unwrap();
            use std::io::Write;
            w.write_all(b"\x7fELF this is not Roblox 9999.9.9").unwrap();
            let bytes = w.finish().unwrap().into_inner();
            std::fs::write(&path, bytes).unwrap();
            Ok(Archives { base: path.clone(), split: path })
        }
    }

    /// Nothing a provider does can reach past `obtain`'s signature check.
    ///
    /// Controlled: with the verification taken out of `obtain_from`, this fails. Weakening
    /// `verify_signed_by` to a bare `verify` does not fail it, since an archive with no signing
    /// block is refused either way; `apk_signature::pin_tests` guards the pin.
    #[test]
    fn a_hostile_provider_cannot_get_anything_past_the_check() {
        let dir = std::env::temp_dir().join("cordial-hostile-provider");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        let mut noise = |_: Progress| {};

        let trusted = vec!["44932ea35a17a267372d71b54d1a0cb3da0dca5113e94406ae2fe18090ba1477".to_string()];
        let e = obtain_from(vec![Box::new(Hostile)], Want::Newest, &Cancel::new(), &trusted, &dir, &mut noise)
            .expect_err("an unsigned archive must never be accepted, whatever produced it");

        // And it fails for the right reason. "No such file" would pass an
        // is_err() assertion while proving nothing about the signature path.
        let said = e.to_string();
        assert!(
            said.contains("signing block") || said.contains("signature") || said.contains("signed"),
            "must be refused over its signature, not incidentally: {said}"
        );

        // Nothing was adopted: the caller gets an error, not a half-install.
        assert!(!dir.join(".cordial-managed").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The Version page's download goes through the same check, and a refusal leaves no entry and
    /// no staging directory. The control is `the_same_path_accepts_a_genuinely_signed_archive`.
    #[test]
    fn a_hostile_provider_cannot_get_a_build_into_the_store_either() {
        let root = std::env::temp_dir().join(format!("cordial-hostile-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let trusted = vec!["44932ea35a17a267372d71b54d1a0cb3da0dca5113e94406ae2fe18090ba1477".to_string()];
        let e = obtain_into_store_from(
            &Hostile,
            &Available { name: "9999.9.9".into(), code: 1 },
            &root,
            &trusted,
            &Cancel::new(),
            &mut |_| {},
        )
        .expect_err("an unsigned archive must never be kept");
        assert!(matches!(e, Unreachable::Refused { .. }), "refused over its signature: {e}");
        assert!(crate::store::list_in(&root).is_empty());
        assert!(!root.join(".fetching").exists(), "staging is not left behind");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Cancel pressed part way through a fetch: nothing that counts as a build,
    /// and no staging directory with half of one.
    #[test]
    fn a_cancel_during_a_fetch_leaves_the_store_empty() {
        struct Halfway;
        impl Provider for Halfway {
            fn name(&self) -> &'static str {
                "halfway"
            }
            fn needs_network(&self) -> bool {
                false
            }
            fn newest(&self, _: &mut dyn FnMut(Progress)) -> Result<Available, Unreachable> {
                Ok(Available { name: "9999.9.9".into(), code: 1 })
            }
            fn fetch(
                &self,
                _: &Available,
                cancel: &Cancel,
                into: &Path,
                _: &mut dyn FnMut(Progress),
            ) -> Result<Archives, Unreachable> {
                std::fs::write(into.join("base.apk"), b"half").unwrap();
                cancel.stop();
                cancel.check()?;
                unreachable!("the cancel was not seen")
            }
        }
        let root = std::env::temp_dir().join(format!("cordial-cancelled-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let version = Available { name: "9999.9.9".into(), code: 1 };
        let e = obtain_into_store_from(&Halfway, &version, &root, &[], &Cancel::new(), &mut |_| {}).unwrap_err();
        assert_eq!(e, Unreachable::Cancelled);
        assert!(crate::store::list_in(&root).is_empty());
        assert!(!root.join(".fetching").exists(), "half a build is left behind");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The control for the test above, which would otherwise pass if `obtain_from` refused
    /// everything for an unrelated reason, even with the check deleted.
    #[test]
    fn the_same_path_accepts_a_genuinely_signed_archive() {
        let Some(apk) = real_apk() else {
            eprintln!("skipped: no Roblox APK on this machine");
            return;
        };
        let signer = crate::apk_signature::verify(&apk).expect("the shipping APK verifies");
        struct Genuine(std::path::PathBuf);
        impl Provider for Genuine {
            fn name(&self) -> &'static str {
                "genuine"
            }
            fn needs_network(&self) -> bool {
                false
            }
            fn newest(&self, _: &mut dyn FnMut(Progress)) -> Result<Available, Unreachable> {
                Ok(Available { name: "1.0.0".into(), code: 1 })
            }
            fn fetch(
                &self,
                _: &Available,
                _: &Cancel,
                _: &Path,
                _: &mut dyn FnMut(Progress),
            ) -> Result<Archives, Unreachable> {
                Ok(Archives { base: self.0.clone(), split: self.0.clone() })
            }
        }

        let dir = std::env::temp_dir().join("cordial-genuine-provider");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        let mut noise = |_: Progress| {};
        let got = obtain_from(
            vec![Box::new(Genuine(apk))],
            Want::Newest,
            &Cancel::new(),
            std::slice::from_ref(&signer.certificate_sha256),
            &dir,
            &mut noise,
        )
        .expect("a signed archive from a made-up provider must be accepted");
        assert_eq!(got.certificate_sha256, signer.certificate_sha256);
        assert_eq!(got.provider, "genuine");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn real_apk() -> Option<std::path::PathBuf> {
        let p = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)?
            .join(".var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client/base.apk");
        p.is_file().then_some(p)
    }

    /// Naming a source that does not exist must not silently fall back to one that does.
    #[test]
    fn an_unknown_preferred_source_is_an_error_and_not_a_fallback() {
        let dir = std::env::temp_dir().join("cordial-obtain-unknown");
        std::fs::create_dir_all(&dir).expect("scratch");
        let mut noise = |_: Progress| {};
        let e = obtain(Some("no-such-source"), Want::Any, &Cancel::new(), &dir, &mut noise).unwrap_err();
        assert!(e.to_string().contains("no-such-source"), "{e}");
        assert!(e.to_string().contains("apkpure"), "the error should list what does exist: {e}");
    }
}
