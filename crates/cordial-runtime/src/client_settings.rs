//! Roblox's client settings: the FastFlag set the engine runs on.
//!
//! On Android the *application* fetches this document and hands it to the engine
//! through `NativeGLInterface.nativeInitClientSettings`, so doing that fetch is
//! Cordial's job. The engine **also** fetches it itself: a
//! `DynamicFastVariableReloader` asks for `GoogleAndroidApp` shortly after start
//! and then about every two minutes. This file fetches that document too by
//! default ([`ENGINE_URL`]; `CORDIAL_ENGINE_SETTINGS=0` reverts to
//! `AndroidApp`). What the reloader costs an override is on [`apply_overrides`].
//!
//! ## The call contract, established by experiment
//!
//! `nativeInitClientSettings(String, String, String)` returns an `int`:
//!
//! | first argument | result |
//! |---|---|
//! | the real document, `{"applicationSettings": {...}}` | `0` |
//! | `{"applicationSettings":{"FFlagNotARealFlag":"True"}}` | `0` |
//! | `this is not json at all` | `1` |
//! | `{}` (valid JSON, no `applicationSettings` key) | `1` |
//!
//! So **`0` is success**, the document goes in the *first* argument, and the
//! `applicationSettings` wrapper must be kept. The document in either other
//! position returns `1`. One of those is probably an overrides document (the
//! engine has a `ParseFailure on overrides` string), but which is not
//! established, so both are left empty.
//!
//! The engine's `FLog` is written to `appData/logs/*.log`, relative to the
//! working directory, and is the best diagnostic Cordial has.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Roblox's settings CDN, application name `AndroidApp` -- not a guess,
/// `AndroidClient`, `AndroidPlayer`, `AndroidClientSettings` and
/// `AndroidAppSettings` all return HTTP 400 "The application name is invalid",
/// and `AndroidApp` returns a real document. **No longer the default fetch**
/// as of 2026-09-24 -- see [`ENGINE_URL`] -- kept as the
/// `CORDIAL_ENGINE_SETTINGS=0` escape hatch, since `AndroidApp` was never
/// shown to be *wrong*, only shown to sometimes disagree with the document
/// the engine asks for itself.
const URL: &str = "https://clientsettingscdn.roblox.com/v2/settings/application/AndroidApp";

/// The URL the engine's own `DynamicFastVariableReloader` asks for, and **the
/// default fetch**. `CORDIAL_ENGINE_SETTINGS=0` reverts to [`URL`].
///
/// A live Roblox rollout made the `AndroidApp` document render a flat grey screen
/// on every launch while `GoogleAndroidApp` reached Landing, with the delivery
/// mechanism shown not to matter (`docs/analysis/log-startup.md`, "wrong settings
/// document"). That is one incident, not proof this document is always better,
/// which is why the switch exists.
const ENGINE_URL: &str = "https://clientsettingscdn.roblox.com/v2/settings-compressed/application/GoogleAndroidApp.zst";

/// How long a cached copy is used before refetching.
///
/// Roblox changes flags continuously, so this is not "cache forever". It is long
/// enough that ordinary repeat launches do not each hit the network, and short
/// enough that a machine left running picks up changes within a session or two.
const MAX_AGE: Duration = Duration::from_secs(6 * 60 * 60);

fn cache_path() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cordial/clientsettings.json")
}

/// Where a document fetched from [`ENGINE_URL`] is cached, kept separate
/// from [`cache_path`] so the two endpoints never overwrite each other's
/// copy -- important now that they are known to sometimes disagree.
fn engine_cache_path() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cordial/enginesettings.json")
}

/// GET `url` and decompress it as a zstd stream, returning the UTF-8 text.
/// Shared between [`history::fetch_engine_copy`] (an observational side
/// fetch, never handed to the engine) and the `CORDIAL_ENGINE_SETTINGS`
/// branch of [`load_base`] (which does hand its result to the engine) --
/// both ask the same compressed endpoint, so one decompressor.
fn fetch_and_decompress(url: &str) -> Result<String, String> {
    let raw = cordial_update::http::get_bytes(url).map_err(|e| e.to_string())?;
    let decompressed = zstd::stream::decode_all(std::io::Cursor::new(raw)).map_err(|e| format!("zstd decode: {e}"))?;
    String::from_utf8(decompressed).map_err(|e| format!("not utf-8: {e}"))
}

