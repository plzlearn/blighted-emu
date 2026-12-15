// SPDX-License-Identifier: AGPL-3.0-or-later
//! The loop of `world-director` (M5 spec sections 3.1, 3.6, 3.7, 6 and 9).
//!
//! One task owns the sim list and the assignment. Each join runs in its own task with a copy of
//! the assignment, so a slow database or sim never stops the heartbeats. A new director waits one
//! silence window to hear every sim before it publishes a table or routes a join.
//!
//! The director owns the world's maintenance countdown, on its own clock: a GM starts and cancels
//! it ([`subject::director_admin`]). From its start until a cancel or the director's stop every
//! join and resume is refused and the login queue gets no free slot, as when the servers are not
//! there. Each cell table carries the time left, so every sim, also one that starts during the
//! countdown, follows it.
//!
//! The director knows every live sim, so it is the one place that finds a character's old
//! session: before a login it asks each sim by its bus id to end and save it, and the login reads
//! the database only after those saves or the takeover timeout ([`release_old_session`]). One
//! join of a character runs at a time; a gateway can cancel a login while it waits.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nw_bus::{
    AdminAction, AdminCommand, AdminReply, Bus, BusError, BusId, CellTable, ConnectionRef,
    Incoming, InstanceRequest, Join, JoinCancel, JoinReply, Publisher, QueueCall, SimHeartbeat,
    SimSlot, heartbeat_silence, subject,
};
use nw_db::PgPool;
use nw_login::queue::QueueStore;
use nw_sim_core::{CellGrid, Position, TUTORIAL_FOLDER};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::instance_loop::{INSTANCE_QUEUE, InstanceLoop};
use crate::instances::{InstanceSettings, InstanceTable};
use crate::join::{JoinContext, JoinRefusal, admit_join, place_join, release_old_session};
use crate::sims::{Assignment, SimRegistry};

/// Tables that may wait for NATS.
const TABLE_QUEUE: usize = 16;
/// Admit reports that may wait for the loop.
const ADMIT_QUEUE: usize = 1024;
/// Metric: live sims.
pub const METRIC_SIMS: &str = "director_sims";
/// Metric: players in the world.
pub const METRIC_PLAYERS: &str = "director_players";
/// Metric: joins by `result`.
pub const METRIC_JOINS: &str = "director_joins_total";
/// Metric: changes of the cell table.
pub const METRIC_TABLE_CHANGES: &str = "director_table_changes_total";
const RESULT_LABEL: &str = "result";
const JOINED: &str = "joined";
/// Join refusal while the director waits for the sims.
const STARTING: &str = "the director is starting";
/// Join refusal during a maintenance countdown, and its metric label.
const MAINTENANCE: &str = "maintenance";
/// The free player slots the login queue gets during a maintenance: none, as when the director
/// is not there.
const NO_FREE_SLOTS: u32 = 0;
/// The answer to a GM command that is not the director's.
const NOT_A_DIRECTOR_ACTION: &str = "the director takes only the maintenance start and cancel";
/// The answer to a countdown that the director's clock cannot hold.
const COUNTDOWN_TOO_LONG: &str = "the countdown is too long";
/// Join refusal while another join of the same character runs, and its metric label.
const JOIN_RUNS: &str = "join_runs";

/// What the loop needs from the configuration.
#[derive(Debug, Clone)]
pub struct DirectorSettings {
    /// The world.
    pub world_id: Uuid,
    /// The open map level.
    pub level: String,
    /// Where characters that were never in the world appear, in turn.
    pub starts: Vec<Position>,
    /// The cells of the level.
    pub grid: CellGrid,
    /// ProjectNP: how the cells are shared over the sims.
    pub cell_layout: crate::sims::CellLayout,
    /// Longest wait for a sim to take a player.
    pub admit_timeout: Duration,
    /// Longest wait of a login for the sims to end and save the character's old session.
    pub takeover_timeout: Duration,
    /// Hours a new account waits for global and trade chat; 0 is no wait.
    pub chat_probation_hours: u32,
    /// Time between table publications and free-slot reports.
    pub heartbeat_interval: Duration,
    /// Missed sim heartbeats before its cells move.
    pub heartbeat_misses: u32,
    /// The instances; `None` for a world without them.
    pub instances: Option<InstanceSettings>,
}

/// The loop's failure.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The bus failed.
    #[error(transparent)]
    Bus(#[from] BusError),
}

struct Loop<Q> {
    settings: DirectorSettings,
    context: Arc<JoinContext>,
    store: Q,
    sims: SimRegistry,
    assignment: Option<Arc<Assignment>>,
    version: u64,
    tables: Publisher<CellTable>,
    /// Join tasks report each sim that took a player here.
    admits: mpsc::Sender<BusId>,
    started: Instant,
    /// The expeditions, raids and trials.
    instances: InstanceLoop,
    /// When the running maintenance countdown closes the sims; `None` when none runs.
    maintenance: Option<Instant>,
    /// The join that runs for each character.
    joins: HashMap<Uuid, RunningJoin>,
    /// Join tasks report here when they end ([`JoinEnd`]).
    join_ends: mpsc::UnboundedSender<(Uuid, ConnectionRef)>,
    /// The ends of the join tasks.
    ended_joins: mpsc::UnboundedReceiver<(Uuid, ConnectionRef)>,
}

