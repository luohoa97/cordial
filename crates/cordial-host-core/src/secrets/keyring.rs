use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, Sender, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};

use super::{
    portal, sealed, CALL_TIMEOUT, CONTENT_TYPE, ENCODED_PREFIX, IFACE_COLLECTION, IFACE_ITEM, IFACE_SERVICE, SERVICE,
    SERVICE_PATH,
};

/// Set when a call times out, until the worker is out of it. Until then later
/// requests would queue behind it and each spend the whole timeout again.
static WEDGED: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
static TIMED_OUT: AtomicBool = AtomicBool::new(false);

/// Whether a call has timed out this session, for the live tests to tell a
/// slow machine from a wrong answer.
#[cfg(test)]
pub(super) fn wedged() -> bool {
    TIMED_OUT.load(Ordering::Acquire)
}

/// The real service. A parameter wherever a test stands something else in, so
/// that no unit test reaches anybody's keyring.
pub(crate) fn service(request: Ask) -> Answer {
    ask(request, CALL_TIMEOUT)
}

pub(super) fn read_keyring(attrs: &HashMap<String, String>) -> Answer {
    read_keyring_with(&service, attrs)
}

pub(super) fn read_keyring_with(ask: &dyn Fn(Ask) -> Answer, attrs: &HashMap<String, String>) -> Answer {
    match ask(Ask::Read(attrs.clone()))? {
        Some(stored) if stored.starts_with(ENCODED_PREFIX) => {
            decode_keyring(&stored).map(Some).ok_or_else(|| "the stored session has an invalid encoding".to_string())
        }
        // Older releases wrote the body directly. Keep those values readable
        // (identity is a single-line JSON value); cookie stores that were
        // truncated by the service will simply parse as empty and be replaced
        // after the next sign-in.
        Some(stored) => Ok(Some(stored)),
        None => Ok(None),
    }
}

pub(super) fn encode_keyring(body: &str) -> String {
    let mut encoded = String::with_capacity(ENCODED_PREFIX.len() + body.len() * 2);
    encoded.push_str(ENCODED_PREFIX);
    for byte in body.as_bytes() {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

pub(super) fn decode_keyring(stored: &str) -> Option<String> {
    let hex = stored.strip_prefix(ENCODED_PREFIX)?;
    if hex.len() % 2 != 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    let mut chars = hex.bytes();
    while let (Some(hi), Some(lo)) = (chars.next(), chars.next()) {
        let nibble = |c: u8| match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        };
        bytes.push((nibble(hi)? << 4) | nibble(lo)?);
    }
    String::from_utf8(bytes).ok()
}

// ---------------------------------------------------------------------------
// The service itself, on a thread of its own.
// ---------------------------------------------------------------------------

pub(crate) enum Ask {
    /// Is there a service, and is its default collection open?
    Usable,
    Read(HashMap<String, String>),
    Write {
        attrs: HashMap<String, String>,
        label: String,
        body: String,
    },
    Remove(HashMap<String, String>),
    /// Every unlocked item matching these attributes, as the JSON of
    /// `Vec<(attributes, body)>`. JSON so that [`Answer`] stays one shape.
    List(HashMap<String, String>),
    /// Take everything of the profile in this directory out of the keyring, where
    /// something else keeps its sign-in ([`sealed`]). Otherwise nothing.
    Move(String),
}

impl Ask {
    /// The directory of the profile it is about.
    pub(super) fn profile(&self) -> Option<String> {
        match self {
            Ask::Usable => None,
            Ask::Move(dir) => Some(dir.clone()),
            Ask::Read(attrs) | Ask::Remove(attrs) | Ask::List(attrs) | Ask::Write { attrs, .. } => {
                attrs.get("profile").cloned()
            }
        }
    }
}

/// `Ok(Some(body))` for a read that found something, `Ok(None)` for one that did
/// not and for every write, `Err` for a reason to report and carry on from.
pub(crate) type Answer = Result<Option<String>, String>;
type Request = (Ask, SyncSender<Answer>);
type Worker = Mutex<Sender<Request>>;

/// All D-Bus calls happen on one thread, and callers only wait so long for it.
/// `cordial_bus::call` has no timeout, so calling it from the looper
/// or notification thread would let a wedged keyring daemon wedge the client.
fn worker() -> &'static Worker {
    static HANDLE: OnceLock<Worker> = OnceLock::new();
    HANDLE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Request>();
        // Unbounded on the request side on purpose. A rendezvous channel would
        // make `send` itself block on a worker that is stuck, which is the
        // deadlock this whole arrangement exists to avoid.
        let spawned = std::thread::Builder::new().name("cordial-secrets".to_string()).spawn(move || serve(rx));
        if let Err(e) = &spawned {
            tracing::warn!(
                target: "secrets",
                "no thread for the secret service ({e}); sessions will not be saved"
            );
        }
        Mutex::new(tx)
    })
}

