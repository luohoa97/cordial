use super::*;
use crate::scratch;

/// A response captured from the live service, absent unless somebody has run the probe. The
/// tests skip rather than fake it: a synthetic blob would only prove the reader agrees with
/// itself.
fn captured() -> Option<Vec<u8>> {
    let p = std::env::var_os("CORDIAL_APKPURE_FIXTURE")?;
    std::fs::read(p).ok()
}

#[test]
fn a_run_of_digits_with_no_dot_is_not_a_version() {
    assert!(markers(b"\x00123456\x3a\x00").is_empty());
}

#[test]
fn a_version_inside_a_longer_token_is_not_a_marker() {
    // Preceded by a name byte, so it is part of something else.
    assert!(markers(b"build9.9.9\x3a").is_empty());
    assert_eq!(markers(b"\x009.9.9\x3a")[0].name, "9.9.9");
}

#[test]
fn a_version_not_terminated_by_the_colon_tag_is_not_a_marker() {
    assert!(markers(b"\x009.9.9\x40").is_empty());
}

/// **The condition that stops a code being attached to the wrong name.**
/// Everything else about the backward scan can hold while the two fields
/// belong to different records; only adjacency rules that out.
#[test]
fn a_version_code_separated_from_its_name_is_not_accepted() {
    let mut d = Vec::new();
    d.push(0x2a);
    d.push(4);
    d.extend_from_slice(b"2908");
    d.push(0x32);
    d.push(5);
    d.extend_from_slice(&[0, 0, 0, 0]); // something between, so not adjacent
    d.extend_from_slice(b"1.2.3");
    d.push(0x3a);
    let m = markers(&d);
    assert_eq!(m.len(), 1);
    assert_eq!(code_before(&d, &m[0]), None);
}

#[test]
fn a_well_formed_record_yields_its_code() {
    let mut d = vec![0u8];
    d.push(0x2a);
    d.push(4);
    d.extend_from_slice(b"2908");
    d.push(0x32);
    d.push(5);
    d.extend_from_slice(b"1.2.3");
    d.push(0x3a);
    let m = markers(&d);
    assert_eq!(m[0].name, "1.2.3");
    assert_eq!(code_before(&d, &m[0]), Some(2908));
}

fn record(code: &str, name: &str) -> Vec<u8> {
    let mut d = vec![0u8, 0x2a, code.len() as u8];
    d.extend_from_slice(code.as_bytes());
    d.push(0x32);
    d.push(name.len() as u8);
    d.extend_from_slice(name.as_bytes());
    d.push(0x3a);
    d
}

/// Listed once each and newest first, whatever order the records came in.
#[test]
fn the_version_list_is_deduplicated_and_ordered_by_code() {
    let mut d = record("2908", "2.734.917");
    d.extend(record("3101", "2.738.1397"));
    d.extend(record("2908", "2.734.917"));
    // A dotted number with no code beside it is not a version.
    d.extend_from_slice(b"\x001.2.3\x3a");
    let names: Vec<String> = versions_in(&d).into_iter().map(|a| a.name).collect();
    assert_eq!(names, ["2.738.1397", "2.734.917"]);
}

#[test]
fn a_record_that_ends_just_after_the_tag_has_no_url() {
    for record in [b"APKJ".as_slice(), b"APKJ\x10", b"APKJ\x10\x01"] {
        assert!(urls_in(record).is_empty(), "{record:?}");
    }
}

#[test]
fn a_url_that_is_not_https_is_not_taken_from_a_record() {
    let mut r = b"XAPKJ".to_vec();
    r.extend_from_slice(&[0x00, 0x00]);
    r.extend_from_slice(b"http://evil.example/x.apk");
    assert!(urls_in(&r).is_empty());
}

