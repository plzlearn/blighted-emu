// SPDX-License-Identifier: AGPL-3.0-or-later
//! A player's stamina (stamina-wire session note, retail tutorial capture).
//!
//! Only three things take stamina (Observed): a dodge on land (45), a dash in the water (50) and
//! a mob hit on a blocking player (its block stamina). Each starts the regen delay of 1 s: the
//! state's `regen` child counts the seconds left down to 0, then `cur` grows by 33.33 per
//! second to the max. A land dodge starts the delay once more 500 ms after the press (Inferred:
//! the end of the roll), and so does each release of the block key. No regen runs while the
//! block key is held (newchar-retail: `cur` stayed 54.79 from 418195 to 421256 with block held).
//! Raising a block costs nothing (no `cur` drop at the block starts at 410572 and 418156,
//! although `StaminaData` lists `Block` 10). Attacks, sprinting and swimming cost nothing;
//! `max` and `multMax` never change. `multRegen` is the regen multiple of the held effects, and
//! `winded` counts the seconds of an exhaustion down ([`Stamina::tick`]).
//!
//! [`Stamina::tick`] runs once per server tick; [`Stamina::take_change`] gives the children
//! that changed since the last bundle, as retail sends them: `cur` and `regen` at a spend, `regen`
//! alone while the delay runs, `cur` alone while it grows.

use nw_messages::StaminaState;

/// Full stamina of a player (vitals row `Player`, `StaminaBaseMax`).
pub(super) const MAX_STAMINA: f32 = 100.0;
/// The stamina a dodge on land takes (`StaminaData` `Dodge`; retail 42 of 42 land dodges).
pub(super) const DODGE_STAMINA: f32 = 45.0;
/// The stamina a dash in the water takes (`StaminaData` `Swim_Dash`; retail 3 of 3).
pub(super) const SWIM_DASH_STAMINA: f32 = 50.0;
/// A dodge needs more stamina than this (`playeractions_dodge.actionlist`, action `Dodge`:
/// `IfStaminaValue ComparisonValue="0.0" ComparisonType="GreaterThan"`).
const DODGE_MIN_STAMINA: f32 = 0.0;
/// A spend that leaves the stamina at or below this exhausts the player
/// (`playeractions_global.actionlist`, action `Exhausted`: `IfStaminaValue ComparisonValue="0.00"
/// ComparisonValueIsPercentage="true" ComparisonType="LessThanOrEqual"`); it stays exhausted until
/// the stamina is full again (its deactivation `ComparisonValue="1.00"` `Equal`).
const EXHAUSTED_AT_STAMINA: f32 = 0.0;
/// The regen delay after a spend (vitals row `Player`, `StaminaRegenDelay` 1 s).
const REGEN_DELAY_MS: u64 = 1_000;
/// The regen delay that a blocked hit's first message shows: one tick of the delay is gone
/// (retail `regen` 0.9667 in the first message of all 10 blocked hits).
const BLOCKED_DELAY_MS: u64 = 967;
/// When a land dodge starts the regen delay again, after the press (retail: +501 to +581 ms in
/// 40 of 42 dodges).
const DODGE_RESTART_MS: u64 = 500;
/// Stamina that regen gives per second (retail: 1.111 per 33 ms tick, 1.6665 per 50 ms tick).
const REGEN_PER_SECOND: f32 = 100.0 / 3.0;
/// Milliseconds per second.
const MS_PER_SECOND: f32 = 1_000.0;
/// The regen multiple with no effect that changes it (`multRegen` of the first state).
const PLAIN_REGEN_SCALE: f32 = 1.0;
/// How long `winded` counts down after a spend that exhausts the player. Observed (component 42
/// of 60 open world ledgers): every one of the 100 exhaustions sent `cur` 0 with `winded` 2.0,
/// which then fell by 1/30 a 33 ms tick to 0 (`CATACOMBS6`, 136.121 s to 138.125 s). Inferred:
/// the sum of the vitals row `Player`'s `StaminaFullyDepletedDelay` (1 s) and
/// `StaminaRegenDelayOnEmpty` (1 s).
const WINDED_MS: u64 = 2_000;

