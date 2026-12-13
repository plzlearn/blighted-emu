// SPDX-License-Identifier: AGPL-3.0-or-later
//! The quest catalog: every `Objectives` row of the merged content bundle (the one the servers
//! read) with its English title, and on request one quest's card: its texts, rewards, the quests
//! before and after it (by achievement), and its task tree from `ObjectiveTasks`.

use std::collections::{BTreeMap, HashMap, HashSet};

use nw_content::Tables;
use nw_content::bundle::english;
use nw_content::generated::{ObjectiveTasks, Objectives};
use serde::Serialize;
use serde_json::{Map, Value, json};

/// Most hits one search returns.
pub const MAX_HITS: usize = 200;
/// How deep a task tree may go (retail trees are a few levels deep).
const MAX_DEPTH: usize = 32;

/// One quest in a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QuestSummary {
    /// `ObjectiveID`.
    pub id: String,
    /// English title; the title key when it has no English text; the id when it has no title.
    pub title: String,
    /// `Type` (`Mission`, `Journey`, ...).
    #[serde(rename = "type")]
    pub kind: String,
    /// `RequiredLevel`.
    pub required_level: Option<i64>,
    /// `DifficultyLevel`.
    pub difficulty_level: Option<i64>,
    /// `Repeatable`.
    pub repeatable: bool,
    /// `QuestArcTag`.
    pub arc: Option<String>,
}

/// What a search asks for.
#[derive(Debug, Clone, Default)]
pub struct QuestQuery {
    /// Part of the title or the id, any case.
    pub text: String,
    /// Only this type.
    pub kind: Option<String>,
    /// Only quests whose required level is at least this.
    pub min_level: Option<i64>,
    /// Only quests whose required level is at most this.
    pub max_level: Option<i64>,
    /// Hits to skip.
    pub offset: usize,
    /// Most hits.
    pub limit: usize,
}

/// One task of a tree.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskNode {
    /// The task id as the parent names it.
    pub id: String,
    /// `Type`; `None` when there is no such task record.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    /// English text of the task (`TP_DescriptionTag`), if any.
    pub text: Option<String>,
    /// What it asks for, as short "name: value" facts (target count, item, enemy, place).
    pub facts: Vec<(String, String)>,
    /// True when the task is already in the tree above (walked once).
    pub repeat: bool,
    /// The sub-tasks in order.
    pub children: Vec<TaskNode>,
}

/// Every quest of a content bundle.
#[derive(Debug, Default)]
pub struct QuestCatalog {
    quests: Vec<QuestSummary>,
    rows: HashMap<String, Objectives>,
    tasks: HashMap<String, ObjectiveTasks>,
    /// Lower-case achievement id -> the quests that set it.
    by_achievement: HashMap<String, Vec<String>>,
    /// Lower-case achievement id -> the quests that need it.
    needing: HashMap<String, Vec<String>>,
    /// Item id -> English item name.
    item_names: HashMap<String, String>,
    /// NPC id -> English name.
    npc_names: HashMap<String, String>,
    text: BTreeMap<String, String>,
}

fn non_empty(value: Option<&String>) -> Option<&str> {
    value.map(String::as_str).filter(|value| !value.is_empty())
}