/// The reader against a real response, if one has been captured. This is
/// the only test here that says anything about the actual service.
#[test]
fn the_captured_response_reads_the_way_the_module_header_records() {
    let Some(d) = captured() else {
        eprintln!("skipped: no captured response (set CORDIAL_APKPURE_FIXTURE)");
        return;
    };
    let marks = markers(&d);
    assert!(marks.len() > 3, "expected several versions, found {}", marks.len());
    let code = code_before(&d, &marks[0]).expect("the newest version must have a code");
    assert!(code > 0);
    let urls = downloads_for(&d, &marks[0].name);
    assert!(!urls.is_empty(), "the newest version must offer a download");
    for u in &urls {
        url_policy::check(u, &Mirror::default().download_allowed())
            .unwrap_or_else(|e| panic!("a real download URL must pass the allow-list: {e}"));
    }
    eprintln!("captured: {} at code {code}, {} download(s)", marks[0].name, urls.len());
}

/// A zip holding whatever entries are named. Same shape as `apk`'s and
/// `install`'s own fixture: the entry path is what `held` acts on, and
/// nothing here is a real Roblox byte.
fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, body) in entries {
        w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(&mut w, body).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// The common case, and why `fetch` can stop after one candidate: one pass sets both halves
/// from a monolithic archive.
#[test]
fn held_finds_both_halves_in_one_monolithic_archive() {
    let dir = scratch("monolithic");
    let one = dir.join("one.apk");
    std::fs::write(&one, zip_of(&[("assets/x.json", b"{}" as &[u8]), (crate::apk::LIBRARY_IN_APK, b"\x7fELF")]))
        .unwrap();
    let (engine, assets) = held(std::slice::from_ref(&one));
    assert_eq!(engine.as_deref(), Some(one.as_path()));
    assert_eq!(assets.as_deref(), Some(one.as_path()));
}

/// **The case that must not stop the loop early.** A real split build
/// needs both files; asking after only the first has landed must say so
/// plainly rather than reporting the archive that has arrived as enough.
#[test]
fn held_needs_both_files_when_the_build_is_genuinely_split() {
    let dir = scratch("split");
    let base = dir.join("base.apk");
    let split = dir.join("split.apk");
    std::fs::write(&base, zip_of(&[("assets/x.json", b"{}")])).unwrap();
    std::fs::write(&split, zip_of(&[(crate::apk::LIBRARY_IN_APK, b"\x7fELF")])).unwrap();

    let (engine, assets) = held(std::slice::from_ref(&base));
    assert!(engine.is_none(), "the base half alone carries no engine");
    assert!(assets.is_some(), "and it does carry the assets it was checked for");

    let (engine, assets) = held(&[base.clone(), split.clone()]);
    assert_eq!(engine.as_deref(), Some(split.as_path()));
    assert_eq!(assets.as_deref(), Some(base.as_path()));
}

#[test]
fn held_finds_neither_in_an_archive_with_no_engine_and_no_assets() {
    let dir = scratch("neither");
    let apk = dir.join("nothing.apk");
    std::fs::write(&apk, zip_of(&[("AndroidManifest.xml", b"x")])).unwrap();
    let (engine, assets) = held(&[apk]);
    assert!(engine.is_none() && assets.is_none());
}

#[test]
fn an_engine_with_no_assets_anywhere_is_not_a_build() {
    let dir = scratch("engine-only");
    let split = dir.join("split.apk");
    std::fs::write(&split, zip_of(&[(crate::apk::LIBRARY_IN_APK, b"\x7fELF")])).unwrap();
    assert!(classify(&[split]).is_none(), "nothing here can serve as the base");
}

/// `classify` has to agree with `held` once both halves are in.
#[test]
fn classify_still_pairs_a_split_build_correctly() {
    let dir = scratch("classify-split");
    let base = dir.join("base.apk");
    let split = dir.join("split.apk");
    std::fs::write(&base, zip_of(&[("assets/x.json", b"{}")])).unwrap();
    std::fs::write(&split, zip_of(&[(crate::apk::LIBRARY_IN_APK, b"\x7fELF")])).unwrap();
    let archives = classify(&[base.clone(), split.clone()]).expect("both halves are present");
    assert_eq!(archives.base, base);
    assert_eq!(archives.split, split);
}

const LIMIT: Duration = Duration::from_millis(400);

/// What one request to the test server is answered with: a head, then `body` in ten pieces
/// `pause` apart. A `body` shorter than the head's length leaves the client waiting.
struct Reply {
    head: String,
    body: Vec<u8>,
    pause: Duration,
}

fn reply(status: &str, headers: &str, length: usize, body: &[u8], pause_ms: u64) -> Reply {
    Reply {
        head: format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\n{headers}Connection: close\r\n\r\n"),
        body: body.to_vec(),
        pause: Duration::from_millis(pause_ms),
    }
}

/// Fetch from a server on 127.0.0.1 that answers with what `answer` makes of each request.
/// Returns the outcome, the file that was left and the requests made.
fn fetched(
    name: &str,
    answer: impl Fn(usize, &str) -> Reply + Send + 'static,
) -> (Result<(), Unreachable>, Option<Vec<u8>>, Vec<String>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/a.apk", listener.local_addr().unwrap());
    let (seen, requests) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for (i, stream) in listener.incoming().enumerate() {
            let mut stream = stream.unwrap();
            let mut request = Vec::new();
            let mut byte = [0u8];
            while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                request.push(byte[0]);
            }
            let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
            let Reply { head, body, pause } = answer(i, &request);
            let _ = seen.send(request);
            std::thread::spawn(move || {
                let _ = stream.write_all(head.as_bytes());
                for piece in body.chunks(body.len().div_ceil(10).max(1)) {
                    std::thread::sleep(pause);
                    if stream.write_all(piece).is_err() {
                        return;
                    }
                }
                // Held open until the client gives up.
                let _ = stream.read(&mut [0u8]);
            });
        }
    });
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(LIMIT)).build().into();
    let dest = scratch(name).join("a.apk");
    let outcome = receive(
        &mut |headers| {
            let mut request = agent.get(&url);
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            let response =
                request.call().map_err(|e| Unreachable::Transport { url: url.clone(), why: e.to_string() })?;
            Ok((url.clone(), response))
        },
        &[Duration::from_millis(1); 2],
        &crate::provider::Cancel::new(),
        &dest,
        &mut |_| {},
    );
    assert!(!dest.with_extension("partial").exists(), "no partial file is left behind");
    (outcome, std::fs::read(&dest).ok(), requests.try_iter().collect())
}

