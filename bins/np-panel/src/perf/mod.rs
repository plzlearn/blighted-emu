// SPDX-License-Identifier: AGPL-3.0-or-later
//! The performance dashboard (server panel plan, feature 2): tick times, players, bandwidth, CPU
//! and memory, per server, over the last `history_minutes`.
//!
//! One sampler reads every metrics page each `scrape_interval_ms`. Counters and histograms are
//! turned into rates and averages over the span since the page's last read (a restarted server
//! counts from 0 again, see [`Scrape::delta`]), so each point says what happened in that span.
//! CPU and memory come from the console's last sample of `/proc`. The history lives in memory.

pub mod api;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use blighted_admin::control::ProgramView;
use nw_common::prometheus::Scrape;
use nw_common::sim_metrics::{METRIC_TICK_SECONDS, ONE_TICK_SECONDS};
use rep_gateway::server::{
    METRIC_BYTES_IN, METRIC_BYTES_OUT, METRIC_CONNECTIONS, METRIC_DATAGRAMS_IN,
    METRIC_DATAGRAMS_OUT, METRIC_ROUND_TRIP_MS,
};
use serde::Serialize;
use sim::server::{METRIC_LATE_TICKS, METRIC_MOBS, METRIC_PLAYERS, METRIC_TICK_PART_SECONDS};
use sim::world::TickParts;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::config::{MetricsTarget, PerformanceConfig};
use crate::console::Console;

/// The tick budget of a sim, in ms.
pub const TICK_BUDGET_MS: f64 = ONE_TICK_SECONDS * MS_PER_SECOND;

const MS_PER_SECOND: f64 = 1_000.0;
const COUNT_SUFFIX: &str = "_count";
const SUM_SUFFIX: &str = "_sum";
const P99: f64 = 0.99;
const PART_LABEL: &str = "part";
const TICK_PARTS: [&str; 5] = [
    TickParts::GHOSTS,
    TickParts::MOBS,
    TickParts::GAMEPLAY,
    TickParts::CARDS,
    TickParts::BUNDLES,
];
const MOB_STATE_LABEL: &str = "state";
const MOBS_RESTING: [&str; 2] = ["asleep", "dead"];
const DIRECTOR_PLAYERS: &str = "director_players";
const DIRECTOR_SIMS: &str = "director_sims";
const DIRECTOR_INSTANCES: &str = "director_instances";
const DIRECTOR_QUEUED: &str = "director_queued_players";

/// What kind of server a metrics page belongs to, from the series it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerKind {
    /// A simulation server (`sim_tick_seconds`).
    Sim,
    /// The replication gateway (`rep_gateway_connections`).
    Gateway,
    /// The world director (`director_players`).
    Director,
    /// Anything else (edge, social), or a server whose page was never read.
    Other,
}

/// One sample of one server. Missing values are left out of the JSON.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Point {
    /// Unix ms.
    pub t: u64,
    /// The metrics page answered; `None` for a server without a page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub up: Option<bool>,
    /// CPU, in % of one core.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<f64>,
    /// Resident memory, in bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem: Option<u64>,
    /// Players on a sim, or in the world for the director.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub players: Option<f64>,
    /// Mean tick time since the last read, in ms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tick_avg_ms: Option<f64>,
    /// The 99th percentile tick time (a histogram bucket bound), in ms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tick_p99_ms: Option<f64>,
    /// Ticks that ran late, per second.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub late_s: Option<f64>,
    /// Mean time per tick of each part of the tick, in ms.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub parts: BTreeMap<String, f64>,
    /// Mobs on a sim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mobs: Option<f64>,
    /// Mobs that are neither asleep nor dead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mobs_awake: Option<f64>,
    /// Client connections of the gateway.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connections: Option<f64>,
    /// Bytes from clients, per second.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_in_s: Option<f64>,
    /// Bytes to clients, per second.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_out_s: Option<f64>,
    /// Datagrams from clients, per second.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub datagrams_in_s: Option<f64>,
    /// Datagrams to clients, per second.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub datagrams_out_s: Option<f64>,
    /// Mean client round trip since the last read, in ms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub round_trip_ms: Option<f64>,
    /// Sims the director knows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sims: Option<f64>,
    /// Instances the director runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instances: Option<f64>,
    /// Players waiting for an instance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued: Option<f64>,
}

