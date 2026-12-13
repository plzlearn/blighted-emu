// SPDX-License-Identifier: AGPL-3.0-or-later
// The Items page's data: rarity names and colors, the item builder's fields, and turning the
// builder form into the fields of a design file.

// Rarity names and colors, by rarity number (the label always goes with the color).
export const RARITY = [
  { label: "Common", color: "#b4ad9f" },
  { label: "Uncommon", color: "#4fbf62" },
  { label: "Rare", color: "#4a9cf0" },
  { label: "Epic", color: "#a78bfa" },
  { label: "Legendary", color: "#ef8a3c" },
];

// The fields the builder edits: the snake_case field of MasterItemDefinitions, its label, its
// kind ("text", "int", "float", "flag", "perk") and a hint.
export const BUILDER_FIELDS = [
  { field: "name", label: "Name", kind: "text", hint: "A text key (@...) shows its English; other text shows as typed." },
  { field: "description", label: "Description", kind: "text", hint: "A text key, or text." },
  { field: "tier", label: "Tier", kind: "int", min: 1, max: 5 },
  { field: "force_rarity", label: "Rarity", kind: "rarity" },
  { field: "gear_score_override", label: "Gear score (fixed)", kind: "int", min: 0, max: 1000 },
  { field: "min_gear_score", label: "Gear score from", kind: "int", min: 0, max: 1000 },
  { field: "max_gear_score", label: "Gear score to", kind: "int", min: 0, max: 1000 },
  { field: "required_level", label: "Required level", kind: "int", min: 0, max: 65 },
  { field: "max_stack_size", label: "Stack size", kind: "stack", hint: "Most per stack." },
  { field: "weight", label: "Weight", kind: "float", min: 0 },
  { field: "durability", label: "Durability", kind: "int", min: 0 },
  { field: "bind_on_pickup", label: "Bind on pickup", kind: "flag" },
  { field: "bind_on_equip", label: "Bind on equip", kind: "flag" },
  { field: "perk1", label: "Perk 1", kind: "perk" },
  { field: "perk2", label: "Perk 2", kind: "perk" },
  { field: "perk3", label: "Perk 3", kind: "perk" },
  { field: "perk4", label: "Perk 4", kind: "perk" },
  { field: "perk5", label: "Perk 5", kind: "perk" },
];

// The design file fields of the builder form `values` (field -> typed text): only the fields
// filled in, typed for the file. `{fields}`, or `{error}` naming the first bad value.
export function designFields(values) {
  const fields = {};
  for (const spec of BUILDER_FIELDS) {
    const raw = values[spec.field];
    const text = typeof raw === "string" ? raw.trim() : raw;
    if (text === undefined || text === null || text === "") continue;
    if (spec.kind === "text" || spec.kind === "perk" || spec.kind === "stack") {
      if (spec.kind === "stack" && !/^\d+$/.test(text)) return { error: `${spec.label}: a whole number` };
      fields[spec.field] = text;
      continue;
    }
    const number = Number(text);
    if (!Number.isFinite(number)) return { error: `${spec.label}: a number` };
    if (spec.kind === "float") {
      if (spec.min !== undefined && number < spec.min) return { error: `${spec.label}: at least ${spec.min}` };
      fields[spec.field] = number;
      continue;
    }
    if (!Number.isInteger(number)) return { error: `${spec.label}: a whole number` };
    const [min, max] = spec.kind === "flag" ? [0, 1] : spec.kind === "rarity" ? [0, 4] : [spec.min, spec.max];
    if ((min !== undefined && number < min) || (max !== undefined && number > max)) {
      return { error: `${spec.label}: ${min} to ${max ?? "more"}` };
    }
    fields[spec.field] = number;
  }
  return { fields };
}

// The builder form's starting values: a design file's fields as text.
export function formValues(fields = {}) {
  const values = {};
  for (const spec of BUILDER_FIELDS) {
    if (fields[spec.field] !== undefined && fields[spec.field] !== null) values[spec.field] = String(fields[spec.field]);
  }
  return values;
}

// An item id the builder accepts: 1 to 80 letters, digits and _.
export function validItemId(id) {
  return /^[A-Za-z0-9_]{1,80}$/.test(id);
}

// The query string of a catalog search.
export function itemsQuery({ text = "", type = "", tier = "", rarity = "", offset = 0, limit = 60 }) {
  const params = new URLSearchParams();
  if (text.trim()) params.set("q", text.trim());
  if (type) params.set("type", type);
  if (tier !== "") params.set("tier", tier);
  if (rarity !== "") params.set("rarity", rarity);
  if (offset) params.set("offset", String(offset));
  params.set("limit", String(limit));
  return `?${params}`;
}

// A design problem as one line.
export function problemText(problem) {
  const raw = problem.problem;
  const what = typeof raw === "string" ? raw : raw?.code ? raw.code.replace(/_/g, " ") : JSON.stringify(raw);
  return `${problem.field ? `${problem.field}: ` : ""}${what}`;
}

// A row field name as words ("max_gear_score" -> "Max gear score").
export function fieldLabel(name) {
  const words = name.replace(/_/g, " ");
  return words.charAt(0).toUpperCase() + words.slice(1);
}
