"use strict";

// The page of quickrest: tabs built from the JSON of the API, as DOM nodes only
// (never innerHTML with what the server sends). Every change carries the
// X-Requested-With header the gateway's CSRF check wants.

const STATE = { config: null, status: null, tab: "overview", logSeq: 0, logs: [], snapshotsRepo: "", timer: 0 };
const TABS = ["overview", "plans", "repos", "remotes", "snapshots", "operations", "logs", "settings", "security"];
const TAB_ICONS = { overview: "overview", plans: "calendar", repos: "backup", remotes: "upload", snapshots: "history", operations: "smart", logs: "logs", settings: "settings", security: "security" };
const POLL_MS = 4000;

// ---------------------------
//   DOM helpers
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
  for (const child of children.flat()) {
    if (child === null || child === undefined || child === false) continue;
    node.append(child instanceof Node ? child : document.createTextNode(String(child)));
  }
  return node;
}

function clear(node) {
  while (node.firstChild) node.firstChild.remove();
  return node;
}

function button(label, onclick, cls = "", iconName = "") {
  const node = el("button", { type: "button", class: cls, onclick }, label);
  if (iconName) node.prepend(icon(iconName));
  return node;
}

function when(seconds) {
  if (!seconds) return "—";
  return new Date(seconds * 1000).toLocaleString(I18N.locale);
}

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

function duration(seconds) {
  if (typeof seconds !== "number") return "—";
  const s = Math.round(seconds);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  return h ? `${h}h ${m}m` : m ? `${m}m ${s % 60}s` : `${s}s`;
}

// ---------------------------
//   API
// ---------------------------

// Call the API: { ok, status, data }. A 401 means the session is over: back to the login.
async function api(method, path, body, headers = {}) {
  const options = { method, headers: { "X-Requested-With": "fetch", ...headers } };
  if (body !== undefined) {
    options.headers["Content-Type"] = "application/json";
    options.body = JSON.stringify(body);
  }
  let response;
  try {
    response = await fetch(path, options);
  } catch {
    return { ok: false, status: 0, data: { error: "network", problems: [] } };
  }
  if (response.status === 401 && !path.startsWith("/api/v1/auth/")) {
    location.href = "/login";
    return { ok: false, status: 401, data: { error: "unauthorized", problems: [] } };
  }
  const data = await response.json().catch(() => ({}));
  return { ok: response.ok, status: response.status, data };
}

// The text of an error answer: its code, then each problem of a field.
function errorText(data) {
  const lines = [t(`error.${data.error || "unknown"}`, data.params || {})];
  for (const problem of data.problems || []) {
    const field = problem.field ? `${problem.field}: ` : "";
    const text = problem.params && problem.params.text ? ` (${problem.params.text})` : "";
    lines.push(`${field}${t(`error.${problem.code}`, problem.params || {})}${text}`);
  }
  return lines.join("\n");
}

function toast(text, kind = "info") {
  const box = document.getElementById("banners");
  const node = el("div", { class: `banner ${kind}`, role: kind === "error" ? "alert" : "status" }, icon(kind === "error" ? "error" : kind === "warning" ? "warning" : "info"), el("div", { class: "banner-body" }, el("p", { text })));
  node.append(button(t("action.close"), () => node.remove(), "ack link"));
  box.append(node);
  if (kind !== "error") setTimeout(() => node.remove(), 6000);
}

// ---------------------------
//   Tested dot
// ---------------------------

// The dot of a repository or remote: green tested with this configuration, red failed, grey not tested.
function dot(tested) {
  const state = (tested && tested.state) || "untested";
  let title = t(`tested.${state}`);
  if (tested && tested.at) title += ` · ${when(tested.at)}`;
  if (tested && tested.code) title += ` · ${t(`error.${tested.code}`)}`;
  return el("span", { class: `dot ${state}`, title, role: "img", "aria-label": title });
}

// ---------------------------
//   Dialog
// ---------------------------

function openDialog(title, body) {
  const dialog = document.getElementById("dialog");
  document.getElementById("dialog-title").textContent = title;
  clear(document.getElementById("dialog-body")).append(body);
  if (!dialog.open) dialog.showModal();
}

function closeDialog() {
  const dialog = document.getElementById("dialog");
  if (dialog.open) dialog.close();
}

// ---------------------------
//   Forms
// ---------------------------

// A form from fields: [{ name, type, label, help, options, value, placeholder }]; read() gives the values.
function form(fields, onsubmit, submitLabel) {
  const inputs = {};
  const error = el("p", { class: "error", role: "alert" });
  const node = el("form", { class: "fields", novalidate: true });
  for (const f of fields) {
    let input;
    if (f.type === "select") {
      input = el("select", { name: f.name }, f.options.map(([value, label]) => el("option", { value, selected: String(f.value) === String(value) }, label)));
    } else if (f.type === "checkbox") {
      input = el("input", { type: "checkbox", name: f.name, checked: Boolean(f.value) });
    } else if (f.type === "list") {
      input = el("textarea", { name: f.name, rows: 3, spellcheck: "false", placeholder: f.placeholder || "" });
      input.value = (f.value || []).join("\n");
    } else {
      input = el("input", { type: f.type || "text", name: f.name, spellcheck: "false", autocomplete: f.type === "password" ? "new-password" : "off", placeholder: f.placeholder || "" });
      if (f.value !== undefined && f.value !== null && f.type !== "password") input.value = f.value;
    }
    inputs[f.name] = { input, field: f };
    const label = f.type === "checkbox"
      ? el("label", { class: "check" }, input, el("span", { text: f.label }))
      : el("label", { class: `field${f.wide ? " wide" : ""}` }, el("span", { text: f.label }), input);
    if (f.help) label.append(el("small", { class: "muted", text: f.help }));
    node.append(label);
  }
  const read = () => {
    const values = {};
    for (const [name, { input, field }] of Object.entries(inputs)) {
      if (field.type === "checkbox") values[name] = input.checked;
      else if (field.type === "number") values[name] = input.value === "" ? 0 : Number(input.value);
      else if (field.type === "list") values[name] = input.value.split("\n").map((s) => s.trim()).filter(Boolean);
      else values[name] = input.value;
    }
    return values;
  };
  const submit = el("button", { type: "submit" }, submitLabel || t("action.save"));
  node.append(error, el("div", { class: "actions" }, submit));
  node.addEventListener("submit", async (event) => {
    event.preventDefault();
    error.textContent = "";
    submit.disabled = true;
    try {
      const message = await onsubmit(read());
      if (message) error.textContent = message;
    } finally {
      submit.disabled = false;
    }
  });
  return { node, inputs, read, error };
}

