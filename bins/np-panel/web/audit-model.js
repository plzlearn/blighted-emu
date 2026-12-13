// SPDX-License-Identifier: AGPL-3.0-or-later
// The Audit log page's data: the search query and how a result reads.

// The query string of an audit search.
export function auditQuery({ user = "", action = "", text = "", result = "", before = 0, limit = 100 }) {
  const params = new URLSearchParams();
  if (user.trim()) params.set("user", user.trim());
  if (action) params.set("action", action);
  if (text.trim()) params.set("q", text.trim());
  if (result) params.set("result", result);
  if (before) params.set("before", String(before));
  params.set("limit", String(limit));
  return `?${params}`;
}

// The kind of a result: "done", "refused", "failed" or "other" (for its style).
export function resultKind(result = "") {
  for (const kind of ["done", "refused", "failed"]) if (result.startsWith(kind)) return kind;
  return "other";
}

// An action name as words ("item_design_save" -> "item design save").
export function actionLabel(action = "") {
  return action.replace(/_/g, " ");
}

// The values of a row as "name: value" lines, empty objects as none.
export function detailLines(detail) {
  if (!detail || typeof detail !== "object") return [];
  return Object.entries(detail)
    .filter(([, value]) => value !== null && value !== undefined && value !== "")
    .map(([name, value]) => `${name}: ${typeof value === "object" ? JSON.stringify(value) : value}`);
}
