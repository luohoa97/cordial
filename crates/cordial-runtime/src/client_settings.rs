//! Roblox's client settings: the FastFlag set the engine runs on.
//!
//! On Android the *application* fetches this and passes it to
//! `NativeGLInterface.nativeInitClientSettings`, so that is Cordial's job. The
//! engine also fetches it itself about every two minutes, which costs overrides
//! (see [`apply_overrides`]).
//!
//! `nativeInitClientSettings(String, String, String)` returns **0 on success**
//! and 1 for a document it cannot use. The document goes in the *first* argument
//! with its `applicationSettings` wrapper. The second takes an overrides document
//! (`docs/analysis/handover.md`) and is left empty, as is the third, whose
//! meaning is not established.
//!
//! The engine's `FLog`, in `appData/logs/*.log`, is the best diagnostic there is.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Roblox's settings CDN, application `AndroidApp`. Used with
/// `CORDIAL_ENGINE_SETTINGS=0`; the default is [`ENGINE_URL`].
const URL: &str = "https://clientsettingscdn.roblox.com/v2/settings/application/AndroidApp";

/// The URL the engine's own reloader asks for, and **the default fetch**. A live
/// rollout can make the `AndroidApp` document render a grey screen while this one
/// reaches Landing (`docs/analysis/log-startup.md`, "wrong settings document").
/// `CORDIAL_ENGINE_SETTINGS=0` reverts to [`URL`].
const ENGINE_URL: &str = "https://clientsettingscdn.roblox.com/v2/settings-compressed/application/GoogleAndroidApp.zst";

/// How long a cached copy is used before refetching.
const MAX_AGE: Duration = Duration::from_secs(6 * 60 * 60);

/// With no saved copy, how often the document is asked for before the launch gives
/// up (ADR-109), and the time after which no new attempt starts.
const ATTEMPTS: u32 = 3;
const RETRY_WINDOW: Duration = Duration::from_secs(15);

/// How long a launch with a saved copy waits for a newer one (ADR-109).
const QUICK: Duration = Duration::from_secs(3);

/// `attempt` again after a pause that doubles from `pause`, up to [`ATTEMPTS`].
fn retrying(pause: Duration, mut attempt: impl FnMut() -> Result<String, String>) -> Result<String, String> {
    let start = std::time::Instant::now();
    let mut result = attempt();
    for n in 1..ATTEMPTS {
        let Err(why) = &result else { break };
        if start.elapsed() >= RETRY_WINDOW {
            break;
        }
        tracing::warn!(target: "flags", "client settings: {why}; trying again");
        std::thread::sleep(pause * (1 << (n - 1)));
        result = attempt();
    }
    result
}

fn cache_path() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cordial/clientsettings.json")
}

/// Where a document fetched from [`ENGINE_URL`] is cached, kept separate
/// from [`cache_path`] because the two endpoints' documents can differ.
fn engine_cache_path() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cordial/enginesettings.json")
}

/// GET `url` and decompress the zstd stream to UTF-8, giving up after `limit` if
/// there is one.
fn fetch_and_decompress(url: &str, limit: Option<Duration>) -> Result<String, String> {
    let raw = match limit {
        None => cordial_update::http::get_bytes(url).map_err(|e| e.to_string())?,
        Some(limit) => {
            let answer = cordial_update::http::get_within(url, limit).map_err(|e| e.to_string())?;
            if !(200..300).contains(&answer.status) {
                return Err(format!("{url} answered with status {}", answer.status));
            }
            answer.body
        }
    };
    let decompressed = zstd::stream::decode_all(std::io::Cursor::new(raw)).map_err(|e| format!("zstd decode: {e}"))?;
    String::from_utf8(decompressed).map_err(|e| format!("not utf-8: {e}"))
}

/// [`ENGINE_URL`]'s document. As in [`fetch`], an error body is a failure, so that
/// it is never cached.
fn fetch_engine(limit: Option<Duration>) -> Result<String, String> {
    let body = fetch_and_decompress(ENGINE_URL, limit)?;
    if plausible(&body) {
        Ok(body)
    } else {
        Err(format!("{ENGINE_URL} answered with something that is not a settings document"))
    }
}

type Fetch = fn(Option<Duration>) -> Result<String, String>;