/// The kind of server whose page is `scrape`.
pub fn kind_of(scrape: &Scrape) -> ServerKind {
    if scrape
        .max(&format!("{METRIC_TICK_SECONDS}{COUNT_SUFFIX}"))
        .is_some()
    {
        ServerKind::Sim
    } else if scrape.max(METRIC_CONNECTIONS).is_some() {
        ServerKind::Gateway
    } else if scrape.max(DIRECTOR_PLAYERS).is_some() {
        ServerKind::Director
    } else {
        ServerKind::Other
    }
}

/// Fills `point` from a page read `now` and, when the page was read before, its change over the
/// `seconds` since.
pub fn read_page(point: &mut Point, now: &Scrape, change: Option<(f64, &Scrape)>) {
    let rate = |name: &str| change.map(|(seconds, delta)| delta.total(name, None) / seconds);
    match kind_of(now) {
        ServerKind::Sim => {
            point.players = Some(now.total(METRIC_PLAYERS, None));
            let mobs = now.total(METRIC_MOBS, None);
            let resting: f64 = MOBS_RESTING
                .iter()
                .map(|state| now.total(METRIC_MOBS, Some((MOB_STATE_LABEL, state))))
                .sum();
            point.mobs = Some(mobs);
            point.mobs_awake = Some((mobs - resting).max(0.0));
            point.late_s = rate(METRIC_LATE_TICKS);
            if let Some((_, delta)) = change {
                read_ticks(point, delta);
            }
        }
        ServerKind::Gateway => {
            point.connections = Some(now.total(METRIC_CONNECTIONS, None));
            point.bytes_in_s = rate(METRIC_BYTES_IN);
            point.bytes_out_s = rate(METRIC_BYTES_OUT);
            point.datagrams_in_s = rate(METRIC_DATAGRAMS_IN);
            point.datagrams_out_s = rate(METRIC_DATAGRAMS_OUT);
            point.round_trip_ms = change.and_then(|(_, delta)| mean(delta, METRIC_ROUND_TRIP_MS));
        }
        ServerKind::Director => {
            point.players = Some(now.total(DIRECTOR_PLAYERS, None));
            point.sims = Some(now.total(DIRECTOR_SIMS, None));
            point.instances = Some(now.total(DIRECTOR_INSTANCES, None));
            point.queued = Some(now.total(DIRECTOR_QUEUED, None));
        }
        ServerKind::Other => {}
    }
}

/// Tick average, p99 and parts from the change of a sim's page; nothing when no tick ran.
fn read_ticks(point: &mut Point, delta: &Scrape) {
    let count = delta.total(&format!("{METRIC_TICK_SECONDS}{COUNT_SUFFIX}"), None);
    if count <= 0.0 {
        return;
    }
    point.tick_avg_ms = mean(delta, METRIC_TICK_SECONDS).map(|seconds| seconds * MS_PER_SECOND);
    point.tick_p99_ms = delta
        .quantile(METRIC_TICK_SECONDS, P99)
        .filter(|bound| bound.is_finite())
        .map(|bound| bound * MS_PER_SECOND);
    let part_sum = format!("{METRIC_TICK_PART_SECONDS}{SUM_SUFFIX}");
    for part in TICK_PARTS {
        let seconds = delta.total(&part_sum, Some((PART_LABEL, part)));
        point
            .parts
            .insert(part.to_owned(), seconds / count * MS_PER_SECOND);
    }
}

/// `_sum / _count` of a histogram's change; `None` when the count is 0.
fn mean(delta: &Scrape, histogram: &str) -> Option<f64> {
    let count = delta.total(&format!("{histogram}{COUNT_SUFFIX}"), None);
    (count > 0.0).then(|| delta.total(&format!("{histogram}{SUM_SUFFIX}"), None) / count)
}