fn fresh(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let age = SystemTime::now().duration_since(meta.modified().ok()?).ok()?;
    (age < MAX_AGE).then(|| std::fs::read_to_string(path).ok())?
}

/// Looks like a settings document rather than an error page.
///
/// Worth checking before caching: the CDN answers a bad application name with a
/// perfectly well-formed JSON error body, and caching that would produce six
/// hours of failures that look like a flag problem rather than a fetch problem.
fn plausible(body: &str) -> bool {
    body.contains("\"applicationSettings\"")
}

/// Where the document handed to the engine came from, or why there is none.
///
/// This exists to answer the question GitHub issue #21 could not: reporter A's
/// `nativeInitializeNativeFlags` resolved roughly ten of a hundred and
/// thirty-nine flags against a healthy machine's eighty-one, and the log
/// between `nativeSetCacheDirectory ok (early)` and `bootstrapTheApp
/// installed` said nothing about whether that was an unreadable
/// `--client-settings` path, a fetch that never connected, or a fetch that
/// connected and was refused. It is a name for that gap, not a fix for the
/// bug -- see `docs/analysis/flag-init.md` §50 and its correction for why a
/// wait on any of this would hang instead of help: `bootstrapTheApp` itself
/// runs on the engine's own schedule, not synchronously inside
/// `initializeNativeCode` as an earlier draft of that fix assumed.
pub enum Source {
    /// `--client-settings <path>`, and it read.
    Explicit,
    /// `CORDIAL_ENGINE_SETTINGS=0`'s on-disk cache ([`cache_path`]), still
    /// inside `MAX_AGE`.
    FreshCache,
    /// `CORDIAL_ENGINE_SETTINGS=0`, live fetch from [`URL`].
    Fetched,
    /// The fetch failed and a stale cache answered in its place. Whichever
    /// of the two endpoints was in use, not necessarily [`URL`]'s.
    StaleCache,
    /// Nothing did. The engine gets an empty document and resolves almost
    /// every flag to its own compiled default -- this is why.
    Nothing(String),
    /// The default since 2026-09-24: [`ENGINE_URL`] rather than [`URL`],
    /// fresh from its own cache ([`engine_cache_path`]).
    EngineDocumentCached,
    /// The default since 2026-09-24, live fetch.
    EngineDocumentFetched,
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Source::Explicit => write!(f, "--client-settings"),
            Source::FreshCache => write!(f, "cache"),
            Source::Fetched => write!(f, "fetched"),
            Source::EngineDocumentCached => write!(f, "engine document, cache"),
            Source::EngineDocumentFetched => write!(f, "engine document, fetched"),
            Source::StaleCache => write!(f, "stale cache, fetch failed"),
            Source::Nothing(why) => write!(f, "nothing: {why}"),
        }
    }
}

/// The client settings document, from cache when it is fresh and from Roblox
/// otherwise.
///
/// Returns `None` rather than failing the launch: the engine is given whatever
/// it can be given, and a client that starts without flags is more useful than
/// one that refuses to start because a CDN was unreachable.
pub fn load(explicit: Option<&str>) -> Option<String> {
    load_reporting(explicit).0
}

/// As [`load`], but says where the document came from (or why there is none)
/// rather than discarding that fact. The default (`bootstrapTheApp`) launch
/// path prints it; see `bin/load/`'s `BootstrapPlan`.
///
/// Timed, because this runs inside the engine's `bootstrapTheApp` callback on
/// the default path: whatever it takes is time the engine waits on Cordial.
/// A synchronous fetch here was suspected of causing the signed-in startup
/// freeze and measured not to (2026-09-24, docs/analysis/startup-freeze-capture.md).
pub fn load_reporting(explicit: Option<&str>) -> (Option<String>, Source) {
    let start = std::time::Instant::now();
    let (body, source) = load_base(explicit);
    let elapsed = start.elapsed();
    tracing::debug!(target: "flags", "client settings: load_base took {}ms ({source})", elapsed.as_millis());
    if let Some(dir) = history::dir() {
        history::record(&dir, body.as_deref(), &source);
    }
    (body.map(apply_overrides), source)
}

