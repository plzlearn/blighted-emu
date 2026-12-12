// SPDX-License-Identifier: GPL-3.0-or-later
// The news page: the featured post as a large hero over the window backdrop, the other posts as
// picture cards below it, and a reader popup with the whole post. The body of a post comes from
// Rust as blocks of text runs (news_html.rs); it goes into the page as text only, never as HTML.
// A link opens in the browser through Rust, which checks it again.

const { invoke } = window.__TAURI__.core;

/** Indent of a list item per level of nesting, in pixels. */
const ITEM_INDENT = 18;
/** The line break inside a text run. */
const LINE_BREAK = "\n";

/** One text run as nodes: its style tags around its text, and its link. */
function spanNode(span, onError) {
  let node = document.createDocumentFragment();
  span.text.split(LINE_BREAK).forEach((part, index) => {
    if (index > 0) node.append(document.createElement("br"));
    node.append(document.createTextNode(part));
  });
  for (const [flag, tag] of [["code", "code"], ["emphasis", "em"], ["strong", "strong"]]) {
    if (span.style[flag]) {
      const wrapper = document.createElement(tag);
      wrapper.append(node);
      node = wrapper;
    }
  }
  if (span.link) {
    const link = document.createElement("a");
    link.href = span.link;
    link.append(node);
    link.addEventListener("click", (event) => {
      event.preventDefault();
      invoke("open_link", { url: span.link }).catch(onError);
    });
    // A middle or other button must not open the link inside the launcher window.
    link.addEventListener("auxclick", (event) => event.preventDefault());
    node = link;
  }
  return node;
}

/** The blocks of a post body as nodes. */
export function renderBlocks(blocks, onError) {
  const body = document.createElement("div");
  body.className = "body";
  for (const block of blocks) {
    const element = document.createElement(block.kind.type === "item" ? "div" : "p");
    if (block.kind.type === "item") {
      element.className = "item";
      element.style.paddingLeft = `${block.kind.depth * ITEM_INDENT}px`;
      const marker = document.createElement("span");
      marker.textContent = block.kind.marker;
      element.append(marker);
      const text = document.createElement("span");
      block.spans.forEach((span) => text.append(spanNode(span, onError)));
      element.append(text);
    } else {
      block.spans.forEach((span) => element.append(spanNode(span, onError)));
    }
    body.append(element);
  }
  return body;
}

/** Most posts shown as cards below the hero. */
const MAX_CARDS = 4;

/** Picture addresses already fetched, by post id. */
const pictures = new Map();
/** The id of the post the player picked for the hero; null: the pinned or newest post. */
let featuredId = null;

/** The picture of `post` as a data address, fetched once; null when it has none. */
function pictureOf(post) {
  if (!post.hasPicture) return Promise.resolve(null);
  const known = pictures.get(post.id);
  if (known) return Promise.resolve(known);
  return invoke("news_picture", { id: post.id }).then((address) => {
    if (address) pictures.set(post.id, address);
    return address ?? null;
  });
}

/** The backdrop when the featured post has no picture (bundled, index.html starts with it). */
const DEFAULT_BACKDROP = "img/backdrop-nighthaven.jpg";

/** Puts the picture of `post` behind the whole window, or the default backdrop when it has none. */
function setBackdrop(post) {
  const backdrop = document.getElementById("backdrop");
  const image = document.getElementById("backdrop-picture");
  if (!backdrop || !image) return;
  const wanted = String(post?.id ?? null);
  backdrop.dataset.post = wanted;
  const show = (address) => {
    if (backdrop.dataset.post !== wanted) return; // another post was picked meanwhile
    const next = address ?? DEFAULT_BACKDROP;
    if (image.dataset.address === next) return;
    image.dataset.address = next;
    image.classList.remove("shown");
    image.onload = () => image.classList.add("shown");
    image.src = next;
  };
  if (post) pictureOf(post).then(show);
  else show(null);
}

/** The kind and date line of a post. */
function eyebrow(post) {
  const line = document.createElement("div");
  line.className = "eyebrow";
  const kind = document.createElement("span");
  kind.className = post.downtime ? "kind downtime" : "kind";
  kind.textContent = post.kind;
  const date = document.createElement("span");
  date.textContent = post.date;
  line.append(kind, date);
  return line;
}

/** Shows the whole of `post` in the reader popup. */
function openReader(post, onError) {
  const reader = document.getElementById("reader");
  document.getElementById("reader-meta").replaceChildren(eyebrow(post));
  document.getElementById("reader-title").textContent = post.title;
  const image = document.getElementById("reader-picture");
  image.hidden = true;
  image.removeAttribute("src");
  pictureOf(post).then((address) => {
    if (!address) return;
    image.src = address;
    image.hidden = false;
  });
  document.getElementById("reader-body").replaceChildren(renderBlocks(post.blocks, onError));
  reader.hidden = false;
  document.getElementById("reader-close").focus();
}

function closeReader() {
  document.getElementById("reader").hidden = true;
}

document.getElementById("reader-close")?.addEventListener("click", closeReader);
document.getElementById("reader")?.addEventListener("click", (event) => {
  if (event.target.id === "reader") closeReader();
});
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape") closeReader();
});

/** The featured post, large. */
function heroNode(post, onError) {
  const hero = document.createElement("article");
  hero.className = post.pinned ? "hero pinned" : "hero";
  const title = document.createElement("h3");
  title.className = "hero-title";
  title.textContent = post.title;
  const preview = document.createElement("p");
  preview.className = "hero-preview";
  preview.textContent = post.preview;
  const more = document.createElement("button");
  more.type = "button";
  more.className = "read-more";
  more.textContent = "Read more";
  more.addEventListener("click", () => openReader(post, onError));
  hero.append(eyebrow(post), title, preview, more);
  return hero;
}

/** A smaller post below the hero; picking it puts it in the hero. */
function cardNode(post, pick) {
  const card = document.createElement("button");
  card.type = "button";
  card.className = "card";
  if (post.hasPicture) {
    const image = document.createElement("img");
    image.className = "card-picture";
    image.alt = "";
    image.hidden = true;
    pictureOf(post).then((address) => {
      if (!address) return;
      image.src = address;
      image.hidden = false;
    });
    card.append(image);
  }
  const text = document.createElement("span");
  text.className = "card-text";
  const title = document.createElement("span");
  title.className = "card-title";
  title.textContent = post.title;
  text.append(eyebrow(post), title);
  card.append(text);
  card.addEventListener("click", () => pick(post.id));
  return card;
}

/** Forgets the fetched pictures: fresh news may change the picture of a post. */
export function forgetPictures() {
  pictures.clear();
}

/** Shows `news` (the NewsView of news.rs) in `status` and `posts`. */
export function renderNews(news, status, posts, onError) {
  status.hidden = !news.statusLine;
  status.textContent = news.statusLine ?? "";
  const all = news.posts;
  const featured =
    all.find((post) => post.id === featuredId) ?? all.find((post) => post.pinned) ?? all[0];
  setBackdrop(featured ?? null);
  if (!featured) {
    posts.replaceChildren();
    return;
  }
  const pick = (id) => {
    featuredId = id;
    renderNews(news, status, posts, onError);
  };
  const cards = document.createElement("div");
  cards.className = "cards";
  cards.append(
    ...all
      .filter((post) => post !== featured)
      .slice(0, MAX_CARDS)
      .map((post) => cardNode(post, pick)),
  );
  posts.replaceChildren(heroNode(featured, onError), cards);
}