/// The engine's document: a fresh copy, else a download. With an older copy saved,
/// the launch waits [`QUICK`] for the download, then starts with that copy while a
/// thread fetches the new one for next time. No fallback to the `AndroidApp` cache:
/// it holds the *other* document.
fn engine_document(cache: &Path, fetch: Fetch) -> (Option<String>, Source) {
    if let Some(body) = fresh(cache) {
        return (Some(body), Source::EngineDocumentCached);
    }
    let stale = cached(cache);
    let fetched = match stale {
        Some(_) => fetch(Some(QUICK)),
        None => retrying(Duration::from_secs(1), || fetch(None)),
    };
    match (fetched, stale) {
        (Ok(body), _) => {
            save(cache, &body);
            (Some(body), Source::EngineDocumentFetched)
        }
        (Err(why), Some(old)) => {
            tracing::info!(target: "flags", "client settings: {why}; using the saved copy");
            let cache = cache.to_path_buf();
            std::thread::spawn(move || match fetch(None) {
                Ok(body) => save(&cache, &body),
                Err(why) => tracing::debug!(target: "flags", "client settings: not refreshed: {why}"),
            });
            (Some(old), Source::EngineDocumentStale)
        }
        (Err(why), None) => (None, Source::Nothing(why)),
    }
}

fn fresh(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let age = SystemTime::now().duration_since(meta.modified().ok()?).ok()?;
    (age < MAX_AGE).then(|| cached(path))?
}

/// The cached document whatever its age, or `None` if the engine could not use it:
/// an empty one crashes every launch until it is refetched
/// (`docs/analysis/flag-init.md`).
fn cached(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().filter(|body| plausible(body))
}

/// Keep `body` for the next launch, best effort. Renamed into place, so a full disk
/// leaves the old copy and not half of the new one.
fn save(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = crate::roblox_theme::write_beside(path, body).and_then(|new| std::fs::rename(new, path)) {
        let _ = std::fs::remove_file(crate::roblox_theme::beside(path));
        tracing::warn!(target: "flags", "client settings: {} was not saved: {e}", path.display());
    }
}

/// A whole settings document, rather than part of one or the CDN's well-formed JSON
/// error body, which if cached would read as a flag problem for hours.
fn plausible(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body).is_ok_and(|doc| doc["applicationSettings"].is_object())
}

/// Where the document handed to the engine came from, or why there is none, so a
/// launch log can tell an unreadable path from a failed fetch (#21,
/// `docs/analysis/flag-init.md` §50).
pub enum Source {
    /// `--client-settings <path>`, and it read.
    Explicit,
    /// `CORDIAL_ENGINE_SETTINGS=0`'s on-disk cache ([`cache_path`]), still
    /// inside `MAX_AGE`.
    FreshCache,
    /// `CORDIAL_ENGINE_SETTINGS=0`, live fetch from [`URL`].
    Fetched,
    /// `CORDIAL_ENGINE_SETTINGS=0`: the fetch failed and a stale cache answered in
    /// its place.
    StaleCache,
    /// Nothing did, and this is why. A launch stops here, as the engine crashes
    /// on an empty document (ADR-109).
    Nothing(String),
    /// The default: [`ENGINE_URL`]'s document, fresh from its own cache
    /// ([`engine_cache_path`]).
    EngineDocumentCached,
    /// The default, fetched now.
    EngineDocumentFetched,
    /// The same, when the fetch failed and its stale cache answered.
    EngineDocumentStale,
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
            Source::EngineDocumentStale => write!(f, "engine document, stale cache, fetch failed"),
            Source::Nothing(why) => write!(f, "nothing: {why}"),
        }
    }
}

/// The client settings document, from cache when fresh and from Roblox otherwise.
/// `None` if there is none, which `bootstrap::install` stops the launch for.
pub fn load(explicit: Option<&str>) -> Option<String> {
    load_reporting(explicit).0
}

/// As [`load`], but also says where the document came from. Timed, because on the
/// default path it runs inside the engine's `bootstrapTheApp` callback, so the
/// engine waits on it.
pub fn load_reporting(explicit: Option<&str>) -> (Option<String>, Source) {
    let start = std::time::Instant::now();
    let (body, source) = load_base(explicit);
    let elapsed = start.elapsed();
    tracing::info!(target: "flags", "client settings: load_base took {}ms ({source})", elapsed.as_millis());
    if let Some(dir) = history::dir() {
        history::record(&dir, body.as_deref(), &source);
    }
    (body.map(apply_overrides), source)
}

