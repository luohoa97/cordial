//! Logging in through the `xdg-dbus-proxy` that stands between a Flatpak and the
//! host's buses.
//!
//! zbus 6 sends its whole login in one write. The proxy is the host's, and before
//! 0.1.6 it drops a client that says more before it has been answered. Ubuntu
//! 22.04 and 24.04 and Debian 12 ship such a proxy, and there the keyring,
//! notifications and GameMode would all be lost. So inside a Flatpak this logs in
//! a line at a time and hands zbus the socket afterwards.
//! [ADR-087](../../../docs/adr/ADR-087-dbus-login-from-a-flatpak.md)

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;

use zbus::address::transport::{Transport, UnixSocket};
use zbus::connection::socket::{ReadHalf, Socket, Split, WriteHalf};
use zbus::connection::Builder;
use zbus::export::async_trait::async_trait;
use zbus::{Address, Connection};
use zruntime::SharedRuntime;

/// The proxy's socket, when this process is in a Flatpak. By the file, not
/// `FLATPAK_ID`, which is absent under `flatpak run --command=sh`.
pub(crate) fn proxy_socket(address: &Address) -> Option<&Path> {
    if !Path::new("/.flatpak-info").exists() {
        return None;
    }
    match address.transport() {
        Transport::Unix(unix) => match unix.path() {
            UnixSocket::File(path) => Some(path),
            _ => None,
        },
        _ => None,
    }
}

/// The connection and its name on the bus. `Connection::unique_name` stays `None`:
/// zbus learns it only from a `Hello` of its own, and only a bus may set it.
pub(crate) async fn connect(path: &Path) -> zbus::Result<(Connection, String)> {
    let stream = UnixStream::connect(path)?;
    let (guid, fds) = log_in(&stream)?;
    let stream = zruntime::net::unix::UnixStream::from_std(&SharedRuntime::current()?, stream)?;
    let bus = Builder::authenticated_socket(LoggedIn(stream, fds), guid.as_str()).build().await?;
    // zbus says Hello only on a connection it logged in itself, and the bus
    // answers nothing else before it.
    const BUS: &str = "org.freedesktop.DBus";
    let hello = bus.call_method(Some(BUS), "/org/freedesktop/DBus", Some(BUS), "Hello", &()).await?;
    let name = hello.body().deserialize()?;
    Ok((bus, name))
}

/// The D-Bus login as this user, one line at a time. Returns the server's GUID, and
/// whether it takes file descriptors, which the Secret portal needs.
fn log_in(mut stream: &UnixStream) -> io::Result<(String, bool)> {
    let uid = rustix::process::geteuid().as_raw().to_string();
    let hex: String = uid.bytes().map(|b| format!("{b:02x}")).collect();
    stream.write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes())?;
    let answer = answer(stream)?;
    let Some(guid) = answer.strip_prefix("OK ") else {
        return Err(io::Error::other(format!("the bus refused the login: {:?}", answer.trim_end())));
    };
    stream.write_all(b"NEGOTIATE_UNIX_FD\r\n")?;
    let fds = self::answer(stream)?.starts_with("AGREE_UNIX_FD");
    stream.write_all(b"BEGIN\r\n")?;
    Ok((guid.trim_end().to_string(), fds))
}

/// One line from the server. Nothing is lost with the reader's buffer, as the
/// server is silent after each answer. The limit is for one that never ends it.
fn answer(stream: &UnixStream) -> io::Result<String> {
    let mut line = String::new();
    BufReader::new(stream.take(4096)).read_line(&mut line)?;
    Ok(line)
}

type Stream = zruntime::net::unix::UnixStream<zruntime::Shared>;

/// The socket, and whether file descriptors can go over it.
#[derive(Debug)]
struct LoggedIn(Stream, bool);

#[derive(Debug)]
struct Half(Arc<Stream>, bool);

impl Socket for LoggedIn {
    type ReadHalf = Half;
    type WriteHalf = Half;

