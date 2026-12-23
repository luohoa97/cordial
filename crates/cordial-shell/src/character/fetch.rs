//! Getting the character's files from Roblox, and keeping them.
//!
//! The address of a character's 3D files is only given to somebody signed in, so
//! asking for it is the one request here that carries the login. It is made
//! only when there is no copy, or when the public picture of the character shows
//! that it was changed, and never within [`BETWEEN`] of the last time. Everything
//! else is public and goes out without it.
//!
//! Blocking throughout: call it from a worker, and only when the profile's VPN
//! check allows it (ADR-016).

use std::io::Write as _;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::model::{self, Files};

/// How the requests are made. The bodies, or `None` when there was no good
/// answer. Neither the addresses nor the answers go to the log.
pub struct Transport<'a> {
    /// GET an address without an account.
    pub public: &'a dyn Fn(&str) -> Option<Vec<u8>>,
    /// Ask `thumbnails.roblox.com/v1/users/avatar-3d` for this user, signed in.
    pub signed_in: &'a dyn Fn(u64) -> Option<Vec<u8>>,
    /// Before asking again for something Roblox is still making.
    pub wait: &'a dyn Fn(Duration),
}

/// The first line of the kept file. The files follow, one after the other.
#[derive(Serialize, Deserialize)]
struct Header {
    schema: u32,
    user: u64,
    /// The public picture this copy belongs to.
    picture: String,
    obj: usize,
    mtl: usize,
    textures: Vec<(String, usize)>,
}

const SCHEMA: u32 = 1;

/// Between one round of signed-in requests and the next, whatever came of the
/// last one.
const BETWEEN: Duration = Duration::from_secs(10 * 60);

/// Whether a signed-in round may start now, and write down that it did. Beside
/// the copy, so starting the launcher again does not start the wait again.
fn may_ask(kept: &Path) -> bool {
    let stamp = kept.with_extension("asked");
    let last = std::fs::metadata(&stamp).and_then(|about| about.modified());
    // One from the future says nothing: the clock was set back.
    if last.is_ok_and(|at| SystemTime::now().duration_since(at).is_ok_and(|ago| ago < BETWEEN)) {
        return false;
    }
    // Where this cannot be written down, nothing would hold the next one back.
    let folder = kept.parent().map_or(Ok(()), std::fs::create_dir_all);
    folder.and_then(|()| std::fs::write(&stamp, "\n")).is_ok()
}

/// The files of `user`'s character: the copy in `kept` while it is still right,
/// or new ones, which are then kept there.
///
/// An old copy is better than none, so it is what comes back when Roblox does
/// not answer, or was asked a moment ago.
pub fn files(kept: &Path, user: u64, transport: &Transport<'_>) -> Option<Files> {
    let copy = load(kept, user);
    let picture = picture(user, transport);
    match copy {
        Some((of, files)) if picture.is_none() || picture.as_ref() == Some(&of) => Some(files),
        copy => {
            let new = if may_ask(kept) { fetch(user, transport) } else { None };
            let Some(new) = new else { return copy.map(|(_, files)| files) };
            if let Err(e) = save(kept, user, &picture.unwrap_or_default(), &new) {
                tracing::debug!(target: "window", "could not keep the character: {e}");
            }
            Some(new)
        }
    }
}

/// Ask until Roblox has finished what it was asked for. It draws a changed
/// character only when somebody asks.
fn finished(ask: impl Fn() -> Option<Vec<u8>>, transport: &Transport<'_>) -> Option<Value> {
    for wait in [2, 4, 8, 0] {
        let answer: Value = serde_json::from_slice(&ask()?).ok()?;
        // One endpoint answers with a list and the other without.
        let entry = answer["data"].get(0).unwrap_or(&answer);
        match entry["state"].as_str()? {
            "Completed" => return Some(entry.clone()),
            "Pending" if wait > 0 => (transport.wait)(Duration::from_secs(wait)),
            _ => return None,
        }
    }
    None
}

