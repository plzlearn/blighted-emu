// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Items page (server panel plan, feature 4): the item catalog of the merged content bundle
//! with icons from `content-tool item-icons`, and the item builder. The builder writes design
//! files (`<design_dir>/items/<id>.toml`, kind `item`, `crates/nw-design`), the same files the
//! admin site's studio writes; Apply merges them into the files the servers read (`just design`),
//! after which the world needs a restart to load them.

pub mod api;
pub mod catalog;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use nw_content::ContentBundle;
use nw_content::client_build::load_client_build;
use nw_content::layout::{ContentLayout, content_dir};
use nw_design::{
    DesignError, DesignFile, DesignMode, DesignPaths, DesignReport, Expected, Kind, check_delete,
    check_put, delete_file, is_expected, load_dir, run_design, write_file,
};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;

use crate::config::ItemsConfig;
use crate::items::catalog::Catalog;
use crate::quests::catalog::QuestCatalog;

/// The schema number of the design files.
const DESIGN_SCHEMA: i64 = 1;
/// Longest item id.
const LONGEST_ID: usize = 80;

/// The catalog, once read.
#[derive(Debug, Clone, Default)]
pub enum CatalogState {
    /// Being read.
    #[default]
    Loading,
    /// Read.
    Ready(Arc<Catalog>),
    /// Could not be read.
    Failed(String),
}

/// The Items page's state, shared by the routes.
#[derive(Debug, Clone)]
pub struct Items {
    catalog: Arc<RwLock<CatalogState>>,
    /// The quest catalog, read from the same bundle as the items.
    quests: Arc<RwLock<Option<Arc<QuestCatalog>>>>,
    paths: Arc<DesignPaths>,
    /// One Apply at a time.
    apply: Arc<AsyncMutex<()>>,
}

/// Why a builder change is refused.
#[derive(Debug, PartialEq)]
pub enum DesignRefusal {
    /// A value is not allowed.
    Bad(String),
    /// The file changed since the page read it (or exists for a new one).
    Stale,
    /// The design check finds problems.
    Problems(Vec<DesignError>),
    /// The file cannot be read or written.
    Io(String),
}

/// One item design file as the page lists it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ItemDesign {
    /// The item id.
    pub id: String,
    /// `add`, `override` or `disable`.
    pub action: String,
    /// The item an `add` starts from.
    pub base: Option<String>,
    /// The fields it sets.
    pub fields: Value,
    /// The file text's version; a save sends it back.
    pub version: String,
    /// The file, relative to the design folder.
    pub path: String,
}

impl ItemDesign {
    fn of(file: &DesignFile) -> Self {
        Self {
            id: file.id.clone(),
            action: format!("{:?}", file.action).to_lowercase(),
            base: file.base.clone(),
            fields: serde_json::to_value(&file.fields).unwrap_or_default(),
            version: file.version.clone(),
            path: file.path.to_string_lossy().replace('\\', "/"),
        }
    }
}

impl Items {
    /// Opens the content folder of `config`'s build and starts reading the catalog.
    ///
    /// # Errors
    ///
    /// When the build config or the content folder cannot be read.
    pub fn start(config: &ItemsConfig) -> Result<Self, String> {
        let build =
            load_client_build(&config.client_build_config).map_err(|error| error.to_string())?;
        let layout =
            ContentLayout::open(content_dir(), &build).map_err(|error| error.to_string())?;
        let items = Self {
            catalog: Arc::default(),
            quests: Arc::default(),
            paths: Arc::new(DesignPaths {
                design_dir: config.design_dir.clone(),
                layout,
            }),
            apply: Arc::default(),
        };
        items.reload();
        Ok(items)
    }

    /// Items over a ready `catalog` and `design_dir` (tests).
    pub fn with_catalog(catalog: Catalog, design_dir: PathBuf, layout: ContentLayout) -> Self {
        Self {
            catalog: Arc::new(RwLock::new(CatalogState::Ready(Arc::new(catalog)))),
            quests: Arc::default(),
            paths: Arc::new(DesignPaths { design_dir, layout }),
            apply: Arc::default(),
        }
    }