/// The records of 1/30 s from an exhausting dodge to the one the client is not exhausted in.
/// Observed (client log of the native extension, live 2026-12-20): 135 after 7 of 7 presses, the
/// 4.5 s of [`DODGE_RESTART_MS`], [`REGEN_DELAY_MS`] and the regen; ours took 136 or 137.
const EXHAUSTED_RECORDS: u16 = 135;
/// How far the ticks may be from a full stamina for [`EXHAUSTED_RECORDS`] to end the exhaustion
/// or to hold its end back, in records: a longer one (a held block, another regen) ends by its
/// ticks.
const EXHAUSTED_SLACK_RECORDS: u16 = 4;
/// Milliseconds per record.
const RECORD_MS: f32 = 1_000.0 / 30.0;

/// What a blocked hit does to the guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Guard {
    /// The block holds: stamina is left.
    Held,
    /// The hit took the last stamina: the guard breaks.
    Broken,
}

/// What a dodge press does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dodge {
    /// A roll on land.
    Roll,
    /// A dash in the water: no second start of the delay.
    SwimDash,
}

impl Dodge {
    const fn cost(self) -> f32 {
        match self {
            Self::Roll => DODGE_STAMINA,
            Self::SwimDash => SWIM_DASH_STAMINA,
        }
    }
}

/// A player's stamina and what of it the client does not know yet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Stamina {
    cur: f32,
    /// What is left of the regen delay.
    delay_ms: u64,
    /// When a land dodge starts the delay again.
    restart_at_ms: Option<u64>,
    /// The time of the last tick.
    last_tick_ms: Option<u64>,
    /// The delay ended and regen has not sent its first step yet.
    regen_starting: bool,
    /// What the tick that ended the delay held past its end, for the first regen step, ms.
    regen_carry_ms: u64,
    /// The block key is held: no regen.
    block_held: bool,
    /// A hit reaction that started while the player blocked holds the regen until then
    /// (`DisableStaminaRegen` of the `Reaction` action, [`Stamina::hold_regen_until`]).
    regen_held_until_ms: Option<u64>,
    /// A spend took the stamina to [`EXHAUSTED_AT_STAMINA`] and it is not full again yet: the
    /// player is exhausted and does not dodge.
    exhausted: bool,
    /// The client's records since the spend that exhausted the player.
    exhausted_records: u16,
    /// The regen multiple the client has (`multRegen`).
    regen_scale: f32,
    /// What is left of the exhaustion's `winded` countdown.
    winded_ms: u64,
    /// The children that changed since the last [`Stamina::take_change`].
    change: StaminaState,
}

impl Default for Stamina {
    fn default() -> Self {
        Self {
            cur: MAX_STAMINA,
            delay_ms: 0,
            restart_at_ms: None,
            last_tick_ms: None,
            regen_starting: false,
            regen_carry_ms: 0,
            block_held: false,
            regen_held_until_ms: None,
            exhausted: false,
            exhausted_records: 0,
            regen_scale: PLAIN_REGEN_SCALE,
            winded_ms: 0,
            change: StaminaState::default(),
        }
    }
}

impl Stamina {
    /// The stamina a saved player had, from 0 to the max (a login); the client gets it with
    /// the next change.
    pub(super) fn restored(cur: f32) -> Self {
        let cur = cur.clamp(0.0, MAX_STAMINA);
        Self {
            cur,
            change: StaminaState {
                cur: Some(cur),
                ..StaminaState::default()
            },
            ..Self::default()
        }
    }

    /// The stamina now.
    pub(super) const fn current(&self) -> f32 {
        self.cur
    }

