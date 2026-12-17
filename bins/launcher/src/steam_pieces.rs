// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs the Steam helper `np-steam-pieces` (`tools/np-steam-pieces`, next to the launcher): it
//! logs the player in to Steam with a QR code their Steam mobile app scans, and downloads only
//! the parts of the older build's paks a seasonal recipe reads (`SourcePak::ranges`), a few
//! hundred MB instead of the whole build. The launcher never sees a Steam password; the refresh
//! token the helper reports is kept in the Windows Credential Manager, so the next download
//! needs no scan.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use nw_client_patch::seasonal::Recipe;
use serde::{Deserialize, Serialize};

/// The helper's file name, next to the launcher.
#[cfg(windows)]
const HELPER: &str = "np-steam-pieces.exe";
#[cfg(not(windows))]
const HELPER: &str = "np-steam-pieces";
/// The credential that holds the Steam login (`<account>\n<refresh token>`).
const LOGIN_KEY: &str = "steam-depot-login";
/// Steam's content chunks are this long at most; used for the size estimate.
const CHUNK: u64 = 1 << 20;
/// Time between two looks at the stop flag while the helper runs.
const STOP_POLL: Duration = Duration::from_millis(300);

/// A QR code as rows of modules, `1` dark: the page draws it on a canvas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QrView {
    /// Modules per side.
    pub size: usize,
    /// `size * size` characters, row by row.
    pub modules: String,
}

impl QrView {
    fn of(text: &str) -> Option<Self> {
        let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
        let modules = code
            .to_colors()
            .into_iter()
            .map(|color| {
                if color == qrcode::Color::Dark {
                    '1'
                } else {
                    '0'
                }
            })
            .collect();
        Some(Self {
            size: code.width(),
            modules,
        })
    }
}

/// What the helper reports, as the launcher uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// It connects to Steam.
    Connecting,
    /// The player scans this code.
    Qr(QrView),
    /// Logged in as this account.
    LoggedIn(String),
    /// The download: compressed bytes in all.
    Plan(u64),
    /// Compressed bytes done.
    Done(u64),
}

/// One line of the helper's output.
#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Line {
    Connecting,
    Qr {
        url: String,
    },
    LoggedIn {
        account: String,
        refresh_token: Option<String>,
    },
    Plan {
        bytes: u64,
    },
    Progress {
        bytes: u64,
    },
    Done,
    Error {
        message: String,
        #[serde(default)]
        login: bool,
    },
}

#[derive(Debug, Serialize)]
struct FileRequest<'a> {
    path: &'a str,
    size: u64,
    ranges: &'a [[u64; 2]],
}

#[derive(Debug, Serialize)]
struct Request<'a> {
    app: u32,
    depot: u32,
    manifest: &'a str,
    out: &'a Path,
    account: Option<String>,
    refresh_token: Option<String>,
    mirror: Option<String>,
    mirror_token: Option<&'a str>,
    archive: Option<PathBuf>,
    files: Vec<FileRequest<'a>>,
}

/// Set to a folder, the helper also keeps each chunk as Steam sent it, and the manifest, there:
/// the copy for our server (`steam_archive` of the event in edge.toml). For the server's owner.
const ARCHIVE_ENV: &str = "PROJECTNP_STEAM_ARCHIVE";
/// The manifest in that folder (the chunks are in `chunks/`), written once all chunks are in.
pub const ARCHIVE_MANIFEST: &str = "manifest";

/// The folder of [`ARCHIVE_ENV`], when set.
pub fn archive_dir() -> Option<PathBuf> {
    std::env::var_os(ARCHIVE_ENV)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

/// The helper next to the launcher, if it is there.
pub fn helper_path() -> Option<PathBuf> {
    let path = std::env::current_exe().ok()?.parent()?.join(HELPER);
    path.is_file().then_some(path)
}

/// Whether `recipe` lists the ranges of every pak it reads, so the helper can fetch them.
pub fn recipe_has_ranges(recipe: &Recipe) -> bool {
    !recipe.source.paks.is_empty() && recipe.source.paks.iter().all(|pak| !pak.ranges.is_empty())
}

/// About how much the helper downloads: the whole chunks that cover the ranges (Steam sends
/// them compressed, so less goes over the wire).
pub fn estimate(recipe: &Recipe) -> u64 {
    recipe
        .source
        .paks
        .iter()
        .map(|pak| {
            let mut chunks = std::collections::BTreeSet::new();
            for [start, end] in &pak.ranges {
                chunks.extend(start / CHUNK..=(end - 1) / CHUNK);
            }
            (chunks.len() as u64 * CHUNK).min(pak.size)
        })
        .sum()
}

#[cfg(windows)]
fn vault() -> &'static dyn crate::settings::TokenVault {
    &crate::credential_vault::CredentialVault
}

/// The saved Steam login: account and refresh token.
fn saved_login() -> Option<(String, String)> {
    #[cfg(windows)]
    {
        let saved = vault().read(LOGIN_KEY).ok()??;
        let (account, token) = saved.split_once('\n')?;
        Some((account.to_owned(), token.to_owned()))
    }
    #[cfg(not(windows))]
    {
        let _ = LOGIN_KEY;
        None
    }
}

fn save_login(account: &str, token: &str) {
    #[cfg(windows)]
    {
        let _ = vault().write(LOGIN_KEY, &format!("{account}\n{token}"));
    }
    #[cfg(not(windows))]
    {
        let _ = (account, token);
    }
}