/// The last read of each page, for the next change.
#[derive(Debug, Default)]
pub struct Pages {
    last: HashMap<String, (u64, Scrape)>,
    kinds: HashMap<String, ServerKind>,
}

impl Pages {
    /// The point of the server `name` whose page gave `result` at `now_ms`; `None` for a server
    /// without a page. Keeps the read for the next change; a failed read forgets the last one.
    pub fn point(
        &mut self,
        name: &str,
        result: Option<Result<Scrape, String>>,
        now_ms: u64,
    ) -> Point {
        let mut point = Point {
            t: now_ms,
            ..Point::default()
        };
        match result {
            None => {}
            Some(Ok(scrape)) => {
                point.up = Some(true);
                let change = self.last.get(name).and_then(|(at, last)| {
                    let seconds = now_ms.saturating_sub(*at) as f64 / MS_PER_SECOND;
                    (seconds > 0.0).then(|| (seconds, scrape.delta(last)))
                });
                read_page(
                    &mut point,
                    &scrape,
                    change.as_ref().map(|(seconds, delta)| (*seconds, delta)),
                );
                self.kinds.insert(name.to_owned(), kind_of(&scrape));
                self.last.insert(name.to_owned(), (now_ms, scrape));
            }
            Some(Err(_)) => {
                point.up = Some(false);
                self.last.remove(name);
            }
        }
        point
    }

    /// The kind of `name` at its last good read.
    pub fn kind(&self, name: &str) -> ServerKind {
        self.kinds.get(name).copied().unwrap_or(ServerKind::Other)
    }
}

/// Adds CPU and memory of `program` to `point`.
pub fn add_process(point: &mut Point, program: Option<&ProgramView>) {
    if let Some(program) = program.filter(|program| program.running) {
        point.cpu = program.cpu_percent;
        point.mem = program.memory_bytes;
    }
}

/// The samples of one server, oldest first.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServerSeries {
    /// Its name in the stack.
    pub name: String,
    /// What it is.
    pub kind: ServerKind,
    /// Samples after the asked time.
    pub points: Vec<Point>,
}

/// The samples of every server over the last `keep_ms`.
#[derive(Debug)]
pub struct History {
    keep_ms: u64,
    order: Vec<String>,
    kinds: HashMap<String, ServerKind>,
    servers: HashMap<String, VecDeque<Point>>,
}

impl History {
    /// An empty history that keeps `keep_ms`.
    pub fn new(keep_ms: u64) -> Self {
        Self {
            keep_ms,
            order: Vec::new(),
            kinds: HashMap::new(),
            servers: HashMap::new(),
        }
    }

    /// Adds a sample of `name`; a new server goes after the known ones.
    pub fn push(&mut self, name: &str, kind: ServerKind, point: Point) {
        if !self.servers.contains_key(name) {
            self.order.push(name.to_owned());
        }
        self.kinds.insert(name.to_owned(), kind);
        self.servers
            .entry(name.to_owned())
            .or_default()
            .push_back(point);
    }

    /// Drops samples older than `keep_ms` before `now_ms`, and servers left without one.
    pub fn trim(&mut self, now_ms: u64) {
        let oldest = now_ms.saturating_sub(self.keep_ms);
        for points in self.servers.values_mut() {
            while points.front().is_some_and(|point| point.t < oldest) {
                points.pop_front();
            }
        }
        self.servers.retain(|_, points| !points.is_empty());
        let servers = &self.servers;
        self.order.retain(|name| servers.contains_key(name));
        self.kinds.retain(|name, _| servers.contains_key(name));
    }

    /// Every server with its samples taken after `after_ms`, in the order they first came.
    pub fn since(&self, after_ms: u64) -> Vec<ServerSeries> {
        self.order
            .iter()
            .filter_map(|name| {
                let points = self.servers.get(name)?;
                Some(ServerSeries {
                    name: name.clone(),
                    kind: self.kinds.get(name).copied().unwrap_or(ServerKind::Other),
                    points: points
                        .iter()
                        .filter(|point| point.t > after_ms)
                        .cloned()
                        .collect(),
                })
            })
            .collect()
    }
}

