//! What a plugin declares about itself.
//!
//! `plugin.json`, beside the plugin's entry module:
//!
//! ```json
//! {
//!   "id": "fps-tweaks",
//!   "name": "FPS Tweaks",
//!   "version": "1.2.0",
//!   "entry": "main.ts",
//!   "capabilities": ["flags.read", "flags.write"],
//!   "dependencies": { "cordial-multi-instance": "^1.0.0" }
//! }
//! ```
//!
//! Capabilities are **requested**, not granted: nothing here decides what a plugin gets.
//!
//! An unrecognised capability name is an error. Skipping it would let a plugin built for a
//! newer Cordial install and then behave strangely.
//!
//! **`dependencies` names other Cordial plugins and nothing else**, not JavaScript packages. A
//! `deno.json` beside this file is Deno's business and Cordial neither reads nor validates it
//! ([ADR-014](../../../docs/adr/ADR-014-plugin-registry-and-unpacking.md)).

use crate::capability::Capability;
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// The module to run, if this plugin runs anything.
    ///
    /// **Its absence is what makes a plugin data** (a texture pack, a flag preset), with no `type`
    /// key that could disagree
    /// ([ADR-021](../../../docs/adr/ADR-021-everything-is-a-plugin.md)). The install prompt is
    /// gated on it too ([`crate::consent`]).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub entry: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// A semantic version, `major.minor.patch`.
    ///
    /// Optional on purpose: requiring it would make [`discover`] refuse every plugin installed
    /// before versions existed. An unversioned one loads but cannot be published or depended on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Other **Cordial plugins** this one needs, by id, each with a
    /// requirement. Never npm packages; see the module note.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dependencies: BTreeMap<String, String>,
    /// The settings Cordial renders as a preferences page (ADR-096). Declaring any is the whole
    /// signal that the plugin has a page.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preferences: Vec<crate::preferences::Declaration>,
    /// A picture above those settings, drawn from their answers (ADR-096).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<crate::preferences::Preview>,
}

/// A version requirement on another plugin, with the operator spelled out.
///
/// Only `=1.2.0` and `^1.2.0`. A bare `1.2.0` is refused, because npm reads it as exact and Cargo
/// as caret. Matching is `semver::VersionReq`'s, including that a requirement without a
/// pre-release does not match a pre-release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requirement {
    text: String,
    req: VersionReq,
}

impl Requirement {
    pub fn parse(text: &str) -> Result<Self, String> {
        let rest = text.strip_prefix('^').or_else(|| text.strip_prefix('=')).ok_or_else(|| {
            format!(
                "{text:?} does not say which versions it means; write \"={text}\" for that \
                     version exactly, or \"^{text}\" for versions compatible with it"
            )
        })?;
        // Requiring a whole version rules out `^1.2`, `>=1.0` and comma lists at once.
        Version::parse(rest).map_err(|e| format!("{text:?} is not a version requirement ({e})"))?;
        let req = VersionReq::parse(text).map_err(|e| format!("{text:?} is not a version requirement ({e})"))?;
        Ok(Requirement { text: text.to_string(), req })
    }

    pub fn matches(&self, version: &Version) -> bool {
        self.req.matches(version)
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

impl fmt::Display for Requirement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// One entry of a manifest's `dependencies`, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    pub id: String,
    pub req: Requirement,
}

impl Dependency {
    pub fn new(id: &str, req: &str) -> Result<Self, String> {
        if !is_valid_id(id) {
            return Err(format!("{id:?} is not a usable plugin id, so nothing can depend on it"));
        }
        Ok(Dependency {
            id: id.to_string(),
            req: Requirement::parse(req).map_err(|e| format!("dependency on {id:?}: {e}"))?,
        })
    }
}

impl fmt::Display for Dependency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.id, self.req)
    }
}

#[derive(Debug, Clone)]
pub struct Plugin {
    pub manifest: Manifest,
    pub dir: PathBuf,
    pub requested: BTreeSet<Capability>,
    /// The parsed `version`, absent for a plugin that declares none.
    pub version: Option<Version>,
    /// The parsed `dependencies`, in id order so an install plan built from
    /// two runs of the same manifest is the same plan.
    pub dependencies: Vec<Dependency>,
}

