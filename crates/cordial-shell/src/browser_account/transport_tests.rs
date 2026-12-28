use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;

#[test]
fn redeemed_session_identifies_account_without_forwarding_ticket_again() {
    // Given a real HTTP peer accepting one redemption and one identity lookup.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for step in 0..2 {
            let mut socket = accept(&listener);
            socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                assert!(!line.is_empty());
                headers.push_str(&line);
            }
            if step == 0 {
                assert!(headers.starts_with("POST /redeem "));
                assert!(headers.to_lowercase().contains("rbxauthenticationnegotiation: 1"));
                let length: usize = headers
                    .lines()
                    .find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length").then(|| value.trim().parse().unwrap())
                    })
                    .unwrap();
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(payload["authenticationTicket"], "FAKE-TICKET");
                socket.write_all(b"HTTP/1.1 200 OK\r\nSet-Cookie: other=ignored; Path=/\r\nSet-Cookie: .ROBLOSECURITY=FAKE-SESSION; Domain=.roblox.com; Secure; HttpOnly\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").unwrap();
            } else {
                assert!(headers.starts_with("GET /authenticated "));
                assert!(headers.contains(".ROBLOSECURITY=FAKE-SESSION"));
                assert!(!headers.contains("FAKE-TICKET"));
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 54\r\nConnection: close\r\n\r\n{\"id\":34,\"name\":\"fake_name\",\"displayName\":\"Fake Name\"}")
                    .unwrap();
            }
        }
    });
    let endpoints = Endpoints { redeem: &format!("{base}/redeem"), authenticated: &format!("{base}/authenticated") };
    let ticket = LaunchTicket { secret: "FAKE-TICKET".into(), join_url: "unused".into() };
    // When using the production HTTP adapter against that peer.
    let Redeemed { session, user } = redeem_at(&ticket, &endpoints).unwrap();
    // Then the authenticated account, not ticket contents, determines identity.
    assert_eq!((user.id.0.get(), user.name.as_str(), user.display_name.as_str()), (34, "fake_name", "Fake Name"));
    assert_eq!(session.value(), "FAKE-SESSION");
    server.join().unwrap();
}

#[test]
fn refused_redemption_does_not_retry_or_request_identity() {
    // Given one rejection with a valid-looking cookie that must not be trusted.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut socket = accept(&listener);
        socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut request = [0; 4096];
        assert!(socket.read(&mut request).unwrap() > 0);
        socket.write_all(b"HTTP/1.1 403 Forbidden\r\nSet-Cookie: .ROBLOSECURITY=FAKE\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").unwrap();
    });
    let endpoints = Endpoints { redeem: &base, authenticated: "http://127.0.0.1:1/must-not-request" };
    let ticket = LaunchTicket { secret: "FAKE".into(), join_url: "unused".into() };
    // When redeeming, then no account is claimed from the error response.
    assert!(redeem_at(&ticket, &endpoints).is_none());
    server.join().unwrap();
}

#[test]
fn refused_saved_session_cannot_claim_an_account() {
    // Given the authenticated-user endpoint rejects a structurally valid saved session.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut socket = accept(&listener);
        let mut request = [0; 4096];
        assert!(socket.read(&mut request).unwrap() > 0);
        socket.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").unwrap();
    });
    let cookie = SessionCookie::from_value("FAKE-SAVED-SESSION").unwrap();
    // When validating it, then no identity is inferred from the cookie's shape.
    assert!(authenticated_at(&cookie, &endpoint).is_none());
    server.join().unwrap();
}

/// What `playability_at` makes of `answers`, one for each request, and the
/// requests it sent.
fn asked(answers: &'static [&'static str]) -> (Option<Vec<Playability>>, Vec<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/status", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let answer = |body: &&str| {
            let mut socket = accept(&listener);
            let mut lines = BufReader::new(socket.try_clone().unwrap()).lines().map(Result::unwrap);
            let request: Vec<String> = lines.by_ref().take_while(|line| !line.is_empty()).collect();
            let length = body.len();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}").unwrap();
            request.join("\n")
        };
        answers.iter().map(answer).collect()
    });
    let cookie = SessionCookie::from_value("FAKE-SESSION").unwrap();
    (playability_at(&cookie, &[1, 2, 3], &endpoint), server.join().unwrap())
}

#[test]
fn a_game_refused_as_a_computer_is_asked_for_as_android() {
    let (games, requests) = asked(&[
        r#"[{"universeId":1,"playabilityStatus":"DeviceRestricted","isPlayable":false},
            {"universeId":2,"playabilityStatus":"PurchaseRequired","isPlayable":false},
            {"universeId":3,"playabilityStatus":"DeviceRestricted","isPlayable":false}]"#,
        r#"[{"universeId":1,"playabilityStatus":"Playable","isPlayable":true},
            {"universeId":3,"playabilityStatus":"DeviceRestricted","isPlayable":false}]"#,
    ]);
    let said: Vec<_> = games.iter().flatten().map(|game| (game.universe_id, game.status.as_str())).collect();
    assert_eq!(said, [(2, "PurchaseRequired"), (1, "Playable"), (3, "DeviceRestricted")]);
    assert!(requests[0].starts_with("GET /status?universeIds=1,2,3 "), "{}", requests[0]);
    assert!(requests[1].starts_with("GET /status?universeIds=1,3 "), "{}", requests[1]);
    assert!(requests
        .iter()
        .all(|request| request.contains(".ROBLOSECURITY=FAKE-SESSION") && request.contains("Cordial/")));
    assert_eq!(requests.iter().map(|request| request.contains("Android")).collect::<Vec<_>>(), [false, true]);
}

