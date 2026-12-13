// SPDX-License-Identifier: AGPL-3.0-or-later
import { api } from "./api.js";

const form = document.getElementById("login");
const error = document.getElementById("error");

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  error.textContent = "";
  const button = form.querySelector("button");
  button.disabled = true;
  try {
    await api("/api/auth/login", {
      method: "POST",
      body: { username: form.username.value.trim(), password: form.password.value },
      redirect: false,
    });
    location.href = "/";
  } catch (failure) {
    error.textContent = failure.message;
    form.password.value = "";
    form.password.focus();
  } finally {
    button.disabled = false;
  }
});
