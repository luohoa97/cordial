use super::*;
use crate::rosemary::tests::{elf, FakeNet, Reply};
use crate::scratch;

const URL: &str = "https://github.com/new";
const MACHINE: u16 = 0x3e;
const SUMS: &[u8] = include_bytes!("../sigstore/fixtures/SHA256SUMS");
const BUNDLE: &[u8] = include_bytes!("../sigstore/fixtures/SHA256SUMS.cosign.bundle");

/// An installed AppImage in a folder of its own, and a release to put in its place.
struct Installed {
    folder: PathBuf,
    path: PathBuf,
    old: Vec<u8>,
    new: Vec<u8>,
    net: FakeNet,
}

fn installed(tag: &str) -> Installed {
    let folder = scratch(tag);
    // Renamed by its owner, which changes nothing.
    let path = folder.join("My Cordial");
    let (old, new) = (elf(MACHINE, b"old"), elf(MACHINE, b"new and longer"));
    std::fs::write(&path, &old).unwrap();
    std::fs::set_permissions(&path, Permissions::from_mode(0o750)).unwrap();
    let mut net = FakeNet::default();
    net.put(URL.into(), new.clone());
    Installed { folder, path, old, new, net }
}

impl Installed {
    fn running(&self) -> Running {
        Running { path: self.path.clone(), file: identity(&self.path.metadata().unwrap()) }
    }

    fn replace_as(&self, running: &Running, cancel: &Cancel, during: &dyn Fn()) -> Result<(), Failure> {
        let expected = || Ok(Sha256Hash::of(&self.new));
        running.replace(URL, Arch::X86_64, &self.net, cancel, &mut |_, _| during(), expected)
    }

    fn replace(&self) -> Result<(), Failure> {
        self.replace_as(&self.running(), &Cancel::new(), &|| {})
    }

    /// The old file, and nothing beside it.
    fn assert_untouched(&self) {
        assert_eq!(std::fs::read(&self.path).unwrap(), self.old);
        assert_eq!(self.path.metadata().unwrap().mode() & 0o777, 0o750);
        assert_eq!(std::fs::read_dir(&self.folder).unwrap().count(), 1);
    }
}

#[test]
fn a_checked_download_takes_the_old_ones_place() {
    let it = installed("ok");
    // As a mounted AppImage is: open while it is replaced.
    let mut mounted = File::open(&it.path).unwrap();
    let running = it.running();
    it.replace_as(&running, &Cancel::new(), &|| {}).unwrap();

    assert_eq!(std::fs::read(&it.path).unwrap(), it.new);
    assert_eq!(it.path.metadata().unwrap().mode() & 0o777, 0o750);
    assert_eq!(std::fs::read_dir(&it.folder).unwrap().count(), 1);
    let mut still = Vec::new();
    std::io::Read::read_to_end(&mut mounted, &mut still).unwrap();
    assert_eq!(still, it.old, "a game that is running keeps the old one");
    // And this process is no longer running what is there.
    assert!(matches!(it.replace_as(&running, &Cancel::new(), &|| {}), Err(Failure::Moved)));
}

#[test]
fn a_download_that_is_not_the_signed_one_is_refused() {
    let mut it = installed("bad");
    for body in [elf(MACHINE, b"something else"), it.new[..it.new.len() - 1].to_vec(), Vec::new()] {
        it.net.put(URL.into(), body);
        let result = it.replace();
        assert!(matches!(result, Err(Failure::Refused(_))), "{result:?}");
        it.assert_untouched();
    }
    // Signed, and still not for this machine.
    it.new = elf(0xb7, b"arm");
    it.net.put(URL.into(), it.new.clone());
    assert!(matches!(it.replace(), Err(Failure::Refused(_))));
    it.assert_untouched();
}

#[test]
fn a_download_that_stops_changes_nothing() {
    let mut it = installed("stops");
    it.net.replies.insert(URL.into(), Reply::Transport);
    assert!(matches!(it.replace(), Err(Failure::Net(_))));
    it.assert_untouched();

    it.net.put(URL.into(), it.new.clone());
    let cancel = Cancel::new();
    assert!(matches!(it.replace_as(&it.running(), &cancel, &|| cancel.stop()), Err(Failure::Cancelled)));
    it.assert_untouched();
}

#[test]
fn nothing_is_downloaded_without_a_signed_digest() {
    let it = installed("unsigned");
    let result = it.running().replace(URL, Arch::X86_64, &it.net, &Cancel::new(), &mut |_, _| {}, || {
        Err(Failure::Refused("unsigned".into()))
    });
    assert!(matches!(result, Err(Failure::Refused(_))));
    assert!(it.net.asked.borrow().is_empty());
    it.assert_untouched();
}

