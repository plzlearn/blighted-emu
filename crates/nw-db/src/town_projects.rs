// SPDX-License-Identifier: AGPL-3.0-or-later
//! The town projects of the territories (world migration 0045): one project per territory and
//! progression type, the points the town board missions add, and the upgrade tier a completed
//! project gives.
//!
//! Observed (retail claims 3086, wars and sieges findings "Town projects"): a completed project
//! is Blocking ([`PROJECT_BLOCKING`]) in the same claims state that shows its category's tier at
//! the project's level; later its slot is empty. Inferred: a project runs from its start to
//! its end time; at its end an Active project without its points is Expired ([`PROJECT_EXPIRED`])
//! and a Blocking one frees the slot ([`advance_town_projects`]); an Expired or Cancelled project
//! keeps its slot until the next start replaces it.
//!
//! A lifestyle project (world migration 0080) raises no upgrade: at its points it is Blocking
//! and its buff runs in the territory for the buff's time ([`lifestyle_buffs`]; Observed: the
//! planning board lists several running buffs with their ends, `Hivetownboardmissions`
//! 1781378033421). Inferred: the same buff again runs from its new start; a buff at its end
//! goes ([`advance_town_projects`]).

use sqlx::PgPool;
use uuid::Uuid;

use crate::conflicts::treasury_change;
use crate::error::DbError;
use crate::progression::{from_column, to_column};
use crate::social_graph::{TreasuryReason, narrow};

const TERRITORY_FIELD: &str = "town project territory id";
const KIND_FIELD: &str = "town project progression type";
const PROJECT_FIELD: &str = "town project id";
const NUMBER_FIELD: &str = "town project number";
const TIME_FIELD: &str = "town project time";

/// `SettlementProgressionState` Active: the missions add points (client enum `FUN_142f94920`).
pub const PROJECT_ACTIVE: u8 = 0;
/// `SettlementProgressionState` Completed (the always available project's state in every
/// retail claim).
pub const PROJECT_COMPLETED: u8 = 1;
/// `SettlementProgressionState` Expired: the project ended without its points, or the slot is
/// empty (Observed: `(0, type, 2)` for an empty slot).
pub const PROJECT_EXPIRED: u8 = 2;
/// `SettlementProgressionState` Cancelled.
pub const PROJECT_CANCELLED: u8 = 3;
/// `SettlementProgressionState` Blocking: the project completed and holds its slot to its end.
pub const PROJECT_BLOCKING: u8 = 4;

/// A town project as stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TownProject {
    /// The territory id.
    pub territory: u16,
    /// Its `TerritoryProgressionType`.
    pub kind: u8,
    /// The CRC-32 of its lowercase `ProjectId`.
    pub project: u32,
    /// The upgrade id it raises; `None` for a lifestyle project.
    pub upgrade: Option<u8>,
    /// The tier it gives.
    pub level: u8,
    /// The buff of a lifestyle project.
    pub buff: Option<ProjectBuff>,
    /// Its `SettlementProgressionState`.
    pub state: u8,
    /// The points the missions added.
    pub points: u32,
    /// The points it needs.
    pub needed: u32,
    /// The company that started it; the nil id for an Event project, which no company starts
    /// ([`run_event_projects`]).
    pub company: Uuid,
    /// When it started and when it ends, Unix ms.
    pub started_ms: u64,
    /// When it ends, Unix ms.
    pub ends_ms: u64,
}

/// A start a company's member asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectStart {
    /// The id of this start: the same start tried again (its answer was lost) finds its own
    /// project and is not refused, so a wallet payment is never given back for a running project.
    pub id: Uuid,
    /// The territory id.
    pub territory: u16,
    /// The project's `TerritoryProgressionType`.
    pub kind: u8,
    /// The CRC-32 of its lowercase `ProjectId`.
    pub project: u32,
    /// The upgrade id it raises; `None` for a lifestyle project.
    pub upgrade: Option<u8>,
    /// The tier it gives (the upgrade's tier must be one below).
    pub level: u8,
    /// The buff of a lifestyle project.
    pub buff: Option<ProjectBuff>,
    /// The points it needs.
    pub needed: u32,
    /// Its cost, hundredths of a coin.
    pub cost: u64,
    /// The company that must own the territory.
    pub company: Uuid,
    /// The member that starts it.
    pub character: Uuid,
    /// The company treasury pays (else the member's wallet paid already).
    pub from_treasury: bool,
    /// When it starts and when it ends, Unix ms.
    pub at_ms: u64,
    /// When it ends, Unix ms.
    pub ends_ms: u64,
}

/// The buff a lifestyle project gives its territory at its points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectBuff {
    /// The CRC-32 of the lowercase `LifestyleBuffEffectId`.
    pub crc: u32,
    /// How long it runs, ms.
    pub duration_ms: u64,
}

/// A buff that runs in a territory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LifestyleBuff {
    /// The territory id.
    pub territory: u16,
    /// The CRC-32 of the lowercase `LifestyleBuffEffectId`.
    pub buff: u32,
    /// When it ends, Unix ms.
    pub ends_ms: u64,
}

