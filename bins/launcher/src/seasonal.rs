// SPDX-License-Identifier: GPL-3.0-or-later
//! Seasonal content (Winter Convergence): the event's client pak, built on this PC from the
//! player's own files with the server's signed recipe (`nw_client_patch::seasonal`).
//!
//! Before each game start ([`before_start`]) the launcher asks the server which events run. For
//! an open event it makes sure the event's pak is built for the recipe and the catalog in force
//! (rebuilding it takes seconds once the cache is filled) and in place; for a closed one it puts
//! the pak aside (`<pak>.off`). The pak needs files of the older client build that last shipped
//! the event: [`get_files`] has the player's own Steam download that build (`download_depot`,
//! about 80 GB, no login asked of the launcher), copies what the recipe needs into the cache
//! next to the game (about 300 MB) and builds the pak. The download can be removed after
//! ([`remove_download`]). Nothing here ever downloads a game file from our server.
//!
//! The files live under `<game install>/projectnp-seasonal/<ScheduleId>/`: the recipe, the
//! cache and what was built.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use nw_client_patch::PUBLIC_KEY_LEN;
use nw_client_patch::seasonal::{
    OFF_SUFFIX, Recipe, base_catalog, build, cache_ready, fill_cache, open_recipe, source_complete,
};
use nw_protocol::launcher_api::SeasonalEventState;
use serde::{Deserialize, Serialize};

use crate::api::LauncherApi;
use crate::client_patch::signing_key;
use crate::settings::SETTINGS_DIR;
use crate::steam_pieces::{self, Progress, QrView};

/// Time limit of the events call.
const STATE_TIMEOUT: Duration = Duration::from_secs(8);
/// Time limit of a recipe download.
const RECIPE_TIMEOUT: Duration = Duration::from_secs(60);
/// The folder of the seasonal files, in the game install.
pub const SEASONAL_DIR: &str = "projectnp-seasonal";
const RECIPE_FILE: &str = "recipe.json";
const CACHE_DIR: &str = "cache";
/// The seasonal folder in the launcher's data folder.
const DATA_DIR: &str = "seasonal";
const BUILT_FILE: &str = "built.json";
const SOURCE_FILE: &str = "download.json";
/// Where the Steam helper puts the parts of the older build it downloads.
const PIECES_DIR: &str = "pieces";
const ASSETS_DIR: &str = "assets";
/// Where the older build goes when Steam's own content folder does not exist yet: a folder in
/// the game's library, joined to Steam's content folder, so the download lands on the drive that
/// already holds the game.
const DOWNLOAD_DIR: &str = "projectnp-old-build";
/// Time between two looks at the download.
const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Time between two progress lines sent to the page.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// A download that has not grown for this long gets a hint.
const STALL_HINT_AFTER: Duration = Duration::from_secs(120);
/// Paks of the same event that players put in by hand before the launcher built them.
const HAND_MADE_PAKS: [(&str, &str); 1] = [("EventWinter", "zz-projectnp-wintertest.pak")];

/// What one event's pak needs, as the page shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum EventState {
    /// The event is off; its pak is put aside.
    Off,
    /// The pak is built and in place.
    Ready,
    /// The event runs, but the older build's files are not here: [`get_files`].
    NeedsFiles,
    /// The launcher looks for the older build.
    Checking,
    /// The player logs in to Steam: [`EventView::qr`] is the code to scan.
    LoggingIn,
    /// Steam downloads the older build.
    Downloading,
    /// The launcher copies the older build's files into its cache.
    Copying,
    /// The launcher builds the pak.
    Building,
    /// Something failed; the detail says what.
    Failed,
}

/// One event on the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventView {
    /// The schedule id.
    pub schedule: String,
    /// The event's name.
    pub title: String,
    /// Whether it runs now.
    pub open: bool,
    /// Its state.
    pub state: EventState,
    /// One line for the player.
    pub detail: String,
    /// Progress: done of total (bytes while downloading, files while copying or building).
    pub done: u64,
    /// The whole of [`Self::done`].
    pub total: u64,
    /// The size of the older build's download.
    pub download_bytes: u64,
    /// Whether the older build's download is still on disk and no longer needed.
    pub can_remove_download: bool,
    /// The code the player scans with the Steam mobile app, while logging in.
    pub qr: Option<QrView>,
    /// Whether the launcher can download only the parts the event needs (the Steam helper is
    /// here and the recipe lists the ranges).
    pub pieces: bool,
    /// About how much that download is.
    pub pieces_bytes: u64,
}

/// Every event the launcher knows about, and the player's choice to play without them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeasonalView {
    /// The events with a client pak, by schedule id.
    pub events: Vec<EventView>,
    /// Whether a download or build runs.
    pub working: bool,
    /// The player chose to play without the event's files this launch.
    pub skipped: bool,
}

#[derive(Default)]
struct Inner {
    events: BTreeMap<String, EventView>,
    working: bool,
    skipped: bool,
}

static INNER: Mutex<Inner> = Mutex::new(Inner {
    events: BTreeMap::new(),
    working: false,
    skipped: false,
});
/// One build or pak move at a time (the game start and a download may both get there).
static BUILD: Mutex<()> = Mutex::new(());
/// Set to stop a running download watch.
static STOP: AtomicBool = AtomicBool::new(false);

fn inner() -> MutexGuard<'static, Inner> {
    INNER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The view now.
