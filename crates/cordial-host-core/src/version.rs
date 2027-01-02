//! What version this is, and which build of it.
//!
//! **Two facts, not one.** The version is the manifest's and is what releases
//! are compared by. The commit is provenance, for a bug report and nothing
//! else.
//!
//! [`GIT_SHA`] is `option_env!` on purpose: an AUR source package, a vendored
//! build and the Flatpak's `type: dir` source have no usable `.git` and must
//! still compile.

/// The version. `Cargo.toml`'s, always, and the only thing that may be compared.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The commit this was built from, with `-dirty` when the tree had uncommitted
/// changes, so quote it whole in a report. `None` on a release and where there
/// was no git.
pub const GIT_SHA: Option<&str> = commit_from(option_env!("CORDIAL_GIT_SHA"));

/// An empty stamp is no commit. The packaging scripts export one at a release
/// tag, and cargo hands its own environment to rustc, so `option_env!` sees
/// `Some("")` there whatever `build.rs` does: "0.37.0 ()", and Nightly.
const fn commit_from(stamp: Option<&str>) -> Option<&str> {
    match stamp {
        Some(sha) if !sha.is_empty() => Some(sha),
        _ => None,
    }
}

/// What this is, under what licence, and where it came from. Compiled into every
/// binary that links this crate, so `strings` answers for a build that arrived
/// without its repository.
///
/// **A notice, not a watermark.** Nothing reads it back and stripping it breaks
/// nothing (AGENTS.md rules out integrity marks).
pub const NOTICE: &str =
    concat!("Cordial ", env!("CARGO_PKG_VERSION"), " — GPL-3.0-or-later — https://github.com/luohoa97/cordial");

/// Version and provenance together, for a title bar or a bug report.
///
/// `0.11.0 (0fdbb44a1)` with a git, `0.11.0` without. Never a third shape: the
/// parenthesis is what stops the commit reading as part of the number.
pub fn full() -> String {
    match GIT_SHA {
        Some(sha) => format!("{VERSION} ({sha})"),
        None => VERSION.to_string(),
    }
}

/// The running program's GNU build id in hex, which says which release's symbol
/// file names its addresses (ADR-110).
pub fn build_id() -> Option<String> {
    unsafe extern "C" fn first(info: *mut libc::dl_phdr_info, _: usize, data: *mut libc::c_void) -> libc::c_int {
        // SAFETY: `data` is the `Option<String>` passed below, and `info` with
        // the program headers it points at is valid for this call.
        let (found, info) = unsafe { (&mut *data.cast::<Option<String>>(), &*info) };
        // SAFETY: as above.
        let headers = unsafe { std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum.into()) };
        for header in headers.iter().filter(|h| h.p_type == libc::PT_NOTE) {
            let at = (info.dlpi_addr + header.p_vaddr) as *const u8;
            // SAFETY: a PT_NOTE segment of the running program is mapped.
            let notes = unsafe { std::slice::from_raw_parts(at, header.p_memsz as usize) };
            if let Some(id) = build_id_in(notes, if header.p_align == 8 { 8 } else { 4 }) {
                *found = Some(id);
                break;
            }
        }
        // The program itself is first; the libraries after it are not wanted.
        1
    }
    let mut found = None::<String>;
    // SAFETY: `first` treats the pointer as what it is here, and does not keep it.
    unsafe { libc::dl_iterate_phdr(Some(first), std::ptr::from_mut(&mut found).cast()) };
    found
}

/// The `NT_GNU_BUILD_ID` note among `notes`, in hex.
fn build_id_in(mut notes: &[u8], align: usize) -> Option<String> {
    loop {
        let word = |at: usize| Some(u32::from_ne_bytes(notes.get(at..at + 4)?.try_into().ok()?));
        let (name_len, len, kind) = (word(0)? as usize, word(4)? as usize, word(8)?);
        let start = (12 + name_len).next_multiple_of(align);
        let value = notes.get(start..start + len)?;
        if kind == 3 && notes.get(12..12 + name_len)? == b"GNU\0" {
            return Some(value.iter().map(|b| format!("{b:02x}")).collect());
        }
        notes = notes.get((start + len).next_multiple_of(align)..)?;
    }
}

/// Whether this is a release or something built after one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Nightly,
}

impl Channel {
    pub fn name(self) -> &'static str {
        match self {
            Channel::Stable => "Stable",
            Channel::Nightly => "Nightly",
        }
    }
}