impl QuestCatalog {
    /// The catalog of `tables`, with English text from `text`.
    pub fn new(tables: &Tables, text: &BTreeMap<String, String>) -> Self {
        let mut catalog = Self {
            text: text.clone(),
            ..Self::default()
        };
        for row in tables
            .master_item_definitions
            .iter()
            .flat_map(|table| &table.rows)
        {
            if let Some(name) =
                non_empty(row.name.as_ref()).and_then(|key| english(text, key).map(str::to_owned))
            {
                catalog.item_names.insert(row.item_id.clone(), name);
            }
        }
        for row in tables.npc_data.iter().flat_map(|table| &table.rows) {
            let name = english(text, &row.generic_name)
                .map(str::to_owned)
                .unwrap_or_else(|| row.generic_name.clone());
            catalog.npc_names.insert(row.npc_id.clone(), name);
        }
        for row in tables.objective_tasks.iter().flat_map(|table| &table.rows) {
            catalog
                .tasks
                .insert(row.task_id.to_lowercase(), row.clone());
        }
        for row in tables.objectives.iter().flat_map(|table| &table.rows) {
            if catalog.rows.contains_key(&row.objective_id) {
                continue;
            }
            let title = non_empty(row.title.as_ref())
                .map(|key| {
                    english(text, key)
                        .map(str::to_owned)
                        .unwrap_or_else(|| key.to_owned())
                })
                .unwrap_or_else(|| row.objective_id.clone());
            if let Some(achievement) = non_empty(row.achievement_id.as_ref()) {
                catalog
                    .by_achievement
                    .entry(achievement.to_lowercase())
                    .or_default()
                    .push(row.objective_id.clone());
            }
            if let Some(needed) = non_empty(row.required_achievement_id.as_ref()) {
                catalog
                    .needing
                    .entry(needed.to_lowercase())
                    .or_default()
                    .push(row.objective_id.clone());
            }
            catalog.quests.push(QuestSummary {
                id: row.objective_id.clone(),
                title,
                kind: row.r#type.clone(),
                required_level: row.required_level,
                difficulty_level: row.difficulty_level,
                repeatable: row.repeatable.unwrap_or(false),
                arc: non_empty(row.quest_arc_tag.as_ref()).map(str::to_owned),
            });
            catalog.rows.insert(row.objective_id.clone(), row.clone());
        }
        catalog.quests.sort_by(|a, b| {
            a.title
                .to_lowercase()
                .cmp(&b.title.to_lowercase())
                .then(a.id.cmp(&b.id))
        });
        catalog
    }

    /// Quests in the catalog.
    pub fn len(&self) -> usize {
        self.quests.len()
    }

    /// True with no quest.
    pub fn is_empty(&self) -> bool {
        self.quests.is_empty()
    }

    /// The types and how many quests have each.
    pub fn types(&self) -> BTreeMap<&str, usize> {
        let mut types = BTreeMap::new();
        for quest in &self.quests {
            *types.entry(quest.kind.as_str()).or_insert(0) += 1;
        }
        types
    }

    /// The quests `query` asks for (at most [`MAX_HITS`]) and how many match in all.
    pub fn search(&self, query: &QuestQuery) -> (Vec<&QuestSummary>, usize) {
        let text = query.text.trim().to_lowercase();
        let level = |quest: &QuestSummary| quest.required_level.unwrap_or(0);
        let matching: Vec<&QuestSummary> = self
            .quests
            .iter()
            .filter(|quest| {
                text.is_empty()
                    || quest.title.to_lowercase().contains(&text)
                    || quest.id.to_lowercase().contains(&text)
            })
            .filter(|quest| query.kind.as_ref().is_none_or(|kind| *kind == quest.kind))
            .filter(|quest| query.min_level.is_none_or(|min| level(quest) >= min))
            .filter(|quest| query.max_level.is_none_or(|max| level(quest) <= max))
            .collect();
        let total = matching.len();
        let hits = matching
            .into_iter()
            .skip(query.offset)
            .take(query.limit.min(MAX_HITS))
            .collect();
        (hits, total)
    }

    /// The summary of quest `id`.
    pub fn summary(&self, id: &str) -> Option<&QuestSummary> {
        self.quests.iter().find(|quest| quest.id == id)
    }

    fn english(&self, key: Option<&String>) -> Option<String> {
        non_empty(key).and_then(|key| english(&self.text, key).map(str::to_owned))
    }

    fn links(&self, ids: Option<&Vec<String>>, except: &str) -> Vec<&QuestSummary> {
        ids.into_iter()
            .flatten()
            .filter(|id| id.as_str() != except)
            .filter_map(|id| self.summary(id))
            .collect()
    }

