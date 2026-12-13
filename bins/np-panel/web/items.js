// SPDX-License-Identifier: AGPL-3.0-or-later
// Items: the item catalog (search by name, type, tier and rarity), an item's card (perks, weapon,
// armor or consumable values, every field it sets), and for admins the item builder: change an
// item or make a new one from it as a design file, then Apply and restart the world.
import { api, atLeast, element, toast } from "./api.js";
import { BUILDER_FIELDS, RARITY, designFields, fieldLabel, formValues, itemsQuery, problemText, validItemId } from "./items-model.js";

const PAGE = 60;
const WEAPON_FACTS = ["base_damage", "crit_chance", "block_stamina_damage", "scaling_strength", "scaling_dexterity", "scaling_intelligence", "scaling_focus", "equip_type"];
const ARMOR_FACTS = ["physical_armor_rating", "elemental_armor_rating", "armor_rating_scale_factor", "equip_type"];
const CONSUMABLE_FACTS = ["cooldown_duration", "cooldown_id", "added_status_effects", "damage_type"];

export function iconImage(key, size = 40, label = "") {
  if (!key) return element("div", { class: "item-icon empty", style: `width:${size}px;height:${size}px`, "aria-hidden": "true" });
  return element("img", { class: "item-icon", src: `/api/items/icons/${encodeURIComponent(key)}`, width: size, height: size, alt: label, loading: "lazy" });
}

function rarityBadge(rarity) {
  const info = RARITY[rarity] || RARITY[0];
  return element("span", { class: "badge rarity", style: `border-color:${info.color}` }, element("span", { class: "dot", style: `background:${info.color}` }), info.label);
}