fn load_base(explicit: Option<&str>) -> (Option<String>, Source) {
    if let Some(path) = explicit {
        return match std::fs::read_to_string(path) {
            Ok(body) => (Some(body), Source::Explicit),
            // Used to be `.ok()`, silently. An unreadable path given with
            // `--client-settings` is a typo or a stale symlink, not "use the
            // network instead" -- and it looked exactly like a healthy launch
            // with nothing on the other end of it. Printed here too, not only
            // returned as a `Source`, because `load()` -- still used at every
            // call site but the default one -- throws the `Source` away.
            Err(e) => {
                let why = format!("--client-settings {path}: {e}");
                tracing::warn!(target: "flags", "client settings: {why}");
                (None, Source::Nothing(why))
            }
        };
    }
    // Default: the document the engine itself asks for (see [`ENGINE_URL`]).
    // Cordial's flag overrides (`apply_overrides`, below) apply on top whichever
    // document this fetches. `CORDIAL_ENGINE_SETTINGS=0` is the escape hatch in
    // case a rollout ever makes `AndroidApp` the one that works.
    if std::env::var("CORDIAL_ENGINE_SETTINGS").as_deref() != Ok("0") {
        let cache = engine_cache_path();
        if let Some(body) = fresh(&cache) {
            return (Some(body), Source::EngineDocumentCached);
        }
        // No fallback to `cache_path()` (the old AndroidApp cache) on
        // failure here, on purpose: a warm `clientsettings.json` from before
        // this switch flipped holds the *other* document, and serving it as
        // though it were the engine's own would silently reintroduce the
        // exact confusion this default exists to end. The failure mode when
        // both this fetch and `engine_cache_path()` are empty (a fresh
        // install, network down) is the same one `AndroidApp` already had in
        // the equivalent case: `Source::Nothing`, an empty document, and the
        // engine resolving almost every flag to its own compiled default --
        // not a new regression, the pre-existing "nothing is coming" path.
        return match fetch_and_decompress(ENGINE_URL) {
            // Same reasoning as `fetch()`: a bad application name or an
            // outage can answer with a well-formed body that is not a
            // settings document, and caching that would look like a flag
            // problem rather than a fetch problem for MAX_AGE afterwards.
            Ok(body) if plausible(&body) => {
                if let Some(parent) = cache.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(&cache, &body);
                (Some(body), Source::EngineDocumentFetched)
            }
            Ok(_) => {
                let why = format!("{ENGINE_URL} answered with something that is not a settings document");
                match std::fs::read_to_string(&cache) {
                    Ok(body) => (Some(body), Source::StaleCache),
                    Err(_) => (None, Source::Nothing(why)),
                }
            }
            Err(why) => match std::fs::read_to_string(&cache) {
                Ok(body) => (Some(body), Source::StaleCache),
                Err(_) => (None, Source::Nothing(why)),
            },
        };
    }

    // CORDIAL_ENGINE_SETTINGS=0: the old AndroidApp endpoint, kept as the
    // escape hatch. Its own cache (`cache_path()`) is likewise never
    // consulted by the branch above, for the same reason in reverse.
    let cache = cache_path();
    if let Some(body) = fresh(&cache) {
        return (Some(body), Source::FreshCache);
    }
    match fetch() {
        Ok(body) => {
            if let Some(parent) = cache.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&cache, &body);
            (Some(body), Source::Fetched)
        }
        // A stale copy beats nothing when the network is down.
        Err(why) => match std::fs::read_to_string(&cache) {
            Ok(body) => (Some(body), Source::StaleCache),
            Err(_) => (None, Source::Nothing(why)),
        },
    }
}

/// Keys in the flag layers that belong to Cordial rather than to Roblox.
///
/// One prefix rather than a list, so a second Cordial-owned key does not need
/// this file edited to stay out of the engine's settings.
const CORDIAL_KEY_PREFIX: &str = "Cordial";

/// Whether a resolved key is Roblox's to receive.
pub(crate) fn is_roblox_flag(key: &str) -> bool {
    !key.starts_with(CORDIAL_KEY_PREFIX)
}

