//! The encrypted file that a Flatpak keeps a profile's sign-in in, and moving there
//! what the keyring holds.
//! [ADR-099](../../../../docs/adr/ADR-099-a-flatpak-keeps-sign-ins-in-an-encrypted-file.md)
//!
//! A backend under [`Ask`], so everything above it treats this as the keyring. The
//! key comes from the Secret portal, which keeps it in the keyring.
//!
//! A keyring item is deleted only after the file holding it has been read back, so
//! one still there is one that a failed move or an older Cordial left, and is the
//! newer copy.

use std::collections::{BTreeMap, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::hkdf::{KeyType, Salt, HKDF_SHA256};
use ring::rand::{SecureRandom, SystemRandom};

use super::file::write_private;
use super::keyring::{decode_keyring, Answer, Ask};
use super::{holds_session, Kind};

/// Starts the file, and is authenticated with it.
const MAGIC: &[u8] = b"cordial-sealed-1\n";
const SALT_LEN: usize = 32;
/// The least the portal may answer with. Its backends give 64 bytes, and the
/// specification no number.
const MIN_SECRET: usize = 16;
/// What tells one item from another. A service may add attributes of its own.
const NAMES: [&str; 6] = ["xdg:schema", "application", "profile", "store", "user", "key"];

/// Attributes and stored body, as the keyring would hold them.
type Items = BTreeMap<BTreeMap<String, String>, String>;

/// The portal's secret. No `Debug`: it opens every profile's file.
pub(super) struct Key {
    secret: Vec<u8>,
    name: String,
}

struct Bytes(usize);

impl KeyType for Bytes {
    fn len(&self) -> usize {
        self.0
    }
}

impl Key {
    pub(super) fn new(secret: Vec<u8>) -> Result<Key, String> {
        if secret.len() < MIN_SECRET {
            return Err(format!("the Secret portal gave only {} bytes", secret.len()));
        }
        let mut id = [0; 8];
        Salt::new(HKDF_SHA256, &[])
            .extract(&secret)
            .expand(&[b"cordial sealed file name"], Bytes(id.len()))
            .and_then(|okm| okm.fill(&mut id))
            .map_err(|_| "no key could be derived".to_string())?;
        let id: String = id.iter().map(|b| format!("{b:02x}")).collect();
        Ok(Key { secret, name: format!("secrets-{id}.sealed") })
    }

    /// Named after the key. Another desktop's portal can give another key, and must
    /// find its own file and not replace this one.
    fn file(&self, dir: &Path) -> PathBuf {
        dir.join(&self.name)
    }

    /// A salt for every write, so that no two share a key and a nonce.
    fn cipher(&self, salt: &[u8]) -> Result<LessSafeKey, String> {
        let prk = Salt::new(HKDF_SHA256, salt).extract(&self.secret);
        let okm = prk.expand(&[b"cordial sealed file"], &AES_256_GCM).map_err(|_| "no key could be derived")?;
        Ok(LessSafeKey::new(UnboundKey::from(okm)))
    }

    fn seal(&self, mut body: Vec<u8>) -> Result<Vec<u8>, String> {
        let mut random = [0; SALT_LEN + NONCE_LEN];
        SystemRandom::new().fill(&mut random).map_err(|_| "there are no random numbers")?;
        let (salt, nonce) = random.split_at(SALT_LEN);
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| "the nonce has the wrong length")?;
        self.cipher(salt)?
            .seal_in_place_append_tag(nonce, Aad::from(MAGIC), &mut body)
            .map_err(|_| "the file could not be encrypted")?;
        Ok([MAGIC, &random, &body].concat())
    }

    /// `None` for anything this key did not seal, or that has changed since.
    fn unseal(&self, sealed: &[u8]) -> Option<Vec<u8>> {
        let (salt, rest) = sealed.strip_prefix(MAGIC)?.split_at_checked(SALT_LEN)?;
        let (nonce, body) = rest.split_at_checked(NONCE_LEN)?;
        let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
        let mut body = body.to_vec();
        let opened = self.cipher(salt).ok()?.open_in_place(nonce, Aad::from(MAGIC), &mut body).ok()?;
        Some(opened.to_vec())
    }
}

