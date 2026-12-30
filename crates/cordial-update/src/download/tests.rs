use super::*;
use crate::scratch;
use std::io::BufRead;
use std::net::TcpListener;

/// A one-shot HTTP/1.1 server on loopback. A real socket, because the cap has to fire on bytes
/// as they arrive and a fake handing over a `Vec` would not exercise that.
fn serve(status: &str, body: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let status = status.to_string();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = std::io::BufReader::new(&stream);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            if line == "\r\n" || line == "\n" {
                break;
            }
            line.clear();
        }
        let mut out = std::io::BufWriter::new(&stream);
        let _ = write!(
            out,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n\r\n",
            body.len()
        );
        let _ = out.write_all(&body);
        let _ = out.flush();
    });
    format!("http://127.0.0.1:{port}/base.apk")
}

#[test]
fn a_download_ends_and_a_redirect_cannot_leave_https() {
    let agent = agent("https://example.invalid/deno.zip");
    assert!(agent.config().https_only());
    assert_eq!(agent.config().timeouts().global, Some(TRANSFER));
}

fn no_progress() -> impl FnMut(u64, Option<u64>) {
    |_, _| {}
}

/// An environment in which only `set` is set.
fn only<'a>(set: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |name| set.iter().find(|(n, _)| *n == name).map(|(_, value)| value.to_string())
}

#[test]
fn an_honest_download_lands_and_verifies() {
    // The control for every refusal below.
    let body = b"PK\x03\x04 pretend this is an APK".to_vec();
    let url = serve("200 OK", body.clone());
    let source = Source::for_test(&url, Sha256Hash::of(&body));
    let dir = scratch("good");
    let mut seen = Vec::new();
    let path = fetch_with(&source, &dir, Limits::default(), &mut |n, total| seen.push((n, total))).unwrap();
    assert_eq!(path, dir.join("base.apk"));
    assert_eq!(std::fs::read(&path).unwrap(), body);
    assert!(!seen.is_empty(), "progress has to be reported, or the UI has nothing to show");
    assert_eq!(seen.last().unwrap().0, body.len() as u64);
    assert!(!dir.join("base.apk.partial").exists());
}

#[test]
fn a_download_that_does_not_match_its_hash_is_not_kept() {
    // The assertion names HashMismatch and stays that specific: a weaker
    // one would pass with the check deleted, since a mismatching file is
    // still a perfectly readable file.
    let url = serve("200 OK", b"not what was published".to_vec());
    let source = Source::for_test(&url, Sha256Hash::of(b"what was published"));
    let dir = scratch("mismatch");
    let e = fetch_with(&source, &dir, Limits::default(), &mut no_progress()).unwrap_err();
    assert!(matches!(e, Refusal::HashMismatch { .. }), "{e}");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "not even the partial should survive");
}

