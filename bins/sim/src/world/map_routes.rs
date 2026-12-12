// SPDX-License-Identifier: AGPL-3.0-or-later
//! ProjectNP: routes players draw on their world map (the map routes client mod,
//! `client-patches/map-routes`): a named, coloured line through waypoints in order, for node
//! and chest runs. The map sends hidden chat lines that every player may send:
//!
//! - `!route list <page>` asks for one page of the routes ([`PAGE_SIZE`] a page, from 1),
//!   without their waypoints;
//! - `!route get <id> <from>` asks for the waypoints of one from index `from` (from 0),
//!   [`POINTS_PAGE`] at most;
//! - `!route new <color> <loop> <name>` makes an empty, shown one;
//! - `!route set <id> <color> <loop> <shown> <name>` changes one's look and name;
//! - `!route show <id> <0|1>` draws or hides one;
//! - `!route pts <id> <start> <x>,<y>[,<icon>] ...` keeps one's first `start` waypoints and
//!   puts the given ones after them (a chat line is short, so a long route is sent in parts);
//!   `<icon>` is 0 (a plain dot, also when left out) or a map marker icon from 1;
//! - `!route del <id>` removes one;
//! - `!route share <id> <character name>` offers a copy to a player of this sim;
//! - `!route offers` asks for the routes offered to the player;
//! - `!route accept <offer>` and `!route decline <offer>` take one into the player's own list
//!   or turn it down.
//!
//! Every line is answered with one line on the [`nw_messages::social::chat::ChatChannel::GroupAlert`]
//! channel, which the chat window never shows (as the map markers do, [`super::map_markers`]):
//! `[Route] <serial> <kind> <ok> <a> <b>|<field>|...|<text>`.
//!
//! - `list`: `a` and `b` are the page and the page count; the fields are the page's routes.
//! - `get`: `a` is the route's id and `b` the first index; the one field is the waypoints,
//!   `<x>,<y>,<icon>` apart by spaces.
//! - `new`, `set`, `show`, `pts`, `del`, `accept`: `a` is the route's id (0 when refused) and
//!   `b` the route count; the field is the route (none for `del` or a refusal).
//! - `share`: `a` is the route's id; there are no fields, only the text.
//! - `offers`: `a` is the offer count; the fields are the offers.
//! - `decline`: `a` is the offer's id and `b` the offer count.
//!
//! A route field is `<id>,<color>,<loop>,<shown>,<count>,<name>`; an offer field is
//! `<offer>,<color>,<count>,<from>,<name>`. `<text>` is for the player (empty when there is
//! nothing to say). The player offered a route is told at once with an `offer` line,
//! `[Route] <serial> offer 1 <offer> <offers>|<offer field>|`.
//!
//! Routes are saved with the progression; offers live in the sim until taken, turned down or
//! the player leaves it.

use bevy_ecs::entity::Entity;
use nw_bus::{ConnectionRef, PlayerMapRoute};

use super::gm_chat::{GM_COMMAND_PREFIX, GmChat};
use super::map_markers::{MARKER_COLORS, MARKER_ICONS, MARKER_NAME_MAX, marker_name};
use super::{Player, SimWorld};

/// The command word.
const ROUTE_WORDS: [&str; 2] = ["route", "routes"];
/// The usage line.
const ROUTE_USAGE: &str = "Usage: !route list <page> | get <id> <from> | new <color> <loop> <name> \
                           | set <id> <color> <loop> <shown> <name> | show <id> <0|1> \
                           | pts <id> <start> <x>,<y> ... | del <id> | share <id> <player> \
                           | offers | accept <offer> | decline <offer>";
/// The first word of every answer line.
pub(super) const ROUTE_ANSWER: &str = "[Route]";
/// The most routes a player keeps.
pub(super) const MAX_ROUTES: usize = 20;
/// The most waypoints of a route.
pub(super) const MAX_POINTS: usize = 100;
/// The most routes offered to a player at once.
pub(super) const MAX_OFFERS: usize = 5;
/// Routes in one `list` answer.
pub(super) const PAGE_SIZE: usize = 10;
/// Waypoints in one `get` answer.
pub(super) const POINTS_PAGE: usize = 50;
/// The map's extent, in metres: waypoints outside are refused.
const MAP_EXTENT: i32 = 100_000;

/// A route another player offered, kept until taken or turned down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RouteOffer {
    /// Its id, 1 or more, unique among the player's offers.
    pub(super) id: u16,
    /// The name of the player who offered it.
    pub(super) from: String,
    /// A copy of the route.
    pub(super) route: PlayerMapRoute,
}

