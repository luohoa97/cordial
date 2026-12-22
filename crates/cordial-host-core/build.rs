//! Stamp the build with the commit it came from.
//!
//! `Cargo.toml` is the version and this script never computes one -- see
//! `crate::version`. What it emits is provenance: `CORDIAL_GIT_SHA`, the short
//! commit, with `-dirty` appended when the tree had uncommitted changes, and
//! nothing at all on a clean checkout of a tag matching the manifest.
//!
//! **This header used to describe `git describe --tags --always --dirty` as
//! the version, and named `CORDIAL_BUILD_VERSION` as the packager's override.
//! Both were wrong, and wrong in a file whose own body says so.** That scheme
//! made a tree whose manifest said 0.11.0 display the previous release, and
//! nothing has read `CORDIAL_BUILD_VERSION` since it gave way to
//! `CORDIAL_GIT_SHA` -- which build-appimage.sh, build-deb.sh, cordial.spec
//! and flake.nix all set. The comments further down were right the whole time
//! this one contradicted them, which is the more expensive half of the
//! mistake: a reader who stops at the header learns the opposite of the truth.

use std::process::Command;

// The same file the library compiles and tests; see its header for why.
#[path = "src/build_remote.rs"]
mod build_remote;

fn main() {
    stamp_origin();

    // These catch a commit, a checkout and a staging operation, which is most of
    // what moves the stamp.
    //
    // **They do not catch an unstaged edit, and that is the case this file cares
    // about most.** Measured: editing a tracked file flips `git describe --dirty`
    // from `v1.0.0` to `v1.0.0-dirty` while leaving HEAD, refs and `.git/index`
    // all untouched — so cargo keeps the previous build script output and the
    // binary goes on claiming a clean tree it was not built from. That is exactly
    // the confusion the module comment above describes, surviving the fix for it.
    //
    // Forcing a re-run every build does fix it and is not worth what it costs:
    // re-running the script invalidates the crate whether or not the stamp
    // actually changed, and three consecutive no-op builds measured here took
    // 14 s, 16 s and 21 s instead of 0.3 s. Every developer and every agent would
    // pay a relink on every build to keep one string honest.
    //
    // So that gap stays, and the workaround for it is
    // `touch crates/cordial-host-core/build.rs` before a build whose version string
    // anyone is going to quote. **The separate and worse gap below -- commits
    // not being noticed at all -- is fixed rather than documented**, because a
    // stamp that is stale by thirteen commits is not a caveat, it is wrong.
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

    // **`.git/refs` above does not catch a commit, and the three lines before
    // this one were measured not catching thirteen of them.** A window titled
    // `Cordial 0.6.0-126-gb735207` was screenshotted out of a binary built from
    // `v0.7.0-12-gd52e528`, which is precisely the plausible-looking lie the
    // module comment says an explicit stamp exists to prevent -- arriving
    // through the mechanism meant to prevent it.
    //
    // Why the existing watches miss it: a commit does not rewrite `.git/HEAD`,
    // which still reads `ref: refs/heads/main`; and rewriting
    // `.git/refs/heads/main` does not change the mtime of the `.git/refs`
    // directory that is being watched, because the file is replaced inside a
    // subdirectory of it. `.git/index` does change, which is why some commits
    // appear to work and the failure is intermittent -- the worst kind to have
    // in a version string.
    //
    // So watch the file HEAD actually points at. This is one `read_to_string`
    // of a file under 64 bytes at build-script time and it costs nothing;
    // unlike forcing a rerun every build, which the comment above rejects on
    // measured grounds that still hold.
    if let Ok(head) = std::fs::read_to_string("../../.git/HEAD") {
        if let Some(reference) = head.trim().strip_prefix("ref: ") {
            println!("cargo:rerun-if-changed=../../.git/{reference}");
        }
    }

    // **`Cargo.toml` is the version. `git` is provenance. They are not
    // alternatives, and treating them as alternatives was the bug.**
    //
    // This used to stamp `git describe --tags --always --dirty` as *the*
    // version, so a tree whose manifest said 0.11.0 displayed `0.10.0-26-g...`
    // -- the previous release -- and was reported as "wheres 0.11.0". The first
    // repair here was worse: it synthesised `0.11.0-dev-26-g...`, which is a
    // version-shaped string that is not a version, and anything wanting to
    // order two of them would need a parser for Cordial's own build metadata.
    //
    // The binary was already carrying the contradiction. `cordial-update`'s
    // User-Agent has always been `concat!("Cordial/", env!("CARGO_PKG_VERSION"))`
    // -- so one build announced itself to a mirror as 0.11.0 while its title
    // bar read 0.10.0-26-g571e69b-dirty. Two numbers that can disagree
    // eventually do.
    //
    // So: `CARGO_PKG_VERSION` is the version, read directly by
    // `crate::version::VERSION` and never computed here. It survives a tarball,
    // an AUR source package, a `cargo publish` and the Flatpak's `type: dir`
    // source -- none of which has a usable `.git` -- and it compares as semver,
    // which is what anything asking "is the remote newer" needs.
    //
    // This build script emits only the short commit, and only when there is
    // one. `option_env!` on the reading side means no git is not a build
    // failure, which is the property the old scheme lacked.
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
    if let Ok(supplied) = std::env::var("CORDIAL_GIT_SHA") {
        let supplied = supplied.trim();
        if !supplied.is_empty() {
            println!("cargo:rustc-env=CORDIAL_GIT_SHA={supplied}");
            return;
        }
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
/// from. **Triage for a bug report and nothing else**, exactly as `version::NOTICE`
/// is a notice and not a watermark: nothing may read it back or behave
/// differently because of it, and it is trivially spoofable, since a fork can
/// set the same variable or delete the stamp. What it does is tell a maintainer
/// reading a report whether the reporter ran a release the project made.
///
/// Two facts are emitted, separately, because they are separate claims:
///
/// - `CORDIAL_OFFICIAL_BUILD`: what the release workflows set, the repository
///   that ran them (`${{ github.repository }}`). A fork's own CI stamps the
///   fork's name, so it is reported as the fork's without anybody editing the
///   workflow. The Flatpak build is sandboxed and cannot see the environment,
///   so `flatpak.yml` also writes it to `.cordial-official-build`, read here as
///   the fallback.
/// - `CORDIAL_BUILD_REMOTE`: the checkout's git remote, reduced by
///   `build_remote::clean` to a plain `https://host/owner/repo`, credentials
///   and local paths removed, because it is compiled into a shipped binary.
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