#[test]
fn a_download_larger_than_the_cap_is_abandoned() {
    // Against the bytes as they arrive, not against Content-Length: a
    // server that understates its length is exactly the case a header check
    // would miss.
    let url = serve("200 OK", vec![0u8; 64 * 1024]);
    let source = Source::for_test(&url, Sha256Hash::of(&[0u8; 64 * 1024]));
    let dir = scratch("toolarge");
    let e = fetch_with(&source, &dir, Limits { max_bytes: 4096 }, &mut no_progress()).unwrap_err();
    assert!(matches!(e, Refusal::TooLarge { .. }), "{e}");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn a_server_error_names_the_url_and_keeps_nothing() {
    let url = serve("503 Service Unavailable", b"try later".to_vec());
    let source = Source::for_test(&url, Sha256Hash::of(b"try later"));
    let dir = scratch("status");
    let e = fetch_with(&source, &dir, Limits::default(), &mut no_progress()).unwrap_err();
    let shown = e.to_string();
    assert!(shown.contains("127.0.0.1"), "{shown}");
    assert!(shown.contains("503"), "{shown}");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn nothing_but_https_is_downloaded_from() {
    let h = Sha256Hash::of(b"");
    assert!(matches!(Source::new("http://example.invalid/base.apk", h), Err(Refusal::NotHttps(_))));
    assert!(matches!(Source::new("file:///etc/passwd", h), Err(Refusal::NotHttps(_))));
    assert!(Source::new("https://example.invalid/base.apk", h).is_ok());
}

#[test]
fn there_is_no_built_in_url_and_the_refusal_says_where_the_build_lives() {
    // Permanent until Roblox publishes a deployment path. If somebody fills in an official URL,
    // rewrite this to assert it; do not delete it.
    let e = Source::official().unwrap_err();
    let shown = e.to_string();
    // The refusal points at what does work, not at a store Cordial cannot use.
    assert!(!shown.contains("Google Play"), "{shown}");
    assert!(shown.contains("APKPure"), "{shown}");
    assert!(shown.contains("signing certificate"), "{shown}");
}

#[test]
fn the_refusal_a_user_meets_explains_nothing_about_the_engineering() {
    // Asserted so that a later edit adding "for the reasons in ADR-015" fails: a player who
    // pressed a button gets no engineering.
    let shown = Source::official().unwrap_err().to_string();
    for engineering in ["ADR", "mirror", "CDN", "download.rs", URL_ENV, HASH_ENV] {
        assert!(!shown.contains(engineering), "{engineering:?} is in {shown:?}");
    }
    assert!(shown.len() < 220, "{} characters is a paragraph: {shown}", shown.len());
}

#[test]
fn a_split_url_without_its_hash_is_refused_and_names_the_variable() {
    // The half-configured case for the second pair. Unlike the message
    // above, this one names the variable: whoever reads it set one of them.
    let hash = Sha256Hash::of(b"").to_string();
    let e = Parts::configured_by(&only(&[
        (URL_ENV, "https://example.invalid/base.apk"),
        (HASH_ENV, &hash),
        (SPLIT_URL_ENV, "https://example.invalid/split.apk"),
    ]))
    .unwrap_err();
    assert!(e.to_string().contains(SPLIT_HASH_ENV), "{e}");
}

#[test]
fn an_unset_split_pair_is_a_universal_build_rather_than_an_error() {
    // The ordinary case for somebody who has one archive with everything in
    // it. `None` and a refusal have to stay different answers.
    let hash = Sha256Hash::of(b"").to_string();
    let parts =
        Parts::configured_by(&only(&[(URL_ENV, "https://example.invalid/base.apk"), (HASH_ENV, &hash)])).unwrap();
    assert_eq!(parts.split, None);
    assert_eq!(parts.named().len(), 1);
}

#[test]
fn both_halves_are_fetched_under_the_names_cordial_stores_them_as() {
    // The two-APK trap, at the level this module can state it: whatever the
    // distribution URLs are called, the pair is base and split in that
    // order. `install` is where the engine's actual location is checked.
    let hash = Sha256Hash::of(b"").to_string();
    let parts = Parts::configured_by(&only(&[
        (URL_ENV, "https://example.invalid/download?id=1"),
        (HASH_ENV, &hash),
        (SPLIT_URL_ENV, "https://example.invalid/download?id=2"),
        (SPLIT_HASH_ENV, &hash),
    ]))
    .unwrap();
    let named: Vec<&str> = parts.named().iter().map(|(name, _)| *name).collect();
    assert_eq!(named, vec![crate::install::BASE_APK, crate::install::SPLIT_APK]);
}

#[test]
fn the_probe_constants_point_at_roblox_and_carry_their_control() {
    // Only the probe uses these, so nothing else would notice one edited to another host. The
    // desktop path is what makes a 403 on the Android one readable.
    assert!(DEPLOY_HISTORY.starts_with("https://setup.rbxcdn.com/"), "{DEPLOY_HISTORY}");
    assert!(ANDROID_DEPLOY_HISTORY.starts_with("https://setup.rbxcdn.com/"), "{ANDROID_DEPLOY_HISTORY}");
    assert_ne!(DEPLOY_HISTORY, ANDROID_DEPLOY_HISTORY);
}

#[test]
fn a_configured_url_without_a_hash_is_refused() {
    // Half-configuring this must not silently fetch.
    let e = Source::configured_by(&only(&[(URL_ENV, "https://example.invalid/base.apk")])).unwrap_err();
    assert!(matches!(e, Refusal::NoSource(_)), "{e}");
    assert!(e.to_string().contains(HASH_ENV), "{e}");
}

#[test]
fn the_file_name_comes_from_the_url_and_never_from_the_server() {
    assert_eq!(file_name_for("https://x.invalid/a/b/base.apk"), "base.apk");
    assert_eq!(file_name_for("https://x.invalid/base.apk?token=1"), "base.apk");
    assert_eq!(file_name_for("https://x.invalid/"), "base.apk");
    assert_eq!(file_name_for("https://x.invalid/.."), "base.apk");
}
