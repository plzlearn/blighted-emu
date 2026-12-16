// SPDX-License-Identifier: AGPL-3.0-or-later
//! `old-client-bot swarm` (M5 spec section 11): many bots log in, walk from where they appear to
//! their own lane and then back and forth across the start line, which the operator puts on a
//! `sim` border. Each bot follows the ground of the world file. The checks read what each bot saw
//! of itself, and the handoffs, refused moves and tick times from the metrics of every sim. With
//! `block_toggle`, each bot also changes its block that often, and every bot times how fast it sees
//! the others' changes ([`crate::sync`]): the action-to-visible delay of the player replication.
//! A bot must appear near its start line: new characters appear at the world director's start
//! positions. A bot that dies asks to respawn after the retail wait and walks back to its lane.
//! A new character that starts in the tutorial (ProjectNP's director) leaves it first, as a play
//! bot does, and walks from where it enters the open world.

use std::sync::Arc;
use std::time::{Duration, Instant};

use nw_carrier::MESSAGE_CHANNEL;
use nw_messages::{ClientFacetMsg, ClientKey, FacetHeader, InputDevice, WorldPosition};
use nw_reflect::REGISTRATION_STATUS_AUTHORIZED;
use nw_sim_core::{Ground, Position, TUTORIAL_START};
use reqwest::Client;

use crate::bot_error::BotError;
use crate::crossing_state::CrossingCheck;
use crate::fleet::{
    BOTS_CONNECTED, BOTS_REGISTERED, BUNDLES_STEADY, BundleClock, FleetBot, FleetRun,
    FleetSettings, NewBot, NewClient, error_kinds, p99, ratio, run_fleet,
};
use crate::hunt::send_input;
use crate::pair::Check;
use crate::pair::INPUT_CHANNEL;
use crate::play::{CALL_COMPONENT, FIRST_LINE_DELAY, LEAVE_FLAG, LEVEL_CHANGE_WAIT};
use crate::record_walk::{Mover, WalkGround};
use crate::rep::RepClient;
use crate::respawn::{RETAIL_RESPAWN_WAIT, respawn_request};
use crate::route::{MAX_ROUTE_DURATION, Route, RouteError};
use crate::sync::{SyncProbe, SyncTrack, quantile};
use crate::udp::RepOutcome;
use crate::view::SyncView;
use tokio::sync::watch;

/// Check: every bot appeared within [`SwarmSettings::start_range_m`] of a start.
pub const BOTS_NEAR_LINE: &str = "every bot began near a start line";
/// Check: every bot crossed the start line at least `min_crossings` times.
pub const BOTS_CROSSED: &str = "every bot crossed the sim border often enough";
/// Check: every bot kept its health, its running quest steps and its group over each sim
/// crossing ([`crate::crossing_state`]).
pub const BOTS_KEPT_STATE: &str =
    "every bot kept its health, quest steps and group over each crossing";
/// Check: every own position of every bot was on its route.
pub const BOTS_ON_ROUTE: &str = "every bot stayed on its route";
/// Check: enough handoffs, and none refused or late.
pub const HANDOFFS_DONE: &str = "enough handoffs and none failed";
/// Check: 99 % of the handoffs took at most one tick.
pub const HANDOFFS_FAST: &str = "handoff p99 within one tick";
/// Check: every bot got at least [`MIN_BUNDLE_SHARE`] of its bundles.
pub const BUNDLES_ARRIVED: &str = "every bot got 99 % of its bundles";
/// Share of the own bundles (one per tick) that must arrive (M5 load spec section 7.3).
pub const MIN_BUNDLE_SHARE: f64 = 0.99;
/// Check: 99 % of the others' block changes were seen within `max_sync_latency`.
pub const SYNC_FAST: &str = "action-to-visible p99 within its limit";
/// The quantiles the summary gives of the action-to-visible delays.
const MEDIAN: f64 = 0.5;
const P99: f64 = 0.99;

/// What the swarm needs besides the clients and the ground.
#[derive(Debug, Clone, PartialEq)]
pub struct SwarmSettings {
    /// The bots and how they log in.
    pub fleet: FleetSettings,
    /// Lanes are spread this far north and south of the start, in metres.
    pub lane_spread_m: f32,
    /// Bots walk this far east and west of the start line, in metres.
    pub swing_m: f32,
    /// Walking speed, in metres per second.
    pub speed_mps: f32,
    /// Fewest crossings of the start line per bot.
    pub min_crossings: u32,
    /// Longest gap between two own bundles.
    pub max_bundle_gap: Duration,
    /// Largest distance of an own position from the route, in metres.
    pub path_tolerance_m: f32,
    /// The director's start positions, east and north, in metres; their x are sim borders.
    pub starts: Vec<[f32; 2]>,
    /// Each bot changes its block this often, and the action-to-visible delays are measured.
    pub block_toggle: Option<Duration>,
    /// The longest p99 action-to-visible delay.
    pub max_sync_latency: Duration,
}

impl SwarmSettings {
    /// How near a start a bot must appear: the farthest point of a route from its start, so the
    /// walk to its lane is short.
    pub fn start_range_m(&self) -> f32 {
        self.lane_spread_m + self.swing_m
    }
}

