// SPDX-License-Identifier: AGPL-3.0-or-later
// The Players page: search (or everyone online), and one player's account with rank, kick, ban
// and teleport.
import { api, atLeast, element, toast } from "./api.js";
import { channelLabel, lineTime } from "./chat-model.js";
import { createMap } from "./map-view.js";
import {
  BAN_CHOICES,
  MUTE_CHOICES,
  RANKS,
  activeUntil,
  banState,
  canChangeRank,
  formatDate,
  formatPoint,
  loginOf,
  placeGroups,
  placeKey,
  rankLabel,
  typedPoint,
} from "./players-model.js";

const ONLINE_EVERY_MS = 5000;
const RECENT_CHAT = 20;

export function mountPlayers(root, user) {
  const canModerate = atLeast(user, "moderator");
  const canGive = atLeast(user, "admin");
  let query = "";
  let selected = null;
  let places = null;
  let timer = 0;
  let stopped = false;

  const search = element("input", {
    type: "search",
    placeholder: "Character, account, login, Discord name, email or id",
    class: "grow",
    "aria-label": "Search players",
  });
  const form = element(
    "form",
    {
      class: "form-row",
      onsubmit: (event) => {
        event.preventDefault();
        query = search.value.trim();
        refreshList();
      },
    },
    search,
    element("button", { type: "submit", class: "primary" }, "Search"),
    element(
      "button",
      {
        type: "button",
        onclick: () => {
          search.value = "";
          query = "";
          refreshList();
        },
      },
      "Online now",
    ),
  );
  const listTitle = element("h2", {}, "Online now");
  const listNote = element("span", { class: "muted" });
  const tbody = element("tbody");
  const detail = element("div", { class: "card player-detail" }, element("p", { class: "muted" }, "Pick a player."));

  root.append(
    element("h1", {}, "Players"),
    element("div", { class: "card" }, form),
    element(
      "div",
      { class: "grid-2" },
      element(
        "div",
        { class: "card" },
        element("div", { class: "card-head" }, listTitle, element("div", { class: "spacer" }), listNote),
        element(
          "table",
          { class: "clickable" },
          element(
            "thead",
            {},
            element(
              "tr",
              {},
              element("th", {}, "Character"),
              element("th", { class: "num" }, "Level"),
              element("th", {}, "Account"),
              element("th", {}, "Rank"),
              element("th", {}, "Status"),
            ),
          ),
          tbody,
        ),
      ),
      detail,
    ),
  );

  async function refreshList() {
    clearTimeout(timer);
    try {
      const answer = await api(`/api/players${query ? `?q=${encodeURIComponent(query)}` : ""}`);
      listTitle.textContent = query ? `Results for “${query}”` : "Online now";
      listNote.textContent = query
        ? `${answer.players.length} found${answer.players.length >= 100 ? " (first 100)" : ""} · ${answer.online} online`
        : `${answer.online} online`;
      renderList(answer.players);
    } catch (failure) {
      if (failure.status === 404) {
        detail.replaceChildren(
          element("div", { class: "banner warn" }, "The Players page is off: add a [players] section to config/np-panel.toml."),
        );
      } else if (failure.status !== 401) {
        toast(failure.message, true);
      }
    }
    if (!stopped && !query) timer = setTimeout(refreshList, ONLINE_EVERY_MS);
  }

  function renderList(players) {
    if (!players.length) {
      tbody.replaceChildren(
        element("tr", {}, element("td", { colspan: 5, class: "muted" }, query ? "Nobody matches." : "Nobody is online.")),
      );
      return;
    }
    const now = Date.now();
    tbody.replaceChildren(
      ...players.map((row) => {
        const ban = banState(row.account, now);
        const tr = element(
          "tr",
          {
            class: row.character.character_id === selected ? "selected" : "",
            tabindex: 0,
            onclick: () => open(row.character.character_id),
            onkeydown: (event) => {
              if (event.key === "Enter") open(row.character.character_id);
            },
          },
          element(
            "td",
            {},
            row.character.name,
            row.online?.bot ? element("span", { class: "badge" }, "bot") : null,
          ),
          element("td", { class: "num" }, String(row.character.level || "–")),
          element("td", {}, loginOf(row.account)),
          element("td", {}, row.account?.rank ? element("span", { class: "badge gold" }, rankLabel(row.account.rank)) : ""),
          element("td", {}, statusCell(row, ban)),
        );
        return tr;
      }),
    );
  }

  function statusCell(row, ban) {
    const parts = [];
    if (row.online) parts.push(element("span", { class: "dot up" }), `online · ${row.online.sim}`);
    else parts.push(element("span", { class: "muted" }, "offline"));
    if (ban.banned) parts.push(" ", element("span", { class: "badge danger" }, ban.forever ? "banned" : `banned until ${formatDate(ban.untilMs)}`));
    return parts;
  }

  async function open(characterId) {
    selected = characterId;
    for (const row of tbody.querySelectorAll("tr")) row.classList.remove("selected");
    try {
      const answer = await api(`/api/players/${characterId}`);
      renderDetail(answer);
    } catch (failure) {
      if (failure.status !== 401) toast(failure.message, true);
    }
    refreshList();
  }

  async function act(path, body, done) {
    try {
      const answer = await api(`/api/players/${selected}/${path}`, { method: "POST", body: body ?? {} });
      toast(`${path}: ${answer.result}`);
      if (done) done(answer);
      open(selected);
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  function renderDetail({ player, characters }) {
    const { character, account, online } = player;
    const now = Date.now();
    const ban = banState(account, now);
    const muted = activeUntil(account?.chat_muted_until_ms, now);
    const jailed = activeUntil(account?.jailed_until_ms, now);
    const facts = (pairs) =>
      element("dl", { class: "facts" }, ...pairs.flatMap(([label, value]) => [element("dt", {}, label), element("dd", {}, value)]));

    const sections = [
      element(
        "div",
        { class: "card-head" },
        element("h2", {}, character.name),
        online ? element("span", { class: "badge ok" }, `online · ${online.sim}`) : element("span", { class: "badge" }, "offline"),
        ban.banned ? element("span", { class: "badge danger" }, ban.forever ? "banned for good" : `banned until ${formatDate(ban.untilMs)}`) : null,
      ),
      facts([
        ["Level", String(character.level || "–")],
        ["Made", formatDate(character.created_ms)],
        ["Where", online ? `${formatPoint(online.position)} (live)` : character.position ? `${formatPoint(character.position)} (saved ${formatDate(character.position_saved_ms)})` : "–"],
        online ? ["Health", `${online.health} / ${online.max_health}${online.dead ? " (dead)" : ""}`] : null,
        ["Character id", element("code", {}, character.character_id)],
      ].filter(Boolean)),
      element("h3", {}, "Account"),
      account
        ? facts([
            ["Name", account.display_name],
            ["Login", loginOf(account)],
            account.email ? ["Email", account.email] : null,
            ["Made", formatDate(account.created_ms)],
            ["Last Discord login", formatDate(account.last_login_ms)],
            ["Game rank", rankLabel(account.rank)],
            muted ? ["Chat muted until", formatDate(muted)] : null,
            jailed ? ["Jailed until", formatDate(jailed)] : null,
            ["Account id", element("code", {}, account.account_id)],
          ].filter(Boolean))
        : element("p", { class: "muted" }, "The global database has no account for this character."),
    ];

    if (characters.length) {
      sections.push(
        element("h3", {}, "Other characters"),
        element(
          "ul",
          { class: "plain" },
          ...characters.map((other) =>
            element(
              "li",
              {},
              element("a", { href: "#players", onclick: (event) => { event.preventDefault(); open(other.character.character_id); } }, other.character.name),
              ` · level ${other.character.level || "–"}`,
              other.online ? " · online" : "",
            ),
          ),
        ),
      );
    }

    sections.push(chatSection(character));
    if (canModerate && account) {
      sections.push(teleportSection(online), moderationSection(character, ban, muted, jailed));
    }
    if (canGive && account) sections.push(giveSection(online));
    if (account && canChangeRank(user.role, account.rank || "", "csr")) {
      sections.push(rankSection(account));
    }
    detail.replaceChildren(...sections);
  }

  // Gives an item from the catalog to the online player (admins).
  function giveSection(online) {
    const box = element("div", { class: "action-box" }, element("h3", {}, "Give an item"));
    if (!online) {
      box.append(element("p", { class: "muted" }, "Only an online player can be given items."));
      return box;
    }
    const options = element("datalist", { id: "give-items" });
    const item = element("input", { type: "text", list: "give-items", placeholder: "Item name or id", class: "grow", "aria-label": "Item" });
    const quantity = element("input", { type: "number", min: 1, max: 10000, value: "1", "aria-label": "Quantity", style: "width:6rem" });
    let found = new Map();
    let timer = 0;
    item.addEventListener("input", () => {
      clearTimeout(timer);
      timer = setTimeout(async () => {
        try {
          const answer = await api(`/api/items?q=${encodeURIComponent(item.value)}&limit=30`);
          found = new Map(answer.items.map((row) => [row.id, row]));
          options.replaceChildren(...answer.items.map((row) => element("option", { value: row.id }, `${row.name}${row.tier ? ` · T${row.tier}` : ""}`)));
        } catch {
          // The list stays as it was.
        }
      }, 250);
    });
    box.append(
      options,
      element(
        "div",
        { class: "form-row" },
        item,
        quantity,
        element(
          "button",
          {
            type: "button",
            class: "primary",
            onclick: () => {
              const id = item.value.trim();
              const count = Number(quantity.value);
              if (!id || !Number.isInteger(count) || count < 1) {
                toast("pick an item and a quantity of 1 or more", true);
                return;
              }
              const name = found.get(id)?.name ?? id;
              if (confirm(`Give ${count} × ${name} to this player?`)) act("give", { item: id, quantity: count });
            },
          },
          "Give",
        ),
      ),
    );
    return box;
  }

  // The character's newest chat lines, and a link to all of them on the World chat page.
  function chatSection(character) {
    const list = element("ul", { class: "plain chat-recent" }, element("li", { class: "muted" }, "Loading…"));
    const box = element(
      "div",
      { class: "action-box" },
      element(
        "div",
        { class: "card-head" },
        element("h3", {}, "Recent chat"),
        element("div", { class: "spacer" }),
        element(
          "a",
          {
            href: "#chat",
            onclick: () => sessionStorage.setItem("np-chat-player", JSON.stringify({ id: character.character_id, name: character.name })),
          },
          "All lines in World chat",
        ),
      ),
      list,
    );
    api(`/api/chat?player=${character.character_id}&limit=${RECENT_CHAT}`)
      .then((answer) => {
        list.replaceChildren(
          ...(answer.lines.length
            ? answer.lines.map((line) =>
                element(
                  "li",
                  {},
                  element("span", { class: "muted small", title: new Date(line.at_ms).toLocaleString() }, `${lineTime(line.at_ms)} `),
                  element("span", { class: "badge" }, channelLabel(line.channel)),
                  " ",
                  element("span", { class: "chat-text" }, line.text),
                ),
              )
            : [element("li", { class: "muted" }, `No public chat kept (${answer.retention_days} days).`)]),
        );
      })
      .catch((failure) => {
        list.replaceChildren(element("li", { class: "muted" }, failure.status === 404 ? "The chat log is off." : failure.message));
      });
    return box;
  }

  function teleportSection(online) {
    const box = element("div", { class: "action-box" }, element("h3", {}, "Teleport"));
    if (!online) {
      box.append(element("p", { class: "muted" }, "Only an online player can be teleported."));
      return box;
    }
    const filter = element("input", { type: "search", placeholder: "Filter places", "aria-label": "Filter places" });
    const select = element("select", { "aria-label": "Place", size: 8, class: "places" });
    const x = element("input", { type: "number", step: "any", placeholder: "x (east)", "aria-label": "x" });
    const y = element("input", { type: "number", step: "any", placeholder: "y (north)", "aria-label": "y" });
    const z = element("input", { type: "number", step: "any", placeholder: "z (up), or ground", "aria-label": "z" });
    let chosen = null;
    const fill = () => {
      if (!places) {
        select.replaceChildren(element("option", { disabled: true }, "Loading places…"));
        return;
      }
      const byKey = new Map();
      select.replaceChildren(
        ...placeGroups(places, filter.value).map((group) =>
          element(
            "optgroup",
            { label: group.label },
            ...group.places.map((place) => {
              byKey.set(placeKey(place), place);
              return element("option", { value: placeKey(place) }, place.region ? `${place.name} · ${place.region}` : place.name);
            }),
          ),
        ),
      );
      select.onchange = () => {
        chosen = byKey.get(select.value) || null;
        if (chosen) {
          x.value = chosen.x.toFixed(1);
          y.value = chosen.y.toFixed(1);
          z.value = chosen.z.toFixed(1);
        }
      };
    };
    filter.addEventListener("input", fill);
    for (const input of [x, y, z]) input.addEventListener("input", () => (chosen = null));
    loadPlaces().then(fill);
    fill();
    const go = element(
      "button",
      {
        type: "button",
        class: "primary",
        onclick: () => {
          const point = typedPoint(x.value, y.value, z.value);
          if (!point) {
            toast("x and y must be numbers (z may be empty)", true);
            return;
          }
          const where = chosen ? chosen.name : `${Math.round(point.x)}, ${Math.round(point.y)}${point.z === undefined ? " (ground height)" : `, ${Math.round(point.z)}`}`;
          if (!confirm(`Teleport to ${where}?`)) return;
          act("teleport", { ...point, place: chosen?.name ?? null });
        },
      },
      "Teleport",
    );
    box.append(
      filter,
      select,
      element(
        "div",
        { class: "form-row" },
        x,
        y,
        z,
        element("button", { type: "button", onclick: () => pickOnMap(online, (point) => {
          chosen = null;
          select.value = "";
          x.value = point.x.toFixed(1);
          y.value = point.y.toFixed(1);
          z.value = "";
        }) }, "Pick on map"),
        go,
      ),
      element("p", { class: "muted small" }, "The sim puts the player on the floor within 1 m above or 2 m below z. Leave z empty for the terrain height there (not inside buildings or caves)."),
    );
    return box;
  }

  function moderationSection(character, ban, muted, jailed) {
    const muteLength = element("select", { "aria-label": "Mute length" }, ...MUTE_CHOICES.map((choice) => element("option", { value: String(choice.minutes) }, choice.label)));
    const jailLength = element("select", { "aria-label": "Jail length" }, ...MUTE_CHOICES.map((choice) => element("option", { value: String(choice.minutes) }, choice.label)));
    const reason = element("input", { type: "text", placeholder: "Reason (for the audit log)", maxLength: 500, class: "grow" });
    const length = element("select", { "aria-label": "Ban length" }, ...BAN_CHOICES.map((choice) => element("option", { value: choice.id }, choice.label)));
    const box = element(
      "div",
      { class: "action-box" },
      element("h3", {}, "Kick, ban, mute and jail"),
      element("div", { class: "form-row" }, reason),
      element(
        "div",
        { class: "form-row" },
        element(
          "button",
          {
            type: "button",
            onclick: () => {
              if (confirm(`Kick every character of ${character.name}'s account?`)) act("kick", { reason: reason.value });
            },
          },
          "Kick",
        ),
        length,
        element(
          "button",
          {
            type: "button",
            class: "danger",
            onclick: () => {
              const choice = BAN_CHOICES.find((candidate) => candidate.id === length.value);
              if (confirm(`Ban ${character.name}'s account ${choice.hours ? `for ${choice.label}` : "for good"} and kick it?`)) {
                act("ban", { hours: choice.hours, reason: reason.value });
              }
            },
          },
          "Ban",
        ),
        ban.banned
          ? element(
              "button",
              {
                type: "button",
                onclick: () => {
                  if (confirm(`Lift the ban of ${character.name}'s account?`)) act("unban");
                },
              },
              "Unban",
            )
          : null,
      ),
      element(
        "div",
        { class: "form-row" },
        muteLength,
        element(
          "button",
          {
            type: "button",
            onclick: () => {
              const choice = MUTE_CHOICES.find((candidate) => String(candidate.minutes) === muteLength.value);
              if (confirm(`Mute the chat of ${character.name}'s account for ${choice.label}?`)) act("mute", { minutes: choice.minutes, reason: reason.value });
            },
          },
          "Mute chat",
        ),
        muted
          ? element(
              "button",
              {
                type: "button",
                onclick: () => {
                  if (confirm(`Lift the chat mute of ${character.name}'s account?`)) act("mute", { minutes: 0, reason: reason.value });
                },
              },
              "Unmute",
            )
          : null,
      ),
      element(
        "div",
        { class: "form-row" },
        jailLength,
        element(
          "button",
          {
            type: "button",
            onclick: () => {
              const choice = MUTE_CHOICES.find((candidate) => String(candidate.minutes) === jailLength.value);
              if (confirm(`Jail ${character.name}'s account for ${choice.label}? Its players are moved to the jail at sea and kept there.`)) {
                act("jail", { minutes: choice.minutes, reason: reason.value });
              }
            },
          },
          "Jail",
        ),
        jailed
          ? element(
              "button",
              {
                type: "button",
                onclick: () => {
                  if (confirm(`Lift the jail of ${character.name}'s account? The player stays at sea until teleported.`)) act("jail", { minutes: 0, reason: reason.value });
                },
              },
              "Unjail",
            )
          : null,
      ),
      jailed ? element("p", { class: "muted small" }, "After an unjail, teleport the player to a town (the box above).") : null,
    );
    return box;
  }

  function rankSection(account) {
    const current = account.rank || "";
    const select = element(
      "select",
      { "aria-label": "Game rank" },
      ...RANKS.map((rank) =>
        element("option", { value: rank.id, selected: rank.id === current, disabled: !canChangeRank(user.role, current, rank.id) && rank.id !== current }, rank.label),
      ),
    );
    return element(
      "div",
      { class: "action-box" },
      element("h3", {}, "Game rank"),
      element("p", { class: "muted small" }, "The in-game admin rank of the account (GM commands and the admin site)."),
      element(
        "div",
        { class: "form-row" },
        select,
        element(
          "button",
          {
            type: "button",
            onclick: () => {
              if (select.value === current) return;
              if (confirm(`Change the game rank to ${rankLabel(select.value)}?`)) act("rank", { rank: select.value || null });
            },
          },
          "Save rank",
        ),
      ),
    );
  }

  async function loadPlaces() {
    if (places) return places;
    try {
      places = (await api("/api/places")).places;
    } catch (failure) {
      toast(failure.message, true);
      places = [];
    }
    return places;
  }

  // A dialog with the world map; a click on it gives `done` the point.
  async function pickOnMap(online, done) {
    let index;
    try {
      index = await api("/api/map/index");
    } catch (failure) {
      toast(failure.message, true);
      return;
    }
    const box = element("div", { class: "map-box dialog-map" });
    const note = element("span", { class: "muted" }, "Click where the player should go. Drag to move, wheel to zoom.");
    const dialog = element(
      "dialog",
      { class: "map-dialog" },
      element("div", { class: "card-head" }, element("h2", {}, "Pick a spot"), element("div", { class: "spacer" }), note),
      box,
      element("div", { class: "form-row" }, element("button", { type: "button", onclick: () => dialog.close() }, "Cancel")),
    );
    document.body.append(dialog);
    dialog.showModal();
    const map = createMap(box, {
      index,
      onClick: ({ x, y }) => {
        done({ x, y });
        dialog.close();
      },
    });
    map.setData({ players: [{ name: "", x: online.position[0], y: online.position[1], bot: false }], places: places || [] });
    map.centerOn(online.position[0], online.position[1], 8);
    dialog.addEventListener("close", () => {
      map.destroy();
      dialog.remove();
    });
  }

  const wanted = sessionStorage.getItem("np-open-player");
  if (wanted) {
    sessionStorage.removeItem("np-open-player");
    open(wanted);
  }
  refreshList();
  return () => {
    stopped = true;
    clearTimeout(timer);
  };
}