/// [`channel`] over explicit inputs. A release carries no commit (`build.rs`,
/// `packaging/version.sh`), so having one means the build is past a tag.
///
/// **A Flatpak goes by its branch instead.** One build of a commit can be
/// published as `master` and as `stable`, and the tag that makes it stable may
/// be pushed after the build started, so the binary cannot know.
pub fn channel_from(sha: Option<&str>, flatpak_info: Option<&str>) -> Channel {
    let branch = flatpak_info.and_then(|info| info.lines().find_map(|l| l.trim().strip_prefix("branch=")));
    let stable = branch.map_or(sha.is_none(), |b| b == "stable");
    if stable {
        Channel::Stable
    } else {
        Channel::Nightly
    }
}

pub fn channel() -> Channel {
    channel_from(GIT_SHA, std::fs::read_to_string("/.flatpak-info").ok().as_deref())
}

/// The repository the project's own releases are built from.
pub const UPSTREAM_REPO: &str = "luohoa97/cordial";

/// What the release workflows stamped: the repository that ran them. `None` on
/// any build that was not made by a workflow that sets it.
pub const OFFICIAL_BUILD: Option<&str> = option_env!("CORDIAL_OFFICIAL_BUILD");

/// The git remote the source was built from, credentials and local paths
/// removed by `build_remote::clean`, when there was one.
pub const BUILD_REMOTE: Option<&str> = option_env!("CORDIAL_BUILD_REMOTE");

/// Where a build came from, for triage. **A hint, not a check**: a fork can set
/// the same variable, so it only words reports and picks which issue tracker to
/// open, and nothing may be gated on it (AGENTS.md rules out integrity marks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// Stamped by the project's own release workflows.
    Official,
    /// Anything else. `remote` is where the source was cloned from, if known.
    Unofficial { remote: Option<String> },
}

/// [`origin`] over explicit inputs, so the rule is tested without a build.
pub fn origin_from(official: Option<&str>, remote: Option<&str>) -> Origin {
    match official.map(str::trim) {
        Some(slug) if slug.eq_ignore_ascii_case(UPSTREAM_REPO) => Origin::Official,
        // Another repository's own release workflow. Reported as that
        // repository, which is what the reader wants to know, and better than
        // the checkout's remote, which a CI runner reports as its own clone.
        Some(slug) if slug.split('/').count() == 2 && !slug.contains(char::is_whitespace) => {
            Origin::Unofficial { remote: Some(format!("https://github.com/{slug}")) }
        }
        _ => Origin::Unofficial { remote: remote.map(str::to_string) },
    }
}

pub fn origin() -> Origin {
    origin_from(OFFICIAL_BUILD, BUILD_REMOTE)
}

impl Origin {
    /// One line for the diagnostics block and the doctor.
    pub fn text(&self) -> String {
        match self {
            Origin::Official => "Official build".into(),
            Origin::Unofficial { remote: Some(remote) } => format!("Unofficial build from {remote}"),
            Origin::Unofficial { remote: None } => "Unofficial build".into(),
        }
    }

    pub fn is_official(&self) -> bool {
        matches!(self, Origin::Official)
    }