fn load_base(explicit: Option<&str>) -> (Option<String>, Source) {
    if let Some(path) = explicit {
        return match std::fs::read_to_string(path) {
            Ok(body) => (Some(body), Source::Explicit),
            // Warned here too: most callers use `load()`, which drops the
            // `Source`.
            Err(e) => {
                let why = format!("--client-settings {path}: {e}");
                tracing::warn!(target: "flags", "client settings: {why}");
                (None, Source::Nothing(why))
            }
        };
    }
    // The document the engine itself asks for; see [`ENGINE_URL`].
    if std::env::var("CORDIAL_ENGINE_SETTINGS").as_deref() != Ok("0") {
        return engine_document(&engine_cache_path(), fetch_engine);
    }

    // CORDIAL_ENGINE_SETTINGS=0: the `AndroidApp` endpoint, the escape hatch,
    // with a cache of its own.
    let cache = cache_path();
    if let Some(body) = fresh(&cache) {
        return (Some(body), Source::FreshCache);
    }
    let fetched = match cached(&cache) {
        Some(_) => fetch(),
        None => retrying(Duration::from_secs(1), fetch),
    };
    match fetched {
        Ok(body) => {
            save(&cache, &body);
            (Some(body), Source::Fetched)
        }
        // A stale copy beats nothing when the network is down.
        Err(why) => match cached(&cache) {
            Some(body) => (Some(body), Source::StaleCache),
            None => (None, Source::Nothing(why)),
        },
    }
}

/// Keys in the flag layers that belong to Cordial rather than Roblox.
const CORDIAL_KEY_PREFIX: &str = "Cordial";

/// Whether a resolved key is Roblox's to receive.
pub(crate) fn is_roblox_flag(key: &str) -> bool {
    !key.starts_with(CORDIAL_KEY_PREFIX)
}

/// Merge every layer of flag overrides into the settings document; layering is in
/// [`crate::flags`]. `nativePreloadFlagOverrides` does *not* do this, despite the
/// name.
///
/// **A `DF*` override alone lasts seconds**: the engine's own fetch reapplies
/// Roblox's value over every `DF*` key its document contains, at each refresh.
/// [`crate::flag_reapply`] hands the document over again (ADR-051,
/// `docs/analysis/flag-init.md` §47).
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

