// SPDX-License-Identifier: AGPL-3.0-or-later
// Bots (moderators read, admins run): test bots in the live world, in batches of three kinds:
// Walk (back and forth at a swarm start), Hunt (the mobs near a hunt start) and Gather (the
// nodes near where they enter the world). Each batch is one old-client-bot process on the
// server and runs until it is stopped. The page refreshes every 2 seconds.
import { api, atLeast, element, toast } from "./api.js";
import { batchLetters, batchStateClass, batchStateText, runningFor, sizeChoices } from "./bots-model.js";
import { lineTime } from "./chat-model.js";

const REFRESH_MS = 2000;
// Bigger batches ask before they start.
const CONFIRM_FROM = 100;

export function mountBots(root, user) {
  const canRun = atLeast(user, "admin");
  let timer = 0;
  let stopped = false;
  // The kind of the next batch; the choice is built once, so the refresh keeps it.
  let mode = "swarm";
  let modeIds = "";
  const titles = new Map();
  // The newest answer, drawn again when the kind changes.
  let lastState = null;
  const prefixes = new Map();

  const status = element("div", { class: "banner warn hidden" });
  const tiles = element("div", { class: "tiles" });
  const modeRow = element("div", { class: "form-row", role: "radiogroup", "aria-label": "Kind of bots" });
  const modeNote = element("p", { class: "muted small" });
  const startRow = element("div", { class: "form-row" });
  const batchBody = element("tbody");
  const stopAll = element(
    "button",
    {
      type: "button",
      class: "danger",
      onclick: async () => {
        if (!confirm("Stop every bot batch?")) return;
        try {
          const answer = await api("/api/bots/stop-all", { method: "POST" });
          toast(`stopping ${answer.batches} ${answer.batches === 1 ? "batch" : "batches"}`);
          refresh();
        } catch (failure) {
          toast(failure.message, true);
        }
      },
    },
    "Stop all",
  );
  const eventList = element("ul", { class: "plain event-lines" });

  root.append(
    element("h1", {}, "Bots"),
    status,
    tiles,
    canRun
      ? element(
          "section",
          { class: "card" },
          element("h2", {}, "Start a batch"),
          element(
            "p",
            { class: "muted small" },
            "Each batch is one bot process on the server and runs until you stop it. A new bot character leaves the tutorial first and enters the world on a start beach. Within a kind, a batch waits until the one before it has logged all its bots in.",
          ),
          modeRow,
          modeNote,
          startRow,
        )
      : null,
    element(
      "section",
      { class: "card" },
      element("div", { class: "card-head" }, element("h2", {}, "Batches"), element("div", { class: "spacer" }), canRun ? stopAll : null),
      element(
        "table",
        {},
        element(
          "thead",
          {},
          element("tr", {}, element("th", {}, "Kind"), element("th", {}, "Batch"), element("th", {}, "Bots"), element("th", {}, "State"), element("th", {}, "For"), canRun ? element("th", {}, "") : null),
        ),
        batchBody,
      ),
    ),
    element("section", { class: "card" }, element("h2", {}, "Batch events"), eventList),
  );

  function tile(label, value, note) {
    return element("div", { class: "tile" }, element("div", { class: "tile-label" }, label), element("div", { class: "tile-value" }, value), note ? element("div", { class: "tile-note" }, note) : null);
  }

  // What each kind of bot does, under the choice.
  const MODE_NOTES = {
    swarm: "Walk: the bots walk to the swarm start nearest them and back and forth across it, holding block now and then.",
    hunt: "Hunt: the bots go after the mobs they see, or wait at the hunt start nearest them; a bot that dies respawns and goes on.",
    gather: "Gather: the bots walk to the gather nodes near where they enter the world and gather them with their starter tools.",
  };

  function renderModes(modes) {
    const ids = modes.map((each) => each.id).join(",");
    for (const each of modes) {
      titles.set(each.id, each.title);
      prefixes.set(each.id, each.prefix);
    }
    if (!modes.some((each) => each.id === mode)) mode = modes[0]?.id ?? "swarm";
    if (ids !== modeIds) {
      modeIds = ids;
      modeRow.replaceChildren(
        ...modes.map((each) =>
          element(
            "label",
            { class: "check" },
            element("input", {
              type: "radio",
              name: "bot-mode",
              value: each.id,
              checked: each.id === mode,
              onchange: () => {
                mode = each.id;
                if (lastState) render(lastState);
              },
            }),
            ` ${each.title}`,
          ),
        ),
      );
    }
    modeRow.classList.toggle("hidden", modes.length < 2);
    modeNote.textContent = MODE_NOTES[mode] ?? "";
  }

  function render(state) {
    lastState = state;
    const now = Date.now();
    renderModes(state.modes ?? []);
    const maxBatch = (state.modes ?? []).find((each) => each.id === mode)?.max_batch ?? null;
    tiles.replaceChildren(
      tile(
        "Bots in the world",
        String(state.online),
        (state.modes ?? []).length > 1 ? state.modes.map((each) => `${each.title} ${each.online}`).join(" · ") : "this panel's bots online now",
      ),
      tile("Bots asked for", String(state.asked), `of at most ${state.max_bots.toLocaleString()}`),
      tile("Batches", String(state.batches.length)),
    );
    startRow.replaceChildren(
      ...sizeChoices(state.sizes, state.asked, state.max_bots).map(({ size, fits }) => {
        const tooBig = maxBatch !== null && size > maxBatch;
        return element(
          "button",
          {
            type: "button",
            disabled: !fits || tooBig,
            title: tooBig
              ? `A ${titles.get(mode) ?? mode} batch holds at most ${maxBatch} bots`
              : fits
                ? `Start ${size} ${size === 1 ? "bot" : "bots"}`
                : `Past the limit of ${state.max_bots.toLocaleString()} bots`,
            onclick: () => start(size),
          },
          `+ ${size.toLocaleString()} ${size === 1 ? "bot" : "bots"}`,
        );
      }),
    );
    batchBody.replaceChildren(
      ...(state.batches.length
        ? state.batches.map((batch) =>
            element(
              "tr",
              {},
              element("td", {}, titles.get(batch.mode) ?? batch.mode),
              element("td", {}, `${batch.batch} · ${prefixes.get(batch.mode) ?? ""}${batchLetters(batch.batch)}…`),
              element("td", {}, batch.size.toLocaleString()),
              element("td", {}, element("span", { class: `badge ${batchStateClass(batch.state)}` }, batchStateText(batch.state))),
              element("td", {}, runningFor(batch.started_ms, now)),
              canRun
                ? element(
                    "td",
                    {},
                    batch.state === "stopping"
                      ? null
                      : element("button", { type: "button", onclick: () => stop(batch.mode, batch.batch) }, batch.state === "waiting" ? "Cancel" : "Stop"),
                  )
                : null,
            ),
          )
        : [element("tr", {}, element("td", { colspan: canRun ? 6 : 5, class: "muted" }, "No batch runs."))]),
    );
    stopAll.disabled = state.batches.length === 0;
    eventList.replaceChildren(
      ...(state.events.length
        ? [...state.events].reverse().map((event) => element("li", {}, element("span", { class: "muted" }, `${lineTime(event.time_ms, now)}  `), event.text))
        : [element("li", { class: "muted" }, "No batch events yet.")]),
    );
  }

  async function start(size) {
    const title = titles.get(mode) ?? mode;
    if (size >= CONFIRM_FROM && !confirm(`Start ${size.toLocaleString()} ${title} bots in the live world?`)) return;
    try {
      const answer = await api("/api/bots", { method: "POST", body: { size, mode } });
      toast(`${title} batch ${answer.batch.batch}: ${batchStateText(answer.batch.state)}`);
      refresh();
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  async function stop(kind, batch) {
    try {
      await api(`/api/bots/${encodeURIComponent(kind)}/${batch}/stop`, { method: "POST" });
      toast(`${titles.get(kind) ?? kind} batch ${batch} stopping`);
      refresh();
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  async function refresh() {
    clearTimeout(timer);
    try {
      const state = await api("/api/bots");
      status.classList.add("hidden");
      render(state);
    } catch (failure) {
      if (failure.status === 401) return;
      status.textContent = failure.message;
      status.classList.remove("hidden");
    }
    if (!stopped) timer = setTimeout(refresh, REFRESH_MS);
  }

  refresh();
  return () => {
    stopped = true;
    clearTimeout(timer);
  };
}