/// Tells the loop that the join task of `character` on `connection` ended, also when it panics,
/// so the character's next join may run.
struct JoinEnd {
    ends: mpsc::UnboundedSender<(Uuid, ConnectionRef)>,
    character: Uuid,
    connection: ConnectionRef,
}

impl Drop for JoinEnd {
    fn drop(&mut self) {
        // The loop may have stopped; then no join waits behind this one.
        let _ = self.ends.send((self.character, self.connection.clone()));
    }
}

/// A join task that runs.
struct RunningJoin {
    /// Its connection.
    connection: ConnectionRef,
    /// Ends its wait for the old session ([`JoinCancel`]); taken once.
    cancel: Option<oneshot::Sender<()>>,
}

/// Serves joins, sim heartbeats, the cell table and the free player slots until `shutdown`
/// finishes.
///
/// # Errors
///
/// Returns [`ServeError`] when a subscription cannot start.
pub async fn serve<Q: QueueStore>(
    settings: DirectorSettings,
    bus: Bus,
    db: PgPool,
    ranks: Option<PgPool>,
    store: Q,
    shutdown: impl Future<Output = ()>,
) -> Result<(), ServeError> {
    let world_id = settings.world_id;
    let mut joins = bus
        .subscribe::<Join>(subject::director_join(world_id))
        .await?;
    let mut beats = bus
        .subscribe::<SimHeartbeat>(subject::all_sim_heartbeats(world_id))
        .await?;
    let mut instance_requests = bus
        .subscribe::<InstanceRequest>(subject::director_instance(world_id))
        .await?;
    let mut queue_calls = bus
        .subscribe::<QueueCall>(subject::director_queue(world_id))
        .await?;
    let mut admin_commands = bus
        .subscribe::<AdminCommand>(subject::director_admin(world_id))
        .await?;
    let mut join_cancels = bus
        .subscribe::<JoinCancel>(subject::director_join_cancel(world_id))
        .await?;
    bus.flush().await?;
    let (admits, mut admitted) = mpsc::channel(ADMIT_QUEUE);
    let (join_ends, ended_joins) = mpsc::unbounded_channel();
    let (instance_events, mut instance_results) = mpsc::channel(INSTANCE_QUEUE);
    let war_db = db.clone();
    let mut state = Loop {
        context: Arc::new(JoinContext {
            world_id,
            level: settings.level.clone(),
            starts: settings.starts.clone(),
            admit_timeout: settings.admit_timeout,
            takeover_timeout: settings.takeover_timeout,
            chat_probation_hours: settings.chat_probation_hours,
            db,
            ranks,
            bus: bus.clone(),
        }),
        sims: SimRegistry::new(settings.heartbeat_interval, settings.heartbeat_misses),
        instances: InstanceLoop::new(
            settings.instances.clone(),
            world_id,
            bus.clone(),
            instance_events,
        )
        .with_wars(war_db),
        tables: Publisher::start(bus, TABLE_QUEUE),
        settings,
        store,
        assignment: None,
        version: 0,
        admits,
        started: Instant::now(),
        maintenance: None,
        joins: HashMap::new(),
        join_ends,
        ended_joins,
    };
    let mut timer = tokio::time::interval(state.settings.heartbeat_interval);
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => return Ok(()),
            Some(join) = joins.next() => match join {
                Ok(join) => state.join(join),
                Err(error) => tracing::warn!(%error, "bad join message"),
            },
            Some(cancel) = join_cancels.next() => match cancel {
                Ok(cancel) => state.cancel_join(&cancel.message.connection),
                Err(error) => tracing::warn!(%error, "bad join cancel"),
            },
            Some((character, connection)) = state.ended_joins.recv() => state.join_ended(character, &connection),
            Some(beat) = beats.next() => match beat {
                Ok(beat) => state.beat(&beat.message),
                Err(error) => tracing::warn!(%error, "bad sim heartbeat"),
            },
            Some(sim) = admitted.recv() => state.sims.admitted(&sim),
            Some(request) = instance_requests.next() => match request {
                Ok(request) => state.instances.request(request, &state.sims),
                Err(error) => tracing::warn!(%error, "bad instance request"),
            },
            Some(event) = instance_results.recv() => state.instances.event(event, &state.sims),
            Some(call) = queue_calls.next() => match call {
                Ok(call) => state.instances.queue_call(call.message, &state.sims),
                Err(error) => tracing::warn!(%error, "bad queue call"),
            },
            Some(command) = admin_commands.next() => match command {
                Ok(command) => state.admin(command).await,
                Err(error) => tracing::warn!(%error, "bad admin command"),
            },
            _ = timer.tick() => state.timer(),
        }
    }
}

/// What one join task needs, taken from the loop when the join came.
struct JoinTask {
    context: Arc<JoinContext>,
    /// The cell owners; `None` before the first table.
    assignment: Option<Arc<Assignment>>,
    instances: InstanceTable,
    /// The tutorial sim with the fewest players, if one is live.
    tutorial: Option<SimSlot>,
    /// Every live sim, asked to end the character's old session before a login.
    sims: Vec<BusId>,
    /// Reports each sim that took a player.
    admits: mpsc::Sender<BusId>,
}