// ---------------------------
//   Data
// ---------------------------

async function loadConfig() {
  const answer = await api("GET", "/api/v1/config");
  if (answer.ok) STATE.config = answer.data;
  return answer.ok;
}

async function loadStatus() {
  const answer = await api("GET", "/api/v1/status");
  if (!answer.ok) return;
  STATE.status = answer.data;
  document.getElementById("version").textContent = `quickrest ${answer.data.version}`;
  const active = answer.data.operations.filter((o) => o.status === "running").length;
  const pill = document.getElementById("activity");
  pill.dataset.mode = active ? "running" : "waiting";
  pill.textContent = active ? t("status.running_count", { count: active }) : t("status.idle");
}

function repoName(id) {
  const repo = STATE.config.repos.find((r) => r.id === id);
  return repo ? repo.name : id;
}

function planName(id) {
  const plan = STATE.config.plans.find((p) => p.id === id);
  return plan ? plan.name : id || "—";
}

// Queue an operation; report a duplicate or an error.
async function submit(method, path, body) {
  const answer = await api(method, path, body);
  if (answer.ok) toast(t("message.queued", { id: answer.data.id }));
  else toast(errorText(answer.data), "error");
  await loadStatus();
  return answer;
}

// ---------------------------
//   Overview
// ---------------------------

function statusBadge(status) {
  const kind = { success: "ok", warning: "warning", failed: "error", cancelled: "warning", interrupted: "error" }[status] || "";
  return el("span", { class: `badge ${kind}`, text: t(`status.${status}`) });
}

function renderOverview(view) {
  const status = STATE.status || { operations: [], plans: [], checks: [] };
  for (const check of status.checks || []) {
    view.append(el("div", { class: "banner warning" }, icon("warning"), el("div", { class: "banner-body" }, el("p", { text: t(`check.${check.code}`, check.params || {}) }))));
  }
  if (!STATE.config.settings.global_key_set) {
    view.append(el("div", { class: "banner info" }, icon("info"), el("div", { class: "banner-body" }, el("p", { text: t("help.global_key_first") }))));
  }
  const running = el("section", { class: "card" }, el("div", { class: "card-head" }, el("h2", { text: t("overview.active") })));
  if (!status.operations.length) running.append(el("p", { class: "muted", text: t("overview.nothing_running") }));
  for (const op of status.operations) running.append(operationLine(op));
  const plans = el("section", { class: "card" }, el("div", { class: "card-head" }, el("h2", { text: t("tab.plans") })));
  const table = el("table", { class: "list" }, el("tr", {}, ["plan.name", "plan.last", "plan.last_good", "plan.next", ""].map((k) => el("th", { text: k ? t(k) : "" }))));
  for (const plan of STATE.config.plans) {
    const info = (status.plans || []).find((p) => p.id === plan.id) || {};
    table.append(
      el("tr", { class: info.last && info.last.status === "failed" ? "failed" : "" },
        el("td", { text: plan.name }),
        el("td", {}, info.last ? statusBadge(info.last.status) : "—", " ", info.last ? when(info.last.ended) : ""),
        el("td", { text: info.last_good ? when(info.last_good.ended) : "—" }),
        el("td", { text: plan.enabled ? when(info.next) : t("plan.disabled") }),
        el("td", {}, button(t("action.run_now"), () => submit("POST", `/api/v1/plans/${plan.id}/run`), "secondary", "backup")),
      ),
    );
  }
  plans.append(STATE.config.plans.length ? el("div", { class: "table-scroll" }, table) : el("p", { class: "muted", text: t("plan.none") }));
  view.append(el("div", { class: "grid" }, running, plans));
}

// One queued or running operation, with its progress and a cancel button.
function operationLine(op) {
  const progress = op.progress || {};
  const parts = [t(`kind.${op.kind}`), op.plan ? planName(op.plan) : repoName(op.repo), statusBadge(op.status)];
  const line = el("div", { class: "op-line" }, el("strong", {}, parts[0], " · ", parts[1]), " ", parts[2]);
  if (typeof progress.percent_done === "number") {
    line.append(el("progress", { max: 1, value: progress.percent_done }), " ", `${Math.round(progress.percent_done * 100)}%`);
    if (progress.seconds_remaining) line.append(" · ", t("overview.remaining", { time: duration(progress.seconds_remaining) }));
  }
  if (progress.retry_at) line.append(" · ", t("overview.retry_at", { time: when(progress.retry_at) }));
  if (progress.current) line.append(el("div", { class: "muted small", text: progress.current }));
  line.append(button(t("action.cancel"), async () => {
    const answer = await api("POST", `/api/v1/operations/${op.id}/cancel`);
    if (!answer.ok) toast(errorText(answer.data), "error");
    await loadStatus();
    render();
  }, "link"));
  line.append(button(t("action.details"), () => showOperation(op.id), "link"));
  return line;
}

// ---------------------------
//   Plans
// ---------------------------