    /// The card of quest `id`: summary, texts, rewards, the quests before and after it, its
    /// task tree and every field it sets.
    pub fn card(&self, id: &str) -> Option<Value> {
        let row = self.rows.get(id)?;
        let summary = self.summary(id)?;
        let before = non_empty(row.required_achievement_id.as_ref())
            .map(|needed| self.links(self.by_achievement.get(&needed.to_lowercase()), id))
            .unwrap_or_default();
        let after = non_empty(row.achievement_id.as_ref())
            .map(|done| self.links(self.needing.get(&done.to_lowercase()), id))
            .unwrap_or_default();
        let item_reward = non_empty(row.item_reward_name.as_ref()).map(|item| {
            json!({
                "id": item,
                "name": self.item_names.get(item),
                "quantity": row.item_reward_qty.unwrap_or(1),
            })
        });
        let npc = non_empty(row.npc_destination_id.as_ref())
            .map(|npc| json!({ "id": npc, "name": self.npc_names.get(npc) }));
        let texts: Map<String, Value> = [
            ("description", &row.description),
            ("proposal", &row.objective_proposal_response),
            ("player_prompt", &row.player_prompt),
            ("acceptance", &row.objective_acceptance_response),
            ("in_progress", &row.in_progress_response),
            ("completion", &row.objective_completion_response),
        ]
        .into_iter()
        .filter_map(|(name, key)| {
            self.english(key.as_ref())
                .map(|text| (name.to_owned(), Value::String(text)))
        })
        .collect();
        let fields = match serde_json::to_value(row) {
            Ok(Value::Object(map)) => map
                .into_iter()
                .filter(|(_, value)| !value.is_null() && *value != Value::String(String::new()))
                .collect::<Map<String, Value>>(),
            _ => Map::new(),
        };
        Some(json!({
            "quest": summary,
            "texts": texts,
            "achievement": non_empty(row.achievement_id.as_ref()),
            "required_achievement": non_empty(row.required_achievement_id.as_ref()),
            "item_reward": item_reward,
            "reward": non_empty(row.objective_reward.as_ref()),
            "npc": npc,
            "before": before,
            "after": after,
            "tasks": self.tree(&row.task),
            "fields": fields,
        }))
    }

    /// The task tree under task `root`.
    pub fn tree(&self, root: &str) -> TaskNode {
        self.node(root, 0, &mut HashSet::new())
    }

    fn node(&self, id: &str, depth: usize, shown: &mut HashSet<String>) -> TaskNode {
        let key = id.to_lowercase();
        let task = self.tasks.get(&key);
        let kind = task.map(|task| task.r#type.clone());
        let text = task.and_then(|task| self.english(task.tp_description_tag.as_ref()));
        let facts = task.map(|task| self.facts(task)).unwrap_or_default();
        if !shown.insert(key) {
            return TaskNode {
                id: id.to_owned(),
                kind,
                text,
                facts,
                repeat: true,
                children: Vec::new(),
            };
        }
        let children = match task {
            Some(task) if depth < MAX_DEPTH => task
                .sub_task
                .values()
                .map(|child| self.node(child, depth + 1, shown))
                .collect(),
            _ => Vec::new(),
        };
        TaskNode {
            id: id.to_owned(),
            kind,
            text,
            facts,
            repeat: false,
            children,
        }
    }

    fn facts(&self, task: &ObjectiveTasks) -> Vec<(String, String)> {
        let mut facts = Vec::new();
        if let Some(count) = task.target_qty.filter(|count| *count > 0) {
            facts.push(("count".to_owned(), count.to_string()));
        }
        if let Some(item) = non_empty(task.item_name.as_ref()) {
            let name = self
                .item_names
                .get(item)
                .map_or_else(|| item.to_owned(), |name| format!("{name} ({item})"));
            facts.push(("item".to_owned(), name));
        }
        let plain = [
            ("enemy", &task.kill_enemy_type),
            ("place", &task.poi_tag),
            ("territory", &task.territory_id),
            ("interact", &task.interact_tag),
            ("loot", &task.loot_tag),
            ("recipe", &task.crafting_recipe_id),
            ("target", &task.tp_target_tag),
        ];
        for (name, value) in plain {
            if let Some(value) = non_empty(value.as_ref()) {
                facts.push((name.to_owned(), value.to_owned()));
            }
        }
        facts
    }
}

#[cfg(test)]
mod tests {
    use nw_content::table::Table;