impl JoinTask {
    /// The answer to `join`: a login first has every live sim end and save the character's old
    /// session ([`release_old_session`]); `cancelled` (the gateway's cancel) ends that wait and
    /// the reads, before any sim took the player.
    async fn answer(&self, join: &Join, mut cancelled: oneshot::Receiver<()>) -> JoinReply {
        let character = join.character;
        let Some(assignment) = &self.assignment else {
            return JoinReply::Refused {
                reason: STARTING.to_owned(),
            };
        };
        let placed = async {
            if join.resume.is_none() {
                let released = release_old_session(&self.context, &self.sims, join).await;
                if !released.saved.is_empty() {
                    tracing::info!(%character, sims = ?released.saved, "the old session was saved before the login");
                }
            }
            place_join(
                &self.context,
                assignment,
                &self.instances,
                self.tutorial.as_ref(),
                join,
            )
            .await
        };
        let placed = tokio::select! {
            biased;
            Ok(()) = &mut cancelled => Err(JoinRefusal::Cancelled),
            placed = placed => placed,
        };
        let routed = match placed {
            Ok((sim, admit)) => admit_join(&self.context, sim, &admit).await,
            Err(refusal) => Err(refusal),
        };
        match routed {
            Ok((sim, entity, game_master)) => {
                metrics::counter!(METRIC_JOINS, RESULT_LABEL => JOINED).increment(1);
                tracing::info!(%character, sim = %sim.id, "joined");
                // The loop may have stopped; then the count no longer matters.
                let _ = self.admits.send(sim.id.clone()).await;
                JoinReply::Joined {
                    sim: sim.id,
                    generation: sim.generation,
                    entity,
                    game_master,
                }
            }
            Err(refusal) => {
                metrics::counter!(METRIC_JOINS, RESULT_LABEL => refusal.label()).increment(1);
                tracing::warn!(%character, %refusal, "join refused");
                JoinReply::Refused {
                    reason: refusal.to_string(),
                }
            }
        }
    }
}

impl<Q: QueueStore> Loop<Q> {
    fn silence(&self) -> Duration {
        heartbeat_silence(
            self.settings.heartbeat_interval,
            self.settings.heartbeat_misses,
        )
    }

    /// Routes a join in its own task. Before the first table, during a maintenance and while
    /// another join of the character runs it is refused. A login first has every live sim end
    /// and save the character's old session ([`release_old_session`]); the gateway's cancel
    /// ends that wait, before any sim took the player.
    fn join(&mut self, join: Incoming<Join>) {
        // A join task that ended before this join came lets it run.
        while let Ok((character, connection)) = self.ended_joins.try_recv() {
            self.join_ended(character, &connection);
        }
        let character = join.message.character;
        if self.maintenance.is_some() {
            tracing::info!(%character, "join refused: maintenance");
            self.refuse(join, MAINTENANCE);
            return;
        }
        if self.joins.contains_key(&character) {
            tracing::info!(%character, "join refused: another join of the character runs");
            self.refuse(join, JOIN_RUNS);
            return;
        }
        let (cancel, cancelled) = oneshot::channel();
        self.joins.insert(
            character,
            RunningJoin {
                connection: join.message.connection.clone(),
                cancel: Some(cancel),
            },
        );
        let task = JoinTask {
            context: Arc::clone(&self.context),
            assignment: self.assignment.clone(),
            instances: self.instances.table(),
            tutorial: self.sims.least_loaded(TUTORIAL_FOLDER),
            sims: self.sims.ids(),
            admits: self.admits.clone(),
        };
        let end = JoinEnd {
            ends: self.join_ends.clone(),
            character,
            connection: join.message.connection.clone(),
        };
        tokio::spawn(async move {
            let reply = task.answer(&join.message, cancelled).await;
            // The end goes before the answer: the character's next join may run once the
            // gateway has it.
            drop(end);
            if let Err(error) = task.context.bus.reply(&join, &reply).await {
                tracing::warn!(%error, "join reply failed");
            }
        });
    }

    /// Refuses `join` with `reason`, which is also its metric label.
    fn refuse(&self, join: Incoming<Join>, reason: &'static str) {
        metrics::counter!(METRIC_JOINS, RESULT_LABEL => reason).increment(1);
        let bus = self.context.bus.clone();
        tokio::spawn(async move {
            let refused = JoinReply::Refused {
                reason: reason.to_owned(),
            };
            if let Err(error) = bus.reply(&join, &refused).await {
                tracing::warn!(%error, "join reply failed");
            }
        });
    }

    /// The gateway cancelled the login of `connection`: its wait for the old session ends.
    fn cancel_join(&mut self, connection: &ConnectionRef) {
        let cancel = self
            .joins
            .values_mut()
            .find(|running| &running.connection == connection)
            .and_then(|running| running.cancel.take());
        if let Some(cancel) = cancel {
            tracing::info!(connection = connection.connection, gateway = %connection.gateway, "login cancelled by its gateway");
            // The task may have ended; then the cancel no longer matters.
            let _ = cancel.send(());
        }
    }

    /// The join of `character` on `connection` ended: the next join of the character may run.
    fn join_ended(&mut self, character: Uuid, connection: &ConnectionRef) {
        if self
            .joins
            .get(&character)
            .is_some_and(|running| &running.connection == connection)
        {
            self.joins.remove(&character);
        }
    }

    fn beat(&mut self, beat: &SimHeartbeat) {
        if self.sims.beat(beat, Instant::now()) {
            tracing::info!(sim = %beat.id, generation = beat.started_at_ms, "sim joined the world");
            self.reassign();
        }
    }

