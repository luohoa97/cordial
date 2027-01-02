//! The whole fetch path against fixtures. No sockets: [`Net`] is the seam, and
//! the real client is https-only so a loopback server could not be reached.

use super::*;
use crate::scratch;
use std::cell::RefCell;
use std::collections::HashMap;

const REPO: &str = "luohoa97/rosemary";

pub(crate) enum Reply {
    Body(Vec<u8>),
    Transport,
    Status(u16),
}

#[derive(Default)]
pub(crate) struct FakeNet {
    pub(crate) replies: HashMap<String, Reply>,
    pub(crate) asked: RefCell<Vec<String>>,
}

impl FakeNet {
    pub(crate) fn put(&mut self, url: String, body: impl Into<Vec<u8>>) {
        self.replies.insert(url, Reply::Body(body.into()));
    }
    fn reply(&self, url: &str) -> Result<&Vec<u8>, Unreachable> {
        self.asked.borrow_mut().push(url.to_string());
        match self.replies.get(url) {
            Some(Reply::Body(b)) => Ok(b),
            Some(Reply::Status(s)) => Err(Unreachable::Status { url: url.into(), status: *s, body: String::new() }),
            Some(Reply::Transport) | None => {
                Err(Unreachable::Transport { url: url.into(), why: "no route to host".into() })
            }
        }
    }
}

