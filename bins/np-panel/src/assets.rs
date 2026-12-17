// SPDX-License-Identifier: AGPL-3.0-or-later
//! The web files, built into the program (no build step, no package).

/// Content type of HTML pages.
pub const HTML: &str = "text/html; charset=utf-8";
/// Content type of style sheets.
pub const CSS: &str = "text/css; charset=utf-8";
/// Content type of script modules.
pub const JS: &str = "text/javascript; charset=utf-8";

/// One web file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Asset {
    /// `Content-Type` value.
    pub content_type: &'static str,
    /// The file.
    pub body: &'static str,
}

/// The web file of `name`; `None` for any other name.
pub fn asset(name: &str) -> Option<Asset> {
    let (content_type, body) = match name {
        "index.html" => (HTML, include_str!("../web/index.html")),
        "login.html" => (HTML, include_str!("../web/login.html")),
        "style.css" => (CSS, include_str!("../web/style.css")),
        "api.js" => (JS, include_str!("../web/api.js")),
        "app.js" => (JS, include_str!("../web/app.js")),
        "login.js" => (JS, include_str!("../web/login.js")),
        "console.js" => (JS, include_str!("../web/console.js")),
        "console-model.js" => (JS, include_str!("../web/console-model.js")),
        "users.js" => (JS, include_str!("../web/users.js")),
        "perf.js" => (JS, include_str!("../web/perf.js")),
        "perf-model.js" => (JS, include_str!("../web/perf-model.js")),
        "players.js" => (JS, include_str!("../web/players.js")),
        "players-model.js" => (JS, include_str!("../web/players-model.js")),
        "map.js" => (JS, include_str!("../web/map.js")),
        "map-view.js" => (JS, include_str!("../web/map-view.js")),
        "chat.js" => (JS, include_str!("../web/chat.js")),
        "chat-model.js" => (JS, include_str!("../web/chat-model.js")),
        "items.js" => (JS, include_str!("../web/items.js")),
        "items-model.js" => (JS, include_str!("../web/items-model.js")),
        "quests.js" => (JS, include_str!("../web/quests.js")),
        "quests-model.js" => (JS, include_str!("../web/quests-model.js")),
        "audit.js" => (JS, include_str!("../web/audit.js")),
        "bots.js" => (JS, include_str!("../web/bots.js")),
        "bots-model.js" => (JS, include_str!("../web/bots-model.js")),
        "audit-model.js" => (JS, include_str!("../web/audit-model.js")),
        "restart-plan.js" => (JS, include_str!("../web/restart-plan.js")),
        "seasonal.js" => (JS, include_str!("../web/seasonal.js")),
        "news.js" => (JS, include_str!("../web/news.js")),
        _ => return None,
    };
    Some(Asset { content_type, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_and_script_is_served_with_its_type() {
        for (name, kind) in [
            ("index.html", HTML),
            ("login.html", HTML),
            ("style.css", CSS),
            ("app.js", JS),
            ("console-model.js", JS),
            ("perf.js", JS),
            ("perf-model.js", JS),
            ("players.js", JS),
            ("players-model.js", JS),
            ("map.js", JS),
            ("map-view.js", JS),
            ("chat.js", JS),
            ("chat-model.js", JS),
            ("items.js", JS),
            ("items-model.js", JS),
            ("quests.js", JS),
            ("quests-model.js", JS),
            ("audit.js", JS),
            ("bots.js", JS),
            ("bots-model.js", JS),
            ("audit-model.js", JS),
            ("restart-plan.js", JS),
            ("seasonal.js", JS),
            ("news.js", JS),
        ] {
            assert_eq!(
                asset(name).map(|asset| asset.content_type),
                Some(kind),
                "{name}"
            );
        }
        assert!(asset("../Cargo.toml").is_none());
    }
}
