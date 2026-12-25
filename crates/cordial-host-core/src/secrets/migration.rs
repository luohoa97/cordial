use std::path::Path;

use super::file::{read_file, shred};
use super::keyring::{encode_keyring, read_keyring_with, Answer, Ask};
use super::{attributes, holds_session, Kind};

/// The keyring's login, when `body` is signed out and it is not. Such a file
/// comes from a launch that never saw the login, one with the keyring locked,
/// so it must not replace it. A sign-out leaves an empty marker instead, which
/// `save` keeps.
pub(super) fn login_behind(dir: &Path, kind: Kind, body: &str, ask: &dyn Fn(Ask) -> Answer) -> Answer {
    if holds_session(kind, body) {
        return Ok(None);
    }
    Ok(read_keyring_with(ask, &attributes(dir, kind))?.filter(|kept| holds_session(kind, kept)))
}

/// Take a plaintext store into the service and destroy the file. Returns the
/// body if there was one, even when the move failed, so that migrating never
/// signs anybody out.
///
/// **Shred only after the service has handed the body back byte for byte.** A
/// `CreateItem` that returns an object path says the daemon accepted the call,
/// not that the item can be read. The two bodies are compared in memory and
/// never printed.
pub(super) fn adopt_file(dir: &Path, kind: Kind, ask: &dyn Fn(Ask) -> Answer) -> Option<String> {
    let path = dir.join(kind.name());
    let body = read_file(&path)?;

    match login_behind(dir, kind, &body, ask) {
        Ok(None) => {}
        Ok(Some(kept)) => {
            if let Err(e) = shred(&path) {
                tracing::warn!(target: "secrets", "{}: could not be destroyed ({e})", path.display());
            }
            return Some(kept);
        }
        // Not written over what could not be looked at.
        Err(why) => {
            tracing::warn!(target: "secrets", "{}: {} was left alone ({why})", kind.name(), path.display());
            return Some(body);
        }
    }

    let write = ask(Ask::Write { attrs: attributes(dir, kind), label: kind.label(dir), body: encode_keyring(&body) });
    if let Err(why) = write {
        tracing::warn!(
            target: "secrets",
            "{}: {} bytes are still in plaintext at {} ({why}); \
             it was left alone rather than half-moved",
            kind.name(),
            body.len(),
            path.display()
        );
        return Some(body);
    }
    match read_keyring_with(ask, &attributes(dir, kind)) {
        Ok(Some(back)) if back == body => match shred(&path) {
            Ok(()) => {
                tracing::info!(
                    target: "secrets",
                    "{}: {} bytes moved into the secret service; \
                     the plaintext file was overwritten and removed",
                    kind.name(),
                    body.len()
                );
                Some(body)
            }
            Err(e) => {
                tracing::warn!(
                    target: "secrets",
                    "{}: moved into the secret service, but {} could not be \
                     destroyed ({e}); delete it by hand",
                    kind.name(),
                    path.display()
                );
                Some(body)
            }
        },
        _ => {
            tracing::warn!(
                target: "secrets",
                "{}: the secret service did not hand back what it was given, \
                 so {} was left alone",
                kind.name(),
                path.display()
            );
            Some(body)
        }
    }
}
