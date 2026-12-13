// SPDX-License-Identifier: AGPL-3.0-or-later
// World chat: the public chat lines the panel kept, newest first, with filters by channel, player
// and text. New lines come in every two seconds while "Live" is on; "Load older" pages back.
// A sender's name filters by that character; "Players" opens it there (to mute, kick or ban).
import { api, element, toast } from "./api.js";
import { channelLabel, chatQuery, edges, lineTime, mergeLines } from "./chat-model.js";

const LIVE_EVERY_MS = 2000;
const PAGE = 200;

export function mountChat(root) {
  let lines = [];
  let filters = { channel: "", player: "", playerId: "", playerName: "", text: "" };
  let live = true;
  let timer = 0;
  let stopped = false;
  let olderLeft = true;
  let retentionDays = null;
  // A player sent from the Players page.
  try {
    const sent = JSON.parse(sessionStorage.getItem("np-chat-player") || "null");
    if (sent?.id) filters = { ...filters, playerId: sent.id, playerName: sent.name || sent.id };
  } catch {
    // Nothing usable was sent.
  }
  sessionStorage.removeItem("np-chat-player");

  const banner = element("div", { class: "banner warn hidden" });
  const channel = element("select", { "aria-label": "Channel" }, element("option", { value: "" }, "All channels"));
  const player = element("input", { type: "search", placeholder: "Player name", "aria-label": "Player name" });
  const text = element("input", { type: "search", placeholder: "Text", "aria-label": "Text", class: "grow" });
  const liveBox = element("input", {
    type: "checkbox",
    checked: true,
    onchange: (event) => {
      live = event.target.checked;
      if (live) poll();
      else clearTimeout(timer);
    },
  });
  const chip = element("span", { class: "chip hidden" });
  const note = element("span", { class: "muted" });
  const tbody = element("tbody");
  const older = element("button", { type: "button", onclick: loadOlder }, "Load older");

  const form = element(
    "form",
    {
      class: "form-row",
      onsubmit: (event) => {
        event.preventDefault();
        filters = { ...filters, channel: channel.value, player: player.value, text: text.value };
        if (player.value.trim()) filters = { ...filters, playerId: "", playerName: "" };
        reload();
      },
    },
    channel,
    player,
    text,
    element("button", { type: "submit", class: "primary" }, "Search"),
    element("label", { class: "check" }, liveBox, "Live"),
  );

  root.append(
    element("h1", {}, "World chat"),
    banner,
    element("div", { class: "card" }, form, element("div", { class: "card-head" }, chip, element("div", { class: "spacer" }), note)),
    element(
      "div",
      { class: "card" },
      element(
        "table",
        { class: "chat-table" },
        element(
          "thead",
          {},
          element(
            "tr",
            {},
            element("th", {}, "Time"),
            element("th", {}, "Channel"),
            element("th", {}, "Player"),
            element("th", {}, "Line"),
            element("th", {}, "Sim"),
          ),
        ),
        tbody,
      ),
      element("div", { class: "form-row" }, older),
    ),
  );

  function pickPlayer(line) {
    filters = { ...filters, playerId: line.character_id, playerName: line.name || line.character_id, player: "" };
    player.value = "";
    reload();
  }

  function renderChip() {
    if (!filters.playerId) {
      chip.classList.add("hidden");
      return;
    }
    chip.replaceChildren(
      `Player: ${filters.playerName}`,
      element(
        "button",
        {
          type: "button",
          class: "link",
          "aria-label": "Clear the player filter",
          onclick: () => {
            filters = { ...filters, playerId: "", playerName: "" };
            reload();
          },
        },
        "×",
      ),
    );
    chip.classList.remove("hidden");
  }

  function render() {
    renderChip();
    note.textContent = `${lines.length} line${lines.length === 1 ? "" : "s"} shown${retentionDays ? ` · kept ${retentionDays} days` : ""}`;
    older.disabled = !olderLeft || !lines.length;
    if (!lines.length) {
      tbody.replaceChildren(element("tr", {}, element("td", { colspan: 5, class: "muted" }, "No chat lines match.")));
      return;
    }
    tbody.replaceChildren(
      ...lines.map((line) =>
        element(
          "tr",
          {},
          element("td", { class: "nowrap muted", title: new Date(line.at_ms).toLocaleString() }, lineTime(line.at_ms)),
          element("td", { class: "nowrap" }, element("span", { class: `badge channel-${line.channel}` }, channelLabel(line.channel))),
          element(
            "td",
            { class: "nowrap" },
            element(
              "a",
              {
                href: "#chat",
                title: "Only this player's lines",
                onclick: (event) => {
                  event.preventDefault();
                  pickPlayer(line);
                },
              },
              line.name || "(unknown)",
            ),
            " ",
            element(
              "a",
              {
                href: "#players",
                class: "muted small",
                title: "Open in Players (mute, kick, ban)",
                onclick: () => sessionStorage.setItem("np-open-player", line.character_id),
              },
              "Players",
            ),
          ),
          element("td", { class: "chat-text" }, line.text),
          element("td", { class: "nowrap muted small" }, line.sim),
        ),
      ),
    );
  }

  async function read(extra) {
    const answer = await api(`/api/chat${chatQuery(filters, extra)}`);
    banner.classList.add("hidden");
    retentionDays = answer.retention_days;
    if (channel.options.length === 1) {
      channel.append(...answer.channels.map((name) => element("option", { value: name }, channelLabel(name))));
      channel.value = filters.channel;
    }
    return answer.lines;
  }

  function failed(failure) {
    if (failure.status === 401) return;
    if (failure.status === 404) {
      banner.textContent = "The chat log is off: add a [chat] section (and [players]) to config/np-panel.toml.";
      banner.classList.remove("hidden");
    } else {
      toast(failure.message, true);
    }
  }

  async function reload() {
    clearTimeout(timer);
    try {
      lines = await read({ limit: PAGE });
      olderLeft = lines.length === PAGE;
      render();
    } catch (failure) {
      failed(failure);
    }
    if (live && !stopped) timer = setTimeout(poll, LIVE_EVERY_MS);
  }

  async function poll() {
    clearTimeout(timer);
    try {
      const fresh = await read({ after: edges(lines).newest, limit: PAGE });
      if (fresh.length) {
        lines = mergeLines(lines, fresh);
        render();
      }
    } catch (failure) {
      failed(failure);
    }
    if (live && !stopped) timer = setTimeout(poll, LIVE_EVERY_MS);
  }

  async function loadOlder() {
    try {
      const page = await read({ before: edges(lines).oldest, limit: PAGE });
      olderLeft = page.length === PAGE;
      lines = mergeLines(lines, page);
      render();
    } catch (failure) {
      failed(failure);
    }
  }

  reload();
  return () => {
    stopped = true;
    clearTimeout(timer);
  };
}
