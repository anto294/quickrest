"use strict";

// The page of QuickRest: a sidebar, and a view per address (#/, #/plans, #/plans/<id>,
// #/plans/new, #/storages, #/activity, #/settings). Every view is built from the API's
// JSON as DOM nodes only. Every change carries the X-Requested-With header the gateway's
// CSRF check wants (ui.js, api()).

// ---------------------------
//   Settings
// ---------------------------

// STATE and VIEWS are in ui.js: the views, loaded before this file, fill VIEWS.
// The sidebar: [route, icon].
const NAV = [["dashboard", "dashboard"], ["plans", "plans"], ["storages", "storage"], ["activity", "activity"], ["report", "shield"], ["approvals", "people"], ["settings", "settings"]];
// Where the browser keeps whether the sidebar shows icons only.
const COLLAPSED_KEY = "nav-collapsed";
// How often the status is read again.
const POLL_MS = 4000;
// How often the words of "3 minutes ago" move on.
const TIMES_MS = 30000;
// Where the browser keeps, for this session, the alerts already shown.
const ALERTS_SEEN_KEY = "alerts-seen";
// A page of this site, as the fragment of its address: only such a page is followed after
// the login (login.js, the same).
const ASKED_PAGE = /^#\/[A-Za-z0-9_\-/]{0,200}$/;
// Where login.js keeps the page asked for while the provider's login goes elsewhere.
const AFTER_LOGIN_KEY = "after-login";

// ---------------------------
//   Data
// ---------------------------

// Read the configuration.
async function loadConfig() {
  const answer = await api("GET", "/api/v1/config");
  if (answer.ok) {
    STATE.config = answer.data;
    showInstance();
  }
  return answer.ok;
}

// The name of this install, if it has one.
function instanceName() {
  return (STATE.config && STATE.config.settings && STATE.config.settings.instance_name) || "";
}

// Show the instance's name under the product's, and in the tab's title.
function showInstance() {
  const node = document.getElementById("instance");
  node.textContent = instanceName();
  node.hidden = !instanceName();
  STATE.titleBase = `${document.getElementById("title").textContent || "QuickRest"} · ${instanceName() || "QuickRest"}`;
  showTabState();
}

// Read the status (operations, plans' last runs, kit, checks).
async function loadStatus() {
  STATE.lastTry = Date.now();
  const answer = await api("GET", "/api/v1/status");
  if (!answer.ok) {
    // No answer, or a proxy's own while QuickRest starts again behind it.
    if (answer.status === 0 || answer.status >= 502) connectionLost();
    return false;
  }
  connectionBack();
  sessionBack();
  STATE.status = answer.data;
  document.getElementById("version").textContent = `v${answer.data.version}`;
  drawNav();
  showTabState();
  return true;
}

// ---------------------------
//   Connection
// ---------------------------

// The band that says the server answers no more: since when, and in how many seconds the
// page asks again (every POLL_MS), with a button to ask now. null while it answers.
let offlineBand = null;

// The server did not answer: show the band (once), its seconds counted down.
function connectionLost() {
  if (offlineBand) return;
  const since = Date.now();
  const text = el("span");
  const draw = () => {
    const left = Math.max(1, Math.ceil(((STATE.lastTry || since) + POLL_MS - Date.now()) / 1000));
    const at = new Date(since);
    text.textContent = t("offline.text", { since: clock(at.getHours(), at.getMinutes()), seconds: left });
  };
  offlineBand = el("div", { class: "offline-band", role: "alert" }, icon("warning"), text,
    button(t("action.try_now"), async () => {
      if (await loadStatus()) await refresh();
    }, "secondary small", "refresh"));
  offlineBand.timer = setInterval(draw, 1000);
  draw();
  document.querySelector(".main").prepend(offlineBand);
}

// The server answers again: the band goes, a toast says so, and everything is read again.
function connectionBack() {
  if (!offlineBand) return;
  clearInterval(offlineBand.timer);
  offlineBand.remove();
  offlineBand = null;
  toast(t("offline.back"), "ok");
  refresh();
}

// ---------------------------
//   Session
// ---------------------------

// The band that says the session is over, while something written here is not saved; else null.
let sessionBand = null;

// The session is over: to the login, and after it back to this page. Not with something written
// and not saved: leaving would lose it, and the browser would ask about it at every reading of
// the status. A band leads to the login in another tab, whose session this page then has too.
function sessionOver() {
  if (!panelDirty() && !viewDirty()) {
    location.href = `/login${location.hash}`;
    return;
  }
  if (sessionBand) return;
  sessionBand = el("div", { class: "offline-band", role: "alert" }, icon("warning"), el("span", { text: t("session.over") }),
    el("a", { href: "/login", target: "_blank", rel: "noopener", class: "button secondary small", text: t("action.login") }));
  document.querySelector(".main").prepend(sessionBand);
}

