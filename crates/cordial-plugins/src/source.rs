//! Where an index's bytes come from, so a local checkout and a future HTTPS fetch look the same
//! to readers.
//!
//! [ADR-014](../../../docs/adr/ADR-014-plugin-registry-and-unpacking.md) does not say who hosts
//! an index, so this crate adds no HTTP client. [`LocalFileSource`] is real use, not a stub: a
//! `git clone` of an index pointed at directly.

use crate::registry::Entry;
use std::fmt;
use std::path::PathBuf;

/// Why a source could not produce what was asked of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Read the thing, but something about the filesystem or transport
    /// itself failed — not "it is not there", which is [`Refusal::NotFound`].
    Io(String),
    /// The index, signature or archive is not there. Apart from `Io` because a missing
    /// `index.json.minisig` is routine.
    NotFound(String),
    /// What was asked for could not even be turned into a request — an entry
    /// whose `url` has no usable file name, for instance.
    Invalid(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Io(m) => f.write_str(m),
            Refusal::Invalid(m) => f.write_str(m),
            Refusal::NotFound(m) => write!(f, "not found: {m}"),
        }
    }
}

/// An index document exactly as a source handed it over.
///
/// [`crate::sign::verify`] hashes these exact bytes of `json`, so no source may re-encode or
/// reformat them. `signature` is the detached minisign text, when there is one.
#[derive(Debug, Clone)]
pub struct Fetched {
    pub json: String,
    pub signature: Option<String>,
}

/// Where an index, and the archives it lists, can be fetched from. No listing, search or
/// authentication: those depend on a host that does not exist yet.
pub trait IndexSource: fmt::Debug {
    /// A short name for this source, shown beside what it lists: a listing must not read as an
    /// endorsement (ADR-014).
    fn describe(&self) -> String;

    /// The index document, and its detached signature if one exists. A missing signature is not a
    /// refusal here; whoever opens the index against a key decides
    /// ([`crate::marketplace::open`]).
    fn fetch_index(&self) -> Result<Fetched, Refusal>;

    /// The bytes of `entry`'s distribution archive. Never trusted on their own:
    /// [`crate::unpack::install`] checks them against `entry.hash` before decompressing.
    fn fetch_archive(&self, entry: &Entry) -> Result<Vec<u8>, Refusal>;
}

/// A directory holding `index.json`, an optional `index.json.minisig`, and `archives/` with each
/// entry's `.tar.zst` under the file name its `url` ends in. Works offline, for a cloned tap or a
/// directory from someone the user trusts.
#[derive(Debug, Clone)]
pub struct LocalFileSource {
    root: PathBuf,
}

impl LocalFileSource {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        LocalFileSource { root: root.into() }
    }

    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// Where `entry`'s archive would live here. **Only the last segment of `entry.url` is used**,
    /// and checked, so a crafted `..` or `/` cannot leave `archives/` (as
    /// [`crate::unpack::extract_into`] does for paths inside archives).
    fn archive_path(&self, entry: &Entry) -> Result<PathBuf, Refusal> {
        let name = entry.url.rsplit('/').next().unwrap_or("");
        if name.is_empty() || name == "." || name == ".." || name.contains('/') {
            return Err(Refusal::Invalid(format!("{:?} has no file name a local mirror could look up", entry.url)));
        }
        Ok(self.root.join("archives").join(name))
    }
}

impl IndexSource for LocalFileSource {
    fn describe(&self) -> String {
        format!("local index at {}", self.root.display())
    }

    fn fetch_index(&self) -> Result<Fetched, Refusal> {
        let index_path = self.root.join("index.json");
        let json = std::fs::read_to_string(&index_path)
            .map_err(|e| Refusal::NotFound(format!("{}: {e}", index_path.display())))?;
        let sig_path = self.root.join("index.json.minisig");
        let signature = match std::fs::read_to_string(&sig_path) {
            Ok(s) => Some(s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(Refusal::Io(format!("{}: {e}", sig_path.display()))),
        };
        Ok(Fetched { json, signature })
    }

    fn fetch_archive(&self, entry: &Entry) -> Result<Vec<u8>, Refusal> {
        let path = self.archive_path(entry)?;
        std::fs::read(&path).map_err(|e| Refusal::NotFound(format!("{}: {e}", path.display())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{ContentHash, Index};
    use crate::scratch;

    const ONE_ENTRY: &str = r#"{"format":1,"plugins":[{"id":"p","version":"1.0.0","capabilities":[],"dependencies":{},"url":"https://example.invalid/p-1.0.0.tar.zst","hash":"sha256:0e5751c026e543b2e8ab2eb06099daa1d1e5df47778f7787faab45cdf12fe3a8"}]}"#;

    #[test]
    fn a_local_source_reads_its_index_and_reports_no_signature_when_there_is_none() {
        let dir = scratch("index-only");
        std::fs::write(dir.join("index.json"), ONE_ENTRY).unwrap();
        let source = LocalFileSource::new(&dir);
        let fetched = source.fetch_index().unwrap();
        assert_eq!(fetched.json, ONE_ENTRY);
        assert!(fetched.signature.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_local_source_reads_a_signature_beside_the_index_when_one_exists() {
        let dir = scratch("index-and-sig");
        std::fs::write(dir.join("index.json"), ONE_ENTRY).unwrap();
        std::fs::write(dir.join("index.json.minisig"), "untrusted comment: x\nAAAA\ntrusted comment: y\nBBBB\n")
            .unwrap();
        let fetched = LocalFileSource::new(&dir).fetch_index().unwrap();
        assert!(fetched.signature.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_index_is_reported_as_not_found_rather_than_a_bare_io_error() {
        let dir = scratch("missing");
        let e = LocalFileSource::new(&dir).fetch_index().unwrap_err();
        assert!(matches!(e, Refusal::NotFound(_)), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_archive_is_looked_up_by_the_file_name_the_url_ends_in() {
        let dir = scratch("archive");
        std::fs::create_dir_all(dir.join("archives")).unwrap();
        std::fs::write(dir.join("archives/p-1.0.0.tar.zst"), b"pretend archive bytes").unwrap();
        let index = Index::parse_unverified(ONE_ENTRY).unwrap();
        let entry = &index.entries[0];
        let bytes = LocalFileSource::new(&dir).fetch_archive(entry).unwrap();
        assert_eq!(bytes, b"pretend archive bytes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_url_engineered_to_escape_the_archives_directory_is_refused_not_followed() {
        let dir = scratch("escape");
        std::fs::create_dir_all(&dir).unwrap();
        // Built by hand, since `Index::parse_unverified` already refuses non-https: the source's
        // own defence must hold without it.
        let entry = Entry {
            id: "p".into(),
            name: "P".into(),
            version: semver::Version::new(1, 0, 0),
            capabilities: Default::default(),
            dependencies: Vec::new(),
            url: "https://example.invalid/../../../../etc/passwd".into(),
            hash: ContentHash::of(b"x"),
        };
        let e = LocalFileSource::new(&dir).fetch_archive(&entry).unwrap_err();
        assert!(matches!(e, Refusal::NotFound(_)), "{e}: took the last segment, did not escape");
        // And a url with no trailing segment at all is refused outright.
        let mut entry2 = entry.clone();
        entry2.url = "https://example.invalid/".into();
        assert!(matches!(LocalFileSource::new(&dir).fetch_archive(&entry2), Err(Refusal::Invalid(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