/// One round: the points of every server, in the order of the stack's programs, then the pages of
/// servers the stack does not run.
pub fn round(
    pages: &mut Pages,
    results: Vec<(String, Result<Scrape, String>)>,
    programs: &[ProgramView],
    now_ms: u64,
) -> Vec<(String, ServerKind, Point)> {
    let mut results: BTreeMap<String, Result<Scrape, String>> = results.into_iter().collect();
    let mut names: Vec<String> = programs
        .iter()
        .map(|program| program.name.clone())
        .collect();
    names.extend(
        results
            .keys()
            .filter(|name| !programs.iter().any(|program| &program.name == *name))
            .cloned(),
    );
    names
        .into_iter()
        .map(|name| {
            let mut point = pages.point(&name, results.remove(&name), now_ms);
            add_process(
                &mut point,
                programs.iter().find(|program| program.name == name),
            );
            let kind = pages.kind(&name);
            (name, kind, point)
        })
        .collect()
}

/// What the dashboard serves.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PerfView {
    /// Unix ms of the newest round.
    pub now_ms: u64,
    /// The scrape interval, in ms.
    pub interval_ms: u64,
    /// How much history is kept, in ms.
    pub history_ms: u64,
    /// A sim's tick budget, in ms.
    pub budget_ms: f64,
    /// The servers.
    pub servers: Vec<ServerSeries>,
}

/// The dashboard: shared by the route and the sampler.
#[derive(Debug, Clone)]
pub struct Perf {
    history: Arc<Mutex<History>>,
    latest_ms: Arc<Mutex<u64>>,
    interval_ms: u64,
    history_ms: u64,
}

impl Perf {
    /// A dashboard that has sampled nothing yet.
    pub fn new(interval_ms: u64, history_ms: u64) -> Self {
        Self {
            history: Arc::new(Mutex::new(History::new(history_ms))),
            latest_ms: Arc::default(),
            interval_ms,
            history_ms,
        }
    }

    /// The dashboard of `config`, with its sampler running until `closing` turns true. CPU and
    /// memory come from `console` when there is one.
    pub fn start(
        config: &PerformanceConfig,
        console: Option<Console>,
        closing: watch::Receiver<bool>,
    ) -> Self {
        let perf = Self::new(
            config.scrape_interval_ms,
            config.history_minutes * 60 * 1_000,
        );
        tokio::spawn(
            perf.clone()
                .sample(config.targets.clone(), console, closing),
        );
        perf
    }

    fn history(&self) -> MutexGuard<'_, History> {
        self.history.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a round taken at `now_ms` and drops what is too old.
    pub fn add(&self, now_ms: u64, points: Vec<(String, ServerKind, Point)>) {
        let mut history = self.history();
        for (name, kind, point) in points {
            history.push(&name, kind, point);
        }
        history.trim(now_ms);
        *self
            .latest_ms
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = now_ms;
    }

    /// The samples taken after `after_ms`.
    pub fn view(&self, after_ms: u64) -> PerfView {
        PerfView {
            now_ms: *self
                .latest_ms
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            interval_ms: self.interval_ms,
            history_ms: self.history_ms,
            budget_ms: TICK_BUDGET_MS,
            servers: self.history().since(after_ms),
        }
    }