pub(super) fn ask(request: Ask, timeout: Duration) -> Answer {
    if WEDGED.load(Ordering::SeqCst) {
        return Err("the secret service has not answered an earlier request yet".to_string());
    }
    let (tx, rx) = sync_channel::<Answer>(1);
    let sent = worker()
        .lock()
        .map_err(|_| "the secret service worker panicked".to_string())
        .and_then(|h| h.send((request, tx)).map_err(|_| "the secret service worker is gone".to_string()));
    sent?;
    let answer = wait(&rx, timeout, &WEDGED);
    #[cfg(test)]
    TIMED_OUT.fetch_or(WEDGED.load(Ordering::SeqCst), Ordering::Release);
    answer
}

fn wait(rx: &Receiver<Answer>, timeout: Duration, wedged: &AtomicBool) -> Answer {
    if let Ok(answer) = rx.recv_timeout(timeout) {
        return answer;
    }
    wedged.store(true, Ordering::SeqCst);
    // `finish` answers before it clears the mark. If it cleared it before the line
    // above, the answer is here.
    if let Ok(answer) = rx.try_recv() {
        wedged.store(false, Ordering::SeqCst);
        return answer;
    }
    Err(format!("the secret service did not answer within {} seconds", timeout.as_secs()))
}

/// The worker is done with a request.
fn finish(reply: &SyncSender<Answer>, answer: Answer, wedged: &AtomicBool) {
    // The caller may have timed out and gone; that is not an error here.
    let _ = reply.send(answer);
    wedged.store(false, Ordering::SeqCst);
}

fn serve(rx: Receiver<Request>) {
    // The connection is made on the first request and a failure is kept:
    // retrying would spend the timeout budget again on every flush.
    let mut service: Option<Result<Keyring, String>> = None;
    for (request, reply) in rx {
        let answer = match service.get_or_insert_with(Keyring::connect) {
            Err(why) => Err(why.clone()),
            Ok(keyring) => keyring.handle(request),
        };
        finish(&reply, answer, &WEDGED);
    }
}

#[cfg(test)]
#[test]
fn a_late_answer_makes_the_service_usable_again() {
    let wedged = AtomicBool::new(false);
    let (reply, rx) = sync_channel(1);
    assert!(wait(&rx, Duration::ZERO, &wedged).is_err());
    assert!(wedged.load(Ordering::SeqCst));
    finish(&reply, Ok(None), &wedged);
    assert!(!wedged.load(Ordering::SeqCst));
}

struct Keyring {
    conn: Connection,
    session: OwnedObjectPath,
    collection: OwnedObjectPath,
    /// The Secret portal's answer, once it was needed.
    portal: RefCell<portal::Kept>,
}

impl Keyring {
    fn connect() -> Result<Keyring, String> {
        let conn = cordial_bus::session().map_err(|_| "there is no session bus".to_string())?;

        // `plain`, not the DH-negotiated transport. DH would encrypt a hop over
        // a unix socket in the user's own runtime directory, and whoever can
        // read that can ask the daemon for the item anyway: it would be
        // obfuscation passed off as security.
        let (_output, session): (OwnedVariant, OwnedObjectPath) = cordial_bus::call(
            &conn,
            SERVICE,
            SERVICE_PATH,
            IFACE_SERVICE,
            "OpenSession",
            &("plain", Variant::from("")),
        )
        .map_err(|_| "there is no secret service on the session bus".to_string())?;

        let collection: OwnedObjectPath =
            cordial_bus::call(&conn, SERVICE, SERVICE_PATH, IFACE_SERVICE, "ReadAlias", &("default",))
                .map_err(|e| format!("the secret service has no default collection ({e})"))?;
        if collection.as_str() == "/" {
            return Err("the secret service has no default collection".to_string());
        }

        Ok(Keyring { conn, session, collection, portal: RefCell::default() })
    }