impl Net for FakeNet {
    fn get_text(&self, url: &str, _max: u64) -> Result<String, Unreachable> {
        Ok(String::from_utf8_lossy(self.reply(url)?).into_owned())
    }
    fn download(
        &self,
        url: &str,
        into: &Path,
        _max: u64,
        cancel: &Cancel,
        progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<(), Unreachable> {
        let body = self.reply(url)?;
        cancel.check()?;
        std::fs::write(into, body).unwrap();
        progress(body.len() as u64, Some(body.len() as u64));
        Ok(())
    }
}

pub(crate) fn elf(machine: u16, body: &[u8]) -> Vec<u8> {
    let mut v = vec![0u8; 64];
    v[..4].copy_from_slice(b"\x7fELF");
    v[18..20].copy_from_slice(&machine.to_le_bytes());
    v.extend_from_slice(body);
    v
}

pub(crate) fn b64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n =
            (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn bundle(name: &str, digest: &str) -> String {
    let stmt = serde_json::json!({
        "_type": "https://in-toto.io/Statement/v1",
        "subject": [{"name": name, "digest": {"sha256": digest}}],
        "predicateType": "https://slsa.dev/provenance/v1",
    });
    serde_json::json!({
        "mediaType": "application/vnd.dev.sigstore.bundle.v0.3+json",
        "dsseEnvelope": {
            "payload": b64(stmt.to_string().as_bytes()),
            "payloadType": "application/vnd.in-toto+json",
            "signatures": [],
        }
    })
    .to_string()
}

struct Release {
    version: &'static str,
    arch: Arch,
    image: Vec<u8>,
}

fn hex(h: &Sha256Hash) -> String {
    h.to_string().trim_start_matches("sha256:").to_string()
}

/// A net serving each release, newest listed first the way GitHub does.
fn net_with(releases: &[Release], extra_assets: &[&str], prerelease_first: bool) -> FakeNet {
    let mut net = FakeNet::default();
    let mut listing = Vec::new();
    if prerelease_first {
        listing.push(serde_json::json!({"tag_name": "v9.9.9", "prerelease": true, "assets": []}));
    }
    for r in releases {
        let (image, bundle_name) = asset_names(r.version, r.arch);
        let digest = Sha256Hash::of(&r.image);
        let tag = format!("v{}", r.version);
        let mut assets = vec![serde_json::json!({"name": image, "size": r.image.len()})];
        assets.extend(extra_assets.iter().map(|n| serde_json::json!({"name": n, "size": 1})));
        listing.push(serde_json::json!({"tag_name": tag, "assets": assets}));
        net.put(asset_url(REPO, &tag, &image), r.image.clone());
        net.put(asset_url(REPO, &tag, &bundle_name), bundle(&image, &hex(&digest)));
        net.put(asset_url(REPO, &tag, "SHA256SUMS"), format!("{}  {image}\n", hex(&digest)));
    }
    net.put(api_url(REPO), serde_json::Value::Array(listing).to_string());
    net
}

fn good(version: &'static str) -> Release {
    Release { version, arch: Arch::X86_64, image: elf(0x3e, version.as_bytes()) }
}

fn run(root: &Path, net: &FakeNet, force: bool) -> Result<Installed, RosemaryError> {
    fetch_latest(root, REPO, Arch::X86_64, net, force, &Cancel::new(), &mut |_| {})
}

#[test]
fn a_good_release_is_installed_executable_with_a_current_pointer() {
    let root = scratch("good");
    let net = net_with(&[good("0.1.0")], &[], true);
    let mut seen = Vec::new();
    let got =
        fetch_latest(&root, REPO, Arch::X86_64, &net, false, &Cancel::new(), &mut |p| seen.push(format!("{p:?}")))
            .unwrap();
    assert_eq!(got.version, "0.1.0");
    assert_eq!(got.appimage, root.join("0.1.0").join(APPIMAGE));
    assert!(got.provenance.subject_matches && !got.provenance.signature_chain_verified);
    assert!(got.summary().contains("signature chain not verified"));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&got.appimage).unwrap().permissions().mode() & 0o777, 0o755);
    assert_eq!(current_appimage(&root), Some(got.appimage.clone()));
    assert_eq!(current_version(&root).as_deref(), Some("0.1.0"));
    assert!(seen.iter().any(|s| s.contains("Fetching")) && seen.iter().any(|s| s.contains("Verifying")));
    // The marker records what was and was not checked.
    let marker = std::fs::read_to_string(root.join("0.1.0").join(MARKER)).unwrap();
    assert!(marker.contains("\"signature_chain_verified\": false"), "{marker}");
    // Nothing is left behind in the root but the version, the pointer and the
    // lock, which stays so that everybody locks the same file.
    let names: Vec<_> =
        std::fs::read_dir(&root).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert!(names.iter().all(|n| n == "0.1.0" || n == CURRENT || n == ".downloading"), "{names:?}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_bad_checksum_installs_nothing_and_is_never_made_executable() {
    let root = scratch("badsum");
    let mut net = net_with(&[good("0.1.0")], &[], false);
    let (image, _) = asset_names("0.1.0", Arch::X86_64);
    net.put(asset_url(REPO, "v0.1.0", &image), elf(0x3e, b"tampered"));
    let err = run(&root, &net, false).unwrap_err();
    assert!(matches!(err, RosemaryError::Refused { .. }), "{err}");
    // The release said 9 bytes of body and the replacement has 8, so the size
    // check fires first; give it the right size too and the digest must.
    let same_len = elf(0x3e, b"0.1.1xx"[..5].as_ref());
    assert_eq!(same_len.len(), good("0.1.0").image.len());
    net.put(asset_url(REPO, "v0.1.0", &image), same_len);
    let err = run(&root, &net, false).unwrap_err();
    assert!(err.to_string().contains("SHA256SUMS says"), "{err}");
    assert!(current_appimage(&root).is_none());
    assert!(!root.join("0.1.0").exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_truncated_download_is_refused() {
    let root = scratch("trunc");
    let mut net = net_with(&[good("0.1.0")], &[], false);
    let (image, _) = asset_names("0.1.0", Arch::X86_64);
    let full = good("0.1.0").image;
    net.put(asset_url(REPO, "v0.1.0", &image), full[..full.len() - 2].to_vec());
    let err = run(&root, &net, false).unwrap_err();
    assert!(err.to_string().contains("bytes arrived"), "{err}");
    assert!(current_appimage(&root).is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_release_with_only_the_other_architecture_names_the_architecture() {
    let root = scratch("arch");
    let net = net_with(&[Release { version: "0.1.0", arch: Arch::Aarch64, image: elf(0xb7, b"a") }], &[], false);
    let err = run(&root, &net, false).unwrap_err();
    assert!(matches!(err, RosemaryError::NoAsset { arch: "x86_64", .. }), "{err}");
    assert!(err.to_string().contains("no AppImage for x86_64"));
    assert!(current_appimage(&root).is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn an_aarch64_file_under_an_x86_64_name_is_refused_by_its_elf_header() {
    let root = scratch("elf");
    let net = net_with(&[Release { version: "0.1.0", arch: Arch::X86_64, image: elf(0xb7, b"a") }], &[], false);
    let err = run(&root, &net, false).unwrap_err();
    assert!(err.to_string().contains("not x86_64"), "{err}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn names_with_a_path_in_them_never_reach_the_filesystem() {
    // In the checksum file: the whole file is refused.
    for bad in ["../evil", "a/b", "..", "x\\y", "ok\u{7}"] {
        let line = format!("{}  {bad}\n", hex(&Sha256Hash::of(b"x")));
        assert!(parse_sums(&line).is_err(), "{bad:?}");
    }
    assert!(parse_sums(&format!("{} *Rosemary-0.1.0-x86_64.AppImage\n", hex(&Sha256Hash::of(b"x")))).is_ok());
    // In the release's asset list: a traversal name is not the name asked for.
    let listing = serde_json::json!([{"tag_name": "v0.1.0", "assets": [
        {"name": "../../Rosemary-0.1.0-x86_64.AppImage"},
        {"name": "Rosemary-0.1.0-x86_64.AppImage/.."},
    ]}])
    .to_string();
    assert!(matches!(select(&listing, Arch::X86_64, REPO), Err(RosemaryError::NoAsset { .. })));
    // In the tag: not a version, so not a release and not a path.
    for tag in ["v../../x", "v1.0", "1.0.0", "v1.0.0/../x", "v"] {
        let listing = serde_json::json!([{"tag_name": tag, "assets": []}]).to_string();
        assert!(matches!(select(&listing, Arch::X86_64, REPO), Err(RosemaryError::NoRelease { .. })), "{tag}");
    }
    // A checksum file that carries a traversal line fails the install.
    let root = scratch("trav");
    let mut net = net_with(&[good("0.1.0")], &[], false);
    let d = hex(&Sha256Hash::of(&good("0.1.0").image));
    net.put(asset_url(REPO, "v0.1.0", "SHA256SUMS"), format!("{d}  ../Rosemary-0.1.0-x86_64.AppImage\n"));
    assert!(matches!(run(&root, &net, false), Err(RosemaryError::Malformed { .. })));
    assert!(current_appimage(&root).is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn offline_with_nothing_kept_is_an_error_and_with_a_kept_build_falls_back_to_it() {
    let root = scratch("offline");
    let mut net = FakeNet::default();
    net.replies.insert(api_url(REPO), Reply::Transport);
    let err = ensure(&root, REPO, &net, &Cancel::new(), &mut |_| {}).unwrap_err();
    assert!(matches!(err, RosemaryError::Net(Unreachable::Transport { .. })), "{err}");
    assert!(err.to_string().contains("api.github.com"), "{err}");

    // Install one, then lose the network.
    let online = net_with(&[good("0.1.0")], &[], false);
    let host = Arch::host().unwrap();
    let image = elf(host.elf_machine(), b"0.1.0");
    let online = if host == Arch::X86_64 {
        online
    } else {
        net_with(&[Release { version: "0.1.0", arch: host, image }], &[], false)
    };
    ensure(&root, REPO, &online, &Cancel::new(), &mut |_| {}).unwrap();
    let got = ensure(&root, REPO, &net, &Cancel::new(), &mut |_| {}).unwrap();
    assert!(got.offline && got.already_installed && got.version == "0.1.0");

    // A refusal is not an outage: it is reported even though a copy is kept.
    let mut broken = net_with(&[good("0.2.0")], &[], false);
    let (image, _) = asset_names("0.2.0", host);
    broken.put(asset_url(REPO, "v0.2.0", &image), b"junk".to_vec());
    if host == Arch::X86_64 {
        assert!(matches!(
            ensure(&root, REPO, &broken, &Cancel::new(), &mut |_| {}),
            Err(RosemaryError::Refused { .. })
        ));
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn no_release_yet_says_so_whether_the_list_is_empty_or_the_repo_answers_404() {
    let root = scratch("none");
    let mut net = FakeNet::default();
    net.put(api_url(REPO), "[]");
    let err = run(&root, &net, false).unwrap_err();
    assert!(err.to_string().starts_with("no Rosemary release published yet"), "{err}");
    net.replies.insert(api_url(REPO), Reply::Status(404));
    let err = run(&root, &net, false).unwrap_err();
    assert!(err.to_string().starts_with("no Rosemary release published yet"), "{err}");
    // Prereleases and drafts do not count.
    net.put(
        api_url(REPO),
        r#"[{"tag_name":"v1.0.0","prerelease":true,"assets":[]},{"tag_name":"v1.0.1","draft":true,"assets":[]}]"#,
    );
    assert!(matches!(run(&root, &net, false), Err(RosemaryError::NoRelease { .. })));
    // An answer that is not a release list is malformed, not "no release".
    net.put(api_url(REPO), r#"{"message":"rate limited"}"#);
    assert!(matches!(run(&root, &net, false), Err(RosemaryError::Malformed { .. })));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn an_older_release_is_refused_unless_forced_and_only_one_previous_is_kept() {
    let root = scratch("versions");
    run(&root, &net_with(&[good("0.1.0")], &[], false), false).unwrap();
    run(&root, &net_with(&[good("0.2.0")], &[], false), false).unwrap();
    assert_eq!(previous_version(&root).as_deref(), Some("0.1.0"));
    run(&root, &net_with(&[good("0.3.0")], &[], false), false).unwrap();
    assert_eq!(current_version(&root).as_deref(), Some("0.3.0"));
    assert_eq!(previous_version(&root).as_deref(), Some("0.2.0"));
    assert!(!root.join("0.1.0").exists(), "two versions back is removed");

    let old = net_with(&[good("0.2.5")], &[], false);
    let err = run(&root, &old, false).unwrap_err();
    assert!(matches!(err, RosemaryError::Downgrade { .. }), "{err}");
    assert_eq!(current_version(&root).as_deref(), Some("0.3.0"));
    assert!(old.asked.borrow().iter().all(|u| !u.contains("download")), "refused before downloading anything");
    run(&root, &old, true).unwrap();
    assert_eq!(current_version(&root).as_deref(), Some("0.2.5"));

    // The same version again fetches nothing.
    let same = net_with(&[good("0.2.5")], &[], false);
    let again = run(&root, &same, false).unwrap();
    assert!(again.already_installed);
    assert_eq!(same.asked.borrow().len(), 1, "only the release list was asked for");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn the_newest_stable_release_wins_whatever_order_the_list_is_in() {
    let listing = serde_json::json!([
        {"tag_name": "v0.9.0", "assets": [{"name": "Rosemary-0.9.0-x86_64.AppImage"}]},
        {"tag_name": "v0.10.0", "assets": [{"name": "Rosemary-0.10.0-x86_64.AppImage"}]},
        {"tag_name": "v0.10.1-rc1", "prerelease": true, "assets": [{"name": "Rosemary-0.10.1-rc1-x86_64.AppImage"}]},
    ])
    .to_string();
    assert_eq!(select(&listing, Arch::X86_64, REPO).unwrap().version, "0.10.0");
}

#[test]
fn provenance_must_name_this_file_and_digest() {
    let h = Sha256Hash::of(b"image");
    let name = "Rosemary-0.1.0-x86_64.AppImage";
    assert!(check_provenance(&bundle(name, &hex(&h)), name, &h).unwrap().subject_matches);
    assert!(check_provenance(&bundle(name, &hex(&Sha256Hash::of(b"other"))), name, &h).is_err());
    assert!(check_provenance(&bundle("Other.AppImage", &hex(&h)), name, &h).is_err());
    assert!(check_provenance("not json", name, &h).is_err());
    assert!(check_provenance("", name, &h).unwrap_err().contains("no SLSA"));
}

#[test]
fn a_release_whose_bundle_vouches_for_another_file_is_refused() {
    let root = scratch("prov");
    let mut net = net_with(&[good("0.1.0")], &[], false);
    let (image, bundle_name) = asset_names("0.1.0", Arch::X86_64);
    net.put(asset_url(REPO, "v0.1.0", &bundle_name), bundle(&image, &hex(&Sha256Hash::of(b"something else"))));
    let err = run(&root, &net, false).unwrap_err();
    assert!(matches!(err, RosemaryError::Refused { .. }) && err.to_string().contains("provenance"), "{err}");
    assert!(current_appimage(&root).is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_second_download_is_refused_while_one_runs() {
    let root = scratch("busy");
    let net = net_with(&[good("0.1.0")], &[], false);
    let first = crate::provider::exclusive(&root.join(".downloading"), "").unwrap();
    let refused = run(&root, &net, false).unwrap_err();
    assert!(refused.to_string().contains("already being downloaded"), "{refused}");
    drop(first);
    run(&root, &net, false).expect("the first has finished");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_cancel_leaves_nothing_installed() {
    let root = scratch("cancel");
    let net = net_with(&[good("0.1.0")], &[], false);
    let cancel = Cancel::new();
    cancel.stop();
    let err = fetch_latest(&root, REPO, Arch::X86_64, &net, false, &cancel, &mut |_| {}).unwrap_err();
    assert!(matches!(err, RosemaryError::Net(Unreachable::Cancelled)), "{err}");
    assert!(current_appimage(&root).is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn the_repository_override_must_be_an_owner_and_a_name() {
    for ok in ["luohoa97/rosemary", "a/b.c", "Some-Org/x_y"] {
        assert!(valid_repo(ok), "{ok}");
    }
    for bad in ["", "a", "a/", "/b", "a/../b", "a/b/c", "a b/c", "../x", "a/b?x=1"] {
        assert!(!valid_repo(bad), "{bad}");
    }
}

#[test]
fn versions_order_as_numbers_and_a_release_beats_its_own_prerelease() {
    let v = |s| Version::parse(s).unwrap();
    assert!(v("0.10.0") > v("0.9.0"));
    assert!(v("1.0.0") > v("1.0.0-rc1"));
    assert!(v("1.0.0-rc2") > v("1.0.0-rc1"));
    assert!(v("1.0.0-rc10") > v("1.0.0-rc2"));
    assert!(v("1.0.0-rc.1") > v("1.0.0-beta.12"));
    for bad in ["", "1", "1.2", "1.2.3.4", "1.2.x", "1.2.3-", "../1.2.3", "1.2.3/x"] {
        assert!(Version::parse(bad).is_none(), "{bad}");
    }
}

#[test]
fn base64_decoding_matches_the_encoder_and_refuses_junk() {
    for s in [&b""[..], b"a", b"ab", b"abc", b"abcd", b"{\"k\":[1,2,3]}"] {
        assert_eq!(b64_decode(&b64(s)).unwrap(), s);
    }
    assert!(b64_decode("a*b").is_none());
}

// ---- the update check ------------------------------------------------------------

fn newer(root: &Path, net: &FakeNet) -> Result<Option<String>, RosemaryError> {
    newer_than_installed(root, REPO, Arch::X86_64, net)
}

fn installed_040(tag: &str) -> PathBuf {
    let root = scratch(tag);
    run(&root, &net_with(&[good("0.4.0")], &[], false), false).unwrap();
    root
}

#[test]
fn a_newer_release_is_reported_and_nothing_is_installed() {
    let root = installed_040("upd-newer");
    let net = net_with(&[good("0.5.1"), good("0.4.0")], &[], false);
    assert_eq!(newer(&root, &net).unwrap().as_deref(), Some("0.5.1"));
    assert_eq!(net.asked.borrow().as_slice(), [api_url(REPO)], "only the list is asked for");
    assert_eq!(current_version(&root).as_deref(), Some("0.4.0"));
    assert!(!root.join("0.5.1").exists());
}

#[test]
fn the_same_or_an_older_release_is_not_an_update() {
    let root = installed_040("upd-same");
    assert_eq!(newer(&root, &net_with(&[good("0.4.0")], &[], false)).unwrap(), None);
    assert_eq!(newer(&root, &net_with(&[good("0.3.0")], &[], false)).unwrap(), None);
}

#[test]
fn installing_the_update_keeps_the_old_one_as_previous() {
    let root = installed_040("upd-install");
    let net = net_with(&[good("0.5.1"), good("0.4.0")], &[], false);
    let got = run(&root, &net, false).unwrap();
    assert_eq!(got.version, "0.5.1");
    assert_eq!(current_version(&root).as_deref(), Some("0.5.1"));
    assert_eq!(previous_version(&root).as_deref(), Some("0.4.0"));
}

#[test]
fn offline_is_an_error_and_the_installed_copy_stays() {
    let root = installed_040("upd-offline");
    assert!(newer(&root, &FakeNet::default()).is_err());
    assert_eq!(current_version(&root).as_deref(), Some("0.4.0"));
}

#[test]
fn a_failed_install_keeps_the_working_copy() {
    let root = installed_040("upd-badinstall");
    let mut net = net_with(&[good("0.5.1")], &[], false);
    let (image, _) = asset_names("0.5.1", Arch::X86_64);
    net.put(asset_url(REPO, "v0.5.1", &image), elf(0x3e, b"tampered"));
    assert!(run(&root, &net, false).is_err());
    assert_eq!(current_version(&root).as_deref(), Some("0.4.0"));
    assert!(current_appimage(&root).unwrap().is_file());
    assert!(!root.join("0.5.1").exists());
}

#[test]
fn nothing_managed_installed_means_no_check() {
    let root = scratch("upd-none");
    let net = net_with(&[good("0.5.1")], &[], false);
    assert_eq!(newer(&root, &net).unwrap(), None);
    assert!(net.asked.borrow().is_empty());
}

#[test]
fn only_architectures_a_release_carries_are_published() {
    assert!(Arch::X86_64.published());
    assert!(!Arch::Aarch64.published());
}

#[test]
fn an_unpublished_host_is_neither_fetchable_nor_unknown() {
    // Whatever the host is, the two answers must agree.
    match Arch::host() {
        Some(a) if !a.published() => {
            assert!(!fetchable());
            assert_eq!(unpublished_host(), Some(a));
        }
        _ => assert_eq!(unpublished_host(), None),
    }
}

/// Gives `0`, then nothing, as a connection does when the network goes.
struct Dies(Option<u8>);

impl Read for Dies {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.0.take() {
            Some(byte) => {
                buf[0] = byte;
                Ok(1)
            }
            None => {
                std::thread::sleep(Duration::from_secs(5));
                Ok(0)
            }
        }
    }
}

#[test]
fn a_dead_connection_is_given_up_and_can_be_cancelled() {
    let cancel = Cancel::new();
    let began = Instant::now();
    let chunks = read_apart(Dies(Some(7)));
    assert_eq!(next_chunk(&chunks, STALLED, &cancel).unwrap().unwrap(), [7]);
    let dead = next_chunk(&chunks, Duration::from_millis(300), &cancel).unwrap().unwrap_err();
    assert_eq!(dead.kind(), std::io::ErrorKind::TimedOut);
    cancel.stop();
    assert_eq!(next_chunk(&chunks, STALLED, &cancel).unwrap_err(), Unreachable::Cancelled);
    assert!(began.elapsed() < Duration::from_secs(4));

    let whole = read_apart(std::io::Cursor::new(vec![1u8; 300_000]));
    let mut got = 0;
    loop {
        match next_chunk(&whole, STALLED, &Cancel::new()).unwrap().unwrap().len() {
            0 => break,
            n => got += n,
        }
    }
    assert_eq!(got, 300_000);
}