/// Bytes that pass the ZIP check and differ from place to place, so a misjoin shows.
fn archive(seed: u8) -> Vec<u8> {
    let mut d = b"PK\x03\x04".to_vec();
    d.extend((0..4000u32).map(|i| (i % 251) as u8 ^ seed));
    d
}

/// Where a request's `Range` starts.
fn from_byte(request: &str) -> usize {
    request.split("range: bytes=").nth(1).and_then(|r| r.split('-').next()?.parse().ok()).unwrap_or(0)
}

/// The rest of `file` from where `request` asks, under `etag`.
fn rest_of(file: &[u8], request: &str, etag: &str, pause_ms: u64) -> Reply {
    let at = from_byte(request);
    let headers = format!("ETag: {etag}\r\nContent-Range: bytes {at}-{}/{}\r\n", file.len() - 1, file.len());
    reply("206 Partial Content", &headers, file.len() - at, &file[at..], pause_ms)
}

/// Ten pieces 150 ms apart take 1.5 s, several times the limit.
#[test]
fn a_slow_transfer_that_outlasts_the_time_limit_is_continued() {
    let file = archive(0);
    let served = file.clone();
    let (outcome, got, requests) = fetched("slow", move |i, request| match i {
        0 => reply("200 OK", "ETag: \"a\"\r\n", served.len(), &served, 150),
        _ => rest_of(&served, request, "\"a\"", 150),
    });
    outcome.expect("a moving download finishes");
    assert_eq!(got.unwrap(), file);
    assert!(requests.len() > 1 && requests[1].contains("if-range: \"a\""), "{requests:?}");
}

#[test]
fn a_stalled_server_ends_in_an_error() {
    let file = archive(0);
    let (outcome, got, requests) = fetched("stalled", move |i, request| match i {
        0 => reply("200 OK", "ETag: \"a\"\r\n", file.len(), &file[..1000], 1),
        // The rest is promised and never sent.
        _ => reply(
            "206 Partial Content",
            &format!("Content-Range: bytes {}-{}/{}\r\n", from_byte(request), file.len() - 1, file.len()),
            file.len() - from_byte(request),
            b"",
            1,
        ),
    });
    assert!(matches!(outcome, Err(Unreachable::Transport { .. })), "{outcome:?}");
    assert!(got.is_none());
    assert_eq!(requests.len(), 2, "one that brought bytes, one that brought none");
}

