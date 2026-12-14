// SPDX-License-Identifier: AGPL-3.0-or-later
// The Live map: the world map with places, online players and (if wanted) awake mobs, updated
// every second, and (if wanted) which sim runs which part of the world. Click a player to pick them; moderators can then kick them, or teleport them to a
// spot clicked on the map or to a place.
import { api, atLeast, element, toast } from "./api.js";
import { createMap, simAt, simCellCounts, simColor, simLabel } from "./map-view.js";
import { formatPoint, placeGroups, placeKey } from "./players-model.js";

const LIVE_EVERY_MS = 1000;
const PLACE_LAYERS = [
  { id: "towns", label: "Towns, outposts, forts", kinds: ["settlement", "outpost", "fort"] },
  { id: "shrines", label: "Shrines", kinds: ["shrine"] },
  { id: "dungeons", label: "Expeditions, trials, raids", kinds: ["expedition", "trial", "raid"] },
];

export function mountMap(root, user) {
  const canModerate = atLeast(user, "moderator");
  let map = null;
  let places = [];
  let live = { players: [], mobs: null, sims: [], cells: null };
  let hover = null;
  let selected = null;
  let picking = false;
  let pick = null;
  let timer = 0;
  let stopped = false;
  const layers = { players: true, bots: true, mobs: false, sims: false, towns: true, shrines: false, dungeons: false, labels: true };

  const mapBox = element("div", { class: "map-box" });
  const readout = element("div", { class: "map-readout" }, "–");
  const simLegend = element("div", { class: "sim-legend hidden" });
  const status = element("div", { class: "banner warn hidden" });
  const playerFilter = element("input", { type: "search", placeholder: "Filter players", "aria-label": "Filter players" });
  const playerList = element("ul", { class: "plain player-list" });
  const selectedBox = element("div", { class: "card" }, element("p", { class: "muted" }, "Click a player on the map or in the list."));

  const layerBoxes = [
    ["players", "Players"],
    ["bots", "Bots"],
    ["mobs", "Awake mobs"],
    ["sims", "Sim cells"],
    ...PLACE_LAYERS.map((layer) => [layer.id, layer.label]),
    ["labels", "Names"],
  ].map(([id, label]) =>
    element(
      "label",
      { class: "check" },
      element("input", {
        type: "checkbox",
        checked: layers[id],
        onchange: (event) => {
          layers[id] = event.target.checked;
          if (id === "mobs" || id === "sims") refreshLive();
          if (id === "sims") renderLegend();
          paint();
        },
      }),
      label,
    ),
  );

  root.append(
    element("h1", {}, "Live map"),
    status,
    element(
      "div",
      { class: "map-layout" },
      element("div", { class: "card map-card" }, mapBox, readout),
      element(
        "div",
        { class: "map-side" },
        element("div", { class: "card" }, element("h2", {}, "Layers"), element("div", { class: "layer-list" }, ...layerBoxes), simLegend),
        selectedBox,
        element("div", { class: "card" }, element("div", { class: "card-head" }, element("h2", {}, "Online")), playerFilter, playerList),
      ),
    ),
  );
  playerFilter.addEventListener("input", renderList);

  function shownPlaces() {
    const kinds = new Set(PLACE_LAYERS.filter((layer) => layers[layer.id]).flatMap((layer) => layer.kinds));
    return places.filter((place) => kinds.has(place.kind));
  }

  function shownPlayers() {
    return live.players.filter((player) => (player.bot ? layers.bots : layers.players));
  }

  function paint() {
    if (!map) return;
    map.setData({
      players: shownPlayers(),
      mobs: layers.mobs ? live.mobs || [] : [],
      places: shownPlaces(),
      selected: selected?.name ?? null,
      pick,
      showLabels: layers.labels,
      cells: layers.sims ? live.cells : null,
    });
  }

  async function start() {
    let index;
    try {
      index = await api("/api/map/index");
    } catch (failure) {
      status.textContent = failure.status === 404 ? failure.message : `The map cannot be shown: ${failure.message}`;
      status.classList.remove("hidden");
      if (failure.status === 401) return;
      index = null;
    }
    if (index && !stopped) {
      map = createMap(mapBox, {
        index,
        onClick: clicked,
        onHover: (point) => {
          hover = point;
          renderReadout();
        },
      });
    }
    api("/api/places")
      .then((answer) => {
        places = answer.places;
        paint();
      })
      .catch(() => {});
    refreshLive();
  }

  async function refreshLive() {
    clearTimeout(timer);
    try {
      const asks = [layers.mobs ? "mobs=1" : "", layers.sims ? "cells=1" : ""].filter(Boolean);
      live = await api(`/api/map/live${asks.length ? `?${asks.join("&")}` : ""}`);
      if (selected) {
        const now = live.players.find((player) => player.name === selected.name);
        selected = now ? { ...selected, ...now, online: true } : { ...selected, online: false };
        refreshSelected();
      }
      renderList();
      renderLegend();
      renderReadout();
      paint();
    } catch (failure) {
      if (failure.status === 404) {
        status.textContent = failure.message;
        status.classList.remove("hidden");
      } else if (failure.status === 401) {
        return;
      }
    }
    if (!stopped) timer = setTimeout(refreshLive, LIVE_EVERY_MS);
  }

  // The pointer's world point, and with the sim cells on, the sim that runs it.
  function renderReadout() {
    if (!hover) return;
    const where = `x ${Math.round(hover.x)}  y ${Math.round(hover.y)}`;
    if (!layers.sims || !live.cells) {
      readout.textContent = where;
      return;
    }
    const sim = simAt(live.cells, hover.x, hover.y);
    readout.textContent = `${where}  ·  ${sim ? simLabel(sim) : "no sim"}`;
  }

  // The sims of the cell table with their color, cells and players, under the layer boxes.
  function renderLegend() {
    simLegend.classList.toggle("hidden", !layers.sims);
    if (!layers.sims) return;
    if (!live.cells) {
      simLegend.replaceChildren(element("p", { class: "muted small" }, "No cell table from the world director yet."));
      return;
    }
    const players = new Map(live.sims.map((sim) => [sim.id, sim.players]));
    const rows = simCellCounts(live.cells).map(({ id, cells }) =>
      element(
        "li",
        {},
        element("span", { class: "swatch", style: `background: ${simColor(id)}` }),
        element("span", {}, simLabel(id)),
        element("span", { class: "muted" }, ` · ${cells} ${cells === 1 ? "cell" : "cells"} · ${players.get(id) ?? 0} online`),
      ),
    );
    simLegend.replaceChildren(
      element("h3", {}, `Sim cells (${live.cells.columns} × ${live.cells.rows}, ${Math.round(live.cells.cell_size_m)} m)`),
      element("ul", { class: "plain" }, ...rows),
      element("p", { class: "muted small" }, `Cell table version ${live.cells.version}. Sims without cells (tutorial, instances) are not shown.`),
    );
  }

  function renderList() {
    const wanted = playerFilter.value.trim().toLowerCase();
    const players = live.players
      .filter((player) => !wanted || player.name.toLowerCase().includes(wanted))
      .sort((a, b) => Number(a.bot) - Number(b.bot) || a.name.localeCompare(b.name));
    playerList.replaceChildren(
      ...(players.length
        ? players.map((player) =>
            element(
              "li",
              {},
              element(
                "a",
                {
                  href: "#map",
                  onclick: (event) => {
                    event.preventDefault();
                    choose(player, true);
                  },
                },
                player.name,
              ),
              player.bot ? element("span", { class: "badge" }, "bot") : null,
              element("span", { class: "muted" }, ` · ${player.sim}`),
            ),
          )
        : [element("li", { class: "muted" }, "Nobody is online.")]),
    );
  }

  function clicked({ x, y, player }) {
    if (picking) {
      pick = { x, y };
      picking = false;
      renderSelected();
      paint();
      return;
    }
    if (player) choose(player, false);
  }

  async function choose(player, center) {
    selected = { ...player, online: true, characterId: null };
    pick = null;
    picking = false;
    if (center && map) map.centerOn(player.x, player.y);
    renderSelected();
    paint();
    try {
      const answer = await api(`/api/players?q=${encodeURIComponent(player.name)}`);
      const match = answer.players.find((row) => row.character.name.toLowerCase() === player.name.toLowerCase());
      if (match && selected?.name === player.name) {
        selected.characterId = match.character.character_id;
        renderSelected();
      }
    } catch {
      // The actions stay off without a character id.
    }
  }

  // The selected player's position and health, without rebuilding the card (its forms keep
  // what is typed and picked); the whole card only when the player left, came back or moved sim.
  let shownKey = "";
  let whereNode = null;
  let healthNode = null;
  const keyOf = (player) => `${player.name}|${player.online}|${player.sim}|${player.characterId}`;
  const whereText = () => formatPoint([selected.x, selected.y, selected.z]);
  const healthText = () => `${selected.health} / ${selected.max_health}${selected.dead ? " (dead)" : ""}`;

  function refreshSelected() {
    if (keyOf(selected) !== shownKey || !whereNode) {
      renderSelected();
      return;
    }
    whereNode.textContent = whereText();
    healthNode.textContent = healthText();
  }

  function renderSelected() {
    if (!selected) return;
    shownKey = keyOf(selected);
    whereNode = element("dd", {}, whereText());
    healthNode = element("dd", {}, healthText());
    const parts = [
      element(
        "div",
        { class: "card-head" },
        element("h2", {}, selected.name),
        selected.online ? element("span", { class: "badge ok" }, selected.sim) : element("span", { class: "badge" }, "left"),
      ),
      element(
        "dl",
        { class: "facts" },
        element("dt", {}, "Where"),
        whereNode,
        element("dt", {}, "Health"),
        healthNode,
      ),
      element(
        "div",
        { class: "form-row" },
        element("button", { type: "button", onclick: () => map?.centerOn(selected.x, selected.y) }, "Center"),
        selected.characterId ? element("a", { href: `#players`, onclick: () => sessionStorage.setItem("np-open-player", selected.characterId) }, "Open in Players") : null,
      ),
    ];
    if (canModerate && selected.online && selected.characterId) {
      parts.push(teleportBox(), kickBox());
    }
    selectedBox.replaceChildren(...parts);
  }

  function teleportBox() {
    const select = element("select", { "aria-label": "Place" }, element("option", { value: "" }, "A place…"));
    const byKey = new Map();
    for (const group of placeGroups(places)) {
      select.append(
        element(
          "optgroup",
          { label: group.label },
          ...group.places.map((place) => {
            byKey.set(placeKey(place), place);
            return element("option", { value: placeKey(place) }, place.name);
          }),
        ),
      );
    }
    select.addEventListener("change", () => {
      const place = byKey.get(select.value);
      if (place) {
        pick = { x: place.x, y: place.y, z: place.z, name: place.name };
        map?.centerOn(place.x, place.y, 4);
        renderSelected();
        paint();
      }
    });
    const pickButton = element(
      "button",
      {
        type: "button",
        class: picking ? "primary" : "",
        onclick: () => {
          picking = !picking;
          renderSelected();
        },
      },
      picking ? "Click the map…" : "Pick a spot on the map",
    );
    const target = pick
      ? element("p", { class: "small" }, `Target: ${pick.name ? `${pick.name} · ` : ""}${Math.round(pick.x)}, ${Math.round(pick.y)}${pick.z !== undefined ? `, ${Math.round(pick.z)}` : " (ground height)"}`)
      : null;
    const go = element(
      "button",
      {
        type: "button",
        class: "primary",
        disabled: !pick,
        onclick: async () => {
          const where = pick.name ?? `${Math.round(pick.x)}, ${Math.round(pick.y)}`;
          if (!confirm(`Teleport ${selected.name} to ${where}?`)) return;
          const body = { x: pick.x, y: pick.y, place: pick.name ?? null };
          if (pick.z !== undefined) body.z = pick.z;
          try {
            const answer = await api(`/api/players/${selected.characterId}/teleport`, { method: "POST", body });
            toast(`teleport: ${answer.result}`);
            pick = null;
            renderSelected();
            paint();
          } catch (failure) {
            toast(failure.message, true);
          }
        },
      },
      "Teleport",
    );
    return element("div", { class: "action-box" }, element("h3", {}, "Teleport"), element("div", { class: "form-row" }, pickButton, select), target, go);
  }

  function kickBox() {
    return element(
      "div",
      { class: "action-box" },
      element(
        "button",
        {
          type: "button",
          onclick: async () => {
            if (!confirm(`Kick every character of ${selected.name}'s account?`)) return;
            try {
              const answer = await api(`/api/players/${selected.characterId}/kick`, { method: "POST", body: { reason: "kicked from the live map" } });
              toast(`kick: ${answer.result}`);
            } catch (failure) {
              toast(failure.message, true);
            }
          },
        },
        "Kick",
      ),
    );
  }

  start();
  return () => {
    stopped = true;
    clearTimeout(timer);
    map?.destroy();
  };
}
