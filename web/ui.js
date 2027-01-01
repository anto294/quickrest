"use strict";

// The building blocks of the page: DOM nodes (never HTML parsed from what the server
// sends), the API, formats, toasts, the dialog and the side panel, form fields and charts.

// ---------------------------
//   Shared state
// ---------------------------

// What the views share: the configuration, the status, the dashboard, the route; imported,
// planStorage and planLike are what the next new plan is made from (a repository found, a
// storage, another plan).
const STATE = { config: null, status: null, auth: null, board: null, providers: null, brands: null, route: { name: "dashboard", id: "", tab: "" }, places: new Map(), timer: 0, stale: false, planFilter: { text: "", state: "", storage: "", tag: "", sort: "name" }, planChosen: new Set(), imported: null, planStorage: "", planLike: "", messages: [] };
// The views: route name -> render(view).
const VIEWS = {};

// Whether the page shows every option. Basic mode shows the essentials and leaves the rest
// at its defaults; advanced shows it all. Until a mode is chosen, every option shows.
function advancedMode() {
  return ((STATE.config && STATE.config.settings) || {}).ui_mode !== "basic";
}

// Whether an option is shown: always in advanced mode; in basic mode only when its value
// is not the default (so a value set earlier is never hidden from the one who edits it).
function shownOption(isDefault) {
  return advancedMode() || !isDefault;
}

// ---------------------------
//   DOM
// ---------------------------

// An element: attributes (on* are listeners, "class", "text"), then children (nodes or text).
function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [name, value] of Object.entries(attrs)) {
    if (value === undefined || value === null || value === false) continue;
    if (name.startsWith("on") && typeof value === "function") node.addEventListener(name.slice(2), value);
    else if (name === "text") node.textContent = value;
    else if (name === "class") node.className = value;
    else if (value === true) node.setAttribute(name, "");
    else node.setAttribute(name, String(value));
  }
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) continue;
    node.append(child instanceof Node ? child : document.createTextNode(String(child)));
  }
  return node;
}

// An SVG element with attributes, then children.
function svg(tag, attrs = {}, ...children) {
  const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [name, value] of Object.entries(attrs)) {
    if (value === undefined || value === null) continue;
    if (name === "text") node.textContent = value;
    else node.setAttribute(name, String(value));
  }
  for (const child of children.flat(Infinity)) if (child) node.append(child);
  return node;
}

// Remove every child of a node; the keyboard goes back on the choice it was on, once drawn again.
function clear(node) {
  giveKeyboardBack();
  keepKeyboard(node);
  node.replaceChildren();
  return node;
}

// Whether the last click on a button started an action that takes time. The second half of a
// double click then does nothing, on that button or on the one drawn in its place meanwhile: a
// quick action is over, and the page drawn again, before it comes.
let clickAsked = false;

// A button: label, action, classes, icon. An action that returns a promise keeps the button
// busy until it settles (a spinner after a moment, no second click meanwhile); one that ends
// with an answer that went well (queue(), api()) ticks the button for a moment.
function button(label, onclick, cls = "", iconName = "") {
  let going = false;
  const node = el("button", { type: "button", class: cls, onclick: onclick ? (event) => {
    if (going || (clickAsked && event.detail > 1)) return;
    const result = onclick(event);
    clickAsked = Boolean(result) && typeof result.then === "function";
    if (!clickAsked) return;
    going = true;
    const over = () => (going = false);
    result.then(over, over);
    working(node, result);
  } : null }, label);
  if (iconName) node.prepend(icon(iconName));
  return node;
}

// The wait before a button shows it is busy: a quick action shows nothing.
const BUSY_AFTER_MS = 150;
// How long a button stays ticked once its action went well.
const DONE_FOR_MS = 1200;

// Keep a button busy while promise runs; tick it when it ends with an answer that went well.
// An action that disabled its own button enables it again by itself: here it only shows busy.
function working(node, promise) {
  let ours = false;
  const timer = setTimeout(() => {
    ours = !node.disabled;
    node.disabled = true;
    node.classList.add("working");
    node.setAttribute("aria-busy", "true");
  }, BUSY_AFTER_MS);
  const settle = (value) => {
    clearTimeout(timer);
    node.classList.remove("working");
    node.removeAttribute("aria-busy");
    if (ours) node.disabled = false;
    if (value && typeof value === "object" && value.ok === true && "status" in value && node.isConnected) {
      node.classList.add("done");
      setTimeout(() => node.classList.remove("done"), DONE_FOR_MS);
    }
  };
  promise.then(settle, () => settle(null));
}

// A button with an icon only, its label for screen readers and as a tooltip.
function iconButton(iconName, label, onclick, cls = "") {
  return el("button", { type: "button", class: `icon-only ${cls}`.trim(), title: label, "aria-label": label, onclick }, icon(iconName));
}

// A link inside the page.
function link(href, ...children) {
  return el("a", { href }, ...children);
}

// ---------------------------
//   Keyboard
// ---------------------------

// Whether the last thing used was a pointer (a mouse, a finger) and not the keyboard.
let pointed = false;
document.addEventListener("pointerdown", () => (pointed = true), true);
document.addEventListener("keydown", () => (pointed = false), true);
// The controls that hold a choice. Never a button that does something: the one drawn in the
// place of a row that was removed must not take a second press.
const CHOICES = "select, [role=radio], [role=tab], [aria-pressed], input[type=checkbox]";
// How long the choice is looked for: the page may read from the API before it draws it again.
const KEYBOARD_KEPT_MS = 2000;
// The choice the keyboard was on when its part of the page was emptied: { node, at, words, until }.
let keyboardWas = null;

// What tells a choice from the others: its words, or those of its list.
function choiceWords(node) {
  return `${node.tagName} ${node.getAttribute("aria-label") || (node.closest("label") || node).textContent}`;
}

// A part of the page is about to be emptied: remember the choice in it that has the keyboard.
// Drawn again, it is another element, and who moves with the keys would start over from the top
// of the page at each press. Not for a pointer, which has no place to lose: given to a list on
// a phone, the keyboard could open it again.
function keepKeyboard(node) {
  const held = document.activeElement;
  if (pointed || !held || !held.matches(CHOICES) || !node.contains(held)) return;
  const mine = { node, at: [...node.querySelectorAll(CHOICES)].indexOf(held), words: choiceWords(held), until: Date.now() + KEYBOARD_KEPT_MS };
  keyboardWas = mine;
  // Drawn at once, or after what it shows was read from the API: looked for until it is there.
  const look = () => {
    giveKeyboardBack();
    if (keyboardWas === mine) requestAnimationFrame(look);
  };
  queueMicrotask(look);
}

