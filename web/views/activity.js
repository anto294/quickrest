"use strict";

// Activity: the operations (newest first, a page at a time), the calendar of every
// scheduled run of a month with the runs already made, and the live log.

// ---------------------------
//   Operations
// ---------------------------

// The sources of the log lines, the audit (every change made through the API) first.
const LOG_SOURCES = ["audit", "quickrest", "scheduler", "restic", "rclone", "hook", "alerts", "gateway"];
// The lines of the log the page keeps.
const LOG_KEPT = 3000;

// Operations as a CSV file: one row each, for an audit or a spreadsheet.
function exportOperations(ops) {
  const iso = (seconds) => (seconds ? new Date(seconds * 1000).toISOString() : "");
  const head = ["id", "kind", "plan", "repository", "trigger", "status", "queued", "started", "ended", "duration_s", "attempt", "files", "bytes_added", "snapshot", "error_code", "error"];
  const rows = ops.map((op) => {
    const s = op.summary || {};
    return [
      op.id, op.kind, op.plan ? planName(op.plan) : "", op.repo ? repoName(op.repo) : "", op.trigger || "", op.status,
      iso(op.queued), iso(op.started), iso(op.ended),
      op.started && op.ended ? Math.round(op.ended - op.started) : "",
      op.attempt || "", s.total_files_processed ?? "", s.data_added ?? "", s.snapshot_id || "",
      op.error_code || "", op.error || "",
    ];
  });
  saveFile(csvText([head, ...rows]), datedName("quickrest-activity", "csv"), "text/csv");
}

// The states an operation's filter offers.
const OPERATION_STATES = ["success", "warning", "failed", "cancelled", "interrupted", "running", "queued"];
// The operations asked at once when all of them are read (the most the API gives).
const OPERATIONS_READ = 500;

// The address of the operations filter lets through (plan, kind, status: those not empty),
// with what else the request asks.
function operationsAddress(filter, asked) {
  const query = new URLSearchParams(asked);
  for (const [key, value] of Object.entries(filter)) if (value) query.set(key, value);
  return `/api/v1/operations?${query}`;
}

// Every operation filter lets through, read a part at a time: the API's last answer, with
// all of them as its data when none failed.
async function everyOperation(filter) {
  const all = [];
  for (let before = 0; ;) {
    const answer = await api("GET", operationsAddress(filter, { limit: OPERATIONS_READ, before }));
    if (!answer.ok) return answer;
    all.push(...answer.data);
    if (answer.data.length < OPERATIONS_READ) return { ...answer, data: all };
    before = answer.data[answer.data.length - 1].id;
  }
}

// The operations filter() lets through, newest first, a page at a time: a box to put in the
// page, with load() to read the page again and restart() to go back to the newest (a filter
// changed). selected (a Set of IDs) is for the rows of the page shown: turning it empties it.
// onread is told the kinds the history holds; none() is the text of a list with nothing in it.
function operationsList(filter, { selected = null, onselect = null, onread = null, none = () => t("operation.none") } = {}) {
  const body = el("div", { class: "page-rows" }, loading());
  // The IDs the pages shown so far start below, the newest page first: an operation queued
  // meanwhile moves no row from a page to another.
  const place = placeOf("operations", () => ({ filter: "", starts: [0] }));
  let asked = 0;
  // Read the page that starts at the last of starts; it shows once read, and is kept as
  // where the list is.
  const read = async (starts) => {
    const mine = ++asked;
    const wanted = filter();
    const answer = await api("GET", operationsAddress(wanted, { meta: 1, limit: savedPageSize(), before: starts[starts.length - 1] }));
    // Another page, or another filter, was asked meanwhile.
    if (mine !== asked) return;
    if (!answer.ok) {
      clear(body).append(el("p", { class: "error", text: errorText(answer.data) }));
      return;
    }
    const { operations, newer, total, kinds } = answer.data;
    // Nothing is left on this page (its rows were removed): the one before it.
    if (!operations.length && starts.length > 1) {
      await read(starts.slice(0, -1));
      return;
    }
    Object.assign(place, { filter: JSON.stringify(wanted), starts });
    if (selected) selected.clear();
    if (onread) onread(kinds);
    clear(body).append(operations.length ? operationsTable(operations, selected, onselect) : empty("activity", none()));
    if (onselect) onselect();
    foot.show(newer, operations.length, total);
    place.last = operations.length ? operations[operations.length - 1].id : 0;
  };
  const foot = pager(async (by) => {
    await read(by > 0 ? [...place.starts, place.last] : place.starts.slice(0, -1));
    backToTop(body);
  }, () => read([0]));
  const node = el("div", {}, body, foot);
  node.load = () => read(place.filter === JSON.stringify(filter()) ? place.starts : [0]);
  node.restart = () => read([0]);
  return node;
}

