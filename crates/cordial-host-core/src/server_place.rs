//! Where the game server is, and about how far.
//!
//! Nobody is asked where an address is: the table below is compiled in
//! (ADR-083). The estimate is a TCP connection to Roblox's own machine in the
//! same range, because the game servers answer neither ping nor TCP.

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// Roblox's ranges, as the third number of `128.116.x.0/24`, one site each.
///
/// IP Geolocation by DB-IP (<https://db-ip.com>), City Lite 2026-12, CC BY 4.0,
/// with places named by region where that is the name people know.
///
/// **A range is here only if a second source agreed with DB-IP** (ADR-083, which
/// says how to check a new one). Ranges that answered a connection come first,
/// the order [`distance`] tries them in.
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

/// The countries [`PLACES`] has servers in, by name.
pub const COUNTRIES: &[(&str, &str)] = &[
    ("AU", "Australia"),
    ("BR", "Brazil"),
    ("FR", "France"),
    ("DE", "Germany"),
    ("JP", "Japan"),
    ("NL", "Netherlands"),
    ("SG", "Singapore"),
    ("GB", "United Kingdom"),
    ("US", "United States"),
];

/// The two-letter code of the country `address` is in, when the table has it.
pub fn country(address: &str) -> Option<&'static str> {
    range(address).and_then(place).map(code)
}

/// Every place ends in its code, except the city state, which is named alone.
fn code(place: &'static str) -> &'static str {
    match place.rsplit(", ").next() {
        Some("Singapore") | None => "SG",
        Some(code) => code,
    }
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
    quickest_of_three(|| {
        let started = Instant::now();
        TcpStream::connect_timeout(&site, Duration::from_secs(1)).ok()?;
        Some(started.elapsed())
    })
}

/// The first failure ends it, because a silent range costs a second each time,
/// but what was measured before it counts.
fn quickest_of_three(mut attempt: impl FnMut() -> Option<Duration>) -> Option<Duration> {
    (0..3).map_while(|_| attempt()).min()
}

/// Where `address` is and how far, whichever of the two is known. Takes seconds
/// when nothing answers.
///
/// Say "about" with the time: the game's own ping is to another machine at the
/// site and includes the server's frame.
pub fn locate(address: &str) -> (Option<&'static str>, Option<Duration>) {
    range(address).map_or((None, None), |range| (place(range), distance(range)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_later_failure_does_not_throw_the_time_away() {
        let ms = Duration::from_millis;
        let quickest = |answers: [Option<Duration>; 3]| {
            let mut answers = answers.into_iter();
            quickest_of_three(|| answers.next().unwrap())
        };
        assert_eq!(quickest([Some(ms(30)), Some(ms(20)), None]), Some(ms(20)));
        assert_eq!(quickest([None, Some(ms(20)), Some(ms(20))]), None, "a silent range is asked once");
    }

    #[test]
    fn the_countries_are_those_of_the_listed_places() {
        let mut codes: Vec<_> = PLACES.iter().map(|(place, _)| code(place)).collect();
        codes.sort_unstable();
        codes.dedup();
        let mut listed: Vec<_> = COUNTRIES.iter().map(|(code, _)| *code).collect();
        listed.sort_unstable();
        assert_eq!(codes, listed);
        assert_eq!(country("128.116.5.1"), Some("DE"));
        assert_eq!(country("128.116.50.1"), Some("SG"));
        assert_eq!(country("10.0.0.1"), None);
    }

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
}