// Give the keyboard back to the same choice drawn again, if it is there by now and nothing else
// was given it meanwhile.
function giveKeyboardBack() {
  if (!keyboardWas) return;
  const { node, at, words, until } = keyboardWas;
  if (pointed || document.activeElement !== document.body || Date.now() > until) {
    keyboardWas = null;
    return;
  }
  const same = (choice) => choice && choiceWords(choice) === words;
  const choices = [...node.querySelectorAll(CHOICES)];
  const again = same(choices[at]) ? choices[at] : choices.find(same);
  if (!again) return;
  keyboardWas = null;
  again.focus({ preventScroll: true });
}

// ---------------------------
//   Formats
// ---------------------------

// A date and time, local.
function when(seconds) {
  if (!seconds) return "—";
  return new Date(seconds * 1000).toLocaleString(I18N.locale, { dateStyle: "medium", timeStyle: "short" });
}

// A short date.
function day(seconds) {
  return new Date(seconds * 1000).toLocaleDateString(I18N.locale, { day: "numeric", month: "short" });
}

// When something comes, short: "today 03:00", "tomorrow 03:00", the day of the week within
// a week, else the date and time.
function soonText(seconds) {
  if (!seconds) return "—";
  const date = new Date(seconds * 1000);
  const start = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const days = Math.round((start(date) - start(new Date())) / 86400000);
  const time = date.toLocaleTimeString(I18N.locale, { hour: "2-digit", minute: "2-digit" });
  if (days === 0) return t("time.today_at", { time });
  if (days === 1) return t("time.tomorrow_at", { time });
  if (days > 1 && days < 7) return `${date.toLocaleDateString(I18N.locale, { weekday: "short" })} ${time}`;
  return when(seconds);
}

// A long path shortened to its last folders ("…/data/docs"), for a line with no room; the
// whole path goes in a title.
function shortPath(path, keep = 2) {
  const parts = String(path).split("/").filter(Boolean);
  return parts.length > keep + 1 ? `…/${parts.slice(-keep).join("/")}` : path;
}

// The time zone the server runs the schedules in, as words.
function zoneText() {
  const zone = (STATE.status && STATE.status.zone) || {};
  if (!zone.offset) return "";
  return zone.name ? `${zone.name} (UTC${zone.offset})` : `UTC${zone.offset}`;
}

// The offset of this browser's time zone from UTC now, written as the server does ("+01:00").
function offsetHere() {
  const minutes = -new Date().getTimezoneOffset();
  const two = (n) => String(Math.trunc(Math.abs(n))).padStart(2, "0");
  return `${minutes < 0 ? "-" : "+"}${two(minutes / 60)}:${two(minutes % 60)}`;
}

// The time zone of this browser, in which the page shows every time, as words; "" when the clocks
// there are as the server's.
function otherZone() {
  const zone = (STATE.status && STATE.status.zone) || {};
  if (!zone.offset || zone.offset === offsetHere()) return "";
  const { timeZone } = new Intl.DateTimeFormat().resolvedOptions();
  return timeZone ? `${timeZone} (UTC${offsetHere()})` : `UTC${offsetHere()}`;
}

// How long ago, or in how long, in words.
function relative(seconds) {
  if (!seconds) return "—";
  const diff = seconds - Date.now() / 1000;
  const format = new Intl.RelativeTimeFormat(I18N.locale, { numeric: "auto" });
  const steps = [[60, "second"], [3600, "minute"], [86400, "hour"], [86400 * 30, "day"], [86400 * 365, "month"], [Infinity, "year"]];
  const sizes = { second: 1, minute: 60, hour: 3600, day: 86400, month: 86400 * 30, year: 86400 * 365 };
  for (const [limit, unit] of steps) {
    if (Math.abs(diff) < limit) return format.format(Math.round(diff / sizes[unit]), unit);
  }
  return when(seconds);
}

// A node that says how long ago (or in how long) a time is: its words follow the clock
// (app.js moves them on every half minute, without drawing the page again).
function ticking(node, seconds) {
  if (seconds) node.dataset.since = String(seconds);
  return node;
}

// Move on the words of every node that says how long ago a time is.
function tickTimes() {
  for (const node of document.querySelectorAll("[data-since]")) node.textContent = relative(Number(node.dataset.since));
}

// A size in bytes, binary units.
function bytes(value) {
  if (typeof value !== "number") return "—";
  const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
  let n = value;
  let unit = 0;
  while (n >= 1024 && unit < units.length - 1) {
    n /= 1024;
    unit += 1;
  }
  return `${n.toLocaleString(I18N.locale, { maximumFractionDigits: unit ? 1 : 0 })} ${units[unit]}`;
}

// A number of minutes in words: "10 min", "2 h".
function minutes(count) {
  return count % 60 === 0 && count >= 60 ? t("time.hours", { n: count / 60 }) : t("time.minutes", { n: count });
}

// A duration in seconds, short: "3m 20s", "1h 5m", "2d 3h". None is shorter than nothing, also
// when the clock of the server was set back meanwhile.
function duration(seconds) {
  if (typeof seconds !== "number") return "—";
  const s = Math.max(0, Math.round(seconds));
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (d) return `${d}d ${h}h`;
  return h ? `${h}h ${m}m` : m ? `${m}m ${s % 60}s` : `${s}s`;
}

// A number, local.
function number(value, digits = 0) {
  return typeof value === "number" ? value.toLocaleString(I18N.locale, { maximumFractionDigits: digits }) : "—";
}

// A percentage of a fraction.
function percent(fraction) {
  return typeof fraction === "number" ? `${Math.round(fraction * 100)}%` : "—";
}

// ---------------------------
//   API
// ---------------------------

// Call the API: { ok, status, data }. With four eyes on, a protected request may wait for
// another admin's approval (approvals.js): then it is sent again once approved, and this
// is its answer, marked as waited for. What proved the person the first time may be over by
// then (a one-time code is used, a sign-in at the provider is no longer fresh): the wait asks
// for it again and gives the new headers to send. signal (of an AbortController) gives the
// request up: it then ends as one without an answer.
async function api(method, path, body, headers = {}, signal = null) {
  const answer = await apiOnce(method, path, body, headers, signal);
  if (answer.status === 403 && answer.data.error === "approval_pending" && answer.data.approval && typeof waitForApproval === "function") {
    const late = await waitForApproval(answer.data.approval, (fresh = {}) => apiOnce(method, path, body, { ...headers, ...fresh }), headers);
    return { ...late, waited: true };
  }
  return answer;
}

// What a call gives when QuickRest gave no answer.
const NO_ANSWER = Object.freeze({ ok: false, status: 0, data: Object.freeze({ error: "network", problems: [] }) });