/// What one bot saw.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BotReport {
    /// Registration status 0.
    pub registered: bool,
    /// The server closed the connection.
    pub closed: bool,
    /// How far from its start line it first saw itself, in metres.
    pub start_distance_m: Option<f32>,
    /// Crossings of the start line.
    pub crossings: u32,
    /// Longest gap between two own bundles.
    pub max_gap: Duration,
    /// Largest distance of an own position from the route, in metres.
    pub worst_off_route_m: f32,
    /// Own bundles that arrived.
    pub bundles_received: u64,
    /// Own bundles that the ticks from the first one to the end of the run hold.
    pub bundles_expected: u64,
    /// The delays from another bot's block change to its sight in this bot's bundles.
    pub sync_delays: Vec<Duration>,
    /// The crossings whose own state the bot compared ([`crate::crossing_state`]).
    pub crossings_checked: u32,
    /// The differences of its own state over its crossings, in words.
    pub state_changes: Vec<String>,
    /// Its respawn requests.
    pub respawns: u32,
    /// Why the bot could not run, if it could not.
    pub error: Option<String>,
}

/// Every bot and the sim totals of the run.
pub type SwarmReport = FleetRun<BotReport>;

impl SwarmReport {
    /// Every check, in order (M5 spec section 11.3).
    pub fn checks(&self, settings: &SwarmSettings) -> Vec<Check> {
        let all =
            |rule: &dyn Fn(&BotReport) -> bool| !self.bots.is_empty() && self.bots.iter().all(rule);
        let wanted = settings.fleet.bots as f64 * f64::from(settings.min_crossings);
        let mut checks = vec![
            Check {
                name: BOTS_REGISTERED,
                passed: self.bots.len() == settings.fleet.bots && all(&|bot| bot.registered),
            },
            Check {
                name: BOTS_NEAR_LINE,
                passed: all(&|bot| {
                    bot.start_distance_m
                        .is_some_and(|distance| distance <= settings.start_range_m())
                }),
            },
            Check {
                name: BOTS_CROSSED,
                passed: all(&|bot| bot.crossings >= settings.min_crossings),
            },
            Check {
                name: BOTS_KEPT_STATE,
                passed: all(&|bot| bot.state_changes.is_empty()),
            },
            Check {
                name: BOTS_ON_ROUTE,
                passed: all(&|bot| bot.worst_off_route_m <= settings.path_tolerance_m),
            },
            Check {
                name: BOTS_CONNECTED,
                passed: all(&|bot| !bot.closed),
            },
            Check {
                name: BUNDLES_STEADY,
                passed: all(&|bot| bot.max_gap <= settings.max_bundle_gap),
            },
            Check {
                name: HANDOFFS_DONE,
                passed: self.sims.moved >= wanted && self.sims.failed == 0.0,
            },
            Check {
                name: HANDOFFS_FAST,
                passed: p99(self.sims.handoffs_within_tick, self.sims.handoffs),
            },
            Check {
                name: BUNDLES_ARRIVED,
                passed: all(&|bot| {
                    bot.bundles_expected > 0
                        && bot.bundles_received as f64
                            >= bot.bundles_expected as f64 * MIN_BUNDLE_SHARE
                }),
            },
        ];
        if settings.block_toggle.is_some() {
            checks.push(Check {
                name: SYNC_FAST,
                passed: quantile(&self.sync_delays(), P99)
                    .is_some_and(|p99| p99 <= settings.max_sync_latency),
            });
        }
        checks.extend(
            self.sims
                .checks(self.unread_metrics, &settings.fleet.metrics_urls),
        );
        checks
    }

    /// Every action-to-visible delay of every bot.
    fn sync_delays(&self) -> Vec<Duration> {
        self.bots
            .iter()
            .flat_map(|bot| bot.sync_delays.iter().copied())
            .collect()
    }

    /// Whether every check passed.
    pub fn passed(&self, settings: &SwarmSettings) -> bool {
        self.checks(settings).iter().all(|check| check.passed)
    }

    /// How many bots stopped with each error, by error text.
    pub fn error_kinds(&self) -> std::collections::BTreeMap<&str, usize> {
        error_kinds(self.bots.iter().filter_map(|bot| bot.error.as_deref()))
    }

    /// One line of numbers for the operator.
    pub fn summary(&self) -> String {
        let worst_gap = self.bots.iter().map(|bot| bot.max_gap).max();
        let worst_share = self
            .bots
            .iter()
            .map(|bot| ratio(bot.bundles_received as f64, bot.bundles_expected as f64))
            .fold(1.0, f64::min);
        let fewest = self.bots.iter().map(|bot| bot.crossings).min();
        let farthest = self
            .bots
            .iter()
            .filter_map(|bot| bot.start_distance_m)
            .fold(0.0, f32::max);
        let respawns: u32 = self.bots.iter().map(|bot| bot.respawns).sum();
        let errors = self.bots.iter().filter(|bot| bot.error.is_some()).count();
        let checked: u32 = self.bots.iter().map(|bot| bot.crossings_checked).sum();
        let changes: Vec<&str> = self
            .bots
            .iter()
            .flat_map(|bot| bot.state_changes.iter().map(String::as_str))
            .collect();
        let delays = self.sync_delays();
        let millis = |share| quantile(&delays, share).unwrap_or_default().as_millis();
        format!(
            "bots {}, failed to start {errors}, farthest from a start {farthest:.0} m, respawns \
             {respawns}, fewest crossings {}, worst bundle gap {} ms, \
             fewest bundles {worst_share:.4}, handoffs {} (failed {}), within one tick: handoffs \
             {:.4}, ticks {:.4}, action-to-visible p50 {} ms p99 {} ms ({} samples), \
             crossings state-checked {checked}, state changes {} {:?}",
            self.bots.len(),
            fewest.unwrap_or_default(),
            worst_gap.unwrap_or_default().as_millis(),
            self.sims.moved,
            self.sims.failed,
            ratio(self.sims.handoffs_within_tick, self.sims.handoffs),
            ratio(self.sims.ticks_within_tick, self.sims.ticks),
            millis(MEDIAN),
            millis(P99),
            delays.len(),
            changes.len(),
            changes,
        )
    }
}

