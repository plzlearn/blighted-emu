// SPDX-License-Identifier: AGPL-3.0-or-later
//! `player-abilities`: builds the player ability table (`combat/player-abilities.json`, read by
//! `nw_content::player_abilities`) from the game paks: the client's input action names in
//! input-number order.
//!
//! It also holds the list builder of the player grid ([`list_of`], used by
//! [`crate::player_cage`]): a list with `WeaponRequirements` goes with the first weapon stance
//! (by `MannequinTag` cell) whose items have one of those item classes. A built list keeps every
//! action, each entry of each fragment they play that the weapon's tag states can pick
//! ([`possible_tags`]; its tags, length, `CAGE-Named` markers, transitions and hit, as a basic
//! attack's, [`crate::player_attacks`]), the `Cooldowns_Player` times and `ManaCosts_Player`
//! costs that its actions and fragment entries name ([`table_ids`]), and the `SpellData` row of
//! each cast (abilities design note, 2026-10-31).

#[cfg(test)]
use std::collections::BTreeSet;
use std::collections::{BTreeMap, HashMap};

use nw_content::generated::{SpellData, Tables};
use nw_content::player_abilities::{
    AbilityCast, AbilityList, FragmentCast, FragmentMarker, FragmentRow, FragmentTransition,
    ListAction, ManaPay, PlayerAbilities, SpellProjectile, SpellRow, TransitionTo,
};
use nw_content::player_attacks::{AttackHit, AttackMotion, stance_tags};
use nw_formats::input_profile::input_actions;
use nw_formats::mannequin::{
    ActionList, Condition, Fragment, GridList, ProcClip, TagChange, TagDefinition, TagGroup,
    shared_condition,
};

use crate::melee_shapes::{WeaponBody, ends_in_loop, ms, root_yaws};
use crate::player_attacks::{
    AnimationSources, BundleRows, CAST_CLIP, ClipPlay, NAMED_CLIP, NAMED_CLIP_NAME, SPELL_NAME,
    WeaponStance, fragment_attack, fragment_root, weapon_body,
};

/// Milliseconds per second.
const MS_PER_S: u64 = 1_000;
/// A root that turns less than this, rad, does not turn the body ([`row_root`]).
const STILL_ROOT_YAW_RAD: f32 = 0.001;
/// The client's input profile: the actions of every input number.
const INPUT_PROFILE: &str = "libs/config/defaultprofile.xml";
/// The clip that moves a running action on to another, and its parameters.
pub(crate) const TRANSITION_CLIP: &str = "CAGE-TransitionInstant";
/// The clip that keeps a press for the instant clip after it on its layer.
const BUFFERED_TRANSITION_CLIP: &str = "CAGE-TransitionBuffered";
const TRANSITION_ACTION: &str = "NewAction";
const TRANSITION_FRAGMENT: &str = "NewFragment";
const TRANSITION_INPUT: &str = "Input";
const TRANSITION_CONDITION: &str = "Condition";
/// The clip's key, and whether a fire locks it (`FUN_14257d660`: `+0x38` `TransitionKey`,
/// `+0x49` `SingleActivationKeyLockout`).
const TRANSITION_KEY: &str = "TransitionKey";
const TRANSITION_KEY_LOCKOUT: &str = "SingleActivationKeyLockout";
/// The value of an on flag parameter.
const FLAG_ON: &str = "true";
/// The input profile's input that is always on: a transition that names it needs no input.
const ALWAYS_ON_INPUT: &str = "Test_AlwaysTrue";
/// The clip that makes the player pay a mana cost, and its cost id.
const PAY_MANA_CLIP: &str = "CAGE-PayManaCost";
const PAY_MANA_COST_ID: &str = "CostID";

/// What the build made and left out.
#[derive(Debug, Default)]
pub struct PlayerAbilitiesReport {
    /// Input action names written.
    pub inputs: usize,
    /// Each list or part left out, and why.
    pub skipped: Vec<(String, String)>,
}

/// The rows of the data tables an ability list reads.
pub(crate) struct AbilityRows<'a> {
    /// `Cooldowns_Player` time, ms, by lowercase ability id.
    cooldowns: HashMap<String, (String, u64)>,
    /// `ManaCosts_Player` cost by lowercase cost id.
    mana: HashMap<String, (String, f32)>,
    /// `SpellData` rows by lowercase spell id.
    spells: HashMap<String, &'a SpellData>,
}

impl<'a> AbilityRows<'a> {
    pub(crate) fn of(tables: &'a Tables) -> Self {
        Self {
            cooldowns: tables
                .cooldown_data
                .iter()
                .flat_map(|table| &table.rows)
                .map(|row| {
                    (
                        row.ability_id.to_lowercase(),
                        (
                            row.ability_id.clone(),
                            u64::try_from(row.time).unwrap_or_default() * MS_PER_S,
                        ),
                    )
                })
                .collect(),
            mana: tables
                .mana_data
                .iter()
                .flat_map(|table| &table.rows)
                // A mana cost is a small number.
                .map(|row| {
                    (
                        row.cost_id.to_lowercase(),
                        (row.cost_id.clone(), row.mana_cost as f32),
                    )
                })
                .collect(),
            spells: tables
                .spell_data
                .iter()
                .flat_map(|table| &table.rows)
                .map(|row| (row.spell_id.to_lowercase(), row))
                .collect(),
        }
    }

    fn mana_of(&self, cost: &str) -> Option<f32> {
        self.mana.get(&cost.to_lowercase()).map(|(_, cost)| *cost)
    }

    /// The spell row `id`, with its projectile from `sources`, its slice's lasting and its
    /// secondary and tertiary spells (when `with_inner`); a ranged spell without its ranged
    /// attack or flight, and an inner spell without a row, go into `skipped`.
    fn spell(
        &self,
        id: &str,
        sources: &AnimationSources,
        skipped: &mut Vec<(String, String)>,
        with_inner: bool,
    ) -> Option<SpellRow> {
        let row = self.spells.get(&id.to_lowercase())?;
        let mut inner = |kind: &str, inner_id: Option<&str>| {
            let inner_id = inner_id.filter(|own| with_inner && !own.is_empty())?;
            let spell = self.spell(inner_id, sources, skipped, false);
            if spell.is_none() {
                skipped.push((
                    row.spell_id.clone(),
                    format!("{kind} spell {inner_id}: no row"),
                ));
            }
            spell
        };
        let inner_spells = [
            inner("secondary", row.secondary_spell_id.as_deref()),
            inner("tertiary", row.tertiary_spell_id.as_deref()),
        ];
        let prefab = row.spell_prefab_path.as_deref().map(str::to_lowercase);
        let slice_lasting_ms = prefab
            .as_ref()
            .and_then(|prefab| sources.slice_lastings.get(prefab))
            .copied();
        let blasts = prefab
            .as_ref()
            .and_then(|prefab| sources.slice_blasts.get(prefab))
            .cloned()
            .unwrap_or_default();
        let projectile = match (&row.ranged_attack_profile, &row.ranged_attack_name) {
            (Some(profile), Some(name)) => {
                let projectile = spell_projectile(sources, profile, name, row);
                if projectile.is_none() {
                    skipped.push((
                        row.spell_id.clone(),
                        format!("no ranged attack {profile}/{name} or no flight"),
                    ));
                }
                projectile
            }
            _ => None,
        };
        Some(SpellRow::of_data(
            row,
            row.mana_cost.as_deref().and_then(|cost| self.mana_of(cost)),
            projectile,
            inner_spells,
            (slice_lasting_ms, blasts),
        ))
    }
}

/// The projectile of the spell `row`: its ranged attack `profile` / `name` and its prefab's
/// flight (none for a hit scan).
fn spell_projectile(
    sources: &AnimationSources,
    profile: &str,
    name: &str,
    row: &SpellData,
) -> Option<SpellProjectile> {
    let shot = *sources.ranged.get(&(profile.to_owned(), name.to_owned()))?;
    let flight = if shot.hit_scan {
        None
    } else {
        let prefab = row.spell_prefab_path.as_deref()?.to_lowercase();
        Some(*sources.flights.get(&prefab)?)
    };
    Some(SpellProjectile {
        range_m: shot.range_m,
        radius_m: shot.radius_m,
        flight,
    })
}

/// The weapon stance of each item class of `classes` (any case), in their order, each once: the
/// first whose `MannequinTag` cell names the class (`1H_Melee,Sword` for `Sword`), else the first
/// whose items have it (`2HAxe` items are `2H_Melee,GreatAxe`). The tag comes first because tools
/// carry weapon classes too (the fleshing knife items are of class `Sword`, Observed in the
/// bundle). A list of several classes has the stance of each: the firearms list
/// (`playeractions_firearms.actionlist`, `Musket` and `Blunderbuss`) plays the musket's shots
/// and the blunderbuss's.
fn stances_of<'a>(rows: &'a BundleRows, classes: &[String]) -> Vec<&'a String> {
    let mut stances: Vec<&String> = Vec::new();
    for class in classes {
        let named = |own: &str| own.eq_ignore_ascii_case(class);
        let stance = rows
            .weapon_classes
            .keys()
            .find(|cell| stance_tags(cell).iter().any(|tag| named(tag)))
            .or_else(|| {
                rows.weapon_classes
                    .iter()
                    .find(|(_, own)| own.iter().any(|own| named(own)))
                    .map(|(cell, _)| cell)
            });
        if let Some(stance) = stance
            && !stances.contains(&stance)
        {
            stances.push(stance);
        }
    }
    stances
}

/// A weapon stance of an action list ([`stances_of`]): its `MannequinTag` cell, its rows and its
/// body.
struct ListStance<'a> {
    cell: &'a str,
    weapon: &'a WeaponStance,
    body: Result<Option<WeaponBody<'a>>, String>,
}

impl ListStance<'_> {
    /// The entry of tags `entry` holds every tag of this stance's cell.
    fn held_by(&self, entry: &[&str]) -> bool {
        stance_tags(self.cell)
            .iter()
            .all(|tag| entry.iter().any(|own| own.eq_ignore_ascii_case(tag)))
    }
}

/// The `CAGE-Named` markers of `fragments`, by start; a marker that is the last clip of its
/// layer has no end ([`FragmentMarker::end_ms`]).
fn markers_of(fragments: &[&Fragment]) -> Vec<FragmentMarker> {
    let mut markers: Vec<FragmentMarker> = fragments
        .iter()
        .flat_map(|fragment| fragment.clips_of(NAMED_CLIP))
        .filter_map(|clip| {
            Some(FragmentMarker {
                name: clip.param(NAMED_CLIP_NAME)?.to_owned(),
                start_ms: ms(clip.start_s),
                end_ms: clip.end_s.map(ms),
            })
        })
        .collect();
    markers.sort_by_key(|marker| marker.start_ms);
    markers
}