    /// Drops silent sims, publishes the table and reports the free slots, once the start window
    /// is over.
    fn timer(&mut self) {
        let silent = self.sims.drop_silent(Instant::now());
        for sim in &silent {
            tracing::warn!(%sim, "sim silent; its cells move");
        }
        if !silent.is_empty() {
            self.reassign();
        }
        self.instances.timer(&self.sims);
        if self.assignment.is_none() && self.started.elapsed() >= self.silence() {
            self.reassign_now();
        }
        if self.sims.all_silent(Instant::now()) {
            // Most likely this director lost NATS: the sims keep their last table.
            tracing::warn!("no sim heartbeat in the silence window; the table stays");
            return;
        }
        let Some(assignment) = &self.assignment else {
            return;
        };
        self.publish(assignment.table());
        metrics::gauge!(METRIC_SIMS).set(self.sims.count() as f64);
        metrics::gauge!(METRIC_PLAYERS).set(f64::from(self.sims.players()));
        let store = self.store.clone();
        let free = if self.maintenance.is_some() {
            NO_FREE_SLOTS
        } else {
            self.sims.free_slots()
        };
        let (world_id, ttl) = (self.settings.world_id, self.silence());
        tokio::spawn(async move {
            let ttl_ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
            if let Err(error) = store.set_free_slots(world_id, free, ttl_ms).await {
                tracing::warn!(%error, "free slots not reported");
            }
        });
    }

    /// A new assignment when the director is past its start window.
    fn reassign(&mut self) {
        if self.assignment.is_some() {
            self.reassign_now();
        }
    }

    fn reassign_now(&mut self) {
        self.version += 1;
        let assignment = Assignment::with_layout(
            self.version,
            self.settings.grid,
            self.settings.cell_layout,
            self.sims.slots(&self.context.level),
            self.sims.other_slots(&self.context.level),
        );
        match self.settings.cell_layout {
            crate::sims::CellLayout::Stripes => {
                for (sim, from_x, to_x) in assignment.x_ranges() {
                    tracing::info!(sim = %sim.id, from_x, to_x, version = self.version, "cells assigned");
                }
            }
            crate::sims::CellLayout::Checkerboard => {
                for (sim, cells) in assignment.cell_counts() {
                    tracing::info!(sim = %sim.id, cells, version = self.version, "checkerboard cells assigned");
                }
            }
        }
        metrics::counter!(METRIC_TABLE_CHANGES).increment(1);
        self.publish(assignment.table());
        self.assignment = Some(Arc::new(assignment));
    }

    fn publish(&self, table: CellTable) {
        let subject = subject::director_table(self.settings.world_id);
        let table = CellTable {
            maintenance_left_ms: self.maintenance_left_ms(Instant::now()),
            ..table
        };
        if !self.tables.send(subject, table) {
            tracing::warn!("table dropped; NATS is behind");
        }
    }

    /// Publishes the current table, when there is one: a maintenance change reaches the sims at
    /// once. Before the first table the change goes out with it.
    fn publish_current(&self) {
        if let Some(assignment) = &self.assignment {
            self.publish(assignment.table());
        }
    }

    /// Milliseconds from `now` to the maintenance close (0 once it is due); `None` when no
    /// maintenance runs.
    fn maintenance_left_ms(&self, now: Instant) -> Option<u64> {
        self.maintenance.map(|close_at| {
            u64::try_from(close_at.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX)
        })
    }

    /// A GM command for the whole world: the start and the cancel of the maintenance countdown.
    async fn admin(&mut self, command: Incoming<AdminCommand>) {
        let reply = match command.message.action {
            AdminAction::StartMaintenance { countdown_s } => {
                match Instant::now().checked_add(Duration::from_secs(countdown_s)) {
                    Some(close_at) => {
                        tracing::warn!(
                            countdown_s,
                            "maintenance countdown starts; joins are refused"
                        );
                        self.maintenance = Some(close_at);
                        self.publish_current();
                        AdminReply::Done
                    }
                    None => AdminReply::Failed {
                        reason: COUNTDOWN_TOO_LONG.to_owned(),
                    },
                }
            }
            AdminAction::CancelMaintenance => {
                if self.maintenance.take().is_some() {
                    tracing::warn!("maintenance cancelled; joins are open again");
                    self.publish_current();
                    AdminReply::Done
                } else {
                    AdminReply::NotMine
                }
            }
            _ => AdminReply::Failed {
                reason: NOT_A_DIRECTOR_ACTION.to_owned(),
            },
        };
        if let Err(error) = self.context.bus.reply(&command, &reply).await {
            tracing::warn!(%error, "admin reply failed");
        }
    }
}

#[cfg(all(test, feature = "infra"))]
mod tests {
    use std::sync::atomic::{AtomicU16, Ordering};
    use std::sync::{Arc, Mutex};

    use nw_bus::test_support::test_bus;
    use nw_bus::{
        Admit, AdmitReply, BusId, CellTable, ConnectionRef, Join, JoinCancel, JoinReply, Release,
        ReleaseReply, ResumeOf, SimHeartbeat, Subscription, subject,
    };
    use nw_common::time::unix_ms;
    use nw_db::test_db::with_test_schema;
    use nw_db::{
        NewCharacter, PgPool, SavedPosition, WORLD_MIGRATOR, insert_character,
        save_character_position,
    };
    use nw_login::queue::{QueueAction, QueueSettings, QueueStatus, QueueStore, QueueTime};
    use nw_login::test_support::test_valkey_url;
    use nw_login::valkey::Valkey;
    use nw_sim_core::{CellGrid, Position};
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;
    use uuid::Uuid;