pub fn view() -> SeasonalView {
    let inner = inner();
    SeasonalView {
        events: inner.events.values().cloned().collect(),
        working: inner.working,
        skipped: inner.skipped,
    }
}

/// Plays without the events' files this launch (or not): their paks stay aside.
pub fn set_skipped(skipped: bool) {
    inner().skipped = skipped;
}

fn set_event(view: EventView) {
    inner().events.insert(view.schedule.clone(), view);
}

fn update_event(schedule: &str, change: impl FnOnce(&mut EventView)) {
    if let Some(view) = inner().events.get_mut(schedule) {
        change(view);
    }
}

/// The event's name for the page.
fn title_of(schedule: &str) -> String {
    match schedule {
        "EventWinter" => "Winter Convergence".to_owned(),
        other => other.to_owned(),
    }
}

/// `<install>` of the game executable `<install>/Bin64/<exe>`, when it has `assets`.
pub fn install_root(game_exe: &Path) -> Option<PathBuf> {
    let root = game_exe.parent()?.parent()?;
    root.join(ASSETS_DIR).is_dir().then(|| root.to_path_buf())
}

/// An event's own folders: in the game folder, what belongs to that install (the recipe, what
/// was built, where Steam's download went); in the launcher's data folder, the cache of the
/// older build's files and the helper's download parts, so that they outlive a reinstall of the
/// game, and the event keeps working once Steam no longer serves the older build.
#[derive(Debug, Clone)]
struct EventFiles {
    dir: PathBuf,
    data: PathBuf,
}

/// The launcher's data folder for seasonal content: `%LOCALAPPDATA%\projectnp-launcher\seasonal`
/// on Windows, `$XDG_DATA_HOME` (or `~/.local/share`)`/projectnp-launcher/seasonal` elsewhere.
fn data_root() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })
    }?;
    Some(base.join(SETTINGS_DIR).join(DATA_DIR))
}

impl EventFiles {
    fn new(root: &Path, schedule: &str) -> Self {
        let dir = root.join(SEASONAL_DIR).join(schedule);
        let data = data_root().map_or_else(|| dir.clone(), |data| data.join(schedule));
        Self { dir, data }
    }
    fn recipe(&self) -> PathBuf {
        self.dir.join(RECIPE_FILE)
    }
    fn cache(&self) -> PathBuf {
        self.data.join(CACHE_DIR)
    }
    fn built(&self) -> PathBuf {
        self.dir.join(BUILT_FILE)
    }
    fn pieces(&self) -> PathBuf {
        self.data.join(PIECES_DIR)
    }
    fn source(&self) -> PathBuf {
        self.dir.join(SOURCE_FILE)
    }

    /// Moves a cache that an earlier launcher kept in the game folder to the data folder, unless
    /// the data folder has one already. A failure leaves the old cache where it is.
    fn move_old_cache(&self) {
        let old = self.dir.join(CACHE_DIR);
        let new = self.cache();
        if old == new || !old.is_dir() || new.exists() {
            return;
        }
        if let Some(parent) = new.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if fs::rename(&old, &new).is_ok() {
            return;
        }
        // Another drive: copy, then remove the old one only once the copy is whole.
        let partial = new.with_extension("moving");
        let _ = fs::remove_dir_all(&partial);
        if copy_folder(&old, &partial).is_ok() && fs::rename(&partial, &new).is_ok() {
            let _ = fs::remove_dir_all(&old);
        } else {
            let _ = fs::remove_dir_all(&partial);
        }
    }
}

fn copy_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for item in fs::read_dir(from)? {
        let item = item?;
        let target = to.join(item.file_name());
        if item.file_type()?.is_dir() {
            copy_folder(&item.path(), &target)?;
        } else {
            fs::copy(item.path(), &target)?;
        }
    }
    Ok(())
}

/// What was built last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Built {
    recipe_sha256: String,
    base_catalog_sha256: String,
    pak: String,
    bytes: u64,
}

/// Where the older build was downloaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Download {
    depot_dir: PathBuf,
}

fn read_json<T: for<'a> Deserialize<'a>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    fs::write(path, bytes).map_err(|error| format!("{}: {error}", path.display()))
}

/// The event's recipe: the saved one when it is the one the server names, else a fresh copy,
/// checked against `key`. Returns the recipe and the SHA-256 of its file.
fn recipe_for(
    api: &LauncherApi,
    files: &EventFiles,
    event: &SeasonalEventState,
    key: &[u8; PUBLIC_KEY_LEN],
) -> Result<(Recipe, String), String> {
    let wanted = event
        .recipe
        .as_ref()
        .map(|info| info.sha256.as_str())
        .unwrap_or_default();
    let saved = fs::read(files.recipe()).ok();
    let bytes = match saved {
        Some(bytes) if nw_client_patch::sha256_hex(&bytes) == wanted => bytes,
        _ => {
            let bytes = api
                .seasonal_recipe(&event.schedule, RECIPE_TIMEOUT)
                .map_err(|error| format!("the recipe did not arrive: {error}"))?
                .ok_or_else(|| "the server has no recipe for it".to_owned())?;
            // Checked before it is kept.
            open_recipe(&bytes, key).map_err(|error| error.to_string())?;
            fs::create_dir_all(&files.dir)
                .map_err(|error| format!("{}: {error}", files.dir.display()))?;
            fs::write(files.recipe(), &bytes)
                .map_err(|error| format!("{}: {error}", files.recipe().display()))?;
            bytes
        }
    };
    let recipe = open_recipe(&bytes, key).map_err(|error| error.to_string())?;
    if recipe.schedule != event.schedule {
        return Err(format!(
            "the recipe is for {}, not {}",
            recipe.schedule, event.schedule
        ));
    }
    Ok((recipe, nw_client_patch::sha256_hex(&bytes)))
}

