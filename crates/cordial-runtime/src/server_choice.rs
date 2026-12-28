//! Which of a game's servers to join, given countries in order of preference
//! (issue #555). Nothing calls this yet: where a server's country comes from
//! waits on `tools/probe-join-countries.py` being run with a signed-in account.

/// The server to join out of `servers`, and its country's position in `wanted`.
///
/// `country` is one lookup and costs a request, so at most `lookups` are made and
/// none after the first country is found. `Ok(None)` means ask before joining
/// elsewhere. A failed lookup stops the search, since going on after a refusal
/// is how a rate limit gets worse, and is an error only if nothing was found.
pub fn choose<'a, E>(
    servers: &'a [String],
    wanted: &[String],
    lookups: usize,
    mut country: impl FnMut(&str) -> Result<Option<String>, E>,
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
        let rank = found.and_then(|found| wanted.iter().position(|w| w.eq_ignore_ascii_case(&found)));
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
                _ => Ok(Some(server[..2].to_owned())),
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
    fn no_countries_asks_nothing() {
        let servers = strings(&["DE"]);
        let chosen = choose(&servers, &[], 10, |_| -> Result<_, ()> { panic!("asked") });
        assert_eq!(chosen, Ok(None));
    }
}