// The operations: filtered by kind, result and plan, a page at a time; the finished ones of
// the page can be chosen and removed (the bar for it shows once one is), all those the
// filters let through exported.
async function operationsPane(pane) {
  const selected = new Set();
  const filter = { kind: "", status: "", plan: "" };
  const removeChosen = button(t("action.remove_from_history"), async () => {
    if (await removeOperations([...selected])) await list.load();
  }, "secondary small danger", "trash");
  const chosen = el("span", { class: "muted small grow" });
  const exportAll = button(t("action.export_csv"), async () => {
    const answer = await everyOperation(filter);
    if (answer.ok) exportOperations(answer.data);
    else toast(errorText(answer.data), "error");
  }, "secondary small", "download");
  exportAll.title = t("activity.export_help");
  const pick = (key, options) => select([["", t(`activity.filter_${key}_all`)], ...options], "", { "aria-label": t(`activity.filter_${key}`), onchange: (e) => {
    filter[key] = e.target.value;
    list.restart();
  } });
  const kindSelect = pick("kind", []);
  // The kinds offered are those the history holds (and the one chosen, when its last
  // operation was just removed).
  const offerKinds = (kinds) => {
    const offered = [...new Set([...kinds, filter.kind].filter(Boolean))].sort();
    if (offered.join() === kindSelect.dataset.kinds) return;
    kindSelect.dataset.kinds = offered.join();
    clear(kindSelect).append(...[["", t("activity.filter_kind_all")], ...offered.map((k) => [k, t(`kind.${k}`)])].map(([value, label]) => el("option", { value, selected: value === filter.kind }, label)));
  };
  const filters = el("div", { class: "list-tools" },
    kindSelect,
    pick("status", OPERATION_STATES.map((st) => [st, t(`status.${st}`)])),
    pick("plan", (STATE.config.plans || []).map((p) => [p.id, p.name])),
    el("span", { class: "spacer" }),
    // The CSV is of advanced mode.
    advancedMode() ? exportAll : null);
  // Removing from the history is of advanced mode, for admins.
  const bar = el("div", { class: "actions chosen-actions", hidden: true }, chosen, removeChosen);
  const counted = () => {
    bar.hidden = !selected.size;
    chosen.textContent = selected.size ? t("operation.chosen", { count: selected.size }) : "";
  };
  const list = operationsList(() => filter, {
    selected: advancedMode() && can("admin") ? selected : null,
    onselect: counted,
    onread: offerKinds,
    none: () => t(Object.values(filter).some(Boolean) ? "activity.filter_none" : "operation.none"),
  });
  pane.append(filters, bar, list);
  await list.load();
}

// ---------------------------
//   Calendar
// ---------------------------

// The lines a day of the calendar has room for; past them, the last line counts the rest.
const DAY_ENTRIES = 4;

// The runs of a day in entries: the planned ones of one kind at the same minute as one ("03:00
// · 5 plans"), the ones that went well likewise; a failure always alone.
function dayEntries(items) {
  const entries = new Map();
  for (const item of items) {
    const minute = Math.floor(item.stamp / 60);
    const key = item.status === "failed" ? `f${item.id}` : `${item.planned ? "p" : "d"}${minute}${item.kind}${item.status || ""}`;
    if (!entries.has(key)) entries.set(key, []);
    entries.get(key).push(item);
  }
  return [...entries.values()];
}