/// The `CAGE-TransitionInstant` clips of `fragments`, by start: each leads to its `NewAction`, else
/// the running action goes on with its `NewFragment` ([`TransitionTo::Fragment`]), also when an
/// action of the list plays that fragment. Observed (`player_magicgauntlet_ice.adb`, build
/// 25810808): the Ice Storm intro goes on with `NewFragment="Ability_IceMagic_IceStorm_Aim"` and
/// no `NewAction`; the intro action's `CastSpellRaycast` casts (the press that places the storm)
/// test the aim fragment's `Magic_IsReady_Icestorm` marker, so the intro runs on through the aim.
/// Before, live 2026-12-01: the clip started `IceMagic_IceStorm_AimSubState` (the action that
/// plays the aim, activation `Not True`), the intro stopped, and no storm or cooldown followed the
/// second press. A clip that is the last of its layer has no end
/// ([`FragmentTransition::end_ms`]). A clip's named condition is the one of `list`, else the
/// one of the character's one table `shared` ([`shared_condition`]: the bow's aim fragment tests
/// the archery list's, the weapon lists' `CanAttack_*` read `Exhausted` of the global list); a
/// name that none has stays a test that never holds. The buffer of a clip is the
/// `CAGE-TransitionBuffered` clip of its layer that starts last before it with the same
/// `NewAction` and `NewFragment`.
fn transitions_of(
    fragments: &[&Fragment],
    list: &ActionList,
    shared: &[(String, Condition)],
) -> Vec<FragmentTransition> {
    let mut transitions: Vec<FragmentTransition> = fragments
        .iter()
        .flat_map(|fragment| {
            fragment
                .clips_of(TRANSITION_CLIP)
                .map(move |clip| (clip, buffer_start_of(fragment, clip)))
        })
        .filter_map(|(clip, buffer_start_ms)| {
            let named = |key| clip.param(key).filter(|value| !value.is_empty());
            let to = named(TRANSITION_ACTION)
                .map(|action| TransitionTo::Action(action.to_owned()))
                .or_else(|| {
                    named(TRANSITION_FRAGMENT)
                        .map(|fragment| TransitionTo::Fragment(fragment.to_owned()))
                })?;
            Some(FragmentTransition {
                to,
                input: clip
                    .param(TRANSITION_INPUT)
                    .filter(|input| !input.is_empty() && *input != ALWAYS_ON_INPUT)
                    .map(str::to_owned),
                condition: named(TRANSITION_CONDITION).map(|name| {
                    list.resolved_condition(name)
                        .or_else(|| shared_condition(shared, name))
                        .unwrap_or_else(|| Condition::External(name.to_owned()))
                }),
                start_ms: ms(clip.start_s),
                end_ms: clip.end_s.map(ms),
                buffer_start_ms,
                locked_key: clip
                    .param(TRANSITION_KEY_LOCKOUT)
                    .filter(|lockout| lockout.eq_ignore_ascii_case(FLAG_ON))
                    .and(named(TRANSITION_KEY))
                    .map(str::to_owned),
            })
        })
        .collect();
    transitions.sort_by_key(|transition| transition.start_ms);
    transitions
}

/// The `CAGE-CastSpell` clips of `fragments` that play for `tags` and whose spell does not fly
/// (a flying one is the fragment's hit, [`fragment_attack`]), by start; a clip whose spell has
/// no row goes into `skipped`.
fn casts_of(
    (sources, data): (&AnimationSources, &AbilityRows<'_>),
    fragments: &[&Fragment],
    tags: &[&str],
    skipped: &mut Vec<(String, String)>,
) -> Vec<FragmentCast> {
    let mut casts = Vec::new();
    for clip in fragments
        .iter()
        .flat_map(|fragment| fragment.clips_of(CAST_CLIP))
    {
        let condition = match sources.clip_play(clip, tags) {
            ClipPlay::Always => None,
            ClipPlay::When(condition) => Some(condition),
            ClipPlay::Never => continue,
        };
        let name = clip.param(SPELL_NAME).unwrap_or_default();
        let Some(spell) = data.spell(name, sources, skipped, true) else {
            skipped.push((name.to_owned(), "cast clip spell: no row".to_owned()));
            continue;
        };
        if spell.projectile.is_none() {
            casts.push(FragmentCast {
                spell,
                start_ms: ms(clip.start_s),
                condition,
            });
        }
    }
    casts.sort_by_key(|cast| cast.start_ms);
    casts
}

/// The `CAGE-PayManaCost` clips of `fragments`, by start, with the mana of their cost ids; a
/// cost id without a `ManaCosts_Player` row goes into `skipped`.
fn mana_pays_of(
    data: &AbilityRows<'_>,
    fragments: &[&Fragment],
    skipped: &mut Vec<(String, String)>,
) -> Vec<ManaPay> {
    let mut pays: Vec<ManaPay> = fragments
        .iter()
        .flat_map(|fragment| fragment.clips_of(PAY_MANA_CLIP))
        .filter_map(|clip| {
            let id = clip.param(PAY_MANA_COST_ID).unwrap_or_default();
            let cost = data.mana_of(id);
            if cost.is_none() {
                skipped.push((id.to_owned(), "mana pay clip: no cost row".to_owned()));
            }
            Some(ManaPay {
                cost: cost?,
                start_ms: ms(clip.start_s),
            })
        })
        .collect();
    pays.sort_by_key(|pay| pay.start_ms);
    pays
}

/// The start (ms) of the `CAGE-TransitionBuffered` clip of `fragment` that keeps a press for the
/// instant clip `instant`: on its layer, to the same place, the last that starts before it.
fn buffer_start_of(fragment: &Fragment, instant: &ProcClip) -> Option<u64> {
    let place = |clip: &ProcClip| {
        (
            clip.param(TRANSITION_ACTION).unwrap_or_default().to_owned(),
            clip.param(TRANSITION_FRAGMENT)
                .unwrap_or_default()
                .to_owned(),
        )
    };
    fragment
        .clips_of(BUFFERED_TRANSITION_CLIP)
        .filter(|buffered| {
            buffered.layer == instant.layer
                && buffered.start_s < instant.start_s
                && place(buffered) == place(instant)
        })
        .map(|buffered| ms(buffered.start_s))
        .max()
}

/// The Mannequin tags that an action of `list` sets: as it starts, as it stops or in a branch
/// (an `OnEnter` or `OnExit` of `Set`, in its default or a named case). A fragment entry that
/// needs a tag no stance and no action of the weapon's lists gives never plays for the weapon.
pub(crate) fn tags_set_in(list: &ActionList) -> Vec<String> {
    let mut tags: Vec<String> = list
        .actions
        .iter()
        .flat_map(|action| &action.tag_activities)
        .flat_map(|activity| {
            activity
                .default
                .iter()
                .chain(activity.cases.iter().map(|(_, case)| case))
        })
        .filter(|case| case.on_enter == TagChange::Set || case.on_exit == TagChange::Set)
        .map(|case| case.tag.clone())
        .collect();
    tags.sort();
    tags.dedup();
    tags
}

/// The tag sets of the entries of fragment `name` (any case) of the player databases that a
/// character whose tags are among `possible` can play, each once, in database and file order:
/// the entries without fragment tags whose every tag is in `possible` (any case).
fn entry_tags_of(sources: &AnimationSources, name: &str, possible: &[String]) -> Vec<Vec<String>> {
    let has = |tag: &String| possible.iter().any(|own| own.eq_ignore_ascii_case(tag));
    let mut found: Vec<Vec<String>> = Vec::new();
    for entry in sources
        .player
        .iter()
        .flat_map(|adb| &adb.fragments)
        .filter(|entry| entry.name.eq_ignore_ascii_case(name) && entry.frag_tags.is_empty())
        .filter(|entry| entry.tags.iter().all(has))
    {
        let same = |own: &Vec<String>| {
            own.len() == entry.tags.len()
                && own.iter().all(|tag| {
                    entry
                        .tags
                        .iter()
                        .any(|other| other.eq_ignore_ascii_case(tag))
                })
        };
        if !found.iter().any(same) {
            found.push(entry.tags.clone());
        }
    }
    found
}

/// The tags a character can hold while the lists of the grid list `list` run: the stance tags
/// of every weapon stance whose tags or items name one of its weapon classes (the bow's `Bow` and
/// `Bow,LongBow`: Observed, `WeaponItemDefinitions` of build 25810808 gives `Bow,LongBow` to the
/// player bows `BowT1` to `BowT5` and `Bow` to the tutorial and mob bows), and the tags that an
/// action of a grid list on for one of those classes or for every weapon (no class: the crouch and
/// the prone) sets ([`tags_set_in`]: the lists of a weapon run as one).
pub(crate) fn possible_tags(
    sources: &AnimationSources,
    rows: &BundleRows,
    list: &GridList,
) -> Vec<String> {
    let names = |class: &String| {
        list.weapon_classes
            .iter()
            .any(|own| own.eq_ignore_ascii_case(class))
    };
    let mut tags: Vec<String> = rows
        .weapon_classes
        .iter()
        .filter(|(cell, classes)| stance_tags(cell).iter().any(names) || classes.iter().any(names))
        .flat_map(|(cell, _)| stance_tags(cell))
        .collect();
    let own_path = list.pak_path();
    for path in sources
        .grid
        .iter()
        .filter(|grid| grid.weapon_classes.is_empty() || grid.weapon_classes.iter().any(names))
        .map(GridList::pak_path)
        .chain(std::iter::once(own_path))
    {
        if let Some(index) = sources.action_paths.iter().position(|own| *own == path) {
            tags.extend(tags_set_in(&sources.actions[index]));
        }
    }
    tags.sort();
    tags.dedup();
    tags
}

/// The cooldown and mana cost ids `condition` tests, into `cooldowns` and `costs`.
fn tested_ids(condition: &Condition, cooldowns: &mut Vec<String>, costs: &mut Vec<String>) {
    match condition {
        Condition::All(parts) | Condition::Any(parts) => {
            for part in parts {
                tested_ids(part, cooldowns, costs);
            }
        }
        Condition::Not(part) => tested_ids(part, cooldowns, costs),
        Condition::Cooldown(test) => cooldowns.push(test.ability.clone()),
        Condition::ManaCost { cost, .. } => costs.push(cost.clone()),
        _ => {}
    }
}

/// The cooldown ids and the mana cost ids of the rows that the list of `actions` and `fragments`
/// holds, in order: those that each condition the runner tests in it names ([`tested_ids`]),
/// and those of the actions' ability parts. The runner looks a row up by its id in the lists
/// (`CageRunner::mana_cost`, `CageRunner::cooldown_ms`), and a cost that no list holds holds for
/// no mana. The conditions are those of an action (activation, deactivation, casts, tag and
/// state activities with their cases, tag group clears, fragment cases, the heart rune charge)
/// and of a fragment entry (transitions, casts). A fragment's hit reads its conditions with the
/// player's own facts, which answer no cost or cooldown test. Before, the fragment entries'
/// conditions were not read: no list held `FireStaff_Heavy`, which only the transition of the
/// fire staff's charge to its heavy cast tests, and the charge never went on to the heavy cast
/// (client trace 2026-12-06: the client played the heavy cast 19 records after the charge
/// started, and the clip starts at 0.667 s; the runner held the charge to its end).
fn table_ids(actions: &[ListAction], fragments: &[FragmentRow]) -> (Vec<String>, Vec<String>) {
    let mut cooldowns = Vec::new();
    let mut costs = Vec::new();
    for action in actions {
        let tag_branches = action
            .tag_activities
            .iter()
            .flat_map(|activity| activity_conditions(&activity.condition, &activity.cases));
        let state_branches = action
            .state_activities
            .iter()
            .flat_map(|activity| activity_conditions(&activity.condition, &activity.cases));
        let conditions = action
            .activation
            .iter()
            .chain(&action.deactivation)
            .chain(action.casts.iter().map(|cast| &cast.condition))
            .chain(tag_branches)
            .chain(state_branches)
            .chain(action.group_clears.iter().map(|clear| &clear.condition))
            .chain(action.fragment_cases.iter().map(|case| &case.condition))
            .chain(action.charge_take.iter().map(|take| &take.condition))
            .chain(
                action
                    .ability
                    .iter()
                    .flat_map(|ability| &ability.cooldowns)
                    .map(|cooldown| &cooldown.condition),
            );
        for condition in conditions {
            tested_ids(condition, &mut cooldowns, &mut costs);
        }
        if let Some(ability) = &action.ability {
            cooldowns.extend(
                ability
                    .cooldowns
                    .iter()
                    .map(|cooldown| cooldown.ability.clone()),
            );
            cooldowns.extend(
                ability
                    .fragment_cooldowns
                    .iter()
                    .map(|cooldown| cooldown.ability.clone()),
            );
            cooldowns.extend(ability.needs_ready.iter().cloned());
            costs.extend(ability.mana_cost.iter().cloned());
        }
    }
    let fragment_conditions = fragments.iter().flat_map(|fragment| {
        let casts = fragment
            .casts
            .iter()
            .filter_map(|cast| cast.condition.as_ref());
        fragment
            .transitions
            .iter()
            .filter_map(|transition| transition.condition.as_ref())
            .chain(casts)
    });
    for condition in fragment_conditions {
        tested_ids(condition, &mut cooldowns, &mut costs);
    }
    (cooldowns, costs)
}

/// The condition of the branches an activity is in, `branch`, and those of its `<Conditional>`
/// cases `cases`.
fn activity_conditions<'a, Case>(
    branch: &'a Condition,
    cases: &'a [(Condition, Case)],
) -> impl Iterator<Item = &'a Condition> {
    std::iter::once(branch).chain(cases.iter().map(|(condition, _)| condition))
}