    use super::*;

    const LEVEL: &str = "newworld_vitaeeterna";
    const LEVEL_M: f32 = 14_336.0;
    const CELL_M: f32 = 2048.0;
    const HEARTBEAT: Duration = Duration::from_millis(100);
    const MISSES: u32 = 2;
    const ADMIT_TIMEOUT: Duration = Duration::from_millis(500);
    /// Far above a test sim's answer, so a cancel and a timeout are told apart.
    const TAKEOVER_TIMEOUT: Duration = Duration::from_secs(1);
    /// How long a test sim takes to save the old session.
    const SAVE_TIME: Duration = Duration::from_millis(200);
    /// When the gateway cancels the login in the cancel test.
    const CANCEL_AFTER: Duration = Duration::from_millis(100);
    const WAIT: Duration = Duration::from_secs(5);
    const MAX_PLAYERS: u32 = 50;
    const RESUMED_ENTITY: u64 = 42;
    const RESUMED_HANDOFFS: u64 = 1 << 32;
    const RESUMED_BUNDLES: u64 = 900;
    const CONNECTION: u64 = 7;
    /// West of the border between two sims (column 3 starts at 6144 m).
    const WEST: Position = Position {
        x: 1000.0,
        y: 7000.0,
        z: 100.0,
    };
    const EAST_X: f64 = 12_000.0;
    const ENTRY_LIMIT: u32 = 10;
    const STALE_AFTER_MS: u64 = 60_000;
    const NO_YAW: f32 = 0.0;
    /// The save time of a place saved long ago.
    const OLD_SAVE_MS: u64 = 1;
    /// The next `mob_id_block` of a fake sim: each has its own, as the director gives cells only
    /// to the first of two open-map sims with one block.
    static NEXT_MOB_ID_BLOCK: AtomicU16 = AtomicU16::new(1);

    fn id(prefix: &str) -> BusId {
        BusId::try_from(format!("{prefix}-{}", Uuid::new_v4().simple())).expect("id")
    }

    fn settings(world_id: Uuid) -> DirectorSettings {
        DirectorSettings {
            world_id,
            level: LEVEL.to_owned(),
            starts: vec![WEST],
            grid: CellGrid::new(LEVEL_M, LEVEL_M, CELL_M).expect("grid"),
            cell_layout: crate::sims::CellLayout::Stripes,
            admit_timeout: ADMIT_TIMEOUT,
            takeover_timeout: TAKEOVER_TIMEOUT,
            chat_probation_hours: 0,
            heartbeat_interval: HEARTBEAT,
            heartbeat_misses: MISSES,
            instances: None,
        }
    }

    async fn valkey() -> Valkey {
        Valkey::connect(&test_valkey_url())
            .await
            .expect("connect to Valkey")
    }

    /// How a [`FakeSim`] answers the release before a login.
    #[derive(Clone)]
    enum Releasing {
        /// It has nothing of the character.
        NotHere,
        /// It had the character's session: after [`SAVE_TIME`] its save of `position` lands.
        Saves { db: PgPool, position: SavedPosition },
        /// It never answers (a stuck or stopped sim).
        Never,
    }

    /// A sim that beats, answers every admit and every release as `releasing` says; it records
    /// the admits and the releases.
    struct FakeSim {
        id: BusId,
        admits: Arc<Mutex<Vec<Admit>>>,
        releases: Arc<Mutex<Vec<Release>>>,
        beats: JoinHandle<()>,
    }

    impl FakeSim {
        async fn start(bus: &Bus, world_id: Uuid, name: &str, started_at_ms: u64) -> Self {
            Self::releasing(bus, world_id, name, started_at_ms, Releasing::NotHere).await
        }

        async fn releasing(
            bus: &Bus,
            world_id: Uuid,
            name: &str,
            started_at_ms: u64,
            releasing: Releasing,
        ) -> Self {
            let id = id(name);
            let admits = Arc::new(Mutex::new(Vec::new()));
            let releases = Arc::new(Mutex::new(Vec::new()));
            let mut requests = bus
                .subscribe::<Admit>(subject::sim_admit(world_id, &id))
                .await
                .expect("admits");
            let mut release_requests = bus
                .subscribe::<Release>(subject::sim_release(world_id, &id))
                .await
                .expect("releases");
            bus.flush().await.expect("flush");
            let answerer = bus.clone();
            let asked = Arc::clone(&releases);
            tokio::spawn(async move {
                while let Some(Ok(release)) = release_requests.next().await {
                    asked.lock().expect("lock").push(release.message.clone());
                    let reply = match &releasing {
                        Releasing::NotHere => ReleaseReply::NotHere,
                        Releasing::Saves { db, position } => {
                            tokio::time::sleep(SAVE_TIME).await;
                            save_character_position(db, release.message.character, position)
                                .await
                                .expect("save");
                            ReleaseReply::Saved
                        }
                        Releasing::Never => continue,
                    };
                    answerer.reply(&release, &reply).await.expect("reply");
                }
            });
            let answerer = bus.clone();
            let seen = Arc::clone(&admits);
            tokio::spawn(async move {
                while let Some(Ok(admit)) = requests.next().await {
                    seen.lock().expect("lock").push(admit.message.clone());
                    answerer
                        .reply(&admit, &AdmitReply::Admitted)
                        .await
                        .expect("reply");
                }
            });
            let beater = bus.clone();
            let beat = SimHeartbeat {
                id: id.clone(),
                started_at_ms,
                players: 0,
                max_players: MAX_PLAYERS,
                level: LEVEL.to_owned(),
                instance: None,
                mob_id_block: NEXT_MOB_ID_BLOCK.fetch_add(1, Ordering::Relaxed),
            };
            let beats = tokio::spawn(async move {
                loop {
                    let subject = subject::sim_heartbeat(world_id, &beat.id);
                    beater.publish(subject, &beat).await.expect("beat");
                    tokio::time::sleep(HEARTBEAT).await;
                }
            });
            Self {
                id,
                admits,
                releases,
                beats,
            }
        }