function renderPlans(view) {
  const card = el("section", { class: "card" }, el("div", { class: "card-head" }, el("h2", { text: t("tab.plans") }), button(t("action.add"), () => editPlan(null), "", "calendar")));
  if (!STATE.config.repos.length) card.append(el("p", { class: "muted", text: t("help.repo_first") }));
  const table = el("table", { class: "list" }, el("tr", {}, ["plan.name", "plan.repo", "plan.schedule", "plan.paths", ""].map((k) => el("th", { text: k ? t(k) : "" }))));
  for (const plan of STATE.config.plans) {
    const problems = (plan.problems || []).map((p) => `${p.field}: ${t(`error.${p.code}`, p.params || {})}`).join("\n");
    table.append(el("tr", { class: problems ? "failed" : "" },
      el("td", {}, plan.name, problems ? el("div", { class: "error small", text: problems }) : null),
      el("td", { text: repoName(plan.repo) }),
      el("td", { text: plan.enabled ? plan.schedule || t("plan.manual") : t("plan.disabled") }),
      el("td", { class: "small", text: plan.paths.join(", ") }),
      el("td", {},
        button(t("action.run_now"), () => submit("POST", `/api/v1/plans/${plan.id}/run`), "secondary"),
        button(t("action.forget"), () => submit("POST", `/api/v1/plans/${plan.id}/forget`), "link"),
        button(t("action.edit"), () => editPlan(plan), "link"),
        button(t("action.delete"), () => remove(`/api/v1/plans/${plan.id}`, plan.name), "link danger"),
      )));
  }
  card.append(el("div", { class: "table-scroll" }, table));
  view.append(card);
}

function editPlan(plan) {
  const p = plan || { name: "", repo: (STATE.config.repos[0] || {}).id, paths: [], excludes: [], iexcludes: [], tags: [], schedule: "0 3 * * *", run_missed: true, forget: true, enabled: true, exclude_caches: true, one_file_system: false, exclude_larger_than: "", retries: 0, retry_delay: 10, replicas: [], hooks: { before: "", after: "", failure: "" }, retention: { keep_last: 0, keep_hourly: 0, keep_daily: 7, keep_weekly: 4, keep_monthly: 12, keep_yearly: 0, keep_within: "" } };
  const repos = STATE.config.repos.map((r) => [r.id, r.name]);
  const hooks = [["", t("plan.no_hook")], ...STATE.config.hooks.map((h) => [h, h])];
  const r = p.retention;
  const f = form([
    { name: "name", label: t("plan.name"), value: p.name },
    { name: "repo", type: "select", label: t("plan.repo"), options: repos, value: p.repo },
    { name: "paths", type: "list", label: t("plan.paths"), value: p.paths, help: t("help.paths", { roots: STATE.config.roots.backup.join(", ") || "—" }), wide: true },
    { name: "excludes", type: "list", label: t("plan.excludes"), value: p.excludes, wide: true },
    { name: "iexcludes", type: "list", label: t("plan.iexcludes"), value: p.iexcludes },
    { name: "tags", type: "list", label: t("plan.tags"), value: p.tags },
    { name: "exclude_larger_than", label: t("plan.exclude_larger_than"), value: p.exclude_larger_than, placeholder: "2G" },
    { name: "exclude_caches", type: "checkbox", label: t("plan.exclude_caches"), value: p.exclude_caches },
    { name: "one_file_system", type: "checkbox", label: t("plan.one_file_system"), value: p.one_file_system },
    { name: "schedule", label: t("plan.schedule"), value: p.schedule, help: t("help.cron") },
    { name: "enabled", type: "checkbox", label: t("plan.enabled"), value: p.enabled },
    { name: "run_missed", type: "checkbox", label: t("plan.run_missed"), value: p.run_missed },
    { name: "forget", type: "checkbox", label: t("plan.forget"), value: p.forget },
    { name: "keep_last", type: "number", label: t("retention.keep_last"), value: r.keep_last },
    { name: "keep_hourly", type: "number", label: t("retention.keep_hourly"), value: r.keep_hourly },
    { name: "keep_daily", type: "number", label: t("retention.keep_daily"), value: r.keep_daily },
    { name: "keep_weekly", type: "number", label: t("retention.keep_weekly"), value: r.keep_weekly },
    { name: "keep_monthly", type: "number", label: t("retention.keep_monthly"), value: r.keep_monthly },
    { name: "keep_yearly", type: "number", label: t("retention.keep_yearly"), value: r.keep_yearly },
    { name: "keep_within", label: t("retention.keep_within"), value: r.keep_within, placeholder: "30d" },
    { name: "retries", type: "number", label: t("plan.retries"), value: p.retries },
    { name: "retry_delay", type: "number", label: t("plan.retry_delay"), value: p.retry_delay },
    { name: "replicas", type: "list", label: t("plan.replicas"), value: p.replicas, help: t("help.replicas", { ids: STATE.config.repos.map((x) => `${x.id} (${x.name})`).join(", ") }) },
    { name: "before", type: "select", label: t("plan.hook_before"), options: hooks, value: p.hooks.before },
    { name: "after", type: "select", label: t("plan.hook_after"), options: hooks, value: p.hooks.after },
    { name: "failure", type: "select", label: t("plan.hook_failure"), options: hooks, value: p.hooks.failure },
    { name: "healthcheck_url", type: "password", label: t("plan.healthcheck_url"), placeholder: p.healthcheck_set ? t("secret.saved") : "", help: t("help.secret_keep") },
  ], async (v) => {
    const body = {
      name: v.name, repo: v.repo, paths: v.paths, excludes: v.excludes, iexcludes: v.iexcludes, tags: v.tags,
      exclude_larger_than: v.exclude_larger_than, exclude_caches: v.exclude_caches, one_file_system: v.one_file_system,
      schedule: v.schedule, enabled: v.enabled, run_missed: v.run_missed, forget: v.forget, retries: v.retries, retry_delay: v.retry_delay,
      replicas: v.replicas, hooks: { before: v.before, after: v.after, failure: v.failure },
      retention: { keep_last: v.keep_last, keep_hourly: v.keep_hourly, keep_daily: v.keep_daily, keep_weekly: v.keep_weekly, keep_monthly: v.keep_monthly, keep_yearly: v.keep_yearly, keep_within: v.keep_within },
    };
    if (v.healthcheck_url) body.healthcheck_url = v.healthcheck_url;
    const answer = await api(plan ? "PUT" : "POST", plan ? `/api/v1/plans/${plan.id}` : "/api/v1/plans", body);
    if (!answer.ok) return errorText(answer.data);
    closeDialog();
    await refresh();
    return "";
  });
  cronPreview(f.inputs.schedule.input);
  openDialog(plan ? t("plan.edit") : t("plan.add"), f.node);
}