/// Merge every layer of flag overrides into the settings document.
///
/// The layering, precedence and provenance live in [`crate::flags`]; this only
/// applies the result.
///
/// This is the mechanism that demonstrably works
/// (`DFFlagRbxTransportUseRtcioRna=false` removes `Initialized RtcIoRna with 1
/// event loop threads` from the engine's log). `nativePreloadFlagOverrides` is
/// *not* it, despite the name.
///
/// **A `DF*` override alone lasts about two seconds.** The engine's own fetch
/// reapplies Roblox's document over the top, so every `DF*` key that document
/// contains goes back to Roblox's value, again at each later refresh; keys it
/// does not contain keep Cordial's. `FFlag`/`FInt`/`FString` are read once at
/// startup and are not reverted. So a flag experiment on a `DF*` key must see its
/// effect inside that window or it is measuring Roblox's value
/// (`docs/analysis/flag-init.md` §47).
///
/// [`crate::flag_reapply`] hands the engine the document again after each refresh,
/// so an override holds for the whole run; a second call mid-run does take
/// effect (ADR-051). Whether the reloader merges or replaces is not known.
fn apply_overrides(doc: String) -> String {
    let resolved = crate::flags::resolve(crate::flags::collect());
    if resolved.is_empty() {
        return doc;
    }
    match merge(&doc, roblox_overrides(&resolved)) {
        Ok((merged, _)) => {
            crate::flags::report(&resolved);
            // Once per launch, from the document the engine would have received
            // without the overrides: a number on a channel that wants a name
            // silences it without an error (issue #13).
            crate::flog_shape::report(&doc, &roblox_overrides(&resolved));
            merged
        }
        Err(why) => {
            tracing::warn!(target: "flags", "{why}; ignoring overrides");
            doc
        }
    }
}

/// The resolved flags that are Roblox's to receive.
///
/// Cordial's own keys ride the flag layering for its precedence and
/// provenance, and are not Roblox flags -- `CordialGraphicsBackend` asks
/// Cordial whether to offer the engine a Vulkan loader, which is a question the
/// engine has no idea it is being asked. Handing them over would put invented
/// names in Roblox's settings document; the engine ignores what it does not
/// know, but a flag it silently ignores is exactly the thing this project keeps
/// mistaking for a flag that works.
fn roblox_overrides(
    resolved: &std::collections::BTreeMap<String, crate::flags::Resolved>,
) -> serde_json::Map<String, serde_json::Value> {
    resolved
        .iter()
        .filter(|(k, _)| is_roblox_flag(k))
        .map(|(k, r)| (k.clone(), serde_json::Value::String(r.value.clone())))
        .collect()
}

/// A settings document built to be handed to the engine a second time, and what
/// building it cost. See [`crate::flag_reapply`] for why anything does.
pub struct Reapply {
    pub body: String,
    /// How many Roblox flags were merged over the base document.
    pub overrides: usize,
    /// Where the base document came from.
    pub source: Source,
    /// Reading the base document (a cache read unless it had gone stale).
    pub load: Duration,
    /// Resolving the layers, parsing the document, merging and serialising it.
    pub merge: Duration,
}

/// The document to re-apply: the base document with the profile's current
/// overrides merged over it, read afresh so an edit made while the client runs
/// is what gets kept.
///
/// `Ok(None)` is "nothing to keep", returned when no layer above Cordial's own
/// built-in default contributes a Roblox flag, unless `force`, which is for a
/// caller that has just *changed* what is wanted, where handing the engine the
/// document with nothing merged is the point.
///
/// Deliberately not [`load_reporting`], which also writes the settings history and
/// prints a banner. The base is the cached document, not the engine's latest
/// fetch (unreachable without touching the engine), so a key Roblox changed since
/// this process started goes back to the older value while the re-apply holds.
pub fn reapply_document(force: bool) -> Result<Option<Reapply>, String> {
    // Resolved before anything is read, so a profile with nothing to keep costs
    // a few small file reads and not a 1.3 MB document.
    let t0 = std::time::Instant::now();
    let resolved = crate::flags::resolve(crate::flags::collect());
    if !force && !crate::flag_reapply::needs_reapply(&resolved) {
        return Ok(None);
    }
    let resolve_time = t0.elapsed();
    let t1 = std::time::Instant::now();
    let (base, source) = load_base(None);
    let load = t1.elapsed();
    let base = base.ok_or_else(|| match &source {
        Source::Nothing(why) => format!("no base document: {why}"),
        other => format!("no base document ({other})"),
    })?;
    let t2 = std::time::Instant::now();
    let (body, overrides) = merge(&base, roblox_overrides(&resolved)).map_err(str::to_string)?;
    Ok(Some(Reapply { body, overrides, source, load, merge: resolve_time + t2.elapsed() }))
}