fn off_path(pak: &Path) -> PathBuf {
    let mut off = pak.as_os_str().to_owned();
    off.push(OFF_SUFFIX);
    PathBuf::from(off)
}

/// Puts `pak` aside: renames it to `<pak>.off`.
fn put_aside(pak: &Path) -> Result<(), String> {
    if !pak.exists() {
        return Ok(());
    }
    let off = off_path(pak);
    let _ = fs::remove_file(&off);
    fs::rename(pak, &off).map_err(|error| {
        format!(
            "{} could not be put aside (is the game running?): {error}",
            pak.display()
        )
    })
}

/// Puts `pak` back from `<pak>.off`.
fn put_back(pak: &Path) -> Result<(), String> {
    let off = off_path(pak);
    if pak.exists() || !off.exists() {
        return Ok(());
    }
    fs::rename(&off, pak).map_err(|error| format!("{}: {error}", pak.display()))
}

fn hand_made_paks(assets: &Path, schedule: &str) -> Vec<PathBuf> {
    HAND_MADE_PAKS
        .iter()
        .filter(|(event, _)| *event == schedule)
        .map(|(_, name)| assets.join(name))
        .collect()
}

/// Whether the pak built last is for this recipe and catalog, and still on disk (in place or
/// aside).
fn built_current(
    files: &EventFiles,
    assets: &Path,
    recipe_sha256: &str,
    base_sha256: &str,
) -> bool {
    let Some(built) = read_json::<Built>(&files.built()) else {
        return false;
    };
    let pak = assets.join(&built.pak);
    let size = fs::metadata(&pak)
        .or_else(|_| fs::metadata(off_path(&pak)))
        .map(|meta| meta.len())
        .ok();
    built.recipe_sha256 == recipe_sha256
        && built.base_catalog_sha256 == base_sha256
        && size == Some(built.bytes)
}

