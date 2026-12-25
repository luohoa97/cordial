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

use serde::{de::DeserializeOwned, Serialize};
use zbus::{connection::Builder, Address, Connection, Type};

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