/// What a `!route` line asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RouteAsk {
    /// Page `page` (from 1) of the routes.
    List { page: usize },
    /// The waypoints of route `id` from index `from`.
    Get { id: u16, from: usize },
    /// A new empty route.
    New {
        color: u8,
        looped: bool,
        name: String,
    },
    /// New look and name for route `id`.
    Set {
        id: u16,
        color: u8,
        looped: bool,
        shown: bool,
        name: String,
    },
    /// Route `id` drawn or hidden.
    Show { id: u16, shown: bool },
    /// Route `id`'s first `start` waypoints kept, `points` after them.
    Points {
        id: u16,
        start: usize,
        points: Vec<(i32, i32, u8)>,
    },
    /// Route `id` away.
    Delete { id: u16 },
    /// A copy of route `id` offered to the player named `to`.
    Share { id: u16, to: String },
    /// The offers.
    Offers,
    /// Offer `offer` taken into the routes.
    Accept { offer: u16 },
    /// Offer `offer` turned down.
    Decline { offer: u16 },
}

impl RouteAsk {
    fn kind(&self) -> &'static str {
        match self {
            Self::List { .. } => "list",
            Self::Get { .. } => "get",
            Self::New { .. } => "new",
            Self::Set { .. } => "set",
            Self::Show { .. } => "show",
            Self::Points { .. } => "pts",
            Self::Delete { .. } => "del",
            Self::Share { .. } => "share",
            Self::Offers => "offers",
            Self::Accept { .. } => "accept",
            Self::Decline { .. } => "decline",
        }
    }
}