/// The resolved flags that are Roblox's to receive. Cordial's own keys ride the
/// same layering but must stay out of Roblox's document, where an unknown name is
/// silently ignored and looks like a flag that works.
fn roblox_overrides(
    resolved: &std::collections::BTreeMap<String, crate::flags::Resolved>,
) -> serde_json::Map<String, serde_json::Value> {
    let mut flags = resolved
        .iter()
        .filter(|(k, _)| is_roblox_flag(k))
        .map(|(k, r)| (k.clone(), serde_json::Value::String(r.value.clone())))
        .collect();
    crate::frame_cap::note_asked(resolved);
    crate::frame_cap::lift(&mut flags);
    flags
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

/// The document to re-apply: the base plus the profile's current overrides, read
/// afresh so an edit made while running is kept.
///
/// `Ok(None)` if nothing above the built-in defaults contributes a Roblox flag,
/// unless `force`, for a caller that just *removed* overrides. The base is the
/// cached document, so a key Roblox changed since startup reverts to the older
/// value.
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

/// Returns the reason on failure, for `Source::Nothing`. Uses
/// `cordial_update::http` for its timeouts (without them a silent CDN holds the
/// launch) and `url_policy`'s host-locked redirects.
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

/// `CORDIAL_SETTINGS_HISTORY=<dir>`: keep every settings document seen, for
/// asking what changed with a rollout. `fetch_engine_copy` is our own request to
/// the engine's URL, not its traffic (ADR-001), so check it against the payload
/// size the engine logs.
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

    /// Writes `bytes` as `<millis>-<size>-<tag>.json`. Best-effort: a diagnostic
    /// must not abort a launch.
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

    /// Keeps the document this process used, tagged with its [`Source`], and
    /// separately the engine URL's, under its own tag.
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
                Source::EngineDocumentStale => "cordial-enginedoc-stalecache",
            };
            save(dir, tag, body.as_bytes());
        }
        match fetch() {
            Ok(decompressed) => save(dir, "engine-googleandroidapp", decompressed.as_bytes()),
            Err(why) => tracing::warn!(target: "flags", "settings history: engine copy: {why}"),
        }
    }

    fn fetch_engine_copy() -> Result<String, String> {
        super::fetch_and_decompress(super::ENGINE_URL, None)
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
            // SAFETY: test only, see ADR-036.
            unsafe { std::env::remove_var("CORDIAL_SETTINGS_HISTORY") };
            assert_eq!(dir(), None);
            // SAFETY: test only, see ADR-036.
            unsafe { std::env::set_var("CORDIAL_SETTINGS_HISTORY", "/tmp/somewhere") };
            assert_eq!(dir(), Some(PathBuf::from("/tmp/somewhere")));
            // SAFETY: test only, see ADR-036.
            unsafe { std::env::remove_var("CORDIAL_SETTINGS_HISTORY") };
        }

        #[test]
        fn record_with_no_body_writes_nothing_for_the_cordial_side() {
            let dir = std::env::temp_dir().join("cordial-settings-history-test-nobody");
            let _ = std::fs::remove_dir_all(&dir);
            record_with(&dir, None, &Source::Fetched, || Err("no network in a unit test".into()));
            // Nothing to save on either side, so the directory is never created.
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
        // Rides the flag layering without being a FastFlag.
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

    /// What a full disk leaves of a plain write. Used, it crashes the engine.
    #[test]
    fn an_empty_or_cut_cache_counts_as_missing() {
        let dir = std::env::temp_dir().join(format!("cordial-cs-cut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cache = dir.join("enginesettings.json");
        let whole = r#"{"applicationSettings":{"FFlagX":"True"}}"#;
        for (body, usable) in [(whole, true), ("", false), (&whole[..30], false)] {
            std::fs::write(&cache, body).unwrap();
            assert_eq!(fresh(&cache).is_some(), usable, "{body:?}");
            assert_eq!(cached(&cache).is_some(), usable, "{body:?}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_save_that_fails_keeps_the_old_copy() {
        let dir = std::env::temp_dir().join(format!("cordial-cs-save-{}", std::process::id()));
        let cache = dir.join("cordial/enginesettings.json");
        let (old, new) = (r#"{"applicationSettings":{"A":"1"}}"#, r#"{"applicationSettings":{"A":"2"}}"#);
        save(&cache, old);
        assert_eq!(fresh(&cache).as_deref(), Some(old));

        // A directory where the new copy goes, which stops root as well.
        let blocker = crate::roblox_theme::beside(&cache);
        std::fs::create_dir(&blocker).unwrap();
        save(&cache, new);
        assert_eq!(fresh(&cache).as_deref(), Some(old));

        std::fs::remove_dir(&blocker).unwrap();
        save(&cache, new);
        assert_eq!(fresh(&cache).as_deref(), Some(new));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_download_is_retried_a_few_times() {
        let mut calls = 0;
        let got = retrying(Duration::ZERO, || {
            calls += 1;
            if calls == 2 {
                Ok("doc".into())
            } else {
                Err("timeout".into())
            }
        });
        assert_eq!(got.as_deref(), Ok("doc"));

        let mut calls = 0;
        let got = retrying(Duration::ZERO, || {
            calls += 1;
            Err(format!("timeout {calls}"))
        });
        assert_eq!(got, Err(format!("timeout {ATTEMPTS}")));
    }

    #[test]
    fn a_slow_download_leaves_the_saved_copy_and_refreshes_it_behind() {
        const OLD: &str = r#"{"applicationSettings":{"A":"1"}}"#;
        const NEW: &str = r#"{"applicationSettings":{"A":"2"}}"#;
        let dir = std::env::temp_dir().join(format!("cordial-cs-slow-{}", std::process::id()));
        let cache = dir.join("enginesettings.json");
        save(&cache, OLD);
        let old = SystemTime::now() - MAX_AGE * 2;
        std::fs::File::options().write(true).open(&cache).unwrap().set_modified(old).unwrap();

        let (body, source) = engine_document(&cache, |limit| match limit {
            Some(_) => Err("timeout".into()),
            None => Ok(NEW.into()),
        });
        assert_eq!(body.as_deref(), Some(OLD));
        assert!(matches!(source, Source::EngineDocumentStale));
        for _ in 0..500 {
            if fresh(&cache).as_deref() == Some(NEW) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(fresh(&cache).as_deref(), Some(NEW));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn engine_cache_path_never_collides_with_the_androidapp_cache_path() {
        // The two documents can disagree, so they must not share a cache file.
        assert_ne!(cache_path(), engine_cache_path());
    }

    /// Uses `load_base`, not `load`, which would merge the developer's real
    /// overrides into the test.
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

    /// An unreadable `--client-settings` path must say why, not look like an
    /// unreachable CDN (#21).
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