/// What the fragment rows of one action list are read from: the animation sources, the bundle
/// rows, the ability rows, and the list with the character's named conditions it reads.
type FragmentSources<'a> = (
    &'a AnimationSources,
    &'a BundleRows,
    &'a AbilityRows<'a>,
    (&'a ActionList, &'a [(String, Condition)]),
);

/// The player database entry of fragment `fragment_name` for the tag state `entry`, as its root
/// scope among `scopes` looks it up: with that scope's own tags added
/// ([`nw_formats::mannequin::ControllerDef::scope_tags`]). The root scope is the one first in
/// `<ScopeDefs>` (Inferred: Mannequin runs an action's fragment on the lowest scope of its
/// scope mask). Observed (`playermalecontrollerdefs.xml` and `player_rifle.adb`, build
/// 25810808): `Ability_Musket_LoadChargeShot_UB` plays on `OffhandTransition` alone, whose tag
/// is `Offhand`; its `Offhand+2H_Ranged+Rifle` entry holds the clip, and its `2H_Ranged+Rifle`
/// entry holds procedural clips only.
fn root_scope_entry<'a>(
    sources: &'a AnimationSources,
    fragment_name: &str,
    entry: &[&str],
    scopes: &[String],
) -> Option<&'a Fragment> {
    let controller = &sources.controller;
    let root = scopes
        .iter()
        .filter_map(|scope| {
            Some((
                controller.scopes.iter().position(|own| own == scope)?,
                scope,
            ))
        })
        .min()
        .map(|(_, scope)| scope);
    let scoped: Vec<&str> = entry
        .iter()
        .copied()
        .chain(
            root.into_iter()
                .flat_map(|scope| controller.scope_tags(scope))
                .map(String::as_str),
        )
        .collect();
    sources.player_fragment_any_case(fragment_name, &scoped)
}

/// The root motion of fragment row `row` over its whole fragment: the main clip of its player
/// database entry on its root scope ([`root_scope_entry`], [`fragment_root`]), with the yaw its
/// root turns per offset ([`root_yaws`]; empty for a root that does not turn
/// [`STILL_ROOT_YAW_RAD`]); `None` for a row with no such entry, no main clip or a root that does
/// not move.
///
/// # Errors
///
/// Returns why when the clip's file is missing or has no frame time.
pub(crate) fn row_root(
    sources: &AnimationSources,
    row: &FragmentRow,
) -> Result<Option<(AttackMotion, Vec<f32>)>, String> {
    let entry: Vec<&str> = row.tags.iter().map(String::as_str).collect();
    let scopes = sources.controller.scopes_of(&row.name, &entry);
    let Some(fragment) = root_scope_entry(sources, &row.name, &entry, scopes) else {
        return Ok(None);
    };
    let Some(length_s) = sources.bodies.fragment_length_s(fragment) else {
        return Err("an animation clip file is missing".to_owned());
    };
    let Some(motion) = fragment_root(sources, fragment, length_s)? else {
        return Ok(None);
    };
    let yaws_rad = fragment
        .main_animation()
        .map(|clip| root_yaws(&sources.bodies, clip, length_s))
        .transpose()?
        .filter(|yaws| yaws.iter().any(|yaw| yaw.abs() >= STILL_ROOT_YAW_RAD))
        .unwrap_or_default();
    Ok(Some((motion, yaws_rad)))
}

/// The row of the entry of fragment `fragment_name` for the tag state `entry` (the entry's own
/// tags), which action `action_name` of `action_list` (whose transitions read the character's
/// named conditions `shared`) plays with one of the list's weapon stances `stances`: the stance
/// whose cell tags the entry holds, else the first with a hit for the entry, else the first. Its
/// player database entry on its root scope ([`root_scope_entry`]) and that stance's attach
/// database entry for those tags, length, scopes, markers, transitions, hit, area casts and mana
/// pays (what the build leaves out goes into `skipped`). `None` when neither database has an
/// entry for them. Observed (build 25810808): the firearms list's `Firearm_Shoot_Primary_UpperBody`
/// entry `2H_Ranged+Aim` holds no stance's cell and hits `MusketAttack1` with the musket
/// stance, the entry `2H_Ranged+Blunderbuss+Aim+TEMP_WeaponMaster` hits
/// `Blunderbuss_ZeroDamage_Mortar` with the blunderbuss stance.
fn fragment_row(
    (sources, rows, data, (action_list, shared)): FragmentSources<'_>,
    stances: &[ListStance<'_>],
    action_name: &str,
    fragment_name: &str,
    entry: &[&str],
    skipped: &mut Vec<(String, String)>,
) -> Option<FragmentRow> {
    let scopes = sources.controller.scopes_of(fragment_name, entry);
    let player = root_scope_entry(sources, fragment_name, entry, scopes);
    let mine = |stance: &ListStance<'_>| {
        fragment_attack(
            sources,
            rows,
            stance.weapon,
            stance.body.as_ref(),
            entry,
            action_name,
            fragment_name,
        )
    };
    let candidates: Vec<&ListStance<'_>> = match stances.iter().find(|stance| stance.held_by(entry))
    {
        Some(holder) => vec![holder],
        None => stances.iter().collect(),
    };
    let mut mined = candidates.into_iter().map(|stance| (stance, mine(stance)));
    let chosen = match mined.next() {
        Some((first, Err(why))) => mined
            .find(|(_, hit)| hit.is_ok())
            .or(Some((first, Err(why)))),
        first => first,
    };
    let attach = chosen
        .as_ref()
        .and_then(|(stance, _)| stance.weapon.attach.as_ref())
        .and_then(|path| sources.attach.get(path))
        .and_then(|adb| {
            let found = adb
                .fragments
                .iter()
                .find(|own| own.name.eq_ignore_ascii_case(fragment_name))?;
            adb.best(&found.name, entry)
        });
    let found: Vec<&Fragment> = attach.into_iter().chain(player).collect();
    if found.is_empty() {
        return None;
    }
    let hit = chosen.and_then(|(_, hit)| {
        hit.map_err(|why| skipped.push((format!("{action_name} hit"), why)))
            .ok()
    });
    let length_ms = hit.as_ref().map_or_else(
        || {
            player
                .and_then(|fragment| sources.bodies.fragment_length_s(fragment))
                .map_or(0, ms)
        },
        |hit| hit.length_ms,
    );
    Some(FragmentRow {
        name: fragment_name.to_owned(),
        tags: entry.iter().map(|tag| (*tag).to_owned()).collect(),
        scopes: scopes.to_vec(),
        length_ms,
        loops: found.iter().any(|fragment| ends_in_loop(fragment)),
        markers: markers_of(&found),
        transitions: transitions_of(&found, action_list, shared),
        hit,
        casts: casts_of((sources, data), &found, entry, skipped),
        mana_pays: mana_pays_of(data, &found, skipped),
    })
}