/// Whether a profile has an encrypted file, of any key.
pub(super) fn present(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("secrets-") && name.ends_with(".sealed")
        })
    })
}

enum Unopened {
    Damaged,
    Unread(std::io::Error),
}

fn open(key: &Key, path: &Path) -> Result<Items, Unopened> {
    let sealed = match std::fs::read(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Items::new()),
        read => read.map_err(Unopened::Unread)?,
    };
    let items = key.unseal(&sealed).and_then(|body| serde_json::from_slice::<Vec<_>>(&body).ok());
    items.map(Items::from_iter).ok_or(Unopened::Damaged)
}

fn said(why: Unopened) -> String {
    match why {
        Unopened::Damaged => "the encrypted file is damaged".to_string(),
        Unopened::Unread(e) => format!("the encrypted file could not be read ({e})"),
    }
}

/// [`open`], for a change. A damaged file can hold nobody's login any more, so it is
/// put aside and not in the way of the next one.
fn open_to_change(key: &Key, path: &Path) -> Result<Items, String> {
    match open(key, path) {
        Err(Unopened::Damaged) => {
            tracing::warn!(target: "secrets", "{} is damaged and was put aside", path.display());
            std::fs::rename(path, path.with_extension("damaged")).map_err(|e| said(Unopened::Unread(e)))?;
            Ok(Items::new())
        }
        opened => opened.map_err(said),
    }
}

/// Write the file and open it again. On `Ok` it is on the disk and not only in the
/// cache, since what it replaces is deleted next.
fn store(key: &Key, path: &Path, items: &Items) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("the encrypted file could not be written ({e})");
    if items.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(failed(e)),
            _ => Ok(()),
        };
    }
    let body = serde_json::to_vec(&items.iter().collect::<Vec<_>>()).map_err(|_| "the values could not be written")?;
    let dir = path.parent().unwrap_or(Path::new("."));
    write_private(dir, &key.name, key.seal(body)?).map_err(failed)?;
    std::fs::File::open(dir).and_then(|d| d.sync_all()).map_err(failed)?;
    match open(key, path) {
        Ok(back) if back == *items => Ok(()),
        _ => Err("the encrypted file did not hand back what it was given".to_string()),
    }
}

fn known(attrs: HashMap<String, String>) -> BTreeMap<String, String> {
    attrs.into_iter().filter(|(name, _)| NAMES.contains(&name.as_str())).collect()
}

fn matches(held: &BTreeMap<String, String>, wanted: &HashMap<String, String>) -> bool {
    wanted.iter().all(|(name, value)| held.get(name) == Some(value))
}

/// Everything of a profile's that is still in the keyring.
fn left_behind(dir: &str, keyring: &dyn Fn(Ask) -> Answer) -> Result<Items, String> {
    let ours = [("application", "cordial"), ("profile", dir)].map(|(k, v)| (k.to_string(), v.to_string()));
    let listed = keyring(Ask::List(ours.into()))?.unwrap_or_else(|| "[]".to_string());
    let listed: Vec<(HashMap<String, String>, String)> =
        serde_json::from_str(&listed).map_err(|_| "the stored values could not be listed")?;
    Ok(listed.into_iter().map(|(attrs, body)| (known(attrs), body)).collect())
}

/// Whether this is a jar saved with nobody signed in. An older Cordial, or a launch
/// that could not open the encrypted file, leaves one in the keyring, and it must not
/// replace what somebody signed in left there.
fn signed_out_jar(attrs: &BTreeMap<String, String>, stored: &str) -> bool {
    let body = decode_keyring(stored).unwrap_or_else(|| stored.to_string());
    let kind = attrs.get("store").map(String::as_str);
    if kind == Some(Kind::Cookies.name()) {
        return !holds_session(Kind::Cookies, &body);
    }
    // The web windows' jar says whose it is.
    kind == Some(Kind::WebCookies.name())
        && serde_json::from_str::<serde_json::Value>(&body)
            .is_ok_and(|jar| jar.get("account").is_some_and(serde_json::Value::is_null))
}