// Show the next runs of a cron field as it is typed (server time).
function cronPreview(input) {
  const out = el("small", { class: "cron-preview muted" });
  input.after(out);
  let pending = 0;
  const update = async () => {
    if (!input.value.trim()) {
      out.textContent = t("plan.manual");
      return;
    }
    const answer = await api("GET", `/api/v1/cron?expr=${encodeURIComponent(input.value)}`);
    out.textContent = answer.ok
      ? t("plan.next_runs", { runs: answer.data.runs.slice(0, 3).map(when).join(" · ") })
      : t(`error.${answer.data.error}`, answer.data.params || {});
  };
  input.addEventListener("input", () => {
    clearTimeout(pending);
    pending = setTimeout(update, 400);
  });
  update();
}

async function remove(path, name) {
  if (!confirm(t("confirm.delete", { name }))) return;
  const answer = await api("DELETE", path);
  if (!answer.ok) toast(errorText(answer.data), "error");
  await refresh();
}

// ---------------------------
//   Repositories
// ---------------------------

function renderRepos(view) {
  const card = el("section", { class: "card" }, el("div", { class: "card-head" }, el("h2", { text: t("tab.repos") }), button(t("action.add"), () => editRepo(null), "", "backup")));
  card.append(el("p", { class: "muted small", text: t("help.dots") }));
  const table = el("table", { class: "list" }, el("tr", {}, ["", "repo.name", "repo.url", "repo.key", ""].map((k) => el("th", { text: k ? t(k) : "" }))));
  for (const repo of STATE.config.repos) {
    table.append(el("tr", {},
      el("td", {}, dot(repo.tested)),
      el("td", { text: repo.name }),
      el("td", { class: "small", text: repo.url }),
      el("td", { text: repo.own_key ? t("repo.own_key") : t("repo.global_key") }),
      el("td", {},
        button(t("action.test"), async () => {
          const answer = await api("POST", `/api/v1/repos/${repo.id}/test`);
          if (!answer.ok) toast(errorText(answer.data), "error");
          await refresh();
        }, "secondary"),
        button(t("action.snapshots"), () => { STATE.snapshotsRepo = repo.id; switchTab("snapshots"); }, "link"),
        ["stats", "check", "prune", "unlock"].map((op) => button(t(`action.${op}`), () => submit("POST", `/api/v1/repos/${repo.id}/${op}`), "link")),
        button(t("action.key"), () => repoKeyDialog(repo), "link"),
        button(t("action.edit"), () => editRepo(repo), "link"),
        button(t("action.delete"), () => remove(`/api/v1/repos/${repo.id}`, repo.name), "link danger"),
      )));
  }
  card.append(el("div", { class: "table-scroll" }, table));
  view.append(card);
}

// The editor of a repository's backend variables: saved ones are kept unless changed or removed.
function envEditor(repo) {
  const box = el("div", { class: "field wide" }, el("span", { text: t("repo.env") }), el("small", { class: "muted", text: t("help.env", { names: STATE.config.backend_env.join(", ") }) }));
  const rows = el("div", { class: "env-rows" });
  const addRow = (name = "", saved = false) => {
    const nameInput = el("input", { type: "text", value: name, placeholder: "AWS_ACCESS_KEY_ID", spellcheck: "false", list: "backend-env" });
    const valueInput = el("input", { type: "password", autocomplete: "new-password", placeholder: saved ? t("secret.saved") : "" });
    const row = el("div", { class: "env-row" }, nameInput, valueInput);
    row.append(button(t("action.remove"), () => { row.dataset.removed = "1"; row.hidden = true; }, "link"));
    row.read = () => ({ name: nameInput.value.trim(), value: valueInput.value, saved, removed: row.dataset.removed === "1" });
    rows.append(row);
  };
  for (const name of (repo && repo.env_names) || []) addRow(name, ((repo && repo.env_set) || []).includes(name));
  box.append(rows, el("datalist", { id: "backend-env" }, STATE.config.backend_env.map((n) => el("option", { value: n }))), button(t("action.add_variable"), () => addRow(), "link"));
  box.read = () => {
    const names = [];
    const env = {};
    for (const row of rows.children) {
      const { name, value, saved, removed } = row.read();
      if (!name || removed) continue;
      names.push(name);
      env[name] = value ? value : saved ? null : "";
    }
    return { env_names: names, env };
  };
  return box;
}

function editRepo(repo) {
  const r = repo || { name: "", url: "", own_key: false, compression: "auto", prune_schedule: "", check_schedule: "", check_subset: "", limit_upload: 0, limit_download: 0 };
  const fields = [
    { name: "name", label: t("repo.name"), value: r.name },
    { name: "url", label: t("repo.url"), value: r.url, wide: true, help: t("help.repo_url", { roots: STATE.config.roots.repo.join(", ") || "—", remotes: STATE.config.remotes.map((x) => `rclone:${x.name}:path`).join(", ") || "—" }) },
    { name: "compression", type: "select", label: t("repo.compression"), options: [["auto", "auto"], ["off", "off"], ["max", "max"]], value: r.compression },
    { name: "prune_schedule", label: t("repo.prune_schedule"), value: r.prune_schedule, help: t("help.cron") },
    { name: "check_schedule", label: t("repo.check_schedule"), value: r.check_schedule },
    { name: "check_subset", label: t("repo.check_subset"), value: r.check_subset, placeholder: "5%" },
    { name: "limit_upload", type: "number", label: t("repo.limit_upload"), value: r.limit_upload },
    { name: "limit_download", type: "number", label: t("repo.limit_download"), value: r.limit_download },
  ];
  if (!repo) {
    fields.push({ name: "own_key", type: "checkbox", label: t("repo.use_own_key"), value: false, help: t("help.own_key") });
    fields.push({ name: "password", type: "password", label: t("repo.password") });
    fields.push({ name: "init", type: "checkbox", label: t("repo.init"), value: true, help: t("help.init") });
  }
  const env = envEditor(repo);
  const f = form(fields, async (v) => {
    const body = { name: v.name, url: v.url, compression: v.compression, prune_schedule: v.prune_schedule, check_schedule: v.check_schedule, check_subset: v.check_subset, limit_upload: v.limit_upload, limit_download: v.limit_download, own_key: repo ? repo.own_key : v.own_key, ...env.read() };
    if (!repo && v.own_key) body.password = v.password;
    if (!repo) body.init = v.init;
    const answer = await api(repo ? "PUT" : "POST", repo ? `/api/v1/repos/${repo.id}` : "/api/v1/repos", body);
    if (!answer.ok) return errorText(answer.data);
    closeDialog();
    const tested = answer.data.tested || {};
    if (tested.state === "failed") toast(t("message.repo_saved_test_failed", { error: t(`error.${tested.code}`) }), "warning");
    else toast(t("message.repo_saved_tested"));
    await refresh();
    return "";
  });
  f.node.insertBefore(env, f.error);
  cronPreview(f.inputs.prune_schedule.input);
  cronPreview(f.inputs.check_schedule.input);
  openDialog(repo ? t("repo.edit") : t("repo.add"), f.node);
}

