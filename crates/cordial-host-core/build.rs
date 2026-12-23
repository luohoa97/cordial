//! Stamp the build with the commit it came from.
//!
//! `Cargo.toml` is the version and this script never computes one (see
//! `crate::version`). It emits provenance: `CORDIAL_GIT_SHA`, the short commit,
//! with `-dirty` appended when the tree had uncommitted changes, and nothing on
//! a clean checkout of a tag matching the manifest. Packagers set the same
//! variable.

use std::process::Command;

// The same file the library compiles and tests; see its header for why.
#[path = "src/build_remote.rs"]
mod build_remote;

fn main() {
    stamp_origin();

    // These catch a commit, a checkout and a staging operation.
    //
    // **They do not catch an unstaged edit**, so a binary can claim a clean tree
    // it was not built from. Forcing a rerun every build would fix it but takes a
    // no-op build from 0.3 s to 14-21 s. Run
    // `touch crates/cordial-host-core/build.rs` before a build whose version
    // string anyone is going to quote.
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/index");
    println!("cargo:rerun-if-changed=../../.git/refs");
    // Only when it exists: cargo calls a missing file changed, every time. A
    // fresh shallow checkout has none, so CI compiled this crate and
    // cordial-runtime again for each cargo command.
    if std::path::Path::new("../../.git/packed-refs").exists() {
        println!("cargo:rerun-if-changed=../../.git/packed-refs");
    }
    println!("cargo:rerun-if-env-changed=CORDIAL_GIT_SHA");

    // **The watches above do not catch every commit.** A commit leaves
    // `.git/HEAD` reading `ref: refs/heads/main`, and replacing the ref file
    // inside a subdirectory does not change the mtime of `.git/refs`. So watch the
    // file HEAD points at, or the version string goes stale by commits.
    if let Ok(head) = std::fs::read_to_string("../../.git/HEAD") {
        if let Some(reference) = head.trim().strip_prefix("ref: ") {
            println!("cargo:rerun-if-changed=../../.git/{reference}");
        }
    }

    // **`Cargo.toml` is the version; `git` is provenance.** Stamping
    // `git describe` as the version made a tree at 0.11.0 display the previous
    // release while the User-Agent said 0.11.0. `CARGO_PKG_VERSION` is read by
    // `crate::version::VERSION`, survives sources with no `.git` and compares as
    // semver. This script emits only the short commit, and only when there is one,
    // so no git is not a build failure.
    // The manifest's version, needed below to tell "this is the release" from
    // "this is somewhere after it".
    let crate_version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();

    let sha = Command::new("git")
        .args(["rev-parse", "--short=9", "HEAD"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // Kept, because AGENTS.md leans on it: a `-dirty` build came from a tree
    // with uncommitted changes and is otherwise indistinguishable from a
    // committed one, which cost an afternoon of chasing an input regression
    // nobody could attribute to a tree. It rides on the *provenance* string
    // now rather than on the version, which is where it always belonged.
    //
    // `--no-optional-locks` because a plain `git status` may rewrite the index
    // watched above, and this script then marks itself out of date.
    let dirty = Command::new("git")
        .args(["--no-optional-locks", "status", "--porcelain", "--untracked-files=no"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false);

    // A packager with no `.git` may supply this instead; the three native
    // package scripts do. Nothing may supply the *version* any more -- that is
    // the manifest's, and a CI gate checks the tag against it.
    //
    // Empty is an answer too: "this is a release", which is what
    // `packaging/version.sh` says at a tag.
    if let Ok(supplied) = std::env::var("CORDIAL_GIT_SHA") {
        let supplied = supplied.trim();
        if !supplied.is_empty() {
            println!("cargo:rustc-env=CORDIAL_GIT_SHA={supplied}");
        }
        return;
    }
    // **A release shows no commit, and that is not a style choice -- it is what
    // this did before and I broke it.** The old scheme stamped `git describe
    // --tags --always --dirty`, which on an exact tag is just `0.2.0`, so a
    // release read `Cordial 0.2.0` and only a development build carried a hash.
    // Replacing it with an unconditional sha made every release read
    // `Cordial 0.11.0 (0fdbb4425)`, and it was spotted immediately: "why did
    // you put the version in ( ), thats new".
    //
    // On a clean checkout of a tag matching the manifest, the version already
    // identifies the build exactly -- the tag names the commit -- so the hash
    // adds nothing and puts build plumbing in front of every ordinary user. Off
    // a tag, or with uncommitted changes, it is the only thing that says which
    // build this is, and AGENTS.md leans on it.
    let exact_release = !dirty
        && Command::new("git")
            .args(["describe", "--tags", "--exact-match", "HEAD"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|t| t.trim().trim_start_matches('v').to_string())
            .is_some_and(|t| t == crate_version);

    if exact_release {
        return;
    }
    if let Some(sha) = sha {
        let suffix = if dirty { "-dirty" } else { "" };
        println!("cargo:rustc-env=CORDIAL_GIT_SHA={sha}{suffix}");
    }
}

/// Whether this is the project's own build, and where the source was cloned
/// from. **Triage for a bug report and nothing else**: nothing may read it back
/// or behave differently because of it, and it is trivially spoofable.
///
/// - `CORDIAL_OFFICIAL_BUILD`: the repository whose release workflow ran
///   (`${{ github.repository }}`), so a fork's CI stamps the fork's name. The
///   Flatpak build cannot see the environment, so `flatpak.yml` also writes it
///   to `.cordial-official-build`, read here as the fallback.
/// - `CORDIAL_BUILD_REMOTE`: the checkout's git remote, reduced by
///   `build_remote::clean` to `https://host/owner/repo` with credentials and
///   local paths removed, because it is compiled into a shipped binary.
fn stamp_origin() {
    println!("cargo:rerun-if-env-changed=CORDIAL_OFFICIAL_BUILD");
    println!("cargo:rerun-if-changed=../../.git/config");

    let from_file = || std::fs::read_to_string("../../.cordial-official-build").ok();
    let official = std::env::var("CORDIAL_OFFICIAL_BUILD")
        .ok()
        .or_else(from_file)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    if let Some(official) = official {
        println!("cargo:rustc-env=CORDIAL_OFFICIAL_BUILD={official}");
    }

    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    // `origin` when there is one, otherwise whichever remote comes first.
    let remote = git(&["remote", "get-url", "origin"]).or_else(|| {
        let first = git(&["remote"])?.lines().next()?.to_string();
        git(&["remote", "get-url", &first])
    });
    if let Some(url) = remote.as_deref().and_then(build_remote::clean) {
        println!("cargo:rustc-env=CORDIAL_BUILD_REMOTE={url}");
    }
}