/// The route of bot `n` of `bots`, east and north of the start: from `from`, where the bot
/// appears, to its lane north or south of the start, then west and east of the start line, long
/// enough for `duration` at `speed_mps`.
///
/// # Errors
///
/// Returns [`RouteError`] for numbers that cannot be walked.
pub fn bot_route(
    from: [f32; 2],
    n: usize,
    bots: usize,
    lane_spread_m: f32,
    swing_m: f32,
    speed_mps: f32,
    duration: Duration,
) -> Result<Route, RouteError> {
    let lane = if bots > 1 {
        -lane_spread_m + 2.0 * lane_spread_m * n as f32 / (bots - 1) as f32
    } else {
        0.0
    };
    let walk_m = speed_mps * duration.as_secs_f32();
    let legs = (walk_m / (2.0 * swing_m)).ceil() as usize + 1;
    let mut points = vec![from, [0.0, lane]];
    for leg in 0..legs {
        let side = if leg % 2 == 0 { -swing_m } else { swing_m };
        points.push([side, lane]);
    }
    Route::new(points, speed_mps)
}

/// Where a bot walks to: the route offset from `start` after `walked`, on the ground where the
/// level has a height, else at `fallback_z`.
pub fn target(
    route: &Route,
    start: [f32; 2],
    fallback_z: f32,
    walked: Duration,
    ground: &(impl Ground + ?Sized),
) -> Position {
    let [east, north] = route.offset_at(walked);
    let (x, y) = (start[0] + east, start[1] + north);
    let z = ground.height_at(x, y).unwrap_or(fallback_z);
    Position { x, y, z }
}

/// The start of `starts` nearest to `position`.
pub fn nearest_start(starts: &[[f32; 2]], position: WorldPosition) -> Option<[f32; 2]> {
    let distance = |start: &[f32; 2]| (start[0] - position.x).hypot(start[1] - position.y);
    starts
        .iter()
        .copied()
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
}

/// The numbers one bot collects from its own positions, against the start.
#[derive(Debug, Clone, PartialEq)]
pub struct BotTrack {
    start: [f32; 2],
    east_of_start: Option<bool>,
    clock: BundleClock,
    crossings: u32,
    worst_off_route_m: f32,
}

impl BotTrack {
    /// A bot that saw nothing yet; crossings count against the x of `start`.
    pub const fn new(start: [f32; 2]) -> Self {
        Self {
            start,
            east_of_start: None,
            clock: BundleClock::new(),
            crossings: 0,
            worst_off_route_m: 0.0,
        }
    }

    /// New own positions that arrived `since` the registration: the bundles and the places.
    pub fn saw(&mut self, route: &Route, positions: &[WorldPosition], since: Duration) {
        self.saw_bundles(positions.len(), since);
        for position in positions {
            self.stood_at(route, [position.x, position.y]);
        }
    }

    /// `count` own bundles arrived `since` the registration.
    pub fn saw_bundles(&mut self, count: usize, since: Duration) {
        self.clock.saw(count, since);
    }

    /// The bot stood at `at` (east, north): its distance off `route` and its crossings of the
    /// start line.
    pub fn stood_at(&mut self, route: &Route, at: [f32; 2]) {
        let offset = [at[0] - self.start[0], at[1] - self.start[1]];
        self.worst_off_route_m = self.worst_off_route_m.max(route.distance_to(offset));
        let east = at[0] > self.start[0];
        if self.east_of_start.is_some_and(|before| before != east) {
            self.crossings += 1;
        }
        self.east_of_start = Some(east);
    }

    /// The server moved the bot (a respawn): the move is no crossing.
    pub const fn moved_by_server(&mut self) {
        self.east_of_start = None;
    }

    /// When the own bundles came.
    pub const fn clock(&self) -> &BundleClock {
        &self.clock
    }
}

/// One bot during its run. Its route and its start line come from where it first sees itself.
struct Bot {
    settings: Arc<SwarmSettings>,
    n: usize,
    ground: Arc<dyn Ground + Send + Sync>,
    /// Its walk: every input record ([`Mover`]), from the last own place the server sent, so
    /// its crossings are the server's places of its body.
    mover: Mover,
    view: SyncView,
    walk: Option<Walk>,
    /// The block changes of every bot of the run.
    probe: Arc<SyncProbe>,
    /// What it saw of the others' blocks.
    sync: SyncTrack,
    /// It holds block, and when it changes it next.
    blocking: bool,
    next_toggle: Option<Duration>,
    /// Its own state over its crossings.
    state: CrossingCheck,
    life: Revival,
    /// How far from its start line it first saw itself, in metres.
    start_distance_m: Option<f32>,
    /// Its leave of the tutorial, where a new character starts.
    tutorial: TutorialLeave,
    /// Where it last saw itself.
    last_own: Option<WorldPosition>,
}

/// Radius around [`TUTORIAL_START`], in metres, of the tutorial level: the ship and the island
/// to its exit (`TUTORIAL_EXIT` is 640 m south of the start). Every open-world start is
/// thousands of metres from there.
const TUTORIAL_AREA_M: f32 = 1500.0;

