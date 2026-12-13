// SPDX-License-Identifier: AGPL-3.0-or-later
// The planned restart card of the console: a countdown with warnings to the players in the
// game, then restart-world; admins plan and cancel it.
import { api, atLeast, element, toast } from "./api.js";
import { RESTART_CHOICES, countdownText } from "./console-model.js";

const REFRESH_MS = 5000;

// The card, and a function that stops its timers.
export function restartPlanCard(user) {
  const canControl = atLeast(user, "admin");
  let plan = null;
  let drawn = false;
  const body = element("div");
  const card = element("section", { class: "card restart-plan" }, element("div", { class: "card-head" }, element("h2", {}, "Planned restart")), body);

  async function refresh() {
    try {
      const next = (await api("/api/console/restart-plan")).plan;
      const changed = (next?.id ?? 0) !== (plan?.id ?? 0) || !drawn;
      plan = next;
      if (changed) render();
    } catch (failure) {
      if (failure.status === 404) card.classList.add("hidden");
    }
  }

  function render() {
    drawn = true;
    if (plan) {
      const left = plan.at_ms - Date.now();
      body.replaceChildren(
        element(
          "div",
          { class: "form-row" },
          element("strong", { class: "countdown" }, countdownText(left)),
          element("span", {}, `until the world restarts (at ${new Date(plan.at_ms).toLocaleTimeString()}), planned by ${plan.by}.`),
          element("span", { class: "spacer" }),
          canControl
            ? element(
                "button",
                {
                  type: "button",
                  class: "danger",
                  onclick: async () => {
                    if (!confirm("Call off the planned restart? The players are told.")) return;
                    try {
                      await api("/api/console/restart-plan/cancel", { method: "POST" });
                      toast("planned restart called off");
                      refresh();
                    } catch (failure) {
                      toast(failure.message, true);
                    }
                  },
                },
                "Cancel",
              )
            : null,
        ),
        plan.message ? element("p", { class: "muted small" }, `Message: ${plan.message}`) : null,
        element("p", { class: "muted small" }, "The players get a warning at the start and at 60, 30, 15, 10, 5, 2 and 1 minutes. A panel restart drops the plan."),
      );
      return;
    }
    if (!canControl) {
      body.replaceChildren(element("p", { class: "muted" }, "No restart is planned."));
      return;
    }
    const minutes = element("select", { "aria-label": "Countdown" }, ...RESTART_CHOICES.map((value) => element("option", { value: String(value) }, value === 1 ? "in 1 minute" : `in ${value} minutes`)));
    minutes.value = "10";
    const message = element("input", { type: "text", maxLength: 200, placeholder: "Extra text for the warnings (optional)", class: "grow" });
    body.replaceChildren(
      element(
        "div",
        { class: "form-row" },
        minutes,
        message,
        element(
          "button",
          {
            type: "button",
            class: "primary",
            onclick: async () => {
              if (!confirm(`Restart the world ${minutes.selectedOptions[0].textContent}? The players are warned until then.`)) return;
              try {
                plan = (await api("/api/console/restart-plan", { method: "POST", body: { minutes: Number(minutes.value), message: message.value } })).plan;
                toast("restart planned; the players are warned");
                render();
              } catch (failure) {
                toast(failure.message, true);
              }
            },
          },
          "Plan restart",
        ),
      ),
      element("p", { class: "muted small" }, 'Each player online sees "A staff member warns you: the world restarts in 10 minutes." and your text.'),
    );
  }

  refresh();
  const timers = [setInterval(refresh, REFRESH_MS), setInterval(() => plan && render(), 1000)];
  return { card, stop: () => timers.forEach(clearInterval) };
}
