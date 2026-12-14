// SPDX-License-Identifier: AGPL-3.0-or-later
// Bots (moderators read, admins run): test bots in the live world, in batches. Each batch is one
// `nw-testclient swarm` process on the server; its bots log in at the swarm start position and
// walk back and forth there until the batch is stopped. The page refreshes every 2 seconds.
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
  let prefix = "Npbot";

  const status = element("div", { class: "banner warn hidden" });
  const tiles = element("div", { class: "tiles" });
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
            "Each batch is one test client process on the server. Its bots log in at the swarm start position of the test client config and walk back and forth there until you stop the batch. A batch waits until the one before it has logged all its bots in.",
          ),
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
          element("tr", {}, element("th", {}, "Batch"), element("th", {}, "Bots"), element("th", {}, "State"), element("th", {}, "For"), canRun ? element("th", {}, "") : null),
        ),
        batchBody,
      ),
    ),
    element("section", { class: "card" }, element("h2", {}, "Batch events"), eventList),
  );

  function tile(label, value, note) {
    return element("div", { class: "tile" }, element("div", { class: "tile-label" }, label), element("div", { class: "tile-value" }, value), note ? element("div", { class: "tile-note" }, note) : null);
  }

  function render(state) {
    const now = Date.now();
    tiles.replaceChildren(
      tile("Bots in the world", String(state.online), "this panel's bots online now"),
      tile("Bots asked for", String(state.asked), `of at most ${state.max_bots}`),
      tile("Batches", String(state.batches.length)),
    );
    startRow.replaceChildren(
      ...sizeChoices(state.sizes, state.asked, state.max_bots).map(({ size, fits }) =>
        element(
          "button",
          {
            type: "button",
            disabled: !fits,
            title: fits ? `Start ${size} ${size === 1 ? "bot" : "bots"}` : `Past the limit of ${state.max_bots} bots`,
            onclick: () => start(size),
          },
          `+ ${size.toLocaleString()} ${size === 1 ? "bot" : "bots"}`,
        ),
      ),
    );
    batchBody.replaceChildren(
      ...(state.batches.length
        ? state.batches.map((batch) =>
            element(
              "tr",
              {},
              element("td", {}, `${batch.batch} · ${prefix}${batchLetters(batch.batch)}…`),
              element("td", {}, batch.size.toLocaleString()),
              element("td", {}, element("span", { class: `badge ${batchStateClass(batch.state)}` }, batchStateText(batch.state))),
              element("td", {}, runningFor(batch.started_ms, now)),
              canRun
                ? element(
                    "td",
                    {},
                    batch.state === "stopping"
                      ? null
                      : element("button", { type: "button", onclick: () => stop(batch.batch) }, batch.state === "waiting" ? "Cancel" : "Stop"),
                  )
                : null,
            ),
          )
        : [element("tr", {}, element("td", { colspan: canRun ? 5 : 4, class: "muted" }, "No batch runs."))]),
    );
    stopAll.disabled = state.batches.length === 0;
    eventList.replaceChildren(
      ...(state.events.length
        ? [...state.events].reverse().map((event) => element("li", {}, element("span", { class: "muted" }, `${lineTime(event.time_ms, now)}  `), event.text))
        : [element("li", { class: "muted" }, "No batch events yet.")]),
    );
  }

  async function start(size) {
    if (size >= CONFIRM_FROM && !confirm(`Start ${size.toLocaleString()} bots in the live world?`)) return;
    try {
      const answer = await api("/api/bots", { method: "POST", body: { size } });
      toast(`batch ${answer.batch.batch}: ${batchStateText(answer.batch.state)}`);
      refresh();
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  async function stop(batch) {
    try {
      await api(`/api/bots/${batch}/stop`, { method: "POST" });
      toast(`batch ${batch} stopping`);
      refresh();
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  async function refresh() {
    clearTimeout(timer);
    try {
      const state = await api("/api/bots");
      prefix = state.prefix ?? prefix;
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