/// Whether a bot that sees itself at `position` is in the tutorial.
fn in_tutorial(position: WorldPosition) -> bool {
    let (dx, dy) = (position.x - TUTORIAL_START.x, position.y - TUTORIAL_START.y);
    dx.hypot(dy) <= TUTORIAL_AREA_M
}

/// Where a bot is with the tutorial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum TutorialLeave {
    /// It never saw itself in the tutorial.
    #[default]
    NotThere,
    /// It first saw itself in the tutorial at this time.
    Seen(Duration),
    /// It asked to leave; the open world is loaded by this time.
    Leaving(Duration),
}

impl TutorialLeave {
    /// Whether a bot that sees itself outside the tutorial at `since` may start its walk there:
    /// not while the level change it asked for is under way.
    fn walks(self, since: Duration) -> bool {
        match self {
            Self::NotThere | Self::Seen(_) => true,
            Self::Leaving(until) => since >= until,
        }
    }

    /// The state of a bot that sees itself in the tutorial at `since`: seen from then on the
    /// first time, and again when a leave brought it nowhere.
    fn in_tutorial_at(self, since: Duration) -> Self {
        match self {
            Self::NotThere => Self::Seen(since),
            Self::Leaving(until) if since >= until => Self::Seen(since),
            other => other,
        }
    }

    /// Whether a bot that first saw itself in the tutorial asks to leave at `since`: once the
    /// sim takes the leave, after the first time sync (play's first-line wait).
    fn leaves_at(self, since: Duration) -> bool {
        matches!(self, Self::Seen(at) if since.saturating_sub(at) >= FIRST_LINE_DELAY)
    }
}

/// What a bot does about its own death in a tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LifeStep {
    /// It lives: it walks.
    Alive,
    /// It is dead and waits.
    Dead,
    /// It is dead and asks to respawn now.
    AskRespawn,
    /// It lives again after a death: it walks to its lane from where the server put it.
    LivesAgain,
}

/// A bot's deaths: it asks to respawn [`RETAIL_RESPAWN_WAIT`] after it saw itself dead, and
/// again after each further wait while no respawn comes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Revival {
    /// When it saw itself dead, or last asked to respawn.
    dead_since: Option<Duration>,
    respawns: u32,
}

impl Revival {
    /// The step of a bot that is `dead` (or not) `since` the registration.
    fn step(&mut self, dead: bool, since: Duration) -> LifeStep {
        if !dead {
            return match self.dead_since.take() {
                Some(_) => LifeStep::LivesAgain,
                None => LifeStep::Alive,
            };
        }
        let died = *self.dead_since.get_or_insert(since);
        if since.saturating_sub(died) < RETAIL_RESPAWN_WAIT {
            return LifeStep::Dead;
        }
        self.dead_since = Some(since);
        self.respawns += 1;
        LifeStep::AskRespawn
    }
}

impl Bot {
    /// The walk of a bot that first sees itself at `first` at `since`: its route from the start
    /// nearest to it; `None` with no start.
    fn first_walk(
        &mut self,
        first: WorldPosition,
        since: Duration,
    ) -> Result<Option<Walk>, RouteError> {
        let settings = &*self.settings;
        let Some(start) = nearest_start(&settings.starts, first) else {
            return Ok(None);
        };
        self.start_distance_m = Some((first.x - start[0]).hypot(first.y - start[1]));
        let route = route_from(settings, self.n, [first.x - start[0], first.y - start[1]])?;
        Ok(Some(Walk {
            route,
            start,
            track: BotTrack::new(start),
            started: since,
            height: first.z(),
        }))
    }

    /// Whether it holds block at `since`: the state changes once per `block_toggle`, from a time
    /// spread by the bot's number, and the change goes on the probe.
    fn block_at(&mut self, since: Duration) -> bool {
        let Some(period) = self.settings.block_toggle else {
            return false;
        };
        let due = *self.next_toggle.get_or_insert_with(|| {
            since + period.mul_f64(self.n as f64 / self.settings.fleet.bots.max(1) as f64)
        });
        if since >= due
            && let Some(own) = self.view.own_number()
        {
            self.blocking = !self.blocking;
            self.next_toggle = Some(due + period);
            self.probe.changed(own, self.blocking, Instant::now());
        }
        self.blocking
    }
}

/// The route of a bot that has seen itself.
struct Walk {
    route: Route,
    start: [f32; 2],
    track: BotTrack,
    started: Duration,
    height: f32,
}

impl Walk {
    /// Time walked on the route at `since`. A bot without a run duration walks on: when its
    /// route is done, a new one starts where it stands.
    fn walked(
        &mut self,
        settings: &SwarmSettings,
        n: usize,
        since: Duration,
    ) -> Result<Duration, RouteError> {
        let walked = since.saturating_sub(self.started);
        if settings.fleet.duration.is_some() || walked < self.route.duration() {
            return Ok(walked);
        }
        self.route = route_from(settings, n, self.route.offset_at(walked))?;
        self.started = since;
        Ok(Duration::ZERO)
    }

    /// The server put the bot at `at` (east, north) `since` the registration: a new route from
    /// there to its lane.
    fn moved_by_server(
        &mut self,
        settings: &SwarmSettings,
        n: usize,
        at: [f32; 2],
        since: Duration,
    ) -> Result<(), RouteError> {
        self.route = route_from(settings, n, [at[0] - self.start[0], at[1] - self.start[1]])?;
        self.started = since;
        self.track.moved_by_server();
        Ok(())
    }
}

