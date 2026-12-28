use super::LaunchTicket;
use cordial_update::http::USER_AGENT;
use std::time::Duration;

struct Endpoints<'a> {
    redeem: &'a str,
    authenticated: &'a str,
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize)]
pub struct AccountId(pub std::num::NonZeroU64);

/// Somebody Roblox says is signed in. The names are empty in an answer without them.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct User {
    pub(super) id: AccountId,
    #[serde(default)]
    pub(super) name: String,
    #[serde(default)]
    pub(super) display_name: String,
}

/// What a ticket was good for.
pub(super) struct Redeemed {
    pub(super) session: SessionCookie,
    pub(super) user: User,
}

#[derive(PartialEq, Eq)]
pub(super) struct SessionCookie(String);

impl SessionCookie {
    pub(super) fn value(&self) -> &str {
        self.0.strip_prefix(".ROBLOSECURITY=").unwrap_or_default()
    }

    pub(super) fn from_value(value: &str) -> Option<Self> {
        (!value.is_empty() && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte) && !b"\",;\\".contains(&byte)))
            .then(|| Self(format!(".ROBLOSECURITY={value}")))
    }

    fn from_pair(pair: &str) -> Option<Self> {
        Self::from_value(pair.strip_prefix(".ROBLOSECURITY=")?)
    }
}

pub(super) fn redeem(ticket: &LaunchTicket) -> Option<Redeemed> {
    redeem_at(
        ticket,
        &Endpoints {
            redeem: "https://auth.roblox.com/v1/authentication-ticket/redeem",
            authenticated: "https://users.roblox.com/v1/users/authenticated",
        },
    )
}

fn redeem_at(ticket: &LaunchTicket, endpoints: &Endpoints<'_>) -> Option<Redeemed> {
    let agent = agent();
    let body = serde_json::to_vec(&serde_json::json!({"authenticationTicket": ticket.secret})).ok()?;
    let response = agent
        .post(endpoints.redeem)
        .header("RBXAuthenticationNegotiation", "1")
        .header("Content-Type", "application/json")
        .send(body.as_slice())
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut sessions = response.headers().get_all("set-cookie").iter().filter_map(|header| {
        let pair = header.to_str().ok()?.split(';').next()?.trim();
        SessionCookie::from_pair(pair)
    });
    let session = sessions.next()?;
    if sessions.next().is_some() {
        return None;
    }
    let user = authenticated_with_agent(&agent, &session, endpoints.authenticated)?;
    Some(Redeemed { session, user })
}

pub(super) fn authenticated(cookie: &SessionCookie) -> Option<AccountId> {
    authenticated_at(cookie, "https://users.roblox.com/v1/users/authenticated")
}

pub(super) fn authenticated_at(cookie: &SessionCookie, endpoint: &str) -> Option<AccountId> {
    authenticated_with_agent(&agent(), cookie, endpoint).map(|user| user.id)
}

fn authenticated_with_agent(agent: &ureq::Agent, cookie: &SessionCookie, endpoint: &str) -> Option<User> {
    // Redirects are disabled: a response may not choose where this credential
    // is sent. Neither the cookie nor the response body is logged.
    let mut response = agent.get(endpoint).header("Cookie", &cookie.0).call().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let text = response.body_mut().with_config().limit(16 * 1024).read_to_string().ok()?;
    serde_json::from_str(&text).ok()
}

/// Whether this account can play a game, in Roblox's own word.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Playability {
    pub(crate) universe_id: u64,
    #[serde(rename = "playabilityStatus")]
    pub(crate) status: String,
    pub(crate) is_playable: bool,
}

/// What Roblox says about `universes` for this account, or `None`.
///
/// Roblox judges the device by the User-Agent: a computer is refused phone-only
/// games and Android is refused Phantom Forces, which does run here. So a game
/// refused as one is asked for as the other (ADR-082).
pub(super) fn playability(cookie: &SessionCookie, universes: &[u64]) -> Option<Vec<Playability>> {
    playability_at(cookie, universes, "https://games.roblox.com/v1/games/multiget-playability-status")
}

fn playability_at(cookie: &SessionCookie, universes: &[u64], endpoint: &str) -> Option<Vec<Playability>> {
    let mut games = playability_as(USER_AGENT, cookie, universes, endpoint)?;
    let restricted = |game: &Playability| game.status == "DeviceRestricted";
    let again: Vec<u64> = games.iter().filter(|game| restricted(game)).map(|game| game.universe_id).collect();
    if !again.is_empty() {
        let android = USER_AGENT.replace("Linux", "Linux; Android");
        games.retain(|game| !restricted(game));
        games.append(&mut playability_as(&android, cookie, &again, endpoint)?);
    }
    Some(games)
}