impl Plugin {
    /// Whether this plugin contains anything to run.
    ///
    /// Read off the manifest, never declared as a category, so a texture pack can gain an entry
    /// module later and keep its id and settings.
    pub fn has_code(&self) -> bool {
        !self.manifest.entry.is_empty()
    }

    /// The entry module, resolved inside the plugin's own directory. The
    /// manifest arrives with the plugin and is hostile, so
    /// `"../../../etc/shadow"` must not resolve, nor `"link/main.ts"` where `link` leads out: the
    /// folder holding the entry is what [`crate::sandbox`] shows the plugin and lets it import from.
    pub fn entry_path(&self) -> Result<PathBuf, String> {
        if self.manifest.entry.is_empty() {
            return Err(format!("{:?} declares no entry module, so there is nothing to run", self.manifest.id));
        }
        let entry = self.inside("entry", &self.manifest.entry)?;
        // One that does not resolve is not there to run, and fails as that.
        if let (Some(Ok(folder)), Ok(dir)) = (entry.parent().map(Path::canonicalize), self.dir.canonicalize()) {
            if !folder.starts_with(&dir) {
                return Err(format!("entry {:?} leads out of the plugin directory", self.manifest.entry));
            }
        }
        Ok(entry)
    }

    /// The preview file, resolved like [`Plugin::entry_path`] and for the same reason, or `None`
    /// when the plugin has none.
    pub fn preview_path(&self) -> Option<Result<PathBuf, String>> {
        self.manifest.preview.as_ref().map(|p| self.inside("preview", &p.file))
    }

    fn inside(&self, what: &str, rel: &str) -> Result<PathBuf, String> {
        let path = Path::new(rel);
        if path.is_absolute() || path.components().any(|c| c.as_os_str() == "..") {
            return Err(format!("{what} {rel:?} must be a path inside the plugin directory"));
        }
        Ok(self.dir.join(path))
    }
}

/// Plugin folders loaded from wherever they are, for development ("load unpacked").
///
/// `CORDIAL_UNPACKED_PLUGINS`, colon-separated; the launcher sets it in Developer mode. **Each
/// entry is one plugin's own folder**, not a folder of plugins. Being named confers no trust: it
/// parses through [`parse`] and starts with no grants (ADR-003).
pub fn unpacked_dirs() -> Vec<PathBuf> {
    let Some(raw) = std::env::var_os("CORDIAL_UNPACKED_PLUGINS") else {
        return Vec::new();
    };
    std::env::split_paths(&raw).filter(|p| !p.as_os_str().is_empty()).collect()
}

/// Parse the plugin in each of [`unpacked_dirs`], reporting and skipping what does not.
///
/// Separate from [`discover`] because callers rely on that answering only for the root passed.
pub fn discover_unpacked() -> Vec<Plugin> {
    let mut found = Vec::new();
    for dir in unpacked_dirs() {
        let path = dir.join("plugin.json");
        match std::fs::read_to_string(&path) {
            Err(e) => tracing::warn!(target: "plugins", "plugin: unpacked {} could not be read ({e})", path.display()),
            Ok(text) => match parse(&text, &dir) {
                Ok(p) => {
                    tracing::info!(target: "plugins", "plugin {}: loaded unpacked from {}", p.manifest.id, dir.display());
                    found.push(p);
                }
                Err(e) => tracing::warn!(target: "plugins", "plugin: unpacked {} is unusable ({e})", path.display()),
            },
        }
    }
    found
}

/// Where plugins are installed.
pub fn plugin_root() -> PathBuf {
    std::env::var_os("CORDIAL_PLUGIN_DIR").map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .unwrap_or_else(std::env::temp_dir)
            .join("cordial/plugins")
    })
}

/// Where first-party plugins ship, read-only beside the binary. `$CORDIAL_SYSTEM_PLUGIN_DIR`
/// overrides it, for packagers and tests. This is the one definition of the path.
pub fn system_plugin_root() -> PathBuf {
    if let Some(explicit) = std::env::var_os("CORDIAL_SYSTEM_PLUGIN_DIR") {
        return PathBuf::from(explicit);
    }
    // Derived from the running binary (`<prefix>/bin/..` to `<prefix>/share/cordial/plugins`), not
    // `/app`: the deb, rpm and Arch installs use other prefixes, and an AppImage mounts somewhere
    // new on every launch.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(prefix) = exe.parent().and_then(|bin| bin.parent()) {
            let beside = prefix.join("share/cordial/plugins");
            if beside.is_dir() {
                return beside;
            }
        }
    }
    // Flatpak last and still present: inside the sandbox the check above
    // already finds `/app/share/cordial/plugins`, and this keeps a build that
    // somehow runs the binary from elsewhere behaving as it always did.
    PathBuf::from("/app/share/cordial/plugins")
}