/// Why the database refused a start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectRefusal {
    /// The company does not own the territory.
    NotOwner,
    /// The type's slot runs an Active or Blocking project.
    SlotBusy,
    /// The upgrade's tier is not one below the project's level.
    WrongTier,
    /// The treasury has less than the cost.
    TooFewCoins,
}

/// What the database did with a start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectStarted {
    /// The project runs; the treasury's new balance when the treasury paid.
    Started {
        /// The treasury after the payment.
        treasury: Option<u64>,
    },
    /// It was refused; the treasury paid nothing.
    Refused(ProjectRefusal),
}

/// What a mission's points did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectProgress {
    /// No Active project of that type and upgrade runs in the territory.
    NoProject,
    /// The points were added.
    Added,
    /// The points completed the project: its upgrade got its level, or its buff runs.
    Completed,
}

type ProjectColumns = (
    i16,
    i16,
    i64,
    Option<i16>,
    i16,
    Option<i64>,
    Option<i64>,
    i16,
    i32,
    i32,
    Uuid,
    i64,
    i64,
);

/// A project's points after a mission: its points, needed points, level, buff CRC and buff time.
type PointsColumns = (i32, i32, i16, Option<i64>, Option<i64>);

fn project_of(columns: ProjectColumns) -> Result<TownProject, DbError> {
    let (
        territory,
        kind,
        project,
        upgrade,
        level,
        buff_crc,
        buff_ms,
        state,
        points,
        needed,
        company,
        started,
        ends,
    ) = columns;
    let buff = match buff_crc.zip(buff_ms) {
        Some((crc, ms)) => Some(ProjectBuff {
            crc: narrow(crc, PROJECT_FIELD)?,
            duration_ms: from_column(ms, TIME_FIELD)?,
        }),
        None => None,
    };
    Ok(TownProject {
        territory: narrow(i64::from(territory), TERRITORY_FIELD)?,
        kind: narrow(i64::from(kind), KIND_FIELD)?,
        project: narrow(project, PROJECT_FIELD)?,
        upgrade: upgrade
            .map(|upgrade| narrow(i64::from(upgrade), NUMBER_FIELD))
            .transpose()?,
        level: narrow(i64::from(level), NUMBER_FIELD)?,
        buff,
        state: narrow(i64::from(state), NUMBER_FIELD)?,
        points: narrow(i64::from(points), NUMBER_FIELD)?,
        needed: narrow(i64::from(needed), NUMBER_FIELD)?,
        company,
        started_ms: from_column(started, TIME_FIELD)?,
        ends_ms: from_column(ends, TIME_FIELD)?,
    })
}

/// Every town project, by territory and type.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails and [`DbError::OutOfRange`] for a stored
/// value the program's type cannot hold.
pub async fn town_projects(world: &PgPool) -> Result<Vec<TownProject>, DbError> {
    let rows: Vec<ProjectColumns> = sqlx::query_as(
        "SELECT territory_id, progression_type, project_crc, upgrade_id, level, buff_crc, \
         buff_ms, state, points, needed, \
         COALESCE(company_id, '00000000-0000-0000-0000-000000000000'::UUID), started_ms, ends_ms \
         FROM territory_project \
         ORDER BY territory_id, progression_type",
    )
    .fetch_all(world)
    .await?;
    rows.into_iter().map(project_of).collect()
}

/// The buffs that run in the territories, by territory and end.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails and [`DbError::OutOfRange`] for a stored
/// value the program's type cannot hold.
pub async fn lifestyle_buffs(world: &PgPool) -> Result<Vec<LifestyleBuff>, DbError> {
    let rows: Vec<(i16, i64, i64)> = sqlx::query_as(
        "SELECT territory_id, buff_crc, ends_ms FROM territory_lifestyle_buff \
         ORDER BY territory_id, ends_ms, buff_crc",
    )
    .fetch_all(world)
    .await?;
    rows.into_iter()
        .map(|(territory, buff, ends)| {
            Ok(LifestyleBuff {
                territory: narrow(i64::from(territory), TERRITORY_FIELD)?,
                buff: narrow(buff, PROJECT_FIELD)?,
                ends_ms: from_column(ends, TIME_FIELD)?,
            })
        })
        .collect()
}

