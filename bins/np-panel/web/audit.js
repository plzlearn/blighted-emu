// SPDX-License-Identifier: AGPL-3.0-or-later
// Audit log (admins): every change made through the panel, newest first, with who, what, on
// what and how it went; filter by user, action, text and result; a row opens its values.
import { api, element, toast } from "./api.js";
import { actionLabel, auditQuery, detailLines, resultKind } from "./audit-model.js";
import { lineTime } from "./chat-model.js";

const PAGE = 100;

export function mountAudit(root) {
  let filters = { user: "", action: "", text: "", result: "" };
  let rows = [];
  let more = false;
  const opened = new Set();

  const user = element("input", { type: "search", placeholder: "User", "aria-label": "User", style: "width:9rem" });
  const action = element("select", { "aria-label": "Action" }, element("option", { value: "" }, "All actions"));
  const text = element("input", { type: "search", placeholder: "Target or values", "aria-label": "Target or values", class: "grow" });
  const result = element(
    "select",
    { "aria-label": "Result" },
    element("option", { value: "" }, "Any result"),
    element("option", { value: "done" }, "Done"),
    element("option", { value: "refused" }, "Refused"),
    element("option", { value: "failed" }, "Failed"),
  );
  const note = element("span", { class: "muted" });
  const body = element("tbody");
  const older = element("button", { type: "button", onclick: () => load(true) }, "Older");
  const form = element(
    "form",
    {
      class: "form-row",
      onsubmit: (event) => {
        event.preventDefault();
        filters = { user: user.value, action: action.value, text: text.value, result: result.value };
        load(false);
      },
    },
    user,
    action,
    text,
    result,
    element("button", { type: "submit", class: "primary" }, "Search"),
  );
  for (const select of [action, result]) select.addEventListener("change", () => form.requestSubmit());

  root.append(
    element("h1", {}, "Audit log"),
    element(
      "section",
      { class: "card" },
      form,
      element("div", { class: "card-head" }, element("div", { class: "spacer" }), note),
      element(
        "table",
        { class: "clickable audit-table" },
        element(
          "thead",
          {},
          element("tr", {}, element("th", {}, "When"), element("th", {}, "User"), element("th", {}, "Action"), element("th", {}, "Target"), element("th", {}, "Result")),
        ),
        body,
      ),
      element("div", { class: "form-row" }, older),
    ),
  );

  async function load(append) {
    const before = append && rows.length ? rows[rows.length - 1].id : 0;
    try {
      const answer = await api(`/api/audit${auditQuery({ ...filters, before, limit: PAGE })}`);
      const chosen = action.value;
      action.replaceChildren(element("option", { value: "" }, "All actions"), ...answer.actions.map((name) => element("option", { value: name }, actionLabel(name))));
      action.value = chosen;
      rows = append ? [...rows, ...answer.rows] : answer.rows;
      more = answer.rows.length === PAGE;
      render();
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  function render() {
    note.textContent = `${rows.length} row${rows.length === 1 ? "" : "s"}${more ? " · more older" : ""}`;
    older.disabled = !more;
    if (!rows.length) {
      body.replaceChildren(element("tr", {}, element("td", { colspan: 5, class: "muted" }, "No rows match.")));
      return;
    }
    body.replaceChildren(
      ...rows.flatMap((row) => {
        const toggle = () => {
          if (opened.has(row.id)) opened.delete(row.id);
          else opened.add(row.id);
          render();
        };
        const main = element(
          "tr",
          {
            class: opened.has(row.id) ? "selected" : "",
            tabindex: 0,
            title: new Date(row.at_ms).toLocaleString(),
            onclick: toggle,
            onkeydown: (event) => {
              if (event.key === "Enter") toggle();
            },
          },
          element("td", { class: "muted nowrap" }, lineTime(row.at_ms)),
          element("td", {}, row.username),
          element("td", {}, actionLabel(row.action)),
          element("td", { class: "audit-target" }, row.target),
          element("td", { class: `result-${resultKind(row.result)}` }, row.result),
        );
        if (!opened.has(row.id)) return [main];
        const lines = detailLines(row.detail);
        return [
          main,
          element(
            "tr",
            { class: "audit-detail" },
            element("td", { colspan: 5 }, lines.length ? element("pre", {}, lines.join("\n")) : element("span", { class: "muted" }, "No values.")),
          ),
        ];
      }),
    );
  }

  load(false);
}
