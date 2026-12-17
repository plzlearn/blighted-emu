// SPDX-License-Identifier: AGPL-3.0-or-later
// The login: username, password and authenticator code. A user with no authenticator yet gets a
// setup instead (a QR code to scan, then one code), which opens the session.
import { api } from "./api.js";

const form = document.getElementById("login");
const error = document.getElementById("error");
const setupForm = document.getElementById("setup");
const setupError = document.getElementById("setup-error");
let setupToken = null;

function showSetup(setup) {
  setupToken = setup.token;
  // The server draws the QR code: squares only, no script.
  document.getElementById("setup-qr").innerHTML = setup.qr_svg ?? "";
  document.getElementById("setup-key").textContent = setup.secret.replace(/(.{4})/g, "$1 ").trim();
  form.hidden = true;
  setupForm.hidden = false;
  setupForm.code.focus();
}

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  error.textContent = "";
  const button = form.querySelector("button");
  button.disabled = true;
  try {
    const answer = await api("/api/auth/login", {
      method: "POST",
      body: {
        username: form.username.value.trim(),
        password: form.password.value,
        code: form.code.value.trim() || null,
      },
      redirect: false,
    });
    if (answer?.setup) {
      showSetup(answer.setup);
      return;
    }
    location.href = "/";
  } catch (failure) {
    error.textContent = failure.message;
    form.password.value = "";
    form.code.value = "";
    form.password.focus();
  } finally {
    button.disabled = false;
  }
});

setupForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  setupError.textContent = "";
  const button = setupForm.querySelector("button");
  button.disabled = true;
  try {
    await api("/api/auth/totp-setup", {
      method: "POST",
      body: { token: setupToken, code: setupForm.code.value.trim() },
      redirect: false,
    });
    location.href = "/";
  } catch (failure) {
    setupError.textContent = failure.message;
    setupForm.code.value = "";
    if (failure.message.includes("log in again")) {
      setupForm.hidden = true;
      form.hidden = false;
      form.password.value = "";
      error.textContent = failure.message;
      form.password.focus();
    } else {
      setupForm.code.focus();
    }
  } finally {
    button.disabled = false;
  }
});