/// Starts `start` in one transaction: the company owns the territory, the type's slot is free
/// (no Active or Blocking project before its end), the upgrade's tier (of a project that raises
/// one) is one below the level, and the treasury pays when it pays (reason `territory progression`). The new project replaces
/// an Expired or Cancelled one of its slot. A start whose id the slot holds already is the same
/// start tried again: it is started, and nothing is paid again.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a query fails and [`DbError::OutOfRange`] for a value the
/// columns cannot hold.
pub async fn start_town_project(
    world: &PgPool,
    start: &ProjectStart,
) -> Result<ProjectStarted, DbError> {
    let territory: i16 = narrow(i64::from(start.territory), TERRITORY_FIELD)?;
    let at_ms = to_column(start.at_ms, TIME_FIELD)?;
    let mut transaction = world.begin().await?;
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT company_id FROM territory_owner WHERE territory_id = $1 FOR UPDATE",
    )
    .bind(territory)
    .fetch_optional(&mut *transaction)
    .await?;
    if owner != Some(start.company) {
        return Ok(ProjectStarted::Refused(ProjectRefusal::NotOwner));
    }
    let slot: Option<(Uuid, bool)> = sqlx::query_as(
        "SELECT start_id, state IN ($3, $4) AND ends_ms > $5 FROM territory_project \
         WHERE territory_id = $1 AND progression_type = $2 FOR UPDATE",
    )
    .bind(territory)
    .bind(i16::from(start.kind))
    .bind(i16::from(PROJECT_ACTIVE))
    .bind(i16::from(PROJECT_BLOCKING))
    .bind(at_ms)
    .fetch_optional(&mut *transaction)
    .await?;
    match slot {
        Some((id, _)) if id == start.id => {
            let treasury = if start.from_treasury {
                let balance: i64 =
                    sqlx::query_scalar("SELECT treasury FROM company WHERE company_id = $1")
                        .bind(start.company)
                        .fetch_one(&mut *transaction)
                        .await?;
                Some(from_column(balance, NUMBER_FIELD)?)
            } else {
                None
            };
            return Ok(ProjectStarted::Started { treasury });
        }
        Some((_, true)) => return Ok(ProjectStarted::Refused(ProjectRefusal::SlotBusy)),
        _ => {}
    }
    if let Some(upgrade) = start.upgrade {
        let tier: Option<i16> = sqlx::query_scalar(
            "SELECT tier FROM territory_upgrade WHERE territory_id = $1 AND upgrade_id = $2",
        )
        .bind(territory)
        .bind(i16::from(upgrade))
        .fetch_optional(&mut *transaction)
        .await?;
        if i64::from(tier.unwrap_or(0)) + 1 != i64::from(start.level) {
            return Ok(ProjectStarted::Refused(ProjectRefusal::WrongTier));
        }
    }
    let treasury = if start.from_treasury {
        let change = -to_column(start.cost, NUMBER_FIELD)?;
        let paid = treasury_change(
            &mut transaction,
            start.company,
            start.character,
            change,
            TreasuryReason::TerritoryProgression,
        )
        .await?;
        let Some(balance) = paid else {
            return Ok(ProjectStarted::Refused(ProjectRefusal::TooFewCoins));
        };
        Some(balance)
    } else {
        None
    };
    sqlx::query(
        "INSERT INTO territory_project (territory_id, progression_type, project_crc, upgrade_id, \
         level, state, points, needed, company_id, character_id, started_ms, ends_ms, start_id, \
         buff_crc, buff_ms) \
         VALUES ($1, $2, $3, $4, $5, $6, 0, $7, $8, $9, $10, $11, $12, $13, $14) \
         ON CONFLICT (territory_id, progression_type) DO UPDATE SET \
         project_crc = excluded.project_crc, upgrade_id = excluded.upgrade_id, \
         buff_crc = excluded.buff_crc, buff_ms = excluded.buff_ms, \
         level = excluded.level, state = excluded.state, points = 0, needed = excluded.needed, \
         company_id = excluded.company_id, character_id = excluded.character_id, \
         started_ms = excluded.started_ms, ends_ms = excluded.ends_ms, \
         start_id = excluded.start_id",
    )
    .bind(territory)
    .bind(i16::from(start.kind))
    .bind(i64::from(start.project))
    .bind(start.upgrade.map(i16::from))
    .bind(i16::from(start.level))
    .bind(i16::from(PROJECT_ACTIVE))
    .bind(narrow::<i32>(i64::from(start.needed), NUMBER_FIELD)?)
    .bind(start.company)
    .bind(start.character)
    .bind(at_ms)
    .bind(to_column(start.ends_ms, TIME_FIELD)?)
    .bind(start.id)
    .bind(start.buff.map(|buff| i64::from(buff.crc)))
    .bind(
        start
            .buff
            .map(|buff| to_column(buff.duration_ms, TIME_FIELD))
            .transpose()?,
    )
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(ProjectStarted::Started { treasury })
}

/// Cancels the Active project `project` of `territory` for `company`, the territory's owner, at
/// Unix ms `at_ms`; false when no such project runs or the company does not own the territory.
/// Inferred: a cancelled project gives no coin back (no client text names a refund).
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn cancel_town_project(
    world: &PgPool,
    territory: u16,
    project: u32,
    company: Uuid,
    at_ms: u64,
) -> Result<bool, DbError> {
    let cancelled = sqlx::query(
        "UPDATE territory_project p SET state = $4 \
         FROM territory_owner o \
         WHERE p.territory_id = $1 AND p.project_crc = $2 AND p.state = $5 AND p.ends_ms > $6 \
         AND o.territory_id = p.territory_id AND o.company_id = $3",
    )
    .bind(narrow::<i16>(i64::from(territory), TERRITORY_FIELD)?)
    .bind(i64::from(project))
    .bind(company)
    .bind(i16::from(PROJECT_CANCELLED))
    .bind(i16::from(PROJECT_ACTIVE))
    .bind(to_column(at_ms, TIME_FIELD)?)
    .execute(world)
    .await?;
    Ok(cancelled.rows_affected() > 0)
}