// The password (and one-time code) the key endpoints need, as headers.
function reauthFields() {
  return [
    { name: "reauth_password", type: "password", label: t("security.current_password") },
    { name: "reauth_code", label: t("security.code"), help: t("help.code_if_2fa") },
  ];
}

function reauthHeaders(v) {
  return { "X-Reauth-Password": v.reauth_password, "X-Reauth-Code": v.reauth_code };
}

// Show a key once, with a warning to keep it.
function showKey(key) {
  const out = el("input", { type: "text", readonly: true, class: "key-shown", value: key, spellcheck: "false" });
  openDialog(t("key.shown_title"), el("div", {}, el("p", { class: "warning", text: t("key.keep_it") }), out, el("div", { class: "actions" }, button(t("action.copy"), () => navigator.clipboard && navigator.clipboard.writeText(key)), button(t("action.close"), closeDialog, "secondary"))));
}

function repoKeyDialog(repo) {
  const f = form([
    { name: "use_global", type: "checkbox", label: t("key.use_global"), value: !repo.own_key },
    { name: "new", type: "password", label: t("key.new_own"), help: t("help.key_new") },
    ...reauthFields(),
  ], async (v) => {
    const body = { use_global: v.use_global };
    if (!v.use_global && v.new) body.new = v.new;
    const answer = await api("POST", `/api/v1/repos/${repo.id}/key`, body, reauthHeaders(v));
    if (!answer.ok) return errorText(answer.data);
    const result = answer.data.repos[0];
    if (!result.ok) return t("key.repo_failed", { error: t(`error.${result.code}`) });
    await refresh();
    if (answer.data.key) showKey(answer.data.key);
    else closeDialog();
    return "";
  }, t("action.change_key"));
  const reveal = button(t("action.reveal_key"), async () => {
    const v = f.read();
    const answer = await api("POST", "/api/v1/key/reveal", { repo: repo.id }, reauthHeaders(v));
    if (!answer.ok) f.error.textContent = errorText(answer.data);
    else showKey(answer.data.key);
  }, "secondary");
  f.node.querySelector(".actions").append(reveal);
  openDialog(t("key.repo_title", { name: repo.name }), el("div", {}, el("p", { class: "muted small", text: t("help.key_repo") }), f.node));
}

// ---------------------------
//   Remotes (rclone)
// ---------------------------

function renderRemotes(view) {
  const card = el("section", { class: "card" }, el("div", { class: "card-head" }, el("h2", { text: t("tab.remotes") }), button(t("action.add"), () => editRemote(null), "", "upload")));
  card.append(el("p", { class: "muted small", text: t("help.remotes") }));
  const table = el("table", { class: "list" }, el("tr", {}, ["", "remote.name", "remote.type", ""].map((k) => el("th", { text: k ? t(k) : "" }))));
  for (const remote of STATE.config.remotes) {
    table.append(el("tr", {},
      el("td", {}, dot(remote.tested)),
      el("td", { text: remote.name }),
      el("td", { text: remote.type }),
      el("td", {},
        button(t("action.test"), async () => {
          const answer = await api("POST", `/api/v1/remotes/${remote.id}/test`);
          if (!answer.ok) toast(errorText(answer.data), "error");
          await refresh();
        }, "secondary"),
        button(t("action.edit"), () => editRemote(remote), "link"),
        button(t("action.delete"), () => remove(`/api/v1/remotes/${remote.id}`, remote.name), "link danger"),
      )));
  }
  card.append(el("div", { class: "table-scroll" }, table));
  view.append(card);
}

function editRemote(remote) {
  const types = STATE.config.rclone_types;
  const body = el("div");
  const typeSelect = el("select", {}, Object.keys(types).map((k) => el("option", { value: k, selected: remote && remote.type === k }, k)));
  if (remote) typeSelect.disabled = true;
  const build = () => {
    const kind = typeSelect.value;
    const spec = types[kind];
    const fields = [{ name: "name", label: t("remote.name"), value: remote ? remote.name : "", help: t("help.remote_name") }];
    for (const option of spec.options) fields.push({ name: `o_${option}`, label: option, value: remote ? remote.options[option] || "" : "" });
    for (const secret of spec.secrets) {
      const saved = remote && (remote.secret_set || []).includes(secret);
      fields.push({ name: `s_${secret}`, type: "password", label: `${secret} (${t("remote.secret")})`, placeholder: saved ? t("secret.saved") : "" });
    }
    const f = form(fields, async (v) => {
      const doc = { name: v.name, type: kind, options: {}, secrets: {} };
      for (const option of spec.options) if (v[`o_${option}`]) doc.options[option] = v[`o_${option}`];
      for (const secret of spec.secrets) {
        const saved = remote && (remote.secret_set || []).includes(secret);
        if (v[`s_${secret}`]) doc.secrets[secret] = v[`s_${secret}`];
        else if (saved) doc.secrets[secret] = null;
      }
      const answer = await api(remote ? "PUT" : "POST", remote ? `/api/v1/remotes/${remote.id}` : "/api/v1/remotes", doc);
      if (!answer.ok) return errorText(answer.data);
      closeDialog();
      const tested = answer.data.tested || {};
      if (tested.state === "failed") toast(t("message.remote_saved_test_failed", { error: t(`error.${tested.code}`) }), "warning");
      else toast(t("message.remote_saved_tested"));
      await refresh();
      return "";
    });
    clear(body).append(f.node);
  };
  typeSelect.addEventListener("change", build);
  build();
  openDialog(remote ? t("remote.edit") : t("remote.add"), el("div", {}, el("label", { class: "field" }, el("span", { text: t("remote.type") }), typeSelect), body));
}

