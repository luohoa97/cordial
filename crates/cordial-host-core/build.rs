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

    // These catch a commit, a checkout and a staging operation, **not an unstaged
    // edit**, so a binary can claim a clean tree it was not built from. Rerunning
    // on every build would take a no-op build from 0.3 s to 14-21 s. `touch` this
    // file before a build whose version string anyone is going to quote.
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

    // The ref HEAD points at, which a commit on a branch rewrites. Cargo's scan
    // of `.git/refs` above already covers it, and a ref that lives only in
    // `packed-refs` leaves this path missing, which cargo counts as changed.
    if let Ok(head) = std::fs::read_to_string("../../.git/HEAD") {
        if let Some(reference) = head.trim().strip_prefix("ref: ") {
            println!("cargo:rerun-if-changed=../../.git/{reference}");
        }
    }

    // `Cargo.toml` is the version and git only provenance: `git describe` as the
    // version showed the previous release while the User-Agent named the new one.
    // No git is not a build failure. The version is read here to tell a release
    // from a commit after it.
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

    // `-dirty` tells a build of an edited tree apart from a committed one.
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

    // A packager's stamp wins, for sources with no `.git`. Set but empty means
    // "this is a release", which is what `packaging/version.sh` says at a tag.
    if let Ok(supplied) = std::env::var("CORDIAL_GIT_SHA") {
        let supplied = supplied.trim();
        if !supplied.is_empty() {
            println!("cargo:rustc-env=CORDIAL_GIT_SHA={supplied}");
        }
        return;
    }
    // A release shows no commit: on a clean checkout of the tag matching the
    // manifest, the version already identifies the build. Off a tag or dirty,
    // the hash is the only thing that does.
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
/// from. Triage for a bug report only: it is trivially spoofable, so nothing may
/// gate behaviour on it.
///
/// `CORDIAL_OFFICIAL_BUILD` is the repository whose release workflow ran, so a
/// fork's CI stamps the fork's name. The Flatpak build cannot see the
/// environment, so `flatpak.yml` also writes it to `.cordial-official-build`.
/// `CORDIAL_BUILD_REMOTE` is the git remote after `build_remote::clean`, which
/// strips credentials and local paths because it ships in the binary.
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