/// The ability list of the grid list `list`, whose action list is `action_list` and whose
/// transitions read the character's named conditions `shared` ([`shared_conditions`]), in the
/// tag states of the tags `possible`, with the rows of the fragments its actions play in place
/// of their own (`in_place`: the action and the fragment). A list of no weapon class plays no
/// stance, but an entry of it whose row holds no hit takes the shot (a projectile or a hit scan,
/// no melee hit) that the stance whose cell tags it holds ([`ListStance::held_by`]; of those the
/// one of the most tags; the cell of no tag, which every entry holds, names no stance of the
/// entry) gives the row. Observed
/// (build 25810808): `playeractions_attack.actionlist` names no weapon class and plays the basic
/// attacks of every stance, among them the void gauntlet's `Attack_Primary_Upperbody_C1` entry
/// `MagicGauntlet+VoidGauntlet`, which shoots `VoidGauntlet_Primary`; with no stance its rows held
/// no hit, and the script runner fired no void gauntlet shot. The runner fires only a basic
/// attack's shot from its row (a melee hit stays with the attack schedule), and a row with a hit
/// has no root motion of its own (content-tool `driven_roots`): with the melee hits too, 107
/// roots of the attack and rune lists' melee rows were gone.
///
/// [`shared_conditions`]: nw_formats::mannequin::shared_conditions
pub(crate) fn list_of(
    (sources, rows, data): (&AnimationSources, &BundleRows, &AbilityRows<'_>),
    list: &GridList,
    (action_list, shared): (&ActionList, &[(String, Condition)]),
    (possible, in_place): (&[String], &[(String, String)]),
    skipped: &mut Vec<(String, String)>,
) -> AbilityList {
    let actions = &action_list.actions;
    let label = list.weapon_classes.join("+");
    let of_every_stance = list.weapon_classes.is_empty();
    let listed = stances_of(rows, &list.weapon_classes);
    if listed.is_empty() {
        skipped.push((label, "no weapon stance has these item classes".to_owned()));
    }
    let cells: Vec<&String> = if of_every_stance {
        rows.weapons.keys().collect()
    } else {
        listed
    };
    let stances: Vec<ListStance<'_>> = cells
        .into_iter()
        .filter_map(|cell| {
            let weapon = rows.weapons.get(cell)?;
            Some(ListStance {
                cell,
                weapon,
                body: weapon_body(&sources.bodies, weapon),
            })
        })
        .collect();
    let mut fragments: Vec<FragmentRow> = Vec::new();
    // Each fragment an action plays (its own and the fragment of each of its fragment cases,
    // `ChangeActionFragment`), then each one a transition switches a running action to, with
    // the action it belongs to. The runner plays a case's fragment with that fragment's row
    // (`nw_sim_core::cage_runner`): without the row it has no transition, no marker and no
    // length (live 2026-12-07: the Wind Chill `Ability_IceMagic_WindChill_Aim_Long` of the
    // `WindChillEnduringChill` perk held the upper body for 15 s, where the client played the
    // outro after 1.5 s).
    let mut wanted: Vec<(String, String)> = actions
        .iter()
        .flat_map(|action| {
            std::iter::once(&action.fragment)
                .chain(action.fragment_cases.iter().map(|case| &case.fragment))
                .filter(|fragment| !fragment.is_empty())
                .map(|fragment| (action.name.clone(), fragment.clone()))
        })
        .chain(in_place.iter().cloned())
        .collect();
    let mut next = 0;
    while let Some((action_name, fragment_name)) = wanted.get(next).cloned() {
        next += 1;
        if fragments
            .iter()
            .any(|fragment| fragment.name.eq_ignore_ascii_case(&fragment_name))
        {
            continue;
        }
        for entry_tags in entry_tags_of(sources, &fragment_name, possible) {
            let entry: Vec<&str> = entry_tags.iter().map(String::as_str).collect();
            let row_with = |stances: &[ListStance<'_>], skipped: &mut Vec<(String, String)>| {
                fragment_row(
                    (sources, rows, data, (action_list, shared)),
                    stances,
                    &action_name,
                    &fragment_name,
                    &entry,
                    skipped,
                )
            };
            let Some(mut row) = row_with(if of_every_stance { &[] } else { &stances }, skipped)
            else {
                continue;
            };
            if of_every_stance && row.hit.is_none() {
                row.hit = stances
                    .iter()
                    .filter(|stance| !stance_tags(stance.cell).is_empty() && stance.held_by(&entry))
                    .max_by_key(|stance| stance_tags(stance.cell).len())
                    .and_then(|stance| row_with(std::slice::from_ref(stance), &mut Vec::new()))
                    .and_then(|stanced| stanced.hit)
                    .filter(|hit| !matches!(hit.hit, AttackHit::Melee { .. }));
            }
            wanted.extend(
                row.transitions
                    .iter()
                    .filter_map(|transition| match &transition.to {
                        TransitionTo::Fragment(fragment) => {
                            Some((action_name.clone(), fragment.clone()))
                        }
                        TransitionTo::Action(_) => None,
                    }),
            );
            fragments.push(row);
        }
    }
    let list_actions: Vec<ListAction> = actions
        .iter()
        .map(|action| ListAction {
            name: action.name.clone(),
            fragment: action.fragment.clone(),
            activation: action.activation.clone(),
            deactivation: action.deactivation.clone(),
            tag_activities: action.tag_activities.clone(),
            ability: action.ability.clone(),
            charge_take: action.charge_take.clone(),
            move_clears: action.move_clears.clone(),
            group_clears: action.group_clears.clone(),
            fragment_cases: action.fragment_cases.clone(),
            state_activities: action.state_activities.clone(),
            motion_activities: action.motion_activities.clone(),
            casts: action
                .casts
                .iter()
                .filter_map(|cast| {
                    let spell = data.spell(&cast.spell, sources, skipped, true);
                    if spell.is_none() {
                        skipped
                            .push((action.name.clone(), format!("spell {}: no row", cast.spell)));
                    }
                    Some(AbilityCast {
                        condition: cast.condition.clone(),
                        kind: cast.kind,
                        spell: spell?,
                    })
                })
                .collect(),
        })
        .collect();
    let (cooldown_ids, cost_ids) = table_ids(&list_actions, &fragments);
    let cooldowns_ms: BTreeMap<String, u64> = cooldown_ids
        .iter()
        .filter_map(|id| data.cooldowns.get(&id.to_lowercase()).cloned())
        .collect();
    for id in &cooldown_ids {
        if !cooldowns_ms.keys().any(|own| own.eq_ignore_ascii_case(id)) {
            skipped.push((id.clone(), "no cooldown row".to_owned()));
        }
    }
    let mana_costs: BTreeMap<String, f32> = cost_ids
        .iter()
        .filter_map(|id| data.mana.get(&id.to_lowercase()).cloned())
        .collect();
    let tag_groups = groups_of(&sources.tags, &list_actions);
    AbilityList {
        weapon_classes: list.weapon_classes.clone(),
        actions: list_actions,
        fragments,
        cooldowns_ms,
        mana_costs,
        tag_groups,
    }
}

/// The groups of the tag definition `tags` that hold a tag the tag activities of `actions` name
/// or that their `ClearMannequinTagGroup` activities clear, in file order.
fn groups_of(tags: &TagDefinition, actions: &[ListAction]) -> Vec<TagGroup> {
    let named: Vec<&str> = actions
        .iter()
        .flat_map(|action| &action.tag_activities)
        .flat_map(|activity| {
            activity
                .default
                .iter()
                .chain(activity.cases.iter().map(|(_, case)| case))
        })
        .map(|case| case.tag.as_str())
        .collect();
    let cleared: Vec<&str> = actions
        .iter()
        .flat_map(|action| &action.group_clears)
        .map(|clear| clear.group.as_str())
        .collect();
    tags.groups()
        .iter()
        .filter(|group| {
            cleared
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&group.name))
                || group
                    .tags
                    .iter()
                    .any(|tag| named.iter().any(|own| own.eq_ignore_ascii_case(tag)))
        })
        .cloned()
        .collect()
}

/// The ability table of `sources`, with what it left out.
pub fn build_abilities(sources: &AnimationSources) -> (PlayerAbilities, PlayerAbilitiesReport) {
    let mut report = PlayerAbilitiesReport::default();
    let inputs = input_names(sources, &mut report.skipped);
    report.inputs = inputs.len();
    report.skipped.sort();
    report.skipped.dedup();
    (PlayerAbilities { inputs }, report)
}

/// The client's input action names in input-number order, from the input profile of
/// `sources` ([`nw_formats::input_profile`]); none, with the reason in `skipped`, when it is
/// missing or does not read.
fn input_names(sources: &AnimationSources, skipped: &mut Vec<(String, String)>) -> Vec<String> {
    let Some(profile) = sources.input_files.get(INPUT_PROFILE) else {
        skipped.push((INPUT_PROFILE.to_owned(), "not in the paks".to_owned()));
        return Vec::new();
    };
    input_actions(profile, &|path| sources.input_files.get(path).cloned()).unwrap_or_else(|why| {
        skipped.push((INPUT_PROFILE.to_owned(), why.to_string()));
        Vec::new()
    })
}

#[cfg(test)]
mod tests {
    use nw_content::player_attacks::Flight;

    use super::*;

    const PROFILE: &str = "FireBall";
    const SIEGE: &str = "Siege";
    const BEAM: &str = "Beam";
    const PREFAB: &str = "Items/Weapons/FireSiege_Projectile_Scorched_Earth";
    const RANGE_M: f32 = 30.0;
    const RADIUS_M: f32 = 0.3;
    /// The test shots' flat indexes in the ranged attack database.
    const SIEGE_SHOT: u64 = 0;
    const BEAM_SHOT: u64 = 1;
    const FLIGHT: Flight = Flight {
        base_speed_mps: 25.0,
        extra_speed_mps: 0.0,
        time_for_max_speed_s: 0.0,
        gravity_mps2: 0.0,
        lifetime_s: 2.0,
    };

    fn sources() -> AnimationSources {
        AnimationSources {
            player: Vec::new(),
            attach: HashMap::new(),
            actions: Vec::new(),
            action_paths: Vec::new(),
            grid: Vec::new(),
            grid_aliases: Vec::new(),
            grid_rules: Vec::new(),
            virtual_input_lists: Vec::new(),
            controller: nw_formats::mannequin::ControllerDef::default(),
            tags: nw_formats::mannequin::TagDefinition::default(),
            sheathe: None,
            reactions: Vec::new(),
            ranged: HashMap::from([
                (
                    (PROFILE.to_owned(), SIEGE.to_owned()),
                    crate::player_attacks::RangedShot {
                        index: SIEGE_SHOT,
                        range_m: RANGE_M,
                        radius_m: RADIUS_M,
                        hit_scan: false,
                    },
                ),
                (
                    (PROFILE.to_owned(), BEAM.to_owned()),
                    crate::player_attacks::RangedShot {
                        index: BEAM_SHOT,
                        range_m: RANGE_M,
                        radius_m: 0.0,
                        hit_scan: true,
                    },
                ),
            ]),
            flights: HashMap::from([(PREFAB.to_lowercase(), FLIGHT)]),
            slice_lastings: HashMap::new(),
            slice_blasts: HashMap::new(),
            input_files: HashMap::new(),
            bodies: crate::melee_shapes::test_support::bodies(),
            player_settings: Vec::new(),
        }
    }

    fn row(name: &str, prefab: &str) -> SpellData {
        serde_json::from_value(serde_json::json!({
            "spell_id": "Spell_Ability_Firestaff_Fireball",
            "ranged_attack_profile": PROFILE,
            "ranged_attack_name": name,
            "spell_prefab_path": prefab,
        }))
        .expect("row")
    }