// The calendar of a month: scheduled runs ahead, operations made before. The arrows slide
// the month in from their side.
async function calendarPane(pane) {
  let month = new Date();
  month = new Date(month.getFullYear(), month.getMonth(), 1);
  const head = el("div", { class: "calendar-head" });
  const weekdays = el("div", { class: "calendar-weekdays" }, WEEKDAYS.map(([, key]) => el("div", { class: "calendar-weekday", text: t(`schedule.day_${key}`) })));
  const grid = el("div", { class: "calendar" });
  const legend = el("div", { class: "legend" },
    ["backup", "prune", "check", "verify"].map((k) => el("span", {}, el("i", { class: `kind-${k}` }), t(`kind.${k}`))),
    el("span", {}, el("i", { class: "event-key planned" }), t("calendar.key_planned")),
    el("span", {}, el("i", { class: "event-key failed" }), t("status.failed")));
  const truncated = el("p", { class: "warning small", hidden: true, text: t("calendar.truncated") });
  // Days that could not be read are not days without runs: said over the month.
  const problem = el("p", { class: "error", hidden: true });
  pane.append(head, legend, problem, weekdays, grid, truncated);
  let drawn = 0;
  const draw = async (way = "") => {
    const first = new Date(month);
    const last = new Date(month.getFullYear(), month.getMonth() + 1, 0, 23, 59, 59);
    const step = (by) => {
      month = new Date(month.getFullYear(), month.getMonth() + by, 1);
      draw(by > 0 ? "next" : "previous");
    };
    clear(head).append(
      iconButton("arrow_left", t("calendar.previous"), () => step(-1), "ghost"),
      el("h2", { text: first.toLocaleDateString(I18N.locale, { month: "long", year: "numeric" }) }),
      iconButton("arrow_right", t("calendar.next"), () => step(1), "ghost"),
      button(t("calendar.today"), () => {
        const now = new Date();
        const target = new Date(now.getFullYear(), now.getMonth(), 1);
        const way = target > month ? "next" : target < month ? "previous" : "";
        month = target;
        draw(way);
      }, "secondary small"));
    const now = Math.floor(Date.now() / 1000);
    const from = Math.max(now, Math.floor(first / 1000));
    const to = Math.floor(last / 1000);
    const none = Promise.resolve({ ok: true, data: { runs: [] } });
    const start = Math.floor(first / 1000);
    const mine = ++drawn;
    const [planned, done] = await Promise.all([
      to > now ? api("GET", `/api/v1/calendar?from=${from}&to=${to}`) : none,
      start <= now ? api("GET", `/api/v1/calendar/past?from=${start}&to=${to}`) : none,
    ]);
    // The arrows went on to another month meanwhile.
    if (mine !== drawn) return;
    const failed = [planned, done].find((answer) => !answer.ok);
    problem.hidden = !failed;
    problem.textContent = failed ? errorText(failed.data) : "";
    const byDay = new Map();
    const add = (stamp, item) => {
      const key = new Date(stamp * 1000).getDate();
      if (!byDay.has(key)) byDay.set(key, []);
      byDay.get(key).push({ stamp, ...item });
    };
    if (planned.ok) for (const run of planned.data.runs) add(run.at, { kind: run.kind, plan: run.plan, planned: true });
    if (done.ok) {
      for (const run of done.data.runs) add(run.at, { kind: run.kind, plan: run.plan, status: run.status, id: run.id });
    }
    clear(grid);
    grid.classList.remove("slide-next", "slide-previous");
    if (way) {
      // Read the layout once, so the animation starts again.
      void grid.offsetWidth;
      grid.classList.add(`slide-${way}`);
    }
    // Monday first.
    const offset = (first.getDay() + 6) % 7;
    for (let i = 0; i < offset; i += 1) grid.append(el("div", { class: "calendar-day blank" }));
    const today = new Date();
    const todayStart = new Date(today.getFullYear(), today.getMonth(), today.getDate());
    for (let d = 1; d <= last.getDate(); d += 1) {
      const entries = dayEntries((byDay.get(d) || []).sort((a, b) => a.stamp - b.stamp));
      const date = new Date(month.getFullYear(), month.getMonth(), d);
      const isToday = date.getTime() === todayStart.getTime();
      const cell = el("div", { class: `calendar-day${isToday ? " today" : ""}${date < todayStart ? " past" : ""}` }, el("span", { class: "calendar-date", text: d }));
      // A failure shows first: it is what one looks for.
      const ordered = [...entries.filter((e) => e[0].status === "failed"), ...entries.filter((e) => e[0].status !== "failed")];
      // Room for DAY_ENTRIES lines: with more, one of them counts the rest.
      const fits = ordered.length > DAY_ENTRIES ? DAY_ENTRIES - 1 : DAY_ENTRIES;
      for (const group of ordered.slice(0, fits)) {
        const item = group[0];
        const time = new Date(item.stamp * 1000).toLocaleTimeString(I18N.locale, { hour: "2-digit", minute: "2-digit" });
        const names = group.map((g) => planName(g.plan));
        const label = group.length > 1 ? t("calendar.plans_count", { count: group.length }) : names[0];
        const title = `${time} · ${t(`kind.${item.kind}`)}${item.status ? ` · ${t(`status.${item.status}`)}` : ""}\n${names.join("\n")}`;
        const cls = `event kind-${item.kind}${item.planned ? " planned" : ""}${item.status === "failed" ? " failed" : ""}${group.length > 1 ? " grouped" : ""}`;
        cell.append(item.id && group.length === 1
          ? el("button", { type: "button", class: cls, title, onclick: () => showOperation(item.id) }, el("span", { text: time }), " ", label)
          : el("span", { class: cls, title }, el("span", { text: time }), " ", label));
      }
      if (ordered.length > fits) cell.append(el("small", { class: "muted", text: t("calendar.more", { count: ordered.length - fits }) }));
      grid.append(cell);
    }
    truncated.hidden = ![planned, done].some((answer) => answer.ok && answer.data.truncated);
  };
  await draw();
}

