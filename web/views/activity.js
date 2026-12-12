"use strict";

// Activity: the operations (newest first, more on demand), the calendar of every
// scheduled run of a month with the runs already made, and the live log.

// ---------------------------
//   Operations
// ---------------------------

// The sources of the log lines, the audit (every change made through the API) first.
const LOG_SOURCES = ["audit", "quickrest", "scheduler", "restic", "rclone", "hook", "alerts", "gateway"];
// The lines of the log the page keeps.
const LOG_KEPT = 3000;

// The operations loaded as a CSV file: one row each, for an audit or a spreadsheet.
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

// The operations, a page at a time, filtered by kind, result and plan among those loaded;
// the finished ones can be chosen and removed (the bar for it shows once one is), the ones
// loaded exported.
async function operationsPane(pane) {
  const body = el("div");
  const more = button(t("action.load_more"), () => load(), "secondary");
  const selected = new Set();
  const filter = { kind: "", status: "", plan: "" };
  const removeChosen = button(t("action.remove_from_history"), async () => {
    if (!(await removeOperations([...selected]))) return;
    all = all.filter((op) => !selected.has(op.id));
    selected.clear();
    draw();
  }, "secondary small danger", "trash");
  const chosen = el("span", { class: "muted small grow" });
  const exportAll = button(t("action.export_csv"), () => exportOperations(shown()), "secondary small", "download");
  const pick = (key, options) => select([["", t(`activity.filter_${key}_all`)], ...options], "", { "aria-label": t(`activity.filter_${key}`), onchange: (e) => {
    filter[key] = e.target.value;
    draw();
  } });
  const kinds = () => [...new Set(all.map((op) => op.kind))].sort().map((k) => [k, t(`kind.${k}`)]);
  let kindSelect = pick("kind", []);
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
  const shown = () => all.filter((op) => (!filter.kind || op.kind === filter.kind) && (!filter.status || op.status === filter.status) && (!filter.plan || op.plan === filter.plan));
  const draw = () => {
    // The kinds offered are those loaded so far.
    const fresh = pick("kind", kinds());
    fresh.value = filter.kind;
    kindSelect.replaceWith(fresh);
    kindSelect = fresh;
    const ops = shown();
    clear(body).append(all.length && !ops.length
      ? empty("activity", t("activity.filter_none"))
      : operationsTable(ops, advancedMode() && can("admin") ? selected : null, counted));
    counted();
  };
  let before = 0;
  let all = [];
  const load = async () => {
    more.disabled = true;
    const answer = await api("GET", `/api/v1/operations?limit=100${before ? `&before=${before}` : ""}`);
    more.disabled = false;
    if (!answer.ok) {
      clear(body).append(el("p", { class: "error", text: errorText(answer.data) }));
      return;
    }
    all = all.concat(answer.data);
    if (answer.data.length) before = answer.data[answer.data.length - 1].id;
    more.hidden = answer.data.length < 100;
    draw();
  };
  pane.append(filters, bar, body, el("div", { class: "actions" }, more));
  await load();
}

// ---------------------------
//   Calendar
// ---------------------------