export function mountItems(root, user) {
  const isAdmin = atLeast(user, "admin");
  let filters = { text: "", type: "", tier: "", rarity: "" };
  let items = [];
  let total = 0;
  let selected = null;
  let designs = [];

  const banner = element("div", { class: "banner warn hidden" });
  const text = element("input", { type: "search", placeholder: "Name or id", "aria-label": "Name or id", class: "grow" });
  const type = element("select", { "aria-label": "Item type" }, element("option", { value: "" }, "All types"));
  const tier = element("select", { "aria-label": "Tier" }, element("option", { value: "" }, "Any tier"), ...[1, 2, 3, 4, 5].map((n) => element("option", { value: String(n) }, `Tier ${n}`)));
  const rarity = element("select", { "aria-label": "Rarity" }, element("option", { value: "" }, "Any rarity"), ...RARITY.map((info, n) => element("option", { value: String(n) }, info.label)));
  const note = element("span", { class: "muted" });
  const grid = element("div", { class: "item-grid" });
  const more = element("button", { type: "button", onclick: () => search(true) }, "More");
  const card = element("div", { class: "card item-card" }, element("p", { class: "muted" }, "Pick an item."));
  const designBar = element("div", { class: "card design-bar" });

  const form = element(
    "form",
    {
      class: "form-row",
      onsubmit: (event) => {
        event.preventDefault();
        filters = { text: text.value, type: type.value, tier: tier.value, rarity: rarity.value };
        search(false);
      },
    },
    text,
    type,
    tier,
    rarity,
    element("button", { type: "submit", class: "primary" }, "Search"),
  );
  for (const select of [type, tier, rarity]) select.addEventListener("change", () => form.requestSubmit());

  root.append(
    element("h1", {}, "Items"),
    banner,
    isAdmin ? designBar : null,
    element(
      "div",
      { class: "items-layout" },
      element("div", { class: "card" }, form, element("div", { class: "card-head" }, element("div", { class: "spacer" }), note), grid, element("div", { class: "form-row" }, more)),
      card,
    ),
  );

  async function search(append) {
    try {
      const answer = await api(`/api/items${itemsQuery({ ...filters, offset: append ? items.length : 0, limit: PAGE })}`);
      banner.classList.add("hidden");
      if (type.options.length === 1) {
        type.append(...Object.entries(answer.types).map(([name, count]) => element("option", { value: name }, `${name || "(none)"} · ${count}`)));
        type.value = filters.type;
      }
      items = append ? [...items, ...answer.items] : answer.items;
      total = answer.total;
      renderGrid();
    } catch (failure) {
      if (failure.status === 401) return;
      banner.textContent =
        failure.status === 404 ? "The Items page is off: add an [items] section to config/np-panel.toml." : failure.message;
      banner.classList.remove("hidden");
      if (failure.status === 503) setTimeout(() => search(false), 3000);
    }
  }

  function renderGrid() {
    note.textContent = `${total} item${total === 1 ? "" : "s"}${items.length < total ? ` · ${items.length} shown` : ""}`;
    more.disabled = items.length >= total;
    if (!items.length) {
      grid.replaceChildren(element("p", { class: "muted" }, "No items match."));
      return;
    }
    grid.replaceChildren(
      ...items.map((item) =>
        element(
          "button",
          {
            type: "button",
            class: `item-tile${selected === item.id ? " chosen" : ""}`,
            style: `border-left-color:${(RARITY[item.rarity] || RARITY[0]).color}`,
            title: item.id,
            onclick: () => open(item.id),
          },
          iconImage(item.icon, 40),
          element(
            "span",
            { class: "item-tile-text" },
            element("span", { class: "item-name" }, item.name),
            element("span", { class: "muted small" }, [item.item_type, item.tier ? `T${item.tier}` : "", item.gear_score ? `GS ${item.gear_score}` : ""].filter(Boolean).join(" · ")),
          ),
        ),
      ),
    );
  }

  async function open(id) {
    selected = id;
    renderGrid();
    try {
      const answer = await api(`/api/items/${encodeURIComponent(id)}`);
      renderCard(id, answer);
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  function facts(row, names) {
    if (!row) return null;
    const pairs = names.filter((name) => row[name] !== undefined).map((name) => [fieldLabel(name), String(row[name])]);
    if (!pairs.length) return null;
    return element("dl", { class: "facts" }, ...pairs.flatMap(([label, value]) => [element("dt", {}, label), element("dd", {}, value)]));
  }

  function renderCard(id, { card: info, design }) {
    const parts = [];
    if (info) {
      const { item } = info;
      parts.push(
        element(
          "div",
          { class: "item-head" },
          iconImage(item.icon, 64, item.name),
          element(
            "div",
            {},
            element("h2", {}, item.name),
            element(
              "div",
              { class: "form-row" },
              rarityBadge(item.rarity),
              element("span", { class: "badge" }, item.item_type || "no type"),
              item.tier ? element("span", { class: "badge" }, `Tier ${item.tier}`) : null,
              item.gear_score ? element("span", { class: "badge" }, `GS ${item.gear_score}`) : null,
            ),
            element("code", { class: "small" }, item.id),
          ),
        ),
        info.description ? element("p", { class: "item-description" }, info.description) : null,
      );
      if (info.perks.length) {
        parts.push(
          element("h3", {}, "Perks"),
          element(
            "ul",
            { class: "plain perk-list" },
            ...info.perks.map((perk) =>
              element(
                "li",
                {},
                iconImage(perk.icon, 28, perk.name || perk.id),
                element(
                  "div",
                  {},
                  element("strong", {}, perk.random ? `Random perk (${perk.id})` : perk.name || perk.id),
                  perk.description ? element("div", { class: "muted small" }, perk.description) : null,
                ),
              ),
            ),
          ),
        );
      }
      const stats = [
        ["Weapon", facts(info.weapon, WEAPON_FACTS)],
        ["Armor", facts(info.armor, ARMOR_FACTS)],
        ["Consumable", facts(info.consumable, CONSUMABLE_FACTS)],
      ].filter(([, value]) => value);
      for (const [label, value] of stats) parts.push(element("h3", {}, label), value);
      const all = Object.entries(info.fields);
      parts.push(
        element(
          "details",
          {},
          element("summary", {}, `All ${all.length} fields`),
          element("dl", { class: "facts small" }, ...all.flatMap(([name, value]) => [element("dt", {}, name), element("dd", {}, typeof value === "object" ? JSON.stringify(value) : String(value))])),
        ),
      );
    } else {
      parts.push(element("h2", {}, id), element("p", { class: "muted" }, "Only a design file has this item: Apply it to see it in the catalog."));
    }
    if (design) {
      parts.push(
        element(
          "div",
          { class: "action-box" },
          element("h3", {}, "Design file"),
          element("p", { class: "small" }, element("code", {}, design.path), ` · ${design.action}${design.base ? ` from ${design.base}` : ""}`),
          element("pre", { class: "design-fields" }, JSON.stringify(design.fields, null, 2)),
        ),
      );
    }
    if (isAdmin) parts.push(builderActions(id, info, design));
    card.replaceChildren(...parts.filter(Boolean));
  }

  function builderActions(id, info, design) {
    const box = element("div", { class: "action-box" }, element("h3", {}, "Builder"));
    const row = element("div", { class: "form-row" });
    if (design) {
      row.append(
        element("button", { type: "button", onclick: () => openBuilder(box, { id, action: design.action, base: design.base, fields: design.fields, version: design.version }) }, "Edit design file"),
        element(
          "button",
          {
            type: "button",
            class: "danger",
            onclick: async () => {
              if (!confirm(`Remove the design file of ${id}? Apply then puts the item back as the game has it.`)) return;
              try {
                await api(`/api/items/designs/${encodeURIComponent(id)}/remove`, { method: "POST", body: { version: design.version } });
                toast("design file removed; Apply to use it");
                refreshDesigns();
                open(id);
              } catch (failure) {
                toast(failure.message, true);
              }
            },
          },
          "Remove design file",
        ),
      );
    } else if (info) {
      row.append(element("button", { type: "button", onclick: () => openBuilder(box, { id, action: "override", fields: {} }) }, "Change this item"));
    }
    if (info) row.append(element("button", { type: "button", onclick: () => openBuilder(box, { id: "", action: "add", base: id, fields: {} }) }, "New item from this"));
    box.append(row);
    return box;
  }

  function openBuilder(box, start) {
    const values = formValues(start.fields);
    const isNew = start.action === "add" && !start.version;
    const idInput = element("input", { type: "text", value: start.id, placeholder: "New item id (letters, digits, _)", disabled: !isNew, class: "grow" });
    const inputs = new Map();
    const perkList = element("datalist", { id: "perk-options" });
    const problems = element("ul", { class: "plain problems" });
    const fields = BUILDER_FIELDS.map((spec) => {
      let input;
      if (spec.kind === "flag") {
        input = element("select", {}, element("option", { value: "" }, "(as the game)"), element("option", { value: "0" }, "No"), element("option", { value: "1" }, "Yes"));
      } else if (spec.kind === "rarity") {
        input = element("select", {}, element("option", { value: "" }, "(from perks)"), ...RARITY.map((info, n) => element("option", { value: String(n) }, info.label)));
      } else {
        input = element("input", {
          type: spec.kind === "int" || spec.kind === "float" ? "number" : "text",
          step: spec.kind === "float" ? "any" : "1",
          min: spec.min,
          max: spec.max,
          list: spec.kind === "perk" ? "perk-options" : undefined,
          placeholder: "(as the game)",
        });
        if (spec.kind === "perk") input.addEventListener("input", () => findPerks(input.value, perkList));
      }
      input.value = values[spec.field] ?? "";
      inputs.set(spec.field, input);
      return element("label", { title: spec.hint || "" }, spec.label, input);
    });
    const save = async () => {
      const id = idInput.value.trim();
      if (!validItemId(id)) {
        toast("an item id is 1 to 80 letters, digits and _", true);
        return;
      }
      const typed = designFields(Object.fromEntries([...inputs].map(([field, input]) => [field, input.value])));
      if (typed.error) {
        toast(typed.error, true);
        return;
      }
      problems.replaceChildren();
      try {
        await api("/api/items/designs", {
          method: "POST",
          body: { id, action: start.action, base: start.base ?? null, fields: typed.fields, version: start.version ?? null },
        });
        toast(`design file saved: ${id}. Apply to use it.`);
        refreshDesigns();
        open(id);
      } catch (failure) {
        const found = failure.body?.problems;
        if (found?.length) {
          problems.replaceChildren(...found.map((problem) => element("li", { class: "error" }, problemText(problem))));
        }
        toast(failure.message, true);
      }
    };
    box.replaceChildren(
      element("h3", {}, isNew ? `New item from ${start.base}` : `Design file of ${start.id}`),
      element("p", { class: "muted small" }, "Fill in only what changes; empty fields keep the game's value."),
      element("div", { class: "form-row" }, idInput),
      element("div", { class: "builder-grid" }, ...fields),
      perkList,
      problems,
      element(
        "div",
        { class: "form-row" },
        element("button", { type: "button", class: "primary", onclick: save }, "Save design file"),
        element("button", { type: "button", onclick: () => open(selected) }, "Cancel"),
      ),
    );
  }

  let perkTimer = 0;
  function findPerks(textValue, list) {
    clearTimeout(perkTimer);
    perkTimer = setTimeout(async () => {
      try {
        const answer = await api(`/api/items/perks?q=${encodeURIComponent(textValue)}`);
        list.replaceChildren(...answer.perks.map((perk) => element("option", { value: perk.id }, perk.name || perk.id)));
      } catch {
        // The list stays as it was.
      }
    }, 250);
  }

  async function refreshDesigns() {
    if (!isAdmin) return;
    try {
      designs = (await api("/api/items/designs")).designs;
    } catch {
      designs = [];
    }
    renderDesignBar();
  }

  function renderDesignBar() {
    const list = element(
      "div",
      { class: "design-list" },
      ...designs.map((design) =>
        element("a", { href: "#items", class: "chip", onclick: (event) => { event.preventDefault(); open(design.id); } }, `${design.id} · ${design.action}`),
      ),
    );
    designBar.replaceChildren(
      element(
        "div",
        { class: "card-head" },
        element("h2", {}, "Item design files"),
        element("span", { class: "muted" }, `${designs.length} file${designs.length === 1 ? "" : "s"}`),
        element("div", { class: "spacer" }),
        element("button", { type: "button", class: "primary", onclick: apply }, "Apply"),
        element("button", { type: "button", onclick: restartWorld }, "Restart world"),
      ),
      designs.length ? list : element("p", { class: "muted small" }, "No item design files yet. Pick an item and use the builder."),
      element("p", { class: "muted small" }, "Apply merges every design file (items and the studio's others) into the files the servers read. The world loads them when it restarts."),
    );
  }

  async function apply() {
    if (!confirm("Apply every design file? The servers read the new files when the world restarts.")) return;
    try {
      const answer = await api("/api/items/apply", { method: "POST" });
      toast(`Apply: written from ${answer.report.files} design files. Restart the world to load them.`);
      setTimeout(() => search(false), 3000);
    } catch (failure) {
      const errors = failure.body?.report?.errors;
      toast(errors?.length ? `Apply found ${errors.length} problems: ${errors.slice(0, 3).map(problemText).join("; ")}` : failure.message, true);
    }
  }

  async function restartWorld() {
    if (!confirm("Restart the world? Every player on it is disconnected.")) return;
    try {
      await api("/api/console/command", { method: "POST", body: { action: "restart-world" } });
      toast("restart-world sent");
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  search(false);
  refreshDesigns();
}