/// Adds a mission's `points` at Unix ms `at_ms` to the Active project of type `kind` that raises
/// `upgrade` (none: a lifestyle project) in `territory`; at its needed points it is Blocking and
/// its upgrade gets its level, or its buff runs from `at_ms` for its time, in one transaction.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a query fails.
pub async fn add_project_points(
    world: &PgPool,
    territory: u16,
    kind: u8,
    upgrade: Option<u8>,
    points: u32,
    at_ms: u64,
) -> Result<ProjectProgress, DbError> {
    let territory: i16 = narrow(i64::from(territory), TERRITORY_FIELD)?;
    let at = to_column(at_ms, TIME_FIELD)?;
    let mut transaction = world.begin().await?;
    let added: Option<PointsColumns> = sqlx::query_as(
        "UPDATE territory_project SET points = points + $4 \
         WHERE territory_id = $1 AND progression_type = $2 AND upgrade_id IS NOT DISTINCT FROM $3 \
         AND state = $5 AND ends_ms > $6 RETURNING points, needed, level, buff_crc, buff_ms",
    )
    .bind(territory)
    .bind(i16::from(kind))
    .bind(upgrade.map(i16::from))
    .bind(narrow::<i32>(i64::from(points), NUMBER_FIELD)?)
    .bind(i16::from(PROJECT_ACTIVE))
    .bind(at)
    .fetch_optional(&mut *transaction)
    .await?;
    let Some((total, needed, level, buff_crc, buff_ms)) = added else {
        return Ok(ProjectProgress::NoProject);
    };
    if total < needed {
        transaction.commit().await?;
        return Ok(ProjectProgress::Added);
    }
    sqlx::query(
        "UPDATE territory_project SET state = $3 \
         WHERE territory_id = $1 AND progression_type = $2",
    )
    .bind(territory)
    .bind(i16::from(kind))
    .bind(i16::from(PROJECT_BLOCKING))
    .execute(&mut *transaction)
    .await?;
    if let Some(upgrade) = upgrade {
        sqlx::query(
            "INSERT INTO territory_upgrade (territory_id, upgrade_id, tier) VALUES ($1, $2, $3) \
             ON CONFLICT (territory_id, upgrade_id) DO UPDATE \
             SET tier = GREATEST(territory_upgrade.tier, excluded.tier)",
        )
        .bind(territory)
        .bind(i16::from(upgrade))
        .bind(level)
        .execute(&mut *transaction)
        .await?;
    }
    if let Some((buff, run_ms)) = buff_crc.zip(buff_ms) {
        sqlx::query(
            "INSERT INTO territory_lifestyle_buff (territory_id, buff_crc, ends_ms) \
             VALUES ($1, $2, $3) ON CONFLICT (territory_id, buff_crc) DO UPDATE \
             SET ends_ms = excluded.ends_ms",
        )
        .bind(territory)
        .bind(buff)
        .bind(at.saturating_add(run_ms))
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;
    Ok(ProjectProgress::Completed)
}

/// Gives each Active project of the world the points its content row needs now, `needs` being
/// `(project CRC-32, TerritoryProgressionNeeded)`: a row keeps the needed points of its start,
/// so a content change (a datasheet override) reaches the running projects only here. A
/// project that then has its needed points completes at Unix ms `at_ms`
/// ([`add_project_points`] with no points). The count of projects changed.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a query fails and [`DbError::OutOfRange`] for a value the
/// columns cannot hold.
pub async fn sync_project_needs(
    world: &PgPool,
    needs: &[(u32, u32)],
    at_ms: u64,
) -> Result<u64, DbError> {
    let crcs: Vec<i64> = needs.iter().map(|(crc, _)| i64::from(*crc)).collect();
    let needed = needs
        .iter()
        .map(|(_, needed)| narrow::<i32>(i64::from(*needed), NUMBER_FIELD))
        .collect::<Result<Vec<_>, _>>()?;
    let changed: Vec<(i16, i16, Option<i16>, i32, i32)> = sqlx::query_as(
        "UPDATE territory_project AS project SET needed = need.needed \
         FROM UNNEST($1::BIGINT[], $2::INTEGER[]) AS need(crc, needed) \
         WHERE project.project_crc = need.crc AND project.state = $3 \
         AND project.needed <> need.needed \
         RETURNING project.territory_id, project.progression_type, project.upgrade_id, \
         project.points, project.needed",
    )
    .bind(&crcs)
    .bind(&needed)
    .bind(i16::from(PROJECT_ACTIVE))
    .fetch_all(world)
    .await?;
    for (territory, kind, upgrade, points, needed) in &changed {
        if points < needed {
            continue;
        }
        add_project_points(
            world,
            narrow(i64::from(*territory), TERRITORY_FIELD)?,
            narrow(i64::from(*kind), NUMBER_FIELD)?,
            upgrade
                .map(|upgrade| narrow(i64::from(upgrade), NUMBER_FIELD))
                .transpose()?,
            0,
            at_ms,
        )
        .await?;
    }
    Ok(u64::try_from(changed.len()).unwrap_or(u64::MAX))
}

/// One tier's Event project ([`run_event_projects`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventProject {
    /// The CRC-32 of its lowercase `ProjectId`.
    pub project: u32,
    /// `TerritoryProgressionNeeded`: the points it needs.
    pub needed: u32,
}