        fn admits(&self) -> Vec<Admit> {
            self.admits.lock().expect("lock").clone()
        }

        fn releases(&self) -> Vec<Release> {
            self.releases.lock().expect("lock").clone()
        }
    }

    struct Running {
        bus: Bus,
        world_id: Uuid,
        tables: Subscription<CellTable>,
        stop: oneshot::Sender<()>,
        server: JoinHandle<Result<(), ServeError>>,
    }

    async fn run(db: &PgPool) -> Running {
        let bus = test_bus().await;
        let world_id = Uuid::new_v4();
        let tables = bus
            .subscribe::<CellTable>(subject::director_table(world_id))
            .await
            .expect("tables");
        bus.flush().await.expect("flush");
        let (stop, stopped) = oneshot::channel::<()>();
        let server = tokio::spawn(serve(
            settings(world_id),
            bus.clone(),
            db.clone(),
            None,
            valkey().await,
            async {
                let _ = stopped.await;
            },
        ));
        Running {
            bus,
            world_id,
            tables,
            stop,
            server,
        }
    }

    impl Running {
        /// The next table with exactly these sims.
        async fn table_with(&mut self, sims: &[&BusId]) -> CellTable {
            let mut expected = sims.to_vec();
            expected.sort();
            self.table_where(|table| {
                table.sims.iter().map(|slot| &slot.id).collect::<Vec<_>>() == expected
            })
            .await
        }

        /// The next table that is `wanted`.
        async fn table_where(&mut self, wanted: impl Fn(&CellTable) -> bool) -> CellTable {
            let found = async {
                loop {
                    let table = self
                        .tables
                        .next()
                        .await
                        .expect("open")
                        .expect("decode")
                        .message;
                    if wanted(&table) {
                        return table;
                    }
                }
            };
            tokio::time::timeout(WAIT, found)
                .await
                .expect("table in time")
        }

        /// Sends the GM `action` to the director and waits for its answer.
        async fn admin(&self, action: AdminAction) -> AdminReply {
            let command = AdminCommand {
                request: Uuid::new_v4(),
                actor: None,
                action,
            };
            self.bus
                .request(subject::director_admin(self.world_id), &command, WAIT)
                .await
                .expect("admin reply")
        }

        /// Waits until the free slots in the login queue store are `wanted`.
        async fn free_slots_until(&self, wanted: impl Fn(u32) -> bool) {
            let store = valkey().await;
            let reached = async {
                while !wanted(store.free_slots(self.world_id).await.expect("free slots")) {
                    tokio::time::sleep(HEARTBEAT).await;
                }
            };
            tokio::time::timeout(WAIT, reached)
                .await
                .expect("free slots in time");
        }

        async fn join(&self, join: &Join) -> JoinReply {
            self.bus
                .request(subject::director_join(self.world_id), join, WAIT)
                .await
                .expect("join reply")
        }

        async fn stop(self) {
            let _ = self.stop.send(());
            self.server.await.expect("join").expect("serve");
        }
    }

    /// A character of a new account: (account, character).
    async fn character(db: &PgPool, name: &str) -> (Uuid, Uuid) {
        let account = Uuid::new_v4();
        let character = insert_character(
            db,
            &NewCharacter {
                id: Uuid::new_v4(),
                account_id: account,
                name: name.to_owned(),
                appearance: serde_json::json!({}),
            },
        )
        .await
        .expect("character");
        (account, character.id)
    }