    /// The stamina now in whole segments, as the players who see this one get it (slot-0 child
    /// 44, [`nw_messages::stamina_segments`]).
    pub(super) fn segments(&self) -> u8 {
        nw_messages::stamina_segments(self.cur, MAX_STAMINA)
    }

    /// The stamina now as a share of the max.
    pub(super) fn share(&self) -> f64 {
        f64::from(self.cur / MAX_STAMINA)
    }

    /// A dodge press at `now_ms`: while the stamina is above [`DODGE_MIN_STAMINA`] and the player
    /// is not exhausted it takes its stamina, at most all of it, and gives `true`; else it gives
    /// `false` and changes nothing (`Dodge`: `Not IfExternalCondition Exhausted`). Observed (live
    /// 2026-12-03 17:21:48 UTC, a flail and shield, records 6214 and 6246): after four dodges the
    /// client played its exhausted stand (`3973`) and started no roll at the next two presses;
    /// ours rolled, and the client took our rolls over and was pulled 1.4 m.
    pub(super) fn dodge(&mut self, dodge: Dodge, now_ms: u64) -> bool {
        if !self.may_dodge() {
            return false;
        }
        self.spend(dodge.cost().min(self.cur), REGEN_DELAY_MS);
        self.restart_at_ms =
            (dodge == Dodge::Roll).then(|| now_ms.saturating_add(DODGE_RESTART_MS));
        true
    }

    /// Whether a dodge press may roll or dash now: the stamina is above [`DODGE_MIN_STAMINA`]
    /// and the player is not exhausted ([`Stamina::dodge`]).
    pub(super) fn may_dodge(&self) -> bool {
        !self.exhausted && self.cur > DODGE_MIN_STAMINA
    }

    /// Whether the block key may raise the block now: the stamina is above 0 and the player is
    /// not exhausted (`playeractions_block.actionlist` `Block_UpperBody`: `IfStaminaValue`
    /// `GreaterThan` 0 and `Not IfMannequinTag Exhausted`).
    pub(super) fn may_block(&self) -> bool {
        !self.exhausted && self.cur > 0.0
    }

    /// A mob hit on the blocking player takes `loss`, at most all the stamina; the hit that
    /// takes the last of it breaks the guard (newchar-retail 422387: `cur` 24.265 to 0).
    pub(super) fn blocked_hit(&mut self, loss: f32) -> Guard {
        let broken = loss >= self.cur;
        self.spend(loss.min(self.cur), BLOCKED_DELAY_MS);
        if broken { Guard::Broken } else { Guard::Held }
    }

    /// Whether the block key is held (the newest input).
    pub(super) const fn hold_block(&mut self, held: bool) {
        self.block_held = held;
    }

    /// A used consumable gives `amount` (its status effect's `Stamina`), at most to the max.
    pub(super) fn gain(&mut self, amount: f32) {
        let gained = (self.cur + amount).min(MAX_STAMINA);
        if gained > self.cur {
            self.cur = gained;
            self.change.cur = Some(self.cur);
            self.note_full();
        }
    }

    /// One record of the client starts: an exhaustion ends in the client's record, not in the
    /// server's tick ([`EXHAUSTED_RECORDS`]).
    pub(super) fn start_record(&mut self) {
        if !self.exhausted {
            return;
        }
        self.exhausted_records = self.exhausted_records.saturating_add(1);
        let slack = REGEN_PER_SECOND * self.regen_scale * RECORD_MS / MS_PER_SECOND
            * f32::from(EXHAUSTED_SLACK_RECORDS);
        if self.exhausted_records == EXHAUSTED_RECORDS && self.cur + slack >= MAX_STAMINA {
            if self.cur < MAX_STAMINA {
                self.cur = MAX_STAMINA;
                self.change.cur = Some(self.cur);
            }
            self.exhausted = false;
        }
    }