// Logged in again, in another tab: the band goes, and what this person may do is read again.
function sessionBack() {
  if (!sessionBand) return;
  sessionBand.remove();
  sessionBand = null;
  toast(t("session.back"), "ok");
  refresh();
}

// ---------------------------
//   Configuration as code
// ---------------------------

// What the file of configuration as code made at its last reading; null without one.
function declared() {
  return (STATE.status && STATE.status.declared) || null;
}

// Whether the file names the item of kind ("plans", "storages") called name.
function fromFile(kind, name) {
  const status = declared();
  return Boolean(status && (status[kind] || []).includes(name));
}

// The badge of an item the file names.
function fromFileBadge() {
  return el("span", { class: "badge info", title: t("declared.badge_help", { file: declared().file }), text: t("declared.badge") });
}

// The banner over an item of kind ("plan", "storage") the file names: changed there only.
function fromFileBanner(kind) {
  return banner("info", t(`declared.${kind}_banner`, { file: declared().file }));
}

// ---------------------------
//   The browser's tab
// ---------------------------

// The tab icon, read once: a dot is drawn on it when a plan fails.
let faviconText = null;

// Say in the browser's tab what matters from another tab: while an operation runs, how far
// it is ("45% · Backup · Documents"); else how many plans fail, "(2)", with a red dot on
// the icon.
async function showTabState() {
  const ops = (STATE.status && STATE.status.operations) || [];
  const running = ops.find((op) => op.status === "running");
  const failing = ((STATE.board && STATE.board.plans) || []).filter((p) => p.state === "failing").length;
  let prefix = "";
  if (running) {
    const done = running.progress && typeof running.progress.percent_done === "number" ? `${percent(running.progress.percent_done)} · ` : "";
    prefix = `${done}${t(`kind.${running.kind}`)} · ${running.plan ? planName(running.plan) : repoName(running.repo)} — `;
  } else if (failing) prefix = `(${failing}) `;
  document.title = `${prefix}${STATE.titleBase || "QuickRest"}`;
  const link = document.querySelector("link[rel=icon]");
  if (!link) return;
  if (!failing) {
    link.href = "/static/favicon.svg";
    return;
  }
  if (faviconText === null) {
    const answer = await fetch("/static/favicon.svg").catch(() => null);
    faviconText = answer && answer.ok ? await answer.text() : "";
  }
  if (!faviconText.includes("</svg>")) return;
  // Our own icon (a 64 by 64 box) with a red dot in its corner, as a data: address.
  const marked = faviconText.replace("</svg>", '<circle cx="50" cy="14" r="12" fill="#ff4d4d" stroke="#0b1528" stroke-width="4"/></svg>');
  link.href = `data:image/svg+xml,${encodeURIComponent(marked)}`;
}

// Read the dashboard of the last 90 days.
async function loadBoard() {
  const answer = await api("GET", "/api/v1/dashboard?days=90");
  if (answer.ok) STATE.board = answer.data;
  showTabState();
  return answer.ok;
}

// Read the login: user name, where it comes from, whether the second factor is on, the roles.
async function loadAuth() {
  const answer = await api("GET", "/api/v1/auth");
  if (answer.ok) STATE.auth = answer.data;
  return answer.ok;
}

// ---------------------------
//   Roles
// ---------------------------

// Whether the person logged in may: "view", "run" (backups, checks, tests), "restore"
// (browse the snapshots' files, restore, download) or "admin" (everything else). The core
// decides again on every request: this only keeps out of sight what would be refused.
function can(need) {
  const roles = (STATE.auth && STATE.auth.roles) || [];
  if (roles.includes("admin")) return true;
  if (need === "view") return roles.length > 0;
  if (need === "run") return roles.includes("operator");
  if (need === "restore") return roles.includes("restorer");
  return false;
}

// The rclone providers (web/providers.json) and their logos (web/brands.json), read once.
async function loadProviders() {
  if (STATE.providers) return STATE.providers;
  const [providers, brands] = await Promise.all([fetch("/static/providers.json"), fetch("/static/brands.json")]);
  STATE.brands = brands.ok ? await brands.json() : { backends: {}, s3: {} };
  STATE.providers = providers.ok ? (await providers.json()).providers : [];
  return STATE.providers;
}