    #[test]
    fn a_transition_leads_to_its_action_or_switches_the_fragment() {
        use nw_formats::mannequin::AnimDatabase;

        /// The life staff's ready fragment, cut (`player_magicstaff_heal.adb`, build 25810808):
        /// it goes on with the aim loop, and with `Cast`, which an action of the list plays,
        /// and by `NewAction` to `CastAction`.
        const ADB: &str = r#"<AnimDB><FragmentList>
 <Ready><Fragment Tags="MagicStaff"><ProcLayer>
  <Blend ExitTime="0.4"/><Procedural type="CAGE-TransitionInstant"><ProceduralParams><Input value="Test_AlwaysTrue"/><NewFragment value="Aim"/><NewAction value=""/></ProceduralParams></Procedural>
  <Blend ExitTime="0"/><Procedural type="CAGE-TransitionInstant"><ProceduralParams><Input value="attack_shoot"/><NewFragment value="Cast"/><NewAction value=""/></ProceduralParams></Procedural>
  <Blend ExitTime="0"/><Procedural type="CAGE-TransitionInstant"><ProceduralParams><Input value="attack_shoot"/><NewFragment value=""/><NewAction value="CastAction"/></ProceduralParams></Procedural>
 </ProcLayer></Fragment></Ready>
</FragmentList></AnimDB>"#;
        const ACTIONS: &str = r#"<ActionList><Actions>
 <Action Name="ReadyAction" FragmentName="Ready"/>
 <Action Name="CastAction" FragmentName="Cast"/>
</Actions></ActionList>"#;
        let adb = AnimDatabase::parse(ADB).expect("adb");
        let list = ActionList::parse(ACTIONS).expect("actions");
        let ready = adb.best("Ready", &["MagicStaff"]).expect("fragment");
        let transitions = transitions_of(&[ready], &list, &[]);
        let leads: Vec<(&TransitionTo, Option<&str>)> = transitions
            .iter()
            .map(|transition| (&transition.to, transition.input.as_deref()))
            .collect();
        assert_eq!(
            leads,
            [
                (&TransitionTo::Fragment("Aim".to_owned()), None),
                (
                    &TransitionTo::Fragment("Cast".to_owned()),
                    Some("attack_shoot")
                ),
                (
                    &TransitionTo::Action("CastAction".to_owned()),
                    Some("attack_shoot")
                ),
            ]
        );
    }

    #[test]
    fn a_buffered_clip_keeps_a_press_for_the_instant_clip_after_it() {
        use nw_formats::mannequin::AnimDatabase;

        /// The flail's Slam fragment, cut (`player_flail.adb`, build 25810808): one layer
        /// buffers the Blast from 0.1 s and takes it from 1.4 s; another layer has an instant
        /// clip with no buffer.
        const ADB: &str = r#"<AnimDB><FragmentList>
 <Slam><Fragment Tags="Flail"><ProcLayer>
  <Blend ExitTime="0.1"/><Procedural type="CAGE-TransitionBuffered"><ProceduralParams><Condition value="CanAttack_Flail_Blast"/><NewFragment value=""/><NewAction value="Ability_Flail_Blast"/></ProceduralParams></Procedural>
  <Blend ExitTime="1.3"/><Procedural type="CAGE-TransitionInstant"><ProceduralParams><Condition value="CanAttack_Flail_Blast"/><NewFragment value=""/><NewAction value="Ability_Flail_Blast"/></ProceduralParams></Procedural>
 </ProcLayer><ProcLayer>
  <Blend ExitTime="1.4"/><Procedural type="CAGE-TransitionInstant"><ProceduralParams><Input value="attack_primary_virtual"/><NewFragment value=""/><NewAction value="Attack"/></ProceduralParams></Procedural>
 </ProcLayer></Fragment></Slam>
</FragmentList></AnimDB>"#;
        const ACTIONS: &str = r#"<ActionList><Actions>
 <Action Name="Ability_Flail_Blast" FragmentName="Blast"/>
</Actions>
<Conditions><And name="CanAttack_Flail_Blast"><IfMannequinTag TagName="Flail"/></And></Conditions>
</ActionList>"#;
        let adb = AnimDatabase::parse(ADB).expect("adb");
        let list = ActionList::parse(ACTIONS).expect("actions");
        let slam = adb.best("Slam", &["Flail"]).expect("fragment");
        let transitions = transitions_of(&[slam], &list, &[]);
        let windows: Vec<(&TransitionTo, Option<u64>, u64)> = transitions
            .iter()
            .map(|transition| {
                (
                    &transition.to,
                    transition.buffer_start_ms,
                    transition.start_ms,
                )
            })
            .collect();
        assert_eq!(
            windows,
            [
                (
                    &TransitionTo::Action("Ability_Flail_Blast".to_owned()),
                    Some(100),
                    1_400
                ),
                (&TransitionTo::Action("Attack".to_owned()), None, 1_400),
            ]
        );
        assert_eq!(
            transitions[0].condition,
            list.resolved_condition("CanAttack_Flail_Blast"),
            "the lower-case name resolves"
        );
    }

    /// The fire staff's Incinerate loop, cut (`player_magicstaff_fire.adb`, build 25810808): it
    /// casts `Spell_Ability_FireStaff_Incinerate` by a `CAGE-CastSpell` clip and pays mana by a
    /// `CAGE-PayManaCost` clip. A flying spell's clip is the hit, not an area cast, and a clip
    /// whose condition no list names never plays. Before, the table kept neither clip, and
    /// Incinerate cast nothing and cost nothing (live 2026-12-01).
    #[test]
    fn a_fragment_keeps_its_area_cast_clips_and_mana_pays() {
        use nw_formats::mannequin::AnimDatabase;

        const INCINERATE: &str = "Spell_Ability_FireStaff_Incinerate";
        const COST: &str = "FireStaff_Incinerate";
        const COST_MANA: f32 = 22.0;
        const CAST_MS: u64 = 100;
        const ADB: &str = r#"<AnimDB><FragmentList>
 <Incinerate_Loop><Fragment Tags="MagicStaff+Fire">
  <ProcLayer><Blend ExitTime="0"/><Procedural type="CAGE-PayManaCost"><ProceduralParams><CostID value="FireStaff_Incinerate"/></ProceduralParams></Procedural></ProcLayer>
  <ProcLayer><Blend ExitTime="0.1"/><Procedural type="CAGE-CastSpell"><ProceduralParams><SpellName value="Spell_Ability_FireStaff_Incinerate"/><Condition value=""/></ProceduralParams></Procedural></ProcLayer>
  <ProcLayer><Blend ExitTime="0.2"/><Procedural type="CAGE-CastSpell"><ProceduralParams><SpellName value="Spell_Ability_Firestaff_Fireball"/></ProceduralParams></Procedural></ProcLayer>
  <ProcLayer><Blend ExitTime="0.3"/><Procedural type="CAGE-CastSpell"><ProceduralParams><SpellName value="Spell_Ability_FireStaff_Incinerate"/><Condition value="Unknown_Condition"/></ProceduralParams></Procedural></ProcLayer>
 </Fragment></Incinerate_Loop>
</FragmentList></AnimDB>"#;
        let adb = AnimDatabase::parse(ADB).expect("adb");
        let tags = ["MagicStaff", "Fire"];
        let fragment = adb.best("Incinerate_Loop", &tags).expect("fragment");
        let area: SpellData =
            serde_json::from_value(serde_json::json!({ "spell_id": INCINERATE })).expect("row");
        let flying = row(SIEGE, PREFAB);
        let data = AbilityRows {
            cooldowns: HashMap::new(),
            mana: HashMap::from([(COST.to_lowercase(), (COST.to_owned(), COST_MANA))]),
            spells: HashMap::from([
                (INCINERATE.to_lowercase(), &area),
                (flying.spell_id.to_lowercase(), &flying),
            ]),
        };
        let sources = sources();
        let mut skipped = Vec::new();
        let casts = casts_of((&sources, &data), &[fragment], &tags, &mut skipped);
        let cast: Vec<(&str, u64, bool)> = casts
            .iter()
            .map(|cast| {
                (
                    cast.spell.id.as_str(),
                    cast.start_ms,
                    cast.condition.is_some(),
                )
            })
            .collect();
        assert_eq!(cast, [(INCINERATE, CAST_MS, false)]);
        assert_eq!(
            mana_pays_of(&data, &[fragment], &mut skipped),
            [ManaPay {
                cost: COST_MANA,
                start_ms: 0,
            }]
        );
        assert!(skipped.is_empty(), "{skipped:?}");
    }

    /// The fire staff's Burn Out loop, cut (`player_magicstaff_fire.adb`, build 25810808): its
    /// clip loops from 0 s, `BlockDisabled` is the last clip of its layer, and the transition
    /// to `Ability_Fire_Staff_Speed_Stop` from 0.867 s too; a marker with a clip after it ends
    /// there.
    #[test]
    fn a_looping_fragment_keeps_its_open_clips_without_an_end() {
        use nw_formats::mannequin::AnimDatabase;

        const ADB: &str = r#"<AnimDB><FragmentList>
 <Speed_Loop><Fragment Tags="MagicStaff+Fire">
  <AnimLayer><Blend ExitTime="0" StartTime="0" Duration="0.00077056885"/><Animation name="elm_fire_stf_dash_loop" flags="Loop"/></AnimLayer>
  <ProcLayer><Blend ExitTime="0"/><Procedural type="CAGE-Named"><ProceduralParams><Name value="BlockDisabled"/></ProceduralParams></Procedural></ProcLayer>
  <ProcLayer><Blend ExitTime="0"/><Procedural type="CAGE-Named"><ProceduralParams><Name value="Ability_Startup"/></ProceduralParams></Procedural><Blend ExitTime="0.3"/><Procedural type=""/></ProcLayer>
  <ProcLayer><Blend ExitTime="0.86666667"/><Procedural type="CAGE-TransitionInstant"><ProceduralParams><Input value=""/><Condition value=""/><NewFragment value=""/><NewAction value="Speed_Stop"/></ProceduralParams></Procedural></ProcLayer>
 </Fragment></Speed_Loop>
 <Speed_Stop><Fragment Tags="MagicStaff+Fire">
  <AnimLayer><Blend ExitTime="0"/><Animation name="elm_fire_stf_dash_end"/><Blend ExitTime="0.5"/><Animation name=""/></AnimLayer>
 </Fragment></Speed_Stop>
</FragmentList></AnimDB>"#;
        const ACTIONS: &str = r#"<ActionList><Actions>
 <Action Name="Speed_Loop" FragmentName="Speed_Loop"/>
 <Action Name="Speed_Stop" FragmentName="Speed_Stop"/>
</Actions></ActionList>"#;
        const STARTUP_END_MS: u64 = 300;
        const STOP_START_MS: u64 = 867;
        let adb = AnimDatabase::parse(ADB).expect("adb");
        let list = ActionList::parse(ACTIONS).expect("actions");
        let tags = ["MagicStaff", "Fire"];
        let looped = adb.best("Speed_Loop", &tags).expect("loop");
        assert!(ends_in_loop(looped));
        assert!(
            !ends_in_loop(adb.best("Speed_Stop", &tags).expect("stop")),
            "an empty clip ends the layer"
        );
        let markers = markers_of(&[looped]);
        let ends: Vec<(&str, Option<u64>)> = markers
            .iter()
            .map(|marker| (marker.name.as_str(), marker.end_ms))
            .collect();
        assert_eq!(
            ends,
            [
                ("BlockDisabled", None),
                ("Ability_Startup", Some(STARTUP_END_MS))
            ]
        );
        let transitions = transitions_of(&[looped], &list, &[]);
        assert_eq!(transitions.len(), 1);
        assert_eq!(
            transitions[0].to,
            TransitionTo::Action("Speed_Stop".to_owned())
        );
        assert_eq!(
            (transitions[0].start_ms, transitions[0].end_ms),
            (STOP_START_MS, None)
        );
    }

