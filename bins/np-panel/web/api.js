// SPDX-License-Identifier: AGPL-3.0-or-later
// Calls to the panel's API. Every write carries the x-np-panel header the server asks for;
// a 401 sends the page to the login page.

export class ApiError extends Error {
  constructor(status, message, body = null) {
    super(message || `request failed (${status})`);
    this.status = status;
    // A JSON error answer (design problems, an Apply report), or null.
    this.body = body;
  }
}

export async function api(path, { method = "GET", body, redirect = true } = {}) {
  const headers = { "x-np-panel": "1" };
  if (body !== undefined) headers["content-type"] = "application/json";
  const response = await fetch(path, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    credentials: "same-origin",
  });
  if (response.status === 401 && redirect) {
    location.href = "/login";
    throw new ApiError(401, "log in first");
  }
  const text = await response.text();
  if (!response.ok) {
    let body = null;
    try {
      body = JSON.parse(text);
    } catch {
      // A plain text answer.
    }
    const message = body === null ? text : body.error || (body.problems ? "the design check found problems" : body.report ? "Apply found problems" : text);
    throw new ApiError(response.status, message, body);
  }
  if (!text) return null;
  try {
    return JSON.parse(text);
  } catch {
    return text;
  }
}

let toastTimer = 0;

export function toast(message, isError = false) {
  let node = document.querySelector(".toast");
  if (!node) {
    node = document.createElement("div");
    node.className = "toast";
    node.setAttribute("role", "status");
    document.body.append(node);
  }
  node.textContent = message;
  node.classList.toggle("error", isError);
  node.classList.remove("hidden");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => node.classList.add("hidden"), 5000);
}

export function element(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (value === undefined || value === null || value === false) continue;
    if (key === "class") node.className = value;
    else if (key.startsWith("on")) node.addEventListener(key.slice(2), value);
    else if (key in node && key !== "list") node[key] = value;
    else node.setAttribute(key, value === true ? "" : value);
  }
  node.append(...children.flat().filter((child) => child !== null && child !== undefined));
  return node;
}

const RANKS = { viewer: 0, moderator: 1, admin: 2, owner: 3 };

// Whether `user` has `role` or a higher one.
export function atLeast(user, role) {
  return RANKS[user.role] >= RANKS[role];
}
