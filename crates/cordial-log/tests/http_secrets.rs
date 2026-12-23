//! No filter gets a login or an address out of the HTTP client's log lines.

use std::io::{BufRead, BufReader, Write};
use std::process::Command;

const CHILD: &str = "CORDIAL_TEST_HTTP_SECRETS";
/// Stands for a cookie and for what somebody searched for. The client writes a
/// request in rows of 16 bytes, so it is short and repeated: some row has it whole.
const SECRET: &str = "MADEUP";

/// One request to a server of our own, with the secret in its address and in a cookie.
fn ask() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let mut socket = listener.accept().unwrap().0;
        let request = BufReader::new(socket.try_clone().unwrap()).lines().map(Result::unwrap);
        let request: Vec<String> = request.take_while(|line| !line.is_empty()).collect();
        socket.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").unwrap();
        request.join("\n")
    });
    let agent: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();
    let secret = SECRET.repeat(8);
    agent.get(format!("http://{address}/?q={secret}")).header("Cookie", format!("a={secret}")).call().unwrap();
    assert_eq!(server.join().unwrap().matches(&secret).count(), 2, "both were sent");
}

#[test]
fn a_request_is_never_written_out() {
    if let Some(later) = std::env::var_os(CHILD) {
        cordial_log::init(false);
        if !later.is_empty() {
            cordial_log::set_filter(later.to_str().unwrap()).unwrap();
        }
        return ask();
    }
    let named = "ureq=trace,ureq::util=trace,ureq::run=trace,ureq_proto=trace,ureq_proto::util=trace";
    // From the start, and from a change while running.
    for (first, later) in [("trace", ""), (named, ""), ("info", "trace"), ("info", named)] {
        let ran = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_request_is_never_written_out", "--nocapture"])
            .env("CORDIAL_LOG", first)
            .env(CHILD, later)
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "{log}");
        assert!(log.contains("/******"), "the client's lines arrive, without the address: {log}");
        assert!(!log.contains(SECRET), "CORDIAL_LOG={first}, then {later:?}: {log}");
    }
}