    /// The axe's walk stop, cut (`player_axe.adb`, build 25810808): its body clip plays once on
    /// the first layer and its pose loops on the second, and retail ends it as a stop with no
    /// loop ([`ends_in_loop`]); a loop on the first layer still loops whatever the later
    /// layers play.
    #[test]
    fn only_a_loop_on_the_first_animation_layer_makes_a_fragment_loop() {
        use nw_formats::mannequin::AnimDatabase;

        const ADB: &str = r#"<AnimDB><FragmentList>
 <Nav_Stop><Fragment BlendOutDuration="0.2" Tags="1H_Melee+Axe+Stand+Run">
  <AnimLayer><Blend ExitTime="0" StartTime="0" Duration="0.2"/><Animation name="cmbt_walk_stop_1h_f"/></AnimLayer>
  <AnimLayer><Blend ExitTime="0" StartTime="0" Duration="0.2"/><Animation name="raxe_pose_add" flags="Loop"/></AnimLayer>
 </Fragment></Nav_Stop>
 <Speed_Loop><Fragment Tags="MagicStaff+Fire">
  <AnimLayer><Blend ExitTime="0"/><Animation name="elm_fire_stf_dash_loop" flags="Loop"/></AnimLayer>
  <AnimLayer><Blend ExitTime="0"/><Animation name="elm_fire_stf_dash_end"/></AnimLayer>
 </Fragment></Speed_Loop>
</FragmentList></AnimDB>"#;
        let adb = AnimDatabase::parse(ADB).expect("adb");
        let stop = adb
            .best("Nav_Stop", &["1H_Melee", "Axe", "Stand", "Run"])
            .expect("stop");
        assert!(!ends_in_loop(stop), "a looping pose on a later layer");
        let looped = adb
            .best("Speed_Loop", &["MagicStaff", "Fire"])
            .expect("loop");
        assert!(ends_in_loop(looped), "a loop on the first layer");
    }

    /// The musket's Powder Burn load, cut (`player_rifle.adb` and `playermalecontrollerdefs.xml`,
    /// build 25810808): the fragment plays on `OffhandTransition` alone, whose own tag is
    /// `Offhand`, so its root scope takes the `Offhand` entry, whose clip its empty clip ends at
    /// 0.167 s, and not the entry with procedural clips only. Before, the row had the length 0
    /// and the action ended in the record after the press (live `live-20261205g`,
    /// `c=1910..1911`).
    #[test]
    fn a_fragment_takes_the_entry_of_its_root_scope_tags() {
        use nw_formats::mannequin::{AnimDatabase, ControllerDef};

        const LOAD: &str = "Ability_Musket_LoadChargeShot_UB";
        const LOAD_MS: u64 = 167;
        const ADB: &str = r#"<AnimDB><FragmentList>
 <Ability_Musket_LoadChargeShot_UB>
  <Fragment BlendOutDuration="0.2" Tags="Offhand+2H_Ranged+Rifle">
   <AnimLayer><Blend ExitTime="0" StartTime="0" Duration="0"/><Animation name="rifle_spc_charge_ub" weight="0"/><Blend ExitTime="0.16666667" StartTime="0" Duration="0"/><Animation name=""/></AnimLayer>
   <ProcLayer><Blend ExitTime="0"/><Procedural type="ParticleEffect"><ProceduralParams><EffectName value="wFX_Musket_Sharpshooter.Power_Ready_2b"/></ProceduralParams></Procedural></ProcLayer>
  </Fragment>
  <Fragment BlendOutDuration="0.2" Tags="2H_Ranged+Rifle">
   <ProcLayer><Blend ExitTime="0"/><Procedural type="ParticleEffect"><ProceduralParams><EffectName value="wFX_Musket_Sharpshooter.Power_Ready_2b"/></ProceduralParams></Procedural><Blend ExitTime="1.3333334"/><Procedural type="ParticleEffect"><ProceduralParams><EffectName value="wFX_Musket_Sharpshooter.Power_Swipe_1"/></ProceduralParams></Procedural></ProcLayer>
  </Fragment>
 </Ability_Musket_LoadChargeShot_UB>
</FragmentList></AnimDB>"#;
        const CONTROLLER: &str = r#"<ControllerDef>
 <Tags filename="Animations/Mannequin/ADB/Player/PlayerMaleTags.xml"/>
 <FragmentDefs><Ability_Musket_LoadChargeShot_UB scopes="OffhandTransition"/></FragmentDefs>
 <ScopeDefs>
  <FullBody layer="0" numLayers="4" context="Char3P"/>
  <OffhandTransition layer="9" numLayers="1" context="Char3P" Tags="Offhand"/>
 </ScopeDefs>
</ControllerDef>"#;
        let mut sources = sources();
        sources.player = vec![AnimDatabase::parse(ADB).expect("adb")];
        sources.controller = ControllerDef::parse(CONTROLLER).expect("controller");
        let tags = ["2H_Ranged", "Rifle"];
        let scopes = sources.controller.scopes_of(LOAD, &tags);
        assert_eq!(scopes, ["OffhandTransition"]);
        let load = root_scope_entry(&sources, LOAD, &tags, scopes).expect("entry");
        assert_eq!(load.tags, ["Offhand", "2H_Ranged", "Rifle"]);
        let length_s = sources.bodies.fragment_length_s(load).expect("length");
        assert_eq!(ms(length_s), LOAD_MS);
    }

    /// The musket's Shooter's Stance ready action, cut (`playeractions_ability_musket.actionlist`,
    /// build 25810808): it sets `Crouch` and `HeavyAim` (one in a branch), unsets `Aim` and
    /// sets `Stand` as it stops; another action of the list sets `Prone`.
    #[test]
    fn an_action_list_sets_the_tags_of_its_set_cases() {
        const ACTIONS: &str = r#"<ActionList><Actions>
 <Action Name="Musket_ShootersStance_Ready" FragmentName="Ability_Musket_ShootersStance_Ready">
  <Activities>
   <SetMannequinTag><Default TagName="HeavyAim" OnEnter="Set" OnExit="Unset"/></SetMannequinTag>
   <IfThenElse><IfCondition><IfMannequinTag TagName="Stand"/></IfCondition><ThenActivity><Group>
    <SetMannequinTag><Default TagName="Crouch" OnEnter="Set" OnExit="NoEffect"/></SetMannequinTag>
   </Group></ThenActivity></IfThenElse>
   <SetMannequinTag><Default TagName="Aim" OnEnter="Unset" OnExit="NoEffect"/></SetMannequinTag>
   <SetMannequinTag><Default TagName="Stand" OnEnter="NoEffect" OnExit="Set"/></SetMannequinTag>
  </Activities>
 </Action>
 <Action Name="Other" FragmentName="Other">
  <Activities><SetMannequinTag><Default TagName="Prone" OnEnter="Set"/></SetMannequinTag></Activities>
 </Action>
</Actions></ActionList>"#;
        let list = ActionList::parse(ACTIONS).expect("actions");
        assert_eq!(tags_set_in(&list), ["Crouch", "HeavyAim", "Prone", "Stand"]);
    }

    /// The bow's Penetrating Shot aim, cut (`playeractions_ability_bow.actionlist` and
    /// `playermaletags.xml`, build 25810808): it sets `PenetratingAim` and clears the `Aiming`
    /// group as it stops, and sets `AimDownSights`, in no group. The list keeps the `Aiming`
    /// group and the `Magic` group that one of its actions names a tag of, not the `Posture`
    /// group that none names.
    #[test]
    fn a_list_keeps_the_tag_groups_its_actions_set_or_clear() {
        const ACTIONS: &str = r#"<ActionList><Actions>
 <Action Name="Bow_Penetrating_Aim_SubState" FragmentName="Bow_Aim_UpperBody"><Activities>
  <SetMannequinTag><Default TagName="PenetratingAim" OnEnter="Set" OnExit="NoEffect"/>
  </SetMannequinTag>
  <SetMannequinTag><Default TagName="AimDownSights" OnEnter="Set" OnExit="Unset"/>
  </SetMannequinTag>
  <ClearMannequinTagGroup><Default TagGroupName="Aiming" OnEnter="NoEffect" OnExit="Clear"/>
  </ClearMannequinTagGroup>
 </Activities></Action>
 <Action Name="Other" FragmentName="Other"><Activities>
  <SetMannequinTag><Default TagName="Fire" OnEnter="Set" OnExit="Unset"/></SetMannequinTag>
 </Activities></Action>
</Actions></ActionList>"#;
        const TAGS: &str = r#"<TagDefinition version="2"><Tags>
 <Group name="Posture"><Tag name="Stand"/><Tag name="Crouch"/></Group>
 <Group name="Aiming"><Tag name="Aim"/><Tag name="HeavyAim"/><Tag name="PenetratingAim"/></Group>
 <Group name="Magic"><Tag name="Heal"/><Tag name="Fire"/></Group>
 <Tag name="AimDownSights"/>
</Tags></TagDefinition>"#;
        let list = ActionList::parse(ACTIONS).expect("actions");
        let actions: Vec<ListAction> = list
            .actions
            .iter()
            .map(|action| ListAction {
                name: action.name.clone(),
                fragment: action.fragment.clone(),
                activation: None,
                deactivation: None,
                tag_activities: action.tag_activities.clone(),
                ability: None,
                casts: Vec::new(),
                charge_take: None,
                move_clears: Vec::new(),
                group_clears: action.group_clears.clone(),
                fragment_cases: Vec::new(),
                state_activities: Vec::new(),
                motion_activities: Vec::new(),
            })
            .collect();
        let tags = TagDefinition::parse(TAGS).expect("tags");
        let groups: Vec<String> = groups_of(&tags, &actions)
            .into_iter()
            .map(|group| group.name)
            .collect();
        assert_eq!(groups, ["Aiming", "Magic"]);
    }