/// What a network that is not back yet looks like: no answer at all.
fn nothing() -> Reply {
    Reply { head: String::new(), body: Vec::new(), pause: Duration::ZERO }
}

#[test]
fn a_network_that_comes_back_late_does_not_cost_the_download() {
    let file = archive(0);
    let served = file.clone();
    let (outcome, got, requests) = fetched("late", move |i, request| match i {
        0 => reply("200 OK", "ETag: \"a\"\r\n", served.len(), &served[..1000], 1),
        1 | 2 => nothing(),
        _ => rest_of(&served, request, "\"a\"", 1),
    });
    outcome.expect("continued once the network was back");
    assert_eq!(got.unwrap(), file);
    assert_eq!(requests.len(), 4, "{requests:?}");
    assert!(requests[1..].iter().all(|r| r.contains("range: bytes=1000-")), "{requests:?}");
}

#[test]
fn a_network_that_stays_away_ends_in_an_error() {
    let file = archive(0);
    let (outcome, got, requests) = fetched("away", move |i, _| match i {
        0 => reply("200 OK", "ETag: \"a\"\r\n", file.len(), &file[..1000], 1),
        _ => nothing(),
    });
    assert!(matches!(outcome, Err(Unreachable::Transport { .. })), "{outcome:?}");
    assert!(got.is_none());
    assert_eq!(requests.len(), 4, "the download, its continuation and one more try after each pause");
}

#[test]
fn stop_is_heard_while_waiting_for_the_network() {
    let cancel = crate::provider::Cancel::new();
    cancel.stop();
    assert!(matches!(wait(Duration::from_secs(3600), &cancel), Err(Unreachable::Cancelled)));
}

#[test]
fn a_file_that_changed_between_attempts_is_not_spliced() {
    // A server that honours `If-Range` sends the whole new file.
    let new = archive(0x55);
    let served = new.clone();
    let (outcome, got, _) = fetched("changed", move |i, _| match i {
        0 => reply("200 OK", "ETag: \"a\"\r\n", served.len(), &archive(0)[..1000], 1),
        _ => reply("200 OK", "ETag: \"b\"\r\n", served.len(), &served, 1),
    });
    outcome.expect("started again from the new file");
    assert_eq!(got.unwrap(), new);

    // One that does not is caught by the ETag on its 206.
    let (outcome, got, _) = fetched("changed-206", |i, request| match i {
        0 => reply("200 OK", "ETag: \"a\"\r\n", archive(0).len(), &archive(0)[..1000], 1),
        _ => rest_of(&archive(0x55), request, "\"b\"", 1),
    });
    assert!(matches!(outcome, Err(Unreachable::Malformed { .. })), "{outcome:?}");
    assert!(got.is_none());
}

#[test]
fn a_server_that_ignores_range_still_gives_the_right_bytes() {
    let file = archive(0);
    let served = file.clone();
    let (outcome, got, requests) = fetched("no-range", move |i, _| {
        let sent = if i == 0 { &served[..1000] } else { &served[..] };
        reply("200 OK", "ETag: \"a\"\r\n", served.len(), sent, 1)
    });
    outcome.expect("started again from zero");
    assert_eq!(got.unwrap(), file);
    assert!(requests[1].contains("range: bytes=1000-"), "{requests:?}");
}

/// Against the real mirror, so run by hand: `cargo test -p cordial-update
/// -- --ignored the_live_mirror_lists`. The fixtures above pin the parser to
/// a shape; this is the only check that the shape is still the one served.
#[test]
#[ignore = "network"]
fn the_live_mirror_lists_versions() {
    let listed = offered().expect("the mirror answered with a version list");
    for a in &listed {
        println!("{} ({})", a.name, a.code);
    }
    assert!(!listed.is_empty());
    assert!(listed.windows(2).all(|w| w[0].code > w[1].code), "newest first, no repeats");
}