/// The route of bot `n` from `from` (east and north of its start) for the run duration, or for
/// [`UNTIL_STOPPED_ROUTE`] in a run until stopped.
fn route_from(settings: &SwarmSettings, n: usize, from: [f32; 2]) -> Result<Route, RouteError> {
    bot_route(
        from,
        n,
        settings.fleet.bots,
        settings.lane_spread_m,
        settings.swing_m,
        settings.speed_mps,
        settings.fleet.duration.unwrap_or(UNTIL_STOPPED_ROUTE),
    )
}

impl FleetBot for Bot {
    type Report = BotReport;

    fn tick(
        &mut self,
        client: &mut RepClient,
        outcome: &mut RepOutcome,
        since: Duration,
    ) -> Result<(), BotError> {
        for received in outcome.messages.drain(..) {
            // A message that does not decode is not a position; the checks miss it.
            let Ok(read) = self.view.read(&received) else {
                continue;
            };
            let now = Instant::now();
            for (entity, blocking) in read.blocks {
                self.sync.saw(&self.probe, entity, blocking, now);
            }
            if let Some(position) = read.own_position {
                self.last_own = Some(position);
                self.mover.server_place(Position {
                    x: position.x,
                    y: position.y,
                    z: position.z(),
                });
                if let Some(walk) = &mut self.walk {
                    walk.track.saw_bundles(1, since);
                }
            }
            for state in &read.own_states {
                self.state.apply(state);
            }
        }
        self.state.tick(since);
        // From its last own place, as a bot standing in the open world after the level change
        // gets no new one.
        if self.walk.is_none()
            && let Some(position) = self.last_own
        {
            if in_tutorial(position) {
                self.tutorial = self.tutorial.in_tutorial_at(since);
            } else if self.tutorial.walks(since) {
                self.walk = self.first_walk(position, since)?;
            }
        }
        if self.tutorial.leaves_at(since)
            && let Some(own) = self.view.own_number()
        {
            let leave = ClientFacetMsg::ReturnToMainWorld {
                header: FacetHeader::of(CALL_COMPONENT, own),
                flag: LEAVE_FLAG,
            };
            client.send_message(MESSAGE_CHANNEL, true, leave.type_index(), leave.encode()?)?;
            self.tutorial = TutorialLeave::Leaving(since + LEVEL_CHANGE_WAIT);
        }
        if self.walk.is_none() {
            return Ok(());
        }
        match self.life.step(self.view.own_dead(), since) {
            LifeStep::Alive => {}
            LifeStep::Dead => return Ok(()),
            LifeStep::AskRespawn => {
                self.mover.halt();
                if let Some(own) = self.view.own_number() {
                    let died_at = self.mover.place().map(|at| [at.x, at.y, at.z]);
                    let (type_index, body) = respawn_request(own, died_at)?;
                    client.send_message(INPUT_CHANNEL, true, type_index, body)?;
                }
                return Ok(());
            }
            LifeStep::LivesAgain => {
                if let (Some(walk), Some(at)) = (&mut self.walk, self.mover.place()) {
                    walk.moved_by_server(&self.settings, self.n, [at.x, at.y], since)?;
                }
            }
        }
        let blocking = self.block_at(since);
        self.mover
            .hold(if blocking { &[ClientKey::Block] } else { &[] });
        let Some(walk) = &mut self.walk else {
            return Ok(());
        };
        let walked = walk.walked(&self.settings, self.n, since)?;
        let goal = target(&walk.route, walk.start, walk.height, walked, &*self.ground);
        self.mover.go_to(goal, 0.0);
        let Some(input) = self.mover.frame(since) else {
            return Ok(());
        };
        if let Some(body) = self.mover.place() {
            // Each place in order: the state before a crossing is the one held before it.
            let before = walk.track.crossings;
            walk.track.stood_at(&walk.route, [body.x, body.y]);
            if walk.track.crossings > before {
                self.state.crossed(walk.track.crossings, since);
            }
        }
        send_input(client, &input)
    }

    fn time_sync_due(&mut self) -> Option<u64> {
        self.view.time_sync_due()
    }

    fn report(self, outcome: &RepOutcome) -> BotReport {
        let track = self
            .walk
            .map_or_else(|| BotTrack::new(NO_START), |walk| walk.track);
        let (bundles_received, bundles_expected) = track.clock.bundles(outcome.held);
        let (crossings_checked, state_changes) = self.state.finish();
        BotReport {
            registered: outcome.status == Some(REGISTRATION_STATUS_AUTHORIZED),
            closed: outcome.closed_by_server,
            crossings: track.crossings,
            max_gap: track.clock.max_gap(outcome.held),
            worst_off_route_m: track.worst_off_route_m,
            bundles_received,
            bundles_expected,
            sync_delays: self.sync.samples().to_vec(),
            crossings_checked,
            state_changes,
            respawns: self.life.respawns,
            start_distance_m: self.start_distance_m,
            error: None,
        }
    }

    fn failed(error: String) -> BotReport {
        BotReport {
            error: Some(error),
            ..BotReport::default()
        }
    }
}