    /// The bow's aim fragment, cut (`player_bow.adb`, build 25810808): a `Bow` entry, a
    /// `Bow+PenetratingAim` one, a crouched one and an oil one. A bow holder whose lists set
    /// `PenetratingAim` but never `Crouch` can play the first two; an entry with fragment tags is
    /// no option of a tag state.
    #[test]
    fn a_fragment_keeps_the_entries_its_weapon_can_play() {
        use nw_formats::mannequin::AnimDatabase;

        const ADB: &str = r#"<AnimDB><FragmentList>
 <Bow_Aim_UpperBody>
  <Fragment Tags="Bow+Crouch+PenetratingAim"/>
  <Fragment Tags="Bow+PenetratingAim"/>
  <Fragment Tags="Bow"/>
  <Fragment Tags="Oil+Bow" FragTags="FireOil"/>
 </Bow_Aim_UpperBody>
</FragmentList></AnimDB>"#;
        let mut sources = sources();
        sources.player = vec![AnimDatabase::parse(ADB).expect("adb")];
        let possible: Vec<String> = ["Bow", "LongBow", "PenetratingAim", "Oil"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(
            entry_tags_of(&sources, "bow_aim_upperbody", &possible),
            [vec!["Bow", "PenetratingAim"], vec!["Bow"]]
        );
    }

    /// A bow list can hold the tags of both bow stances (`Bow` for the tutorial and mob bows,
    /// `Bow,LongBow` for the player bows `BowT1` to `BowT5`), those its own and the archery
    /// list's actions set, and no tag of another weapon's stance or list.
    #[test]
    fn a_list_can_hold_its_stances_and_its_weapons_list_tags() {
        const ARCHERY: &str = "archery.actionlist";
        const ABILITY: &str = "ability_bow.actionlist";
        const SWORD: &str = "sword.actionlist";
        let classes = |list: &[&str]| -> BTreeSet<String> {
            list.iter().map(|class| (*class).to_owned()).collect()
        };
        let rows = BundleRows::with_weapon_classes(BTreeMap::from([
            ("Bow".to_owned(), classes(&["Bow"])),
            ("Bow,LongBow".to_owned(), classes(&["Bow"])),
            ("1H_Melee,Sword".to_owned(), classes(&["Sword"])),
        ]));
        let setting = |tag: &str| {
            ActionList::parse(&format!(
                r#"<ActionList><Actions><Action Name="A" FragmentName="A"><Activities>
<SetMannequinTag><Default TagName="{tag}" OnEnter="Set" OnExit="Unset"/></SetMannequinTag>
</Activities></Action></Actions></ActionList>"#
            ))
            .expect("actions")
        };
        let grid = |path: &str, class: &str| GridList {
            path: path.to_owned(),
            aliased: Vec::new(),
            weapon_classes: vec![class.to_owned()],
        };
        let mut sources = sources();
        sources.grid = vec![
            grid(ARCHERY, "Bow"),
            grid(ABILITY, "Bow"),
            grid(SWORD, "Sword"),
        ];
        sources.actions = vec![setting("Aim"), setting("PenetratingAim"), setting("Block")];
        sources.action_paths = [ARCHERY, ABILITY, SWORD].map(str::to_owned).to_vec();
        assert_eq!(
            possible_tags(&sources, &rows, &sources.grid[1]),
            ["Aim", "Bow", "LongBow", "PenetratingAim"]
        );
    }

    #[test]
    fn a_ranged_spell_flies_as_its_prefab_and_a_hit_scan_does_not() {
        let sources = sources();
        assert_eq!(
            spell_projectile(&sources, PROFILE, SIEGE, &row(SIEGE, PREFAB)),
            Some(SpellProjectile {
                range_m: RANGE_M,
                radius_m: RADIUS_M,
                flight: Some(FLIGHT),
            }),
        );
        let beam = spell_projectile(&sources, PROFILE, BEAM, &row(BEAM, "Items/None"));
        assert_eq!(beam.map(|beam| beam.flight), Some(None), "a hit scan");
        assert_eq!(
            spell_projectile(&sources, PROFILE, SIEGE, &row(SIEGE, "Items/None")),
            None,
            "no flight"
        );
        assert_eq!(
            spell_projectile(&sources, PROFILE, "Unknown", &row("Unknown", PREFAB)),
            None,
            "no ranged attack"
        );
    }

    #[test]
    fn a_spell_keeps_its_clear_rules_and_its_secondary_one_level_deep() {
        const WELL: &str = "Spell_GreatAxe_GravityWell_Projectile";
        const VORTEX: &str = "Spell_GreatAxe_GravityWell_Vortex";
        const LOST: &str = "Spell_Lost";
        let well: SpellData = serde_json::from_value(serde_json::json!({
            "spell_id": WELL,
            "secondary_spell_id": VORTEX,
        }))
        .expect("row");
        let vortex: SpellData = serde_json::from_value(serde_json::json!({
            "spell_id": VORTEX,
            "clear_on_exit": "1",
            "clear_on_end": true,
            "secondary_spell_id": WELL,
        }))
        .expect("row");
        let lost: SpellData = serde_json::from_value(serde_json::json!({
            "spell_id": LOST,
            "secondary_spell_id": "Spell_Nowhere",
        }))
        .expect("row");
        let data = AbilityRows {
            cooldowns: HashMap::new(),
            mana: HashMap::new(),
            spells: HashMap::from([
                (WELL.to_lowercase(), &well),
                (VORTEX.to_lowercase(), &vortex),
                (LOST.to_lowercase(), &lost),
            ]),
        };
        let mut skipped = Vec::new();
        let spell = data
            .spell(WELL, &sources(), &mut skipped, true)
            .expect("spell");
        let secondary = spell.secondary.expect("secondary");
        assert_eq!(secondary.id, VORTEX);
        assert!(secondary.clear_on_exit && secondary.clear_on_end);
        assert!(secondary.secondary.is_none(), "one level");
        assert!(!spell.clear_on_exit && !spell.clear_on_end);
        assert!(skipped.is_empty());
        let lost = data
            .spell(LOST, &sources(), &mut skipped, true)
            .expect("spell");
        assert!(lost.secondary.is_none());
        assert_eq!(skipped.len(), 1, "{skipped:?}");
    }

    /// An area spell that does not fly keeps its slice's lasting, and its tertiary spell comes
    /// with its secondary (Oblivion's `VoidGauntlet_NullChamber_AoE`).
    #[test]
    fn an_area_spell_keeps_its_slice_lasting_and_its_tertiary_spell() {
        const AREA: &str = "Spell_Area";
        const ENEMIES: &str = "Spell_Area_Enemies";
        const FRIENDS: &str = "Spell_Area_Friends";
        const PREFAB: &str = "Items/Weapons/Spell_Area";
        const LASTING_MS: u64 = 6_000;
        let area: SpellData = serde_json::from_value(serde_json::json!({
            "spell_id": AREA,
            "duration": -1,
            "spell_prefab_path": PREFAB,
            "secondary_spell_id": ENEMIES,
            "tertiary_spell_id": FRIENDS,
        }))
        .expect("row");
        let row = |id: &str| -> SpellData {
            serde_json::from_value(serde_json::json!({ "spell_id": id, "duration": -1 }))
                .expect("row")
        };
        let (enemies, friends) = (row(ENEMIES), row(FRIENDS));
        let data = AbilityRows {
            cooldowns: HashMap::new(),
            mana: HashMap::new(),
            spells: HashMap::from([
                (AREA.to_lowercase(), &area),
                (ENEMIES.to_lowercase(), &enemies),
                (FRIENDS.to_lowercase(), &friends),
            ]),
        };
        let mut sources = sources();
        sources
            .slice_lastings
            .insert(PREFAB.to_lowercase(), LASTING_MS);
        let mut skipped = Vec::new();
        let spell = data
            .spell(AREA, &sources, &mut skipped, true)
            .expect("spell");
        assert_eq!(spell.lasting_ms(), Some(LASTING_MS));
        assert_eq!(
            spell.secondary.as_ref().map(|own| own.id.as_str()),
            Some(ENEMIES)
        );
        assert_eq!(
            spell.tertiary.as_ref().map(|own| own.id.as_str()),
            Some(FRIENDS)
        );
        assert!(skipped.is_empty(), "{skipped:?}");
    }

    #[test]
    fn a_stance_whose_tags_name_the_class_wins_over_a_tool_of_that_class() {
        let classes = |list: &[&str]| -> BTreeSet<String> {
            list.iter().map(|class| (*class).to_owned()).collect()
        };
        let rows = BundleRows::with_weapon_classes(BTreeMap::from([
            ("1H_FleshingKnife".to_owned(), classes(&["Sword", "Weapon"])),
            ("1H_Melee,Sword".to_owned(), classes(&["Sword", "Weapon"])),
            (
                "2H_Melee,GreatAxe".to_owned(),
                classes(&["2HAxe", "Weapon"]),
            ),
        ]));
        let of = |class: &str| {
            stances_of(&rows, &[class.to_owned()])
                .first()
                .copied()
                .cloned()
        };
        assert_eq!(of("Sword").as_deref(), Some("1H_Melee,Sword"));
        assert_eq!(
            of("2HAxe").as_deref(),
            Some("2H_Melee,GreatAxe"),
            "by item class"
        );
        assert_eq!(of("Dagger"), None);
    }

    /// Observed (build 25810808): the firearms list (`playeractions_firearms.actionlist`) is of
    /// the item classes `Musket` and `Blunderbuss`. The musket's cell `2H_Ranged,Rifle` names no
    /// class (its items are of class `Musket`), the blunderbuss's cell names `Blunderbuss`. The
    /// list has both stances, the musket's first, and an entry plays the stance whose cell tags
    /// it holds.
    #[test]
    fn a_list_of_two_classes_has_the_stance_of_each_and_an_entry_plays_the_one_it_holds() {
        const MUSKET_CELL: &str = "2H_Ranged,Rifle";
        const BLUNDERBUSS_CELL: &str = "2H_Ranged,Blunderbuss";
        let classes = |list: &[&str]| -> BTreeSet<String> {
            list.iter().map(|class| (*class).to_owned()).collect()
        };
        let rows = BundleRows::with_weapon_classes(BTreeMap::from([
            (
                BLUNDERBUSS_CELL.to_owned(),
                classes(&["Blunderbuss", "Weapon"]),
            ),
            (MUSKET_CELL.to_owned(), classes(&["Musket", "Weapon"])),
        ]));
        let cells = stances_of(&rows, &["Musket".to_owned(), "Blunderbuss".to_owned()]);
        assert_eq!(cells, [MUSKET_CELL, BLUNDERBUSS_CELL]);
        let weapon = WeaponStance::default();
        let stance = |cell| ListStance {
            cell,
            weapon: &weapon,
            body: Ok(None),
        };
        assert!(stance(MUSKET_CELL).held_by(&["2H_Ranged", "Rifle", "Aim", "GenericTagA"]));
        assert!(!stance(MUSKET_CELL).held_by(&["2H_Ranged", "Aim"]));
        assert!(!stance(BLUNDERBUSS_CELL).held_by(&["2H_Ranged", "Aim"]));
        assert!(stance(BLUNDERBUSS_CELL).held_by(&[
            "2H_Ranged",
            "Blunderbuss",
            "Aim",
            "TEMP_WeaponMaster"
        ]));
    }

    /// The fire staff's charge, cut (`player_magicstaff_fire.adb` and
    /// `playeractions_ability_firemagic.actionlist`, build 25810808): the charge goes on to the
    /// heavy cast from 0.667 s on `CanAttack_Heavy_FireStaff` (`IfManaCost FireStaff_Heavy`) and
    /// to Pillar of Fire from 0.4 s while its cooldown does not run; a branch of the charge's
    /// tag activities tests Burn Out's cooldown. No activation, deactivation or cast of the list
    /// tests one of them. The list holds the rows of all three. Before, it held none: the heavy
    /// cost held for no mana, and the runner never started the heavy cast (client trace
    /// 2026-12-06).
    #[test]
    fn a_list_holds_the_rows_its_fragment_transitions_and_activities_test() {
        use nw_formats::mannequin::AnimDatabase;

        const HEAVY_COST: &str = "FireStaff_Heavy";
        const HEAVY_MANA: f32 = 0.0;
        const PILLAR: &str = "Ability_Firestaff_PillarofFire";
        const PILLAR_MS: u64 = 12_000;
        const BURN_OUT: &str = "Ability_Firestaff_BurnOut";
        const BURN_OUT_MS: u64 = 8_000;
        const ADB: &str = r#"<AnimDB><FragmentList>
 <Charge><Fragment Tags="MagicStaff+Fire"><ProcLayer>
  <Blend ExitTime="0.4"/><Procedural type="CAGE-TransitionInstant"><ProceduralParams><Condition value="CanAttack_Pillar"/><NewFragment value=""/><NewAction value="Pillar"/></ProceduralParams></Procedural>
  <Blend ExitTime="0.66666669"/><Procedural type="CAGE-TransitionInstant"><ProceduralParams><Condition value="CanAttack_Heavy_FireStaff"/><NewFragment value=""/><NewAction value="Cast_Heavy"/></ProceduralParams></Procedural>
 </ProcLayer></Fragment></Charge>
</FragmentList></AnimDB>"#;
        const ACTIONS: &str = r#"<ActionList><Actions>
 <Action Name="Charge" FragmentName="Charge"><Activities>
  <IfThenElse><IfCondition><IfCooldownTimer AbilityID="Ability_Firestaff_BurnOut"/></IfCondition><ThenActivity><Group>
   <SetMannequinTag><Default TagName="Fire" OnEnter="Set" OnExit="Unset"/></SetMannequinTag>
  </Group></ThenActivity></IfThenElse>
 </Activities></Action>
</Actions>
<Conditions>
 <And Name="CanAttack_Heavy_FireStaff"><IfManaCost ComparisonType="GreaterThanOrEqual" CostID="FireStaff_Heavy"/></And>
 <And Name="CanAttack_Pillar"><Not><IfCooldownTimer AbilityID="Ability_Firestaff_PillarofFire"/></Not></And>
</Conditions></ActionList>"#;
        let mut sources = sources();
        sources.player = vec![AnimDatabase::parse(ADB).expect("adb")];
        let list = ActionList::parse(ACTIONS).expect("actions");
        let row = |id: &str, time_ms| (id.to_lowercase(), (id.to_owned(), time_ms));
        let data = AbilityRows {
            cooldowns: HashMap::from([row(PILLAR, PILLAR_MS), row(BURN_OUT, BURN_OUT_MS)]),
            mana: HashMap::from([(
                HEAVY_COST.to_lowercase(),
                (HEAVY_COST.to_owned(), HEAVY_MANA),
            )]),
            spells: HashMap::new(),
        };
        let grid = GridList {
            path: String::new(),
            aliased: Vec::new(),
            weapon_classes: Vec::new(),
        };
        let possible = ["MagicStaff", "Fire"].map(str::to_owned);
        let mut skipped = Vec::new();
        let built = list_of(
            (
                &sources,
                &BundleRows::with_weapon_classes(BTreeMap::new()),
                &data,
            ),
            &grid,
            (&list, &[]),
            (&possible, &[]),
            &mut skipped,
        );
        assert_eq!(
            built.mana_costs,
            BTreeMap::from([(HEAVY_COST.to_owned(), HEAVY_MANA)])
        );
        assert_eq!(
            built.cooldowns_ms,
            BTreeMap::from([
                (BURN_OUT.to_owned(), BURN_OUT_MS),
                (PILLAR.to_owned(), PILLAR_MS)
            ])
        );
    }

    #[test]
    fn a_list_holds_a_row_for_the_fragment_of_each_fragment_case() {
        use nw_formats::mannequin::AnimDatabase;

        const AIM: &str = "Ability_IceMagic_WindChill_Aim";
        const AIM_LONG: &str = "Ability_IceMagic_WindChill_Aim_Long";
        // `IceMagic_WindChill_AimSubState` of the ice gauntlet's action list, trimmed: the
        // perk plays the long aim in place of the aim.
        const ADB: &str = r#"<AnimDB><FragmentList>
 <Ability_IceMagic_WindChill_Aim><Fragment Tags="MagicGauntlet+Ice"><ProcLayer><Blend ExitTime="0"/></ProcLayer></Fragment></Ability_IceMagic_WindChill_Aim>
 <Ability_IceMagic_WindChill_Aim_Long><Fragment Tags="MagicGauntlet+Ice"><ProcLayer><Blend ExitTime="0"/></ProcLayer></Fragment></Ability_IceMagic_WindChill_Aim_Long>
</FragmentList></AnimDB>"#;
        const ACTIONS: &str = r#"<ActionList><Actions>
 <Action Name="IceMagic_WindChill_AimSubState" FragmentName="Ability_IceMagic_WindChill_Aim"><Activities>
  <ChangeActionFragment>
   <Default UseDefaultFragment="true" FragmentName=""/>
   <Conditional Name="EnduringChill" UseDefaultFragment="false" FragmentName="Ability_IceMagic_WindChill_Aim_Long"/>
  </ChangeActionFragment>
 </Activities></Action>
</Actions>
<Conditions>
 <And Name="EnduringChill"><IfAbilityActive AbilityName="WindChillEnduringChill"/></And>
</Conditions></ActionList>"#;
        let mut sources = sources();
        sources.player = vec![AnimDatabase::parse(ADB).expect("adb")];
        let list = ActionList::parse(ACTIONS).expect("actions");
        assert_eq!(
            list.actions[0]
                .fragment_cases
                .iter()
                .map(|case| case.fragment.as_str())
                .collect::<Vec<_>>(),
            [AIM_LONG],
            "the action plays the long aim in a case"
        );
        let grid = GridList {
            path: String::new(),
            aliased: Vec::new(),
            weapon_classes: Vec::new(),
        };
        let possible = ["MagicGauntlet", "Ice"].map(str::to_owned);
        let built = list_of(
            (
                &sources,
                &BundleRows::with_weapon_classes(BTreeMap::new()),
                &AbilityRows {
                    cooldowns: HashMap::new(),
                    mana: HashMap::new(),
                    spells: HashMap::new(),
                },
            ),
            &grid,
            (&list, &[]),
            (&possible, &[]),
            &mut Vec::new(),
        );
        let names: BTreeSet<&str> = built
            .fragments
            .iter()
            .map(|fragment| fragment.name.as_str())
            .collect();
        assert_eq!(names, BTreeSet::from([AIM, AIM_LONG]));
    }

    /// Oblivion's area (`VoidGauntlet_NullChamber_AoE`, `Duration` -1, no projectile) lasts as
    /// long as its slice keeps its detection volume on: 6 s (client data, build 25810808:
    /// `voidgauntlet_spell_aoe_nullchamber.dynamicslice` turns `DetectionVolume` off at 6.0 s and
    /// triggers `Destroy` at 7.0 s). Its damage over time and its empower open in that area for
    /// that time.
    #[cfg(feature = "local-data")]
    #[test]
    fn oblivion_lasts_as_long_as_its_slice_keeps_its_area() {
        const OBLIVION: &str = "VoidGauntlet_NullChamber_AoE";
        const DOT: &str = "VoidGauntlet_NullChamber_DoT";
        const EMPOWER: &str = "VoidGauntlet_NullChamber_Empower";
        const LASTING_MS: u64 = 6_000;
        const RADIUS_M: f32 = 5.0;
        let source = crate::source::GameSource::open(&nw_formats::local_data::game_dir())
            .expect("the install");
        let tables = nw_content::ContentBundle::load(&nw_content::layout::repo_layout())
            .expect("the bundle")
            .tables;
        let sources = crate::player_attacks::read_sources(&source, &BundleRows::of(&tables))
            .expect("the sources");
        let mut skipped = Vec::new();
        let oblivion = AbilityRows::of(&tables)
            .spell(OBLIVION, &sources, &mut skipped, true)
            .expect("the spell");
        assert_eq!(oblivion.lasting_ms(), Some(LASTING_MS));
        let inner: Vec<SpellRow> = oblivion.inner_spells().collect();
        let ids: Vec<&str> = inner.iter().map(|spell| spell.id.as_str()).collect();
        assert_eq!(ids, [DOT, EMPOWER]);
        for spell in &inner {
            assert_eq!(spell.lasting_ms(), Some(LASTING_MS), "{}", spell.id);
            assert_eq!(spell.radius_m, Some(RADIUS_M), "{}", spell.id);
        }
        assert!(skipped.is_empty(), "{skipped:?}");
    }

    /// The cage of the install (as `content-tool player-cage` builds it): the attack list
    /// `playeractions_attack.actionlist`, which names no weapon class, gives the void
    /// gauntlet's four basic attack rows (entry `MagicGauntlet+VoidGauntlet`) the shots of its
    /// stance. Before, its rows held no hit and the script runner fired no void gauntlet shot
    /// (probe 2026-12-10: 0 shots for its light and heavy fragments).
    #[cfg(feature = "local-data")]
    #[test]
    fn the_attack_list_of_no_weapon_class_gives_the_void_gauntlet_rows_its_shots() {
        const ATTACK_LIST: &str = "playeractions_attack.actionlist";
        const VOID_GAUNTLET_ENTRY: [&str; 2] = ["MagicGauntlet", "VoidGauntlet"];
        const LIGHT_ROW: &str = "VoidGauntlet_Primary";
        const HEAVY_ROW: &str = "VoidGauntlet_Heavy";
        let source = crate::source::GameSource::open(&nw_formats::local_data::game_dir())
            .expect("the install");
        let layout = nw_content::layout::repo_layout();
        let tables = nw_content::ContentBundle::load(&layout)
            .expect("the bundle")
            .tables;
        let rows = BundleRows::of(&tables);
        let (cage, _) = crate::player_cage::build_cage(
            &crate::player_attacks::read_sources(&source, &rows).expect("the sources"),
            &rows,
            &tables,
            crate::player_cage::read_source_tags(&source).expect("the source tags"),
        );
        let list = cage
            .lists
            .iter()
            .find(|list| list.path.ends_with(ATTACK_LIST))
            .expect("the attack list");
        assert!(list.list.weapon_classes.is_empty(), "no weapon class");
        let shot_of = |fragment: &str| {
            let row = list
                .list
                .fragments
                .iter()
                .find(|row| row.name == fragment && row.tags == VOID_GAUNTLET_ENTRY)
                .unwrap_or_else(|| panic!("{fragment}: a void gauntlet row"));
            let hit = row
                .hit
                .as_ref()
                .unwrap_or_else(|| panic!("{fragment}: a hit"));
            assert!(
                matches!(hit.hit, AttackHit::Projectile { .. }),
                "{fragment}: a shot"
            );
            hit.damage_row.clone()
        };
        assert_eq!(
            [
                "Attack_Primary_Upperbody_C1",
                "Attack_Primary_Upperbody_C2",
                "Attack_Heavy_Upperbody",
                "Attack_Heavy_Upperbody_C2",
            ]
            .map(shot_of),
            [LIGHT_ROW, LIGHT_ROW, HEAVY_ROW, HEAVY_ROW]
        );
    }
}