    /// A full stamina ends the exhaustion, unless the client's record for it is about to come.
    fn note_full(&mut self) {
        let comes = (EXHAUSTED_RECORDS - EXHAUSTED_SLACK_RECORDS..EXHAUSTED_RECORDS)
            .contains(&self.exhausted_records);
        if self.cur >= MAX_STAMINA && !comes {
            self.exhausted = false;
        }
    }

    /// No regen until `until_ms` (`playeractions_reaction.actionlist`: the `Reaction` action of
    /// a player with the `Blocking` tag, `BlockingReaction`, disables the stamina regen on its
    /// start and enables it on its end); a later hold replaces it.
    pub(super) fn hold_regen_until(&mut self, until_ms: u64) {
        self.regen_held_until_ms = Some(until_ms);
    }

    /// The player let go of the block key: the regen delay starts again.
    pub(super) fn block_released(&mut self) {
        self.delay_ms = REGEN_DELAY_MS;
        self.regen_starting = false;
        self.regen_carry_ms = 0;
        self.change.regen = Some(seconds(self.delay_ms));
    }

    fn spend(&mut self, amount: f32, delay_ms: u64) {
        self.cur -= amount;
        if self.cur <= EXHAUSTED_AT_STAMINA {
            self.exhausted = true;
            self.exhausted_records = 0;
            self.winded_ms = WINDED_MS;
            self.change.winded = Some(seconds(self.winded_ms));
        }
        self.delay_ms = delay_ms;
        self.regen_starting = false;
        self.regen_carry_ms = 0;
        self.change.cur = Some(self.cur);
        self.change.regen = Some(seconds(self.delay_ms));
    }

    /// One server tick at `now_ms`: the second start of a dodge's delay, the delay counting down,
    /// or regen at `regen_scale` times the plain rate (the held effects' `StaminaRate`). A new
    /// `regen_scale` goes to the client as `multRegen`. Retail (ledger `98_m_01_combatprowess`,
    /// component 42): `multRegen` 1.2 in 23 states and 1.0 in 20; client data: the effect
    /// `Attack_Regen_Bonus` holds `StaminaRate` 0.2.
    pub(super) fn tick(&mut self, now_ms: u64, regen_scale: f32) {
        if (regen_scale - self.regen_scale).abs() > f32::EPSILON {
            self.regen_scale = regen_scale;
            self.change.mult_regen = Some(regen_scale);
        }
        let elapsed_ms = self
            .last_tick_ms
            .map_or(0, |last| now_ms.saturating_sub(last));
        self.last_tick_ms = Some(now_ms);
        if self.winded_ms > 0 && elapsed_ms > 0 {
            self.winded_ms = self.winded_ms.saturating_sub(elapsed_ms);
            self.change.winded = Some(seconds(self.winded_ms));
        }
        // What a tick holds past the end of one step counts for the next one, so the whole wait
        // is as long as its parts and not up to a tick longer with each. Observed (client log of
        // the native extension, live 2026-12-20): 3 blocks after an exhausting roll were up in
        // the client 134 and 135 records after the roll (500, 1000 and 3000 ms are 135), ours
        // 139. This takes off up to 2 of those records; where the others come from is Unknown.
        if let Some(at) = self.restart_at_ms.filter(|at| now_ms >= *at) {
            self.restart_at_ms = None;
            self.block_released();
            self.delay_ms = self.delay_ms.saturating_sub(now_ms - at).max(1);
            return;
        }
        if self.delay_ms > 0 {
            self.regen_carry_ms = elapsed_ms.saturating_sub(self.delay_ms);
            self.delay_ms = self.delay_ms.saturating_sub(elapsed_ms);
            self.regen_starting = self.delay_ms == 0;
            self.change.regen = Some(seconds(self.delay_ms));
            return;
        }
        if self
            .regen_held_until_ms
            .is_some_and(|until_ms| now_ms < until_ms)
        {
            return;
        }
        self.regen_held_until_ms = None;
        if self.cur < MAX_STAMINA && !self.block_held {
            #[allow(clippy::cast_precision_loss, reason = "a tick is a few ms")]
            let step = REGEN_PER_SECOND
                * regen_scale
                * (elapsed_ms + std::mem::take(&mut self.regen_carry_ms)) as f32
                / MS_PER_SECOND;
            self.cur = (self.cur + step).min(MAX_STAMINA);
            self.change.cur = Some(self.cur);
            self.note_full();
            // Retail sends `regen` 0 once more with the first step.
            if std::mem::take(&mut self.regen_starting) {
                self.change.regen = Some(0.0);
            }
        }
    }