/// Runs the Event project of each territory of `territories` at Unix ms `now_ms` (world
/// migration 5006): the project of the territory's tier of `upgrade` (`projects[tier - 1]`; a
/// territory without that upgrade has tier 1), Active of progression type `kind` until
/// `ends_ms`, its points kept while the same project runs; its completion
/// ([`add_project_points`]) raises the tier to the next one. A territory past the last project
/// runs none. No company starts it, so the row names none. The count of projects started.
///
/// Every sim runs this at its territory read: a start that another sim made already (the same
/// project Active) changes nothing but the end.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a query fails and [`DbError::OutOfRange`] for a value the
/// columns cannot hold.
pub async fn run_event_projects(
    world: &PgPool,
    territories: &[u16],
    kind: u8,
    upgrade: u8,
    projects: &[EventProject],
    now_ms: u64,
    ends_ms: u64,
) -> Result<u64, DbError> {
    let now = to_column(now_ms, TIME_FIELD)?;
    let ends = to_column(ends_ms, TIME_FIELD)?;
    let crcs: Vec<i64> = projects
        .iter()
        .map(|project| i64::from(project.project))
        .collect();
    let needed = projects
        .iter()
        .map(|project| narrow::<i32>(i64::from(project.needed), NUMBER_FIELD))
        .collect::<Result<Vec<_>, _>>()?;
    let territories = territories
        .iter()
        .map(|territory| narrow::<i16>(i64::from(*territory), TERRITORY_FIELD))
        .collect::<Result<Vec<_>, _>>()?;
    let mut transaction = world.begin().await?;
    let mut started = 0;
    for territory in &territories {
        let done = sqlx::query(
            "INSERT INTO territory_project (territory_id, progression_type, project_crc, \
             upgrade_id, level, state, points, needed, company_id, character_id, started_ms, \
             ends_ms, start_id) \
             SELECT $1, $2, ($3::BIGINT[])[t], $4, t + 1, $5, 0, ($6::INTEGER[])[t], NULL, NULL, \
             $7, $8, $9 \
             FROM (SELECT GREATEST(COALESCE((SELECT tier FROM territory_upgrade \
             WHERE territory_id = $1 AND upgrade_id = $4), 1), 1) AS t) AS tier \
             WHERE t <= cardinality($3::BIGINT[]) \
             ON CONFLICT (territory_id, progression_type) DO UPDATE SET \
             project_crc = excluded.project_crc, upgrade_id = excluded.upgrade_id, \
             level = excluded.level, state = excluded.state, points = 0, \
             needed = excluded.needed, company_id = NULL, character_id = NULL, \
             started_ms = excluded.started_ms, ends_ms = excluded.ends_ms, \
             start_id = excluded.start_id, buff_crc = NULL, buff_ms = NULL \
             WHERE NOT (territory_project.state = $5 \
             AND territory_project.project_crc = excluded.project_crc \
             AND territory_project.ends_ms > $7)",
        )
        .bind(territory)
        .bind(i16::from(kind))
        .bind(&crcs)
        .bind(i16::from(upgrade))
        .bind(i16::from(PROJECT_ACTIVE))
        .bind(&needed)
        .bind(now)
        .bind(ends)
        .bind(Uuid::new_v4())
        .execute(&mut *transaction)
        .await?;
        started += done.rows_affected();
    }
    sqlx::query(
        "UPDATE territory_project SET ends_ms = $4 \
         WHERE territory_id = ANY($1) AND progression_type = $2 AND state = $3 \
         AND ends_ms > $5 AND ends_ms < $4",
    )
    .bind(&territories)
    .bind(i16::from(kind))
    .bind(i16::from(PROJECT_ACTIVE))
    .bind(ends)
    .bind(now)
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(started)
}

/// Ends the projects whose end is at or before Unix ms `now_ms`: an Active one is Expired, a
/// Blocking one frees its slot; the buffs whose end it is go. The count of projects and buffs
/// changed.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a query fails.
pub async fn advance_town_projects(world: &PgPool, now_ms: u64) -> Result<u64, DbError> {
    let now = to_column(now_ms, TIME_FIELD)?;
    let mut transaction = world.begin().await?;
    let expired =
        sqlx::query("UPDATE territory_project SET state = $1 WHERE state = $2 AND ends_ms <= $3")
            .bind(i16::from(PROJECT_EXPIRED))
            .bind(i16::from(PROJECT_ACTIVE))
            .bind(now)
            .execute(&mut *transaction)
            .await?;
    let freed = sqlx::query("DELETE FROM territory_project WHERE state = $1 AND ends_ms <= $2")
        .bind(i16::from(PROJECT_BLOCKING))
        .bind(now)
        .execute(&mut *transaction)
        .await?;
    let ended = sqlx::query("DELETE FROM territory_lifestyle_buff WHERE ends_ms <= $1")
        .bind(now)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(expired.rows_affected() + freed.rows_affected() + ended.rows_affected())
}