#[test]
fn a_file_moved_or_replaced_since_the_start_is_left_alone() {
    let it = installed("moved");
    let running = it.running();
    let elsewhere = it.folder.join("elsewhere");
    std::fs::rename(&it.path, &elsewhere).unwrap();
    assert!(matches!(it.replace_as(&running, &Cancel::new(), &|| {}), Err(Failure::Moved)));
    assert!(!it.path.exists(), "nothing is put where it used to be");

    // Another file there now, and then one that appears during the download.
    std::fs::write(&it.path, b"somebody else's").unwrap();
    assert!(matches!(it.replace_as(&running, &Cancel::new(), &|| {}), Err(Failure::Moved)));
    std::fs::rename(&elsewhere, &it.path).unwrap();
    let swap = || {
        std::fs::rename(&it.path, &elsewhere).unwrap();
        std::fs::write(&it.path, b"somebody else's").unwrap();
    };
    assert!(matches!(it.replace_as(&running, &Cancel::new(), &swap), Err(Failure::Moved)));
    assert_eq!(std::fs::read(&it.path).unwrap(), b"somebody else's");
    assert_eq!(std::fs::read(&elsewhere).unwrap(), it.old);
}

#[test]
fn a_folder_or_file_that_is_read_only_is_said_so_before_downloading() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let it = installed("read-only");
    let mode = |path: &Path, mode| std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    mode(&it.folder, 0o555);
    let folder = it.replace();
    mode(&it.folder, 0o755);
    assert!(matches!(folder, Err(Failure::NotWritable(_))), "{folder:?}");
    it.assert_untouched();

    mode(&it.path, 0o555);
    let file = it.replace();
    mode(&it.path, 0o750);
    assert!(matches!(file, Err(Failure::NotWritable(_))), "{file:?}");
    it.assert_untouched();
    assert!(it.net.asked.borrow().is_empty());
}

#[test]
fn two_cordials_do_not_update_one_file_at_once() {
    let it = installed("twice");
    let running = it.running();
    let second = std::cell::RefCell::new(None);
    it.replace_as(&running, &Cancel::new(), &|| {
        running.clean();
        *second.borrow_mut() = Some(it.replace_as(&running, &Cancel::new(), &|| {}));
    })
    .unwrap();
    assert!(matches!(second.take(), Some(Err(Failure::Busy))));
    assert_eq!(std::fs::read(&it.path).unwrap(), it.new);
}

#[test]
fn a_leftover_is_cleared_and_a_planted_link_is_not_followed() {
    let it = installed("leftover");
    let running = it.running();
    std::fs::write(running.stage(), b"half").unwrap();
    running.clean();
    it.assert_untouched();

    let victim = scratch("victim").join("file");
    std::fs::write(&victim, b"precious").unwrap();
    std::os::unix::fs::symlink(&victim, running.stage()).unwrap();
    it.replace().unwrap();
    assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
    assert_eq!(std::fs::read(&it.path).unwrap(), it.new);
}

#[test]
fn only_the_appimage_this_program_is_inside_counts() {
    let it = installed("found");
    let mount = scratch("mount");
    let link = mount.join("link");
    std::os::unix::fs::symlink(&it.path, &link).unwrap();
    let exe = mount.join("usr/bin/cordial-shell");
    let found = Running::of(&link, &mount, &exe, Arch::X86_64).unwrap();
    assert_eq!(found.path(), it.path, "the file, not a link to it");

    // A packaged Cordial started from another program's AppImage.
    assert!(Running::of(&it.path, &mount, Path::new("/usr/bin/cordial-shell"), Arch::X86_64).is_none());
    assert!(Running::of(&it.path, Path::new("/"), Path::new("/usr/bin/cordial-shell"), Arch::X86_64).is_none());
    assert!(Running::of(&mount.join("gone"), &mount, &exe, Arch::X86_64).is_none());
    std::fs::write(&it.path, b"#!/bin/sh\n").unwrap();
    assert!(Running::of(&it.path, &mount, &exe, Arch::X86_64).is_none());
}

fn published(tag: &str) -> FakeNet {
    let mut net = FakeNet::default();
    net.put(asset_url(REPO, tag, "SHA256SUMS"), SUMS);
    net.put(asset_url(REPO, tag, "SHA256SUMS.cosign.bundle"), BUNDLE);
    net
}

#[test]
fn the_digest_comes_from_the_list_signed_for_that_version() {
    let found = signed_digest(&published("v0.37.9"), "v0.37.9", "Cordial-0.37.9-x86_64.AppImage").unwrap();
    assert_eq!(found.to_string(), "sha256:9ceafb3e9f1ee21e66572236be5540a1f2605f86cc4f69fbca79c8585af3b7ef");

    // A real release's files, put on a page that claims to be a later one.
    let old = signed_digest(&published("v0.38.0"), "v0.38.0", "Cordial-0.37.9-x86_64.AppImage");
    assert!(matches!(old, Err(Failure::Refused(_))), "{old:?}");
    let absent = signed_digest(&published("v0.37.9"), "v0.37.9", "Cordial-0.37.9-riscv64.AppImage");
    assert!(matches!(absent, Err(Failure::NotYet)), "{absent:?}");
}

#[test]
fn only_a_later_version_is_fetched() {
    let it = installed("versions");
    for to in ["0.37.9", "0.37.8", "0.9.0", "", "../../evil", "latest"] {
        let result = it.running().update("0.37.9", to, &it.net, &Cancel::new(), &mut |_, _| {});
        assert!(matches!(result, Err(Failure::Refused(_))), "{to}: {result:?}");
    }
    assert!(it.net.asked.borrow().is_empty());
}