#[test]
fn a_guests_answer_or_a_broken_one_says_nothing() {
    let guest = asked(&[r#"[{"universeId":1,"playabilityStatus":"GuestProhibited","isPlayable":false}]"#]);
    assert_eq!((guest.0, guest.1.len()), (None, 1));
    assert_eq!(asked(&["{}"]).0, None);
}

#[test]
fn the_characters_address_is_asked_for_with_the_login_and_a_redirect_is_not_followed() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let elsewhere = format!("Location: {base}/elsewhere\r\n");
    let server = std::thread::spawn(move || {
        let answers = [("200 OK", ""), ("302 Found", elsewhere.as_str()), ("401 Unauthorized", "")];
        let requests = answers.map(|(status, more)| {
            let mut socket = accept(&listener);
            let lines = BufReader::new(socket.try_clone().unwrap()).lines().map(Result::unwrap);
            let request: Vec<String> = lines.take_while(|line| !line.is_empty()).collect();
            write!(socket, "HTTP/1.1 {status}\r\n{more}Content-Length: 2\r\nConnection: close\r\n\r\n{{}}").unwrap();
            request.join("\n")
        });
        requests
    });
    let cookie = SessionCookie::from_value("FAKE-SESSION").unwrap();
    let got = [(); 3].map(|()| avatar_3d_at(&cookie, 7, &format!("{base}/avatar-3d")));
    assert_eq!(got, [Some(b"{}".to_vec()), None, None]);
    // One that followed the redirect would be the third.
    for request in server.join().unwrap() {
        assert!(request.starts_with("GET /avatar-3d?userId=7 "), "{request}");
        assert!(request.contains(".ROBLOSECURITY=FAKE-SESSION"));
    }
}

fn accept(listener: &TcpListener) -> std::net::TcpStream {
    // A regression that skips a request must fail instead of leaving join()
    // blocked forever. The deadline is a liveness guard, not synchronisation.
    listener.set_nonblocking(true).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        match listener.accept() {
            Ok((socket, _)) => return socket,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(std::time::Instant::now() < deadline, "expected HTTP request");
                std::thread::yield_now();
            }
            Err(error) => panic!("accept failed: {error}"),
        }
    }
}

/// Answers one request after another with these statuses and bodies, and returns
/// what was asked: the request line, headers and body of each.
fn join_api(answers: &'static [(u16, &'static str)]) -> (JoinApi, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let answer = |(status, body): &(u16, &str)| {
            let mut socket = accept(&listener);
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut request).unwrap() > 0);
            }
            let length =
                request.to_lowercase().lines().find_map(|line| line.strip_prefix("content-length: ")?.parse().ok());
            let mut sent = vec![0; length.unwrap_or(0)];
            reader.read_exact(&mut sent).unwrap();
            let length = body.len();
            write!(socket, "HTTP/1.1 {status} X\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}")
                .unwrap();
            request + std::str::from_utf8(&sent).unwrap()
        };
        answers.iter().map(answer).collect()
    });
    (JoinApi::at(SessionCookie::from_value("FAKE-SAVED-SESSION").unwrap(), &base, &base), server)
}

#[test]
fn the_join_api_is_asked_as_cordial_and_only_a_ready_server_has_an_address() {
    let (api, server) = join_api(&[
        (
            200,
            r#"{"data": [{"id": "aa-1", "ping": 33, "playing": 2, "maxPlayers": 30, "fps": 60.0}, {"id": "b&x=1"}]}"#,
        ),
        (
            200,
            r#"{"status": 2, "joinScript": {"MachineAddress": "10.0.0.1", "UdmuxEndpoints": [{"Address": "128.116.5.33"}]}}"#,
        ),
        (200, r#"{"status": 22, "joinScript": null}"#),
    ]);
    let servers = api.servers(1818).unwrap();
    assert_eq!(servers, [Server { id: "aa-1".into(), ping: Some(33), playing: 2, max_players: 30 }]);
    assert_eq!(api.address(1818, "aa-1"), Ok(Some("128.116.5.33".into())));
    assert_eq!(api.address(1818, "aa-1"), Ok(None), "full");

    let requests = server.join().unwrap();
    assert!(requests[0].starts_with("GET /v2/games/1818/servers/Public?"), "{}", requests[0]);
    assert!(requests[1].contains(r#""gameId":"aa-1""#) && requests[1].contains(r#""placeId":1818"#), "{}", requests[1]);
    for request in &requests {
        assert!(request.contains("Cordial/") && request.contains("RobloxApp"), "{request}");
        assert!(request.contains(".ROBLOSECURITY=FAKE-SAVED-SESSION"));
    }
}

#[test]
fn a_refusal_of_the_join_api_says_which() {
    let (api, server) = join_api(&[
        (400, r#"{"errors": [{"message": "Guest users are not allowed."}]}"#),
        (400, r#"{"errors": [{"message": "The place is invalid."}]}"#),
        (401, "{}"),
        (429, ""),
        (302, ""),
    ]);
    assert_eq!(api.servers(1), Err(Refused::SignedOut));
    assert_eq!(api.servers(1), Err(Refused::NoAnswer));
    assert_eq!(api.address(1, "a"), Err(Refused::SignedOut));
    assert_eq!(api.address(1, "a"), Err(Refused::TooMany));
    assert_eq!(api.address(1, "a"), Err(Refused::NoAnswer));
    server.join().unwrap();
}