    fn split(self) -> Split<Half, Half> {
        let stream = Arc::new(self.0);
        Split::new(Half(stream.clone(), self.1), Half(stream, self.1))
    }
}

#[async_trait]
impl ReadHalf for Half {
    /// Nothing sends Cordial a file descriptor. The kernel closes one that a plain
    /// read leaves behind.
    async fn recvmsg(&mut self, buffer: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
        Ok((self.0.read_with(|mut s| s.read(buffer)).await?, Vec::new()))
    }

    fn can_pass_unix_fd(&self) -> bool {
        self.1
    }
}

#[async_trait]
impl WriteHalf for Half {
    async fn sendmsg(&mut self, buffer: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<usize> {
        self.0.write_with(|s| zocket::Socket::new(s).send(&zocket::Message::new(buffer).with_fds(fds))).await
    }

    async fn close(&mut self) -> io::Result<()> {
        self.0.shutdown(Shutdown::Both)
    }

    fn can_resume_writes(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    /// A bus as strict as `xdg-dbus-proxy` before 0.1.6: it hangs up on a client
    /// that has said more than one line before it is answered. Answers `Hello`
    /// and one more call, both with a string, and returns the uid it was told.
    fn strict_bus(listener: UnixListener) -> String {
        let (mut s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        // Long enough for anything sent along with the line to have arrived.
        std::thread::sleep(Duration::from_millis(100));
        let mut buf = [0; 4096];
        let n = s.read(&mut buf).unwrap();
        let auth = String::from_utf8_lossy(&buf[..n]).into_owned();
        if auth.matches("\r\n").count() != 1 {
            return format!("pipelined: {auth:?}");
        }
        s.write_all(b"OK 0123456789abcdef0123456789abcdef\r\n").unwrap();
        let mut negotiate = [0; 19];
        s.read_exact(&mut negotiate).unwrap();
        assert_eq!(&negotiate, b"NEGOTIATE_UNIX_FD\r\n");
        std::thread::sleep(Duration::from_millis(100));
        s.set_nonblocking(true).unwrap();
        assert!(s.read(&mut buf).is_err(), "said more before it was answered");
        s.set_nonblocking(false).unwrap();
        s.write_all(b"AGREE_UNIX_FD\r\n").unwrap();
        // Hello may follow BEGIN at once: every proxy takes that.
        let mut begin = [0; 7];
        s.read_exact(&mut begin).unwrap();
        assert_eq!(&begin, b"BEGIN\r\n");
        for _ in 0..2 {
            let mut head = [0; 16];
            s.read_exact(&mut head).unwrap();
            let word = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().unwrap());
            let rest = (word(12) as usize).next_multiple_of(8) + word(4) as usize;
            s.read_exact(&mut vec![0; rest]).unwrap();
            let mut reply = vec![b'l', 2, 1, 1];
            for w in [9, word(8), 15] {
                reply.extend(u32::to_le_bytes(w));
            }
            // REPLY_SERIAL, then SIGNATURE "s", then the body ":1.7".
            reply.extend([5, 1, b'u', 0]);
            reply.extend(u32::to_le_bytes(word(8)));
            reply.extend([8, 1, b'g', 0, 1, b's', 0, 0]);
            reply.extend([4, 0, 0, 0, b':', b'1', b'.', b'7', 0]);
            s.write_all(&reply).unwrap();
        }
        auth
    }

    #[test]
    fn logs_in_a_line_at_a_time_and_then_calls() {
        let dir = std::env::temp_dir().join(format!("cordial-bus-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bus");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || strict_bus(listener));

        let (bus, name) = zbus::block_on(connect(&path)).unwrap();
        assert_eq!(name, ":1.7");
        let answer: String = crate::call(&bus, "a.b", "/a", "a.b", "C", &()).unwrap();
        assert_eq!(answer, ":1.7");

        let uid = rustix::process::geteuid().as_raw().to_string();
        let hex: String = uid.bytes().map(|b| format!("{b:02x}")).collect();
        assert_eq!(server.join().unwrap(), format!("\0AUTH EXTERNAL {hex}\r\n"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