/// Whether a string may be used as a plugin id.
///
/// An id names directories (the install, and `<profile>/plugins/<id>/`) and keys the broker,
/// events and grants, so `..` and `/` fail here and nothing downstream sanitises it. One
/// definition on purpose, or two path checks would drift.
pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn parse(text: &str, dir: &Path) -> Result<Plugin, String> {
    let manifest: Manifest = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if manifest.id.is_empty() {
        return Err("id must not be empty".into());
    }
    if !is_valid_id(&manifest.id) {
        return Err(format!("id {:?} may only contain letters, digits, dashes and underscores", manifest.id));
    }
    let mut requested = BTreeSet::new();
    for name in &manifest.capabilities {
        match Capability::parse(name) {
            Some(c) => {
                requested.insert(c);
            }
            None => return Err(format!("unknown capability {name:?}")),
        }
    }
    // Refused with the plugin, not pruned, or its page would quietly miss a row.
    crate::preferences::check_all(&manifest.preferences)?;
    if let Some(preview) = &manifest.preview {
        if manifest.preferences.is_empty() {
            return Err(
                "a preview is drawn on the plugin's settings page, and this plugin declares no preferences".into()
            );
        }
        if preview.description.trim().is_empty() {
            return Err("the preview needs a description, for somebody who cannot see it".into());
        }
    }
    let version = match &manifest.version {
        Some(v) => Some(Version::parse(v).map_err(|e| format!("version {v:?} is not a semantic version ({e})"))?),
        None => None,
    };
    // `BTreeMap` iterates in key order, so the dependency list is sorted
    // without sorting it — which is what makes two runs of the resolver over
    // the same manifest produce the same install order.
    let mut dependencies = Vec::new();
    for (id, req) in &manifest.dependencies {
        dependencies.push(Dependency::new(id, req)?);
    }
    let plugin = Plugin { manifest, dir: dir.to_path_buf(), requested, version, dependencies };
    plugin.preview_path().transpose()?;
    Ok(plugin)
}