    /// `owner/repo` of the remote when it is a `https://github.com/` one.
    pub fn github_slug(&self) -> Option<String> {
        let Origin::Unofficial { remote: Some(remote) } = self else { return None };
        let path = remote.strip_prefix("https://github.com/")?;
        (path.split('/').count() == 2).then(|| path.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_build_id_is_the_gnu_note_after_any_other() {
        let note = |kind: u32, name: &[u8], value: &[u8]| {
            let mut out: Vec<u8> =
                [name.len() as u32, value.len() as u32, kind].iter().flat_map(|w| w.to_ne_bytes()).collect();
            for part in [name, value] {
                out.extend_from_slice(part);
                out.resize(out.len().next_multiple_of(4), 0);
            }
            out
        };
        let notes = [note(1, b"GNU\0", &[0; 16]), note(3, b"GNU\0", &[0xab, 0x01, 0xff])].concat();
        assert_eq!(build_id_in(&notes, 4).as_deref(), Some("ab01ff"));
        assert_eq!(build_id_in(&notes[..20], 4), None);
    }

    /// `VERSION` stays a bare semver: with a `-dev` or a commit count, comparing
    /// releases would need a parser for Cordial's own build metadata.
    #[test]
    fn the_version_is_a_plain_semver_with_nothing_appended() {
        let parts: Vec<&str> = VERSION.split('.').collect();
        assert_eq!(parts.len(), 3, "not major.minor.patch: {VERSION}");
        for p in parts {
            assert!(
                p.chars().all(|c| c.is_ascii_digit()),
                "{VERSION} has a non-numeric component, so it is not orderable"
            );
        }
    }

    /// Asserted by content, since a copy of the literal would only prove it had
    /// not been edited.
    #[test]
    fn the_notice_carries_the_version_the_licence_and_the_project() {
        assert!(NOTICE.contains(VERSION), "{NOTICE} does not name this build");
        assert!(NOTICE.contains("GPL-3.0-or-later"), "{NOTICE} does not state the licence");
        assert!(NOTICE.contains("https://github.com/luohoa97/cordial"), "{NOTICE} does not say where this came from");
    }

    /// The commit never leaks into the version half of the display string.
    #[test]
    fn full_keeps_the_commit_in_brackets() {
        let text = full();
        assert!(text.starts_with(VERSION), "{text} does not start with {VERSION}");
        match GIT_SHA {
            Some(sha) => {
                assert_eq!(text, format!("{VERSION} ({sha})"));
                assert!(text.contains('('), "the commit must be bracketed: {text}");
            }
            None => assert_eq!(text, VERSION),
        }
    }

    #[test]
    fn an_empty_stamp_is_a_release() {
        assert_eq!(commit_from(Some("")), None);
        assert_eq!(commit_from(None), None);
        assert_eq!(commit_from(Some("0fdbb44a1")), Some("0fdbb44a1"));
        assert_eq!(channel_from(commit_from(Some("")), None), Channel::Stable);
    }

    #[test]
    fn a_commit_means_nightly_and_a_flatpak_goes_by_its_branch() {
        assert_eq!(channel_from(None, None), Channel::Stable);
        assert_eq!(channel_from(Some("0fdbb44a1"), None), Channel::Nightly);
        let info = |branch: &str| format!("[Application]\nname=x\n\n[Instance]\nbranch={branch}\narch=x86_64\n");
        assert_eq!(channel_from(Some("0fdbb44a1"), Some(&info("stable"))), Channel::Stable);
        assert_eq!(channel_from(None, Some(&info("master"))), Channel::Nightly);
        assert_eq!(channel_from(None, Some("[Instance]\n")), Channel::Stable);
    }

    #[test]
    fn only_the_upstream_repository_is_official() {
        assert_eq!(origin_from(Some("luohoa97/cordial"), None), Origin::Official);
        // A fork's own release workflow stamps its own name.
        assert_eq!(
            origin_from(Some("somebody/cordial"), Some("https://github.com/runner/checkout")),
            Origin::Unofficial { remote: Some("https://github.com/somebody/cordial".into()) }
        );
        // A local build: no stamp, and the checkout's remote if it had one.
        assert_eq!(
            origin_from(None, Some("https://github.com/somebody/cordial")),
            Origin::Unofficial { remote: Some("https://github.com/somebody/cordial".into()) }
        );
        assert_eq!(origin_from(None, None), Origin::Unofficial { remote: None });
        // An empty or malformed stamp is no stamp.
        assert_eq!(origin_from(Some("  "), None), Origin::Unofficial { remote: None });
        assert_eq!(origin_from(Some("not a repo"), None), Origin::Unofficial { remote: None });
    }

    #[test]
    fn the_origin_reads_as_one_plain_line() {
        assert_eq!(Origin::Official.text(), "Official build");
        assert_eq!(Origin::Unofficial { remote: None }.text(), "Unofficial build");
        assert_eq!(
            Origin::Unofficial { remote: Some("https://github.com/a/b".into()) }.text(),
            "Unofficial build from https://github.com/a/b"
        );
    }

    #[test]
    fn a_github_remote_yields_its_slug_and_nothing_else_does() {
        let github = Origin::Unofficial { remote: Some("https://github.com/a/b".into()) };
        assert_eq!(github.github_slug().as_deref(), Some("a/b"));
        let deep = Origin::Unofficial { remote: Some("https://github.com/a/b/c".into()) };
        assert_eq!(deep.github_slug(), None);
        let elsewhere = Origin::Unofficial { remote: Some("https://codeberg.org/a/b".into()) };
        assert_eq!(elsewhere.github_slug(), None);
        assert_eq!(Origin::Official.github_slug(), None);
    }
}