fn playability_as(device: &str, cookie: &SessionCookie, universes: &[u64], endpoint: &str) -> Option<Vec<Playability>> {
    let ids = universes.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
    let mut response = agent()
        .get(format!("{endpoint}?universeIds={ids}"))
        .config()
        // The search results wait for this.
        .timeout_global(Some(Duration::from_secs(2)))
        .build()
        .header("User-Agent", device)
        .header("Cookie", &cookie.0)
        .call()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let text = response.body_mut().with_config().limit(64 * 1024).read_to_string().ok()?;
    let games: Vec<Playability> = serde_json::from_str(&text).ok()?;
    // An expired session is answered like a guest's, and that says nothing.
    games.iter().all(|game| game.status != "GuestProhibited").then_some(games)
}

/// What Roblox says about `user`'s character in 3D, unread.
pub(super) fn avatar_3d(cookie: &SessionCookie, user: u64) -> Option<Vec<u8>> {
    avatar_3d_at(cookie, user, "https://thumbnails.roblox.com/v1/users/avatar-3d")
}

fn avatar_3d_at(cookie: &SessionCookie, user: u64, endpoint: &str) -> Option<Vec<u8>> {
    let mut response = agent()
        .get(format!("{endpoint}?userId={user}"))
        .header("User-Agent", USER_AGENT)
        .header("Cookie", &cookie.0)
        .call()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.body_mut().with_config().limit(64 * 1024).read_to_vec().ok()
}

/// Why Roblox said nothing about its servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The saved login is not good any more.
    SignedOut,
    TooMany,
    NoAnswer,
}

/// A running server with room in it, out of Roblox's list.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Server {
    pub(crate) id: String,
    /// In a signed-in answer this is how far the server's site is from whoever
    /// asks, the same number for all servers there (ADR-098).
    #[serde(default)]
    pub(crate) ping: Option<u64>,
    #[serde(default)]
    pub(crate) playing: u64,
    #[serde(default)]
    pub(crate) max_players: u64,
}

/// What Roblox's join API is asked, over one connection. The answers hold join
/// tickets and the player's own address, so nothing here logs one.
pub(crate) struct JoinApi {
    cookie: SessionCookie,
    agent: ureq::Agent,
    games: String,
    join: String,
}

impl JoinApi {
    pub(super) fn new(cookie: SessionCookie) -> JoinApi {
        JoinApi::at(cookie, "https://games.roblox.com", "https://gamejoin.roblox.com")
    }

    fn at(cookie: SessionCookie, games: &str, join: &str) -> JoinApi {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(5)))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .into();
        JoinApi { cookie, agent, games: games.into(), join: join.into() }
    }

    /// Up to a hundred of `place`'s servers, from all over the world.
    pub(crate) fn servers(&self, place: u64) -> Result<Vec<Server>, Refused> {
        #[derive(serde::Deserialize)]
        struct List {
            data: Vec<Server>,
        }
        let url = format!("{}/v2/games/{place}/servers/Public?limit=100&excludeFullGames=true", self.games);
        let request = self.agent.get(url).header("User-Agent", JOIN_AGENT).header("Cookie", &self.cookie.0);
        let mut list: List = answer(request.call())?;
        // An id goes into the link that the client is started with.
        let plain = |id: &str| {
            (1..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        };
        list.data.retain(|server| plain(&server.id));
        Ok(list.data)
    }

    /// The address of a server that can be joined now. `None` for one that is
    /// full, closed or not for this account.
    pub(crate) fn address(&self, place: u64, server: &str) -> Result<Option<String>, Refused> {
        let body = serde_json::json!({
            "placeId": place,
            "gameId": server,
            "gameJoinAttemptId": libadwaita::glib::uuid_string_random().as_str(),
        });
        let request = self
            .agent
            .post(format!("{}/v1/join-game-instance", self.join))
            .header("User-Agent", JOIN_AGENT)
            .header("Cookie", &self.cookie.0)
            .header("Content-Type", "application/json");
        let answer: serde_json::Value = answer(request.send(body.to_string()))?;
        // 2 is "ready". `MachineAddress` is a private address behind these.
        let ready = answer["status"] == 2;
        let address = answer["joinScript"]["UdmuxEndpoints"][0]["Address"].as_str();
        Ok(address.filter(|_| ready).map(str::to_owned))
    }
}

/// Cordial's own name with the word that the join API wants to see: without
/// "Roblox" in it, it refuses every server (ADR-098).
const JOIN_AGENT: &str = concat!("Cordial/", env!("CARGO_PKG_VERSION"), " (Linux) RobloxApp");

fn answer<T: serde::de::DeserializeOwned>(
    response: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<T, Refused> {
    let mut response = response.map_err(|_| Refused::NoAnswer)?;
    let status = response.status().as_u16();
    let text = response.body_mut().with_config().limit(1024 * 1024).read_to_string().map_err(|_| Refused::NoAnswer)?;
    match status {
        200 => serde_json::from_str(&text).map_err(|_| Refused::NoAnswer),
        401 => Err(Refused::SignedOut),
        // "Guest users are not allowed."
        400 if text.contains("Guest") => Err(Refused::SignedOut),
        429 => Err(Refused::TooMany),
        _ => Err(Refused::NoAnswer),
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(10))).max_redirects(0).build().into()
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;