/// Runs every bot and reads the sim metrics before and after.
pub async fn run_swarm(
    http: &Client,
    settings: Arc<SwarmSettings>,
    ground: WalkGround,
    new_client: NewClient,
    stop: watch::Receiver<bool>,
    report: impl FnMut(String),
) -> SwarmReport {
    let fleet = Arc::new(settings.fleet.clone());
    let probe = Arc::new(SyncProbe::default());
    let new_bot: NewBot<Bot> = Arc::new(move |n| Bot {
        settings: Arc::clone(&settings),
        n,
        ground: Arc::clone(&ground.0),
        mover: Mover::new(InputDevice::Keys, (Arc::clone(&ground.0), ground.1)),
        view: SyncView::default(),
        walk: None,
        probe: Arc::clone(&probe),
        sync: SyncTrack::default(),
        blocking: false,
        next_toggle: None,
        state: CrossingCheck::default(),
        life: Revival::default(),
        start_distance_m: None,
        tutorial: TutorialLeave::default(),
        last_own: None,
    });
    run_fleet(http, fleet, new_client, new_bot, stop, report).await
}

/// The route time of a bot that walks until stopped, then it starts the next one: half the
/// longest walk, so that the way to its lane fits as well.
const UNTIL_STOPPED_ROUTE: Duration = Duration::from_secs(MAX_ROUTE_DURATION.as_secs() / 2);

/// The start of a bot that never saw itself: its report has no bundle and fails.
const NO_START: [f32; 2] = [0.0, 0.0];

#[cfg(test)]
mod tests {
    use nw_sim_core::test_support::NoGround;

    use super::*;
    use crate::fleet::test_support::test_fleet;
    use crate::fleet::{METRICS_READ, NO_REFUSED_MOVES, SimTotals, TICKS_FAST};

    const BOTS: usize = 1000;
    const SPREAD_M: f32 = 150.0;
    const SWING_M: f32 = 20.0;
    const SPEED_MPS: f32 = 4.0;
    const DURATION: Duration = Duration::from_secs(120);
    const MIN_CROSSINGS: u32 = 4;
    const ORIGIN: f32 = 1000.0;
    const GROUND_HEIGHT: f32 = 37.5;
    const TICK: Duration = Duration::from_millis(33);
    const LONG_GAP: Duration = Duration::from_millis(400);
    const SYNC_LIMIT: Duration = Duration::from_millis(100);

    fn settings() -> SwarmSettings {
        SwarmSettings {
            fleet: test_fleet(DURATION),
            lane_spread_m: SPREAD_M,
            swing_m: SWING_M,
            speed_mps: SPEED_MPS,
            min_crossings: MIN_CROSSINGS,
            max_bundle_gap: Duration::from_millis(250),
            path_tolerance_m: 1.0,
            starts: vec![[ORIGIN, ORIGIN]],
            block_toggle: Some(Duration::from_secs(2)),
            max_sync_latency: SYNC_LIMIT,
        }
    }

    fn at(x: f32, y: f32) -> WorldPosition {
        WorldPosition::from_metres(x, y, ORIGIN).expect("finite")
    }

    struct Flat;

    impl Ground for Flat {
        fn height_at(&self, _: f32, _: f32) -> Option<f32> {
            Some(GROUND_HEIGHT)
        }
    }

    fn lanes(n: usize) -> Route {
        bot_route([0.0, 0.0], n, BOTS, SPREAD_M, SWING_M, SPEED_MPS, DURATION).expect("route")
    }

    fn until_stopped() -> SwarmSettings {
        let mut settings = settings();
        settings.fleet.duration = None;
        settings
    }

    #[test]
    fn an_until_stopped_route_can_be_built() {
        assert!(route_from(&until_stopped(), 0, [SPREAD_M, SPREAD_M]).is_ok());
    }

    #[test]
    fn an_until_stopped_bot_walks_on_after_its_route() {
        let settings = until_stopped();
        let mut walk = Walk {
            route: lanes(0),
            start: [ORIGIN, ORIGIN],
            track: BotTrack::new([ORIGIN, ORIGIN]),
            started: Duration::ZERO,
            height: GROUND_HEIGHT,
        };
        let done = walk.route.duration();
        assert_eq!(walk.walked(&settings, 0, done - TICK), Ok(done - TICK));
        let end = walk.route.offset_at(done + TICK);
        assert_eq!(walk.walked(&settings, 0, done + TICK), Ok(Duration::ZERO));
        assert_eq!(walk.started, done + TICK);
        assert_eq!(walk.route.offset_at(Duration::ZERO), end);
        assert!(walk.route.duration() > DURATION);
    }

    #[test]
    fn a_timed_bot_stops_at_its_route_end() {
        let mut walk = Walk {
            route: lanes(0),
            start: [ORIGIN, ORIGIN],
            track: BotTrack::new([ORIGIN, ORIGIN]),
            started: Duration::ZERO,
            height: GROUND_HEIGHT,
        };
        let late = walk.route.duration() * 2;
        assert_eq!(walk.walked(&settings(), 0, late), Ok(late));
        assert_eq!(walk.started, Duration::ZERO);
    }

    #[test]
    fn bot_routes_cross_the_start_line() {
        let first = lanes(0);
        let last = lanes(BOTS - 1);
        assert!(first.duration() >= DURATION);
        assert_eq!(first.offset_at(DURATION * 2)[1], -SPREAD_M);
        assert_eq!(last.offset_at(DURATION * 2)[1], SPREAD_M);
        let elsewhere = bot_route(
            [SWING_M, 3.0],
            0,
            BOTS,
            SPREAD_M,
            SWING_M,
            SPEED_MPS,
            DURATION,
        )
        .expect("route");
        assert_eq!(
            elsewhere.offset_at(Duration::ZERO),
            [SWING_M, 3.0],
            "starts where it is"
        );
        let mut track = BotTrack::new([ORIGIN, ORIGIN]);
        let steps = (DURATION.as_millis() / TICK.as_millis()) as u32;
        for step in 0..steps {
            let walked = TICK * step;
            let [east, north] = first.offset_at(walked);
            track.saw(&first, &[at(ORIGIN + east, ORIGIN + north)], walked);
        }
        assert!(track.crossings >= MIN_CROSSINGS, "{}", track.crossings);
        assert!(track.worst_off_route_m < 0.01);
        assert!(track.clock().max_gap(TICK * (steps - 1)) <= TICK);
    }