    async fn sample(
        self,
        targets: Vec<MetricsTarget>,
        console: Option<Console>,
        mut closing: watch::Receiver<bool>,
    ) {
        nw_login::install_crypto_provider();
        let interval = Duration::from_millis(self.interval_ms);
        let http = match reqwest::Client::builder().timeout(interval).build() {
            Ok(http) => http,
            Err(error) => {
                tracing::warn!(%error, "no HTTP client: the performance dashboard is off");
                return;
            }
        };
        let mut pages = Pages::default();
        let mut timer = tokio::time::interval(interval);
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = timer.tick() => {}
                _ = closing.wait_for(|closing| *closing) => return,
            }
            let results = futures_util::future::join_all(targets.iter().map(|target| {
                let http = http.clone();
                async move { (target.name.clone(), fetch(&http, &target.url).await) }
            }))
            .await;
            let now_ms = nw_common::time::unix_ms();
            let programs = console
                .as_ref()
                .map(|console| console.view(now_ms).programs)
                .unwrap_or_default();
            let points = round(&mut pages, results, &programs, now_ms);
            self.add(now_ms, points);
        }
    }
}

async fn fetch(http: &reqwest::Client, url: &str) -> Result<Scrape, String> {
    let text = http
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| error.to_string())?
        .text()
        .await
        .map_err(|error| error.to_string())?;
    blighted_admin::live::scrape::read_page(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIM_BEFORE: &str = "\
sim_players 2
sim_mobs{state=\"asleep\"} 90
sim_mobs{state=\"chase\"} 10
sim_late_ticks_total 1
sim_tick_seconds_bucket{le=\"0.005\"} 0
sim_tick_seconds_bucket{le=\"0.01\"} 0
sim_tick_seconds_bucket{le=\"0.05\"} 0
sim_tick_seconds_bucket{le=\"+Inf\"} 0
sim_tick_seconds_sum 0
sim_tick_seconds_count 0
";

    const SIM_AFTER: &str = "\
sim_players 3
sim_mobs{state=\"asleep\"} 80
sim_mobs{state=\"chase\"} 15
sim_mobs{state=\"dead\"} 5
sim_late_ticks_total 5
sim_tick_seconds_bucket{le=\"0.005\"} 50
sim_tick_seconds_bucket{le=\"0.01\"} 99
sim_tick_seconds_bucket{le=\"0.05\"} 100
sim_tick_seconds_bucket{le=\"+Inf\"} 100
sim_tick_seconds_sum 0.5
sim_tick_seconds_count 100
sim_tick_part_seconds_sum{part=\"mobs\"} 0.2
sim_tick_part_seconds_count{part=\"mobs\"} 100
";

    const GATEWAY_BEFORE: &str = "\
rep_gateway_connections{worker=\"0\"} 1
rep_gateway_bytes_in_total 1000
rep_gateway_bytes_out_total 5000
rep_gateway_round_trip_ms_sum 100
rep_gateway_round_trip_ms_count 10
";

    const GATEWAY_AFTER: &str = "\
rep_gateway_connections{worker=\"0\"} 1
rep_gateway_connections{worker=\"1\"} 2
rep_gateway_bytes_in_total 3000
rep_gateway_bytes_out_total 9000
rep_gateway_round_trip_ms_sum 160
rep_gateway_round_trip_ms_count 12
";

    fn page(text: &str) -> Option<Result<Scrape, String>> {
        Some(Ok(Scrape::parse(text)))
    }

    fn program(name: &str, running: bool) -> ProgramView {
        ProgramView {
            name: name.to_owned(),
            pid: Some(7),
            running,
            uptime_s: Some(10),
            cpu_percent: Some(12.5),
            memory_bytes: Some(1 << 20),
        }
    }

    #[test]
    fn a_sim_page_gives_players_mobs_and_tick_times_over_the_span() {
        let mut pages = Pages::default();
        let first = pages.point("sim-1", page(SIM_BEFORE), 10_000);
        assert_eq!(first.up, Some(true));
        assert_eq!(first.players, Some(2.0));
        assert_eq!(first.tick_avg_ms, None, "no span yet");
        let point = pages.point("sim-1", page(SIM_AFTER), 12_000);
        assert_eq!(pages.kind("sim-1"), ServerKind::Sim);
        assert_eq!(point.players, Some(3.0));
        assert_eq!(point.mobs, Some(100.0));
        assert_eq!(point.mobs_awake, Some(15.0));
        assert_eq!(point.late_s, Some(2.0));
        let avg = point.tick_avg_ms.expect("avg");
        assert!((avg - 5.0).abs() < 1e-9, "{avg}");
        assert_eq!(point.tick_p99_ms, Some(10.0));
        let mobs = point.parts["mobs"];
        assert!((mobs - 2.0).abs() < 1e-9, "{mobs}");
        assert_eq!(point.parts["ghosts"], 0.0);
    }

    #[test]
    fn a_gateway_page_gives_connections_bandwidth_and_round_trip() {
        let mut pages = Pages::default();
        pages.point("gateway", page(GATEWAY_BEFORE), 0);
        let point = pages.point("gateway", page(GATEWAY_AFTER), 2_000);
        assert_eq!(pages.kind("gateway"), ServerKind::Gateway);
        assert_eq!(point.connections, Some(3.0));
        assert_eq!(point.bytes_in_s, Some(1_000.0));
        assert_eq!(point.bytes_out_s, Some(2_000.0));
        assert_eq!(point.round_trip_ms, Some(30.0));
        assert_eq!(point.players, None);
    }

    #[test]
    fn a_failed_read_is_down_and_starts_the_span_again() {
        let mut pages = Pages::default();
        pages.point("sim-1", page(SIM_BEFORE), 0);
        let down = pages.point("sim-1", Some(Err("refused".to_owned())), 2_000);
        assert_eq!(down.up, Some(false));
        let back = pages.point("sim-1", page(SIM_AFTER), 4_000);
        assert_eq!(back.tick_avg_ms, None, "the span starts again");
        let none = pages.point("edge", None, 4_000);
        assert_eq!(none.up, None);
    }

    #[test]
    fn a_round_follows_the_stack_order_and_joins_cpu_and_memory() {
        let mut pages = Pages::default();
        let programs = vec![
            program("edge", true),
            program("sim-1", true),
            program("gateway", false),
        ];
        let results = vec![
            ("gateway".to_owned(), Ok(Scrape::parse(GATEWAY_BEFORE))),
            ("sim-1".to_owned(), Ok(Scrape::parse(SIM_BEFORE))),
            ("sim-9".to_owned(), Err("refused".to_owned())),
        ];
        let points = round(&mut pages, results, &programs, 1_000);
        let names: Vec<&str> = points.iter().map(|(name, _, _)| name.as_str()).collect();
        assert_eq!(names, ["edge", "sim-1", "gateway", "sim-9"]);
        let (_, kind, edge) = &points[0];
        assert_eq!(*kind, ServerKind::Other);
        assert_eq!(
            (edge.up, edge.cpu, edge.mem),
            (None, Some(12.5), Some(1 << 20))
        );
        let (_, kind, gateway) = &points[2];
        assert_eq!(*kind, ServerKind::Gateway);
        assert_eq!(gateway.cpu, None, "a stopped process has no CPU");
        assert_eq!(points[3].2.up, Some(false));
    }

    #[test]
    fn the_history_keeps_its_span_and_answers_after_a_time() {
        let mut history = History::new(10_000);
        for t in [1_000, 5_000, 9_000] {
            history.push(
                "sim-1",
                ServerKind::Sim,
                Point {
                    t,
                    ..Point::default()
                },
            );
        }
        history.push(
            "edge",
            ServerKind::Other,
            Point {
                t: 1_000,
                ..Point::default()
            },
        );
        history.trim(12_000);
        let all = history.since(0);
        assert_eq!(all.len(), 1, "edge aged out");
        assert_eq!(all[0].points.len(), 2);
        let newer = history.since(5_000);
        assert_eq!(newer[0].points.len(), 1);
        assert_eq!(newer[0].points[0].t, 9_000);
    }

    #[test]
    fn a_point_leaves_missing_values_out_of_the_json() {
        let json = serde_json::to_value(Point {
            t: 5,
            up: Some(true),
            ..Point::default()
        })
        .expect("json");
        assert_eq!(json, serde_json::json!({ "t": 5, "up": true }));
    }
}