// A plan by ID; none before the configuration is read (the status may come first).
function planOf(id) {
  return ((STATE.config && STATE.config.plans) || []).find((p) => p.id === id);
}

// A plan's name, or its ID.
function planName(id) {
  const plan = planOf(id);
  return plan ? plan.name : id || "—";
}

// A storage by ID.
function storageOf(id) {
  return (STATE.config.storages || []).find((s) => s.id === id);
}

// The codes of a repository whose bucket, container or share is not there; and of all those that are not
// where they should be, or could not be made.
const NO_FIRST = ["bucket_missing", "container_missing", "share_missing"];
const NOT_MADE = ["repo_missing", "repo_init_failed", ...NO_FIRST];

// How many folders restic's own REST server takes in an address: one more, and it answers
// "404 Not Found" to whoever creates a repository there.
const REST_FOLDERS = 2;

// What to say of a repository at path in a storage when its address holds more folders than
// restic's REST server takes; "" when it does not, or the storage is of another kind. Only
// said, never refused: a proxy before the server may take some of the folders away.
function restDepthText(storageId, path) {
  const storage = storageOf(storageId);
  if (!storage || storage.kind !== "rest") return "";
  // After the scheme and the host: what is left of the address, without a name and password.
  const above = (storage.location || "").replace(/^[a-z]+:\/\/[^/]*/i, "");
  const folders = [...above.split("/"), ...(path || "").split("/")].map((part) => part.trim()).filter(Boolean);
  if (folders.length <= REST_FOLDERS) return "";
  return t("storage.rest_depth", { address: folders.map((part) => decodedPart(part)).join("/"), n: number(folders.length), most: number(REST_FOLDERS) });
}

// A part of an address as a person reads it ("My%20NAS" is "My NAS"), or as it is.
function decodedPart(part) {
  try {
    return decodeURIComponent(part);
  } catch {
    return part;
  }
}

// A repository's name, or its ID.
function repoName(id) {
  const repo = ((STATE.config && STATE.config.repos) || []).find((r) => r.id === id);
  return repo ? repo.name : id || "—";
}

// The dashboard's entry of a plan.
function boardPlan(id) {
  return ((STATE.board && STATE.board.plans) || []).find((p) => p.id === id) || {};
}

// The status's entry of a plan (last, last good, next, verified, doubts, copies).
function statusPlan(id) {
  return ((STATE.status && STATE.status.plans) || []).find((p) => p.id === id) || {};
}

// Queue an operation; report it, a duplicate or an error.
async function queue(path, body) {
  const answer = await api("POST", path, body);
  if (answer.ok) queuedToast(answer.data.id);
  else toast(errorText(answer.data), "error");
  await loadStatus();
  return answer;
}

// ---------------------------
//   Routes
// ---------------------------

// A part of an address as written: its %xx read, or the part as it is when they are not
// valid (an address typed by hand, "#/plans/%"), never an error that leaves the page empty.
function addressPart(part) {
  try {
    return decodeURIComponent(part);
  } catch {
    return part;
  }
}