fn flag(word: Option<&&str>) -> Option<bool> {
    match *word? {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

fn point(word: &str) -> Option<(i32, i32, u8)> {
    let mut parts = word.split(',');
    let x = parts.next()?.parse().ok()?;
    let y = parts.next()?.parse().ok()?;
    let icon = match parts.next() {
        Some(icon) => icon.parse().ok().filter(|icon| *icon <= MARKER_ICONS)?,
        None => 0,
    };
    parts.next().is_none().then_some((x, y, icon))
}

/// The [`RouteAsk`] of chat line `line`; `None` when it is no `!route` line, the usage when its
/// words do not read.
pub(super) fn read_route(line: &str) -> Option<Result<RouteAsk, String>> {
    let rest = line.trim().strip_prefix(GM_COMMAND_PREFIX)?;
    let (word, rest) = rest.split_once(' ').unwrap_or((rest, ""));
    if !ROUTE_WORDS.iter().any(|w| w.eq_ignore_ascii_case(word)) {
        return None;
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    let name = |from: usize| words.get(from..).map(|w| w.join(" ")).unwrap_or_default();
    let small = |at: usize| words.get(at).and_then(|w| w.parse::<u8>().ok());
    let id = |at: usize| words.get(at).and_then(|w| w.parse::<u16>().ok());
    let index = |at: usize| words.get(at).and_then(|w| w.parse::<usize>().ok());
    let verb = words.first().map(|w| w.to_ascii_lowercase());
    let ask = match verb.as_deref() {
        None => Some(RouteAsk::List { page: 1 }),
        Some("list") => match (words.get(1), words.len()) {
            (None, _) => Some(RouteAsk::List { page: 1 }),
            (Some(_), 2) => index(1).map(|page| RouteAsk::List { page }),
            _ => None,
        },
        Some("get") => match (id(1), index(2), words.len()) {
            (Some(id), Some(from), 3) => Some(RouteAsk::Get { id, from }),
            _ => None,
        },
        Some("new") => match (small(1), flag(words.get(2))) {
            (Some(color), Some(looped)) => Some(RouteAsk::New {
                color,
                looped,
                name: name(3),
            }),
            _ => None,
        },
        Some("set") => match (id(1), small(2), flag(words.get(3)), flag(words.get(4))) {
            (Some(id), Some(color), Some(looped), Some(shown)) => Some(RouteAsk::Set {
                id,
                color,
                looped,
                shown,
                name: name(5),
            }),
            _ => None,
        },
        Some("show") => match (id(1), flag(words.get(2)), words.len()) {
            (Some(id), Some(shown), 3) => Some(RouteAsk::Show { id, shown }),
            _ => None,
        },
        Some("pts") => match (id(1), index(2)) {
            (Some(id), Some(start)) => words
                .get(3..)
                .unwrap_or_default()
                .iter()
                .map(|w| point(w))
                .collect::<Option<Vec<_>>>()
                .map(|points| RouteAsk::Points { id, start, points }),
            _ => None,
        },
        Some("del" | "delete" | "remove") => match (id(1), words.len()) {
            (Some(id), 2) => Some(RouteAsk::Delete { id }),
            _ => None,
        },
        Some("share") => match (id(1), name(2)) {
            (Some(id), to) if !to.is_empty() => Some(RouteAsk::Share { id, to }),
            _ => None,
        },
        Some("offers") if words.len() == 1 => Some(RouteAsk::Offers),
        Some("accept") => match (id(1), words.len()) {
            (Some(offer), 2) => Some(RouteAsk::Accept { offer }),
            _ => None,
        },
        Some("decline") => match (id(1), words.len()) {
            (Some(offer), 2) => Some(RouteAsk::Decline { offer }),
            _ => None,
        },
        Some(_) => None,
    };
    Some(ask.ok_or_else(|| ROUTE_USAGE.to_owned()))
}

/// Why a change to the routes is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RouteRefusal {
    /// [`MAX_ROUTES`] already.
    Full,
    /// Not a [`marker_name`].
    Name,
    /// A colour past the client's list.
    Color,
    /// A waypoint off the map.
    Place,
    /// Past [`MAX_POINTS`] waypoints.
    Points,
    /// A `start` past the route's end: a part before it was lost on the way.
    Gap,
    /// No route with that id.
    Unknown,
    /// No offer with that id.
    UnknownOffer,
    /// Sharing a route with fewer than 2 waypoints.
    Empty,
    /// No player of that name in this sim.
    NoPlayer(String),
    /// Sharing with oneself.
    Oneself,
    /// The other player has [`MAX_OFFERS`] offers already.
    TheirOffersFull(String),
}

/// Why a route change is refused; the text is for the player.
fn refusal_text(refusal: &RouteRefusal) -> String {
    match refusal {
        RouteRefusal::Full => format!("You can keep at most {MAX_ROUTES} routes."),
        RouteRefusal::Name => format!(
            "A route name has 1 to {MARKER_NAME_MAX} letters, digits, spaces and -_'.!?#&()+:"
        ),
        RouteRefusal::Color => "That colour is not offered.".to_owned(),
        RouteRefusal::Place => "A waypoint is off the map.".to_owned(),
        RouteRefusal::Points => format!("A route has at most {MAX_POINTS} waypoints."),
        RouteRefusal::Gap => "Part of the route was lost on the way; save it again.".to_owned(),
        RouteRefusal::Unknown => "That route is gone.".to_owned(),
        RouteRefusal::UnknownOffer => "That shared route is gone.".to_owned(),
        RouteRefusal::Empty => "A route needs 2 waypoints or more to be shared.".to_owned(),
        RouteRefusal::NoPlayer(name) => format!("{name} is not nearby to share with."),
        RouteRefusal::Oneself => "You cannot share a route with yourself.".to_owned(),
        RouteRefusal::TheirOffersFull(name) => {
            format!("{name} has too many shared routes waiting already.")
        }
    }
}

fn check_color(color: u8) -> Result<(), RouteRefusal> {
    if color < MARKER_COLORS {
        Ok(())
    } else {
        Err(RouteRefusal::Color)
    }
}

/// The lowest id 1 or more that `used` does not hold, so ids stay small.
fn free_id(used: impl Fn(u16) -> bool) -> Option<u16> {
    (1..=u16::MAX).find(|id| !used(*id))
}

fn find(routes: &[PlayerMapRoute], id: u16) -> Result<usize, RouteRefusal> {
    routes
        .iter()
        .position(|r| r.id == id)
        .ok_or(RouteRefusal::Unknown)
}

/// Adds `route` to `routes` under a new id; returns the id.
fn add_route(
    routes: &mut Vec<PlayerMapRoute>,
    mut route: PlayerMapRoute,
) -> Result<u16, RouteRefusal> {
    if routes.len() >= MAX_ROUTES {
        return Err(RouteRefusal::Full);
    }
    let id = free_id(|id| routes.iter().any(|r| r.id == id)).ok_or(RouteRefusal::Full)?;
    route.id = id;
    routes.push(route);
    routes.sort_by_key(|r| r.id);
    Ok(id)
}

/// Applies `ask` (one of `New`, `Set`, `Show`, `Points` and `Delete`) to `routes`; returns the
/// id of the route it touched.
pub(super) fn change_routes(
    routes: &mut Vec<PlayerMapRoute>,
    ask: &RouteAsk,
) -> Result<u16, RouteRefusal> {
    match ask {
        RouteAsk::New {
            color,
            looped,
            name,
        } => {
            check_color(*color)?;
            let name = marker_name(name).ok_or(RouteRefusal::Name)?;
            add_route(
                routes,
                PlayerMapRoute {
                    id: 0,
                    name,
                    color: *color,
                    looped: *looped,
                    shown: true,
                    points: Vec::new(),
                },
            )
        }
        RouteAsk::Set {
            id,
            color,
            looped,
            shown,
            name,
        } => {
            let at = find(routes, *id)?;
            check_color(*color)?;
            let name = marker_name(name).ok_or(RouteRefusal::Name)?;
            let route = &mut routes[at];
            route.name = name;
            route.color = *color;
            route.looped = *looped;
            route.shown = *shown;
            Ok(*id)
        }
        RouteAsk::Show { id, shown } => {
            let at = find(routes, *id)?;
            routes[at].shown = *shown;
            Ok(*id)
        }
        RouteAsk::Points { id, start, points } => {
            let at = find(routes, *id)?;
            let route = &mut routes[at];
            if *start > route.points.len() {
                return Err(RouteRefusal::Gap);
            }
            if start + points.len() > MAX_POINTS {
                return Err(RouteRefusal::Points);
            }
            let range = 0..=MAP_EXTENT;
            if !points
                .iter()
                .all(|(x, y, _)| range.contains(x) && range.contains(y))
            {
                return Err(RouteRefusal::Place);
            }
            route.points.truncate(*start);
            route.points.extend_from_slice(points);
            Ok(*id)
        }
        RouteAsk::Delete { id } => {
            let at = find(routes, *id)?;
            routes.remove(at);
            Ok(*id)
        }
        RouteAsk::List { .. }
        | RouteAsk::Get { .. }
        | RouteAsk::Share { .. }
        | RouteAsk::Offers
        | RouteAsk::Accept { .. }
        | RouteAsk::Decline { .. } => Err(RouteRefusal::Unknown),
    }
}

/// Takes offer `offer` of `offers` into `routes`, shown; returns the new route's id.
pub(super) fn accept_offer(
    routes: &mut Vec<PlayerMapRoute>,
    offers: &mut Vec<RouteOffer>,
    offer: u16,
) -> Result<u16, RouteRefusal> {
    let at = offers
        .iter()
        .position(|o| o.id == offer)
        .ok_or(RouteRefusal::UnknownOffer)?;
    let mut route = offers[at].route.clone();
    route.shown = true;
    let id = add_route(routes, route)?;
    offers.remove(at);
    Ok(id)
}

/// Adds an offer of `route` from `from` to `offers`; returns the offer's id.
pub(super) fn add_offer(
    offers: &mut Vec<RouteOffer>,
    from: &str,
    route: &PlayerMapRoute,
) -> Result<u16, RouteRefusal> {
    if offers.len() >= MAX_OFFERS {
        return Err(RouteRefusal::TheirOffersFull(String::new()));
    }
    let id = free_id(|id| offers.iter().any(|o| o.id == id))
        .ok_or_else(|| RouteRefusal::TheirOffersFull(String::new()))?;
    offers.push(RouteOffer {
        id,
        from: from.to_owned(),
        route: route.clone(),
    });
    Ok(id)
}

fn route_field(route: &PlayerMapRoute) -> String {
    format!(
        "{},{},{},{},{},{}",
        route.id,
        route.color,
        u8::from(route.looped),
        u8::from(route.shown),
        route.points.len(),
        route.name
    )
}

fn offer_field(offer: &RouteOffer) -> String {
    format!(
        "{},{},{},{},{}",
        offer.id,
        offer.route.color,
        offer.route.points.len(),
        offer.from,
        offer.route.name
    )
}

/// `fields` with an empty last one (the text), as `|a|b|`.
fn joined(mut fields: Vec<String>) -> String {
    fields.push(String::new());
    fields.join("|")
}

/// The answer to `ask` (`List`, `Get` or a [`change_routes`] one) for a player with `routes`
/// (already changed by `ask` when `result` is `Ok`).
pub(super) fn answer_line(
    routes: &[PlayerMapRoute],
    ask: &RouteAsk,
    result: Result<u16, RouteRefusal>,
    serial: u32,
) -> String {
    let kind = ask.kind();
    let count = routes.len();
    match (ask, result) {
        (RouteAsk::List { page }, _) => {
            let pages = count.div_ceil(PAGE_SIZE).max(1);
            let page = (*page).clamp(1, pages);
            let fields = routes
                .iter()
                .skip((page - 1) * PAGE_SIZE)
                .take(PAGE_SIZE)
                .map(route_field)
                .collect();
            format!(
                "{ROUTE_ANSWER} {serial} {kind} 1 {page} {pages}|{}",
                joined(fields)
            )
        }
        (RouteAsk::Get { id, from }, _) => match routes.iter().find(|r| r.id == *id) {
            Some(route) => {
                let points: Vec<String> = route
                    .points
                    .iter()
                    .skip(*from)
                    .take(POINTS_PAGE)
                    .map(|(x, y, icon)| format!("{x},{y},{icon}"))
                    .collect();
                format!(
                    "{ROUTE_ANSWER} {serial} {kind} 1 {id} {from}|{}",
                    joined(vec![points.join(" ")])
                )
            }
            None => format!(
                "{ROUTE_ANSWER} {serial} {kind} 0 0 0|{}",
                refusal_text(&RouteRefusal::Unknown)
            ),
        },
        (_, Ok(id)) => {
            let fields = routes
                .iter()
                .filter(|r| r.id == id)
                .map(route_field)
                .collect();
            format!(
                "{ROUTE_ANSWER} {serial} {kind} 1 {id} {count}|{}",
                joined(fields)
            )
        }
        (_, Err(refusal)) => format!(
            "{ROUTE_ANSWER} {serial} {kind} 0 0 {count}|{}",
            refusal_text(&refusal)
        ),
    }
}

/// The answer to `offers`.
pub(super) fn offers_line(offers: &[RouteOffer], serial: u32) -> String {
    let fields = offers.iter().map(offer_field).collect();
    format!(
        "{ROUTE_ANSWER} {serial} offers 1 {} 0|{}",
        offers.len(),
        joined(fields)
    )
}

/// The line that tells a player of a new offer.
pub(super) fn offer_line(offers: &[RouteOffer], offer: u16, serial: u32) -> String {
    let fields = offers
        .iter()
        .filter(|o| o.id == offer)
        .map(offer_field)
        .collect();
    format!(
        "{ROUTE_ANSWER} {serial} offer 1 {offer} {}|{}",
        offers.len(),
        joined(fields)
    )
}

/// The answer to `decline`.
pub(super) fn decline_line(
    offers: &[RouteOffer],
    offer: u16,
    result: Result<(), RouteRefusal>,
    serial: u32,
) -> String {
    let count = offers.len();
    match result {
        Ok(()) => format!("{ROUTE_ANSWER} {serial} decline 1 {offer} {count}|"),
        Err(refusal) => format!(
            "{ROUTE_ANSWER} {serial} decline 0 0 {count}|{}",
            refusal_text(&refusal)
        ),
    }
}

/// The answer to `share`.
pub(super) fn share_line(id: u16, result: Result<String, RouteRefusal>, serial: u32) -> String {
    match result {
        Ok(text) => format!("{ROUTE_ANSWER} {serial} share 1 {id} 0|{text}"),
        Err(refusal) => format!(
            "{ROUTE_ANSWER} {serial} share 0 0 0|{}",
            refusal_text(&refusal)
        ),
    }
}

impl SimWorld {
    fn next_hidden_serial(&mut self) -> u32 {
        self.preset_serial = self.preset_serial.wrapping_add(1);
        self.preset_serial
    }

    /// A `!route` line of player `sender`.
    pub(super) fn route_line(
        &mut self,
        sender: Entity,
        connection: &ConnectionRef,
        ask: Result<RouteAsk, String>,
    ) -> GmChat {
        let ask = match ask {
            // Only a hand-typed line reads wrong: the usage, as a GM answer.
            Err(usage) => {
                self.answer_gm_chat(connection, vec![usage]);
                return GmChat::Answered;
            }
            Ok(ask) => ask,
        };
        let serial = self.next_hidden_serial();
        let line = match ask {
            RouteAsk::Share { id, ref to } => self.share_route(sender, id, to, serial),
            _ => {
                let Some(mut player) = self.world.get_mut::<Player>(sender) else {
                    return GmChat::Answered;
                };
                let player = &mut *player;
                match ask {
                    RouteAsk::Offers => Some(offers_line(&player.route_offers, serial)),
                    RouteAsk::Decline { offer } => {
                        let at = player.route_offers.iter().position(|o| o.id == offer);
                        let result = match at {
                            Some(at) => {
                                player.route_offers.remove(at);
                                Ok(())
                            }
                            None => Err(RouteRefusal::UnknownOffer),
                        };
                        Some(decline_line(&player.route_offers, offer, result, serial))
                    }
                    RouteAsk::List { .. } | RouteAsk::Get { .. } => {
                        Some(answer_line(&player.map_routes, &ask, Ok(0), serial))
                    }
                    _ => {
                        let result = if let RouteAsk::Accept { offer } = ask {
                            accept_offer(&mut player.map_routes, &mut player.route_offers, offer)
                        } else {
                            change_routes(&mut player.map_routes, &ask)
                        };
                        if result.is_ok() {
                            tracing::info!(
                                entity = player.number,
                                kind = ask.kind(),
                                routes = player.map_routes.len(),
                                "map route changed"
                            );
                        }
                        Some(answer_line(&player.map_routes, &ask, result, serial))
                    }
                }
            }
        };
        if let Some(line) = line {
            self.answer_hidden(connection, line);
        }
        GmChat::Answered
    }

    /// Offers a copy of route `id` of `sender` to the player of this sim named `to`, and tells
    /// that player; the answer line for `sender`.
    fn share_route(&mut self, sender: Entity, id: u16, to: &str, serial: u32) -> Option<String> {
        let (from, route) = {
            let player = self.world.get::<Player>(sender)?;
            let route = player.map_routes.iter().find(|r| r.id == id).cloned();
            (player.name.clone(), route)
        };
        let result = (|| {
            let route = route.ok_or(RouteRefusal::Unknown)?;
            if route.points.len() < 2 {
                return Err(RouteRefusal::Empty);
            }
            let target = self
                .player_named(to)
                .ok_or_else(|| RouteRefusal::NoPlayer(to.to_owned()))?;
            if target == sender {
                return Err(RouteRefusal::Oneself);
            }
            let mut receiver = self
                .world
                .get_mut::<Player>(target)
                .ok_or_else(|| RouteRefusal::NoPlayer(to.to_owned()))?;
            let their_name = receiver.name.clone();
            let offer = add_offer(&mut receiver.route_offers, &from, &route)
                .map_err(|_| RouteRefusal::TheirOffersFull(their_name.clone()))?;
            let told = offer_line(&receiver.route_offers, offer, serial);
            let their_connection = receiver.connection.clone();
            tracing::info!(route = id, to = %their_name, "map route shared");
            self.answer_hidden(&their_connection, told);
            Ok(format!("Shared {} with {their_name}.", route.name))
        })();
        Some(share_line(id, result, serial))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(name: &str) -> RouteAsk {
        RouteAsk::New {
            color: 2,
            looped: false,
            name: name.to_owned(),
        }
    }

    fn pts(id: u16, start: usize, points: &[(i32, i32)]) -> RouteAsk {
        RouteAsk::Points {
            id,
            start,
            points: points.iter().map(|&(x, y)| (x, y, 0)).collect(),
        }
    }

    #[test]
    fn route_lines_read() {
        assert_eq!(read_route("hello"), None);
        assert_eq!(read_route("!marker list 1"), None);
        assert_eq!(read_route("!route"), Some(Ok(RouteAsk::List { page: 1 })));
        assert_eq!(
            read_route(" !Route list 2 "),
            Some(Ok(RouteAsk::List { page: 2 }))
        );
        assert_eq!(
            read_route("!route get 3 50"),
            Some(Ok(RouteAsk::Get { id: 3, from: 50 }))
        );
        assert_eq!(
            read_route("!route new 2 0  Iron   run "),
            Some(Ok(new("Iron run")))
        );
        assert_eq!(
            read_route("!route set 4 7 1 0 Chests"),
            Some(Ok(RouteAsk::Set {
                id: 4,
                color: 7,
                looped: true,
                shown: false,
                name: "Chests".to_owned()
            }))
        );
        assert_eq!(
            read_route("!route show 4 1"),
            Some(Ok(RouteAsk::Show { id: 4, shown: true }))
        );
        assert_eq!(
            read_route("!route pts 4 18 10,20 30,-40"),
            Some(Ok(pts(4, 18, &[(10, 20), (30, -40)])))
        );
        assert_eq!(read_route("!route pts 4 0"), Some(Ok(pts(4, 0, &[]))));
        assert_eq!(
            read_route("!route del 4"),
            Some(Ok(RouteAsk::Delete { id: 4 }))
        );
        assert_eq!(
            read_route("!route share 4 Some Body"),
            Some(Ok(RouteAsk::Share {
                id: 4,
                to: "Some Body".to_owned()
            }))
        );
        assert_eq!(read_route("!route offers"), Some(Ok(RouteAsk::Offers)));
        assert_eq!(
            read_route("!route accept 2"),
            Some(Ok(RouteAsk::Accept { offer: 2 }))
        );
        assert_eq!(
            read_route("!route decline 2"),
            Some(Ok(RouteAsk::Decline { offer: 2 }))
        );
        for wrong in [
            "!route new 2 yes Name",
            "!route set 4 7 1 Chests",
            "!route show 4 2",
            "!route pts 4 0 10;20",
            "!route pts 4 0 10,x",
            "!route get 4",
            "!route del",
            "!route share 4",
            "!route offers 2",
            "!route accept",
            "!route fly",
            "!route list two",
        ] {
            assert_eq!(
                read_route(wrong),
                Some(Err(ROUTE_USAGE.to_owned())),
                "{wrong}"
            );
        }
    }

    #[test]
    fn a_full_pts_line_fits_in_a_chat_line() {
        // The client sends 12 waypoints a line; the biggest still fits in 256 characters, a
        // budget well under what a chat line carries.
        const LINE_BUDGET_CHARS: usize = 256;
        let points = vec![format!("{MAP_EXTENT},{MAP_EXTENT},{MARKER_ICONS}"); 12].join(" ");
        let line = format!("!route pts 65535 84 {points}");
        assert!(line.chars().count() <= LINE_BUDGET_CHARS, "{}", line.len());
    }

    #[test]
    fn waypoints_carry_icons() {
        let ask = |line: &str| read_route(line).expect("a route line");
        assert_eq!(
            ask("!route pts 3 0 10,20,4 30,40 50,60,0"),
            Ok(RouteAsk::Points {
                id: 3,
                start: 0,
                points: vec![(10, 20, 4), (30, 40, 0), (50, 60, 0)],
            })
        );
        let past = format!("!route pts 3 0 10,20,{}", MARKER_ICONS + 1);
        assert!(ask(&past).is_err(), "an icon past the list");
        assert!(ask("!route pts 3 0 10,20,1,2").is_err(), "four numbers");

        let mut routes = Vec::new();
        change_routes(&mut routes, &new("Chests")).expect("made");
        let points = RouteAsk::Points {
            id: 1,
            start: 0,
            points: vec![(10, 20, 4), (30, 40, 0)],
        };
        change_routes(&mut routes, &points).expect("saved");
        assert_eq!(
            answer_line(&routes, &RouteAsk::Get { id: 1, from: 0 }, Ok(0), 3),
            "[Route] 3 get 1 1 0|10,20,4 30,40,0|"
        );
    }

    #[test]
    fn routes_are_made_changed_and_removed() {
        let mut routes = Vec::new();
        assert_eq!(change_routes(&mut routes, &new("One")), Ok(1));
        assert_eq!(change_routes(&mut routes, &new("Two")), Ok(2));
        assert!(routes[0].shown, "a new route is drawn");
        assert_eq!(
            change_routes(&mut routes, &RouteAsk::Delete { id: 1 }),
            Ok(1)
        );
        // The lowest free id comes back, and the list stays by id.
        assert_eq!(change_routes(&mut routes, &new("Three")), Ok(1));
        assert_eq!(routes.iter().map(|r| r.id).collect::<Vec<_>>(), [1, 2]);

        let set = RouteAsk::Set {
            id: 2,
            color: 7,
            looped: true,
            shown: false,
            name: " Chest  loop ".to_owned(),
        };
        assert_eq!(change_routes(&mut routes, &set), Ok(2));
        let two = &routes[1];
        assert_eq!(
            (two.color, two.looped, two.shown, two.name.as_str()),
            (7, true, false, "Chest loop")
        );
        let show = RouteAsk::Show { id: 2, shown: true };
        assert_eq!(change_routes(&mut routes, &show), Ok(2));
        assert!(routes[1].shown);

        // Waypoints in parts, then cut back.
        let first: Vec<(i32, i32)> = (0..18).map(|n| (n, n)).collect();
        assert_eq!(change_routes(&mut routes, &pts(2, 0, &first)), Ok(2));
        assert_eq!(change_routes(&mut routes, &pts(2, 18, &[(50, 60)])), Ok(2));
        assert_eq!(routes[1].points.len(), 19);
        assert_eq!(routes[1].points[18], (50, 60, 0));
        assert_eq!(change_routes(&mut routes, &pts(2, 2, &[(1, 1)])), Ok(2));
        assert_eq!(routes[1].points, [(0, 0, 0), (1, 1, 0), (1, 1, 0)]);
        assert_eq!(change_routes(&mut routes, &pts(2, 0, &[])), Ok(2));
        assert!(routes[1].points.is_empty());

        let refused = |routes: &mut Vec<PlayerMapRoute>, ask: RouteAsk| {
            change_routes(routes, &ask).expect_err("refused")
        };
        assert_eq!(
            refused(&mut routes, pts(2, 1, &[(1, 1)])),
            RouteRefusal::Gap,
            "a start past the end"
        );
        let many: Vec<(i32, i32)> = vec![(1, 1); MAX_POINTS + 1];
        assert_eq!(refused(&mut routes, pts(2, 0, &many)), RouteRefusal::Points);
        assert_eq!(
            refused(&mut routes, pts(2, 0, &[(-1, 0)])),
            RouteRefusal::Place
        );
        assert_eq!(refused(&mut routes, pts(9, 0, &[])), RouteRefusal::Unknown);
        assert_eq!(refused(&mut routes, new("a|b")), RouteRefusal::Name);
        assert_eq!(
            refused(
                &mut routes,
                RouteAsk::New {
                    color: MARKER_COLORS,
                    looped: false,
                    name: "x".to_owned()
                }
            ),
            RouteRefusal::Color
        );
        while routes.len() < MAX_ROUTES {
            change_routes(&mut routes, &new("More")).expect("room");
        }
        assert_eq!(refused(&mut routes, new("Full")), RouteRefusal::Full);
    }

    #[test]
    fn offers_are_taken_or_full() {
        let route = PlayerMapRoute {
            id: 7,
            name: "Iron run".to_owned(),
            color: 3,
            looped: true,
            shown: false,
            points: vec![(1, 2, 3), (3, 4, 0)],
        };
        let mut offers = Vec::new();
        assert_eq!(add_offer(&mut offers, "Ann", &route), Ok(1));
        assert_eq!(add_offer(&mut offers, "Bob", &route), Ok(2));
        assert_eq!(
            offer_line(&offers, 2, 5),
            "[Route] 5 offer 1 2 2|2,3,2,Bob,Iron run|"
        );
        assert_eq!(
            offers_line(&offers, 6),
            "[Route] 6 offers 1 2 0|1,3,2,Ann,Iron run|2,3,2,Bob,Iron run|"
        );
        let mut routes = Vec::new();
        change_routes(&mut routes, &new("Mine")).expect("made");
        assert_eq!(accept_offer(&mut routes, &mut offers, 1), Ok(2));
        assert_eq!(offers.len(), 1);
        assert!(routes[1].shown, "an accepted route is drawn");
        assert_eq!(routes[1].points, route.points);
        assert_eq!(
            accept_offer(&mut routes, &mut offers, 1),
            Err(RouteRefusal::UnknownOffer)
        );
        while offers.len() < MAX_OFFERS {
            add_offer(&mut offers, "Cy", &route).expect("room");
        }
        assert!(matches!(
            add_offer(&mut offers, "Dee", &route),
            Err(RouteRefusal::TheirOffersFull(_))
        ));
    }

    #[test]
    fn answers_list_get_and_changes() {
        let mut routes = Vec::new();
        for n in 0..12 {
            change_routes(&mut routes, &new(&format!("R{n}"))).expect("made");
        }
        assert_eq!(
            answer_line(&routes, &RouteAsk::List { page: 2 }, Ok(0), 7),
            "[Route] 7 list 1 2 2|11,2,0,1,0,R10|12,2,0,1,0,R11|"
        );
        assert_eq!(
            answer_line(&[], &RouteAsk::List { page: 1 }, Ok(0), 8),
            "[Route] 8 list 1 1 1|"
        );
        let points: Vec<(i32, i32)> = (0..60).map(|n| (n, 100 + n)).collect();
        change_routes(&mut routes, &pts(3, 0, &points[..18])).expect("part");
        change_routes(&mut routes, &pts(3, 18, &points[18..])).expect("part");
        let get = answer_line(&routes, &RouteAsk::Get { id: 3, from: 50 }, Ok(0), 9);
        assert!(
            get.starts_with("[Route] 9 get 1 3 50|50,150,0 51,151,0 "),
            "{get}"
        );
        assert!(get.ends_with(" 59,159,0|"), "{get}");
        assert_eq!(
            answer_line(&routes, &RouteAsk::Get { id: 99, from: 0 }, Ok(0), 10),
            "[Route] 10 get 0 0 0|That route is gone."
        );
        let ask = RouteAsk::Show {
            id: 3,
            shown: false,
        };
        let result = change_routes(&mut routes, &ask);
        assert_eq!(
            answer_line(&routes, &ask, result, 11),
            "[Route] 11 show 1 3 12|3,2,0,0,60,R2|"
        );
        let del = RouteAsk::Delete { id: 3 };
        let result = change_routes(&mut routes, &del);
        assert_eq!(
            answer_line(&routes, &del, result, 12),
            "[Route] 12 del 1 3 11|"
        );
        let result = change_routes(&mut routes, &del);
        assert_eq!(
            answer_line(&routes, &del, result, 13),
            "[Route] 13 del 0 0 11|That route is gone."
        );
        assert_eq!(
            share_line(4, Ok("Shared Iron run with Bob.".to_owned()), 14),
            "[Route] 14 share 1 4 0|Shared Iron run with Bob."
        );
        assert_eq!(
            share_line(4, Err(RouteRefusal::NoPlayer("Zed".to_owned())), 15),
            "[Route] 15 share 0 0 0|Zed is not nearby to share with."
        );
        assert_eq!(
            decline_line(&[], 2, Ok(()), 16),
            "[Route] 16 decline 1 2 0|"
        );
    }
}