// Call the API once: { ok, status, data }. A 401 means the session is over (sessionOver()).
async function apiOnce(method, path, body, headers = {}, signal = null) {
  const options = { method, signal, headers: { "X-Requested-With": "fetch", ...headers } };
  if (body !== undefined) {
    options.headers["Content-Type"] = "application/json";
    options.body = JSON.stringify(body);
  }
  let response;
  try {
    response = await fetch(path, options);
  } catch {
    return NO_ANSWER;
  }
  if (response.status === 401 && !path.startsWith("/api/v1/auth/")) {
    sessionOver();
    return { ok: false, status: 401, data: { error: "unauthorized", problems: [] } };
  }
  // Every good answer of QuickRest is JSON, or empty when nothing was asked for. Any other is of
  // what stands in front of it (the page of a proxy's own login), or was cut on the way: no answer.
  try {
    const text = await response.text();
    if (!text && response.ok && method === "GET") return NO_ANSWER;
    return { ok: response.ok, status: response.status, data: text ? JSON.parse(text) : {} };
  } catch {
    return response.ok ? NO_ANSWER : { ok: false, status: response.status, data: {} };
  }
}

// The text of an error answer: its code, then the problems given (all of them, or those with
// no field of the form to stand next to). A problem of no field with the code of the answer is
// the same error, with what the server or the system said of it: it is said once.
function errorText(data, problems = data.problems || []) {
  const code = data.error || "unknown";
  const params = data.params || {};
  const again = (problem) => !problem.field && problem.code === code;
  const lines = problems.map((problem) => problemText(again(problem) ? { ...problem, params: { ...params, ...problem.params } } : problem));
  if (!problems.some(again)) lines.unshift(sayError(code, params));
  return lines.join("\n");
}

// One problem of a field, in words.
function problemText(problem) {
  const field = problem.field ? `${problem.field}: ` : "";
  const text = problem.params && problem.params.text ? ` (${problem.params.text})` : "";
  return withCode(`${field}${t(`error.${problem.code}`, problem.params || {})}${text}`, problem.code);
}

// ---------------------------
//   Files
// ---------------------------

// One cell of a CSV file: quoted, its quotes doubled; a text a spreadsheet would run as a
// formula (=, +, -, @, tab, return at the start) gets a ' in front.
function csvCell(value) {
  let text = value === null || value === undefined ? "" : String(value);
  if (/^[=+\-@\t\r]/.test(text) && !/^-?\d+(\.\d+)?$/.test(text)) text = `'${text}`;
  return `"${text.replaceAll('"', '""')}"`;
}

// A CSV file of rows (arrays), lines ending in CRLF as spreadsheets expect.
function csvText(rows) {
  return rows.map((row) => row.map(csvCell).join(",")).join("\r\n") + "\r\n";
}