// ---------------------------
//   Snapshots
// ---------------------------

async function renderSnapshots(view) {
  const repos = STATE.config.repos;
  if (!repos.length) {
    view.append(el("p", { class: "muted", text: t("help.repo_first") }));
    return;
  }
  if (!repos.some((r) => r.id === STATE.snapshotsRepo)) STATE.snapshotsRepo = repos[0].id;
  const picker = el("select", { onchange: (e) => { STATE.snapshotsRepo = e.target.value; render(); } }, repos.map((r) => el("option", { value: r.id, selected: r.id === STATE.snapshotsRepo }, r.name)));
  const card = el("section", { class: "card" }, el("div", { class: "card-head" }, el("h2", { text: t("tab.snapshots") }), picker));
  const body = el("div", {}, el("p", { class: "muted", text: t("message.loading") }));
  card.append(body);
  view.append(card);
  const answer = await api("GET", `/api/v1/repos/${STATE.snapshotsRepo}/snapshots`);
  clear(body);
  if (!answer.ok) {
    body.append(el("p", { class: "error", text: errorText(answer.data) }));
    return;
  }
  const chosen = new Set();
  const table = el("table", { class: "list" }, el("tr", {}, ["", "snapshot.time", "snapshot.id", "snapshot.plan", "snapshot.host", "snapshot.paths", ""].map((k) => el("th", { text: k ? t(k) : "" }))));
  for (const snap of answer.data) {
    const box = el("input", { type: "checkbox", onchange: (e) => (e.target.checked ? chosen.add(snap.id) : chosen.delete(snap.id)) });
    table.append(el("tr", {},
      el("td", {}, STATE.status && STATE.status.protect ? null : box),
      el("td", { text: new Date(snap.time).toLocaleString(I18N.locale) }),
      el("td", { class: "mono", text: snap.short_id }),
      el("td", { text: snap.plan ? planName(snap.plan) : "—" }),
      el("td", { text: snap.host }),
      el("td", { class: "small", text: (snap.paths || []).join(", ") }),
      el("td", {}, button(t("action.browse"), () => browseSnapshot(snap, "/"), "secondary")),
    ));
  }
  body.append(answer.data.length ? el("div", { class: "table-scroll" }, table) : el("p", { class: "muted", text: t("snapshot.none") }));
  if (answer.data.length && !(STATE.status && STATE.status.protect)) {
    body.append(el("div", { class: "actions" }, button(t("action.forget_chosen"), async () => {
      if (!chosen.size || !confirm(t("confirm.forget", { count: chosen.size }))) return;
      await submit("POST", `/api/v1/repos/${STATE.snapshotsRepo}/snapshots/forget`, { snapshots: [...chosen] });
    }, "danger")));
  }
}

// One folder of a snapshot: open folders, download files or folders, restore what is chosen.
async function browseSnapshot(snap, path) {
  const repo = STATE.snapshotsRepo;
  const answer = await api("GET", `/api/v1/repos/${repo}/ls?snapshot=${encodeURIComponent(snap.id)}&path=${encodeURIComponent(path)}`);
  if (!answer.ok) {
    toast(errorText(answer.data), "error");
    return;
  }
  const chosen = new Set();
  const parent = path === "/" ? null : path.replace(/\/[^/]+\/?$/, "") || "/";
  const table = el("table", { class: "list" });
  if (parent) table.append(el("tr", {}, el("td", {}), el("td", {}, button("..", () => browseSnapshot(snap, parent), "link")), el("td"), el("td"), el("td")));
  for (const entry of answer.data.entries) {
    const box = el("input", { type: "checkbox", onchange: (e) => (e.target.checked ? chosen.add(entry.path) : chosen.delete(entry.path)) });
    const name = entry.type === "dir" ? button(`${entry.name}/`, () => browseSnapshot(snap, entry.path), "link") : entry.name;
    const link = (archive) => {
      const query = `snapshot=${encodeURIComponent(snap.id)}&path=${encodeURIComponent(entry.path)}${archive ? `&archive=${archive}` : ""}`;
      return el("a", { href: `/api/v1/repos/${repo}/download?${query}`, download: "" }, archive || t("action.download"));
    };
    table.append(el("tr", {}, el("td", {}, box), el("td", {}, name), el("td", { text: entry.type === "dir" ? "" : bytes(entry.size) }), el("td", { class: "small", text: entry.mtime ? new Date(entry.mtime).toLocaleString(I18N.locale) : "" }),
      el("td", {}, entry.type === "dir" ? [link("zip"), " ", link("tar")] : link(""))));
  }
  const roots = STATE.config.roots.restore;
  const restore = form([
    { name: "root", type: "select", label: t("restore.root"), options: roots.map((r) => [r, r]) },
    { name: "name", label: t("restore.name"), value: `restore-${snap.short_id}`, help: t("help.restore") },
  ], async (v) => {
    const paths = chosen.size ? [...chosen] : [path];
    const result = await submit("POST", `/api/v1/repos/${repo}/restore`, { snapshot: snap.id, paths, root: v.root, name: v.name });
    if (result.ok) closeDialog();
    return result.ok ? "" : errorText(result.data);
  }, t("action.restore"));
  const content = el("div", {}, el("p", { class: "mono small", text: path }), el("div", { class: "table-scroll" }, table));
  if (answer.data.truncated) content.append(el("p", { class: "warning small", text: t("snapshot.truncated") }));
  content.append(el("h3", { text: t("restore.title") }), roots.length ? restore.node : el("p", { class: "muted", text: t("check.roots_unset", { name: "RESTORE_ROOTS" }) }));
  openDialog(`${t("tab.snapshots")} ${snap.short_id}`, content);
}