    fn single() -> Route {
        bot_route([0.0, 0.0], 0, 1, SPREAD_M, SWING_M, SPEED_MPS, DURATION).expect("route")
    }

    #[test]
    fn a_route_follows_the_ground() {
        let route = single();
        let walked = Duration::from_secs(1);
        let on_ground = target(&route, [ORIGIN, ORIGIN], ORIGIN, walked, &Flat);
        assert!((on_ground.z - GROUND_HEIGHT).abs() < 0.01);
        assert!((on_ground.x - (ORIGIN - SPEED_MPS)).abs() < 0.01);
        let no_ground = target(&route, [ORIGIN, ORIGIN], ORIGIN, walked, &NoGround);
        assert!((no_ground.z - ORIGIN).abs() < 0.01);
    }

    #[test]
    fn crossings_count_against_the_start_line_and_gaps_are_counted() {
        let route = single();
        let mut track = BotTrack::new([ORIGIN, ORIGIN]);
        track.saw(&route, &[at(ORIGIN, ORIGIN)], TICK);
        track.saw(
            &route,
            &[at(ORIGIN + 1.0, ORIGIN), at(ORIGIN - 1.0, ORIGIN)],
            TICK * 2,
        );
        track.saw(&route, &[], TICK * 3);
        track.saw(
            &route,
            &[at(ORIGIN + 2.0, ORIGIN + 5.0)],
            TICK * 2 + LONG_GAP,
        );
        assert_eq!(track.crossings, 3);
        assert_eq!(track.clock().max_gap(TICK * 2 + LONG_GAP), LONG_GAP);
        assert!((track.worst_off_route_m - 5.0).abs() < 0.01);
    }