/// The address of the public picture, which changes with the character.
fn picture(user: u64, transport: &Transport<'_>) -> Option<String> {
    let asked = format!(
        "https://thumbnails.roblox.com/v1/users/avatar?userIds={user}&size=720x720&format=Png&isCircular=false"
    );
    finished(|| (transport.public)(&asked), transport)?["imageUrl"].as_str().map(str::to_owned)
}

fn fetch(user: u64, transport: &Transport<'_>) -> Option<Files> {
    let entry = finished(|| (transport.signed_in)(user), transport)?;
    let about = (transport.public)(entry["imageUrl"].as_str().filter(|url| is_robloxs(url))?)?;
    let about: Value = serde_json::from_slice(&model::unpacked(about)?).ok()?;
    let get = |hash: &Value| {
        let hash = hash.as_str()?;
        let bytes = (transport.public)(&address(hash)?)?;
        Some((hash.to_owned(), model::unpacked(bytes)?))
    };
    let textures = about["textures"].as_array()?;
    if textures.len() > model::MOST_TEXTURES {
        return None;
    }
    let textures = textures.iter().map(get).collect::<Option<_>>()?;
    Some(Files { obj: get(&about["obj"])?.1, mtl: get(&about["mtl"])?.1, textures })
}

/// Only Roblox's own image servers, because the address comes out of an answer.
fn is_robloxs(url: &str) -> bool {
    let host = url.strip_prefix("https://").and_then(|rest| rest.split('/').next());
    host.is_some_and(|host| {
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-.".contains(&b);
        host.ends_with(".rbxcdn.com") && host.bytes().all(plain)
    })
}

/// Where a file is, by its hash. Which of the eight servers has it is worked out
/// from the hash, as Roblox's own pages do.
fn address(hash: &str) -> Option<String> {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    if !(16..=128).contains(&hash.len()) || !hash.bytes().all(plain) {
        return None;
    }
    let server = hash.bytes().fold(31, |n, b| n ^ b) % 8;
    Some(format!("https://t{server}.rbxcdn.com/{hash}"))
}

fn load(kept: &Path, user: u64) -> Option<(String, Files)> {
    let bytes = std::fs::read(kept).ok()?;
    let end = bytes.iter().position(|&b| b == b'\n')?;
    let header: Header = serde_json::from_slice(&bytes[..end]).ok()?;
    if header.schema != SCHEMA || header.user != user {
        return None;
    }
    let mut rest = &bytes[end + 1..];
    let mut take = |size: usize| {
        let (part, after) = (rest.get(..size)?, rest.get(size..)?);
        rest = after;
        Some(part.to_vec())
    };
    let (obj, mtl) = (take(header.obj)?, take(header.mtl)?);
    let textures = header.textures.into_iter().map(|(name, size)| Some((name, take(size)?))).collect::<Option<_>>()?;
    Some((header.picture, Files { obj, mtl, textures }))
}

