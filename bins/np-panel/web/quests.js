// SPDX-License-Identifier: AGPL-3.0-or-later
// Quests: the quest catalog (search by title, type and level), a quest's card (texts, rewards,
// the quests before and after it, its task tree), and starting, resetting or finishing it for an
// online player.
import { api, atLeast, element, toast } from "./api.js";
import { factsText, levelText, questsQuery, taskRows } from "./quests-model.js";

const PAGE = 100;
const TEXT_LABELS = {
  description: "Description",
  proposal: "Offer",
  player_prompt: "Player",
  acceptance: "On accept",
  in_progress: "In progress",
  completion: "On turn-in",
};

export function mountQuests(root, user) {
  const canModerate = atLeast(user, "moderator");
  const isAdmin = atLeast(user, "admin");
  let filters = { text: "", type: "", minLevel: "", maxLevel: "" };
  let quests = [];
  let total = 0;
  let selected = null;

  const banner = element("div", { class: "banner warn hidden" });
  const text = element("input", { type: "search", placeholder: "Title or id", "aria-label": "Title or id", class: "grow" });
  const type = element("select", { "aria-label": "Quest type" }, element("option", { value: "" }, "All types"));
  const minLevel = element("input", { type: "number", min: 0, max: 65, placeholder: "Level from", "aria-label": "Level from", style: "width:7rem" });
  const maxLevel = element("input", { type: "number", min: 0, max: 65, placeholder: "Level to", "aria-label": "Level to", style: "width:7rem" });
  const note = element("span", { class: "muted" });
  const body = element("tbody");
  const more = element("button", { type: "button", onclick: () => search(true) }, "More");
  const card = element("div", { class: "card item-card" }, element("p", { class: "muted" }, "Pick a quest."));

  const form = element(
    "form",
    {
      class: "form-row",
      onsubmit: (event) => {
        event.preventDefault();
        filters = { text: text.value, type: type.value, minLevel: minLevel.value, maxLevel: maxLevel.value };
        search(false);
      },
    },
    text,
    type,
    minLevel,
    maxLevel,
    element("button", { type: "submit", class: "primary" }, "Search"),
  );
  type.addEventListener("change", () => form.requestSubmit());

  root.append(
    element("h1", {}, "Quests"),
    banner,
    element(
      "div",
      { class: "items-layout" },
      element(
        "div",
        { class: "card" },
        form,
        element("div", { class: "card-head" }, element("div", { class: "spacer" }), note),
        element(
          "table",
          { class: "clickable quest-table" },
          element("thead", {}, element("tr", {}, element("th", {}, "Quest"), element("th", {}, "Type"), element("th", {}, "Level"))),
          body,
        ),
        element("div", { class: "form-row" }, more),
      ),
      card,
    ),
  );

  async function search(append) {
    try {
      const answer = await api(`/api/quests${questsQuery({ ...filters, offset: append ? quests.length : 0, limit: PAGE })}`);
      banner.classList.add("hidden");
      if (type.options.length === 1) {
        type.append(...Object.entries(answer.types).map(([name, count]) => element("option", { value: name }, `${name || "(none)"} · ${count}`)));
        type.value = filters.type;
      }
      quests = append ? [...quests, ...answer.quests] : answer.quests;
      total = answer.total;
      renderList();
    } catch (failure) {
      if (failure.status === 401) return;
      banner.textContent =
        failure.status === 404 ? "The Quests page is off: add an [items] section to config/np-panel.toml." : failure.message;
      banner.classList.remove("hidden");
      if (failure.status === 503) setTimeout(() => search(false), 3000);
    }
  }

  function renderList() {
    note.textContent = `${total} quest${total === 1 ? "" : "s"}${quests.length < total ? ` · ${quests.length} shown` : ""}`;
    more.disabled = quests.length >= total;
    if (!quests.length) {
      body.replaceChildren(element("tr", {}, element("td", { colspan: 3, class: "muted" }, "No quests match.")));
      return;
    }
    body.replaceChildren(
      ...quests.map((quest) =>
        element(
          "tr",
          { class: selected === quest.id ? "selected" : "", tabindex: 0, onclick: () => open(quest.id), onkeydown: (event) => { if (event.key === "Enter") open(quest.id); } },
          element(
            "td",
            {},
            element("div", {}, quest.title, quest.repeatable ? element("span", { class: "badge" }, "repeatable") : null),
            element("code", { class: "small muted" }, quest.id),
          ),
          element("td", {}, quest.type),
          element("td", {}, quest.required_level ?? ""),
        ),
      ),
    );
  }

  async function open(id) {
    selected = id;
    renderList();
    try {
      renderCard(await api(`/api/quests/${encodeURIComponent(id)}`));
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  function questLinks(label, list) {
    if (!list.length) return null;
    return element(
      "p",
      {},
      element("strong", {}, `${label}: `),
      ...list.flatMap((quest, index) => [
        index ? ", " : "",
        element("button", { type: "button", class: "link", onclick: () => open(quest.id) }, quest.title),
      ]),
    );
  }

  function renderCard(info) {
    const { quest } = info;
    const facts = [
      ["Type", quest.type],
      ["Level", levelText(quest)],
      ["Arc", quest.arc],
      ["Turn in to", info.npc ? `${info.npc.name || info.npc.id}` : null],
      ["Item reward", info.item_reward ? `${info.item_reward.quantity} × ${info.item_reward.name || info.item_reward.id}` : null],
      ["Reward", info.reward],
      ["Sets achievement", info.achievement],
      ["Needs achievement", info.required_achievement],
    ].filter(([, value]) => value);
    const tasks = taskRows(info.tasks);
    const parts = [
      element("h2", {}, quest.title),
      element(
        "div",
        { class: "form-row" },
        element("span", { class: "badge" }, quest.type),
        quest.repeatable ? element("span", { class: "badge" }, "repeatable") : null,
        element("code", { class: "small" }, quest.id),
      ),
      element("dl", { class: "facts" }, ...facts.flatMap(([label, value]) => [element("dt", {}, label), element("dd", {}, String(value))])),
      questLinks("Before", info.before),
      questLinks("After", info.after),
      ...Object.keys(TEXT_LABELS).filter((name) => info.texts[name]).map((name) => [name, info.texts[name]]).map(([name, value]) =>
        element("div", { class: "quest-text" }, element("h3", {}, TEXT_LABELS[name] || name), element("p", {}, value)),
      ),
      element("h3", {}, `Tasks (${tasks.length})`),
      element(
        "ul",
        { class: "plain task-tree" },
        ...tasks.map(({ depth, node }) =>
          element(
            "li",
            { style: `padding-left:${depth * 1.1}rem` },
            element("span", { class: "badge" }, node.type || "missing"),
            " ",
            node.text ? element("span", {}, node.text) : element("code", { class: "small" }, node.id),
            node.repeat ? element("span", { class: "muted small" }, " (shown above)") : null,
            node.facts.length ? element("div", { class: "muted small" }, factsText(node.facts)) : null,
          ),
        ),
      ),
      element(
        "details",
        {},
        element("summary", {}, `All ${Object.keys(info.fields).length} fields`),
        element(
          "dl",
          { class: "facts small" },
          ...Object.entries(info.fields).flatMap(([name, value]) => [element("dt", {}, name), element("dd", {}, typeof value === "object" ? JSON.stringify(value) : String(value))]),
        ),
      ),
    ];
    if (canModerate) parts.push(playerBox(quest));
    card.replaceChildren(...parts.filter(Boolean));
  }

  // Starts, resets or (admins) finishes the quest for a player online now.
  function playerBox(quest) {
    const box = element("div", { class: "action-box" }, element("h3", {}, "For a player"));
    const who = element("select", { "aria-label": "Player", class: "grow" }, element("option", { value: "" }, "Loading players online..."));
    const send = async (action, question) => {
      const id = who.value;
      if (!id) {
        toast("pick a player", true);
        return;
      }
      const name = who.selectedOptions[0].textContent;
      if (!confirm(question.replace("{player}", name))) return;
      try {
        await api(`/api/players/${id}/quest`, { method: "POST", body: { action, objective: quest.id } });
        toast(`${action} ${quest.title}: done for ${name}`);
      } catch (failure) {
        toast(failure.message, true);
      }
    };
    box.append(
      element(
        "div",
        { class: "form-row" },
        who,
        element("button", { type: "button", onclick: () => send("start", `Start "${quest.title}" for {player}?`) }, "Start"),
        element("button", { type: "button", onclick: () => send("reset", `Reset "${quest.title}" for {player}? Its progress, done mark and achievements go.`) }, "Reset"),
        isAdmin
          ? element("button", { type: "button", class: "danger", onclick: () => send("finish", `Finish "${quest.title}" for {player}? They get its rewards.`) }, "Finish")
          : null,
      ),
      element("p", { class: "muted small" }, "Start runs only when the player has no such quest running (a done quest only when repeatable)."),
    );
    api("/api/players")
      .then((answer) => {
        const online = answer.players.filter((player) => player.online && !player.online.bot);
        who.replaceChildren(
          element("option", { value: "" }, online.length ? "Pick a player" : "Nobody is online"),
          ...online.map((player) => element("option", { value: player.character.character_id }, player.character.name)),
        );
      })
      .catch(() => who.replaceChildren(element("option", { value: "" }, "Players are off")));
    return box;
  }

  search(false);
}
