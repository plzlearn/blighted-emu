// SPDX-License-Identifier: AGPL-3.0-or-later
// Panel users (owners) and the panel audit log (admins).
import { api, atLeast, element, toast } from "./api.js";
import { formatClock } from "./console-model.js";

const ROLES = ["viewer", "moderator", "admin", "owner"];

function when(ms) {
  if (!ms) return "never";
  const date = new Date(ms);
  return `${date.toLocaleDateString()} ${formatClock(ms)}`;
}

export function mountUsers(root, user) {
  root.append(element("h1", {}, "Panel users"));
  if (atLeast(user, "owner")) root.append(usersCard(user));
  root.append(auditCard());
}

function roleSelect(value, props = {}) {
  const select = element("select", props, ...ROLES.map((role) => element("option", { value: role }, role)));
  select.value = value;
  return select;
}

function usersCard(me) {
  const tbody = element("tbody");
  const form = element(
    "form",
    { class: "form-row" },
    element("label", {}, "Username", element("input", { name: "username", required: true, minLength: 3, maxLength: 32, pattern: "[A-Za-z0-9_.\\-]+" })),
    element("label", {}, "Password", element("input", { name: "password", type: "password", required: true, minLength: 10, autocomplete: "new-password" })),
    element("label", {}, "Role", roleSelect("viewer", { name: "role" })),
    element("button", { class: "primary", type: "submit" }, "Create user"),
  );
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    try {
      await api("/api/users", {
        method: "POST",
        body: { username: form.username.value.trim(), password: form.password.value, role: form.role.value },
      });
      toast(`Made ${form.username.value}`);
      form.reset();
      load();
    } catch (failure) {
      toast(failure.message, true);
    }
  });

  async function change(user, body, done) {
    try {
      await api(`/api/users/${user.id}`, { method: "PATCH", body });
      toast(done);
      load();
    } catch (failure) {
      toast(failure.message, true);
      load();
    }
  }

  async function load() {
    try {
      const users = await api("/api/users");
      tbody.replaceChildren(
        ...users.map((user) => {
          const self = user.id === me.id;
          return element(
            "tr",
            {},
            element("td", {}, user.username, self ? element("span", { class: "muted" }, " (you)") : null),
            element(
              "td",
              {},
              roleSelect(user.role, {
                disabled: self,
                onchange: (event) => change(user, { role: event.target.value }, `${user.username} is now ${event.target.value}`),
              }),
            ),
            element("td", {}, user.disabled ? element("span", { class: "error-text" }, "disabled") : "active"),
            element("td", { class: "muted" }, when(user.last_login_ms)),
            element(
              "td",
              { class: "num" },
              element(
                "button",
                {
                  type: "button",
                  class: "small",
                  onclick: () => {
                    const password = prompt(`New password for ${user.username} (10 or more characters):`);
                    if (password) change(user, { password }, `Password of ${user.username} reset; their sessions ended`);
                  },
                },
                "Reset password",
              ),
              " ",
              self
                ? null
                : element(
                    "button",
                    {
                      type: "button",
                      class: user.disabled ? "small" : "small danger",
                      onclick: () => change(user, { disabled: !user.disabled }, `${user.username} ${user.disabled ? "enabled" : "disabled"}`),
                    },
                    user.disabled ? "Enable" : "Disable",
                  ),
            ),
          );
        }),
      );
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  load();
  return element(
    "section",
    { class: "card" },
    element("div", { class: "card-head" }, element("h2", {}, "Users")),
    element(
      "table",
      {},
      element(
        "thead",
        {},
        element("tr", {}, element("th", {}, "User"), element("th", {}, "Role"), element("th", {}, "State"), element("th", {}, "Last login"), element("th", {})),
      ),
      tbody,
    ),
    element("h3", { style: "margin-top: 1rem" }, "New user"),
    form,
  );
}

function auditCard() {
  const tbody = element("tbody");
  api("/api/audit?limit=200")
    .then((rows) =>
      tbody.replaceChildren(
        ...rows.map((row) =>
          element(
            "tr",
            {},
            element("td", { class: "muted" }, when(row.at_ms)),
            element("td", {}, row.username),
            element("td", {}, row.action),
            element("td", {}, row.target),
            element("td", { class: row.result === "done" ? "" : "error-text" }, row.result),
          ),
        ),
      ),
    )
    .catch((failure) => toast(failure.message, true));
  return element(
    "section",
    { class: "card" },
    element("div", { class: "card-head" }, element("h2", {}, "Audit log")),
    element(
      "table",
      {},
      element(
        "thead",
        {},
        element("tr", {}, element("th", {}, "When"), element("th", {}, "User"), element("th", {}, "Action"), element("th", {}, "Target"), element("th", {}, "Result")),
      ),
      tbody,
    ),
  );
}