    fn join(account: Uuid, character: Uuid, resume: Option<ResumeOf>) -> Join {
        Join {
            connection: ConnectionRef {
                gateway: BusId::try_from("gw-1".to_owned()).expect("id"),
                connection: CONNECTION,
            },
            account,
            character,
            resume,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn joins_wait_for_the_start_window_then_go_to_the_owner_of_the_cell() {
        with_test_schema(async |db| {
            WORLD_MIGRATOR.run(db).await.expect("migrate");
            let mut director = run(db).await;
            let (account, new) = character(db, "Westa").await;
            assert!(matches!(
                director.join(&join(account, new, None)).await,
                JoinReply::Refused { .. }
            ));
            let west = FakeSim::start(&director.bus, director.world_id, "sim-a", 1).await;
            let east = FakeSim::start(&director.bus, director.world_id, "sim-b", 1).await;
            director.table_with(&[&west.id, &east.id]).await;

            let reply = director.join(&join(account, new, None)).await;
            let JoinReply::Joined { sim, entity, .. } = reply else {
                panic!("expected joined, got {reply:?}");
            };
            assert_eq!(sim, west.id);
            let admit = west.admits()[0].clone();
            assert!(admit.login);
            assert_eq!(admit.entity, entity);
            assert_eq!((admit.position.x, admit.position.z), (WEST.x, WEST.z));

            let (account, saved) = character(db, "Easta").await;
            save_character_position(db, saved, &east_place(OLD_SAVE_MS))
                .await
                .expect("save");
            let reply = director.join(&join(account, saved, None)).await;
            let JoinReply::Joined {
                sim, entity: next, ..
            } = reply
            else {
                panic!("expected joined, got {reply:?}");
            };
            assert_eq!(sim, east.id);
            assert!(next > entity, "entity numbers rise");
            director.stop().await;
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_resume_sends_no_login_and_keeps_the_number() {
        with_test_schema(async |db| {
            WORLD_MIGRATOR.run(db).await.expect("migrate");
            let mut director = run(db).await;
            let sim = FakeSim::start(&director.bus, director.world_id, "sim-a", 1).await;
            director.table_with(&[&sim.id]).await;
            let (account, character) = character(db, "Resuma").await;
            let resume = ResumeOf {
                entity: RESUMED_ENTITY,
                handoffs: RESUMED_HANDOFFS,
                bundles_sent: RESUMED_BUNDLES,
            };
            let reply = director.join(&join(account, character, Some(resume))).await;
            assert!(matches!(
                reply,
                JoinReply::Joined {
                    entity: RESUMED_ENTITY,
                    ..
                }
            ));
            let admit = sim.admits()[0].clone();
            assert!(!admit.login);
            assert_eq!(admit.entity, RESUMED_ENTITY);
            assert_eq!(admit.handoffs, RESUMED_HANDOFFS);
            assert_eq!(admit.bundles_sent, RESUMED_BUNDLES);
            director.stop().await;
        })
        .await;
    }

    /// A saved place of the east sim's cells, written at `saved_at_ms`.
    fn east_place(saved_at_ms: u64) -> SavedPosition {
        SavedPosition {
            level: LEVEL.to_owned(),
            x: EAST_X,
            y: f64::from(WEST.y),
            z: f64::from(WEST.z),
            yaw: NO_YAW,
            saved_at_ms,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_login_reads_the_character_after_the_old_session_on_another_sim_is_saved() {
        with_test_schema(async |db| {
            WORLD_MIGRATOR.run(db).await.expect("migrate");
            let mut director = run(db).await;
            let (account, character) = character(db, "Takea").await;
            // The old session plays on the west sim (the start) and walked east since its last
            // save: its save at the takeover holds the east place.
            let west = FakeSim::releasing(
                &director.bus,
                director.world_id,
                "sim-a",
                1,
                Releasing::Saves {
                    db: db.clone(),
                    position: east_place(unix_ms()),
                },
            )
            .await;
            let east = FakeSim::start(&director.bus, director.world_id, "sim-b", 1).await;
            director.table_with(&[&west.id, &east.id]).await;
            let login = join(account, character, None);
            let started = Instant::now();
            let reply = director.join(&login).await;
            let JoinReply::Joined { sim, .. } = reply else {
                panic!("expected joined, got {reply:?}");
            };
            assert!(
                started.elapsed() >= SAVE_TIME,
                "the login waited for the save"
            );
            assert_eq!(sim, east.id, "the login starts from the old session's save");
            assert_eq!(east.admits()[0].position.x, EAST_X as f32);
            assert!(west.admits().is_empty());
            let release = Release {
                character,
                connection: login.connection.clone(),
            };
            assert_eq!(west.releases(), vec![release.clone()]);
            assert_eq!(east.releases(), vec![release], "every live sim is asked");
            director.stop().await;
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_login_goes_on_after_the_takeover_timeout_when_a_sim_does_not_answer() {
        with_test_schema(async |db| {
            WORLD_MIGRATOR.run(db).await.expect("migrate");
            let mut director = run(db).await;
            let (account, character) = character(db, "Stucka").await;
            let stuck = FakeSim::releasing(
                &director.bus,
                director.world_id,
                "sim-a",
                1,
                Releasing::Never,
            )
            .await;
            director.table_with(&[&stuck.id]).await;
            let started = Instant::now();
            let reply = director.join(&join(account, character, None)).await;
            assert!(matches!(reply, JoinReply::Joined { .. }), "{reply:?}");
            assert!(started.elapsed() >= TAKEOVER_TIMEOUT, "it waited");
            assert_eq!(stuck.admits().len(), 1);
            director.stop().await;
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_login_ends_its_wait_and_one_join_of_a_character_runs_at_a_time() {
        with_test_schema(async |db| {
            WORLD_MIGRATOR.run(db).await.expect("migrate");
            let mut director = run(db).await;
            let (account, character) = character(db, "Cancela").await;
            let stuck = FakeSim::releasing(
                &director.bus,
                director.world_id,
                "sim-a",
                1,
                Releasing::Never,
            )
            .await;
            director.table_with(&[&stuck.id]).await;
            let login = join(account, character, None);
            let (bus, world_id, waiting) = (director.bus.clone(), director.world_id, login.clone());
            let started = Instant::now();
            let first = tokio::spawn(async move {
                bus.request::<Join, JoinReply>(subject::director_join(world_id), &waiting, WAIT)
                    .await
                    .expect("join reply")
            });
            tokio::time::sleep(CANCEL_AFTER).await;
            let again = Join {
                connection: ConnectionRef {
                    connection: CONNECTION + 1,
                    ..login.connection.clone()
                },
                ..login.clone()
            };
            assert_eq!(
                director.join(&again).await,
                JoinReply::Refused {
                    reason: JOIN_RUNS.to_owned()
                },
                "a second join of the character waits for none"
            );
            director
                .bus
                .publish(
                    subject::director_join_cancel(director.world_id),
                    &JoinCancel {
                        connection: login.connection.clone(),
                    },
                )
                .await
                .expect("cancel");
            let reply = first.await.expect("join task");
            assert_eq!(
                reply,
                JoinReply::Refused {
                    reason: JoinRefusal::Cancelled.to_string()
                }
            );
            assert!(
                started.elapsed() < TAKEOVER_TIMEOUT,
                "the cancel ended the wait"
            );
            assert!(stuck.admits().is_empty(), "no sim takes the player");
            let reply = director.join(&again).await;
            assert!(
                matches!(reply, JoinReply::Joined { .. }),
                "the next join runs: {reply:?}"
            );
            director.stop().await;
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_join_for_another_account_or_character_is_refused() {
        with_test_schema(async |db| {
            WORLD_MIGRATOR.run(db).await.expect("migrate");
            let mut director = run(db).await;
            let (_, character) = character(db, "Othera").await;
            let sim = FakeSim::start(&director.bus, director.world_id, "sim-a", 1).await;
            director.table_with(&[&sim.id]).await;
            assert!(matches!(
                director.join(&join(Uuid::new_v4(), character, None)).await,
                JoinReply::Refused { .. }
            ));
            assert!(matches!(
                director
                    .join(&join(Uuid::new_v4(), Uuid::new_v4(), None))
                    .await,
                JoinReply::Refused { .. }
            ));
            assert!(sim.admits().is_empty());
            director.stop().await;
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_table_follows_the_sims_and_free_slots_reach_valkey() {
        with_test_schema(async |db| {
            WORLD_MIGRATOR.run(db).await.expect("migrate");
            let mut director = run(db).await;
            let first = FakeSim::start(&director.bus, director.world_id, "sim-a", 1).await;
            let second = FakeSim::start(&director.bus, director.world_id, "sim-b", 1).await;
            let table = director.table_with(&[&first.id, &second.id]).await;
            assert_eq!(table.owners.len(), 49);

            let queue = QueueSettings {
                world_id: director.world_id,
                capacity: ENTRY_LIMIT,
                stale_after_ms: STALE_AFTER_MS,
            };
            let admitted = async {
                loop {
                    let status = valkey()
                        .await
                        .update(
                            &queue,
                            Uuid::new_v4(),
                            QueueAction::Join {
                                character_id: Uuid::new_v4(),
                                new_ticket_id: Uuid::new_v4().to_string(),
                            },
                            QueueTime::StoreClock,
                        )
                        .await
                        .expect("queue");
                    if matches!(status, Some(QueueStatus::Admitted(_))) {
                        return;
                    }
                    tokio::time::sleep(HEARTBEAT).await;
                }
            };
            tokio::time::timeout(WAIT, admitted)
                .await
                .expect("free slots in time");

            second.beats.abort();
            director.table_with(&[&first.id]).await;
            director.stop().await;
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_maintenance_refuses_joins_resumes_and_queue_places_until_a_cancel() {
        /// A countdown far longer than the test.
        const COUNTDOWN_S: u64 = 3_600;
        const COUNTDOWN_MS: u64 = COUNTDOWN_S * 1_000;
        with_test_schema(async |db| {
            WORLD_MIGRATOR.run(db).await.expect("migrate");
            let mut director = run(db).await;
            let sim = FakeSim::start(&director.bus, director.world_id, "sim-a", 1).await;
            director.table_with(&[&sim.id]).await;
            director.free_slots_until(|free| free > 0).await;
            let (account, character) = character(db, "Mainta").await;
            assert_eq!(
                director.admin(AdminAction::CancelMaintenance).await,
                AdminReply::NotMine,
                "no countdown runs"
            );
            assert_eq!(
                director
                    .admin(AdminAction::StartMaintenance {
                        countdown_s: COUNTDOWN_S
                    })
                    .await,
                AdminReply::Done
            );
            let table = director
                .table_where(|table| table.maintenance_left_ms.is_some())
                .await;
            let left_ms = table.maintenance_left_ms.expect("time left");
            let wait_ms = u64::try_from(WAIT.as_millis()).expect("ms");
            assert!(left_ms <= COUNTDOWN_MS && left_ms + wait_ms > COUNTDOWN_MS);
            let refused = JoinReply::Refused {
                reason: MAINTENANCE.to_owned(),
            };
            assert_eq!(
                director.join(&join(account, character, None)).await,
                refused
            );
            let resume = ResumeOf {
                entity: RESUMED_ENTITY,
                handoffs: RESUMED_HANDOFFS,
                bundles_sent: RESUMED_BUNDLES,
            };
            assert_eq!(
                director.join(&join(account, character, Some(resume))).await,
                refused,
                "a resume is refused too"
            );
            director
                .free_slots_until(|free| free == NO_FREE_SLOTS)
                .await;
            assert!(sim.admits().is_empty(), "no admit reached the sim");

            assert_eq!(
                director.admin(AdminAction::CancelMaintenance).await,
                AdminReply::Done
            );
            director
                .table_where(|table| table.maintenance_left_ms.is_none())
                .await;
            assert!(matches!(
                director.join(&join(account, character, None)).await,
                JoinReply::Joined { .. }
            ));
            director.free_slots_until(|free| free > 0).await;
            director.stop().await;
        })
        .await;
    }
}
