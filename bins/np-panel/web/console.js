// SPDX-License-Identifier: AGPL-3.0-or-later
// The server console: the servers with start, stop and restart, the events, and a live log.
import { api, atLeast, element, toast } from "./api.js";
import { restartPlanCard } from "./restart-plan.js";
import { seasonalCard } from "./seasonal.js";
import {
  LEVELS,
  appendLines,
  confirmText,
  filterLines,
  formatBytes,
  formatClock,
  formatPercent,
  formatUptime,
  restartable,
} from "./console-model.js";

const STATE_EVERY_MS = 2000;
const EVENTS_EVERY_MS = 2000;
const TAIL_LINES = 1000;

export function mountConsole(root, user) {
  const canControl = atLeast(user, "admin");
  const timers = [];
  let stream = null;
  let lastEvent = 0;
  let lines = [];
  let paused = false;
  const shownLevels = new Set(["error", "warn", "info"]);

  // Servers

  const banner = element("div", { class: "banner warn hidden" });
  const tbody = element("tbody");
  const controls = element("div", { class: "form-row" });
  const commandButton = (label, action, extra = {}) =>
    element("button", { type: "button", onclick: () => send(action), ...extra }, label);
  if (canControl) {
    controls.append(
      commandButton("Start", "start", { class: "primary" }),
      commandButton("Restart all", "restart"),
      commandButton("Restart world", "restart-world"),
      commandButton("Stop all", "stop", { class: "danger" }),
    );
  }
  const busy = element("span", { class: "muted" });

  async function send(action, program) {
    const question = confirmText(action, program);
    if (question && !confirm(question)) return;
    try {
      const body = program ? { action, program } : { action };
      await api("/api/console/command", { method: "POST", body });
      toast(program ? `${action} ${program} sent` : `${action} sent`);
      refreshState();
      refreshEvents();
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  function renderState(view) {
    banner.classList.toggle("hidden", view.control);
    banner.textContent = view.control
      ? ""
      : "No live stack control: the servers do not run under scripts/live-stack.sh, so they cannot be started or stopped from here.";
    busy.textContent = view.busy ? `Running: ${view.busy}` : view.running ? "Stack up" : "Stack stopped";
    for (const button of controls.querySelectorAll("button")) button.disabled = !view.control || Boolean(view.busy);
    tbody.replaceChildren(
      ...view.programs.map((program) =>
        element(
          "tr",
          {},
          element("td", {}, element("span", { class: `dot ${program.running ? "up" : "down"}` }), program.name),
          element("td", { class: "num" }, program.pid ?? "–"),
          element("td", { class: "num" }, formatUptime(program.uptime_s)),
          element("td", { class: "num" }, formatPercent(program.cpu_percent)),
          element("td", { class: "num" }, formatBytes(program.memory_bytes)),
          element(
            "td",
            { class: "num" },
            canControl && restartable(program.name)
              ? element(
                  "button",
                  {
                    type: "button",
                    class: "small",
                    disabled: !view.control || Boolean(view.busy),
                    onclick: () => send("restart", program.name),
                  },
                  "Restart",
                )
              : null,
          ),
        ),
      ),
    );
    if (view.programs.length === 0) {
      tbody.append(element("tr", {}, element("td", { colSpan: 6, class: "muted" }, "No state file yet.")));
    }
  }

  async function refreshState() {
    try {
      renderState(await api("/api/console/state"));
    } catch (failure) {
      banner.classList.remove("hidden");
      banner.textContent = failure.message;
    }
  }

  // Events

  const eventList = element("div", { class: "events" });

  async function refreshEvents() {
    try {
      const answer = await api(`/api/console/events?after=${lastEvent}`);
      for (const event of answer.events) {
        const kind = event.kind === "panel" || event.kind === "control" ? event.kind : event.level;
        eventList.prepend(
          element(
            "div",
            { class: `event ${kind} ${event.level}` },
            element("time", {}, formatClock(event.at_ms)),
            element("span", { class: "text" }, event.text),
          ),
        );
        lastEvent = Math.max(lastEvent, event.seq);
      }
      while (eventList.childElementCount > 500) eventList.lastElementChild.remove();
      if (!eventList.childElementCount) {
        eventList.replaceChildren(element("div", { class: "muted", id: "no-events" }, "No events since the panel started."));
      } else {
        eventList.querySelector("#no-events")?.remove();
      }
    } catch {
      // The state poll shows the failure.
    }
  }

  // Logs

  const logSelect = element("select", { "aria-label": "Log", onchange: () => openLog(logSelect.value) });
  const search = element("input", { type: "search", placeholder: "Filter text", oninput: () => renderLog() });
  const pause = element("button", {
    type: "button",
    onclick: () => {
      paused = !paused;
      pause.textContent = paused ? "Resume" : "Pause";
      if (!paused) renderLog();
    },
  }, "Pause");
  const levelBoxes = LEVELS.map((level) =>
    element(
      "label",
      {},
      element("input", {
        type: "checkbox",
        checked: shownLevels.has(level),
        onchange: (event) => {
          if (event.target.checked) shownLevels.add(level);
          else shownLevels.delete(level);
          renderLog();
        },
      }),
      level,
    ),
  );
  const logView = element("div", { class: "log-view", role: "log", "aria-live": "off" });
  const logInfo = element("span", { class: "muted" });

  function renderLog() {
    if (paused) return;
    const atBottom = logView.scrollHeight - logView.scrollTop - logView.clientHeight < 40;
    const shown = filterLines(lines, { levels: shownLevels, text: search.value });
    logView.replaceChildren(
      ...shown.map((line) => element("div", { class: `log-line ${line.level || ""}` }, line.text)),
    );
    logInfo.textContent = `${shown.length} of ${lines.length} lines`;
    if (atBottom) logView.scrollTop = logView.scrollHeight;
  }

  async function openLog(name) {
    stream?.close();
    stream = null;
    lines = [];
    renderLog();
    if (!name) return;
    try {
      const tail = await api(`/api/console/logs/${encodeURIComponent(name)}?tail=${TAIL_LINES}`);
      lines = appendLines([], tail.lines, true);
      renderLog();
      logView.scrollTop = logView.scrollHeight;
      stream = new EventSource(`/api/console/logs/${encodeURIComponent(name)}/stream?from=${tail.size}`);
      stream.addEventListener("lines", (event) => {
        const step = JSON.parse(event.data);
        lines = appendLines(lines, step.lines, step.reset);
        renderLog();
      });
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  async function loadLogs() {
    try {
      const logs = await api("/api/console/logs");
      logSelect.replaceChildren(...logs.map((log) => element("option", { value: log.name }, `${log.name} (${formatBytes(log.size)})`)));
      const first = logs.find((log) => log.name.startsWith("sim-1")) || logs[0];
      if (first) {
        logSelect.value = first.name;
        openLog(first.name);
      }
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  const planned = restartPlanCard(user);
  const seasonal = seasonalCard(user);
  root.append(
    element("h1", {}, "Server console"),
    banner,
    planned.card,
    seasonal.card,
    element(
      "div",
      { class: "grid-2" },
      element(
        "section",
        { class: "card" },
        element("div", { class: "card-head" }, element("h2", {}, "Servers"), busy, element("span", { class: "spacer" }), controls),
        element(
          "table",
          {},
          element(
            "thead",
            {},
            element(
              "tr",
              {},
              element("th", {}, "Server"),
              element("th", { class: "num" }, "PID"),
              element("th", { class: "num" }, "Uptime"),
              element("th", { class: "num" }, "CPU"),
              element("th", { class: "num" }, "Memory"),
              element("th", {}),
            ),
          ),
          tbody,
        ),
      ),
      element("section", { class: "card" }, element("div", { class: "card-head" }, element("h2", {}, "Events")), eventList),
    ),
    element(
      "section",
      { class: "card" },
      element(
        "div",
        { class: "card-head" },
        element("h2", {}, "Logs"),
        element("div", { class: "log-tools" }, logSelect, search, ...levelBoxes, pause),
        element("span", { class: "spacer" }),
        logInfo,
      ),
      logView,
    ),
  );

  refreshState();
  refreshEvents();
  loadLogs();
  timers.push(setInterval(refreshState, STATE_EVERY_MS), setInterval(refreshEvents, EVENTS_EVERY_MS));
  return () => {
    timers.forEach(clearInterval);
    planned.stop();
    seasonal.stop();
    stream?.close();
  };
}