// Save text as a file named name, of the type given.
function saveFile(text, name, type) {
  const url = URL.createObjectURL(new Blob([text], { type }));
  const anchor = el("a", { href: url, download: name });
  document.body.append(anchor);
  anchor.click();
  anchor.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

// The day of a time, local as every time the page shows, for the name of a file: YYYY-MM-DD.
function fileDay(seconds = Date.now() / 1000) {
  const date = new Date(seconds * 1000);
  return [date.getFullYear(), date.getMonth() + 1, date.getDate()].map((part) => String(part).padStart(2, "0")).join("-");
}

// A file name with today's date: "<base>-YYYY-MM-DD.<extension>".
function datedName(base, extension) {
  return `${base}-${fileDay()}.${extension}`;
}

// Copy text for the person, and say whether it was. A browser gives its clipboard only to a
// page it trusts (HTTPS, or this machine) and may refuse it: then the text is selected in a
// field nobody sees and copied as Ctrl+C would.
async function copyText(text) {
  let copied = false;
  try {
    await navigator.clipboard.writeText(text);
    copied = true;
  } catch {
    const field = el("textarea", { class: "visually-hidden", readonly: "", tabindex: "-1" });
    field.value = text;
    const before = document.activeElement;
    // Under an open dialog nothing else takes the keyboard: the field goes in it.
    (document.querySelector("dialog[open]") || document.body).append(field);
    field.select();
    copied = document.execCommand("copy");
    field.remove();
    if (before && before.isConnected) before.focus({ preventScroll: true });
  }
  toast(t(copied ? "message.copied" : "message.not_copied"), copied ? "ok" : "error");
}

// ---------------------------
//   Toasts
// ---------------------------

// A message in the corner; errors stay until closed. action: [label, run], a button in it
// that runs and takes the message away.
function toast(text, kind = "info", action = null) {
  remember(text, kind, action);
  const box = document.getElementById("toasts");
  const node = el("div", { class: `toast ${kind}`, role: kind === "error" ? "alert" : "status" },
    icon(kind === "error" ? "error" : kind === "warning" ? "warning" : kind === "ok" ? "check" : "info"),
    el("p", { text }),
    action ? button(action[0], () => {
      dismiss(node);
      action[1]();
    }, "link small") : null,
    iconButton("close", t("action.close"), () => dismiss(node), "ghost"));
  box.append(node);
  if (kind !== "error") setTimeout(() => dismiss(node), 6000);
}

// The toast of an operation queued, with a button to open it.
function queuedToast(id) {
  toast(t("message.queued", { id }), "ok", [t("action.open"), () => showOperation(id)]);
}

// The messages kept for the bell, newest first: a toast gone too soon can be read again.
const MESSAGES_KEPT = 15;

// Keep a message for the bell (app.js, updateAlerts()), with its button if it has one.
function remember(text, kind, action = null) {
  STATE.messages.unshift({ at: Date.now() / 1000, text, kind, action });
  STATE.messages.length = Math.min(STATE.messages.length, MESSAGES_KEPT);
  if (typeof updateAlerts === "function") updateAlerts();
}

// Say a short line to a screen reader, without showing it (the page's polite live region).
function announce(text) {
  const live = document.getElementById("live");
  if (!live) return;
  live.textContent = "";
  // Written on the next frame, so that the same words said twice are said again.
  requestAnimationFrame(() => (live.textContent = text));
}

// Take a toast away: it fades out first (none when the system asks for less motion).
function dismiss(node) {
  if (node.classList.contains("leaving")) return;
  node.classList.add("leaving");
  node.addEventListener("animationend", () => node.remove(), { once: true });
  // No animation ran (none supported, or the toast is not shown): it goes anyway.
  setTimeout(() => node.remove(), 400);
}

// A banner at the top of a view.
function banner(kind, text, ...actions) {
  return el("div", { class: `banner ${kind}`, role: kind === "error" ? "alert" : "status" },
    icon(kind === "error" ? "error" : kind === "warning" ? "warning" : "info"),
    el("p", { text }),
    actions.length ? el("div", { class: "banner-actions" }, actions) : null);
}

// A word of a command as a shell takes it: between quotes when it has something that means more there.
function shellWord(text) {
  return /^[\w@%+=:,./-]+$/.test(text) ? text : `'${text.replace(/'/g, "'\\''")}'`;
}

// Something to do on the machine: what it is for, then its commands with a copy button.
function commandStep(text, command) {
  return el("div", { class: "stack" },
    el("p", { text }),
    el("pre", { class: "log", text: command }),
    el("div", { class: "actions" }, button(t("action.copy"), () => copyText(command), "secondary small", "copy")));
}

// ---------------------------
//   Dialog and side panel
// ---------------------------

// How many times something was asked for that opens a dialog, and how many times one opened or
// closed (stillHere).
let dialogAsks = 0;
let dialogTurns = 0;

// Before asking the server for what a dialog shows: what this gives tells of its answer whether
// the person still waits for it, on the same page, with nothing opened or closed meanwhile and
// nothing else asked for. Else it stays closed: a list of folders after Cancel, or an operation
// over the form of another page, would come from nowhere, and a key asked for and then closed
// would show all the same. What another admin had to approve is always waited for: the person
// may do something else meanwhile, and an approval is good once.
function stillHere() {
  const mine = (dialogAsks += 1);
  const now = () => [pageOf(location.hash), document.getElementById("dialog").open, document.getElementById("panel").hidden, dialogTurns].join();
  const before = now();
  return (answer) => Boolean(answer.waited) || (mine === dialogAsks && now() === before);
}

// Open the dialog with a title and a body; onclose runs once when it closes, or when another
// takes its place.
function openDialog(title, body, onclose) {
  const dialog = document.getElementById("dialog");
  dialogTurns += 1;
  // The browser tells that a dialog closed a moment after: what waits for it runs now, not
  // when this one closes.
  if (dialog.onclose) dialog.onclose(null);
  // One opened from the alerts, which close: the button that was pressed is not there to go back to.
  const fromAlerts = document.getElementById("alerts").matches(":popover-open");
  document.getElementById("dialog-title").textContent = title;
  clear(document.getElementById("dialog-body")).append(body);
  dialog.onclose = (event) => {
    // The word that the one before closed, come late: this one is open.
    if (event && dialog.open) return;
    dialogTurns += 1;
    dialog.onclose = null;
    if (fromAlerts) keyboardToBell();
    if (onclose) onclose();
    // Not when another takes its place: the view is drawn when that one closes.
    if (event) redrawIfStale();
  };
  dialog.at = location.hash;
  if (!dialog.open) dialog.showModal();
}

// Where the keyboard goes on after a button of the alerts, which close with it: from the bell, and not
// from the top of the page. What was just closed still has it for a moment, while it fades.
function keyboardToBell() {
  const held = document.activeElement;
  const closed = held === document.body || held.closest("dialog:not([open]), [popover]:not(:popover-open)");
  if (closed) document.getElementById("alerts-button").focus({ preventScroll: true });
}

// Close the dialog.
function closeDialog() {
  const dialog = document.getElementById("dialog");
  if (dialog.open) dialog.close();
}

// Close the dialog that was opened over a page one leaves for another (to, its address): the
// browser's Back would leave it over that one. What was opened for that page stays.
function leaveDialog(to) {
  if (document.getElementById("dialog").at !== to) closeDialog();
}

// Ask a yes or no question in the dialog: true when confirmed.
function confirmDialog(title, text, confirmLabel, danger = false) {
  return new Promise((resolve) => {
    let answer = false;
    openDialog(title, el("div", { class: "stack" },
      el("p", { text }),
      el("div", { class: "actions" },
        button(t("action.cancel"), closeDialog, "secondary"),
        button(confirmLabel, () => {
          answer = true;
          closeDialog();
        }, danger ? "danger" : ""))), () => resolve(answer));
  });
}

// Open the side panel with a title and a body; onclose(goes) runs when it closes: goes is true when
// one leaves for another page, which has an address of its own. wide: with room for two columns,
// where the screen has it.
function openPanel(title, body, onclose, wide = false) {
  const panel = document.getElementById("panel");
  panel.classList.toggle("wide", wide);
  document.getElementById("panel-title").textContent = title;
  clear(document.getElementById("panel-body")).append(body);
  panel.onclose = onclose || null;
  if (panel.hidden) panel.opener = document.activeElement;
  delete panel.dataset.dirty;
  panel.hidden = false;
  document.body.classList.add("panel-open");
  requestAnimationFrame(() => panel.classList.add("open"));
  panel.querySelector("#panel-close").focus();
}

// Close the side panel; goes: true when one leaves for another page.
function closePanel(goes) {
  const panel = document.getElementById("panel");
  if (panel.hidden) return;
  panel.classList.remove("open");
  document.body.classList.remove("panel-open");
  delete panel.dataset.dirty;
  panel.hidden = true;
  clear(document.getElementById("panel-body"));
  // Closed with the keyboard, it goes back to what opened the panel, as with a dialog.
  if (!pointed && panel.opener) panel.opener.focus({ preventScroll: true });
  panel.opener = null;
  const done = panel.onclose;
  panel.onclose = null;
  // As the handler of a button it is given the press.
  if (done) done(goes === true);
  redrawIfStale();
}

// The side panel's changes are saved, and it stays open with what follows: closing it asks
// no more, until something is typed or chosen in it again.
function panelSaved() {
  delete document.getElementById("panel").dataset.dirty;
}

// Whether the side panel holds changes not saved: something was typed or chosen in it.
function panelDirty() {
  const panel = document.getElementById("panel");
  return !panel.hidden && Boolean(panel.dataset.dirty);
}

// Close the side panel as a person asks to (its close button, Escape, Cancel, another page):
// with changes not saved, once they confirm to lose them. Whether it closed.
async function leavePanel(goes) {
  if (panelDirty() && !(await confirmDialog(t("panel.discard_title"), t("panel.discard_text"), t("action.discard"), true))) return false;
  closePanel(goes);
  return true;
}

// ---------------------------
//   Density and narrow tables
// ---------------------------

// Where this browser keeps how close the rows are: "" (comfortable) or "compact".
const DENSITY_KEY = "density";

// How close the rows are in this browser.
function savedDensity() {
  try {
    return localStorage.getItem(DENSITY_KEY) || "";
  } catch {
    return "";
  }
}

// Set how close the rows are, and keep it in this browser.
function setDensity(density) {
  document.body.classList.toggle("compact", density === "compact");
  try {
    localStorage.setItem(DENSITY_KEY, density);
  } catch {
    // Nothing to keep it in: it lasts for this page.
  }
}

// Name each cell of the tables in root after its column, for a narrow screen where a row
// shows as a card of "name: value" lines (style.css).
function labelCells(root) {
  for (const table of root.querySelectorAll("table.list")) {
    const heads = [...table.querySelectorAll("thead th")].map((th) => (th.querySelector(".visually-hidden") ? "" : th.textContent.trim()));
    for (const row of table.querySelectorAll("tbody tr")) {
      [...row.children].forEach((cell, i) => {
        if (heads[i] && !cell.dataset.label) cell.dataset.label = heads[i];
      });
    }
  }
}

// ---------------------------
//   Forms in the page
// ---------------------------

// A form of the page itself (not the side panel): typing or choosing in it marks it as
// holding changes not saved, until formSaved(). Leaving the page then asks first (app.js).
function guardForm(root) {
  for (const kind of ["input", "change"]) {
    root.addEventListener(kind, (event) => {
      // A search only filters what is shown: nothing to lose.
      if (event.target.type !== "search") root.dataset.dirty = "1";
    });
  }
  return root;
}

// The form's changes are saved: leaving it asks no more.
function formSaved(root) {
  delete root.dataset.dirty;
}

// The forms of the page that hold changes not saved, but for those given up (leaveView()).
const UNSAVED = "#view [data-dirty]:not([data-left])";

// Whether a form of the page holds changes not saved.
function viewDirty() {
  return Boolean(document.querySelector(UNSAVED));
}

// Leave the page's forms: with changes not saved, once the person confirms to lose them.
// Whether one may go. A form given up is still there until the next page is drawn, and an answer
// that comes to it meanwhile marks it as changed again: nobody is asked twice.
async function leaveView() {
  if (!viewDirty()) return true;
  if (!(await confirmDialog(t("panel.discard_title"), t("panel.discard_text"), t("action.discard"), true))) return false;
  for (const node of document.querySelectorAll(UNSAVED)) node.dataset.left = "1";
  return true;
}

// Whether drawing the view again would take something away: a dialog, the side panel or a
// menu is open over it, or something is being written in it (a form with changes not saved; or,
// with data-editing, a page that is all one draft, and a field that is saved as one leaves it).
// The view is then drawn once that is over.
function busy() {
  return document.getElementById("dialog").open || !document.getElementById("panel").hidden
    || Boolean(document.querySelector(`.menu-list:popover-open, ${UNSAVED}, #view [data-editing]`));
}

// Draw the view again once nothing is in the way, when that was held back meanwhile.
function redrawIfStale() {
  if (!STATE.stale || busy()) return;
  STATE.stale = false;
  render();
}

// ---------------------------
//   Fields
// ---------------------------

// A labeled field around a control, with help and a place for its error.
function field(label, control, help = "", wide = false) {
  const id = control.id || `f${Math.random().toString(36).slice(2, 9)}`;
  control.id = id;
  return el("div", { class: `field${wide ? " wide" : ""}` },
    el("label", { for: id, text: label }),
    control,
    help ? el("small", { class: "muted", text: help }) : null,
    el("small", { class: "field-error", role: "alert" }));
}

// A text input.
function textInput(value = "", attrs = {}) {
  const node = el("input", { type: "text", spellcheck: "false", autocomplete: "off", ...attrs });
  node.value = value ?? "";
  return node;
}

// A number input.
function numberInput(value, min, max, attrs = {}) {
  const node = el("input", { type: "number", min, max, step: 1, inputmode: "numeric", ...attrs });
  node.value = value ?? "";
  return node;
}

// The field of a code of the second factor, its input in node.input. A phone shows only
// digits for a one-time code, and a recovery code has letters: where one is taken too, a
// button under the field turns it to a field for that, and back.
function codeField(recovery = true) {
  const input = textInput("", { inputmode: "numeric", autocomplete: "one-time-code" });
  const node = field(t("security.code"), input);
  node.input = input;
  if (!recovery) return node;
  const words = document.createTextNode(t("action.use_recovery_code"));
  let letters = false;
  const swap = button(words, () => {
    letters = !letters;
    input.inputMode = letters ? "text" : "numeric";
    input.autocomplete = letters ? "off" : "one-time-code";
    input.autocapitalize = letters ? "characters" : "off";
    input.value = "";
    node.querySelector("label").textContent = t(letters ? "security.recovery_code" : "security.code");
    words.data = t(letters ? "action.use_app_code" : "action.use_recovery_code");
    input.focus();
  }, "link small");
  node.querySelector(".field-error").before(swap);
  return node;
}

// A secret input: never filled; a placeholder says when one is saved.
function secretInput(saved, attrs = {}) {
  return el("input", { type: "password", autocomplete: "new-password", spellcheck: "false", placeholder: saved ? t("secret.saved") : "", ...attrs });
}

// The field of a secret, its input in node.input (a secretInput, or a text area that shows
// nothing either). Under one that is saved, a button takes it away at the next save, or keeps
// it after all; removed: already chosen so. node.value_() is what to send: the text typed, null
// to keep the one saved, "" for none; onchange gets it whenever it changes.
function secretField(label, saved, { help = "", wide = false, input = secretInput(saved), removed = false, onchange = null } = {}) {
  const node = field(label, input, help, wide);
  let gone = Boolean(saved && removed);
  node.input = input;
  node.value_ = () => (input.value !== "" ? input.value : saved && !gone ? null : "");
  const words = document.createTextNode("");
  const swap = button(words, () => {
    gone = !gone;
    input.value = "";
    // Said as typing is: the form holds a change now.
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.focus();
  }, "link small");
  const draw = () => {
    words.data = t(gone ? "action.keep_saved" : "action.remove_saved");
    swap.setAttribute("aria-label", `${words.data}: ${label}`);
    if (saved) input.placeholder = t(gone ? "secret.removed" : "secret.saved");
  };
  input.addEventListener("input", () => {
    // One typed takes the place of the one saved: nothing is removed.
    if (input.value !== "") gone = false;
    // What was wrong with it was answered.
    node.querySelector(".field-error").textContent = "";
    draw();
    if (onchange) onchange(node.value_());
  });
  draw();
  if (saved) node.querySelector(".field-error").before(swap);
  return node;
}

// A select of [value, label] pairs.
function select(options, value, attrs = {}) {
  return el("select", attrs, options.map(([v, label]) => el("option", { value: v, selected: String(v) === String(value) }, label)));
}

// A switch with its label.
function toggle(label, checked, help = "", onchange = null) {
  const input = el("input", { type: "checkbox", role: "switch", checked: Boolean(checked), onchange });
  const node = el("label", { class: "toggle" }, input, el("span", { class: "track" }), el("span", { class: "toggle-text" }, el("span", { text: label }), help ? el("small", { class: "muted", text: help }) : null));
  node.input = input;
  return node;
}

// A list of texts, one per line.
function listInput(values = [], attrs = {}) {
  const node = el("textarea", { rows: 3, spellcheck: "false", ...attrs });
  node.value = (values || []).join("\n");
  node.values = () => node.value.split("\n").map((s) => s.trim()).filter(Boolean);
  return node;
}

// Choice chips: values [[value, label]], selected a Set; onchange gets the Set.
function chips(values, selected, onchange, multiple = true) {
  const box = el("div", { class: "chips", role: multiple ? "group" : "radiogroup" });
  const draw = () => {
    clear(box);
    for (const [value, label] of values) {
      const on = selected.has(value);
      box.append(el("button", {
        type: "button",
        class: `chip${on ? " on" : ""}`,
        "aria-pressed": String(on),
        onclick: () => {
          if (multiple) {
            if (on) selected.delete(value);
            else selected.add(value);
          } else {
            selected.clear();
            selected.add(value);
          }
          draw();
          onchange(selected);
        },
      }, label));
    }
  };
  draw();
  return box;
}

// Segmented buttons for one choice of [value, label]; onchange gets the value.
function segmented(values, value, onchange) {
  const box = el("div", { class: "segmented", role: "radiogroup" });
  let current = value;
  // choose(v) does what a click on it does.
  box.choose = (v) => {
    current = v;
    draw();
    onchange(v);
  };
  const draw = () => {
    clear(box);
    for (const [v, label] of values) {
      box.append(el("button", { type: "button", role: "radio", "aria-checked": String(v === current), class: v === current ? "on" : "", onclick: () => box.choose(v) }, label));
    }
  };
  draw();
  return box;
}

// The error of a field in words, with the folder or the pattern it is about: a list has many.
function fieldError(problem) {
  const params = problem.params || {};
  const words = t(`error.${problem.code}`, params);
  const about = params.path || params.pattern;
  return withCode(about && !words.includes(about) ? `${words} (${about})` : words, problem.code);
}

// Show the problems of an answer next to the fields named by data-field, the rest in box. of: the fields that the
// answer speaks of, where it does not of all of them; what is said of the others stays.
function showProblems(root, data, box, of = null) {
  const theirs = of ? of.map((name) => `[data-field="${name}"] .field-error`).join(", ") : ".field-error";
  for (const node of root.querySelectorAll(theirs)) node.textContent = "";
  const rest = [];
  for (const problem of data.problems || []) {
    const target = root.querySelector(`[data-field="${CSS.escape(problem.field)}"] .field-error`);
    if (target) {
      target.textContent = fieldError(problem);
      // A folded part with a problem in it opens, and so does a maintenance task's.
      for (let d = target.closest("details"); d; d = d.parentElement.closest("details")) d.open = true;
      const task = target.closest(".task-body");
      if (task) task.hidden = false;
    } else {
      rest.push(problem);
    }
  }
  if (box) box.textContent = errorText(data, rest);
}

// A folded part: its title and what it is for, then its fields when opened.
function more(title, help, ...children) {
  return el("details", { class: "more" },
    el("summary", {}, el("span", { class: "more-title", text: title }), help ? el("span", { class: "muted small", text: help }) : null),
    el("div", { class: "stack" }, ...children));
}

// A folded part that says what is set in it, in the place of what it is for: closed, nobody
// has to open it to know. now() gives the words, "" when nothing is set; redraw() writes them
// again after a change made elsewhere.
function moreSet(title, help, now, ...children) {
  const node = more(title, help, ...children);
  const line = node.querySelector(".more-title").nextElementSibling;
  node.redraw = () => {
    const words = now();
    line.textContent = words || help;
    line.classList.toggle("muted", !words);
    line.classList.toggle("more-now", Boolean(words));
  };
  for (const kind of ["input", "change", "click"]) node.addEventListener(kind, () => requestAnimationFrame(node.redraw));
  node.redraw();
  return node;
}

// A field wrapper marked with the name of the document's field its problems come for.
function named(name, node) {
  node.dataset.field = name;
  return node;
}

// ---------------------------
//   Pieces
// ---------------------------

// Why something tested cannot be used: the words of its code, and what the server or the program said
// where they do not tell. tested may be an error answer instead, which has the code under another name.
function testError(tested) {
  return problemText({ code: tested.code || tested.error || "unknown", params: tested.params || {} });
}

// The dot of something tested: green tested with this configuration, red failed, gray not tested.
function dot(tested) {
  const state = (tested && tested.state) || "untested";
  let title = t(`tested.${state}`);
  if (tested && tested.at) title += ` · ${when(tested.at)}`;
  if (tested && tested.code) title += ` · ${testError(tested)}`;
  return el("span", { class: `dot ${state}${tested && justNow(tested.at) ? " fresh" : ""}`, title, role: "img", "aria-label": title });
}

// The share of a disk used above which it is a warning, and an error.
const DISK_WARN = 0.8;
const DISK_BAD = 0.92;

// The bar of how much of a disk is used, by its total and free bytes, and its tone: "ok", "warn"
// or "bad". label: what it is of.
function usedBar(total, free, label) {
  const used = total ? (total - free) / total : 0;
  const percent = Math.round(used * 100);
  const tone = used >= DISK_BAD ? "bad" : used >= DISK_WARN ? "warn" : "ok";
  const fill = el("i", { class: tone });
  fill.style.width = `${percent}%`;
  return { bar: el("span", { class: "meter", role: "meter", "aria-valuemin": "0", "aria-valuemax": "100", "aria-valuenow": String(percent), "aria-label": label }, fill), tone };
}

// The values watched for a change, by key: the value shown last.
const WATCHED = new Map();

// Watch a node's value under key (a time in seconds, a size, a state: not its words, which
// change with the clock): when it shows another value later, it lights up once.
function watched(key, value, node) {
  node.dataset.watch = key;
  node.dataset.value = String(value ?? "");
  return node;
}

// Light up, once, the watched nodes under root whose value changed since they last showed.
function markChanges(root = document) {
  for (const node of root.querySelectorAll("[data-watch]")) {
    const { watch, value } = node.dataset;
    if (WATCHED.has(watch) && WATCHED.get(watch) !== value) node.classList.add("changed");
    WATCHED.set(watch, value);
  }
}

// The dot of something tested with a word next to it (works, fails, not checked), for a
// place with room for it; the long text stays in the dot's tooltip.
function testedChip(tested) {
  const state = (tested && tested.state) || "untested";
  return el("span", { class: `tested-chip ${state}` }, dot(tested), el("span", { text: t(`tested.short_${state}`) }));
}

// The badge of an operation's status.
function statusBadge(status) {
  const kind = { success: "ok", warning: "warn", failed: "bad", cancelled: "muted", interrupted: "bad", running: "info busy", queued: "muted" }[status] || "";
  return el("span", { class: `badge ${kind}`, text: t(`status.${status}`) });
}

// A card with a title, actions, then content.
function card(title, actions, ...content) {
  return el("section", { class: "card" },
    title || actions ? el("div", { class: "card-head" }, title ? el("h2", { text: title }) : el("span"), actions ? el("div", { class: "card-actions" }, actions) : null) : null,
    ...content);
}

// The head of a column of a table. One of buttons, or of boxes to tick, shows none: what it is
// (key) is said to a screen reader alone.
function headCell(text, key = "table.actions", cls = null) {
  return el("th", { class: cls }, text || el("span", { class: "visually-hidden", text: t(key) }));
}

// A long table in a box of its own height: its header stays on top while its rows scroll,
// with a shade under it once they did.
function stickyHead(table) {
  // Scrolled with the keyboard too: it is stopped at, by the name of the page.
  const box = el("div", { class: "table-scroll long", tabindex: "0", role: "region", "aria-labelledby": "title" }, table);
  box.addEventListener("scroll", () => box.classList.toggle("scrolled", box.scrollTop > 0), { passive: true });
  return box;
}

// ---------------------------
//   Pages of a long list
// ---------------------------

// The rows a page of a list may have. A list no longer than the first has no pages.
const PAGE_SIZES = [25, 50, 100];
// Where this browser keeps the rows of a page.
const PAGE_SIZE_KEY = "page_size";

// The rows of a page in this browser.
function savedPageSize() {
  try {
    const size = Number(localStorage.getItem(PAGE_SIZE_KEY));
    return PAGE_SIZES.includes(size) ? size : PAGE_SIZES[0];
  } catch {
    return PAGE_SIZES[0];
  }
}

// Keep the rows of a page in this browser.
function setPageSize(size) {
  try {
    localStorage.setItem(PAGE_SIZE_KEY, size);
  } catch {
    // Nothing to keep it in: the list that asked uses it all the same.
  }
}

// The foot of a list shown a page at a time, newest first: which rows these are and of how
// many, the rows of a page, and the way to the newer and the older ones. turn(by) goes to
// the page before (-1) or after (1); resize(size) follows a new size. The list calls
// show(first, count, total) on each page drawn: the rows before it, its own, all of them.
function pager(turn, resize) {
  const at = el("span", { class: "num", role: "status" });
  const newer = iconButton("arrow_left", t("pager.newer"), () => turn(-1), "ghost");
  const older = iconButton("arrow_right", t("pager.older"), () => turn(1), "ghost");
  const size = select(PAGE_SIZES.map((n) => [n, number(n)]), savedPageSize(), { onchange: (e) => {
    const wanted = Number(e.target.value);
    setPageSize(wanted);
    resize(wanted);
  } });
  const node = el("div", { class: "pager muted small", hidden: true }, el("label", {}, t("pager.rows"), size), el("div", { class: "pager-turn" }, at, newer, older));
  node.show = (first, count, total) => {
    node.hidden = total <= PAGE_SIZES[0];
    at.textContent = t("pager.range", { from: number(count ? first + 1 : 0), to: number(first + count), total: number(total) });
    const held = [newer, older].find((node) => node === document.activeElement);
    newer.disabled = first <= 0;
    older.disabled = first + count >= total;
    // At an end the button just pressed has nowhere to go: the keyboard moves to the other.
    if (held && held.disabled) (held === newer ? older : newer).focus();
  };
  return node;
}

// Bring the top of a list back in sight once its page is turned, when it was scrolled past.
function backToTop(node) {
  if (node.getBoundingClientRect().top < 0) node.scrollIntoView({ block: "start" });
}

// What a list remembers (the page it is on, the rows chosen) while the address stays on the
// same page, which draws itself again whenever an operation starts or ends. key names the
// list; fresh() makes what it starts from. draw() in app.js forgets them on another page.
function placeOf(key, fresh) {
  if (!STATE.places.has(key)) STATE.places.set(key, fresh());
  return STATE.places.get(key);
}

// A row of key and value pairs.
function facts(pairs) {
  return el("dl", { class: "facts" }, pairs.filter(Boolean).map(([key, value]) => [el("dt", { text: key }), el("dd", {}, value ?? "—")]));
}

// What shows while something is read: gray bars where its lines will be, a light sweeping
// over them; the text is for screen readers. lines: how many bars; tall: a block (a chart).
function loading(lines = 3, text = t("message.loading"), tall = false) {
  const bars = Array.from({ length: lines }, () => el("i", { class: tall ? "tall" : "" }));
  return el("div", { class: "skeleton", role: "status", "aria-busy": "true" }, el("span", { class: "visually-hidden", text }), bars);
}

// An empty state: an icon, a text and an action.
function empty(iconName, text, action = null) {
  return el("div", { class: "empty" }, icon(iconName), el("p", { text }), action);
}

// A monogram tile for a provider: its initials on a color of its name.
function monogram(name, kind = "") {
  const words = name.replace(/[^\p{L}\p{N} ]/gu, " ").split(/\s+/).filter(Boolean);
  const letters = (words.length > 1 ? words[0][0] + words[1][0] : (words[0] || "?").slice(0, 2)).toUpperCase();
  let hash = 0;
  for (const c of kind || name) hash = (hash * 31 + c.charCodeAt(0)) % 360;
  const node = el("span", { class: "monogram", "aria-hidden": "true", text: letters });
  node.style.setProperty("--hue", hash);
  return node;
}

// Tabs over panes: [[key, label, render(pane)]]; the chosen key is kept in the address.
function tabs(list, chosen, onchoose) {
  const bar = el("div", { class: "tabbar", role: "tablist" });
  const pane = el("div", { class: "tabpane", role: "tabpanel" });
  const show = (key) => {
    clear(bar);
    for (const [k, label] of list) {
      bar.append(el("button", { type: "button", role: "tab", "aria-selected": String(k === key), class: k === key ? "on" : "", onclick: () => {
        show(k);
        if (onchoose) onchoose(k);
        // Tabs that scroll (a phone): the one chosen in sight, the page where it is.
        const on = bar.querySelector("button.on");
        if (on) on.scrollIntoView({ block: "nearest", inline: "nearest" });
      } }, label));
    }
    clear(pane);
    const found = list.find(([k]) => k === key) || list[0];
    found[2](pane);
    requestAnimationFrame(ink);
  };
  // The line under the tab chosen: where it is and how wide, measured once drawn; it slides
  // only after its first place is set. In a right-to-left page it is placed from the right.
  const ink = () => {
    const on = bar.querySelector("button.on");
    if (!on || !bar.isConnected || !on.offsetWidth) return;
    const x = document.documentElement.dir === "rtl" ? -(bar.scrollWidth - on.offsetLeft - on.offsetWidth) : on.offsetLeft;
    bar.style.setProperty("--ink-x", `${x}px`);
    bar.style.setProperty("--ink-width", `${on.offsetWidth}px`);
    if (bar.classList.contains("inked")) bar.classList.add("sliding");
    else bar.classList.add("inked");
  };
  new ResizeObserver(() => {
    bar.classList.remove("sliding");
    ink();
  }).observe(bar);
  show(chosen);
  return el("div", { class: "tabs" }, bar, pane);
}

// ---------------------------
//   Charts
// ---------------------------

// Stacked bars: columns [{label, tip?, parts: {key: n}}] (tip: a longer name for the tooltip),
// keys [[key, label, class]]. The newest
// column is on the right, as on a time line: with few columns the room on the left stays
// empty. The tallest total is written over the chart; each column has its values in a tooltip,
// written by format. A part too small to see keeps a sliver, so it is not taken for nothing.
function stackedBars(columns, keys, title, format = number) {
  const height = 120;
  const width = Math.max(columns.length * 14, 140);
  const offset = width - columns.length * 14;
  const max = Math.max(1, ...columns.map((c) => keys.reduce((sum, [k]) => sum + (c.parts[k] || 0), 0)));
  const chart = svg("svg", { viewBox: `0 0 ${width} ${height + 16}`, class: "chart", role: "img", "aria-label": title, preserveAspectRatio: "none" });
  chart.append(svg("line", { x1: 0, x2: width, y1: height, y2: height, class: "axis" }));
  chart.append(svg("line", { x1: 0, x2: width, y1: 6, y2: 6, class: "grid" }));
  columns.forEach((column, i) => {
    let y = height;
    const tip = [column.tip || column.label, ...keys.filter(([k]) => column.parts[k]).map(([k, label]) => `${label}: ${format(column.parts[k])}`)].join("\n");
    const x = offset + i * 14;
    const group = svg("g", { class: "bar" }, svg("title", { text: tip }), svg("rect", { x, y: 0, width: 14, height, class: "hit" }));
    for (const [k, , cls] of keys) {
      const n = column.parts[k] || 0;
      if (!n) continue;
      const h = Math.max(2, (n / max) * (height - 6));
      y -= h;
      group.append(svg("rect", { x: x + 2, y, width: 10, height: h, rx: 2, class: cls }));
    }
    if (y === height) group.append(svg("rect", { x: x + 2, y: height - 2, width: 10, height: 2, class: "bar-empty" }));
    chart.append(group);
  });
  const legend = el("div", { class: "legend" }, keys.map(([, label, cls]) => el("span", {}, el("i", { class: cls }), label)));
  // The labels under the bars, not under the empty room on their left; with few bars that
  // room gives way first, so that the labels do not run into each other.
  const room = el("i", { class: "axis-room" });
  room.style.flexBasis = `${((offset / width) * 100).toFixed(1)}%`;
  const axis = columns.length ? el("div", { class: "axis-labels" }, room, el("span", { text: columns.length > 1 ? columns[0].label : "" }), el("span", { text: columns[columns.length - 1].label })) : null;
  return el("figure", { class: "figure" }, el("span", { class: "axis-top", text: format(max) }), chart, axis, legend);
}

// Lines over days: series [{label, values: [n|null], dashed?}] over labels. The first series is
// drawn on top (two series of the same values show the first); a dashed one lets the line
// under it show, as a sum over its parts. The top of the scale is written
// over the chart, its middle by its line; each point has its values in a tooltip.
function lines(labels, series, title, format = bytes) {
  const height = 140;
  const width = 600;
  const all = series.flatMap((s) => s.values).filter((v) => typeof v === "number");
  if (!all.length) return el("p", { class: "muted", text: t("chart.no_data") });
  const max = Math.max(...all) * 1.1 || 1;
  const x = (i) => (labels.length > 1 ? (i / (labels.length - 1)) * width : width / 2);
  const y = (v) => height - (v / max) * height;
  const chart = svg("svg", { viewBox: `0 0 ${width} ${height + 4}`, class: "chart", role: "img", "aria-label": title, preserveAspectRatio: "none" });
  for (const fraction of [0.25, 0.5, 0.75]) chart.append(svg("line", { x1: 0, x2: width, y1: height * fraction, y2: height * fraction, class: "grid" }));
  [...series.entries()].reverse().forEach(([n, s]) => {
    let d = "";
    s.values.forEach((v, i) => {
      if (typeof v !== "number") return;
      const joined = typeof s.values[i - 1] === "number";
      d += `${d && joined ? "L" : "M"}${x(i).toFixed(1)},${y(v).toFixed(1)}`;
      // A point alone is drawn as a dot (a round cap on a tiny step).
      if (!joined && typeof s.values[i + 1] !== "number") d += "h0.1";
    });
    chart.append(svg("path", { d, class: `line c${(n % 8) + 1}${s.dashed ? " dashed" : ""}` }, svg("title", { text: s.label })));
  });
  // A band over each point, for its tooltip: the label and every series' value there.
  const step = labels.length > 1 ? width / (labels.length - 1) : width;
  labels.forEach((label, i) => {
    const tip = [label, ...series.map((s) => `${s.label}: ${format(s.values[i])}`)].join("\n");
    chart.append(svg("rect", { x: Math.max(0, x(i) - step / 2), y: 0, width: step, height, class: "hit" }, svg("title", { text: tip })));
  });
  const legend = el("div", { class: "legend" }, series.map((s, n) => {
    const last = [...s.values].reverse().find((v) => typeof v === "number");
    return el("span", {}, el("i", { class: `c${(n % 8) + 1}` }), `${s.label} · ${format(last)}`);
  }));
  const axis = el("div", { class: "axis-labels" }, el("span", { text: labels[0] || "" }), el("span", { text: labels.length > 1 ? labels[labels.length - 1] : "" }));
  const middle = el("span", { class: "axis-middle", text: format(max / 2) });
  return el("figure", { class: "figure" }, el("span", { class: "axis-top", text: format(max) }), el("div", { class: "chart-box" }, chart, middle), axis, legend);
}

// A strip of the last runs: green, amber, red squares, oldest first.
function runStrip(recent, size = RECENT_RUNS) {
  const box = el("div", { class: "strip", role: "img", "aria-label": t("plan.recent_runs") });
  const runs = (recent || []).slice(-size);
  for (let i = runs.length; i < size; i += 1) box.append(el("i", { class: "none" }));
  for (const run of runs) {
    const cls = { success: "ok", warning: "warn", failed: "bad" }[run.status] || "muted";
    box.append(el("i", { class: `${cls}${justNow(run.at) ? " fresh" : ""}`, title: `${t(`status.${run.status}`)} · ${when(run.at)}` }));
  }
  return box;
}

// The seconds a result counts as just in: its square or dot pops once as it shows.
const FRESH_SECONDS = 20;

// Whether a time (seconds) is within the last FRESH_SECONDS.
function justNow(seconds) {
  return typeof seconds === "number" && Date.now() / 1000 - seconds < FRESH_SECONDS;
}

// The runs a strip shows.
const RECENT_RUNS = 12;