    /// The unlocked items matching these attributes.
    fn search(&self, attrs: &HashMap<String, String>) -> Result<Vec<OwnedObjectPath>, String> {
        let (unlocked, _locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
            cordial_bus::call(&self.conn, SERVICE, SERVICE_PATH, IFACE_SERVICE, "SearchItems", &(attrs,))
                .map_err(|e| format!("the keyring could not be searched ({e})"))?;
        Ok(unlocked)
    }

    fn property<T>(&self, path: &OwnedObjectPath, interface: &str, name: &str) -> zbus::Result<T>
    where
        T: TryFrom<OwnedVariant, Error = zbus::Error>,
    {
        let properties = "org.freedesktop.DBus.Properties";
        let value: OwnedVariant =
            cordial_bus::call(&self.conn, SERVICE, path.as_str(), properties, "Get", &(interface, name))?;
        value.try_into()
    }

    fn secret(&self, item: &OwnedObjectPath) -> zbus::Result<Vec<u8>> {
        let (_session, _parameters, value, _content): (OwnedObjectPath, Vec<u8>, Vec<u8>, String) =
            cordial_bus::call(&self.conn, SERVICE, item.as_str(), IFACE_ITEM, "GetSecret", &(&self.session,))?;
        Ok(value)
    }

    /// **Read `Locked`; never call `Unlock`.** Unlocking is a prompt, shown to
    /// somebody who asked to play and has not seen a window yet. With auto-login
    /// the login keyring stays locked, so this is an ordinary answer.
    fn open(&self) -> Result<(), String> {
        match self.property::<bool>(&self.collection, IFACE_COLLECTION, "Locked") {
            Ok(false) => Ok(()),
            Ok(true) => Err("the desktop keyring is locked, and unlocking it is not something a game \
                 launcher should demand before it will start"
                .to_string()),
            Err(e) => Err(format!("the keyring would not say whether it is locked ({e})")),
        }
    }

    fn handle(&self, request: Ask) -> Answer {
        self.open()?;
        // The probe has less time than the portal may take.
        if matches!(request, Ask::Usable) || !portal::wanted() {
            return self.service(request);
        }
        let mut kept = self.portal.borrow_mut();
        let key = kept.key(Instant::now(), || {
            let asked = Instant::now();
            let key = portal::key(&self.conn);
            if let Err(why) = &key {
                tracing::info!(target: "secrets", "sign-ins stay in the keyring itself: {why}");
            }
            (key, asked.elapsed())
        });
        match key {
            Ok(key) => sealed::handle(key, request, &|request| self.service(request)),
            Err(why) => sealed::without_key(why, request, &|request| self.service(request)),
        }
    }

    fn service(&self, request: Ask) -> Answer {
        match request {
            Ask::Usable | Ask::Move(_) => Ok(None),
            Ask::Read(attrs) => self.read(&attrs),
            Ask::Write { attrs, label, body } => self.write(&attrs, &label, body).map(|()| None),
            Ask::Remove(attrs) => self.remove(&attrs).map(|()| None),
            Ask::List(attrs) => self.list(&attrs).map(Some),
        }
    }

    fn list(&self, attrs: &HashMap<String, String>) -> Result<String, String> {
        let mut items: Vec<(HashMap<String, String>, String)> = Vec::new();
        for path in self.search(attrs)? {
            let attrs = self
                .property::<HashMap<String, String>>(&path, IFACE_ITEM, "Attributes")
                .map_err(|e| format!("a stored value's attributes could not be read ({e})"))?;
            let value = self.secret(&path).map_err(|e| format!("a stored value could not be read ({e})"))?;
            let value = String::from_utf8(value).map_err(|_| "a stored value is not text".to_string())?;
            items.push((attrs, value));
        }
        serde_json::to_string(&items).map_err(|_| "the stored values could not be listed".to_string())
    }

    fn read(&self, attrs: &HashMap<String, String>) -> Answer {
        let Some(item) = self.search(attrs)?.into_iter().next() else {
            return Ok(None);
        };
        let value = self.secret(&item).map_err(|e| format!("the stored session could not be read ({e})"))?;
        // The bytes are dropped rather than carried into the error: an error
        // string is the one place a value reliably reaches a log.
        String::from_utf8(value).map(Some).map_err(|_| "the stored session is not text".to_string())
    }

    fn write(&self, attrs: &HashMap<String, String>, label: &str, body: String) -> Result<(), String> {
        let mut properties: HashMap<&str, Variant<'_>> = HashMap::new();
        properties.insert("org.freedesktop.Secret.Item.Label", Variant::from(label));
        properties.insert("org.freedesktop.Secret.Item.Attributes", Variant::from(attrs.clone()));
        let secret = (self.session.clone(), Vec::<u8>::new(), body.into_bytes(), CONTENT_TYPE);
        // `replace` is true: the attributes are the identity of the item, so a
        // second save for the same profile and store must update one item
        // rather than accumulate a row per launch in the user's keyring.
        let item = (properties, secret, true);
        let (_item, prompt): (OwnedObjectPath, OwnedObjectPath) =
            cordial_bus::call(&self.conn, SERVICE, self.collection.as_str(), IFACE_COLLECTION, "CreateItem", &item)
                .map_err(|e| format!("the session could not be stored ({e})"))?;
        if prompt.as_str() != "/" {
            return Err("storing the session would have needed a prompt".to_string());
        }
        Ok(())
    }

    fn remove(&self, attrs: &HashMap<String, String>) -> Result<(), String> {
        for item in self.search(attrs)? {
            let prompt: OwnedObjectPath =
                cordial_bus::call(&self.conn, SERVICE, item.as_str(), IFACE_ITEM, "Delete", &())
                    .map_err(|e| format!("a stored session could not be removed ({e})"))?;
            if prompt.as_str() != "/" {
                return Err("removing a stored session would have needed a prompt".to_string());
            }
        }
        Ok(())
    }
}
