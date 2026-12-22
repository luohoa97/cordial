//! Where the game server is, and about how far, said once after a join.
//!
//! Nobody is asked where an address is: the table below is compiled in
//! (ADR-083). The estimate is a TCP connection to Roblox's own machine in the
//! same range, because the game servers answer neither ping nor TCP.

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// Roblox's ranges, as the third number of `128.116.x.0/24`. Each is one site.
///
/// IP Geolocation by DB-IP (https://db-ip.com), City Lite 2026-12, CC BY 4.0,
/// with places named by region where that is the name people know.
///
/// **A range is here only if a second source agreed with DB-IP.** Missing on
/// purpose: 2, 14, 33, 47, 55, 64 and 95. ADR-083 has the evidence and how to
/// check a new one.
///
/// Ranges that answered a connection come first, because [`distance`] tries a
/// site's others in this order.
const PLACES: &[(&str, &[u8])] = &[
    ("Virginia, US", &[56, 92, 93, 94, 102, 0, 11, 53, 74, 80, 87]),
    ("Los Angeles, US", &[63, 116, 1]),
    ("Frankfurt, DE", &[5, 44]),
    ("Paris, FR", &[13]),
    ("Amsterdam, NL", &[21]),
    ("New York, US", &[30, 32]),
    ("London, GB", &[31]),
    ("Miami, US", &[45, 127]),
    ("Singapore", &[46, 50, 54, 97]),
    ("Chicago, US", &[48, 84, 88, 112]),
    ("Sydney, AU", &[51]),
    ("San Jose, US", &[81, 105]),
    ("São Paulo, BR", &[86]),
    ("Seattle, US", &[115]),
    ("Tokyo, JP", &[120]),
];

/// The range `address` is in, when it is one of Roblox's.
fn range(address: &str) -> Option<u8> {
    match address.parse::<Ipv4Addr>().ok()?.octets() {
        [128, 116, range, _] => Some(range),
        _ => None,
    }
}

fn place(range: u8) -> Option<&'static str> {
    PLACES.iter().find(|(_, ranges)| ranges.contains(&range)).map(|(place, _)| *place)
}

/// How long a connection to the server's site takes, by its own range or, when
/// that does not answer, by another at the same place.
fn distance(range: u8) -> Option<Duration> {
    let others = PLACES.iter().find(|(_, ranges)| ranges.contains(&range)).map_or(&[][..], |(_, ranges)| ranges);
    // Two others and no more: each one that is silent costs a second.
    let others = others.iter().copied().filter(|&other| other != range).take(2);
    std::iter::once(range).chain(others).find_map(connect_time)
}

/// The quickest of three connections, or `None` for a range that does not answer.
fn connect_time(range: u8) -> Option<Duration> {
    let site = SocketAddr::from(([128, 116, range, 3], 443));
    let mut best = Duration::MAX;
    for _ in 0..3 {
        let started = Instant::now();
        TcpStream::connect_timeout(&site, Duration::from_secs(1)).ok()?;
        best = best.min(started.elapsed());
    }
    Some(best)
}

/// Whichever of the two is known. "About", because the game's own ping is to
/// another machine at the site and includes the server's frame.
fn line(place: Option<&str>, distance: Option<Duration>) -> Option<String> {
    let about = distance.map(|d| format!("about {} ms", d.as_millis().max(1)));
    match (place, about) {
        (Some(place), Some(about)) => Some(format!("Connected to {place}  ·  {about}")),
        (Some(place), None) => Some(format!("Connected to {place}")),
        (None, Some(about)) => Some(format!("Connected  ·  {about}")),
        (None, None) => None,
    }
}

/// Show it over the game. Returns at once; the measuring is on its own thread.
pub fn announce(address: &str) {
    let Some(range) = range(address) else { return };
    std::thread::spawn(move || {
        if let Some(line) = line(place(range), distance(range)) {
            tracing::info!(target: "game", "{line}");
            crate::android::wayland::show_note(line);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_robloxs_own_addresses_have_a_range() {
        assert_eq!(range("128.116.115.33"), Some(115));
        for other in ["10.60.2.168", "128.117.115.33", "", "128.116.115", "::1"] {
            assert_eq!(range(other), None, "{other}");
        }
    }

    #[test]
    fn a_range_is_listed_once_and_a_doubtful_one_never() {
        let mut all: Vec<u8> = PLACES.iter().flat_map(|(_, ranges)| ranges.iter().copied()).collect();
        let listed = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), listed);
        assert_eq!(place(115), Some("Seattle, US"));
        for doubtful in [2, 14, 33, 47, 55, 64, 95] {
            assert_eq!(place(doubtful), None, "{doubtful}");
        }
    }

    #[test]
    fn what_is_not_known_is_left_out() {
        let near = Some(Duration::from_millis(60));
        assert_eq!(line(Some("Seattle, US"), near).as_deref(), Some("Connected to Seattle, US  ·  about 60 ms"));
        assert_eq!(line(Some("Seattle, US"), None).as_deref(), Some("Connected to Seattle, US"));
        assert_eq!(line(None, near).as_deref(), Some("Connected  ·  about 60 ms"));
        assert_eq!(line(None, None), None);
    }
}