/// Forgets the saved Steam login.
pub fn forget_login() {
    #[cfg(windows)]
    {
        let _ = vault().forget(LOGIN_KEY);
    }
}

/// Whether a Steam login is saved.
pub fn has_login() -> bool {
    saved_login().is_some()
}

fn spawn(helper: &Path) -> std::io::Result<Child> {
    let mut command = Command::new(helper);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// No console window for the helper.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.spawn()
}

/// Downloads the ranges of `recipe`'s older paks into `out` (`<out>/<pak>.pieces`), reporting
/// to `on`. Returns `Ok(false)` when `stop` was set; a later call goes on where it stopped.
///
/// # Errors
///
/// The text to show when the helper is missing or fails.
pub fn fetch(
    recipe: &Recipe,
    out: &Path,
    mirror: Option<(String, &str)>,
    stop: &AtomicBool,
    on: &mut dyn FnMut(Progress),
) -> Result<bool, String> {
    let helper = helper_path().ok_or("the Steam helper is not next to the launcher")?;
    let archive = archive_dir();
    if archive.is_some() {
        // Every chunk again, so that the copy has them all.
        let _ = std::fs::remove_dir_all(out);
    }
    std::fs::create_dir_all(out).map_err(|error| format!("{}: {error}", out.display()))?;
    let (mirror, mirror_token) = mirror.unzip();
    let login = saved_login();
    let source = &recipe.source;
    let request = Request {
        app: source.app,
        depot: source.depot,
        manifest: &source.manifest,
        out,
        account: login.as_ref().map(|(account, _)| account.clone()),
        refresh_token: login.map(|(_, token)| token),
        mirror,
        mirror_token,
        archive,
        files: source
            .paks
            .iter()
            .map(|pak| FileRequest {
                path: &pak.path,
                size: pak.size,
                ranges: &pak.ranges,
            })
            .collect(),
    };
    let body = serde_json::to_vec(&request).map_err(|error| error.to_string())?;
    let mut child =
        spawn(&helper).map_err(|error| format!("the Steam helper did not start: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // Dropped after writing, so the helper sees the end of its input.
        stdin
            .write_all(&body)
            .map_err(|error| format!("the Steam helper did not take its request: {error}"))?;
    }
    let stdout = child
        .stdout
        .take()
        .ok_or("the Steam helper has no output")?;
    let (lines, received) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let result = read_lines(&received, stop, on);
    if !matches!(result, Ok(true)) {
        let _ = child.kill();
    }
    let _ = child.wait();
    result
}

fn read_lines(
    received: &mpsc::Receiver<String>,
    stop: &AtomicBool,
    on: &mut dyn FnMut(Progress),
) -> Result<bool, String> {
    loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(false);
        }
        let line = match received.recv_timeout(STOP_POLL) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err("the Steam helper stopped without a word".to_owned());
            }
        };
        let Ok(line) = serde_json::from_str::<Line>(&line) else {
            continue;
        };
        match line {
            Line::Connecting => on(Progress::Connecting),
            Line::Qr { url } => {
                if let Some(qr) = QrView::of(&url) {
                    on(Progress::Qr(qr));
                }
            }
            Line::LoggedIn {
                account,
                refresh_token,
            } => {
                if let Some(token) = refresh_token {
                    save_login(&account, &token);
                }
                on(Progress::LoggedIn(account));
            }
            Line::Plan { bytes } => on(Progress::Plan(bytes)),
            Line::Progress { bytes } => on(Progress::Done(bytes)),
            Line::Done => return Ok(true),
            Line::Error { message, login } => {
                if login {
                    forget_login();
                }
                return Err(message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_lines_are_read() {
        let (send, received) = mpsc::channel();
        for line in [
            r#"{"event":"connecting"}"#,
            r#"{"event":"qr","url":"https://s.team/q/1/2345"}"#,
            "not json",
            r#"{"event":"logged_in","account":"player"}"#,
            r#"{"event":"plan","chunks":3,"bytes":300}"#,
            r#"{"event":"progress","chunks":1,"bytes":100}"#,
            r#"{"event":"done"}"#,
        ] {
            send.send(line.to_owned()).expect("send");
        }
        let mut seen = Vec::new();
        let done = read_lines(&received, &AtomicBool::new(false), &mut |progress| {
            seen.push(progress);
        });
        assert_eq!(done, Ok(true));
        assert_eq!(seen.len(), 5);
        assert!(matches!(&seen[1], Progress::Qr(qr) if qr.modules.len() == qr.size * qr.size));
        assert_eq!(seen[2], Progress::LoggedIn("player".into()));
        assert_eq!(seen[4], Progress::Done(100));
    }

    #[test]
    fn a_helper_error_and_a_stop_end_the_run() {
        let (send, received) = mpsc::channel();
        send.send(
            r#"{"event":"error","message":"this Steam account does not own the game"}"#.into(),
        )
        .expect("send");
        assert_eq!(
            read_lines(&received, &AtomicBool::new(false), &mut |_| ()),
            Err("this Steam account does not own the game".into())
        );
        assert_eq!(
            read_lines(&received, &AtomicBool::new(true), &mut |_| ()),
            Ok(false)
        );
        drop(send);
        assert!(read_lines(&received, &AtomicBool::new(false), &mut |_| ()).is_err());
    }
}