/// Makes the event's pak current and in place, building it when the cache allows. `None` when
/// the older build's files are needed first.
fn make_ready(
    root: &Path,
    files: &EventFiles,
    recipe: &Recipe,
    recipe_sha256: &str,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Option<()>, String> {
    let _guard = BUILD.lock().unwrap_or_else(PoisonError::into_inner);
    let assets = root.join(ASSETS_DIR);
    let base = base_catalog(&assets).map_err(|error| error.to_string())?;
    let base_sha256 = nw_client_patch::sha256_hex(&base);
    let pak = assets.join(&recipe.pak);
    if !built_current(files, &assets, recipe_sha256, &base_sha256) {
        if !cache_ready(recipe, &files.cache()) {
            return Ok(None);
        }
        let _ = fs::remove_file(off_path(&pak));
        let built = build(recipe, root, &files.cache(), &pak, progress)
            .map_err(|error| error.to_string())?;
        write_json(
            &files.built(),
            &Built {
                recipe_sha256: recipe_sha256.to_owned(),
                base_catalog_sha256: built.base_catalog_sha256,
                pak: recipe.pak.clone(),
                bytes: built.bytes,
            },
        )?;
    }
    put_back(&pak)?;
    for hand_made in hand_made_paks(&assets, &recipe.schedule) {
        put_aside(&hand_made)?;
    }
    Ok(Some(()))
}

/// Puts the event's paks aside (the built one and any hand-made one).
fn put_event_aside(root: &Path, schedule: &str, pak: Option<&str>) -> Result<(), String> {
    let _guard = BUILD.lock().unwrap_or_else(PoisonError::into_inner);
    let assets = root.join(ASSETS_DIR);
    let mut paks = hand_made_paks(&assets, schedule);
    paks.extend(pak.map(|pak| assets.join(pak)));
    for pak in paks {
        put_aside(&pak)?;
    }
    Ok(())
}

fn base_view(event: &SeasonalEventState, recipe: Option<&Recipe>) -> EventView {
    EventView {
        schedule: event.schedule.clone(),
        title: title_of(&event.schedule),
        open: event.open,
        state: EventState::Off,
        detail: String::new(),
        done: 0,
        total: 0,
        download_bytes: recipe.map_or(0, |recipe| recipe.source.bytes),
        can_remove_download: false,
        qr: None,
        pieces: recipe.is_some_and(can_fetch_pieces),
        pieces_bytes: recipe.map_or(0, steam_pieces::estimate),
    }
}

/// Whether the Steam helper can get what `recipe` needs.
fn can_fetch_pieces(recipe: &Recipe) -> bool {
    steam_pieces::helper_path().is_some() && steam_pieces::recipe_has_ranges(recipe)
}

/// What the box says while the event's files are missing.
fn needs_files_detail(recipe: &Recipe) -> String {
    if can_fetch_pieces(recipe) {
        format!(
            "The event needs files of the game build that last had it. The launcher downloads \
             just those from Steam (about {} MB): you log in to Steam by scanning a code with \
             the Steam mobile app. Or Steam downloads that whole build (about {} GB).",
            megabytes(steam_pieces::estimate(recipe)),
            gigabytes(recipe.source.bytes)
        )
    } else {
        format!(
            "The event needs files of the game build that last had it. Your Steam downloads \
             that build once (about {} GB); the launcher keeps what it needs.",
            gigabytes(recipe.source.bytes)
        )
    }
}

fn megabytes(bytes: u64) -> u64 {
    bytes.div_ceil(1_000_000)
}

fn download_removable(files: &EventFiles, recipe: &Recipe) -> bool {
    cache_ready(recipe, &files.cache())
        && read_json::<Download>(&files.source())
            .is_some_and(|download| download.depot_dir.is_dir())
}

/// Settles one event: its pak in place while it runs (built when the cache allows), aside
/// while it does not. Returns its view.
fn settle(
    api: &LauncherApi,
    root: &Path,
    key: &[u8; PUBLIC_KEY_LEN],
    event: &SeasonalEventState,
    skipped: bool,
) -> EventView {
    let files = EventFiles::new(root, &event.schedule);
    files.move_old_cache();
    let fail = |detail: String| EventView {
        state: EventState::Failed,
        detail,
        ..base_view(event, None)
    };
    if !event.open {
        let pak = read_json::<Built>(&files.built()).map(|built| built.pak);
        return match put_event_aside(root, &event.schedule, pak.as_deref()) {
            Ok(()) => EventView {
                detail: "The event is not running; its files are put aside.".to_owned(),
                ..base_view(event, None)
            },
            Err(error) => fail(error),
        };
    }
    let (recipe, recipe_sha256) = match recipe_for(api, &files, event, key) {
        Ok(found) => found,
        Err(error) => return fail(error),
    };
    let mut view = base_view(event, Some(&recipe));
    view.can_remove_download = download_removable(&files, &recipe);
    if skipped {
        return match put_event_aside(root, &event.schedule, Some(&recipe.pak)) {
            Ok(()) => EventView {
                state: EventState::NeedsFiles,
                detail: "You play without the event's files this time.".to_owned(),
                ..view
            },
            Err(error) => fail(error),
        };
    }
    let making_archive = steam_pieces::archive_dir()
        .is_some_and(|dir| !dir.join(steam_pieces::ARCHIVE_MANIFEST).is_file());
    if making_archive && can_fetch_pieces(&recipe) {
        return EventView {
            state: EventState::NeedsFiles,
            detail: "Making the server's copy of the Steam chunks: get the files from Steam."
                .to_owned(),
            ..view
        };
    }
    match make_ready(root, &files, &recipe, &recipe_sha256, &mut |_, _| ()) {
        Ok(Some(())) => EventView {
            state: EventState::Ready,
            detail: "The event's files are in place.".to_owned(),
            ..view
        },
        Ok(None) => match put_hand_made_back(root, &event.schedule) {
            Ok(true) => EventView {
                state: EventState::Ready,
                detail: "A pak put in by hand is in place.".to_owned(),
                ..view
            },
            Ok(false) => EventView {
                state: EventState::NeedsFiles,
                detail: needs_files_detail(&recipe),
                ..view
            },
            Err(error) => fail(error),
        },
        Err(error) => fail(error),
    }
}

/// With no built pak: puts a hand-made pak of the event back in place, when there is one.
/// `Ok(true)` when one is in place.
fn put_hand_made_back(root: &Path, schedule: &str) -> Result<bool, String> {
    let _guard = BUILD.lock().unwrap_or_else(PoisonError::into_inner);
    let mut found = false;
    for pak in hand_made_paks(&root.join(ASSETS_DIR), schedule) {
        if pak.exists() || off_path(&pak).exists() {
            put_back(&pak)?;
            found = true;
        }
    }
    Ok(found)
}

fn gigabytes(bytes: u64) -> u64 {
    bytes.div_ceil(1_000_000_000)
}

/// What [`before_start`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// No event with a client pak, an older server, or no game folder.
    Nothing,
    /// Every running event's pak is in place.
    Ready(Vec<String>),
    /// A running event needs its files first; the game does not start.
    NeedsFiles(String),
    /// Something failed; the game starts anyway.
    Failed(String),
    /// The launcher is still getting an event's files; the game does not start.
    Busy,
}

impl Outcome {
    /// The line to show after the game started, if any.
    pub fn line(&self) -> Option<String> {
        match self {
            Self::Ready(titles) if !titles.is_empty() => {
                Some(format!("{} is on.", titles.join(", ")))
            }
            Self::Failed(error) => Some(format!("Seasonal content: {error}")),
            _ => None,
        }
    }

    /// Why the game must not start, if it must not.
    pub fn refusal(&self) -> Option<String> {
        match self {
            Self::NeedsFiles(title) => Some(format!(
                "{title} is on and your game does not have its files yet. Get them in the \
                 {title} box, or choose to play without them."
            )),
            Self::Busy => Some(
                "The launcher is still getting the seasonal event's files: wait for it to finish, or \
                 press Stop and choose Play without them."
                    .to_owned(),
            ),
            _ => None,
        }
    }
}

