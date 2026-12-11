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
const NAV = [["dashboard", "dashboard"], ["plans", "plans"], ["storages", "storage"], ["activity", "activity"], ["settings", "settings"]];
// Where the browser keeps whether the sidebar shows icons only.
const COLLAPSED_KEY = "nav-collapsed";
// How often the status is read again.
const POLL_MS = 4000;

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
  document.title = `${document.getElementById("title").textContent || "QuickRest"} · ${instanceName() || "QuickRest"}`;
}

// Read the status (operations, plans' last runs, kit, checks).
async function loadStatus() {
  const answer = await api("GET", "/api/v1/status");
  if (!answer.ok) return false;
  STATE.status = answer.data;
  document.getElementById("version").textContent = `v${answer.data.version}`;
  drawNav();
  return true;
}

// Read the dashboard of the last 90 days.
async function loadBoard() {
  const answer = await api("GET", "/api/v1/dashboard?days=90");
  if (answer.ok) STATE.board = answer.data;
  return answer.ok;
}

// Read the login: user name, where it comes from, whether the second factor is on.
async function loadAuth() {
  const answer = await api("GET", "/api/v1/auth");
  if (answer.ok) STATE.auth = answer.data;
  return answer.ok;
}

// The rclone providers (web/providers.json) and their logos (web/brands.json), read once.
async function loadProviders() {
  if (STATE.providers) return STATE.providers;
  const [providers, brands] = await Promise.all([fetch("/static/providers.json"), fetch("/static/brands.json")]);
  STATE.brands = brands.ok ? await brands.json() : { backends: {}, s3: {} };
  STATE.providers = providers.ok ? (await providers.json()).providers : [];
  return STATE.providers;
}

// A plan by ID.
function planOf(id) {
  return (STATE.config.plans || []).find((p) => p.id === id);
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

// A repository's name, or its ID.
function repoName(id) {
  const repo = (STATE.config.repos || []).find((r) => r.id === id);
  return repo ? repo.name : id || "—";
}

// The dashboard's entry of a plan.
function boardPlan(id) {
  return ((STATE.board && STATE.board.plans) || []).find((p) => p.id === id) || {};
}

// The status's entry of a plan (last, last good, next, verified).
function statusPlan(id) {
  return ((STATE.status && STATE.status.plans) || []).find((p) => p.id === id) || {};
}

// Queue an operation; report it, a duplicate or an error.
async function queue(path, body) {
  const answer = await api("POST", path, body);
  if (answer.ok) toast(t("message.queued", { id: answer.data.id }), "ok");
  else toast(errorText(answer.data), "error");
  await loadStatus();
  return answer;
}

// ---------------------------
//   Routes
// ---------------------------

// The route of the address: { name, id, tab }.
function parseRoute() {
  const parts = location.hash.replace(/^#\/?/, "").split("/").filter(Boolean).map(decodeURIComponent);
  const name = NAV.some(([n]) => n === parts[0]) ? parts[0] : "dashboard";
  return { name, id: parts[1] || "", tab: parts[2] || "" };
}

// Go to a route (an address under #/).
function go(path) {
  if (location.hash === `#/${path}`) render();
  else location.hash = `#/${path}`;
}

// Set the title, the crumb and the actions of the top bar.
function setHeader(title, crumb = null, ...actions) {
  document.getElementById("title").textContent = title;
  document.title = `${title} · ${instanceName() || "QuickRest"}`;
  const crumbNode = clear(document.getElementById("crumb"));
  if (crumb) crumbNode.append(link(`#/${crumb[0]}`, crumb[1]));
  clear(document.getElementById("actions")).append(...actions);
}

// Draw the sidebar, with the count of running operations next to Activity.
function drawNav() {
  const nav = clear(document.getElementById("nav"));
  const running = ((STATE.status && STATE.status.operations) || []).filter((o) => o.status === "running").length;
  for (const [name, iconName] of NAV) {
    const current = STATE.route.name === name;
    const item = el("a", { href: `#/${name}`, class: `nav-item${current ? " on" : ""}`, title: t(`nav.${name}`), "aria-current": current ? "page" : null }, icon(iconName), el("span", { text: t(`nav.${name}`) }));
    if (name === "activity" && running) item.append(el("b", { class: "count", text: running, title: t("status.running_count", { count: running }) }));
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

// Draw the view of the route.
async function render() {
  STATE.route = parseRoute();
  drawNav();
  document.body.classList.remove("nav-open");
  const view = clear(document.getElementById("view"));
  clear(document.getElementById("banners"));
  if (!STATE.config) return;
  await VIEWS[STATE.route.name](view);
}

// Read everything again and redraw.
async function refresh() {
  await Promise.all([loadConfig(), loadStatus(), loadBoard(), loadAuth()]);
  if (busy()) STATE.stale = true;
  else await render();
}

// Every POLL_MS: the status; the views that follow operations live redraw.
async function tick() {
  if (document.hidden) return;
  const before = JSON.stringify(((STATE.status && STATE.status.operations) || []).map((o) => [o.id, o.status]));
  await loadStatus();
  const after = JSON.stringify(((STATE.status && STATE.status.operations) || []).map((o) => [o.id, o.status]));
  if (before !== after) await Promise.all([loadBoard(), loadConfig()]);
  if (busy()) return;
  // The plan list redraws its own rows (data-live), so a search being typed keeps its focus.
  if (before !== after && (STATE.route.name === "dashboard" || (STATE.route.name === "plans" && STATE.route.id))) {
    await render();
    return;
  }
  for (const live of document.querySelectorAll("[data-live]")) if (live.refresh) await live.refresh();
}

// ---------------------------
//   Start
// ---------------------------

document.addEventListener("DOMContentLoaded", async () => {
  await loadI18n();
  applyIcons(document);
  for (const [id, label] of [["menu", "nav.menu"], ["panel-close", "action.close"], ["dialog-close", "action.close"], ["logout", "action.logout"]]) {
    const node = document.getElementById(id);
    node.title = t(label);
    node.setAttribute("aria-label", t(label));
  }
  document.getElementById("dialog-close").addEventListener("click", closeDialog);
  document.getElementById("panel-close").addEventListener("click", closePanel);
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && !document.getElementById("dialog").open) closePanel();
  });
  document.getElementById("menu").addEventListener("click", () => {
    const open = document.body.classList.toggle("nav-open");
    document.getElementById("menu").setAttribute("aria-expanded", String(open));
  });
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
  document.getElementById("scrim").addEventListener("click", () => document.body.classList.remove("nav-open"));
  document.getElementById("logout").addEventListener("click", async () => {
    await api("POST", "/api/v1/logout");
    location.href = "/login";
  });
  window.addEventListener("hashchange", () => {
    closePanel();
    render();
  });
  await refresh();
  STATE.timer = setInterval(tick, POLL_MS);
});
