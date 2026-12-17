// SPDX-License-Identifier: AGPL-3.0-or-later
// The panel shell: who is logged in, the side bar, and one page at a time (by the URL hash).
import { api, atLeast, element, toast } from "./api.js";
import { mountConsole } from "./console.js";
import { mountAudit } from "./audit.js";
import { mountBots } from "./bots.js";
import { mountChat } from "./chat.js";
import { mountItems } from "./items.js";
import { mountMap } from "./map.js";
import { mountNews } from "./news.js";
import { mountQuests } from "./quests.js";
import { mountPerformance } from "./perf.js";
import { mountPlayers } from "./players.js";
import { mountUsers } from "./users.js";

// The pages; `mount` returns a function that stops the page's timers and streams.
const PAGES = [
  { id: "console", title: "Server console", mount: mountConsole },
  { id: "performance", title: "Performance", mount: mountPerformance },
  { id: "map", title: "Live map", mount: mountMap },
  { id: "items", title: "Items", mount: mountItems },
  { id: "quests", title: "Quests", mount: mountQuests },
  { id: "chat", title: "World chat", mount: mountChat },
  { id: "news", title: "Launcher news", mount: mountNews },
  { id: "players", title: "Players", mount: mountPlayers },
  { id: "bots", title: "Bots", mount: mountBots, role: "moderator" },
  { id: "users", title: "Panel users", mount: mountUsers, role: "admin" },
  { id: "audit", title: "Audit log", mount: mountAudit, role: "admin" },
];

const main = document.getElementById("main");
const nav = document.getElementById("nav");
let stop = () => {};

function show(user) {
  const pages = PAGES.filter((page) => !page.role || atLeast(user, page.role));
  const wanted = location.hash.slice(1);
  const page = pages.find((candidate) => candidate.id === wanted) || pages[0];
  for (const link of nav.querySelectorAll("a")) {
    link.classList.toggle("active", link.dataset.page === page.id);
  }
  stop();
  main.replaceChildren();
  document.title = `${page.title} · Project NP Server Panel`;
  if (page.mount) {
    stop = page.mount(main, user) || (() => {});
  } else {
    stop = () => {};
    main.append(
      element("h1", {}, page.title),
      element("div", { class: "card placeholder" }, "Coming next: see docs/server-panel-plan.md for the build order."),
    );
  }
}

function buildNav(user) {
  nav.replaceChildren(
    ...PAGES.filter((page) => !page.role || atLeast(user, page.role)).map((page) =>
      element(
        "a",
        { href: `#${page.id}`, "data-page": page.id },
        element("span", {}, page.title),
        page.mount ? null : element("span", { class: "soon" }, "soon"),
      ),
    ),
  );
}

function setUpPassword() {
  const dialog = document.getElementById("password-dialog");
  const form = document.getElementById("password-form");
  const error = document.getElementById("password-error");
  document.getElementById("change-password").addEventListener("click", () => {
    form.reset();
    error.textContent = "";
    dialog.showModal();
  });
  form.addEventListener("submit", async (event) => {
    if (event.submitter?.value !== "save") return;
    event.preventDefault();
    try {
      await api("/api/auth/password", {
        method: "POST",
        body: { current: form.current.value, new: form.new.value },
        redirect: false,
      });
      dialog.close();
      toast("Password changed. Your other sessions were logged out.");
    } catch (failure) {
      error.textContent = failure.message;
    }
  });
}

async function start() {
  const user = await api("/api/auth/me");
  document
    .getElementById("who")
    .replaceChildren(element("strong", {}, user.username), element("span", { class: "role-badge" }, user.role));
  document.getElementById("logout").addEventListener("click", async () => {
    await api("/api/auth/logout", { method: "POST" }).catch(() => {});
    location.href = "/login";
  });
  setUpPassword();
  buildNav(user);
  window.addEventListener("hashchange", () => show(user));
  show(user);
}

start().catch((failure) => {
  if (failure.status !== 401) toast(failure.message, true);
});