/// Asks the server which events run and settles each ([`settle`]); the view follows.
pub fn check(api: &LauncherApi, game_exe: &Path, settings_dir: &Path) -> Outcome {
    let Some(root) = install_root(game_exe) else {
        return Outcome::Nothing;
    };
    let Some(key) = signing_key(settings_dir) else {
        return Outcome::Nothing;
    };
    let state = match api.seasonal(STATE_TIMEOUT) {
        Ok(Some(state)) => state,
        // An older server, or none reachable now: leave the paks as they are.
        Ok(None) | Err(_) => return Outcome::Nothing,
    };
    if inner().working {
        // A download or build runs; it settles the events itself, and the game waits for it.
        return Outcome::Busy;
    }
    let skipped = inner().skipped;
    let mut ready = Vec::new();
    let mut needs = None;
    let mut failed = None;
    let mut seen = Vec::new();
    for event in state.events.iter().filter(|event| event.recipe.is_some()) {
        let view = settle(api, &root, &key, event, skipped);
        match view.state {
            EventState::Ready => ready.push(view.title.clone()),
            EventState::NeedsFiles if !skipped => needs = Some(view.title.clone()),
            EventState::Failed => failed = Some(format!("{}: {}", view.title, view.detail)),
            _ => {}
        }
        seen.push(view.schedule.clone());
        set_event(view);
    }
    inner().events.retain(|schedule, _| seen.contains(schedule));
    match (needs, failed) {
        (Some(title), _) => Outcome::NeedsFiles(title),
        (None, Some(error)) => Outcome::Failed(error),
        (None, None) if ready.is_empty() => Outcome::Nothing,
        (None, None) => Outcome::Ready(ready),
    }
}

/// One pass before a game start: [`check`].
pub fn before_start(api: &LauncherApi, game_exe: &Path, settings_dir: &Path) -> Outcome {
    check(api, game_exe, settings_dir)
}

/// Where Steam puts app `app`'s depots: `<steam>/steamapps/content/app_<app>`.
fn steam_content_dir(steam_install: &Path, app: u32) -> PathBuf {
    steam_install
        .join("steamapps")
        .join("content")
        .join(format!("app_{app}"))
}

/// Lets Steam's content folder for `app` lead to a folder in the game's library, when it does
/// not exist yet (Windows: a junction, which needs no administrator).
fn prepare_content_dir(steam_install: &Path, root: &Path, app: u32) -> Result<PathBuf, String> {
    let content = steam_content_dir(steam_install, app);
    if content.exists() {
        return Ok(content);
    }
    // <library>/steamapps/common/New World -> <library>/steamapps/projectnp-old-build/app_<app>
    let library = root
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| "the game is not in a Steam library".to_owned())?;
    let target = library.join(DOWNLOAD_DIR).join(format!("app_{app}"));
    if !same_drive(&target, &content) {
        fs::create_dir_all(&target).map_err(|error| format!("{}: {error}", target.display()))?;
        if let Some(parent) = content.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        join_folder(&content, &target)?;
    }
    Ok(content)
}

/// Whether two paths are on the same drive (always on Linux).
fn same_drive(a: &Path, b: &Path) -> bool {
    let first = |path: &Path| {
        path.components()
            .next()
            .map(|part| part.as_os_str().to_owned())
    };
    !cfg!(windows) || first(a) == first(b)
}

#[cfg(windows)]
fn join_folder(link: &Path, target: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    /// No console window for the helper.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let status = std::process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(link)
        .arg(target)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|error| format!("cannot run mklink: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "could not link {} to {}",
            link.display(),
            target.display()
        ))
    }
}

#[cfg(not(windows))]
fn join_folder(link: &Path, target: &Path) -> Result<(), String> {
    std::os::unix::fs::symlink(target, link)
        .map_err(|error| format!("could not link {}: {error}", link.display()))
}

/// Asks the player's Steam to download the depot (`download_depot`): Steam must run, logged in
/// with an account that owns the game; it downloads in the background.
fn ask_steam(steam_install: &Path, recipe: &Recipe) -> Result<(), String> {
    let source = &recipe.source;
    let program = if cfg!(windows) {
        steam_install.join("steam.exe")
    } else {
        PathBuf::from("steam")
    };
    std::process::Command::new(&program)
        .arg("+download_depot")
        .arg(source.app.to_string())
        .arg(source.depot.to_string())
        .arg(&source.manifest)
        .spawn()
        .map(drop)
        .map_err(|error| {
            format!(
                "Steam could not be started ({}): {error}",
                program.display()
            )
        })
}

fn folder_bytes(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|item| match item.file_type() {
            Ok(kind) if kind.is_dir() => folder_bytes(&item.path()),
            Ok(_) => item.metadata().map_or(0, |meta| meta.len()),
            Err(_) => 0,
        })
        .sum()
}

/// How the launcher gets the older build's files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Method {
    /// The Steam helper downloads only the parts the event needs; the player logs in to Steam
    /// with a QR code.
    Pieces,
    /// The player's own Steam downloads the whole build (`download_depot`); no login asked.
    Steam,
}

/// What getting the files needs from the session.
pub struct Inputs {
    /// The connected server's API.
    pub api: LauncherApi,
    /// The game executable.
    pub game_exe: PathBuf,
    /// The Steam folder, if known.
    pub steam_install: Option<PathBuf>,
    /// The settings folder (the signing key).
    pub settings_dir: PathBuf,
    /// The player's launcher token.
    pub token: String,
}

