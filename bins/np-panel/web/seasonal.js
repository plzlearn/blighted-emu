// SPDX-License-Identifier: AGPL-3.0-or-later
// The seasonal events card of the console: each event of the edge config's [seasonal_events]
// (Winter Convergence is EventWinter), on or off. Admins switch it; edge-http and the world read
// it as they start, so the card says which restarts are still due.
import { api, atLeast, element, toast } from "./api.js";

const REFRESH_MS = 10000;
const NAMES = { EventWinter: "Winter Convergence" };
// The event offered when the edge config lists none.
const OFFERED = ["EventWinter"];

// The card, and a function that stops its timer.
export function seasonalCard(user) {
  const canControl = atLeast(user, "admin");
  const body = element("div");
  const card = element(
    "section",
    { class: "card seasonal" },
    element("div", { class: "card-head" }, element("h2", {}, "Seasonal events")),
    body,
  );

  async function switchEvent(schedule, enabled) {
    const name = NAMES[schedule] ?? schedule;
    const question = `Turn ${name} ${enabled ? "on" : "off"}? This writes the edge config; it takes effect when you restart edge and the world.`;
    if (!confirm(question)) return;
    try {
      await api("/api/console/seasonal", { method: "POST", body: { schedule, enabled } });
      toast(`${name} turned ${enabled ? "on" : "off"}: restart edge and the world to apply`);
      refresh();
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  function render(view) {
    const events = [...view.events];
    for (const schedule of OFFERED) {
      if (!events.some((event) => event.schedule === schedule)) {
        events.push({ schedule, enabled: null });
      }
    }
    const rows = events.map((event) => {
      const name = NAMES[event.schedule] ?? event.schedule;
      const state =
        event.enabled === null
          ? "not set (the remote config files' dates apply)"
          : event.enabled
            ? event.start
              ? `on, ${event.start} to ${event.end} UTC`
              : "on"
            : "off";
      return element(
        "div",
        { class: "form-row" },
        element("strong", {}, name),
        element("span", { class: "muted" }, state),
        event.world_layer ? element("span", { class: "muted small" }, `world layer: ${event.world_layer}`) : null,
        element("span", { class: "spacer" }),
        canControl
          ? element(
              "button",
              {
                type: "button",
                class: event.enabled ? "danger" : "primary",
                onclick: () => switchEvent(event.schedule, !event.enabled),
              },
              event.enabled ? "Turn off" : "Turn on",
            )
          : null,
      );
    });
    const due = [];
    if (view.restart?.edge) due.push("edge");
    if (view.restart?.world) due.push("the world");
    body.replaceChildren(
      view.error ? element("div", { class: "banner warn" }, view.error) : null,
      ...rows,
      due.length
        ? element("div", { class: "banner warn" }, `The edge config changed after ${due.join(" and ")} started: restart ${due.join(" and ")} to apply it.`)
        : null,
      element(
        "p",
        { class: "muted small" },
        "Follows the switch: the event's schedule in the game's remote config, the open world's event content and solids, and the event's world layer. The event's client files come with each player's launcher.",
      ),
    );
  }

  async function refresh() {
    try {
      render(await api("/api/console/seasonal"));
      card.classList.remove("hidden");
    } catch (failure) {
      if (failure.status === 404) card.classList.add("hidden");
    }
  }

  refresh();
  const timer = setInterval(refresh, REFRESH_MS);
  return { card, stop: () => clearInterval(timer) };
}