fn merge(items: &mut Items, left: &Items) {
    for (attrs, body) in left {
        let theirs = items.get(attrs).is_some_and(|held| !signed_out_jar(attrs, held));
        if !(theirs && signed_out_jar(attrs, body)) {
            items.insert(attrs.clone(), body.clone());
        }
    }
}

/// Take in what is still in the keyring, then make `change`. The file is not changed
/// past an item that could not be deleted, which would replace it next time.
fn change(
    key: &Key,
    dir: &str,
    keyring: &dyn Fn(Ask) -> Answer,
    change: impl FnOnce(&mut Items),
) -> Result<(), String> {
    let path = key.file(Path::new(dir));
    let left = left_behind(dir, keyring)?;
    let before = open_to_change(key, &path)?;
    let mut items = before.clone();
    merge(&mut items, &left);
    if items != before {
        store(key, &path, &items)?;
    }
    for attrs in left.keys() {
        keyring(Ask::Remove(attrs.clone().into_iter().collect()))?;
    }
    if !left.is_empty() {
        tracing::info!(
            target: "secrets",
            "{} item(s) moved from the keyring into {}, encrypted",
            left.len(),
            path.display()
        );
    }
    let mut next = items.clone();
    change(&mut next);
    if next != items {
        store(key, &path, &next)?;
    }
    Ok(())
}

/// Answer from the encrypted file. `keyring` is the Secret Service, for what is
/// still to be moved out of it.
pub(super) fn handle(key: &Key, request: Ask, keyring: &dyn Fn(Ask) -> Answer) -> Answer {
    let Some(dir) = request.profile() else { return keyring(request) };
    let merged = || {
        let mut items = open(key, &key.file(Path::new(&dir))).map_err(said)?;
        merge(&mut items, &left_behind(&dir, keyring)?);
        Ok::<_, String>(items)
    };
    match request {
        Ask::Usable => Ok(None),
        Ask::Move(_) => change(key, &dir, keyring, |_| {}).map(|()| None),
        Ask::Read(wanted) => {
            Ok(merged()?.into_iter().find(|(held, _)| matches(held, &wanted)).map(|(_, stored)| stored))
        }
        Ask::List(wanted) => {
            let found: Vec<_> = merged()?.into_iter().filter(|(held, _)| matches(held, &wanted)).collect();
            serde_json::to_string(&found).map(Some).map_err(|_| "the stored values could not be listed".to_string())
        }
        Ask::Write { attrs, body, .. } => change(key, &dir, keyring, |items| {
            items.insert(known(attrs), body);
        })
        .map(|()| None),
        // The keyring first: with the file emptied and an item left, the login would
        // be back at the next launch.
        Ask::Remove(wanted) => {
            keyring(Ask::Remove(wanted.clone()))?;
            let path = key.file(Path::new(&dir));
            let mut items = open_to_change(key, &path)?;
            let before = items.len();
            items.retain(|held, _| !matches(held, &wanted));
            if items.len() != before {
                store(key, &path, &items)?;
            }
            Ok(None)
        }
    }
}

/// Answer from the keyring, for want of the key. Where there is an encrypted file,
/// an item that is not in the keyring may be in there, and "nothing saved" would let
/// a sign-in be made over it, or a sign-out pass for done.
pub(super) fn without_key(why: &str, request: Ask, keyring: &dyn Fn(Ask) -> Answer) -> Answer {
    if !request.profile().is_some_and(|dir| present(Path::new(&dir))) {
        return keyring(request);
    }
    let closed = || Err(format!("this profile's encrypted file cannot be opened: {why}"));
    match request {
        // A signed-out jar says nothing: a launch without the key saves one there.
        Ask::Read(attrs) => match keyring(Ask::Read(attrs.clone()))? {
            Some(body) if !signed_out_jar(&known(attrs), &body) => Ok(Some(body)),
            _ => closed(),
        },
        Ask::Remove(_) => keyring(request).and_then(|_| closed()),
        Ask::List(_) => closed(),
        Ask::Usable | Ask::Move(_) | Ask::Write { .. } => keyring(request),
    }
}