/// Merge overrides into `applicationSettings`, returning the document and how
/// many were applied. Split out from layer resolution so it can be tested.
fn merge(doc: &str, overrides: serde_json::Map<String, serde_json::Value>) -> Result<(String, usize), &'static str> {
    let mut parsed: serde_json::Value = serde_json::from_str(doc).map_err(|_| "the settings document did not parse")?;
    let app = parsed
        .get_mut("applicationSettings")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("no applicationSettings object")?;

    let mut applied = 0usize;
    for (k, v) in overrides {
        let as_string = match v {
            serde_json::Value::String(s) => s,
            other => other.to_string(),
        };
        app.insert(k, serde_json::Value::String(as_string));
        applied += 1;
    }
    let out = serde_json::to_string(&parsed).map_err(|_| "the merged document did not serialise")?;
    Ok((out, applied))
}

/// Returns the reason rather than `None` on failure, because `load_base` has
/// somewhere to put it (`Source::Nothing`).
///
/// Uses `cordial_update::http::get_text` rather than a bare `ureq` call, which
/// had no connect or read timeout, so a CDN that accepted the connection and said
/// nothing held the launch open. It also gives `url_policy`'s host-locked
/// redirects.
fn fetch() -> Result<String, String> {
    // The document is ~1.2 MB; `get_text`'s own limit is 8 MB, which is a
    // metadata-sized bound rather than the APK-sized one `crate::download`
    // needs, but comfortably above anything this endpoint has ever answered.
    let body = cordial_update::http::get_text(URL).map_err(|e| e.to_string())?;
    if plausible(&body) {
        Ok(body)
    } else {
        Err(format!("{URL} answered with something that is not a settings document"))
    }
}

/// `CORDIAL_SETTINGS_HISTORY=<dir>`: keep every settings document this
/// process sees, instead of the single overwritten copy `cache_path()` keeps.
///
/// For asking "what changed" when startup behaviour changes with Roblox's
/// rollout. This does not read the engine's traffic (ADR-001):
/// `fetch_engine_copy` is an independent request to the same public CDN URL the
/// engine is about to ask for. The two need not be byte-identical, so check it
/// against the size the engine logs (`getFlags: success = true, payload's size =
/// N`) rather than assuming it matches.
mod history {
    use super::Source;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    pub fn dir() -> Option<PathBuf> {
        std::env::var_os("CORDIAL_SETTINGS_HISTORY").map(PathBuf::from)
    }

    fn stamp_millis() -> u128 {
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
    }

    /// Writes `bytes` under `dir` as `<millis>-<size>-<tag>.json`. Best-effort
    /// and silent on failure beyond a logged line: a diagnostic that could
    /// abort a launch would be worse than the blank screen it exists to
    /// explain.
    fn save(dir: &Path, tag: &str, bytes: &[u8]) {
        if let Err(e) = std::fs::create_dir_all(dir) {
            tracing::warn!(target: "flags", "settings history: {}: {e}", dir.display());
            return;
        }
        let name = format!("{}-{}-{tag}.json", stamp_millis(), bytes.len());
        let path = dir.join(&name);
        match std::fs::write(&path, bytes) {
            Ok(()) => tracing::debug!(target: "flags", "settings history: wrote {name}"),
            Err(e) => tracing::warn!(target: "flags", "settings history: {}: {e}", path.display()),
        }
    }

    /// Called once per [`super::load_reporting`], whatever `dir()` names.
    /// Keeps the document this process actually used (tagged with which
    /// [`Source`] it came from, since a cache hit and a live fetch answering
    /// the same generation are not the same evidence), and separately fetches
    /// and decompresses the engine's own URL, saved under its own tag.
    pub fn record(dir: &Path, body: Option<&str>, source: &Source) {
        record_with(dir, body, source, fetch_engine_copy)
    }