// ---------------------------
//   Operations
// ---------------------------

async function renderOperations(view) {
  const card = el("section", { class: "card" }, el("div", { class: "card-head" }, el("h2", { text: t("tab.operations") })));
  view.append(card);
  const answer = await api("GET", "/api/v1/operations?limit=200");
  if (!answer.ok) {
    card.append(el("p", { class: "error", text: errorText(answer.data) }));
    return;
  }
  const table = el("table", { class: "list" }, el("tr", {}, ["operation.kind", "operation.target", "operation.status", "operation.started", "operation.duration", ""].map((k) => el("th", { text: k ? t(k) : "" }))));
  for (const op of answer.data) {
    table.append(el("tr", { class: op.status === "failed" ? "failed" : "" },
      el("td", { text: t(`kind.${op.kind}`) }),
      el("td", { text: op.plan ? planName(op.plan) : repoName(op.repo) }),
      el("td", {}, statusBadge(op.status), op.error_code ? el("div", { class: "small muted", text: t(`error.${op.error_code}`) }) : null),
      el("td", { text: when(op.started || op.queued) }),
      el("td", { text: op.started && op.ended ? duration(op.ended - op.started) : "—" }),
      el("td", {}, button(t("action.details"), () => showOperation(op.id), "link")),
    ));
  }
  card.append(answer.data.length ? el("div", { class: "table-scroll" }, table) : el("p", { class: "muted", text: t("operation.none") }));
}

async function showOperation(id) {
  const answer = await api("GET", `/api/v1/operations/${id}`);
  if (!answer.ok) {
    toast(errorText(answer.data), "error");
    return;
  }
  const op = answer.data;
  const summary = el("table", { class: "list attrs" });
  for (const [key, value] of Object.entries(op.summary || {})) {
    const shown = /bytes|size|data_added/.test(key) && typeof value === "number" ? bytes(value) : typeof value === "object" ? JSON.stringify(value) : value;
    summary.append(el("tr", {}, el("th", { text: key }), el("td", { text: shown })));
  }
  openDialog(`${t(`kind.${op.kind}`)} #${op.id}`, el("div", {},
    el("p", {}, statusBadge(op.status), " ", op.error ? op.error : ""),
    summary,
    el("pre", { class: "log", text: (op.log || []).join("\n") }),
  ));
}

// ---------------------------
//   Logs
// ---------------------------

async function renderLogs(view) {
  const pre = el("pre", { class: "log", id: "log-view" });
  view.append(el("section", { class: "card" }, el("div", { class: "card-head" }, el("h2", { text: t("tab.logs") })), pre));
  await pollLogs();
}

async function pollLogs() {
  const answer = await api("GET", `/api/v1/logs?since=${STATE.logSeq}`);
  if (!answer.ok) return;
  for (const line of answer.data) {
    STATE.logs.push(`${new Date(line.time * 1000).toLocaleTimeString(I18N.locale)} [${line.source}] ${line.text}`);
    STATE.logSeq = Math.max(STATE.logSeq, line.seq);
  }
  STATE.logs = STATE.logs.slice(-2000);
  const pre = document.getElementById("log-view");
  if (pre) {
    const atEnd = pre.scrollTop + pre.clientHeight >= pre.scrollHeight - 20;
    pre.textContent = STATE.logs.join("\n");
    if (atEnd) pre.scrollTop = pre.scrollHeight;
  }
}

// ---------------------------
//   Settings
// ---------------------------

function renderSettings(view) {
  const s = STATE.config.settings;
  const languages = LANGUAGES.map((code) => [code, LANGUAGE_NAMES[code]]);
  const f = form([
    { name: "max_concurrent", type: "number", label: t("settings.max_concurrent"), value: s.max_concurrent },
    { name: "notify_format", type: "select", label: t("settings.notify_format"), options: ["ntfy", "gotify", "json", "discord", "slack"].map((x) => [x, x]), value: s.notify_format },
    { name: "notify_url", type: "password", label: t("settings.notify_url"), placeholder: s.notify_set ? t("secret.saved") : "", help: t("help.secret_keep") },
    { name: "notify_on", type: "select", label: t("settings.notify_on"), options: ["failure", "always", "never"].map((x) => [x, t(`settings.notify_on_${x}`)]), value: s.notify_on },
    { name: "notify_language", type: "select", label: t("settings.notify_language"), options: languages, value: s.notify_language },
  ], async (v) => {
    const body = { max_concurrent: v.max_concurrent, notify_format: v.notify_format, notify_on: v.notify_on, notify_language: v.notify_language };
    if (v.notify_url) body.notify_url = v.notify_url;
    const answer = await api("PUT", "/api/v1/settings", body);
    if (!answer.ok) return errorText(answer.data);
    toast(t("message.saved"));
    await refresh();
    return "";
  });
  f.node.querySelector(".actions").append(button(t("action.notify_test"), async () => {
    const answer = await api("POST", "/api/v1/notify/test");
    toast(answer.ok ? t("message.notify_sent") : errorText(answer.data), answer.ok ? "info" : "error");
  }, "secondary"));
  const roots = STATE.config.roots;
  const info = el("table", { class: "list attrs" },
    el("tr", {}, el("th", { text: "BACKUP_ROOTS" }), el("td", { text: roots.backup.join(", ") || "—" })),
    el("tr", {}, el("th", { text: "RESTORE_ROOTS" }), el("td", { text: roots.restore.join(", ") || "—" })),
    el("tr", {}, el("th", { text: "REPO_ROOTS" }), el("td", { text: roots.repo.join(", ") || "—" })),
    el("tr", {}, el("th", { text: t("settings.host") }), el("td", { text: STATE.config.host })),
    el("tr", {}, el("th", { text: "PROTECT_SNAPSHOTS" }), el("td", { text: STATE.config.protect ? t("value.on") : t("value.off") })),
  );
  view.append(el("div", { class: "grid" },
    el("section", { class: "card" }, el("div", { class: "card-head" }, el("h2", { text: t("tab.settings") })), f.node),
    el("section", { class: "card" }, el("div", { class: "card-head" }, el("h2", { text: t("settings.environment") })), info, el("p", { class: "muted small", text: t("help.environment") })),
  ));
}