// The calendar of a month: scheduled runs ahead, operations made before.
async function calendarPane(pane) {
  let month = new Date();
  month = new Date(month.getFullYear(), month.getMonth(), 1);
  const head = el("div", { class: "calendar-head" });
  const grid = el("div", { class: "calendar" });
  const legend = el("div", { class: "legend" }, ["backup", "prune", "check", "verify"].map((k) => el("span", {}, el("i", { class: `kind-${k}` }), t(`kind.${k}`))));
  pane.append(head, legend, grid);
  const draw = async () => {
    const first = new Date(month);
    const last = new Date(month.getFullYear(), month.getMonth() + 1, 0, 23, 59, 59);
    clear(head).append(
      iconButton("arrow_left", t("calendar.previous"), () => {
        month = new Date(month.getFullYear(), month.getMonth() - 1, 1);
        draw();
      }, "ghost"),
      el("h3", { text: first.toLocaleDateString(I18N.locale, { month: "long", year: "numeric" }) }),
      iconButton("arrow_right", t("calendar.next"), () => {
        month = new Date(month.getFullYear(), month.getMonth() + 1, 1);
        draw();
      }, "ghost"),
      button(t("calendar.today"), () => {
        const now = new Date();
        month = new Date(now.getFullYear(), now.getMonth(), 1);
        draw();
      }, "secondary small"));
    const now = Math.floor(Date.now() / 1000);
    const from = Math.max(now, Math.floor(first / 1000));
    const to = Math.floor(last / 1000);
    const [planned, done] = await Promise.all([
      to > now ? api("GET", `/api/v1/calendar?from=${from}&to=${to}`) : Promise.resolve({ ok: true, data: { runs: [] } }),
      api("GET", "/api/v1/operations?limit=500"),
    ]);
    const byDay = new Map();
    const add = (stamp, item) => {
      const key = new Date(stamp * 1000).getDate();
      if (!byDay.has(key)) byDay.set(key, []);
      byDay.get(key).push({ stamp, ...item });
    };
    if (planned.ok) for (const run of planned.data.runs) add(run.at, { kind: run.kind, plan: run.plan, planned: true });
    if (done.ok) {
      for (const op of done.data) {
        const stamp = op.started || op.queued;
        if (stamp >= first / 1000 && stamp <= to && ["backup", "prune", "check", "verify"].includes(op.kind)) add(stamp, { kind: op.kind, plan: op.plan, status: op.status, id: op.id });
      }
    }
    clear(grid);
    // Monday first.
    for (const [, key] of WEEKDAYS) grid.append(el("div", { class: "calendar-weekday", text: t(`schedule.day_${key}`) }));
    const offset = (first.getDay() + 6) % 7;
    for (let i = 0; i < offset; i += 1) grid.append(el("div", { class: "calendar-day blank" }));
    const today = new Date();
    for (let d = 1; d <= last.getDate(); d += 1) {
      const items = (byDay.get(d) || []).sort((a, b) => a.stamp - b.stamp);
      const isToday = today.getFullYear() === month.getFullYear() && today.getMonth() === month.getMonth() && today.getDate() === d;
      const counts = new Map();
      for (const item of items) counts.set(item.stamp, (counts.get(item.stamp) || 0) + 1);
      const cell = el("div", { class: `calendar-day${isToday ? " today" : ""}` }, el("span", { class: "calendar-date", text: d }));
      for (const item of items.slice(0, 6)) {
        const time = new Date(item.stamp * 1000).toLocaleTimeString(I18N.locale, { hour: "2-digit", minute: "2-digit" });
        const crowded = counts.get(item.stamp) > 1;
        const title = `${time} · ${t(`kind.${item.kind}`)} · ${planName(item.plan)}${item.status ? ` · ${t(`status.${item.status}`)}` : ""}${crowded ? ` · ${t("calendar.same_time", { count: counts.get(item.stamp) })}` : ""}`;
        const cls = `event kind-${item.kind}${item.planned ? " planned" : ""}${item.status === "failed" ? " failed" : ""}${crowded ? " crowded" : ""}`;
        cell.append(item.id
          ? el("button", { type: "button", class: cls, title, onclick: () => showOperation(item.id) }, el("span", { text: time }), " ", planName(item.plan))
          : el("span", { class: cls, title }, el("span", { text: time }), " ", planName(item.plan)));
      }
      if (items.length > 6) cell.append(el("small", { class: "muted", text: t("calendar.more", { count: items.length - 6 }) }));
      grid.append(cell);
    }
    if (planned.ok && planned.data.truncated) grid.after(el("p", { class: "warning small", text: t("calendar.truncated") }));
  };
  await draw();
}

// ---------------------------
//   Log
// ---------------------------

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
    const rows = shown().map((l) => [new Date(l.time * 1000).toISOString(), l.source, l.text]);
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
      lines.push({ ...line, shown: `${new Date(line.time * 1000).toLocaleTimeString(I18N.locale)} [${line.source}] ${line.text}` });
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
