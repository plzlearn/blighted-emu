// SPDX-License-Identifier: AGPL-3.0-or-later
// Launcher news (everyone reads; moderators write): the posts the launcher shows, newest first,
// drafts included, an editor with a picture and a live preview, and the game's message of the
// day. Each save writes the news folder that edge-http serves to players at once.
import { api, atLeast, element, toast } from "./api.js";

const PREVIEW_DELAY_MS = 300;
const MAX_PICTURE_BYTES = 4 * 1024 * 1024;
const FORMAT_HELP =
  "An empty line starts a new paragraph. Lines starting with - or 1. make a list. " +
  "**bold**, *italic*, `code`, [link text](https://...).";

// The date of a post for the list.
function shortDate(iso) {
  return new Date(iso).toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
}

// An RFC 3339 time as the value of a datetime-local field (local time).
function localValue(iso) {
  const date = iso ? new Date(iso) : new Date();
  const local = new Date(date.getTime() - date.getTimezoneOffset() * 60000);
  return local.toISOString().slice(0, 16);
}

export function mountNews(root, user) {
  const canEdit = atLeast(user, "moderator");
  let view = null;
  let selected = null; // the post being edited, or { id: null } for a new one
  let picture = null; // the picture name of the post being edited
  let previewTimer = 0;

  const list = element("tbody");
  const newButton = element("button", { type: "button", class: "primary", disabled: !canEdit, onclick: () => edit({ id: null }) }, "New post");

  const title = element("input", { type: "text", maxlength: 200, class: "grow", "aria-label": "Title" });
  const kind = element("select", { "aria-label": "Kind" });
  const date = element("input", { type: "datetime-local", "aria-label": "Date" });
  const published = element("input", { type: "checkbox" });
  const body = element("textarea", { rows: 12, class: "news-body", "aria-label": "Text", spellcheck: true });
  const preview = element("div", { class: "news-preview" });
  const thumb = element("img", { class: "news-thumb", alt: "", hidden: true });
  const pictureInput = element("input", { type: "file", accept: "image/jpeg", "aria-label": "Picture" });
  const removePicture = element("button", { type: "button", class: "small", onclick: () => setPicture(null) }, "Remove picture");
  const saveButton = element("button", { type: "button", class: "primary", onclick: save }, "Save");
  const deleteButton = element("button", { type: "button", class: "danger", onclick: remove }, "Delete");
  const editorHead = element("h2", {}, "New post");
  const editor = element(
    "section",
    { class: "card news-editor", hidden: true },
    element("div", { class: "card-head" }, editorHead),
    element(
      "div",
      { class: "form-row" },
      element("label", { class: "grow" }, "Title", title),
      element("label", {}, "Kind", kind),
      element("label", {}, "Date", date),
      element("label", { class: "inline-check" }, published, "Published"),
    ),
    element(
      "div",
      { class: "form-row news-picture" },
      thumb,
      element("label", {}, "Picture (JPEG, at most 4 MiB; wide pictures look best)", pictureInput),
      removePicture,
    ),
    element("label", { class: "news-body-label" }, "Text", body),
    element("p", { class: "muted small-print" }, FORMAT_HELP),
    element("div", { class: "muted small-print" }, "Preview"),
    preview,
    element("div", { class: "form-row" }, saveButton, deleteButton),
  );

  const motdTitle = element("input", { type: "text", "aria-label": "Global announcement title" });
  const motdDescription = element("textarea", { rows: 3, "aria-label": "Global announcement text" });
  const motdAnnouncement = element("textarea", { rows: 2, "aria-label": "World announcement" });
  const motdWarning = element("textarea", { rows: 2, "aria-label": "World warning" });
  const motdSave = element("button", { type: "button", class: "primary", onclick: saveMotd, disabled: !canEdit }, "Save message of the day");
  const motdCard = element(
    "section",
    { class: "card" },
    element("div", { class: "card-head" }, element("h2", {}, "Message of the day (in game)")),
    element("p", { class: "muted small-print" }, "The game shows it on the world screen. Players see a change within a minute; the same text goes to every language."),
    element("div", { class: "news-motd" },
      element("label", {}, "Global announcement title", motdTitle),
      element("label", {}, "Global announcement text", motdDescription),
      element("label", {}, "World announcement", motdAnnouncement),
      element("label", {}, "World warning", motdWarning),
    ),
    element("div", { class: "form-row" }, motdSave),
  );
  const feedNote = element("span", { class: "muted" });

  root.append(
    element("div", { class: "page-head" }, element("h1", {}, "Launcher news"), element("div", { class: "spacer" }), feedNote),
    element(
      "div",
      { class: "grid-2 news-grid" },
      element(
        "div",
        {},
        element(
          "section",
          { class: "card" },
          element("div", { class: "card-head" }, element("h2", {}, "Posts"), element("div", { class: "spacer" }), newButton),
          element("p", { class: "muted small-print" }, "The launcher shows the five newest published posts; the newest is the large one. A downtime post stays on top for 24 hours."),
          element("table", { class: "clickable" },
            element("thead", {}, element("tr", {}, element("th", {}, "Title"), element("th", {}, "Kind"), element("th", {}, "Date"), element("th", {}, ""))),
            list,
          ),
        ),
        motdCard,
      ),
      editor,
    ),
  );

  for (const field of [title, kind, date, published, body, pictureInput, removePicture, motdTitle, motdDescription, motdAnnouncement, motdWarning]) {
    field.disabled = !canEdit;
  }
  saveButton.hidden = !canEdit;
  deleteButton.hidden = !canEdit;

  body.addEventListener("input", () => {
    clearTimeout(previewTimer);
    previewTimer = setTimeout(renderPreview, PREVIEW_DELAY_MS);
  });

  pictureInput.addEventListener("change", async () => {
    const file = pictureInput.files?.[0];
    if (!file) return;
    if (file.type !== "image/jpeg") {
      toast("The picture must be a JPEG.", true);
      pictureInput.value = "";
      return;
    }
    if (file.size > MAX_PICTURE_BYTES) {
      toast("The picture is larger than 4 MiB.", true);
      pictureInput.value = "";
      return;
    }
    try {
      const response = await fetch("/api/news/pictures", {
        method: "POST",
        headers: { "x-np-panel": "1", "content-type": "image/jpeg" },
        body: file,
        credentials: "same-origin",
      });
      const text = await response.text();
      if (!response.ok) throw new Error(text || `upload failed (${response.status})`);
      setPicture(JSON.parse(text).name);
      toast("Picture uploaded: save the post to use it.");
    } catch (failure) {
      toast(failure.message, true);
    }
    pictureInput.value = "";
  });

  function setPicture(name) {
    picture = name;
    thumb.hidden = !name;
    if (name) thumb.src = `/api/news/pictures/${name}`;
    else thumb.removeAttribute("src");
    removePicture.hidden = !name || !canEdit;
  }

  async function renderPreview() {
    if (!body.value.trim()) {
      preview.replaceChildren(element("span", { class: "muted" }, "Nothing yet."));
      return;
    }
    try {
      const answer = await api("/api/news/preview", { method: "POST", body: { body_markdown: body.value } });
      // The server escapes every character of the text and makes only the launcher's tags.
      preview.innerHTML = answer.html;
    } catch (failure) {
      preview.replaceChildren(element("span", { class: "error-text" }, failure.message));
    }
  }

  function edit(post) {
    selected = post;
    editor.hidden = false;
    editorHead.textContent = post.id === null ? "New post" : `Post ${post.id}`;
    title.value = post.title ?? "";
    kind.value = post.kind ?? "news";
    date.value = localValue(post.created_at);
    published.checked = post.published ?? false;
    body.value = post.body_markdown ?? "";
    setPicture(post.picture ?? null);
    deleteButton.disabled = post.id === null;
    renderList();
    renderPreview();
    title.focus();
  }

  async function save() {
    if (!title.value.trim()) {
      toast("The post needs a title.", true);
      return;
    }
    const request = {
      id: selected.id,
      kind: kind.value,
      title: title.value,
      body_markdown: body.value,
      picture,
      created_at: date.value ? new Date(date.value).toISOString() : null,
      published: published.checked,
    };
    try {
      const answer = await api("/api/news/posts", { method: "POST", body: request });
      toast(published.checked ? "Saved: players see it at their next launcher start." : "Saved as a draft: players do not see it.");
      await load();
      const saved = view.posts.find((post) => post.id === answer.id);
      if (saved) edit(saved);
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  async function remove() {
    if (selected?.id === null || selected?.id === undefined) return;
    if (!confirm(`Delete "${selected.title}"? Players stop seeing it at their next launcher start.`)) return;
    try {
      await api(`/api/news/posts/${selected.id}/delete`, { method: "POST" });
      toast("Post deleted.");
      selected = null;
      editor.hidden = true;
      await load();
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  async function saveMotd() {
    try {
      await api("/api/news/motd", {
        method: "POST",
        body: {
          title: motdTitle.value,
          description: motdDescription.value,
          announcement: motdAnnouncement.value,
          warning: motdWarning.value,
        },
      });
      toast("Message of the day saved: players see it within a minute.");
    } catch (failure) {
      toast(failure.message, true);
    }
  }

  function renderList() {
    if (!view) return;
    if (!view.posts.length) {
      list.replaceChildren(element("tr", {}, element("td", { colspan: 4, class: "muted" }, "No posts yet.")));
      return;
    }
    const label = (id) => view.kinds.find((entry) => entry.id === id)?.label ?? id;
    list.replaceChildren(
      ...view.posts.map((post) =>
        element(
          "tr",
          {
            class: selected?.id === post.id ? "selected" : "",
            tabindex: 0,
            onclick: () => edit(post),
            onkeydown: (event) => {
              if (event.key === "Enter") edit(post);
            },
          },
          element("td", {}, post.title),
          element("td", { class: post.kind === "downtime" ? "result-failed" : "" }, label(post.kind)),
          element("td", { class: "muted nowrap" }, shortDate(post.created_at)),
          element("td", {}, post.published ? "" : element("span", { class: "role-badge" }, "draft")),
        ),
      ),
    );
  }

  async function load() {
    try {
      view = await api("/api/news");
    } catch (failure) {
      list.replaceChildren(element("tr", {}, element("td", { colspan: 4, class: "error-text" }, failure.message)));
      newButton.disabled = true;
      return;
    }
    kind.replaceChildren(...view.kinds.map((entry) => element("option", { value: entry.id }, entry.label)));
    feedNote.replaceChildren("Players read ", element("a", { href: `${view.public_url}/api/news`, target: "_blank", rel: "noopener" }, `${view.public_url}/api/news`));
    if (view.motd) {
      motdTitle.value = view.motd.title;
      motdDescription.value = view.motd.description;
      motdAnnouncement.value = view.motd.announcement;
      motdWarning.value = view.motd.warning;
    } else {
      motdSave.disabled = true;
      motdCard.append(element("p", { class: "error-text" }, "No message of the day file in the news folder yet."));
    }
    renderList();
  }

  load();
  return () => clearTimeout(previewTimer);
}
