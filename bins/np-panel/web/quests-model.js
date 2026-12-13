// SPDX-License-Identifier: AGPL-3.0-or-later
// The Quests page's data: the search query, level text and the task tree as rows.

// The query string of a quest search.
export function questsQuery({ text = "", type = "", minLevel = "", maxLevel = "", offset = 0, limit = 100 }) {
  const params = new URLSearchParams();
  if (text.trim()) params.set("q", text.trim());
  if (type) params.set("type", type);
  if (minLevel !== "") params.set("min_level", minLevel);
  if (maxLevel !== "") params.set("max_level", maxLevel);
  if (offset) params.set("offset", String(offset));
  params.set("limit", String(limit));
  return `?${params}`;
}

// "Level 12" / "Level 12 · difficulty 14" / "".
export function levelText(quest) {
  const parts = [];
  if (quest.required_level) parts.push(`Level ${quest.required_level}`);
  if (quest.difficulty_level && quest.difficulty_level !== quest.required_level) parts.push(`difficulty ${quest.difficulty_level}`);
  const line = parts.join(" · ");
  return line.charAt(0).toUpperCase() + line.slice(1);
}

// The task tree as rows `{depth, node}` in order, for an indented list; a task shown earlier
// keeps its row but not its children.
export function taskRows(root, depth = 0, rows = []) {
  if (!root) return rows;
  rows.push({ depth, node: root });
  for (const child of root.children || []) taskRows(child, depth + 1, rows);
  return rows;
}

// A task's facts as one line ("count 5 · enemy Wolf").
export function factsText(facts = []) {
  return facts.map(([name, value]) => `${name} ${value}`).join(" · ");
}
