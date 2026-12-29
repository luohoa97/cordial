//! D-Bus for code that is not async: a connection to the session or system bus,
//! and one call at a time over it.
//!
//! zbus 6 has no blocking API, only [`zbus::block_on`]. **Nothing here may be
//! called from inside a `block_on` or a method of an interface zbus serves**: it
//! panics there, because it would wait for the thread it is on.
//!
//! Connect through [`session`], [`system`] and [`at`], not `zbus::Connection`, which
//! cannot log in from a Flatpak on an older host (see `flatpak`).

mod flatpak;

use std::collections::HashMap;
use std::future::poll_fn;
use std::pin::Pin;
use std::time::Duration;

use serde::{de::DeserializeOwned, Serialize};
use zbus::export::futures_core::Stream;
use zbus::{
    connection::Builder, message, Address, Connection, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant, Type,
};

/// Connect to the session bus.
pub fn session() -> zbus::Result<Connection> {
    connect(Address::session()?).map(|(bus, _)| bus)
}

/// Connect to the system bus.
pub fn system() -> zbus::Result<Connection> {
    connect(Address::system()?).map(|(bus, _)| bus)
}

/// Connect to the bus at `address`, and return this connection's name on it too.
/// Use that name and not `Connection::unique_name`, which is `None` in a Flatpak.
pub fn at(address: &str) -> zbus::Result<(Connection, String)> {
    connect(address.try_into()?)
}

fn connect(address: Address) -> zbus::Result<(Connection, String)> {
    zbus::block_on(async {
        match flatpak::proxy_socket(&address) {
            Some(path) => flatpak::connect(path).await,
            None => {
                let bus = Builder::address(address).build().await?;
                let name =
                    bus.unique_name().ok_or_else(|| zbus::Error::Failure("the bus gave no name".into()))?.to_string();
                Ok((bus, name))
            }
        }
    })
}

/// Call a method and wait for its answer, with no time limit of its own. `()` is
/// the answer of a method that returns nothing.
pub fn call<R, B>(
    bus: &Connection,
    service: &str,
    path: &str,
    interface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<R>
where
    R: DeserializeOwned + Type,
    B: Serialize + zbus::wire::DynamicType,
{
    let reply = zbus::block_on(bus.call_method(Some(service), path, Some(interface), method, body))?;
    reply.body().deserialize()
}

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_REQUEST: &str = "org.freedesktop.portal.Request";

/// What a portal answered: a code, where 0 is success, and its results.
pub type PortalAnswer = (u32, HashMap<String, OwnedVariant>);

/// Call a portal method that answers with a `Response` signal, and wait for that.
/// No answer in time is an error, and the request is then closed so that a dialog
/// it opened does not outlive it.
pub fn portal_request<B>(
    bus: &Connection,
    interface: &str,
    method: &str,
    body: &B,
    limit: Duration,
) -> zbus::Result<PortalAnswer>
where
    B: Serialize + zbus::wire::DynamicType,
{
    zbus::block_on(async {
        let runtime = zruntime::SharedRuntime::current()?;
        let mut handle = None;
        if let Ok(answer) = runtime.timeout(limit, response(bus, interface, method, body, &mut handle)).await {
            return answer;
        }
        if let Some(request) = handle {
            let close = bus.call_method(Some(PORTAL), &request, Some(PORTAL_REQUEST), "Close", &());
            let _ = runtime.timeout(Duration::from_millis(500), close).await;
        }
        Err(zbus::Error::Failure(format!("the portal did not answer within {} ms", limit.as_millis())))
    })
}

/// `handle` is set as soon as there is a request to close.
async fn response<B>(
    bus: &Connection,
    interface: &str,
    method: &str,
    body: &B,
    handle: &mut Option<OwnedObjectPath>,
) -> zbus::Result<PortalAnswer>
where
    B: Serialize + zbus::wire::DynamicType,
{
    // Before the call, or a quick answer would be missed, so for every request: the
    // path of this one is not known yet.
    let rule = MatchRule::builder()
        .msg_type(message::Type::Signal)
        .sender(PORTAL)
        .interface(PORTAL_REQUEST)
        .member("Response")
        .build()?;
    let mut signals = MessageStream::for_match_rule(rule, bus, None).await?;
    let path = "/org/freedesktop/portal/desktop";
    let reply = bus.call_method(Some(PORTAL), path, Some(interface), method, body).await?;
    let request: OwnedObjectPath = reply.body().deserialize()?;
    *handle = Some(request.clone());
    while let Some(signal) = poll_fn(|cx| Pin::new(&mut signals).poll_next(cx)).await {
        let signal = signal?;
        let header = signal.header();
        // The sender too: zbus does not compare a signal's with a well-known name.
        if header.path().is_some_and(|p| p.as_str() == request.as_str()) && header.sender() == reply.header().sender() {
            return signal.body().deserialize();
        }
    }
    Err(zbus::Error::Failure("the bus went away".into()))
}