/// Every plugin under `root`, one subdirectory each. One that fails to parse is reported and
/// skipped.
///
/// **Ids must be unique across the root.** Grants, the broker and the event namespace (ADR-006)
/// are keyed by id, so a second claimant would inherit what was approved for the first. The first
/// in sorted directory order wins.
///
/// **A directory beginning with `.` is not looked at:** `unpack` stages installs in one, and a
/// half-written copy must stay invisible.
pub fn discover(root: &Path) -> Vec<Plugin> {
    let mut found = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return found;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| !p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with('.')))
        .collect();
    dirs.sort();

    for dir in dirs {
        let path = dir.join("plugin.json");
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        match parse(&text, &dir) {
            Ok(p) => {
                if !seen_ids.insert(p.manifest.id.clone()) {
                    tracing::warn!(
                        target: "plugins",
                        "plugin: {} claims id {:?}, already used by another plugin directory; skipping",
                        path.display(),
                        p.manifest.id
                    );
                    continue;
                }
                found.push(p)
            }
            Err(e) => tracing::warn!(target: "plugins", "plugin: {} is not loadable ({e})", path.display()),
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        PathBuf::from("/plugins/example")
    }

    #[test]
    fn a_manifest_parses_and_requests_capabilities() {
        let p = parse(r#"{"id":"fps","name":"FPS","entry":"main.ts","capabilities":["flags.read","log"]}"#, &dir())
            .unwrap();
        assert_eq!(p.manifest.id, "fps");
        assert!(p.requested.contains(&Capability::FlagsRead));
        assert!(p.requested.contains(&Capability::Log));
    }

    #[test]
    fn a_preview_is_a_file_of_the_plugins_own_on_a_page_that_exists() {
        let with = |file: &str, description: &str, preferences: &str| {
            parse(
                &format!(
                    r#"{{"id":"p","entry":"m.ts","preferences":[{preferences}],
                        "preview":{{"file":"{file}","description":"{description}"}}}}"#
                ),
                &dir(),
            )
        };
        let field = r#"{"key":"k","type":"bool","title":"K"}"#;
        let fine = with("art/card.svg", "A card", field).unwrap();
        assert_eq!(fine.preview_path(), Some(Ok(dir().join("art/card.svg"))));
        for file in ["../card.svg", "/etc/passwd", "art/../../card.svg"] {
            assert!(with(file, "A card", field).unwrap_err().contains("inside the plugin directory"));
        }
        assert!(with("card.svg", "A card", "").unwrap_err().contains("no preferences"));
        assert!(with("card.svg", " ", field).unwrap_err().contains("description"));
    }

    #[test]
    fn an_unknown_capability_is_refused_rather_than_skipped() {
        // Skipping would let a plugin built for a newer Cordial appear to
        // install and then misbehave.
        let e =
            parse(r#"{"id":"x","entry":"m.ts","capabilities":["flags.read","process.spawn"]}"#, &dir()).unwrap_err();
        assert!(e.contains("process.spawn"), "{e}");
    }

    #[test]
    fn an_entry_cannot_escape_the_plugin_directory() {
        for bad in ["../../../etc/shadow", "/etc/shadow", "sub/../../out.ts"] {
            let p = parse(
                &format!(r#"{{"id":"x","entry":{},"capabilities":[]}}"#, serde_json::to_string(bad).unwrap()),
                &dir(),
            )
            .unwrap();
            assert!(p.entry_path().is_err(), "{bad} should have been refused");
        }
    }

    /// The folder holding the entry is bound into the sandbox, so neither a linked folder nor `.`,
    /// whose parent is the folder of every plugin, may move it.
    #[test]
    fn an_entry_cannot_move_the_folder_the_sandbox_shows() {
        let root = std::env::temp_dir().join(format!("cordial-entry-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("p");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(root.join("main.ts"), "").unwrap();
        std::os::unix::fs::symlink(&root, dir.join("out")).unwrap();
        std::os::unix::fs::symlink("src", dir.join("in")).unwrap();
        // The plugin's own folder may be a link, which is how one is tested unpackaged.
        std::os::unix::fs::symlink(&dir, root.join("linked")).unwrap();
        for dir in [dir, root.join("linked")] {
            let entry = |e: &str| parse(&format!(r#"{{"id":"x","entry":"{e}"}}"#), &dir).unwrap().entry_path();
            for bad in ["out/main.ts", "."] {
                assert!(entry(bad).is_err(), "{bad} should have been refused");
            }
            for good in ["main.ts", "src/main.ts", "in/main.ts"] {
                assert_eq!(entry(good).unwrap(), dir.join(good));
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_normal_entry_resolves_inside_the_directory() {
        let p = parse(r#"{"id":"x","entry":"src/main.ts","capabilities":[]}"#, &dir()).unwrap();
        assert_eq!(p.entry_path().unwrap(), dir().join("src/main.ts"));
    }

    #[test]
    fn ids_are_restricted_to_boring_characters() {
        assert!(parse(r#"{"id":"../evil","entry":"m.ts"}"#, &dir()).is_err());
        assert!(parse(r#"{"id":"","entry":"m.ts"}"#, &dir()).is_err());
        assert!(parse(r#"{"id":"ok-name_1","entry":"m.ts"}"#, &dir()).is_ok());
    }

    #[test]
    fn an_id_can_never_be_a_path() {
        // `settings.rs` joins an id onto a profile directory, so this check is
        // load-bearing beyond tidiness: every one of these would escape the
        // plugin's own namespace if it were ever accepted as an id.
        for bad in ["..", ".", "../other", "a/b", "/etc", "a.b", ""] {
            assert!(!is_valid_id(bad), "{bad:?} must not be a usable plugin id");
        }
        assert!(is_valid_id("flag-inspector"));
        assert!(is_valid_id("ok-name_1"));
    }

    #[test]
    fn capabilities_may_be_omitted_entirely() {
        let p = parse(r#"{"id":"quiet","entry":"m.ts"}"#, &dir()).unwrap();
        assert!(p.requested.is_empty());
    }

    #[test]
    fn a_duplicate_plugin_id_across_directories_is_refused_not_merged() {
        // A second directory claiming an id would inherit the first's event types and grants.
        let root = std::env::temp_dir().join("cordial-manifest-duplicate-id-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("aaa-first")).unwrap();
        std::fs::create_dir_all(root.join("zzz-second")).unwrap();
        std::fs::write(
            root.join("aaa-first/plugin.json"),
            r#"{"id":"flag-manager","entry":"main.ts","capabilities":["log"]}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("zzz-second/plugin.json"),
            r#"{"id":"flag-manager","entry":"main.ts","capabilities":["flags.write"]}"#,
        )
        .unwrap();

        let found = discover(&root);
        assert_eq!(found.len(), 1, "the duplicate must be skipped, not merged or duplicated");
        // Sorted directory order means "aaa-first" is discovered before
        // "zzz-second", so its request set (log only) is the one that wins.
        assert!(found[0].requested.contains(&Capability::Log));
        assert!(!found[0].requested.contains(&Capability::FlagsWrite));

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_version_and_dependencies_parse() {
        let p = parse(
            r#"{"id":"a","entry":"m.ts","version":"1.2.3",
                "dependencies":{"b":"^1.0.0","c":"=2.0.0"}}"#,
            &dir(),
        )
        .unwrap();
        assert_eq!(p.version.unwrap(), Version::new(1, 2, 3));
        assert_eq!(p.dependencies.len(), 2);
        assert_eq!(p.dependencies[0].id, "b");
        assert!(p.dependencies[0].req.matches(&Version::new(1, 4, 0)));
        assert!(!p.dependencies[0].req.matches(&Version::new(2, 0, 0)));
        assert!(p.dependencies[1].req.matches(&Version::new(2, 0, 0)));
        assert!(!p.dependencies[1].req.matches(&Version::new(2, 0, 1)));
    }

    #[test]
    fn a_bare_version_requirement_is_refused_rather_than_guessed() {
        // npm and Cargo read a bare version differently, so an author must be told.
        let e = parse(r#"{"id":"a","entry":"m.ts","dependencies":{"b":"1.2.0"}}"#, &dir()).unwrap_err();
        assert!(e.contains("=1.2.0") && e.contains("^1.2.0"), "{e}");
    }

    #[test]
    fn a_requirement_language_larger_than_two_operators_is_refused() {
        for bad in [">=1.0.0", "~1.2.0", "*", "^1.2", "^1.0.0, <2.0.0", "latest"] {
            let text = format!(
                r#"{{"id":"a","entry":"m.ts","dependencies":{{"b":{}}}}}"#,
                serde_json::to_string(bad).unwrap()
            );
            assert!(parse(&text, &dir()).is_err(), "{bad:?} should not be a requirement");
        }
    }

    #[test]
    fn a_dependency_id_is_held_to_the_same_rules_as_a_plugin_id() {
        // A dependency id becomes a directory name at install time, by way of
        // the index. Checking it here means the resolver never carries a
        // string that `plugin_root().join(id)` could not safely take.
        assert!(parse(r#"{"id":"a","entry":"m.ts","dependencies":{"../evil":"^1.0.0"}}"#, &dir()).is_err());
    }

    #[test]
    fn a_plugin_without_a_version_still_loads() {
        // Refusing these would make every plugin installed before versions vanish.
        let p = parse(r#"{"id":"old","entry":"m.ts"}"#, &dir()).unwrap();
        assert!(p.version.is_none());
        assert!(p.dependencies.is_empty());
    }

    #[test]
    fn a_staging_directory_is_not_discovered_as_a_plugin() {
        // Without the dot filter an interrupted install is a loadable plugin with a truncated
        // entry module.
        let root = std::env::temp_dir().join("cordial-manifest-staging-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".half-written-1234")).unwrap();
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::fs::write(
            root.join(".half-written-1234/plugin.json"),
            r#"{"id":"half-written","entry":"main.ts","capabilities":["log"]}"#,
        )
        .unwrap();
        std::fs::write(root.join("real/plugin.json"), r#"{"id":"real","entry":"main.ts","capabilities":["log"]}"#)
            .unwrap();

        let found = discover(&root);
        assert_eq!(found.len(), 1, "only the finished plugin should be found");
        assert_eq!(found[0].manifest.id, "real");

        std::fs::remove_dir_all(&root).unwrap();
    }
}