/// Starts getting event `schedule`'s files in the background by `method`, then builds the pak.
/// `notify` runs at each change.
pub fn get_files(
    inputs: Inputs,
    schedule: String,
    method: Method,
    notify: impl Fn() + Send + 'static,
) -> Result<(), String> {
    {
        let mut inner = inner();
        if inner.working {
            return Err("the launcher is already getting the files".to_owned());
        }
        inner.working = true;
        inner.skipped = false;
        if let Some(view) = inner.events.get_mut(&schedule) {
            view.state = EventState::Checking;
            view.detail = "Getting ready.".to_owned();
        }
    }
    STOP.store(false, Ordering::SeqCst);
    std::thread::spawn(move || {
        let request = Request {
            api: &inputs.api,
            game_exe: &inputs.game_exe,
            steam_install: inputs.steam_install.as_deref(),
            settings_dir: &inputs.settings_dir,
            token: &inputs.token,
            schedule: &schedule,
            method,
            notify: &notify,
        };
        if let Err(error) = get_files_now(&request) {
            update_event(&schedule, |view| {
                view.state = EventState::Failed;
                view.detail = error;
                view.qr = None;
            });
        }
        inner().working = false;
        notify();
    });
    Ok(())
}

/// Says when a progress line is due again: at most every [`PROGRESS_INTERVAL`].
#[derive(Default)]
struct Pacer {
    last: Option<Instant>,
}

impl Pacer {
    fn due(&mut self) -> bool {
        let due = self
            .last
            .is_none_or(|last| last.elapsed() >= PROGRESS_INTERVAL);
        if due {
            self.last = Some(Instant::now());
        }
        due
    }
}

/// Stops a download: the helper ends (the next "Get the files" goes on where it stopped), or
/// the launcher stops watching Steam's (Steam may go on).
pub fn stop() {
    STOP.store(true, Ordering::SeqCst);
}

/// Forgets the Steam login the helper saved.
pub fn forget_steam_login() {
    steam_pieces::forget_login();
}

/// What one run of [`get_files`] works with.
struct Request<'a> {
    api: &'a LauncherApi,
    game_exe: &'a Path,
    steam_install: Option<&'a Path>,
    settings_dir: &'a Path,
    /// The player's launcher token, for our copy of the Steam chunks.
    token: &'a str,
    schedule: &'a str,
    method: Method,
    notify: &'a dyn Fn(),
}

impl Request<'_> {
    /// Shows a new state and sends it to the page.
    fn show(&self, state: EventState, detail: String, done: u64, total: u64) {
        update_event(self.schedule, |view| {
            view.state = state;
            view.detail = detail;
            view.done = done;
            view.total = total;
            view.qr = None;
        });
        (self.notify)();
    }

    /// A progress callback for counted work, sent to the page a few times a second.
    fn counter(&self) -> impl FnMut(usize, usize) + '_ {
        let mut pacer = Pacer::default();
        move |done, total| {
            update_event(self.schedule, |view| {
                view.done = done as u64;
                view.total = total as u64;
            });
            if pacer.due() {
                (self.notify)();
            }
        }
    }
}

fn get_files_now(request: &Request<'_>) -> Result<(), String> {
    let root = install_root(request.game_exe).ok_or("the game folder is not set (Options)")?;
    let key = signing_key(request.settings_dir).ok_or("this launcher has no signing key")?;
    let state = request
        .api
        .seasonal(STATE_TIMEOUT)
        .map_err(|error| error.to_string())?
        .ok_or("the server has no seasonal events")?;
    let event = state
        .events
        .iter()
        .find(|event| event.schedule == request.schedule)
        .ok_or("the server no longer has this event")?;
    let files = EventFiles::new(&root, request.schedule);
    files.move_old_cache();
    let (recipe, recipe_sha256) = recipe_for(request.api, &files, event, &key)?;
    set_event(EventView {
        state: EventState::Checking,
        detail: "Getting ready.".to_owned(),
        ..base_view(event, Some(&recipe))
    });
    (request.notify)();

    // Making the server's copy of the chunks downloads them even with a full cache.
    let archive = steam_pieces::archive_dir().is_some();
    if archive || !cache_ready(&recipe, &files.cache()) {
        let mirror = event.steam_archive.then(|| {
            (
                request.api.seasonal_steam_url(request.schedule),
                request.token,
            )
        });
        let filled = match request.method {
            Method::Pieces => download_pieces(request, &recipe, &files, mirror)?,
            Method::Steam => download_whole(request, &recipe, &files, &root)?,
        };
        if !filled {
            return Ok(());
        }
    }

    request.show(
        EventState::Building,
        "Building the event's pak.".to_owned(),
        0,
        0,
    );
    let made = make_ready(
        &root,
        &files,
        &recipe,
        &recipe_sha256,
        &mut request.counter(),
    )?;
    if made.is_none() {
        return Err("the cache is not complete".to_owned());
    }
    update_event(request.schedule, |view| {
        view.state = EventState::Ready;
        view.detail = format!(
            "{} is ready. The game loads it at its next start.",
            view.title
        );
        view.done = 0;
        view.total = 0;
        view.can_remove_download = download_removable(&files, &recipe);
    });
    Ok(())
}