// ---------------------------
//   Log
// ---------------------------

// When a line of the log was written, in ms: the core sends an RFC 3339 text (a number of
// seconds is read too).
function logTime(line) {
  return typeof line.time === "number" ? line.time * 1000 : Date.parse(line.time);
}

// The live log: new lines every few seconds while it is shown.
async function logPane(pane) {
  const pre = el("pre", { class: "log tall" });
  const filter = textInput("", { type: "search", placeholder: t("log.filter"), "aria-label": t("log.filter") });
  const sources = select([["", t("log.all_sources")], ...LOG_SOURCES.map((s) => [s, t(`log.source_${s}`)])], "", { "aria-label": t("log.source") });
  let seq = 0;
  let lines = [];
  // The lines the filters let through.
  const shown = () => {
    const wanted = filter.value.toLowerCase();
    return lines.filter((l) => (!sources.value || l.source === sources.value) && (!wanted || l.shown.toLowerCase().includes(wanted)));
  };
  const exportLines = button(t("action.export_csv"), () => {
    const rows = shown().map((l) => [Number.isNaN(logTime(l)) ? String(l.time) : new Date(logTime(l)).toISOString(), l.source, l.text]);
    saveFile(csvText([["time", "source", "text"], ...rows]), datedName(`quickrest-log${sources.value ? `-${sources.value}` : ""}`, "csv"), "text/csv");
  }, "secondary small", "download");
  const holder = el("div", { class: "stack" }, el("div", { class: "list-tools" }, el("label", { class: "search" }, icon("search"), filter), sources, el("span", { class: "spacer" }), exportLines), pre);
  const draw = () => {
    const atEnd = pre.scrollTop + pre.clientHeight >= pre.scrollHeight - 20;
    pre.textContent = shown().map((l) => l.shown).join("\n");
    if (atEnd) pre.scrollTop = pre.scrollHeight;
  };
  holder.dataset.live = "1";
  holder.refresh = async () => {
    const answer = await api("GET", `/api/v1/logs?since=${seq}`);
    if (!answer.ok) return;
    for (const line of answer.data) {
      const at = logTime(line);
      const time = Number.isNaN(at) ? String(line.time) : new Date(at).toLocaleTimeString(I18N.locale);
      lines.push({ ...line, shown: `${time} [${line.source}] ${line.text}` });
      seq = Math.max(seq, line.seq);
    }
    lines = lines.slice(-LOG_KEPT);
    draw();
  };
  filter.addEventListener("input", draw);
  sources.addEventListener("change", draw);
  pane.append(holder);
  await holder.refresh();
  pre.scrollTop = pre.scrollHeight;
}

// ---------------------------
//   View
// ---------------------------

VIEWS.activity = async (view) => {
  setHeader(t("nav.activity"));
  // What runs now shows only while something does.
  view.append(runningCard(() => true));
  view.append(card(null, null, tabs([
    ["operations", t("activity.operations"), operationsPane],
    ["calendar", t("activity.calendar"), calendarPane],
    advancedMode() ? ["log", t("activity.log"), logPane] : null,
  ].filter(Boolean), STATE.route.id === "log" && !advancedMode() ? "operations" : STATE.route.id || "operations", (key) => history.replaceState(null, "", `#/activity/${key}`))));
};
