//! Getting the character's files from Roblox, and keeping them.
//!
//! Asking for the address of a character's 3D files is the one request here
//! that carries the login. It is made only when there is no copy or the public
//! picture shows a change, and never within [`BETWEEN`] of the last time.
//!
//! Blocking: call it from a worker, and only when the profile's VPN check
//! allows it (ADR-016).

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
/// or new ones, then kept there. An old copy is better than none, so it is
/// returned when Roblox does not answer or was just asked.
pub fn files(kept: &Path, user: u64, transport: &Transport<'_>) -> Option<Files> {
    let copy = load(kept, user);
    let picture = picture(user, transport.public, transport.wait);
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
fn finished(ask: impl Fn() -> Option<Vec<u8>>, wait_for: &dyn Fn(Duration)) -> Option<Value> {
    for wait in [2, 4, 8, 0] {
        let answer: Value = serde_json::from_slice(&ask()?).ok()?;
        // One endpoint answers with a list and the other without.
        let entry = answer["data"].get(0).unwrap_or(&answer);
        match entry["state"].as_str()? {
            "Completed" => return Some(entry.clone()),
            "Pending" if wait > 0 => wait_for(Duration::from_secs(wait)),
            _ => return None,
        }
    }
    None
}

/// The address of the public picture, which changes with the character. It takes
/// no [`Transport`], so that it cannot send the login. Not checked: whoever
/// fetches it asks [`is_robloxs`] first.
pub fn picture(user: u64, public: &dyn Fn(&str) -> Option<Vec<u8>>, wait: &dyn Fn(Duration)) -> Option<String> {
    let asked = format!(
        "https://thumbnails.roblox.com/v1/users/avatar?userIds={user}&size=720x720&format=Png&isCircular=false"
    );
    finished(|| public(&asked), wait)?["imageUrl"].as_str().map(str::to_owned)
}

fn fetch(user: u64, transport: &Transport<'_>) -> Option<Files> {
    let entry = finished(|| (transport.signed_in)(user), transport.wait)?;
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
pub fn is_robloxs(url: &str) -> bool {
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

/// One file and renamed into place, so there is never half a character. The folder
/// is not made here: [`may_ask`] did that, and if it is gone since, the profile was
/// deleted and its character must not come back.
fn save(kept: &Path, user: u64, picture: &str, files: &Files) -> std::io::Result<()> {
    let header = Header {
        schema: SCHEMA,
        user,
        picture: picture.to_owned(),
        obj: files.obj.len(),
        mtl: files.mtl.len(),
        textures: files.textures.iter().map(|(name, bytes)| (name.clone(), bytes.len())).collect(),
    };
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
mod tests;