    /// A check and the fault that must fail it alone.
    type Fault = (&'static str, fn(&mut SwarmReport));

    fn good_bot() -> BotReport {
        BotReport {
            registered: true,
            closed: false,
            crossings: MIN_CROSSINGS,
            max_gap: Duration::from_millis(100),
            worst_off_route_m: 0.5,
            bundles_received: 299,
            bundles_expected: 300,
            sync_delays: vec![Duration::from_millis(40), Duration::from_millis(70)],
            crossings_checked: MIN_CROSSINGS,
            state_changes: Vec::new(),
            respawns: 0,
            start_distance_m: Some(12.0),
            error: None,
        }
    }

    fn good_report() -> SwarmReport {
        FleetRun(client_bot::fleet::FleetRun {
            bots: vec![good_bot(), good_bot()],
            sims: SimTotals {
                moved: 8.0,
                failed: 0.0,
                handoffs_within_tick: 100.0,
                handoffs: 100.0,
                ticks_within_tick: 999.0,
                ticks: 1000.0,
                refused_moves: 0.0,
                dead_moves: 0.0,
                mob_deaths: 0.0,
            },
            unread_metrics: 0,
        })
    }

    #[test]
    fn the_swarm_checks_fail_on_each_fault() {
        let settings = settings();
        assert!(good_report().passed(&settings));
        let faults: [Fault; 15] = [
            (BOTS_REGISTERED, |report| report.bots[0].registered = false),
            (BOTS_NEAR_LINE, |report| {
                report.bots[1].start_distance_m = Some(SPREAD_M + SWING_M + 1.0);
            }),
            (BOTS_NEAR_LINE, |report| {
                report.bots[0].start_distance_m = None
            }),
            (BOTS_CROSSED, |report| report.bots[1].crossings = 1),
            (BOTS_KEPT_STATE, |report| {
                report.bots[1].state_changes = vec!["crossing 2: health 1000 -> 900".to_owned()];
            }),
            (BOTS_ON_ROUTE, |report| {
                report.bots[0].worst_off_route_m = 3.0
            }),
            (BOTS_CONNECTED, |report| report.bots[0].closed = true),
            (BUNDLES_STEADY, |report| {
                report.bots[1].max_gap = Duration::from_secs(1);
            }),
            (HANDOFFS_DONE, |report| report.sims.failed = 1.0),
            (HANDOFFS_FAST, |report| {
                report.sims.handoffs_within_tick = 90.0
            }),
            (TICKS_FAST, |report| report.sims.ticks_within_tick = 900.0),
            (NO_REFUSED_MOVES, |report| report.sims.refused_moves = 1.0),
            (METRICS_READ, |report| report.unread_metrics = 1),
            (BUNDLES_ARRIVED, |report| {
                report.bots[1].bundles_received = 290
            }),
            (SYNC_FAST, |report| {
                report.bots[0].sync_delays = vec![Duration::from_secs(1); 100];
            }),
        ];
        for (name, fault) in faults {
            let mut report = good_report();
            fault(&mut report);
            let failed: Vec<&str> = report
                .checks(&settings)
                .iter()
                .filter(|check| !check.passed)
                .map(|check| check.name)
                .collect();
            assert_eq!(failed, vec![name]);
        }
        let mut missing = good_report();
        missing.bots.pop();
        assert!(!missing.passed(&settings));
        assert!(!SwarmReport::default().passed(&settings));
        let mut no_metrics = settings;
        no_metrics.fleet.metrics_urls.clear();
        assert!(
            !good_report().passed(&no_metrics),
            "no metrics read is no pass"
        );
    }

    #[test]
    fn bot_errors_are_counted_by_kind() {
        const REFUSED: &str = "no registration response";
        const QUEUE: &str = "login queue timed out";
        let mut report = good_report();
        for error in [REFUSED, QUEUE, REFUSED] {
            report.bots.push(BotReport {
                error: Some(error.to_owned()),
                ..BotReport::default()
            });
        }
        let kinds: Vec<(&str, usize)> = report.error_kinds().into_iter().collect();
        assert_eq!(kinds, vec![(QUEUE, 1), (REFUSED, 2)]);
        assert!(good_report().error_kinds().is_empty());
    }

    #[test]
    fn a_dead_bot_asks_to_respawn_after_the_retail_wait_and_walks_on_when_it_lives() {
        let died = Duration::from_secs(10);
        let mut life = Revival::default();
        assert_eq!(life.step(false, died - TICK), LifeStep::Alive);
        assert_eq!(life.step(true, died), LifeStep::Dead);
        assert_eq!(
            life.step(true, died + RETAIL_RESPAWN_WAIT - TICK),
            LifeStep::Dead
        );
        let asked = died + RETAIL_RESPAWN_WAIT;
        assert_eq!(life.step(true, asked), LifeStep::AskRespawn);
        assert_eq!(
            life.step(true, asked + TICK),
            LifeStep::Dead,
            "one request a wait"
        );
        assert_eq!(
            life.step(true, asked + RETAIL_RESPAWN_WAIT),
            LifeStep::AskRespawn,
            "no answer: it asks again"
        );
        assert_eq!(life.step(false, asked * 2), LifeStep::LivesAgain);
        assert_eq!(life.step(false, asked * 2 + TICK), LifeStep::Alive);
        assert_eq!(life.respawns, 2);
    }

    #[test]
    fn a_respawned_bot_walks_from_its_respawn_point_and_the_move_is_no_crossing() {
        /// Retail moved open-world deaths 305 to 541 m.
        const RESPAWN_EAST_M: f32 = 400.0;
        let mut walk = Walk {
            route: lanes(0),
            start: [ORIGIN, ORIGIN],
            track: BotTrack::new([ORIGIN, ORIGIN]),
            started: Duration::ZERO,
            height: GROUND_HEIGHT,
        };
        // On its way to its lane, on the start line: west of it for the crossing count.
        walk.track.stood_at(&walk.route, [ORIGIN, ORIGIN - 1.0]);
        let respawned = [ORIGIN + RESPAWN_EAST_M, ORIGIN];
        walk.moved_by_server(&settings(), 0, respawned, DURATION)
            .expect("route");
        assert_eq!(walk.started, DURATION);
        assert_eq!(walk.route.offset_at(Duration::ZERO), [RESPAWN_EAST_M, 0.0]);
        walk.track.stood_at(&walk.route, respawned);
        assert_eq!(walk.track.crossings, 0, "the respawn move is no crossing");
        assert!(walk.track.worst_off_route_m < 0.01);
    }

    #[test]
    fn the_tutorial_is_where_new_characters_start() {
        assert!(in_tutorial(at(TUTORIAL_START.x, TUTORIAL_START.y)));
        assert!(in_tutorial(at(491.63, 210.79)), "the tutorial's exit");
        assert!(!in_tutorial(at(7280.5, 3141.5)), "Monarch's Bluffs beach");
        assert!(!in_tutorial(at(11132.5, 7305.9)), "the swarm start");
    }

    #[test]
    fn a_bot_leaves_the_tutorial_before_it_walks() {
        let seen = Duration::from_secs(10);
        let state = TutorialLeave::NotThere.in_tutorial_at(seen);
        assert_eq!(state, TutorialLeave::Seen(seen));
        // Later sights in the tutorial keep the first time, so the wait ends.
        assert_eq!(state.in_tutorial_at(seen + Duration::from_secs(1)), state);
        assert!(!state.leaves_at(seen + Duration::from_secs(1)));
        assert!(state.leaves_at(seen + FIRST_LINE_DELAY));
        // No walk from the tutorial's last own places while the open world loads.
        let until = seen + LEVEL_CHANGE_WAIT;
        let leaving = TutorialLeave::Leaving(until);
        assert!(!leaving.walks(until - Duration::from_secs(1)));
        assert!(leaving.walks(until));
        assert_eq!(
            leaving.in_tutorial_at(until - Duration::from_secs(1)),
            leaving
        );
        // Still in the tutorial after the wait: it asks again.
        assert_eq!(leaving.in_tutorial_at(until), TutorialLeave::Seen(until));
        assert!(TutorialLeave::NotThere.walks(Duration::ZERO));
    }

    #[test]
    fn the_nearest_start_is_the_line() {
        let starts = [[0.0, 0.0], [1000.0, 0.0], [0.0, 1000.0]];
        assert_eq!(
            nearest_start(&starts, at(900.0, 100.0)),
            Some([1000.0, 0.0])
        );
        assert_eq!(nearest_start(&starts, at(10.0, 700.0)), Some([0.0, 1000.0]));
        assert_eq!(nearest_start(&[], at(0.0, 0.0)), None);
    }
}