/// The Steam helper downloads the parts of the older build the recipe reads, then the launcher
/// copies the event's files from them into its cache and deletes them. `Ok(false)` when stopped.
fn download_pieces(
    request: &Request<'_>,
    recipe: &Recipe,
    files: &EventFiles,
    mirror: Option<(String, &str)>,
) -> Result<bool, String> {
    if !can_fetch_pieces(recipe) {
        return Err(
            "this launcher cannot download parts of the build; use Steam's download".into(),
        );
    }
    let out = files.pieces();
    let estimate = steam_pieces::estimate(recipe);
    let mut pacer = Pacer::default();
    let mut total = estimate;
    let finished = steam_pieces::fetch(recipe, &out, mirror, &STOP, &mut |progress| {
        match progress {
        Progress::Connecting => request.show(
            EventState::Checking,
            "Connecting to Steam.".to_owned(),
            0,
            0,
        ),
        Progress::Qr(qr) => {
            update_event(request.schedule, |view| {
                view.state = EventState::LoggingIn;
                view.detail = "Log in to Steam: open the Steam app on your phone, tap the Steam \
                               Guard shield and scan this code. The launcher never sees your \
                               password, and remembers the login for next time."
                    .to_owned();
                view.qr = Some(qr);
            });
            (request.notify)();
        }
        Progress::LoggedIn(account) => request.show(
            EventState::Downloading,
            format!("Logged in to Steam as {account}. Downloading the parts of the older build the event needs."),
            0,
            total,
        ),
        Progress::Plan(bytes) => {
            total = bytes;
            update_event(request.schedule, |view| view.total = bytes);
            (request.notify)();
        }
        Progress::Done(bytes) => {
            update_event(request.schedule, |view| view.done = bytes);
            if pacer.due() {
                (request.notify)();
            }
        }
    }
    })?;
    if !finished {
        request.show(
            EventState::NeedsFiles,
            "Stopped. Press Get the files to go on where it stopped.".to_owned(),
            0,
            0,
        );
        return Ok(false);
    }
    request.show(
        EventState::Copying,
        "Copying the files the event needs.".to_owned(),
        0,
        0,
    );
    fill_cache(recipe, &out, &files.cache(), &mut request.counter())
        .map_err(|error| error.to_string())?;
    let _ = fs::remove_dir_all(&out);
    Ok(true)
}