    /// Split from [`record`] so the engine-side fetch can be swapped out in a
    /// test: this is a unit test, not an integration test, and it should not
    /// depend on this host's network reaching a real Roblox CDN to pass.
    fn record_with(dir: &Path, body: Option<&str>, source: &Source, fetch: impl FnOnce() -> Result<String, String>) {
        if let Some(body) = body {
            let tag = match source {
                Source::Explicit => "cordial-androidapp-explicit",
                Source::FreshCache => "cordial-androidapp-freshcache",
                Source::Fetched => "cordial-androidapp-fetched",
                Source::StaleCache => "cordial-androidapp-stalecache",
                Source::Nothing(_) => "cordial-androidapp-nothing",
                Source::EngineDocumentCached => "cordial-enginedoc-cached",
                Source::EngineDocumentFetched => "cordial-enginedoc-fetched",
            };
            save(dir, tag, body.as_bytes());
        }
        match fetch() {
            Ok(decompressed) => save(dir, "engine-googleandroidapp", decompressed.as_bytes()),
            Err(why) => tracing::warn!(target: "flags", "settings history: engine copy: {why}"),
        }
    }

    fn fetch_engine_copy() -> Result<String, String> {
        super::fetch_and_decompress(super::ENGINE_URL)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn save_names_the_file_with_timestamp_and_byte_size() {
            let dir = std::env::temp_dir().join("cordial-settings-history-test");
            let _ = std::fs::remove_dir_all(&dir);
            save(&dir, "sometag", b"12345");
            let entries: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(entries.len(), 1, "{entries:?}");
            let name = &entries[0];
            assert!(name.ends_with("-5-sometag.json"), "{name}");
            // The prefix before the byte count is a millisecond timestamp:
            // digits only, non-empty, so a reader can sort the directory by
            // filename and get chronological order for free.
            let millis = name.split('-').next().unwrap();
            assert!(!millis.is_empty() && millis.chars().all(|c| c.is_ascii_digit()), "{name}");
        }

        #[test]
        fn dir_reads_the_env_switch() {
            std::env::remove_var("CORDIAL_SETTINGS_HISTORY");
            assert_eq!(dir(), None);
            std::env::set_var("CORDIAL_SETTINGS_HISTORY", "/tmp/somewhere");
            assert_eq!(dir(), Some(PathBuf::from("/tmp/somewhere")));
            std::env::remove_var("CORDIAL_SETTINGS_HISTORY");
        }

        #[test]
        fn record_with_no_body_writes_nothing_for_the_cordial_side() {
            let dir = std::env::temp_dir().join("cordial-settings-history-test-nobody");
            let _ = std::fs::remove_dir_all(&dir);
            record_with(&dir, None, &Source::Fetched, || Err("no network in a unit test".into()));
            // No body and a failed engine fetch: nothing to save on either
            // side, so `save` is never called and the directory is never
            // even created -- a missing directory here is the pass case, not
            // an error to unwrap past.
            let entries: Vec<_> = std::fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            assert!(entries.is_empty(), "{entries:?}");
        }

        #[test]
        fn record_tags_the_cordial_side_document_with_its_source() {
            let dir = std::env::temp_dir().join("cordial-settings-history-test-tagged");
            let _ = std::fs::remove_dir_all(&dir);
            record_with(&dir, Some("{}"), &Source::StaleCache, || Err("no network in a unit test".into()));
            let entries: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(entries.len(), 1, "{entries:?}");
            assert!(entries[0].ends_with("-2-cordial-androidapp-stalecache.json"), "{}", entries[0]);
        }

        #[test]
        fn record_saves_the_engine_copy_under_its_own_tag_when_the_fetch_succeeds() {
            let dir = std::env::temp_dir().join("cordial-settings-history-test-enginecopy");
            let _ = std::fs::remove_dir_all(&dir);
            record_with(&dir, None, &Source::Fetched, || Ok(r#"{"applicationSettings":{}}"#.into()));
            let entries: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(entries.len(), 1, "{entries:?}");
            assert!(entries[0].ends_with("-engine-googleandroidapp.json"), "{}", entries[0]);
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn cordial_owned_keys_do_not_reach_roblox_settings() {
        // `CordialGraphicsBackend` asks Cordial whether to offer the engine a
        // Vulkan loader, which is a question the engine has no idea it is being
        // asked. It rides the flag layering for that machinery's precedence and
        // provenance, not because it is a FastFlag.
        assert!(!is_roblox_flag("CordialGraphicsBackend"));
        assert!(!is_roblox_flag(crate::graphics::KEY));
        // Roblox's own prefixes are untouched. `DFFlag...` matters most: it is
        // the one this file has a measured control for.
        for key in ["DFFlagRbxTransportUseRtcioRna", "FFlagDebugDisplayFPS", "FStringTest"] {
            assert!(is_roblox_flag(key), "{key}");
        }
    }
    use super::*;

    fn map(pairs: &[(&str, serde_json::Value)]) -> serde_json::Map<String, serde_json::Value> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    #[test]
    fn an_override_replaces_an_existing_flag() {
        let doc = r#"{"applicationSettings":{"DFFlagX":"True","FFlagY":"False"}}"#;
        let (out, n) = merge(doc, map(&[("DFFlagX", serde_json::json!(false))])).unwrap();
        assert_eq!(n, 1);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["applicationSettings"]["DFFlagX"], "false");
        // untouched flags survive
        assert_eq!(v["applicationSettings"]["FFlagY"], "False");
    }

    #[test]
    fn non_string_values_are_converted_rather_than_rejected() {
        // Roblox stores every value as a string, so a config file written with
        // a bare `7` or `true` has to work rather than be a silent no-op.
        let doc = r#"{"applicationSettings":{}}"#;
        let (out, _) =
            merge(doc, map(&[("FIntA", serde_json::json!(7)), ("FFlagB", serde_json::json!(true))])).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["applicationSettings"]["FIntA"], "7");
        assert_eq!(v["applicationSettings"]["FFlagB"], "true");
    }

    #[test]
    fn a_document_without_application_settings_is_refused() {
        assert!(merge(r#"{"nope":{}}"#, map(&[("FFlagX", serde_json::json!(1))])).is_err());
    }

    #[test]
    fn an_error_body_is_not_mistaken_for_settings() {
        // What the CDN actually returns for a bad application name. It is valid
        // JSON, so only the shape check distinguishes it.
        let err = r#"{"errors":[{"code":1,"message":"The application name is invalid."}]}"#;
        assert!(!plausible(err));
        assert!(plausible(r#"{"applicationSettings":{"FFlagX":"True"}}"#));
    }

    /// Exercises `load_base` rather than `load` on purpose. `load` merges the
    /// user's own overrides — since ADR-013 that is `<profile>/flags.json`, and
    /// before it `~/.config/cordial/flags.json` — so going through it would
    /// make this test read the developer's real profile and fail for anyone who
    /// has overrides, which is exactly what it did once one existed. The
    /// behaviour under test is path-versus-network, and that is `load_base`.
    #[test]
    fn engine_cache_path_never_collides_with_the_androidapp_cache_path() {
        // The two endpoints are now known to sometimes disagree (2026-09-24
        // finding), so a shared cache file would let one silently answer for
        // the other -- exactly the kind of "looks like a flag problem" bug
        // this module already warns about for a mismatched application name.
        assert_ne!(cache_path(), engine_cache_path());
    }

    #[test]
    fn an_explicit_path_bypasses_the_network() {
        let dir = std::env::temp_dir().join("cordial-cs-test");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        std::fs::write(&p, r#"{"applicationSettings":{}}"#).unwrap();
        let (body, source) = load_base(Some(p.to_str().unwrap()));
        assert_eq!(body.as_deref(), Some(r#"{"applicationSettings":{}}"#));
        assert!(matches!(source, Source::Explicit));
    }

    /// GitHub issue #21, reporter A: an unreadable `--client-settings` path
    /// used to come back as a bare `None`, identical to "the CDN was
    /// unreachable and there was no cache either" -- the two failures a
    /// launch log could not tell apart. `Source::Nothing` exists so it can.
    #[test]
    fn an_unreadable_explicit_path_says_why_rather_than_just_no() {
        let (body, source) = load_base(Some("/nonexistent/cordial-cs-test-path.json"));
        assert_eq!(body, None);
        match source {
            Source::Nothing(why) => assert!(why.contains("/nonexistent/cordial-cs-test-path.json")),
            _ => panic!("expected Source::Nothing, got a different source"),
        }
    }
}
