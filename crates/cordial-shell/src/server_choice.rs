//! Which of a game's servers to join, given countries in order of preference
//! (issue #555, ADR-098).

use std::cmp::Reverse;
use std::path::Path;
use std::time::{Duration, Instant};

use cordial_shell::server_place;

use crate::browser_account::{self, JoinApi, Refused, Server};

/// The most servers asked about for one join: two at each site of a big game,
/// where half of the servers are full by the time they are asked about.
const LOOKUPS: usize = 40;

/// No new lookup after this long: somebody is waiting for the game.
const LIMIT: Duration = Duration::from_secs(12);

/// Why no server could be looked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failed {
    /// The profile requires a VPN and its check did not pass (ADR-016).
    Vpn,
    SignedOut,
    TooMany,
    NoAnswer,
}

impl From<Refused> for Failed {
    fn from(refused: Refused) -> Failed {
        match refused {
            Refused::SignedOut => Failed::SignedOut,
            Refused::TooMany => Failed::TooMany,
            Refused::NoAnswer => Failed::NoAnswer,
        }
    }
}

/// A server of `place` in the first of the `wanted` countries that has one, or
/// `None`. Blocking.
pub fn find(profile_dir: &Path, place: u64, wanted: &[String]) -> Result<Option<String>, Failed> {
    if !crate::game_search::may_ask(profile_dir) {
        return Err(Failed::Vpn);
    }
    let api = browser_account::join_api(profile_dir).ok_or(Failed::SignedOut)?;
    find_with(&api, place, wanted, LIMIT)
}

/// The chosen countries as a sentence says them.
pub fn names(wanted: &[String]) -> String {
    let name = |code: &String| {
        let known = server_place::COUNTRIES.iter().find(|(listed, _)| listed.eq_ignore_ascii_case(code));
        known.map_or_else(|| code.clone(), |(_, name)| (*name).to_owned())
    };
    wanted.iter().map(name).collect::<Vec<_>>().join(" or ")
}

fn find_with(api: &JoinApi, place: u64, wanted: &[String], limit: Duration) -> Result<Option<String>, Failed> {
    let servers = spread(api.servers(place)?);
    let started = Instant::now();
    let mut asked = 0;
    let chosen = choose(&servers, wanted, LOOKUPS, |server| -> Result<_, Refused> {
        if started.elapsed() > limit {
            return Ok(None);
        }
        asked += 1;
        let address = api.address(place, server)?;
        Ok(address.as_deref().and_then(server_place::country))
    });
    let country = chosen.as_ref().ok().and_then(|chosen| chosen.map(|(_, rank)| wanted[rank].as_str()));
    tracing::info!(
        target: "launch",
        "server country: {} after asking about {asked} of {} servers",
        country.unwrap_or("none found"),
        servers.len()
    );
    Ok(chosen?.map(|(server, _)| server.to_owned()))
}

/// The ids in the order to ask about them: one of each site first, told apart by
/// the ping, then a second of each, and the one with the most room first at each.
fn spread(mut servers: Vec<Server>) -> Vec<String> {
    servers.sort_by_key(|server| (server.ping, Reverse(server.max_players.saturating_sub(server.playing))));
    let (mut site, mut nth) = (None, 0);
    let mut order: Vec<(usize, String)> = Vec::new();
    for server in servers {
        nth = if site == Some(server.ping) { nth + 1 } else { 0 };
        site = Some(server.ping);
        order.push((nth, server.id));
    }
    order.sort_by_key(|(nth, _)| *nth);
    order.into_iter().map(|(_, id)| id).collect()
}

/// The server to join out of `servers`, and its country's position in `wanted`.
///
/// `country` is one lookup and costs a request, so at most `lookups` are made and
/// none after the first country is found. `Ok(None)` means ask before joining
/// elsewhere. A failed lookup stops the search, since going on after a refusal
/// is how a rate limit gets worse, and is an error only if nothing was found.
fn choose<'a, E>(
    servers: &'a [String],
    wanted: &[String],
    lookups: usize,
    mut country: impl FnMut(&str) -> Result<Option<&'static str>, E>,
) -> Result<Option<(&'a str, usize)>, E> {
    let mut best: Option<(&str, usize)> = None;
    if wanted.is_empty() {
        return Ok(best);
    }
    for server in servers.iter().take(lookups) {
        let found = match country(server) {
            Ok(found) => found,
            Err(error) => return best.map(Some).ok_or(error),
        };
        let rank = found.and_then(|found| wanted.iter().position(|w| w.eq_ignore_ascii_case(found)));
        if let Some(rank) = rank.filter(|&rank| best.is_none_or(|(_, held)| rank < held)) {
            best = Some((server, rank));
            if rank == 0 {
                break;
            }
        }
    }
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(of: &[&str]) -> Vec<String> {
        of.iter().map(|&s| s.to_owned()).collect()
    }

    type Chosen = Result<Option<(String, usize)>, ()>;

    /// Servers are named after their country, `!` fails and `?` is unknown.
    fn run(servers: &[&str], lookups: usize) -> (Chosen, usize) {
        let servers = strings(servers);
        let mut made = 0;
        let chosen = choose(&servers, &strings(&["DE", "NL"]), lookups, |server| {
            made += 1;
            match server {
                "!" => Err(()),
                "?" => Ok(None),
                _ => Ok(["US", "NL", "de"].into_iter().find(|country| server.starts_with(country))),
            }
        });
        (chosen.map(|c| c.map(|(server, rank)| (server.to_owned(), rank))), made)
    }

    fn got(server: &str, rank: usize) -> Chosen {
        Ok(Some((server.to_owned(), rank)))
    }

    #[test]
    fn the_first_country_ends_the_search_and_a_later_one_does_not() {
        assert_eq!(run(&["US", "NL-a", "de", "US"], 10), (got("de", 0), 3));
        assert_eq!(run(&["NL-a", "US", "NL-b"], 10), (got("NL-a", 1), 3));
    }

    #[test]
    fn nothing_wanted_within_the_limit_is_no_server() {
        assert_eq!(run(&["US", "?", "DE"], 2), (Ok(None), 2));
        assert_eq!(run(&[], 2), (Ok(None), 0));
    }

    #[test]
    fn a_failure_stops_and_keeps_what_was_found() {
        assert_eq!(run(&["NL", "!", "DE"], 10), (got("NL", 1), 2));
        assert_eq!(run(&["US", "!", "DE"], 10), (Err(()), 2));
    }

    #[test]
    fn every_site_is_asked_once_before_any_is_asked_twice() {
        let server = |id: &str, ping, playing| Server { id: id.into(), ping: Some(ping), playing, max_players: 30 };
        let servers = vec![server("near-full", 33, 29), server("far", 130, 29), server("near", 33, 20)];
        assert_eq!(spread(servers), ["near", "far", "near-full"]);
    }

    #[test]
    fn countries_are_called_by_name() {
        assert_eq!(names(&strings(&["DE", "nl"])), "Germany or Netherlands");
    }

    #[test]
    fn no_countries_asks_nothing() {
        let servers = strings(&["DE"]);
        let chosen = choose(&servers, &[], 10, |_| -> Result<_, ()> { panic!("asked") });
        assert_eq!(chosen, Ok(None));
    }
}
