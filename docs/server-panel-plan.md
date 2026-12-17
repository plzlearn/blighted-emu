# Project NP Server Panel: plan

Status: proposal, 2026-12-12. A new admin panel, separate from `bins/blighted-admin`.

## 1. Stack

- A new bin, `bins/np-panel` (`np-panel serve`), axum + axum-server like the rest of the repo.
  Default address `127.0.0.1:9200` (9180 is G HUB on Windows, 9190 is blighted-admin).
- It depends on the `blighted-admin` **library** and reuses its server-side modules as they are:
  `control` (FIFO commands, state file, `/proc` CPU and memory), `logs` (list, tail, follow),
  `chat` (public chat from the bus), `live` (heartbeats, cell table, snapshots, metrics scrape),
  `gm::Commands` (admin commands to a sim over `sim_admin`), `places` (towns, shrines,
  outposts, forts, entrances). It never mounts blighted-admin's routes or pages. A few
  `pub(crate)` items there become `pub` where the panel needs them; nothing else changes.
- Front end: plain HTML + ES modules + one CSS file in `bins/np-panel/web/`, built into the
  program with `include_str!` (blighted-admin's way: no build step, no npm). One page shell with
  a side bar: Console, Performance, Map, Items, Quests, Chat, Players, Panel users.
  A dark New World look (parchment/gold accents, rarity colors).
- Tests: Rust unit tests per module, route tests with `tower::ServiceExt::oneshot` and an
  in-memory store; JS models as `*.test.mjs` run by `node --test`; DB code behind the
  `infra` feature like `nw-db`.

## 2. Authentication and panel users

- Panel users are **not** game accounts. Global database, but in its own schema `np_panel`
  with its own migrations (`crates/nw-db/migrations/panel`, `nw_db::PANEL_MIGRATOR`), which
  `np-panel serve` applies at start. Not a global migration: edge-http and blighted-admin refuse
  to start when the global schema version is not exactly theirs, so a new global migration
  would stop the running stack's restarts until every server is rebuilt. The panel pool uses
  `search_path = np_panel, public`, so it still reads the game tables.
  - `panel_user (id UUID, username TEXT UNIQUE, password_hash TEXT, role TEXT, disabled BOOL,
    created_by UUID NULL, created_at, last_login_at)`
  - `panel_session (token_hash BYTEA PRIMARY KEY, user_id, created_at, expires_at, last_seen_at)`
  - `panel_audit (id, at, user_id, action, target, detail JSONB, result)`
- Passwords: Argon2id (the workspace `argon2`). Sessions: 32 random bytes in an `HttpOnly;
  SameSite=Strict` cookie (`Secure` when served over HTTPS); only the SHA-256 of the token is
  stored. 12 h idle expiry, logout deletes the row.
- Request checks: every `/api` call needs a session; writes also need a same-origin `Origin`
  header and an `X-NP-Panel` header (CSRF), and the `Host` must be one the panel serves (DNS
rebinding). Login failures lock a username at the address they came from (5 in 10 min lock it
  for 15 min there), so a stranger cannot lock out an owner.
- Two factors (`require_totp`, on by default): every login takes an authenticator-app code
  (TOTP, RFC 6238: SHA-1, 6 digits, 30 s, one step of drift), and each code works once
  (`panel_user.totp_last_step`). A wrong password and a wrong code get the same answer. A user
  with no authenticator gets a setup at login instead of a session: a QR code, then one code
  saves the secret (`panel_user.totp_secret`) and opens the session. Through the public address
  (`hosts`) only a user that never logged in can do that, so a stolen password cannot add an
  authenticator to an existing account; through the SSH tunnel anyone can. Owners reset a lost
  authenticator on the Users page (it also forgets the last login, so the user sets up a new
  one like a new user); on the server: `np-panel reset-totp <name>`.

### The public address

The panel listens on loopback only and serves plain HTTP. On the live server nginx serves it at
`https://panel.jebs.world` (port 443, its own Let's Encrypt certificate):

- `/etc/nginx/sites-available/projectnp-panel`: TLS 1.2/1.3, HSTS, a strict
  Content-Security-Policy (scripts from the panel only; inline style attributes allowed), no
  framing, no MIME sniffing, no referrer. Any other name on 443 has its TLS handshake refused.
  Logins and setups are limited to 6 a minute per address (a burst of 5), everything else to
  30 a second. nginx sends a fixed `Host: panel.jebs.world` and the client in `X-Real-IP`, which
  the lockout and the audit log use.
- fail2ban (`/etc/fail2ban/jail.d/projectnp-panel.conf`): 10 refused logins or setups in
  10 minutes shut an address out for an hour.
- `config/np-panel.toml` there: `hosts = ["panel.jebs.world"]`, `secure_cookie = true`.
- The certificate renews with the login certificate (port 80 opens only while certbot runs);
  the deploy hook `projectnp-panel-nginx.sh` reloads nginx, and `projectnp-edge.sh` copies only
  the login certificate to edge-http.
- Roles (a ladder): `owner` > `admin` > `moderator` > `viewer`.
  - viewer: read everything.
  - moderator: + kick, teleport, chat tools, temporary bans.
  - admin: + server start/stop/restart, permanent bans, game admin ranks, item builder.
  - owner: + create, disable and re-role panel users, reset their passwords.
- The first owner comes from the command line: `np-panel create-user <name> --role owner`
  (asks for the password on stdin). After that owners create users in the panel.
- Every write action goes to `panel_audit`; game-side actions (ban, rank, teleport) also go to
  `admin_audit` with `account_id` NULL and `rank = 'panel:<username>'`, so blighted-admin's audit
  view still sees them.

## 3. Where each feature gets its data

| Feature | Data | Actions |
|---|---|---|
| 1 Console | `logs` tail + follow (server-sent events) over `local-data/logs/live/*.log`; `control` state; events = sim up/down from heartbeats, control log lines | start / stop / restart / restart one server / restart-world through the control FIFO |
| 2 Performance | `live` state: heartbeats (players per sim), Prometheus scrape of sim, gateway and director metrics (tick times, bandwidth, connections), `control` view (`/proc` CPU %, RSS, uptime per process). The panel keeps a 1 h ring buffer per series for charts | none |
| 3 Live map | map tiles from `content-tool map-tiles` (`<content>/map/`), player positions from sim snapshots (`SnapPlayer` x/y), places overlay | click a player: teleport, kick |
| 4 Item catalog | `nw-content` bundle (master items, weapons, armor, consumables, perks) with English names; icons as PNG from a new `content-tool item-icons` (decodes the DDS icons out of the paks with `nw_formats::dds`, like `map-tiles`) into `<content>/icons/` | builder: a form that writes a design record through `nw-design` (the studio's design files) and Apply; give-item to a player via `gm::Commands` |
| 5 Quest catalog | `nw-content` objectives/quest tables + `studio::quests` | start a quest for a player (GM command) |
| 6 Chat log | `chat` module (bus, public channels), with search and filter by channel and player | none at first |
| 7 Players | global DB (accounts, logins, `admin_rank`, `value_ban`), live state (who is online, on which sim) | rank: `nw_db::set_admin_rank`; ban: `value_ban` row + kick via edge/sims (blighted-admin's `ban`/`kick_account` path); teleport: `AdminAction::Teleport` to the sim that owns the player (live state), target from places, typed coordinates, or a click on the pop-up map |
| 8 Panel users | `panel_user` | create, disable, change role, reset password |

## 4. Build order

1. **Scaffold + auth** (this session): bin, config (`config/np-panel.toml`, env overrides
   `NP_PANEL_`), panel schema migrations, store (Postgres + memory), login/logout/me, panel users page,
   `create-user` CLI, audit. Tests.
2. **Server console** (this session): state + control buttons, log list, live log follow
   with level filter, events list. Tests.
3. Performance dashboard (ring buffers, per-sim and per-server charts). Done: the panel scrapes the
   `[[performance.targets]]` metrics pages itself (no NATS, no blighted-admin needed), joins CPU
   and memory from the console, and keeps `history_minutes` in memory; `GET /api/perf?after=`.
4. Players: list/search, roles, bans, teleport (places list, coordinates, pop-up map). Done except
   the pop-up map (it comes with the live map): search over both databases, online players from
   the bus (joined by name), game rank (admin; head admin owner), kick, ban/unban (moderator),
   teleport to a place or coordinates (moderator), each written to `panel_audit` and `admin_audit`.
   There is no `value_ban`: bans are `account.banned` / `banned_until`.
5. Live map (tiles + players + places, reusing the same map widget as the teleport pop-up). Built: `/api/map/{index,tiles,live,ground}`
   on the Players live state; a canvas map widget (`web/map-view.js`) shared with the Players
   teleport pop-up; a click without z teleports to the terrain height (`WorldFile::height_at`).
6. Chat log. Built: public lines from the bus kept in `np_panel.panel_chat` (`[chat] retention_days`,
   30), `GET /api/chat` with channel, player and text filters; a World chat page (live, older
   pages), recent chat on the Players card, and chat mute/unmute there (moderator, told to the sims).
7. Item catalog (built): `just item-icons` writes 4,179 item and perk icons (86 MB) into
   `<content>/icons/`; `[items]` in config/np-panel.toml. The Items page searches the merged bundle
   by name, type, tier and rarity, shows an item card (perks, weapon/armor/consumable values, every
   field), and for admins the builder: change an item or make a new one from it as a design file
   (`content/items/<id>.toml`, checked by `nw-design`), remove it, Apply (`run_design`) and restart
   the world. Give an item to an online player from the Players card (admin).
8. Quest catalog (built): read with the item catalog from the same merged bundle (needs
   `[items]`). The Quests page searches every objective by title, type and level and shows a card:
   texts, item reward, the NPC to turn in to, the quests before and after it (by achievement) and
   its task tree. Start or reset a quest for an online player (moderator), or finish it with its
   rewards (admin), audited.

After the plan (built):

9. Audit log page (admins): every panel change, newest first, filtered by user, action, text
   (target or values) and result, with paging; a row opens its values. Replaces the card on Panel
   users.
10. Jail and unjail on the Players card (moderator), next to the chat mute: the account's players
    are held at the sim's jail point at sea for the chosen time. Both holds are always sent as
    stored, so a mute never lifts a jail or the other way around.
11. Planned restart on the Server console (admin): a countdown of 1 to 240 minutes; each online
    player gets a server announcement line at the start and at 60, 30, 15, 10, 5, 2 and 1 minutes, then
    `restart-world` is sent. Cancel tells the players. Kept in the panel's memory.
12. Sim cells on the Live map (a layer, off by default): the world director's cell table drawn
    over the map, each cell in its sim's color with the sim's name, a legend with each sim's
    cells and players, and the sim under the pointer in the readout.
13. Bots page (moderators see it, admins run it): test bot batches of 1, 10, 100 or 1,000, each
    one `nw-testclient swarm` process run by the panel (blighted-admin's batch code) with its own
    `npbot`/`Npbot` name prefixes; per-batch stop, stop all, a limit (`[bots] max_bots`) and the
    batch events. Stopping the panel stops its batches.

Running it: `live-stack.sh` gets an optional `LIVE_STACK_PANEL_PORT` that starts `np-panel` next
to blighted-admin; until then it is started by hand in WSL against the running stack.