    /// The children that changed since the last call; `None` when nothing changed.
    pub(super) fn take_change(&mut self) -> Option<StaminaState> {
        let change = std::mem::take(&mut self.change);
        (change != StaminaState::default()).then_some(change)
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "the delay is at most a few seconds"
)]
fn seconds(ms: u64) -> f32 {
    ms as f32 / MS_PER_SECOND
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 10_000;
    const TICK: u64 = 33;
    const PLAIN_REGEN: f32 = 1.0;
    const CLOSE: f32 = 0.01;

    fn change(cur: Option<f32>, regen: Option<f32>) -> Option<StaminaState> {
        Some(StaminaState {
            cur,
            regen,
            ..StaminaState::default()
        })
    }

    /// Ticks from `from` until `to`, one per [`TICK`], and gives the time after the last.
    fn run(stamina: &mut Stamina, from: u64, to: u64) -> u64 {
        let mut now = from;
        while now < to {
            stamina.tick(now, PLAIN_REGEN);
            stamina.take_change();
            now += TICK;
        }
        now
    }

    #[test]
    fn a_held_regen_waits_until_its_end_then_grows() {
        const HOLD_MS: u64 = 500;
        let mut stamina = Stamina::default();
        stamina.blocked_hit(40.0);
        let after_delay = run(&mut stamina, NOW, NOW + REGEN_DELAY_MS + TICK);
        stamina.hold_regen_until(after_delay + HOLD_MS);
        let before = stamina.current();
        let held_until = run(&mut stamina, after_delay, after_delay + HOLD_MS);
        let held = stamina.current();
        assert!(
            (held - before).abs() < CLOSE,
            "no regen while held: {before} to {held}"
        );
        run(&mut stamina, held_until, held_until + 10 * TICK);
        assert!(stamina.current() > held, "it grows again after the hold");
    }

    /// `Exhausted` (`playeractions_global.actionlist`): from the spend that leaves no stamina
    /// until the stamina is full, no dodge.
    #[test]
    fn a_dodge_that_takes_the_last_stamina_exhausts_until_it_is_full() {
        let mut stamina = Stamina::default();
        stamina.tick(NOW, PLAIN_REGEN);
        assert!(stamina.dodge(Dodge::Roll, NOW));
        assert!(stamina.dodge(Dodge::Roll, NOW + TICK));
        assert!(stamina.dodge(Dodge::Roll, NOW + 2 * TICK), "the last 10");
        assert_eq!(stamina.current(), 0.0);
        let regen_ms = REGEN_DELAY_MS + DODGE_RESTART_MS + 2 * MS_PER_SECOND as u64;
        let now = run(&mut stamina, NOW + 3 * TICK, NOW + regen_ms);
        assert!(
            stamina.current() > DODGE_STAMINA && stamina.current() < MAX_STAMINA,
            "{}",
            stamina.current()
        );
        assert!(!stamina.dodge(Dodge::Roll, now), "exhausted: no dodge");
        let now = run(&mut stamina, now, now + 2 * MS_PER_SECOND as u64);
        assert_eq!(stamina.current(), MAX_STAMINA);
        assert!(stamina.dodge(Dodge::Roll, now), "full again: it dodges");
    }

    #[test]
    fn a_land_dodge_takes_45_and_starts_the_delay_twice() {
        let mut stamina = Stamina::default();
        stamina.tick(NOW, PLAIN_REGEN);
        assert!(stamina.dodge(Dodge::Roll, NOW));
        assert_eq!(
            stamina.take_change(),
            change(Some(55.0), Some(1.0)),
            "retail 01 09"
        );
        stamina.tick(NOW + TICK, PLAIN_REGEN);
        assert_eq!(
            stamina.take_change(),
            change(None, Some(0.967)),
            "retail 01 08"
        );
        let now = run(&mut stamina, NOW + 2 * TICK, NOW + DODGE_RESTART_MS);
        stamina.tick(now, PLAIN_REGEN);
        assert_eq!(
            stamina.take_change(),
            change(None, Some(1.0)),
            "the second start"
        );
        // The delay counts from the restart's own time, not from the tick that read it.
        let ends = NOW + DODGE_RESTART_MS + REGEN_DELAY_MS;
        let now = run(&mut stamina, now + TICK, ends);
        assert_eq!(stamina.current(), 55.0, "no regen during the delay");
        stamina.tick(now, PLAIN_REGEN);
        assert_eq!(
            stamina.take_change(),
            change(None, Some(0.0)),
            "retail 01 08 0"
        );
        stamina.tick(now + TICK, PLAIN_REGEN);
        let first = stamina.take_change().expect("first step");
        assert_eq!(first.regen, Some(0.0), "retail 01 09 cur 0");
        let grown = REGEN_PER_SECOND * (now + TICK - ends) as f32 / MS_PER_SECOND;
        assert!((first.cur.expect("cur") - 55.0 - grown).abs() < CLOSE);
        stamina.tick(now + 2 * TICK, PLAIN_REGEN);
        assert_eq!(stamina.take_change().and_then(|state| state.regen), None);
        run(&mut stamina, now + 3 * TICK, now + 3 * MS_PER_SECOND as u64);
        assert_eq!(stamina.current(), MAX_STAMINA, "full and no higher");
        stamina.tick(now + 4 * MS_PER_SECOND as u64, PLAIN_REGEN);
        assert_eq!(stamina.take_change(), None, "nothing to send when full");
    }

    #[test]
    fn an_exhausting_roll_is_over_after_its_waits_and_its_regen() {
        // 500 ms, 1000 ms and 100 stamina at 33.3 a second: 4.5 s, 135 records of 1/30 s
        // (Observed: client log of the native extension, live 2026-12-20, 134 and 135 records).
        const WHOLE_MS: u64 = 4_500;
        let mut stamina = Stamina::default();
        stamina.tick(NOW, PLAIN_REGEN);
        stamina.cur = 45.0;
        assert!(stamina.dodge(Dodge::Roll, NOW));
        assert_eq!(stamina.current(), 0.0);
        let mut now = NOW;
        while stamina.current() < MAX_STAMINA {
            now += TICK;
            stamina.tick(now, PLAIN_REGEN);
        }
        assert!(now - NOW <= WHOLE_MS + TICK, "{}", now - NOW);
    }

    /// The exhaustion ends in the client's 135th record after the dodge, whether the ticks fill
    /// the stamina a little before it or after it, and at the full stamina of a longer wait.
    #[test]
    fn an_exhaustion_ends_in_the_client_s_record() {
        const LATE_MS: u64 = 300;
        for (late_ms, ends) in [(0, 135), (30, 135), (90, 135)] {
            let mut stamina = Stamina::default();
            stamina.tick(NOW, PLAIN_REGEN);
            stamina.cur = 10.0;
            assert!(stamina.dodge(Dodge::Roll, NOW));
            let mut record = 0;
            while stamina.exhausted {
                record += 1;
                stamina.start_record();
                let now = (NOW + record * 1_000 / 30).saturating_sub(late_ms).max(NOW);
                stamina.tick(now, PLAIN_REGEN);
            }
            assert_eq!(record, ends, "{late_ms} ms");
            assert_eq!(stamina.current(), MAX_STAMINA, "{late_ms} ms");
        }
        let mut stamina = Stamina::default();
        stamina.tick(NOW, PLAIN_REGEN);
        stamina.cur = 10.0;
        assert!(stamina.dodge(Dodge::Roll, NOW));
        let mut record = 0;
        while stamina.exhausted {
            record += 1;
            stamina.start_record();
            let now = (NOW + record * 1_000 / 30).saturating_sub(LATE_MS).max(NOW);
            stamina.tick(now, PLAIN_REGEN);
        }
        assert!(record > 140, "a longer wait ends by its ticks: {record}");
    }

    #[test]
    fn an_exhaust_effect_slows_the_regen_by_its_stamina_rate() {
        const EXHAUSTED: f32 = 0.85;
        let mut plain = Stamina::default();
        let mut exhausted = Stamina::default();
        for stamina in [&mut plain, &mut exhausted] {
            stamina.tick(NOW, PLAIN_REGEN);
            assert!(stamina.dodge(Dodge::Roll, NOW));
        }
        let after_delay = NOW + DODGE_RESTART_MS + REGEN_DELAY_MS + 2 * TICK;
        let end = after_delay + MS_PER_SECOND as u64;
        let mut now = NOW + TICK;
        while now < end {
            plain.tick(now, PLAIN_REGEN);
            exhausted.tick(now, EXHAUSTED);
            now += TICK;
        }
        let gained = |stamina: &Stamina| stamina.current() - (MAX_STAMINA - DODGE_STAMINA);
        assert!(gained(&plain) > 0.0);
        assert!((gained(&exhausted) - gained(&plain) * EXHAUSTED).abs() < CLOSE);
    }

    #[test]
    fn a_swim_dash_takes_50_and_starts_the_delay_once() {
        let mut stamina = Stamina::default();
        stamina.tick(NOW, PLAIN_REGEN);
        assert!(stamina.dodge(Dodge::SwimDash, NOW));
        assert_eq!(stamina.take_change(), change(Some(50.0), Some(1.0)));
        let now = run(&mut stamina, NOW + TICK, NOW + REGEN_DELAY_MS + TICK);
        stamina.tick(now, PLAIN_REGEN);
        assert!(stamina.current() > 50.0, "regen runs after one delay only");
    }

    #[test]
    fn a_dodge_needs_stamina_above_zero_and_takes_at_most_all() {
        let mut stamina = Stamina::default();
        stamina.tick(NOW, PLAIN_REGEN);
        assert!(stamina.dodge(Dodge::Roll, NOW));
        stamina.take_change();
        assert!(stamina.dodge(Dodge::Roll, NOW + TICK), "55 is enough");
        stamina.take_change();
        assert!(
            stamina.dodge(Dodge::Roll, NOW + 2 * TICK),
            "10 is above zero too"
        );
        assert_eq!(
            stamina.take_change(),
            Some(StaminaState {
                winded: Some(seconds(WINDED_MS)),
                ..change(Some(0.0), Some(1.0)).expect("a change")
            }),
            "the last stamina winds the player"
        );
        assert!(!stamina.dodge(Dodge::Roll, NOW + 3 * TICK), "0 is not");
        assert_eq!(stamina.take_change(), None);
        assert_eq!(stamina.current(), 0.0);
    }

    /// Retail (`CATACOMBS6`, component 42, 136.121 s): the exhausting spend sends `cur` 0 and
    /// `winded` 2.0, then `winded` falls each tick to 0 and stops.
    #[test]
    fn an_exhausting_spend_sends_winded_and_counts_it_down() {
        let mut stamina = Stamina::default();
        stamina.blocked_hit(MAX_STAMINA);
        let first = stamina.take_change().expect("the spend");
        assert_eq!(
            (first.cur, first.winded),
            (Some(0.0), Some(seconds(WINDED_MS)))
        );
        stamina.tick(NOW, PLAIN_REGEN);
        stamina.take_change();
        stamina.tick(NOW + TICK, PLAIN_REGEN);
        let winded = stamina.take_change().and_then(|change| change.winded);
        assert!(
            winded.is_some_and(|winded| (winded - seconds(WINDED_MS - TICK)).abs() < CLOSE),
            "{winded:?}"
        );
        let end = run(&mut stamina, NOW + 2 * TICK, NOW + WINDED_MS);
        stamina.tick(end, PLAIN_REGEN);
        assert_eq!(
            stamina.take_change().and_then(|change| change.winded),
            Some(0.0),
            "it ends at 0"
        );
        stamina.tick(end + TICK, PLAIN_REGEN);
        assert_eq!(stamina.take_change().and_then(|change| change.winded), None);
        let mut held = Stamina::default();
        held.blocked_hit(MAX_STAMINA / 2.0);
        assert_eq!(
            held.take_change().and_then(|change| change.winded),
            None,
            "not exhausted"
        );
    }

    #[test]
    fn a_new_regen_multiple_goes_to_the_client_once() {
        /// `Attack_Regen_Bonus` (`StaminaRate` 0.2) held.
        const BONUS_SCALE: f32 = 1.2;
        let mut stamina = Stamina::default();
        stamina.tick(NOW, PLAIN_REGEN);
        assert_eq!(
            stamina.take_change(),
            None,
            "the plain multiple is the first state's"
        );
        stamina.tick(NOW + TICK, BONUS_SCALE);
        assert_eq!(
            stamina.take_change(),
            Some(StaminaState {
                mult_regen: Some(BONUS_SCALE),
                ..StaminaState::default()
            })
        );
        stamina.tick(NOW + 2 * TICK, BONUS_SCALE);
        assert_eq!(stamina.take_change(), None, "sent once");
        stamina.tick(NOW + 3 * TICK, PLAIN_REGEN);
        assert_eq!(
            stamina.take_change().and_then(|change| change.mult_regen),
            Some(PLAIN_REGEN),
            "the bonus ends"
        );
    }

    #[test]
    fn a_blocked_hit_takes_its_loss_and_a_release_starts_the_delay() {
        let mut stamina = Stamina::default();
        stamina.tick(NOW, PLAIN_REGEN);
        assert_eq!(stamina.blocked_hit(25.55), Guard::Held);
        let hit = stamina.take_change().expect("hit");
        assert!((hit.cur.expect("cur") - 74.45).abs() < CLOSE, "retail");
        assert_eq!(hit.regen, Some(0.967), "retail");
        assert_eq!(
            stamina.blocked_hit(1_000.0),
            Guard::Broken,
            "the last stamina"
        );
        assert_eq!(stamina.current(), 0.0, "never below 0");
        stamina.take_change();
        stamina.block_released();
        assert_eq!(
            stamina.take_change(),
            change(None, Some(1.0)),
            "retail 01 08 3f800000"
        );
    }

    #[test]
    fn no_regen_runs_while_the_block_key_is_held() {
        // Retail newchar: `cur` stayed 54.79 from 418195 to 421256 with block held.
        let mut stamina = Stamina::default();
        stamina.tick(NOW, PLAIN_REGEN);
        stamina.blocked_hit(45.0);
        stamina.hold_block(true);
        let now = run(&mut stamina, NOW + TICK, NOW + 3 * REGEN_DELAY_MS);
        assert_eq!(stamina.current(), 55.0, "held: no regen");
        stamina.hold_block(false);
        stamina.block_released();
        run(&mut stamina, now, now + 2 * REGEN_DELAY_MS);
        assert!(
            stamina.current() > 55.0,
            "regen after the release and its delay"
        );
    }
}