// ---------------------------
//   Security
// ---------------------------

async function renderSecurity(view) {
  const auth = (await api("GET", "/api/v1/auth")).data;
  const global = form([
    { name: "new", type: "password", label: t("key.new_global"), help: t("help.key_new") },
    ...reauthFields(),
  ], async (v) => {
    const body = v.new ? { new: v.new } : {};
    const answer = await api("POST", "/api/v1/key", body, reauthHeaders(v));
    if (!answer.ok) return errorText(answer.data);
    const failed = answer.data.repos.filter((r) => !r.ok);
    if (failed.length) toast(t("key.some_kept", { names: failed.map((r) => repoName(r.repo)).join(", ") }), "warning");
    await refresh();
    if (answer.data.key) showKey(answer.data.key);
    return "";
  }, t("action.change_key"));
  global.node.querySelector(".actions").append(button(t("action.reveal_key"), async () => {
    const answer = await api("POST", "/api/v1/key/reveal", {}, reauthHeaders(global.read()));
    if (!answer.ok) global.error.textContent = errorText(answer.data);
    else showKey(answer.data.key);
  }, "secondary"));
  const keyCard = el("section", { class: "card" }, el("div", { class: "card-head" }, el("h2", { text: t("key.global_title") })),
    el("p", { class: "muted small", text: STATE.config.settings.global_key_set ? t("help.key_global") : t("help.global_key_first") }), global.node);

  const credentials = form([
    { name: "username", label: t("security.username"), value: auth.username },
    { name: "password", type: "password", label: t("security.new_password") },
    { name: "current", type: "password", label: t("security.current_password") },
  ], async (v) => {
    const answer = await api("PUT", "/api/v1/auth", v);
    if (!answer.ok) return errorText(answer.data);
    toast(t("message.saved"));
    return "";
  });
  const credCard = el("section", { class: "card" }, el("div", { class: "card-head" }, el("h2", { text: t("security.credentials") })));
  credCard.append(auth.source === "environment" ? el("p", { class: "muted", text: t("security.from_env") }) : credentials.node);

  const totpCard = el("section", { class: "card" }, el("div", { class: "card-head" }, el("h2", { text: t("security.totp") })));
  const confirmForm = (on) => form([
    { name: "current", type: "password", label: t("security.current_password") },
    { name: "code", label: t("security.code") },
  ], async (v) => {
    const answer = await api("POST", on ? "/api/v1/auth/totp/confirm" : "/api/v1/auth/totp/disable", v);
    if (!answer.ok) return errorText(answer.data);
    if (answer.data.recovery) openDialog(t("security.recovery"), el("div", {}, el("p", { class: "warning", text: t("security.recovery_help") }), el("pre", { class: "log", text: answer.data.recovery.join("\n") })));
    render();
    return "";
  }, on ? t("action.totp_on") : t("action.totp_off"));
  if (auth.totp) {
    totpCard.append(el("p", { class: "ok", text: t("security.totp_on") }), confirmForm(false).node);
  } else {
    totpCard.append(el("p", { class: "muted", text: t("security.totp_off") }), button(t("action.totp_begin"), async () => {
      const answer = await api("POST", "/api/v1/auth/totp", {});
      if (!answer.ok) {
        toast(errorText(answer.data), "error");
        return;
      }
      openDialog(t("security.totp"), el("div", {},
        el("p", { text: t("security.totp_scan") }),
        el("input", { type: "text", readonly: true, value: answer.data.secret, class: "key-shown" }),
        el("p", { class: "small muted", text: answer.data.uri }),
        confirmForm(true).node,
      ));
    }));
  }
  view.append(el("div", { class: "grid" }, keyCard, credCard, totpCard));
}

// ---------------------------
//   Tabs and loop
// ---------------------------

const RENDERERS = { overview: renderOverview, plans: renderPlans, repos: renderRepos, remotes: renderRemotes, snapshots: renderSnapshots, operations: renderOperations, logs: renderLogs, settings: renderSettings, security: renderSecurity };

function buildTabs() {
  const nav = clear(document.getElementById("tabs"));
  for (const name of TABS) {
    const tab = el("button", { type: "button", role: "tab", "aria-selected": String(name === STATE.tab), onclick: () => switchTab(name) }, t(`tab.${name}`));
    tab.prepend(icon(TAB_ICONS[name]));
    nav.append(tab);
  }
}

function switchTab(name) {
  STATE.tab = name;
  history.replaceState(null, "", `#${name}`);
  buildTabs();
  render();
}

async function render() {
  const view = clear(document.getElementById("view"));
  if (!STATE.config) return;
  await RENDERERS[STATE.tab](view);
}

async function refresh() {
  await Promise.all([loadConfig(), loadStatus()]);
  if (!document.getElementById("dialog").open) await render();
}

// Poll the status (and the logs on their tab); the overview follows the operations live.
async function tick() {
  await loadStatus();
  if (STATE.tab === "logs") await pollLogs();
  if (STATE.tab === "overview" && !document.getElementById("dialog").open) await render();
}

document.addEventListener("DOMContentLoaded", async () => {
  await loadI18n();
  applyIcons(document);
  const wanted = location.hash.slice(1);
  if (TABS.includes(wanted)) STATE.tab = wanted;
  document.getElementById("dialog-close").addEventListener("click", closeDialog);
  document.getElementById("logout").addEventListener("click", async () => {
    await api("POST", "/api/v1/logout");
    location.href = "/login";
  });
  buildTabs();
  await refresh();
  STATE.timer = setInterval(tick, POLL_MS);
});