// The route of the address: { name, id, tab }.
function parseRoute() {
  const parts = location.hash.replace(/^#\/?/, "").split("/").filter(Boolean).map(addressPart);
  const name = NAV.some(([n]) => n === parts[0]) ? parts[0] : "dashboard";
  return { name, id: parts[1] || "", tab: parts[2] || "" };
}

// Go to a route (an address under #/).
function go(path) {
  if (location.hash === `#/${path}`) render();
  else location.hash = `#/${path}`;
}

// The page an address shows, without its tab: "#/plans/x/runs" is "plans/x".
function pageOf(hash) {
  return hash.replace(/^#\/?/, "").split("/").slice(0, 2).join("/");
}

// Set the title, the crumb and the actions of the top bar.
function setHeader(title, crumb = null, ...actions) {
  document.getElementById("title").textContent = title;
  STATE.titleBase = `${title} · ${instanceName() || "QuickRest"}`;
  showTabState();
  const crumbNode = clear(document.getElementById("crumb"));
  if (crumb) crumbNode.append(link(`#/${crumb[0]}`, crumb[1]));
  clear(document.getElementById("actions")).append(...actions.filter(Boolean));
}

// Draw the sidebar, with the count of running operations next to Activity.
function drawNav() {
  const nav = clear(document.getElementById("nav"));
  const running = ((STATE.status && STATE.status.operations) || []).filter((o) => o.status === "running").length;
  const waiting = (STATE.auth && STATE.auth.approvals_waiting) || 0;
  for (const [name, iconName] of NAV) {
    // Approvals only with four eyes on, or while one of them is still listed.
    if (name === "approvals" && !(STATE.auth && (STATE.auth.four_eyes || waiting))) continue;
    const current = STATE.route.name === name;
    const item = el("a", { href: `#/${name}`, class: `nav-item${current ? " on" : ""}`, title: t(`nav.${name}`), "aria-current": current ? "page" : null }, icon(iconName), el("span", { text: t(`nav.${name}`) }));
    if (name === "activity" && running) item.append(el("b", { class: "count", text: running, title: t("status.running_count", { count: running }) }));
    if (name === "approvals" && waiting) item.append(el("b", { class: "count", text: waiting, title: t("approval.waiting_count", { count: waiting }) }));
    nav.append(item);
  }
}

// Whether this browser keeps the sidebar to icons only.
function savedCollapsed() {
  try {
    return localStorage.getItem(COLLAPSED_KEY) === "1";
  } catch {
    return false;
  }
}

// Show the sidebar with icons only (collapsed) or with names.
function setCollapsed(collapsed) {
  document.body.classList.toggle("nav-collapsed", collapsed);
  const button = document.getElementById("collapse");
  const label = t(collapsed ? "nav.expand" : "nav.collapse");
  button.title = label;
  button.setAttribute("aria-label", label);
  button.setAttribute("aria-expanded", String(!collapsed));
}

// Close the phone's side menu, its button told so too.
function closeNav() {
  document.body.classList.remove("nav-open");
  document.getElementById("menu").setAttribute("aria-expanded", "false");
}

// The page being drawn (its promise), and whether another was asked for meanwhile.
let drawing = null;
let drawAgain = false;
// How many pages were drawn until now.
let drawn = 0;
// How long a new page waits for the one still being drawn. A view that reads from the API
// before it draws (the report) would else write its title, its buttons and its banners
// into the page that came after it. Past this the new page is drawn anyway: a view whose
// request never ends must not hold the whole page.
const DRAW_WAIT_MS = 1500;

// Draw the view of the route. One page is drawn at a time: asked for again while one is
// being drawn, the route is drawn once more when that one is done (or late), as it is then. The
// same page waits for that when somebody has begun to write in it meanwhile (redrawIfStale()).
async function render() {
  if (drawing) {
    drawAgain = true;
    return drawing;
  }
  drawing = (async () => {
    do {
      drawAgain = false;
      const page = location.hash;
      await Promise.race([draw(), new Promise((resolve) => setTimeout(resolve, DRAW_WAIT_MS))]);
      if (drawAgain && location.hash === page && busy()) {
        STATE.stale = true;
        drawAgain = false;
      }
    } while (drawAgain);
  })();
  try {
    await drawing;
  } finally {
    drawing = null;
    updateAlerts();
  }
  return undefined;
}

// How long at most the place of a page drawn again is held: a repository may take long to read.
const PLACE_HELD_MS = 15000;
// Lets go of the place held now, if one is.
let letGoOfPlace = () => {};

// A page is about to be drawn again in box, because an operation started or ended, or something
// changed elsewhere: what one reads stays where it is. For a moment the page is empty, shorter
// than where one has scrolled to, and the browser would go to its top: it is kept as tall as it
// was until all of it is there. A table that scrolls in a box of its own goes back to its place.
// What it gives is called once the view was drawn: what is still being read has its gray bars.
function holdPlace(box) {
  const tall = box.offsetHeight;
  const tables = () => [...box.querySelectorAll(".table-scroll.long")];
  const tops = tables().map((table) => table.scrollTop);
  letGoOfPlace();
  let drawnWhole = false;
  let placed = 0;
  const look = () => {
    for (const table of tables().slice(placed)) {
      table.scrollTop = tops[placed] || 0;
      placed += 1;
    }
    if (drawnWhole && !box.querySelector(".skeleton")) letGo();
  };
  const watch = new MutationObserver(look);
  const letGo = () => {
    watch.disconnect();
    clearTimeout(timer);
    box.style.minHeight = "";
    letGoOfPlace = () => {};
  };
  const timer = setTimeout(letGo, PLACE_HELD_MS);
  letGoOfPlace = letGo;
  box.style.minHeight = `${tall}px`;
  watch.observe(box, { childList: true, subtree: true });
  return () => {
    drawnWhole = true;
    if (letGoOfPlace === letGo) look();
  };
}

// Draw the view of the route, in a box of its own inside the view: a view still reading
// from the API when the next page is drawn then writes into a box no longer in the page.
async function draw() {
  // What was held back shows now.
  STATE.stale = false;
  STATE.route = parseRoute();
  const box = document.getElementById("view");
  let whole = () => {};
  if (STATE.placesOf === pageOf(location.hash)) whole = holdPlace(box);
  else {
    // Another page: the lists start again from their first rows.
    letGoOfPlace();
    STATE.placesOf = pageOf(location.hash);
    STATE.places.clear();
  }
  drawNav();
  closeNav();
  const view = el("div", { class: "view-page" });
  clear(box).append(view);
  clear(document.getElementById("banners"));
  if (!STATE.config) {
    // It could not be read: said, and read again with the status (follow()).
    view.append(banner("error", t("offline.not_read"), button(t("action.try_now"), refresh, "secondary small", "refresh")));
    return;
  }
  drawn += 1;
  STATE.pageLabel = "";
  await VIEWS[STATE.route.name](view);
  // Another page was drawn meanwhile: what follows is that page's to do.
  if (!view.isConnected) return;
  whole();
  markChanges(view);
  // A view may name its page more closely than its title (a part of the settings).
  rememberPage(location.hash || "#/", STATE.pageLabel || document.getElementById("title").textContent);
  approvalsBanner();
  deletionsBanner();
}

// How long a change of page waits for the new view before it fades in what is drawn so far
// (the rest of it, read from the API, comes in place after).
const FADE_WAIT_MS = 80;

// Draw a new page with a short cross-fade from the old one, where the browser can (the View
// Transitions API); else at once. The fade does not wait for the API: the old page shows,
// frozen, only until the new one is drawn or FADE_WAIT_MS has passed.
function crossFade(draw) {
  if (!document.startViewTransition || document.hidden) return draw();
  let done;
  const fade = document.startViewTransition(() => {
    done = draw();
    return Promise.race([done, new Promise((resolve) => setTimeout(resolve, FADE_WAIT_MS))]);
  });
  // Cut short by the next one, or by a window that changes size: the page is drawn all the same.
  fade.ready.catch(() => {});
  return done;
}

// For an admin, under the bell: requests of others wait for an approval.
function approvalsBanner() {
  const waiting = (STATE.auth && STATE.auth.approvals_waiting) || 0;
  const banners = document.getElementById("banners");
  const old = banners.querySelector("[data-approvals]");
  if (old) old.remove();
  if (!waiting || !can("admin") || STATE.route.name === "approvals") return;
  const node = banner("warning", t("approval.waiting_banner", { count: waiting }), button(t("action.open"), () => go("approvals"), "secondary small"));
  node.dataset.approvals = "";
  banners.append(node);
}

// Read everything again and redraw.
async function refresh() {
  await Promise.all([loadConfig(), loadStatus(), loadBoard(), loadAuth()]);
  if (busy()) STATE.stale = true;
  else await render();
}

// The operations that were queued or running before and are over now: each said to a screen
// reader and kept under the bell ("Backup · Documents: Success"). The status has only what is
// under way, so how they ended is read from the history, all of them at once.
async function tellEnded(before) {
  const waiting = (status) => ["queued", "running"].includes(status);
  const under = ((STATE.status && STATE.status.operations) || []).filter((op) => waiting(op.status)).map((op) => op.id);
  const over = before.filter(([id, status]) => waiting(status) && !under.includes(id)).map(([id]) => id);
  if (!over.length) return;
  const answer = await api("GET", "/api/v1/operations?limit=100");
  if (!answer.ok || !Array.isArray(answer.data)) return;
  // The history has the newest first: they are told in the order they were asked for.
  for (const op of answer.data.filter((one) => over.includes(one.id) && !waiting(one.status)).reverse()) {
    // A file that somebody waits for: said where they are, and there to take.
    if (op.kind === "archive" && op.status === "success" && can("restore")) {
      toast(t("archive.is_ready", { name: archiveName(op) }), "ok", [t("action.download"), () => takeArchive(op.repo, op.summary.ready)]);
      continue;
    }
    if (op.kind === "archive" && op.status === "failed" && can("restore")) {
      toast(t("archive.not_ready", { name: archiveName(op), error: t(`error.${op.error_code || "unknown"}`) }), "error", [t("action.open"), () => showOperation(op.id)]);
      continue;
    }
    const text = `${t(`kind.${op.kind}`)} · ${op.plan ? planName(op.plan) : repoName(op.repo)}: ${t(`status.${op.status}`)}`;
    announce(text);
    remember(text, { success: "ok", warning: "warning", failed: "error" }[op.status] || "info", [t("action.open"), () => showOperation(op.id)]);
  }
}

// Whether the status is being read now: a server slower than POLL_MS is not asked again
// before it answered.
let polling = false;

// Every POLL_MS: the status; the views that follow operations live redraw.
async function tick() {
  if (document.hidden || polling) return;
  polling = true;
  try {
    await follow();
  } finally {
    polling = false;
  }
}

// Read the status and show what changed since the one before. A view with something open over
// it, or being written, is drawn again once that is over (busy(), redrawIfStale()).
async function follow() {
  const before = JSON.stringify(((STATE.status && STATE.status.operations) || []).map((o) => [o.id, o.status]));
  const readBefore = declared() && declared().at;
  const waitingBefore = STATE.auth && STATE.auth.approvals_waiting;
  await Promise.all([loadStatus(), STATE.auth && STATE.auth.four_eyes ? loadAuth() : null]);
  deletionsBanner();
  if (STATE.auth && STATE.auth.approvals_waiting !== waitingBefore) {
    drawNav();
    approvalsBanner();
  }
  // What could not be read when the page opened is read now: without it the page is empty, or
  // shows a person less than they may do.
  const missing = [[STATE.config, loadConfig], [STATE.auth, loadAuth], [STATE.board, loadBoard]].filter(([have]) => !have);
  if ((await Promise.all(missing.map(([, load]) => load()))).some(Boolean)) STATE.stale = true;
  const after = JSON.stringify(((STATE.status && STATE.status.operations) || []).map((o) => [o.id, o.status]));
  if (before !== after) tellEnded(JSON.parse(before));
  // The file of configuration as code read again (a reload) may have changed anything; and what
  // is saved in another page, by another person or by a script changes the revision.
  const moved = Boolean(STATE.config && STATE.status && STATE.status.config_rev && STATE.status.config_rev !== STATE.config.rev);
  const reread = moved || (declared() && declared().at) !== readBefore;
  if (before !== after || reread) await Promise.all([loadBoard(), loadConfig()]);
  // The plan list redraws its own rows (data-live), so a search being typed keeps its focus.
  const follows = STATE.route.name === "dashboard" || (STATE.route.name === "plans" && STATE.route.id);
  if (reread || (before !== after && follows)) STATE.stale = true;
  if (busy()) return;
  if (STATE.stale) {
    await render();
    return;
  }
  for (const live of document.querySelectorAll("[data-live]")) if (live.refresh) await live.refresh();
  markChanges(document.getElementById("view"));
}

// ---------------------------
//   Page asked for
// ---------------------------

// Back from the provider's login, on the dashboard: go on to the page asked for before it,
// once (the key is removed), and only to a page of this site.
function pageAfterLogin() {
  let page = "";
  try {
    page = sessionStorage.getItem(AFTER_LOGIN_KEY) || "";
    sessionStorage.removeItem(AFTER_LOGIN_KEY);
  } catch {
    return;
  }
  if (ASKED_PAGE.test(page) && (!location.hash || location.hash === "#/")) history.replaceState(null, "", page);
}

// ---------------------------
//   Alerts
// ---------------------------

// The alerts already shown in this session, by their text.
function seenAlerts() {
  try {
    return new Set(JSON.parse(sessionStorage.getItem(ALERTS_SEEN_KEY) || "[]"));
  } catch {
    return new Set();
  }
}

// Keep the alerts shown in this session.
function keepSeenAlerts(seen) {
  try {
    sessionStorage.setItem(ALERTS_SEEN_KEY, JSON.stringify([...seen]));
  } catch {
    // Nothing to keep them in: they open again on the next page.
  }
}

// The bell: hidden with no alerts, else their count in the color of the worst; the
// popover opens by itself once for each alert not seen yet in this session, and closes with
// the last of them (not while a page is being drawn, which takes them all away and puts
// back its own): it would stay open with nothing in it.
function updateAlerts() {
  const list = [...document.getElementById("banners").children];
  const bell = document.getElementById("alerts-button");
  const popover = document.getElementById("alerts");
  drawMessages();
  bell.hidden = !list.length && !STATE.messages.length;
  document.getElementById("alerts-title").hidden = !list.length;
  bell.classList.remove("error", "warning", "info");
  document.getElementById("alerts-count").textContent = list.length ? String(list.length) : "";
  if (!list.length) {
    // Only messages: a plain bell, without a count.
    bell.title = t("alerts.recent");
    for (const node of [bell, popover]) node.setAttribute("aria-label", t("alerts.recent"));
    if (bell.hidden && !drawing && popover.matches(":popover-open")) popover.hidePopover();
    return;
  }
  const worst = list.some((n) => n.classList.contains("error")) ? "error" : list.some((n) => n.classList.contains("warning")) ? "warning" : "info";
  bell.classList.add(worst);
  const label = t("alerts.count", { count: list.length });
  bell.title = label;
  for (const node of [bell, popover]) node.setAttribute("aria-label", label);
  const seen = seenAlerts();
  const fresh = list.map((n) => n.textContent).filter((text) => !seen.has(text));
  if (fresh.length) {
    for (const text of fresh) seen.add(text);
    keepSeenAlerts(seen);
    if (!popover.matches(":popover-open") && !document.getElementById("dialog").open) popover.showPopover();
  }
}

// The messages of this page under the alerts, newest first, each with when and its button.
function drawMessages() {
  const box = document.getElementById("recent-messages");
  box.hidden = !STATE.messages.length;
  clear(document.getElementById("messages")).append(...STATE.messages.map((message) => el("li", { class: `message ${message.kind}` },
    icon(message.kind === "error" ? "error" : message.kind === "warning" ? "warning" : message.kind === "ok" ? "check" : "info"),
    el("span", { class: "message-text", text: message.text }),
    ticking(el("small", { class: "muted", title: when(message.at), text: relative(message.at) }), message.at),
    message.action ? button(message.action[0], message.action[1], "link small") : null)));
}

// Follow what the views put in the alerts, and close them when one of their buttons is used.
function watchAlerts() {
  let pending = false;
  new MutationObserver(() => {
    if (pending) return;
    pending = true;
    queueMicrotask(() => {
      pending = false;
      updateAlerts();
    });
  }).observe(document.getElementById("banners"), { childList: true });
  // Under the bell, its right edge on the bell's.
  document.getElementById("alerts").addEventListener("beforetoggle", (event) => {
    if (event.newState !== "open") return;
    const place = document.getElementById("alerts-button").getBoundingClientRect();
    event.target.style.top = `${place.bottom + 8}px`;
    event.target.style.right = `${Math.max(8, window.innerWidth - place.right)}px`;
  });
  document.getElementById("alerts").addEventListener("click", (event) => {
    if (!event.target.closest("button")) return;
    document.getElementById("alerts").hidePopover();
    keyboardToBell();
  });
}

// Keep every endless animation (the dot of a running badge, a bar that sweeps, a spinner) on
// the page's clock. A view redraws its rows on each status, and the new dot would start again
// from its first frame, a jump from the faint middle of a beat to full; on the page's clock
// it goes on where the one it replaces was. Under less motion nothing is endless: no change.
function watchSteps() {
  new MutationObserver(() => {
    for (const animation of document.getAnimations()) {
      if (animation.startTime === 0 || !animation.effect || animation.effect.getTiming().iterations !== Infinity) continue;
      animation.startTime = 0;
    }
  }).observe(document.body, { childList: true, subtree: true });
}

// ---------------------------
//   Start
// ---------------------------

document.addEventListener("DOMContentLoaded", async () => {
  pageAfterLogin();
  await loadI18n();
  applyIcons(document);
  for (const [id, label] of [["menu", "nav.menu"], ["panel-close", "action.close"], ["dialog-close", "action.close"], ["logout", "action.logout"]]) {
    const node = document.getElementById(id);
    node.title = t(label);
    node.setAttribute("aria-label", t(label));
  }
  document.getElementById("dialog-close").addEventListener("click", closeDialog);
  document.getElementById("panel-close").addEventListener("click", leavePanel);
  // Escape closes the side panel when no dialog is over it. The key is taken here: the browser
  // would else take the same press to close at once the question it opens (lose the changes?).
  document.addEventListener("keydown", (event) => {
    if (event.key !== "Escape" || document.getElementById("dialog").open || document.getElementById("panel").hidden) return;
    event.preventDefault();
    leavePanel();
  });
  // Typing or choosing in the side panel makes it hold changes not saved (ui.js, leavePanel()).
  for (const kind of ["input", "change"]) {
    document.getElementById("panel-body").addEventListener(kind, (event) => {
      // A search only filters what is shown: nothing to lose.
      if (event.target.type === "search") return;
      document.getElementById("panel").dataset.dirty = "1";
    });
  }
  // Leaving or reloading the page with them asks the browser's own question.
  window.addEventListener("beforeunload", (event) => {
    if (panelDirty() || viewDirty()) event.preventDefault();
  });
  document.getElementById("menu").addEventListener("click", () => {
    const open = document.body.classList.toggle("nav-open");
    document.getElementById("menu").setAttribute("aria-expanded", String(open));
  });
  watchAlerts();
  watchSteps();
  watchPaletteKey();
  watchShortcuts();
  document.body.classList.toggle("compact", savedDensity() === "compact");
  // The tables drawn in the view, now or once read, get their cells named.
  const view = document.getElementById("view");
  let labelling = false;
  new MutationObserver(() => {
    if (labelling) return;
    labelling = true;
    requestAnimationFrame(() => {
      labelling = false;
      labelCells(view);
    });
  }).observe(view, { childList: true, subtree: true });
  document.getElementById("search-button").addEventListener("click", openPalette);
  setCollapsed(savedCollapsed());
  document.getElementById("collapse").addEventListener("click", () => {
    const collapsed = !document.body.classList.contains("nav-collapsed");
    setCollapsed(collapsed);
    try {
      localStorage.setItem(COLLAPSED_KEY, collapsed ? "1" : "");
    } catch {
      // Nothing to keep it in: it lasts for this page.
    }
  });
  document.getElementById("scrim").addEventListener("click", closeNav);
  // The top bar shades once the page is scrolled under it.
  const topbar = document.querySelector(".topbar");
  window.addEventListener("scroll", () => topbar.classList.toggle("scrolled", window.scrollY > 0), { passive: true });
  document.getElementById("logout").addEventListener("click", async () => {
    await api("POST", "/api/v1/logout");
    location.href = "/login";
  });
  // How many times one went to another page, and the address one was at while it is asked whether
  // the changes there may be lost.
  let turns = 0;
  let from = null;
  window.addEventListener("hashchange", async (event) => {
    const mine = (turns += 1);
    const to = new URL(event.newURL).hash;
    leaveDialog(to);
    if (panelDirty() || viewDirty()) {
      // Going to another page with changes not saved: asked first; kept, the address goes back.
      from ??= new URL(event.oldURL).hash;
      history.replaceState(null, "", from);
      const may = (await leavePanel(true)) && (await leaveView());
      // Another page was chosen meanwhile: it is that one's to open, or to ask.
      if (mine !== turns) return;
      from = null;
      if (!may) return;
      history.pushState(null, "", to);
    } else {
      from = null;
      // The page one leaves may have written its own address over this one in the meantime (a
      // section of the settings, once the changes in another were given up).
      if (location.hash !== to) history.replaceState(null, "", to);
    }
    closePanel(true);
    // Another page, or another plan, starts at its top; a tab of the same one keeps the place.
    const fresh = pageOf(new URL(event.oldURL).hash) !== pageOf(location.hash);
    const before = drawn;
    crossFade(async () => {
      if (fresh) window.scrollTo(0, 0);
      if (drawn === before) await render();
      // The status, read before the old page began to fade, drew the new one already: once more
      // would take away what somebody writes in it.
      else if (view.contains(document.activeElement)) return;
      // The keyboard and a screen reader start on the new page's title.
      document.getElementById("title").focus({ preventScroll: true });
    });
  });
  await refresh();
  STATE.timer = setInterval(tick, POLL_MS);
  setInterval(tickTimes, TIMES_MS);
  if (can("admin") && STATE.config && STATE.config.settings && !STATE.config.settings.ui_mode) chooseMode();
});

// ---------------------------
//   Mode
// ---------------------------

// The first time in, choose how much the page shows: basic or advanced. Saved on the
// server for every browser; changed later in Settings, General. Closing without a choice
// asks again next time, and shows every option meanwhile.
function chooseMode() {
  const pick = async (mode) => {
    const error = el("p", { class: "error", role: "alert" });
    if (!(await saveSettings({ ui_mode: mode }, body, error))) {
      body.append(error);
      return;
    }
    closeDialog();
  };
  const choice = (mode, iconName) => el("button", { type: "button", class: "template", onclick: () => pick(mode) },
    el("span", { class: "template-head" }, icon(iconName), el("strong", { text: t(`mode.${mode}`) })),
    el("small", { class: "muted", text: t(`mode.${mode}_help`) }));
  const body = el("div", { class: "stack" },
    el("p", { text: t("mode.intro") }),
    el("div", { class: "template-list mode-list" }, choice("basic", "check"), choice("advanced", "settings")),
    el("p", { class: "muted small", text: t("mode.later") }));
  openDialog(t("mode.choose_title"), body);
}