    /// Reads the catalog again from the merged bundle, off the async threads; the old one stays
    /// until the new one is read.
    pub fn reload(&self) {
        let slot = self.catalog.clone();
        let quest_slot = self.quests.clone();
        let layout = self.paths.layout.clone();
        tokio::task::spawn_blocking(move || {
            let read = read_catalog(&layout);
            if let Err(error) = &read {
                tracing::warn!(%error, "item catalog not read");
            }
            let mut state = slot.write().unwrap_or_else(|poison| poison.into_inner());
            *state = match (read, &*state) {
                (Ok((catalog, quests)), _) => {
                    *quest_slot
                        .write()
                        .unwrap_or_else(|poison| poison.into_inner()) = Some(Arc::new(quests));
                    CatalogState::Ready(Arc::new(catalog))
                }
                (Err(_), CatalogState::Ready(old)) => CatalogState::Ready(old.clone()),
                (Err(error), _) => CatalogState::Failed(error),
            };
        });
    }

    /// The catalog's state.
    pub fn catalog(&self) -> CatalogState {
        self.catalog
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// The quest catalog, once read; [`Items::catalog`] says why not.
    pub fn quests(&self) -> Option<Arc<QuestCatalog>> {
        self.quests
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// The same items with quest catalog `quests` (tests).
    #[must_use]
    pub fn with_quests(self, quests: QuestCatalog) -> Self {
        *self
            .quests
            .write()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(Arc::new(quests));
        self
    }

    /// The icons folder.
    pub fn icons_dir(&self) -> PathBuf {
        self.paths.layout.icons_dir()
    }

    /// The item design files.
    pub fn designs(&self) -> Vec<ItemDesign> {
        let (set, _) = load_dir(&self.paths.design_dir);
        set.files
            .iter()
            .filter(|file| file.kind == Kind::Item)
            .map(ItemDesign::of)
            .collect()
    }

    /// The design file of item `id`, if any.
    pub fn design(&self, id: &str) -> Option<ItemDesign> {
        self.designs().into_iter().find(|design| design.id == id)
    }

    /// Writes the design file of item `id`: `action` (`add` or `override`), `base` for an add,
    /// `fields` to set. `version` is the version the page read, `None` for a new file.
    ///
    /// # Errors
    ///
    /// [`DesignRefusal`] for a bad value, a stale page, a design problem or a write failure.
    pub fn save(
        &self,
        id: &str,
        action: &str,
        base: Option<&str>,
        fields: &serde_json::Map<String, Value>,
        version: Option<&str>,
    ) -> Result<ItemDesign, DesignRefusal> {
        let text = design_text(id, action, base, fields).map_err(DesignRefusal::Bad)?;
        let relative = design_file(id);
        let dir = &self.paths.design_dir;
        let expected = version.map_or(Expected::Nothing, |version| {
            Expected::Version(version.to_owned())
        });
        if !is_expected(dir, &relative, &expected)
            .map_err(|error| DesignRefusal::Io(error.to_string()))?
        {
            return Err(DesignRefusal::Stale);
        }
        let problems = check_put(dir, &relative, &text);
        if !problems.is_empty() {
            return Err(DesignRefusal::Problems(problems));
        }
        write_file(dir, &relative, &text).map_err(|error| DesignRefusal::Io(error.to_string()))?;
        self.design(id)
            .ok_or_else(|| DesignRefusal::Io("the written file does not read back".to_owned()))
    }

    /// Removes the design file of item `id` read at `version`.
    ///
    /// # Errors
    ///
    /// [`DesignRefusal`] for a stale page, a problem the removal adds, or a failure.
    pub fn remove(&self, id: &str, version: &str) -> Result<(), DesignRefusal> {
        check_id(id).map_err(DesignRefusal::Bad)?;
        let relative = design_file(id);
        let dir = &self.paths.design_dir;
        let expected = Expected::Version(version.to_owned());
        if !is_expected(dir, &relative, &expected)
            .map_err(|error| DesignRefusal::Io(error.to_string()))?
        {
            return Err(DesignRefusal::Stale);
        }
        let problems = check_delete(dir, &relative);
        if !problems.is_empty() {
            return Err(DesignRefusal::Problems(problems));
        }
        delete_file(dir, &relative).map_err(|error| DesignRefusal::Io(error.to_string()))
    }

    /// Merges every design file into the files the servers read (when there is no problem),
    /// for panel user `by`, and reads the catalog again; `None` while another Apply runs.
    ///
    /// # Errors
    ///
    /// The reason when a retail or merged file cannot be read or written.
    pub async fn apply(&self, by: &str) -> Option<Result<DesignReport, String>> {
        let _running = self.apply.try_lock().ok()?;
        let paths = self.paths.clone();
        let made_by = format!("np-panel ({by})");
        let report = tokio::task::spawn_blocking(move || {
            run_design(&paths, DesignMode::Write, &made_by).map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())
        .and_then(|report| report);
        if report.as_ref().is_ok_and(|report| report.written) {
            self.reload();
        }
        Some(report)
    }
}

fn read_catalog(layout: &ContentLayout) -> Result<(Catalog, QuestCatalog), String> {
    let bundle = ContentBundle::load(layout).map_err(|error| error.to_string())?;
    let items = Catalog::new(&bundle.tables, &bundle.text, icon_keys(&layout.icons_dir()));
    Ok((items, QuestCatalog::new(&bundle.tables, &bundle.text)))
}

/// The icon keys of the PNG files in `dir`; none when it does not exist.
pub fn icon_keys(dir: &Path) -> HashSet<String> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    entry
                        .file_name()
                        .to_str()
                        .and_then(|name| name.strip_suffix(".png"))
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The design file of item `id`, relative to the design folder.
pub fn design_file(id: &str) -> PathBuf {
    Path::new(Kind::Item.folder()).join(format!("{id}.toml"))
}

/// Refuses an id that is empty, too long or has other than ASCII letters, digits and `_`.
///
/// # Errors
///
/// The reason.
pub fn check_id(id: &str) -> Result<(), String> {
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    if id.is_empty() || id.len() > LONGEST_ID || !id.bytes().all(allowed) {
        return Err(format!(
            "an item id is 1 to {LONGEST_ID} letters, digits and _"
        ));
    }
    Ok(())
}

/// The text of an item design file.
///
/// # Errors
///
/// The reason for a bad id, action, base or field value.
pub fn design_text(
    id: &str,
    action: &str,
    base: Option<&str>,
    fields: &serde_json::Map<String, Value>,
) -> Result<String, String> {
    check_id(id)?;
    let mut table = toml::Table::new();
    table.insert("schema".to_owned(), toml::Value::Integer(DESIGN_SCHEMA));
    table.insert(
        "kind".to_owned(),
        toml::Value::String(Kind::Item.name().to_owned()),
    );
    match (action, base) {
        ("add", Some(base)) => {
            check_id(base).map_err(|_| "the base is not an item id".to_owned())?;
            table.insert("action".to_owned(), toml::Value::String("add".to_owned()));
            table.insert("id".to_owned(), toml::Value::String(id.to_owned()));
            table.insert("base".to_owned(), toml::Value::String(base.to_owned()));
        }
        ("add", None) => return Err("a new item starts from a base item".to_owned()),
        ("override", None) => {
            table.insert(
                "action".to_owned(),
                toml::Value::String("override".to_owned()),
            );
            table.insert("id".to_owned(), toml::Value::String(id.to_owned()));
        }
        ("override", Some(_)) => return Err("only a new item takes a base".to_owned()),
        _ => return Err("the action is add or override".to_owned()),
    }
    for (name, value) in fields {
        let value = match value {
            Value::String(text) => toml::Value::String(text.clone()),
            Value::Bool(flag) => toml::Value::Boolean(*flag),
            Value::Number(number) => match (number.as_i64(), number.as_f64()) {
                (Some(integer), _) => toml::Value::Integer(integer),
                (None, Some(float)) => toml::Value::Float(float),
                _ => return Err(format!("{name}: not a number the file can hold")),
            },
            _ => return Err(format!("{name}: only text, numbers and true/false")),
        };
        table.insert(name.clone(), value);
    }
    toml::to_string(&table).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_design_text_has_the_header_and_the_fields() {
        let fields = serde_json::json!({ "tier": 5, "name": "@my_sword", "weight": 1.5 });
        let text = design_text(
            "MySword",
            "add",
            Some("1hSword_IronT2"),
            fields.as_object().expect("object"),
        )
        .expect("text");
        let parsed: toml::Table = text.parse().expect("toml");
        assert_eq!(parsed["kind"].as_str(), Some("item"));
        assert_eq!(parsed["base"].as_str(), Some("1hSword_IronT2"));
        assert_eq!(parsed["tier"].as_integer(), Some(5));
        assert_eq!(parsed["weight"].as_float(), Some(1.5));
        let empty = serde_json::Map::new();
        assert!(design_text("bad id", "override", None, &empty).is_err());
        assert!(design_text("x", "add", None, &empty).is_err());
        assert!(design_text("x", "override", Some("y"), &empty).is_err());
        assert!(design_text("x", "disable", None, &empty).is_err());
        let list = serde_json::json!({ "tier": [1] });
        assert!(design_text("x", "override", None, list.as_object().expect("object")).is_err());
    }

    #[test]
    fn the_file_lies_in_the_item_folder() {
        assert_eq!(design_file("A_1"), Path::new("items").join("A_1.toml"));
    }
}