/// The player's Steam downloads the whole older build; the launcher watches it, then copies the
/// event's files into its cache. `Ok(false)` when stopped.
fn download_whole(
    request: &Request<'_>,
    recipe: &Recipe,
    files: &EventFiles,
    root: &Path,
) -> Result<bool, String> {
    let steam = request
        .steam_install
        .ok_or("the Steam folder is not set (Options, Find paths)")?;
    let content = prepare_content_dir(steam, root, recipe.source.app)?;
    let depot_dir = content.join(format!("depot_{}", recipe.source.depot));
    write_json(
        &files.source(),
        &Download {
            depot_dir: depot_dir.clone(),
        },
    )?;
    let total = recipe.source.bytes;
    if !source_complete(recipe, &depot_dir) {
        ask_steam(steam, recipe)?;
    }
    let mut last_bytes = 0;
    let mut last_growth = Instant::now();
    loop {
        if STOP.load(Ordering::SeqCst) {
            request.show(
                EventState::NeedsFiles,
                "Stopped watching. Steam may still be downloading; press Get the files to go on."
                    .to_owned(),
                0,
                0,
            );
            return Ok(false);
        }
        let bytes = folder_bytes(&depot_dir);
        if bytes != last_bytes {
            last_bytes = bytes;
            last_growth = Instant::now();
        }
        if source_complete(recipe, &depot_dir) {
            request.show(
                EventState::Copying,
                "Copying the files the event needs.".to_owned(),
                0,
                0,
            );
            match fill_cache(recipe, &depot_dir, &files.cache(), &mut request.counter()) {
                Ok(_) => return Ok(true),
                // Steam may still be writing: look again later.
                Err(_) if last_growth.elapsed() < STALL_HINT_AFTER => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        let detail = if last_growth.elapsed() >= STALL_HINT_AFTER {
            "Steam is not downloading. Is Steam running and logged in with the account that \
             owns New World? The Steam console (steam://open/console) shows the download."
                .to_owned()
        } else {
            format!(
                "Steam downloads the game build that last had the event into {}.",
                depot_dir.display()
            )
        };
        request.show(EventState::Downloading, detail, bytes, total);
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Removes the older build's download of event `schedule` once the cache holds what the event
/// needs: the event keeps working.
pub fn remove_download(game_exe: &Path, schedule: &str) -> Result<(), String> {
    let root = install_root(game_exe).ok_or("the game folder is not set (Options)")?;
    let files = EventFiles::new(&root, schedule);
    let bytes = fs::read(files.recipe()).map_err(|_| "no recipe saved".to_owned())?;
    let recipe: Recipe = {
        // Already checked when it was saved; read it again for its paks.
        let envelope: nw_client_patch::seasonal::RecipeEnvelope =
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        let inner = base64_decode(&envelope.recipe)?;
        serde_json::from_slice(&inner).map_err(|error| error.to_string())?
    };
    if !cache_ready(&recipe, &files.cache()) {
        return Err("the launcher still needs the download".to_owned());
    }
    let download = read_json::<Download>(&files.source()).ok_or("no download recorded")?;
    if download.depot_dir.is_dir() {
        fs::remove_dir_all(&download.depot_dir)
            .map_err(|error| format!("{}: {error}", download.depot_dir.display()))?;
    }
    update_event(schedule, |view| view.can_remove_download = false);
    Ok(())
}

fn base64_decode(text: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(text.as_bytes())
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pak_is_put_aside_and_back() {
        let dir = tempfile::tempdir().expect("dir");
        let pak = dir.path().join("zz-projectnp-eventwinter.pak");
        fs::write(&pak, b"pak").expect("write");
        put_aside(&pak).expect("aside");
        assert!(!pak.exists());
        assert_eq!(fs::read(off_path(&pak)).expect("off"), b"pak");
        put_aside(&pak).expect("nothing to do");
        put_back(&pak).expect("back");
        assert_eq!(fs::read(&pak).expect("back"), b"pak");
        assert!(!off_path(&pak).exists());
        put_back(&pak).expect("nothing to do");
    }

    #[test]
    fn an_old_cache_moves_to_the_data_folder() {
        let dir = tempfile::tempdir().expect("dir");
        let files = EventFiles {
            dir: dir.path().join("game/projectnp-seasonal/EventWinter"),
            data: dir.path().join("data/seasonal/EventWinter"),
        };
        let old = files.dir.join(CACHE_DIR);
        fs::create_dir_all(old.join("files")).expect("old");
        fs::write(old.join("catalog.bin"), b"catalog").expect("write");
        fs::write(old.join("files").join("abc"), b"file").expect("write");
        files.move_old_cache();
        assert!(!old.exists(), "the old cache is gone");
        assert_eq!(
            fs::read(files.cache().join("files").join("abc")).expect("moved"),
            b"file"
        );
        // A cache in the data folder wins over a later one in the game folder.
        fs::create_dir_all(&old).expect("old again");
        files.move_old_cache();
        assert!(old.exists() && files.cache().join("catalog.bin").exists());
    }

    #[test]
    fn a_built_pak_is_current_only_for_its_recipe_and_catalog() {
        let dir = tempfile::tempdir().expect("dir");
        let files = EventFiles::new(dir.path(), "EventWinter");
        let assets = dir.path().join(ASSETS_DIR);
        fs::create_dir_all(&assets).expect("assets");
        assert!(!built_current(&files, &assets, "r", "c"));
        write_json(
            &files.built(),
            &Built {
                recipe_sha256: "r".into(),
                base_catalog_sha256: "c".into(),
                pak: "zz-projectnp-eventwinter.pak".into(),
                bytes: 3,
            },
        )
        .expect("built");
        assert!(!built_current(&files, &assets, "r", "c"), "no pak on disk");
        let pak = assets.join("zz-projectnp-eventwinter.pak");
        fs::write(off_path(&pak), b"pak").expect("write");
        assert!(
            built_current(&files, &assets, "r", "c"),
            "a pak aside counts"
        );
        assert!(!built_current(&files, &assets, "r2", "c"), "a new recipe");
        assert!(
            !built_current(&files, &assets, "r", "c2"),
            "a new interface update"
        );
        fs::write(off_path(&pak), b"pak!").expect("write");
        assert!(!built_current(&files, &assets, "r", "c"), "another size");
    }

    #[test]
    fn hand_made_paks_go_aside_with_their_event() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path();
        let assets = root.join(ASSETS_DIR);
        fs::create_dir_all(&assets).expect("assets");
        let hand_made = assets.join("zz-projectnp-wintertest.pak");
        let built = assets.join("zz-projectnp-eventwinter.pak");
        fs::write(&hand_made, b"old").expect("write");
        fs::write(&built, b"new").expect("write");
        put_event_aside(root, "EventSpring", Some("zz-projectnp-eventwinter.pak")).expect("aside");
        assert!(hand_made.exists(), "another event's hand-made pak stays");
        put_back(&built).expect("back");
        put_event_aside(root, "EventWinter", Some("zz-projectnp-eventwinter.pak")).expect("aside");
        assert!(!hand_made.exists() && !built.exists());
        assert!(off_path(&hand_made).exists() && off_path(&built).exists());
        assert!(put_hand_made_back(root, "EventWinter").expect("back"));
        assert!(
            hand_made.exists(),
            "a hand-made pak stands in while none is built"
        );
        assert!(!put_hand_made_back(root, "EventSpring").expect("none"));
    }

    #[test]
    fn the_outcome_refuses_only_for_missing_files() {
        assert!(
            Outcome::NeedsFiles("Winter Convergence".into())
                .refusal()
                .is_some()
        );
        assert_eq!(Outcome::Nothing.refusal(), None);
        assert!(
            Outcome::Busy.refusal().is_some(),
            "no start while the files are being made"
        );
        assert_eq!(Outcome::Failed("x".into()).refusal(), None);
        assert_eq!(
            Outcome::Ready(vec!["Winter Convergence".into()])
                .line()
                .as_deref(),
            Some("Winter Convergence is on.")
        );
        assert_eq!(Outcome::Nothing.line(), None);
    }

    #[test]
    fn steam_content_goes_to_the_game_library_through_a_link() {
        let dir = tempfile::tempdir().expect("dir");
        let steam = dir.path().join("Steam");
        let root = dir
            .path()
            .join("Library")
            .join("steamapps")
            .join("common")
            .join("New World");
        fs::create_dir_all(root.join(ASSETS_DIR)).expect("game");
        let content = prepare_content_dir(&steam, &root, 1_063_730).expect("prepared");
        assert_eq!(content, steam_content_dir(&steam, 1_063_730));
        if !cfg!(windows) {
            assert!(
                dir.path()
                    .join("Library/steamapps/projectnp-old-build/app_1063730")
                    .is_dir()
                    || !content.exists(),
            );
        }
        assert_eq!(gigabytes(81_576_995_377), 82);
        assert_eq!(title_of("EventWinter"), "Winter Convergence");
    }
}