#[cfg(all(test, feature = "infra"))]
mod infra_tests {
    use super::*;
    use crate::migrate::WORLD_MIGRATOR;
    use crate::territory::infra_tests::company;
    use crate::test_db::with_test_schema;
    use crate::{change_treasury, set_territory_owner, territory_upgrades};

    /// Made-up names and numbers; `CookingProjectId2`'s level, points and cost (build 25810808).
    const TERRITORY: u16 = 6;
    const OWNER: &str = "Made Up Governors";
    const OTHER: &str = "Made Up Rivals";
    const COOKING: u8 = 3;
    const PROJECT: u32 = 0x00c0_ffee;
    const LEVEL: u8 = 2;
    const NEEDED: u32 = 1500;
    const COST: u64 = 500_000;
    const TREASURY: i64 = 600_000;
    const START_MS: u64 = 1_900_000_000_000;
    const DAY_MS: u64 = 86_400_000;
    const SETTLEMENT: u8 = 2;

    fn start(company: Uuid, character: Uuid, from_treasury: bool) -> ProjectStart {
        ProjectStart {
            id: Uuid::new_v4(),
            territory: TERRITORY,
            kind: SETTLEMENT,
            project: PROJECT,
            upgrade: Some(COOKING),
            level: LEVEL,
            buff: None,
            needed: NEEDED,
            cost: COST,
            company,
            character,
            from_treasury,
            at_ms: START_MS,
            ends_ms: START_MS + DAY_MS,
        }
    }

    async fn cooking_tier(pool: &PgPool) -> u8 {
        territory_upgrades(pool)
            .await
            .expect("upgrades")
            .iter()
            .find(|row| row.territory == TERRITORY && row.upgrade == COOKING)
            .map_or(0, |row| row.tier)
    }