/// One file and renamed into place, so there is never half a character.
fn save(kept: &Path, user: u64, picture: &str, files: &Files) -> std::io::Result<()> {
    let header = Header {
        schema: SCHEMA,
        user,
        picture: picture.to_owned(),
        obj: files.obj.len(),
        mtl: files.mtl.len(),
        textures: files.textures.iter().map(|(name, bytes)| (name.clone(), bytes.len())).collect(),
    };
    let folder = kept.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(folder)?;
    let new = kept.with_extension(format!("new-{}", std::process::id()));
    let written = std::fs::File::create(&new).and_then(|mut file| {
        file.write_all(&serde_json::to_vec(&header)?)?;
        file.write_all(b"\n")?;
        for bytes in [&files.obj, &files.mtl].into_iter().chain(files.textures.iter().map(|(_, bytes)| bytes)) {
            file.write_all(bytes)?;
        }
        std::fs::rename(&new, kept)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::{BufRead as _, BufReader};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    const HASH: &str = "30DAY-0123456789";

    /// A server that answers like Roblox's three, by the host in the path.
    /// `None` is a 404. It says what it was asked for.
    fn serve(answer: impl Fn(&str, usize) -> Option<Vec<u8>> + Send + 'static) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let mut socket = socket.unwrap();
                let mut lines = BufReader::new(socket.try_clone().unwrap()).lines();
                let first = lines.next().unwrap().unwrap();
                let mut path = first.split(' ').nth(1).unwrap().to_owned();
                for line in lines.map(Result::unwrap).take_while(|line| !line.is_empty()) {
                    if line.to_lowercase().starts_with("cookie:") {
                        path += " signed in";
                    }
                }
                let before = log.lock().unwrap().iter().filter(|p| **p == path).count();
                log.lock().unwrap().push(path.clone());
                let (status, body) = match answer(&path, before) {
                    Some(body) => ("200 OK", body),
                    None => ("404 Not Found", Vec::new()),
                };
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = socket.write_all(head.as_bytes()).and_then(|()| socket.write_all(&body));
            }
        });
        (base, asked)
    }

    fn get(base: &str, url: &str, cookie: Option<&str>) -> Option<Vec<u8>> {
        let mut request = ureq::get(format!("{base}/{}", url.strip_prefix("https://")?));
        if let Some(cookie) = cookie {
            request = request.header("Cookie", cookie);
        }
        request.call().ok()?.body_mut().read_to_vec().ok()
    }

    fn files_from(base: &str, kept: &Path) -> (Option<Files>, Vec<u64>) {
        let waited = RefCell::new(Vec::new());
        let got = files(
            kept,
            7,
            &Transport {
                public: &|url| get(base, url, None),
                signed_in: &|user| {
                    let url = format!("https://thumbnails.roblox.com/v1/users/avatar-3d?userId={user}");
                    get(base, &url, Some("a=b"))
                },
                wait: &|time| waited.borrow_mut().push(time.as_secs()),
            },
        );
        (got, waited.into_inner())
    }

    fn roblox(path: &str, picture: &str) -> Option<Vec<u8>> {
        let made = model::made_up::files(6);
        let json = |v: Value| Some(v.to_string().into_bytes());
        match path {
            "/thumbnails.roblox.com/v1/users/avatar?userIds=7&size=720x720&format=Png&isCircular=false" => {
                json(serde_json::json!({ "data": [{ "targetId": 7, "state": "Completed", "imageUrl": picture }] }))
            }
            "/thumbnails.roblox.com/v1/users/avatar-3d?userId=7 signed in" => json(
                serde_json::json!({ "targetId": 7, "state": "Completed", "imageUrl": "https://t0.rbxcdn.com/about" }),
            ),
            "/t0.rbxcdn.com/about" => json(serde_json::json!({
                "obj": "30DAY-obj-obj-obj", "mtl": "30DAY-mtl-mtl-mtl", "textures": [HASH],
            })),
            path if path.ends_with("/30DAY-obj-obj-obj") => Some(made.obj),
            path if path.ends_with("/30DAY-mtl-mtl-mtl") => Some(made.mtl),
            path if path.ends_with(HASH) => Some(made.textures[0].1.clone()),
            _ => None,
        }
    }

    /// As if the last signed-in round had been this long ago.
    fn age(kept: &Path, ago: Duration) {
        let stamp = std::fs::File::options().write(true).open(kept.with_extension("asked")).unwrap();
        stamp.set_modified(SystemTime::now() - ago).unwrap();
    }

    fn signed_in(asked: &Mutex<Vec<String>>) -> usize {
        asked.lock().unwrap().iter().filter(|path| path.ends_with("signed in")).count()
    }

    #[test]
    fn the_login_is_used_for_a_new_character_and_not_for_a_known_one() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("character/default.avatar");
        let (base, asked) = serve(|path, _| roblox(path, "one"));
        let (first, _) = files_from(&base, &kept);
        assert_eq!(first, Some(model::made_up::files(6)));
        assert!(model::read(&first.clone().unwrap()).is_some());
        assert_eq!(signed_in(&asked), 1);
        // The only thing asked with the login is the address of the 3D files.
        assert!(asked.lock().unwrap().iter().all(|p| p.contains("avatar-3d") == p.ends_with("signed in")));
        assert_eq!(files_from(&base, &kept).0, first);
        assert_eq!(signed_in(&asked), 1);

        // Changed: asked again, once, and not right after the last time.
        let (base, asked) = serve(|path, _| roblox(path, "two"));
        assert_eq!(files_from(&base, &kept).0, first);
        assert_eq!(signed_in(&asked), 0);
        age(&kept, BETWEEN);
        assert_eq!(files_from(&base, &kept).0, first);
        assert_eq!(files_from(&base, &kept).0, first);
        assert_eq!(signed_in(&asked), 1);

        // No answer at all: the copy, and the login stays here.
        let (base, asked) = serve(|_, _| None);
        assert_eq!(files_from(&base, &kept).0, first);
        assert_eq!(signed_in(&asked), 0);
        // Another account in the same profile does not get it.
        assert!(load(&kept, 8).is_none());
        // The copy and the stamp.
        assert_eq!(std::fs::read_dir(kept.parent().unwrap()).unwrap().count(), 2);
    }

    #[test]
    fn a_round_that_failed_is_not_repeated_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("kept");
        let (base, asked) = serve(|path, _| if path.contains("avatar-3d") { None } else { roblox(path, "one") });
        for (ago, rounds) in [(None, 1), (None, 1), (Some(BETWEEN - Duration::from_secs(60)), 1), (Some(BETWEEN), 2)] {
            if let Some(ago) = ago {
                age(&kept, ago);
            }
            assert_eq!(files_from(&base, &kept).0, None);
            assert_eq!(signed_in(&asked), rounds, "{ago:?}");
        }
        // Set an hour ahead and back again.
        let stamp = std::fs::File::options().write(true).open(kept.with_extension("asked")).unwrap();
        stamp.set_modified(SystemTime::now() + Duration::from_secs(3600)).unwrap();
        files_from(&base, &kept);
        assert_eq!(signed_in(&asked), 3);
        // Nowhere to write it down: not asked at all.
        std::fs::write(dir.path().join("file"), "").unwrap();
        files_from(&base, &dir.path().join("file/kept"));
        assert_eq!(signed_in(&asked), 3);
    }

    /// For looking at the launcher without a login or a network:
    /// `CORDIAL_TEST_AVATAR` is a folder with `avatar.obj`, `avatar.mtl` and the
    /// textures, `CORDIAL_TEST_KEPT` the file to write and `CORDIAL_TEST_USER`
    /// whose it is.
    #[test]
    #[ignore = "needs a real avatar, which must never be in the repository"]
    fn keep_a_copy_from_a_folder() {
        let path = |name| std::path::PathBuf::from(std::env::var_os(name).unwrap());
        let from = path("CORDIAL_TEST_AVATAR");
        let file = |name: &str| std::fs::read(from.join(name)).unwrap();
        let textures = std::fs::read_dir(&from)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| !name.starts_with("avatar.") && !name.ends_with(".json"))
            .map(|name| (name.clone(), file(&name)))
            .collect();
        let files = Files { obj: file("avatar.obj"), mtl: file("avatar.mtl"), textures };
        assert!(model::read(&files).is_some());
        let user = std::env::var("CORDIAL_TEST_USER").unwrap().parse().unwrap();
        save(&path("CORDIAL_TEST_KEPT"), user, "", &files).unwrap();
    }

    #[test]
    fn it_waits_for_a_character_in_the_making_and_not_for_ever() {
        let dir = tempfile::tempdir().unwrap();
        let pending = || Some(br#"{ "targetId": 7, "state": "Pending", "imageUrl": "" }"#.to_vec());
        let (base, asked) =
            serve(
                move |path, before| {
                    if path.contains("avatar-3d") && before < 2 {
                        pending()
                    } else {
                        roblox(path, "one")
                    }
                },
            );
        let (got, waited) = files_from(&base, &dir.path().join("a"));
        assert!(got.is_some());
        assert_eq!((waited, signed_in(&asked)), (vec![2, 4], 3));
        let (base, asked) =
            serve(move |path, _| if path.contains("avatar-3d") { pending() } else { roblox(path, "one") });
        let (got, waited) = files_from(&base, &dir.path().join("b"));
        assert!(got.is_none());
        assert_eq!((waited, signed_in(&asked)), (vec![2, 4, 8], 4));
    }

    #[test]
    fn a_strange_answer_is_no_character() {
        let dir = tempfile::tempdir().unwrap();
        let answers = [
            ("avatar-3d", "{}"),
            ("avatar-3d", "not json"),
            ("avatar-3d", r#"{"state":"Blocked"}"#),
            ("avatar-3d", r#"{"state":"Completed","imageUrl":"https://example.com/about"}"#),
            ("about", "[]"),
            ("about", r#"{"obj":"../../../../etc/passwd","mtl":"30DAY-mtl-mtl-mtl","textures":[]}"#),
            ("about", r#"{"obj":"30DAY-obj-obj-obj","mtl":"30DAY-mtl-mtl-mtl","textures":[1]}"#),
            ("30DAY-obj", "\x1f\u{8b}"),
        ];
        for (n, (path, answer)) in answers.into_iter().enumerate() {
            // The last is the start of a gzip and nothing after it.
            let body = if path == "30DAY-obj" { vec![0x1f, 0x8b] } else { answer.as_bytes().to_vec() };
            let (base, _) =
                serve(move |asked, _| if asked.contains(path) { Some(body.clone()) } else { roblox(asked, "one") });
            // Each its own, or only the first would be asked for.
            let kept = dir.path().join(n.to_string());
            assert_eq!(files_from(&base, &kept).0, None, "{answer}");
            assert!(!kept.exists());
        }
    }

    #[test]
    fn only_robloxs_servers_are_asked() {
        assert!(is_robloxs("https://t3.rbxcdn.com/30DAY-x"));
        for bad in [
            "http://t3.rbxcdn.com/x",
            "https://rbxcdn.com.example.com/x",
            "https://example.com/.rbxcdn.com",
            "https://example.com?.rbxcdn.com/",
            "https://a@evil.example#.rbxcdn.com/",
            "https://t3.rbxcdn.com:8080/x",
            "",
        ] {
            assert!(!is_robloxs(bad), "{bad}");
        }
        assert_eq!(address(HASH).as_deref(), Some("https://t4.rbxcdn.com/30DAY-0123456789"));
        for bad in ["", "short", "30DAY-0123456789/..", "30DAY-0123456789?a=b", &"a".repeat(129)] {
            assert_eq!(address(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_damaged_copy_is_no_copy() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("kept");
        save(&kept, 7, "one", &model::made_up::files(6)).unwrap();
        let whole = std::fs::read(&kept).unwrap();
        assert!(load(&kept, 7).is_some());
        for bad in [&whole[..whole.len() - 1], &whole[..30], b"", b"{}\n"] {
            std::fs::write(&kept, bad).unwrap();
            assert!(load(&kept, 7).is_none());
        }
        let huge = br#"{"schema":1,"user":7,"picture":"","obj":18446744073709551615,"mtl":1,"textures":[]}"#;
        std::fs::write(&kept, [huge, &b"\nabc"[..]].concat()).unwrap();
        assert!(load(&kept, 7).is_none());
    }
}
