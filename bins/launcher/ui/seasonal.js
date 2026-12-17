// SPDX-License-Identifier: GPL-3.0-or-later
// The seasonal event box in the side panel (seasonal.rs). It shows while an event runs and the
// game lacks its files, while they download (the Steam helper's parts after a QR login, or
// Steam's whole build) and the launcher builds the event's pak, and when a whole download can
// go. Rust sends the SeasonalView as the "seasonal" event; app.js passes each launcher view in,
// so the box can ask for a check once per login.

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const element = (id) => document.getElementById(id);
const BYTES_PER_GB = 1e9;
const BYTES_PER_MB = 1e6;
const PERCENT = 100;
/** Pixels per QR module, and the quiet border in modules. */
const QR_SCALE = 5;
const QR_BORDER = 4;
/** States in which the launcher works on the files. */
const WORKING = ["checking", "loggingIn", "downloading", "copying", "building"];
const STEP_TEXT = {
  checking: "Getting ready",
  loggingIn: "Waiting for the scan",
  downloading: "Downloading",
  copying: "Copying",
  building: "Building",
};

let seasonal = { events: [], working: false, skipped: false };
let launcher = null;
/** The server the last check was for: one check per login. */
let checkedFor = null;
/** "Remove the download" asks for a second click. */
let removeArmed = false;
/** The event the launcher last worked on: its result stays in view. */
let lastWorked = null;

function gigabytes(bytes) {
  return (bytes / BYTES_PER_GB).toFixed(1);
}

/** A size for people: MB below a gigabyte, else GB. */
function size(bytes) {
  return bytes < BYTES_PER_GB ? `${Math.ceil(bytes / BYTES_PER_MB)} MB` : `${gigabytes(bytes)} GB`;
}

/** Shows a failed command in the box. */
function showError(message) {
  element("seasonal-detail").textContent = String(message);
}

/** The event the box is about: the first that needs the player or works. */
function shownEvent() {
  return seasonal.events.find(
    (event) =>
      event.schedule === lastWorked ||
      (event.state !== "off" && (event.state !== "ready" || event.canRemoveDownload)),
  );
}

/** Draws the Steam login's QR code, dark modules on white with a quiet border. */
function drawQr(qr) {
  const canvas = element("seasonal-qr");
  canvas.hidden = !qr;
  if (!qr) return;
  const side = (qr.size + 2 * QR_BORDER) * QR_SCALE;
  canvas.width = side;
  canvas.height = side;
  const context = canvas.getContext("2d");
  context.fillStyle = "#fff";
  context.fillRect(0, 0, side, side);
  context.fillStyle = "#000";
  for (let row = 0; row < qr.size; row += 1) {
    for (let column = 0; column < qr.size; column += 1) {
      if (qr.modules[row * qr.size + column] === "1") {
        context.fillRect(
          (column + QR_BORDER) * QR_SCALE,
          (row + QR_BORDER) * QR_SCALE,
          QR_SCALE,
          QR_SCALE,
        );
      }
    }
  }
}

function renderProgress(event, working) {
  const progress = element("seasonal-progress");
  progress.hidden = !working || event.state === "loggingIn";
  // No total yet: a moving bar says the launcher works.
  const known = event.total > 0;
  element("seasonal-track").classList.toggle("busy", working && !known);
  if (progress.hidden) return;
  element("seasonal-step").textContent = STEP_TEXT[event.state] ?? "";
  let amount = "";
  if (known) {
    amount =
      event.state === "downloading"
        ? `${size(event.done)} of ${size(event.total)}`
        : `${event.done} of ${event.total} files`;
  }
  element("seasonal-percent").textContent = amount;
  const percent = known ? Math.min(PERCENT, Math.floor((event.done * PERCENT) / event.total)) : 0;
  element("seasonal-fill").style.width = known ? `${percent}%` : "";
}

function render() {
  const event = shownEvent();
  element("seasonal").hidden = !event;
  if (!event) return;
  element("seasonal-title").textContent = event.title;
  element("seasonal-detail").textContent = event.detail;
  const working = WORKING.includes(event.state);
  renderProgress(event, working);
  drawQr(event.state === "loggingIn" ? event.qr : null);
  const needs = event.open && (event.state === "needsFiles" || event.state === "failed");
  const blocked = seasonal.working || Boolean(launcher?.gameRunning);
  // The helper's small download first when it can; Steam's whole build always as the other way.
  const get = element("seasonal-get");
  get.hidden = !needs;
  get.disabled = blocked;
  get.dataset.method = event.pieces ? "pieces" : "steam";
  get.textContent = event.pieces
    ? `Get the files from Steam (about ${size(event.piecesBytes)})`
    : `Get the files through Steam (${size(event.downloadBytes)})`;
  const whole = element("seasonal-whole");
  whole.hidden = !needs || !event.pieces;
  whole.disabled = blocked;
  whole.textContent = `Use Steam's own download (${size(event.downloadBytes)}, no login)`;
  element("seasonal-stop").hidden = !["loggingIn", "downloading"].includes(event.state);
  const skip = element("seasonal-skip");
  skip.hidden = !needs;
  skip.textContent = seasonal.skipped ? "Use the files once they are here" : "Play without them";
  const remove = element("seasonal-remove");
  remove.hidden = !event.canRemoveDownload || working;
  remove.textContent = removeArmed
    ? `Click again to remove ${size(event.downloadBytes)}`
    : "Remove the download";
}

function setSeasonal(next) {
  seasonal = next;
  const busy = seasonal.events.find((event) => WORKING.includes(event.state));
  if (busy) lastWorked = busy.schedule;
  render();
}

/** Takes each launcher view: refreshes the box and asks for one check per login. */
export function setLauncherView(view) {
  launcher = view;
  const key = view.loggedIn && !view.gameRunning ? view.serverInput : null;
  if (key && key !== checkedFor) {
    checkedFor = key;
    invoke("seasonal_check").catch(showError);
  }
  if (!view.loggedIn) checkedFor = null;
  invoke("seasonal_view").then(setSeasonal).catch(showError);
}

function getFiles(method) {
  const event = shownEvent();
  if (event) invoke("seasonal_get_files", { schedule: event.schedule, method }).catch(showError);
}

element("seasonal-get").addEventListener("click", (click) => getFiles(click.currentTarget.dataset.method));
element("seasonal-whole").addEventListener("click", () => getFiles("steam"));
element("seasonal-stop").addEventListener("click", () => invoke("seasonal_stop").catch(showError));
element("seasonal-skip").addEventListener("click", () => {
  invoke("seasonal_skip", { skipped: !seasonal.skipped }).catch(showError);
});
element("seasonal-remove").addEventListener("click", () => {
  const event = shownEvent();
  if (!event) return;
  if (!removeArmed) {
    removeArmed = true;
    render();
    return;
  }
  removeArmed = false;
  invoke("seasonal_remove_download", { schedule: event.schedule }).catch(showError);
});

listen("seasonal", ({ payload }) => setSeasonal(payload));
invoke("seasonal_view").then(setSeasonal).catch(showError);