    use super::*;

    fn table<T>(rows: Vec<T>) -> Table<T> {
        Table {
            source_path: String::new(),
            unique_id: String::new(),
            rows,
        }
    }

    fn catalog() -> QuestCatalog {
        let objective =
            |id: &str, title: &str, done: &str, needs: Option<&str>, level: i64| -> Objectives {
                serde_json::from_value(json!({
                    "objective_id": id,
                    "title": title,
                    "type": "Mission",
                    "task": format!("{id}_root"),
                    "achievement_id": done,
                    "required_achievement_id": needs,
                    "required_level": level,
                    "item_reward_name": "Sword_T2",
                    "item_reward_qty": 2,
                }))
                .expect("objective")
            };
        let task = |id: &str, kind: &str, children: &[&str], qty: Option<i64>| -> ObjectiveTasks {
            let sub_task: BTreeMap<String, &str> = children
                .iter()
                .enumerate()
                .map(|(index, child)| ((index + 1).to_string(), *child))
                .collect();
            serde_json::from_value(json!({
                "task_id": id,
                "type": kind,
                "sub_task": sub_task,
                "target_qty": qty,
                "kill_enemy_type": if kind == "Kill" { Some("Wolf") } else { None },
                "tp_description_tag": "@kill_wolves",
            }))
            .expect("task")
        };
        let mut tables = Tables::default();
        tables.objectives.push(table(vec![
            objective("Q1", "@q1_title", "Q1_Done", None, 5),
            objective("Q2", "Second", "Q2_Done", Some("q1_done"), 10),
        ]));
        tables.objective_tasks.push(table(vec![
            task("Q1_root", "Sequence", &["Q1_kill", "Q1_kill"], None),
            task("Q1_kill", "Kill", &[], Some(5)),
        ]));
        tables.master_item_definitions.push(table(vec![
            serde_json::from_value(json!({ "item_id": "Sword_T2", "name": "@sword" }))
                .expect("item"),
        ]));
        let text = BTreeMap::from([
            ("q1_title".to_owned(), "First Steps".to_owned()),
            ("sword".to_owned(), "Iron Sword".to_owned()),
            ("kill_wolves".to_owned(), "Kill wolves".to_owned()),
        ]);
        QuestCatalog::new(&tables, &text)
    }

    #[test]
    fn quests_are_found_by_title_type_and_level() {
        let catalog = catalog();
        assert_eq!(catalog.len(), 2);
        let query = |text: &str, min: Option<i64>| QuestQuery {
            text: text.to_owned(),
            min_level: min,
            limit: 50,
            ..QuestQuery::default()
        };
        assert_eq!(catalog.search(&query("first", None)).0[0].id, "Q1");
        assert_eq!(catalog.search(&query("", Some(6))).1, 1);
        assert_eq!(catalog.types().get("Mission"), Some(&2));
    }

    #[test]
    fn a_card_links_the_chain_and_walks_the_tasks_once() {
        let catalog = catalog();
        let card = catalog.card("Q1").expect("card");
        assert_eq!(card["after"][0]["id"], "Q2");
        assert_eq!(card["item_reward"]["name"], "Iron Sword");
        assert_eq!(card["item_reward"]["quantity"], 2);
        let tasks = &card["tasks"];
        assert_eq!(tasks["children"][0]["text"], "Kill wolves");
        assert_eq!(tasks["children"][0]["facts"][0], json!(["count", "5"]));
        assert_eq!(tasks["children"][1]["repeat"], true);
        let second = catalog.card("Q2").expect("card");
        assert_eq!(second["before"][0]["id"], "Q1");
        assert!(catalog.card("nope").is_none());
    }
}