    #[tokio::test]
    async fn a_project_starts_once_takes_points_and_raises_its_upgrade() {
        with_test_schema(async |pool| {
            WORLD_MIGRATOR.run(pool).await.expect("migrate");
            let owner = company(pool, OWNER, 1).await;
            let other = company(pool, OTHER, 2).await;
            let member = Uuid::new_v4();
            change_treasury(pool, owner, member, TREASURY, TreasuryReason::Deposit)
                .await
                .expect("deposit");
            set_territory_owner(pool, TERRITORY, OWNER)
                .await
                .expect("owner");
            let refused = ProjectStarted::Refused;
            assert_eq!(
                start_town_project(pool, &start(other, member, false))
                    .await
                    .expect("start"),
                refused(ProjectRefusal::NotOwner)
            );
            assert_eq!(
                start_town_project(pool, &start(owner, member, true))
                    .await
                    .expect("start"),
                refused(ProjectRefusal::WrongTier),
                "level 2 needs tier 1"
            );
            crate::set_territory_upgrade(
                pool,
                &crate::TerritoryUpgrade {
                    territory: TERRITORY,
                    upgrade: COOKING,
                    tier: LEVEL - 1,
                },
            )
            .await
            .expect("tier");
            let balance = u64::try_from(TREASURY).expect("treasury") - COST;
            let paid = start(owner, member, true);
            for _ in 0..2 {
                assert_eq!(
                    start_town_project(pool, &paid).await.expect("start"),
                    ProjectStarted::Started {
                        treasury: Some(balance)
                    },
                    "a retried start is started once and paid once"
                );
            }
            assert_eq!(
                start_town_project(pool, &start(owner, member, false))
                    .await
                    .expect("start"),
                refused(ProjectRefusal::SlotBusy)
            );
            let at = START_MS + 1;
            let add = async |points| {
                add_project_points(pool, TERRITORY, SETTLEMENT, Some(COOKING), points, at)
                    .await
                    .expect("points")
            };
            assert_eq!(
                add_project_points(pool, TERRITORY, SETTLEMENT, Some(COOKING + 1), 10, at)
                    .await
                    .expect("points"),
                ProjectProgress::NoProject,
                "another category"
            );
            assert_eq!(add(NEEDED - 1).await, ProjectProgress::Added);
            assert_eq!(cooking_tier(pool).await, LEVEL - 1);
            assert_eq!(add(1).await, ProjectProgress::Completed);
            assert_eq!(cooking_tier(pool).await, LEVEL);
            assert_eq!(add(1).await, ProjectProgress::NoProject, "Blocking");
            let stored = town_projects(pool).await.expect("projects");
            assert_eq!(
                stored
                    .iter()
                    .map(|p| (p.state, p.points))
                    .collect::<Vec<_>>(),
                [(PROJECT_BLOCKING, NEEDED)]
            );
            assert_eq!(
                advance_town_projects(pool, START_MS + DAY_MS)
                    .await
                    .expect("advance"),
                1
            );
            assert!(
                town_projects(pool).await.expect("projects").is_empty(),
                "slot free"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn a_project_expires_at_its_end_or_is_cancelled_by_the_owner() {
        with_test_schema(async |pool| {
            WORLD_MIGRATOR.run(pool).await.expect("migrate");
            let owner = company(pool, OWNER, 1).await;
            let other = company(pool, OTHER, 2).await;
            let member = Uuid::new_v4();
            set_territory_owner(pool, TERRITORY, OWNER)
                .await
                .expect("owner");
            crate::set_territory_upgrade(
                pool,
                &crate::TerritoryUpgrade {
                    territory: TERRITORY,
                    upgrade: COOKING,
                    tier: LEVEL - 1,
                },
            )
            .await
            .expect("tier");
            assert_eq!(
                start_town_project(pool, &start(owner, member, true))
                    .await
                    .expect("start"),
                ProjectStarted::Refused(ProjectRefusal::TooFewCoins)
            );
            assert!(town_projects(pool).await.expect("projects").is_empty());
            let wallet = start(owner, member, false);
            assert_eq!(
                start_town_project(pool, &wallet).await.expect("start"),
                ProjectStarted::Started { treasury: None }
            );
            assert!(
                !cancel_town_project(pool, TERRITORY, PROJECT, other, START_MS)
                    .await
                    .expect("cancel"),
                "not the owner"
            );
            assert!(
                cancel_town_project(pool, TERRITORY, PROJECT, owner, START_MS)
                    .await
                    .expect("cancel")
            );
            assert_eq!(
                town_projects(pool).await.expect("projects")[0].state,
                PROJECT_CANCELLED
            );
            assert_eq!(
                start_town_project(pool, &start(owner, member, false))
                    .await
                    .expect("start"),
                ProjectStarted::Started { treasury: None },
                "a cancelled project frees its slot for a new start"
            );
            assert_eq!(
                advance_town_projects(pool, START_MS + DAY_MS)
                    .await
                    .expect("advance"),
                1
            );
            assert_eq!(
                town_projects(pool).await.expect("projects")[0].state,
                PROJECT_EXPIRED
            );
            assert_eq!(
                cooking_tier(pool).await,
                LEVEL - 1,
                "no tier for an expired one"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn a_lifestyle_project_needs_no_tier_and_runs_its_buff_at_its_points() {
        /// `EngineersPatienceProjectId`'s type, buff time and points (build 25810808).
        const LIFESTYLE: u8 = 3;
        const BUFF: ProjectBuff = ProjectBuff {
            crc: 1_962_006_076,
            duration_ms: 3 * DAY_MS,
        };
        const LIFESTYLE_NEEDED: u32 = 1000;
        with_test_schema(async |pool| {
            WORLD_MIGRATOR.run(pool).await.expect("migrate");
            let owner = company(pool, OWNER, 1).await;
            let member = Uuid::new_v4();
            set_territory_owner(pool, TERRITORY, OWNER)
                .await
                .expect("owner");
            let lifestyle = ProjectStart {
                kind: LIFESTYLE,
                upgrade: None,
                level: 1,
                buff: Some(BUFF),
                needed: LIFESTYLE_NEEDED,
                ..start(owner, member, false)
            };
            assert_eq!(
                start_town_project(pool, &lifestyle).await.expect("start"),
                ProjectStarted::Started { treasury: None },
                "no tier to check"
            );
            let at = START_MS + 1;
            assert_eq!(
                add_project_points(pool, TERRITORY, LIFESTYLE, Some(COOKING), 10, at)
                    .await
                    .expect("points"),
                ProjectProgress::NoProject,
                "an upgrade's points"
            );
            assert_eq!(
                add_project_points(pool, TERRITORY, LIFESTYLE, None, LIFESTYLE_NEEDED, at)
                    .await
                    .expect("points"),
                ProjectProgress::Completed
            );
            let stored = town_projects(pool).await.expect("projects");
            assert_eq!(
                stored
                    .iter()
                    .map(|p| (p.upgrade, p.buff, p.state))
                    .collect::<Vec<_>>(),
                [(None, Some(BUFF), PROJECT_BLOCKING)]
            );
            let running = LifestyleBuff {
                territory: TERRITORY,
                buff: BUFF.crc,
                ends_ms: at + BUFF.duration_ms,
            };
            assert_eq!(lifestyle_buffs(pool).await.expect("buffs"), [running]);
            assert_eq!(cooking_tier(pool).await, 0, "no upgrade");
            assert_eq!(
                advance_town_projects(pool, START_MS + DAY_MS)
                    .await
                    .expect("advance"),
                1,
                "the slot is free and the buff runs on"
            );
            assert_eq!(lifestyle_buffs(pool).await.expect("buffs"), [running]);
            assert_eq!(
                advance_town_projects(pool, running.ends_ms)
                    .await
                    .expect("advance"),
                1
            );
            assert!(lifestyle_buffs(pool).await.expect("buffs").is_empty());
        })
        .await;
    }

    #[tokio::test]
    async fn a_running_project_takes_today_s_needs_and_completes_at_them() {
        /// Lower than the 1500 of the start, and below the points it has.
        const LOWER: u32 = 150;
        const POINTS: u32 = 200;
        with_test_schema(async |pool| {
            WORLD_MIGRATOR.run(pool).await.expect("migrate");
            let owner = company(pool, OWNER, 1).await;
            let member = Uuid::new_v4();
            change_treasury(pool, owner, member, TREASURY, TreasuryReason::Deposit)
                .await
                .expect("deposit");
            set_territory_owner(pool, TERRITORY, OWNER)
                .await
                .expect("owner");
            crate::set_territory_upgrade(
                pool,
                &crate::TerritoryUpgrade {
                    territory: TERRITORY,
                    upgrade: COOKING,
                    tier: LEVEL - 1,
                },
            )
            .await
            .expect("tier");
            start_town_project(pool, &start(owner, member, true))
                .await
                .expect("start");
            let at = START_MS + 1;
            add_project_points(pool, TERRITORY, SETTLEMENT, Some(COOKING), POINTS, at)
                .await
                .expect("points");
            assert_eq!(
                sync_project_needs(pool, &[(PROJECT, NEEDED)], at)
                    .await
                    .expect("sync"),
                0,
                "the same needs change nothing"
            );
            assert_eq!(cooking_tier(pool).await, LEVEL - 1);
            assert_eq!(
                sync_project_needs(pool, &[(PROJECT + 1, LOWER), (PROJECT, LOWER)], at)
                    .await
                    .expect("sync"),
                1
            );
            assert_eq!(
                cooking_tier(pool).await,
                LEVEL,
                "past its new needs it completed"
            );
            let project = town_projects(pool).await.expect("projects");
            assert_eq!(
                (project[0].state, project[0].needed),
                (PROJECT_BLOCKING, LOWER)
            );
        })
        .await;
    }

    #[tokio::test]
    async fn an_event_project_runs_by_itself_keeps_its_points_and_raises_its_tier() {
        // The old build's Event projects: `EventProjectId` 3000 points, `EventProjectId2` 5000.
        const EVENT: u8 = 7;
        const EVENT_UPGRADE: u8 = 20;
        const FIRST: u32 = 0x0e0e_0001;
        const SECOND: u32 = 0x0e0e_0002;
        let projects = [
            EventProject {
                project: FIRST,
                needed: 3000,
            },
            EventProject {
                project: SECOND,
                needed: 5000,
            },
        ];
        let tier = |upgrades: Vec<crate::TerritoryUpgrade>| {
            upgrades
                .iter()
                .find(|row| row.territory == TERRITORY && row.upgrade == EVENT_UPGRADE)
                .map(|row| row.tier)
        };
        with_test_schema(async |pool| {
            WORLD_MIGRATOR.run(pool).await.expect("migrate");
            let run = |now_ms: u64| {
                run_event_projects(
                    pool,
                    &[TERRITORY],
                    EVENT,
                    EVENT_UPGRADE,
                    &projects,
                    now_ms,
                    now_ms + DAY_MS,
                )
            };
            assert_eq!(run(START_MS).await.expect("run"), 1, "no company needed");
            let running = town_projects(pool).await.expect("read");
            assert_eq!(running.len(), 1);
            assert_eq!(running[0].project, FIRST);
            assert_eq!(running[0].level, 2, "tier 1 runs the project to tier 2");
            assert_eq!(running[0].company, Uuid::nil());
            add_project_points(
                pool,
                TERRITORY,
                EVENT,
                Some(EVENT_UPGRADE),
                1000,
                START_MS + 1,
            )
            .await
            .expect("points");
            assert_eq!(
                run(START_MS + 2).await.expect("run again"),
                0,
                "another sim's read changes nothing"
            );
            let running = town_projects(pool).await.expect("read");
            assert_eq!(running[0].points, 1000, "the points stay");
            assert_eq!(running[0].ends_ms, START_MS + 2 + DAY_MS, "it runs on");
            assert_eq!(
                add_project_points(
                    pool,
                    TERRITORY,
                    EVENT,
                    Some(EVENT_UPGRADE),
                    2000,
                    START_MS + 3
                )
                .await
                .expect("points"),
                ProjectProgress::Completed
            );
            assert_eq!(
                tier(crate::territory_upgrades(pool).await.expect("tiers")),
                Some(2)
            );
            assert_eq!(run(START_MS + 4).await.expect("next tier"), 1);
            let running = town_projects(pool).await.expect("read");
            assert_eq!(
                (running[0].project, running[0].state, running[0].points),
                (SECOND, PROJECT_ACTIVE, 0)
            );
            add_project_points(
                pool,
                TERRITORY,
                EVENT,
                Some(EVENT_UPGRADE),
                5000,
                START_MS + 5,
            )
            .await
            .expect("points");
            assert_eq!(
                tier(crate::territory_upgrades(pool).await.expect("tiers")),
                Some(3)
            );
            assert_eq!(
                run(START_MS + 6).await.expect("last tier"),
                0,
                "the last tier runs none"
            );
            assert_eq!(
                town_projects(pool).await.expect("read")[0].state,
                PROJECT_BLOCKING
            );
        })
        .await;
    }
}
