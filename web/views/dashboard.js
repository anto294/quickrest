"use strict";

// The dashboard: what needs attention first (checks, the key, the recovery kit), then the
// status of everything at a glance, what runs now, a square a day for each plan, what runs
// in the next 24 hours, each storage and how fast it grows, the plans and the latest events.

// ---------------------------
//   Attention
// ---------------------------

// The banners of what needs doing, for the dashboard.
function attentionBanners() {
  const list = [];
  const status = STATE.status || {};
  if (status.broken) list.push(banner("error", t("check.broken")));
  // A quiet check is one to know, not to act on at every visit: it stays in Settings, System.
  for (const check of status.checks || []) if (!check.quiet) list.push(banner("warning", t(`check.${check.code}`, check.params || {})));
  for (const problem of STATE.config.load_problems || []) list.push(banner("warning", problemText(problem)));
  for (const repo of STATE.config.repos || []) if (keyMissing(repo)) list.push(missingKeyBanner(repo));
  const file = declared();
  if (file && ["refused", "failed", "missing"].includes(file.state)) {
    list.push(banner("error", t(`declared.dashboard_${file.state}`, { file: file.file }), button(t("action.open_settings"), () => go("settings/backup"), "secondary")));
  }
  // Silence is no good news while they do not get through.
  const lost = status.undelivered;
  if (lost) list.push(banner("warning", t("notify.undelivered", { time: when(lost.since), error: lost.text }), can("admin") ? button(t("action.open_settings"), () => go("settings/notifications"), "secondary") : null));
  const update = updateBanner();
  if (update) list.push(update);
  // The plans out of their recovery point objective, with the report.
  for (const plan of STATE.config.plans || []) {
    if (plan.enabled && boardPlan(plan.id).rpo_met === false) {
      list.push(banner("warning", t("dashboard.rpo_missed", { name: plan.name, rpo: rpoText(plan.rpo_hours) }), button(t("action.open_report"), () => go("report"), "secondary")));
    }
  }
  if (!can("admin")) return list;
  if (!STATE.config.settings.global_key_set) {
    list.push(banner("info", t("help.global_key_first"), button(t("action.open_settings"), () => go("settings/keys"), "secondary")));
  } else if (status.recovery_kit && status.recovery_kit.state !== "saved" && STATE.config.repos.length) {
    const text = status.recovery_kit.state === "outdated" ? t("kit.outdated") : t("kit.unsaved");
    list.push(banner("warning", text, button(t("action.save_kit"), () => showRecoveryKit(), "", "shield")));
  }
  return list;
}

// ---------------------------
//   Running operations
// ---------------------------

// One queued or running operation, with its phase, progress and a cancel button.
function operationRow(op) {
  const progress = op.progress || {};
  const target = op.plan ? planName(op.plan) : repoName(op.repo);
  const row = el("div", { class: "op" },
    el("div", { class: "op-head" },
      el("strong", {}, t(`kind.${op.kind}`), " · ", target),
      statusBadge(op.status),
      progress.phase ? el("span", { class: "muted small", text: t(`phase.${progress.phase}`) }) : null,
      // Together, also where they go on a line of their own.
      el("span", { class: "op-actions" },
        button(t("action.details"), () => showOperation(op.id), "link"),
        // Who is no operator may give up a file being prepared, and stop a restore that they asked for.
        !can("run") && !op.yours && !(op.kind === "archive" && can("restore")) ? null : iconButton("close", t("action.cancel"), async () => {
          const text = [t("operation.cancel_text", { kind: t(`kind.${op.kind}`), target }), ...(op.kind === "restore" ? [t("operation.cancel_restore")] : [])].join(" ");
          if (!(await confirmDialog(t("operation.cancel_title"), text, t("action.cancel_operation"), true))) return;
          const answer = can("run") || op.yours ? await api("POST", `/api/v1/operations/${op.id}/cancel`) : await api("DELETE", archiveAddress(op.repo, String(op.id)));
          if (!answer.ok) toast(errorText(answer.data), "error");
          await loadStatus();
        }, "ghost"))));
  // Which one, of several that are prepared.
  if (op.kind === "archive" && (op.summary || {}).path) row.append(el("p", { class: "muted small mono break", text: op.summary.path }));
  const fraction = typeof progress.percent_done === "number" ? progress.percent_done : null;
  if (fraction !== null) {
    row.append(el("div", { class: "progress" }, el("i", { style: null })));
    row.querySelector(".progress i").style.width = `${Math.round(fraction * 100)}%`;
  } else if (op.status === "running" && !progress.disk_out && !progress.share_out) {
    // Running with no share known yet: a bar that sweeps.
    row.append(el("div", { class: "progress unknown", "aria-hidden": "true" }, el("i")));
  }
  const details = [];
  if (fraction !== null) details.push(percent(fraction));
  if (typeof progress.bytes_done === "number") {
    const total = progress.total_bytes || progress.estimate_bytes;
    details.push(total ? `${bytes(progress.bytes_done)} / ${bytes(total)}${progress.total_bytes ? "" : " ≈"}` : bytes(progress.bytes_done));
  }
  // How large a zip will be is not known: what goes in it is.
  if (progress.from_bytes) details.push(t("operation.from_bytes", { size: bytes(progress.from_bytes) }));
  // Files done of the total: the scan's count, or the last backup's while the scan goes on.
  const filesDone = progress.files_done ?? progress.files_restored;
  if (typeof filesDone === "number") {
    const total = progress.total_files || progress.estimate_files;
    details.push(total
      ? t("operation.files_of", { done: number(filesDone), total: number(total) }) + (progress.total_files ? "" : " ≈")
      : t("operation.files_done", { count: filesDone, done: number(filesDone) }));
  }
  // What restic counts instead: the packs of the repository, its snapshots.
  const count = progress.count || {};
  if (count.total && typeof progress.bytes_done !== "number" && I18N.strings[`counted.${count.what}`]) details.push(t(`counted.${count.what}`, { done: number(count.done), total: number(count.total) }));
  if (typeof progress.bytes_per_second === "number") details.push(t("operation.speed", { size: bytes(progress.bytes_per_second) }));
  if (progress.seconds_remaining) details.push(t("operation.remaining", { time: duration(progress.seconds_remaining) }));
  // Of the step alone, with others to come: each snapshot of a copy, each part of a prune.
  if (progress.step_seconds_remaining) details.push(t(count.what === "packs_copied" ? "operation.remaining_snapshot" : "operation.remaining_step", { time: duration(progress.step_seconds_remaining) }));
  if (progress.starts_at) details.push(t("operation.starts_at", { time: when(progress.starts_at) }));
  if (progress.retry_at) details.push(t("operation.retry_at", { time: when(progress.retry_at) }));
  // A line ends between two of them, never between a number and its unit.
  if (details.length) row.append(el("p", { class: "muted small", text: details.map((one) => one.replaceAll(" ", "\u00a0")).join(" · ") }));
  if (progress.current) row.append(el("p", { class: "muted small mono ellipsis", text: progress.current }));
  // Its disk was pulled out in the middle, or the server of a share went off.
  if (progress.disk_out) row.append(el("p", { class: "small warn-text", text: t("operation.disk_out", { name: progress.disk_out.storage, time: when(progress.disk_out.until) }) }));
  if (progress.share_out) row.append(el("p", { class: "small warn-text", text: t("operation.share_out", { folder: progress.share_out.folder, time: when(progress.share_out.until) }) }));
  return row;
}

// A card of the queued and running operations that redraws itself on each status. With
// a filter it shows only the operations that pass it, and hides itself when there is none.
function runningCard(filter) {
  const body = el("div", { class: "ops" });
  const node = card(t("dashboard.running"), null, body);
  node.dataset.live = "1";
  node.refresh = () => {
    const ops = ((STATE.status && STATE.status.operations) || []).filter(filter || (() => true));
    node.hidden = Boolean(filter) && !ops.length;
    clear(body).append(...(ops.length ? ops.map(operationRow) : [el("p", { class: "muted", text: t("dashboard.nothing_running") })]));
  };
  node.refresh();
  return node;
}

// ---------------------------
//   Operation details
// ---------------------------

// The fields of a summary not shown: they say how it ran, not what it did.
const SUMMARY_HIDDEN = ["message_type", "dry_run", "phase", "percent_done", "current", "lacks", "cuts", "stopped", "ready", "notify"];

// A field of an operation's summary in words: its name and its value, read for a person (a
// size, a duration, a time, the copies made).
function summaryPair(key, value) {
  const named = I18N.strings[`summary.${key}`];
  const label = named || key.replace(/_/g, " ").replace(/^./, (c) => c.toUpperCase());
  let shown;
  if (typeof value === "number" && /bytes|size|data_added|uncompressed/.test(key)) shown = bytes(value);
  else if (typeof value === "number" && ["total_duration", "containers_seconds"].includes(key)) shown = duration(value);
  else if (/^containers_(stopped|paused)$/.test(key) && Array.isArray(value)) shown = value.join(", ");
  else if (key === "containers_next") shown = t("containers.next");
  else if (typeof value === "string" && /^backup_(start|end)$/.test(key)) shown = when(Date.parse(value) / 1000);
  else if (key === "resumed_from" || key === "backup_operation") shown = `#${value}`;
  else if (key === "backup_snapshot" && typeof value === "string") shown = value.slice(0, 8);
  else if (key === "into" && typeof value === "string") shown = t(`restore.into_${value}`);
  else if (key === "existing" && typeof value === "string") shown = t(`restore.existing_${value}`);
  else if ((key === "kept" || key === "spared") && Array.isArray(value)) shown = value.join("\n");
  else if (key === "replicas" && Array.isArray(value)) shown = value.map((r) => `${repoName(r.repo)}: ${r.waiting ? t("copy.waits") : r.ok ? t("status.success") : t(`error.${r.code || "unknown"}`)}`).join("\n");
  else if (typeof value === "number") shown = number(value);
  else if (typeof value === "object") shown = JSON.stringify(value);
  else shown = String(value);
  return [label, shown];
}

// What the log of a failed operation suggests to do, from what it says: a text and, when
// there is one, a button to do it. Null when nothing known is in it.
function errorHint(op) {
  if (op.status !== "failed") return null;
  const text = (op.log || []).join("\n");
  const repo = (STATE.config.repos || []).find((r) => r.id === op.repo || r.id === op.plan);
  const storage = repo ? storageOf(repo.storage) : null;
  const openStorage = storage ? button(t("action.open_storage"), () => {
    closeDialog();
    go(`storages/${storage.id}`);
  }, "secondary small", "storage") : null;
  // Which disk is full, or read-only, the service says by itself: the storage, or one that is not in the hints.
  const full = { storage_full: "hint.storage_full", storage_read_only: "hint.storage_read_only", restore_full: "", machine_full: "" }[op.error_code];
  if (op.error_code === "repo_damaged") return el("div", { class: "hint" }, icon("info"), el("p", { class: "grow", text: t("hint.repo_damaged") }));
  if (full !== undefined) return full ? el("div", { class: "hint" }, icon("info"), el("p", { class: "grow", text: t(full) }), openStorage) : null;
  if (op.error_code === "storage_auth") return el("div", { class: "hint" }, icon("info"), el("p", { class: "grow", text: t("hint.login") }), openStorage);
  // The repository's place: the plan's own, or a replica's.
  const plan = repo ? (STATE.config.plans || []).find((p) => p.id === repo.plan) : null;
  const place = plan ? [plan, ...(plan.replicas || [])].find((p) => p.id === repo.id) : null;
  const deep = place ? restDepthText(place.storage, place.path) : "";
  if (deep && /repository does not exist|404 not found/i.test(text)) {
    return el("div", { class: "hint" }, icon("info"), el("p", { class: "grow", text: deep }), can("admin") && !fromFile("plans", plan.name) ? button(t("action.edit_plan"), () => {
      closeDialog();
      editPlanPanel(plan, "where");
    }, "secondary small", "edit") : null);
  }
  const hints = [
    [/connection refused|no route to host|i\/o timeout|network is unreachable|no such host|dial tcp/i, "hint.unreachable", openStorage],
    [/x509|certificate/i, "hint.certificate", openStorage],
    [/permission denied|access denied|403 forbidden/i, "hint.permission", null],
    [/no space left|quota exceeded|insufficient storage/i, "hint.no_space", openStorage],
    [/wrong password|ciphertext verification failed|no key found/i, "hint.key", null],
    [/already locked|unable to create lock/i, "hint.locked", repo && can("run") ? button(t("action.unlock"), () => queue(`/api/v1/repos/${repo.id}/unlock`), "secondary small", "refresh") : null],
  ];
  const found = hints.find(([pattern]) => pattern.test(text));
  return found ? el("div", { class: "hint" }, icon("info"), el("p", { class: "grow", text: t(found[1]) }), found[2]) : null;
}

// A log as lines, those that say something failed in red and those that warn in amber.
function logLines(lines) {
  const pre = el("pre", { class: "log" });
  if (!lines.length) pre.textContent = "—";
  for (const line of lines) {
    const tone = /\b(fail(ed|ure)?|error|fatal|refused|denied|panic)\b/i.test(line) ? "log-bad" : /\bwarn(ing)?\b/i.test(line) ? "log-warn" : "";
    pre.append(tone ? el("span", { class: tone, text: line }) : line, "\n");
  }
  return pre;
}

// Run an operation again: a plan's backup, or the check, prune or restore test of a repository.
function againButton(op) {
  if (!can("run") || !OPERATION_DONE.includes(op.status)) return null;
  const path = op.kind === "backup" && op.plan ? `/api/v1/plans/${op.plan}/run`
    : ["check", "prune", "verify"].includes(op.kind) && op.repo ? `/api/v1/repos/${op.repo}/${op.kind}` : null;
  return path ? button(t("action.run_again"), () => queue(path), "secondary small", "play") : null;
}

// The details of an operation: status, what to do when it failed, the summary in words, the
// log (copied in one click), the extended one and a way to run it again.
async function showOperation(id) {
  const still = stillHere();
  const answer = await api("GET", `/api/v1/operations/${id}`);
  if (!still(answer)) return;
  if (!answer.ok) {
    toast(errorText(answer.data), "error");
    return;
  }
  const op = answer.data;
  const offer = await archiveOffer(op);
  if (!still(answer)) return;
  const pairs = [
    [t("operation.target"), op.plan ? planName(op.plan) : repoName(op.repo)],
    [t("operation.trigger"), t(`trigger.${op.trigger}`)],
    [t("operation.queued"), when(op.queued)],
    [t("operation.started"), when(op.started)],
    [t("operation.ended"), when(op.ended)],
    op.started && op.ended ? [t("operation.duration"), duration(op.ended - op.started)] : null,
    op.error_code ? [t("operation.error"), t(`error.${op.error_code}`)] : null,
  ];
  for (const [key, value] of Object.entries(op.summary || {})) {
    if (!SUMMARY_HIDDEN.includes(key) && value !== null && value !== undefined) pairs.push(summaryPair(key, value));
  }
  const lines = op.log || [];
  const copy = lines.length ? button(t("action.copy_log"), () => copyText(lines.join("\n")), "ghost small", "copy") : null;
  const remove = OPERATION_DONE.includes(op.status) && can("admin")
    ? button(t("action.remove_from_history"), async () => {
      if (await removeOperations([op.id])) {
        closeDialog();
        await render();
      }
    }, "secondary small danger", "trash")
    : null;
  openDialog(`${t(`kind.${op.kind}`)} #${op.id}`, el("div", { class: "stack" },
    el("p", {}, statusBadge(op.status), " ", op.error || ""),
    errorHint(op),
    facts(pairs),
    el("details", { open: op.status === "failed" }, el("summary", { text: t("operation.log") }), el("div", { class: "log-tools" }, copy), logLines(lines)),
    stepsOf(op),
    el("div", { class: "actions" }, remove, el("span", { class: "spacer" }), againButton(op), offer)));
}

// ---------------------------
//   Recent events
// ---------------------------

// The states of an operation that is over: only those can leave the history.
const OPERATION_DONE = ["success", "warning", "failed", "cancelled", "interrupted"];

// Remove operations from the history, once confirmed: whether any went.
async function removeOperations(ids) {
  if (!(await confirmDialog(t("operation.remove_title", { count: ids.length }), t("operation.remove_text"), t("action.delete"), true))) return false;
  const answer = await api("POST", "/api/v1/operations/remove", { ids });
  if (!answer.ok) {
    toast(errorText(answer.data), "error");
    return false;
  }
  toast(t("operation.removed", { count: answer.data.removed.length }), "ok");
  return answer.data.removed.length > 0;
}

// A table of operations, newest first. With selected (a Set of IDs), the finished ones
// get a box to choose them; onselect is told of each change.
function operationsTable(ops, selected = null, onselect = null) {
  if (!ops.length) return empty("activity", t("operation.none"));
  const pick = (op) => {
    if (!selected) return null;
    if (!OPERATION_DONE.includes(op.status)) return el("td");
    const box = el("input", { type: "checkbox", "aria-label": t("operation.choose", { id: op.id }), onclick: (e) => e.stopPropagation(), onchange: (e) => {
      if (e.target.checked) selected.add(op.id);
      else selected.delete(op.id);
      if (onselect) onselect();
    } });
    box.checked = selected.has(op.id);
    return el("td", { class: "pick" }, box);
  };
  // The kind, the result, the time and the duration as narrow as they are; the room goes to
  // the target (an error under a result wraps). Rows all of one plan (a plan's own runs) say
  // it once, in the page: no column then, and the room goes to the kind.
  const target = (op) => (op.plan ? planName(op.plan) : repoName(op.repo));
  const oneTarget = ops.length > 1 && new Set(ops.map(target)).size === 1;
  const headers = [[t("operation.kind"), oneTarget ? "" : "fit"], oneTarget ? null : [t("operation.target"), ""], [t("operation.status"), "fit"], [t("operation.when"), "fit"], [t("operation.duration"), "fit"]].filter(Boolean);
  const table = el("table", { class: "list ops" },
    el("thead", {}, el("tr", {}, selected ? headCell("", "table.choose", "fit") : null, headers.map(([h, cls]) => el("th", { class: cls || null, text: h })))),
    el("tbody", {}, ops.map((op) => el("tr", { class: "clickable", tabindex: 0, onclick: () => showOperation(op.id), onkeydown: (e) => e.key === "Enter" && showOperation(op.id) },
      pick(op),
      el("td", { class: oneTarget ? "op-kind" : "fit op-kind", text: t(`kind.${op.kind}`) }),
      oneTarget ? null : el("td", { class: "op-target", text: target(op) }),
      el("td", { class: "fit op-status" }, statusBadge(op.status), op.error_code ? el("small", { class: "muted block wrap", text: t(`error.${op.error_code}`) }) : null),
      ticking(el("td", { class: "fit op-when", title: when(op.started || op.queued), text: relative(op.started || op.queued) }), op.started || op.queued),
      el("td", { class: "fit op-duration", text: op.started && op.ended ? duration(op.ended - op.started) : "—" })))));
  return stickyHead(table);
}

// Runs that went well, of one kind, started within this many seconds of each other, show
// as one row of the latest events.
const GROUP_SECONDS = 600;

// The latest operations, newest first, with the runs that went well of one kind at about the
// same time (a retention on every plan) as one group; a failure is always a row of its own.
function groupOps(ops) {
  const groups = [];
  for (const op of ops) {
    const last = groups[groups.length - 1];
    const head = last && last[0];
    const time = op.started || op.queued;
    if (head && op.status === "success" && head.status === "success" && head.kind === op.kind && Math.abs((head.started || head.queued) - time) < GROUP_SECONDS) last.push(op);
    else groups.push([op]);
  }
  return groups;
}

// The latest events of the dashboard: a row each, or one for a group (groupOps()) that says
// how many runs it holds (their targets in a tooltip) and opens the activity.
function recentTable(ops, rows) {
  if (!ops.length) return empty("activity", t("operation.none"));
  const groups = groupOps(ops).slice(0, rows);
  const headers = [t("operation.kind"), t("operation.target"), t("operation.status"), t("operation.when"), t("operation.duration")];
  const target = (op) => (op.plan ? planName(op.plan) : repoName(op.repo));
  const body = groups.map((group) => {
    const op = group[0];
    const open = group.length > 1 ? () => go("activity") : () => showOperation(op.id);
    const longest = Math.max(...group.map((o) => (o.started && o.ended ? o.ended - o.started : 0)));
    return el("tr", { class: "clickable", tabindex: 0, onclick: open, onkeydown: (e) => e.key === "Enter" && open() },
      el("td", { text: t(`kind.${op.kind}`) }),
      group.length > 1
        ? el("td", { title: group.map(target).join("\n") }, el("span", { class: "badge", text: t("dashboard.group_count", { count: group.length }) }))
        : el("td", { text: target(op) }),
      el("td", {}, statusBadge(op.status), op.error_code ? el("small", { class: "muted block", text: t(`error.${op.error_code}`) }) : null),
      ticking(el("td", { title: when(op.started || op.queued), text: relative(op.started || op.queued) }), op.started || op.queued),
      el("td", { text: longest ? duration(longest) : "—" }));
  });
  return el("div", { class: "table-scroll" }, el("table", { class: "list" }, el("thead", {}, el("tr", {}, headers.map((h) => el("th", { text: h })))), el("tbody", {}, body)));
}

// For whoever may run operations: a button that tests a restore of each plan not tested lately.
function testButton() {
  const untested = untestedPlans();
  if (!can("run") || !untested.length) return null;
  return el("div", { class: "actions start" }, button(t("dashboard.test_untested", { count: untested.length }), () => testPlans(untested), "secondary small", "restore"));
}

// The rows of the latest events.
const RECENT_ROWS = 8;

// ---------------------------
//   First steps
// ---------------------------

// Where the browser keeps the steps left when the list was put aside: it comes back only
// when another step is left.
const CHECKLIST_KEY = "checklist-hidden";

// Whether notifications reach someone: a service set, or an email server and its recipients.
function notifyReady() {
  const s = STATE.config.settings;
  if (s.notify_on === "never") return false;
  return s.notify_format === "email" ? Boolean(s.email_host && (s.email_to || []).length) : Boolean(s.notify_set);
}

// The plans whose backups were not restored in a test lately, among those with a backup.
function untestedPlans() {
  const since = Date.now() / 1000 - TESTED_RECENTLY_DAYS * 86400;
  return STATE.config.plans.filter((plan) => {
    const info = statusPlan(plan.id);
    return info.last_good && !(info.verified && info.verified.time >= since && !restoreFailed(info));
  });
}

// Queue a restore test of each plan given, one after the other; one toast says how many.
async function testPlans(plans) {
  let queued = 0;
  const failed = [];
  for (const plan of plans) {
    const answer = await api("POST", `/api/v1/repos/${plan.id}/verify`);
    if (answer.ok) queued += 1;
    else failed.push(`${plan.name}: ${errorText(answer.data)}`);
  }
  if (queued) toast(t("dashboard.tests_queued", { count: queued }), "ok", [t("action.open"), () => go("activity")]);
  if (failed.length) toast(failed.join("\n"), "error");
  await loadStatus();
}

// The steps that make the backups safe, for an admin: each done or with a way to do it,
// and how many are done. Gone once all are; put aside, it comes back with a new step left.
function setupChecklist() {
  const s = STATE.config.settings;
  const kit = (STATE.status && STATE.status.recovery_kit) || {};
  const steps = [
    ["key", s.global_key_set, () => go("settings/keys")],
    ["kit", kit.state === "saved", () => showRecoveryKit()],
    ["notify", notifyReady(), () => go("settings/notifications")],
    ["test", ((STATE.status && STATE.status.plans) || []).some((p) => p.verified), () => testPlans(untestedPlans())],
    ["totp", Boolean(STATE.auth && STATE.auth.totp), () => go("settings/security")],
    // Sealing the secrets at rest is of advanced mode.
    advancedMode() ? ["sealed", Boolean(s.sealed_with), () => go("settings/keys")] : null,
  ].filter(Boolean);
  const left = steps.filter(([, done]) => !done).map(([key]) => key);
  let hidden = "";
  try {
    hidden = localStorage.getItem(CHECKLIST_KEY) || "";
  } catch {
    // Nothing to keep it in: the list shows.
  }
  if (!left.length || hidden === left.join(",")) return null;
  const done = steps.length - left.length;
  const bar = el("div", { class: "progress", role: "progressbar", "aria-label": t("checklist.title"), "aria-valuemin": "0", "aria-valuemax": String(steps.length), "aria-valuenow": String(done) }, el("i"));
  bar.firstChild.style.width = `${Math.round((done / steps.length) * 100)}%`;
  const node = card(t("checklist.title"), button(t("action.not_now"), () => {
    try {
      localStorage.setItem(CHECKLIST_KEY, left.join(","));
    } catch {
      // Nothing to keep it in: it goes for this page only.
    }
    node.remove();
  }, "link small"),
  el("div", { class: "checklist-head" }, el("span", { class: "muted", text: t("checklist.done", { done, count: steps.length }) }), bar),
  el("ul", { class: "checklist" }, steps.map(([key, isDone, act]) => el("li", { class: isDone ? "done" : "" },
    // Done: a tick; still to do: an empty ring, as a box not ticked yet.
    isDone ? icon("check") : el("span", { class: "check-ring", "aria-hidden": "true" }),
    el("div", { class: "checklist-text" }, el("strong", { text: t(`checklist.${key}`) }), isDone ? null : el("small", { class: "muted", text: t(`checklist.${key}_help`) })),
    isDone ? null : button(t(`checklist.${key}_action`), act, "secondary small")))));
  node.classList.add("checklist-card");
  return node;
}

// ---------------------------
//   Status at a glance
// ---------------------------

// The days a restore test counts as recent, for the line under the status.
const TESTED_RECENTLY_DAYS = 8;

// The status of everything in one band: red when errors were found in the backups of a plan, or one is
// failing; amber when one is late, has no backup yet, has a check or a restore test that could not be
// made or a copy that is behind, ended its last backup with a warning or is paused, or when the state of
// the plans could not be read; green only when every plan backs up on time, with nothing to say. With the facts that back it
// and three figures.
function statusHero(board) {
  const plans = STATE.config.plans;
  const states = (board.plans || []).map((p) => p.state);
  const count = (state) => states.filter((s) => s === state).length;
  const unknown = plans.length > 0 && states.length < plans.length;
  // Which plans the title is about: of the worst state there is.
  const state = ["damaged", "failing", "late", "never", "unproven", "behind", "warned", "off"].find(count);
  const why = { failing: "bad", late: "warn" }[state] || state || (unknown ? "unknown" : "ok");
  const level = ["damaged", "failing"].includes(state) ? "bad" : why === "ok" ? "ok" : "warn";
  const statusPlans = (STATE.status && STATE.status.plans) || [];
  const lastEnded = Math.max(0, ...statusPlans.map((p) => (p.last_good && p.last_good.ended) || 0));
  const since = Date.now() / 1000 - TESTED_RECENTLY_DAYS * 86400;
  const tested = statusPlans.filter((p) => p.verified && p.verified.time >= since && !restoreFailed(p)).length;
  const next = Math.min(...statusPlans.map((p) => p.next || Infinity));
  const line = [
    t("dashboard.hero_plans", { ok: ["ok", "manual", "warned", "behind", "unproven", "damaged"].reduce((sum, one) => sum + count(one), 0), count: plans.length }),
    lastEnded ? t("dashboard.hero_last", { time: relative(lastEnded) }) : t("dashboard.hero_no_backup"),
    t("dashboard.hero_tested", { tested, count: plans.length, days: TESTED_RECENTLY_DAYS }),
  ].join(" · ");
  const protectedBytes = (board.plans || []).reduce((sum, p) => sum + (p.size || 0), 0);
  const stat = (label, value) => watched(`hero:${label}`, value, el("div", { class: "hero-stat" }, el("span", { text: label }), el("strong", { class: "num", text: value })));
  // The plans behind the title, each with why and a way to open it.
  const named = state ? (board.plans || []).filter((p) => p.state === state) : [];
  const shown = named.slice(0, HERO_PLANS);
  const list = shown.length ? el("ul", { class: "hero-plans" }, shown.map((entry) => el("li", {},
    link(`#/plans/${entry.id}`, el("strong", { text: planName(entry.id) })),
    el("span", { class: "muted", text: heroReason(entry.id, state) })))) : null;
  const more = named.length > shown.length ? el("p", { class: "muted small", text: t("dashboard.hero_more", { count: named.length - shown.length }) }) : null;
  return el("section", { class: `hero ${level}` },
    el("span", { class: "hero-icon" }, icon(level === "ok" ? "shield" : level === "warn" ? "warning" : "error")),
    el("div", { class: "hero-text" }, el("h2", { text: t(`dashboard.hero_${why}`) }), list, more, el("p", { class: "hero-line", text: line }), testButton()),
    el("div", { class: "hero-stats" },
      stat(t("dashboard.stat_success"), percent(board.success_rate)),
      stat(t("dashboard.stat_protected"), bytes(protectedBytes)),
      stat(t("dashboard.stat_next"), Number.isFinite(next) ? clockOrDay(next) : "—")));
}

// The last restore test of a plan's own repository, when it failed (its entry in the status).
function restoreFailed(info) {
  return (info.doubts || []).find((look) => look.kind === "verify" && look.repo === info.id);
}

// The plans the status names under its title, at most.
const HERO_PLANS = 3;

// Why a plan in state (one of PLAN_STATES) is named under the status: its last error or warning, the
// check or the restore test that failed, the copies that are behind, when it last backed up, or nothing
// more to say.
function heroReason(id, state) {
  const info = statusPlan(id);
  const look = (info.doubts || [])[0];
  if (["damaged", "unproven"].includes(state) && look) {
    return `${t(`kind.${look.kind}`)}: ${look.error_code ? t(`error.${look.error_code}`) : t("status.failed")} · ${relative(look.ended)}`;
  }
  if (state === "behind") return copiesBehind(id).map(([repo, copy]) => `${copyName(repo)}: ${copyReach(copy)}`).join(" · ");
  if (["failing", "warned"].includes(state) && info.last) {
    const error = info.last.error_code ? t(`error.${info.last.error_code}`) : t(`status.${info.last.status}`);
    return `${error} · ${relative(info.last.ended)}`;
  }
  if (state === "late") return info.last_good ? t("dashboard.hero_last", { time: relative(info.last_good.ended) }) : t("dashboard.hero_no_backup");
  return "";
}

// The hour of a time within the next day, else its date.
function clockOrDay(seconds) {
  if (seconds - Date.now() / 1000 < 86400) return new Date(seconds * 1000).toLocaleTimeString(I18N.locale, { hour: "2-digit", minute: "2-digit" });
  return day(seconds);
}

// ---------------------------
//   Days
// ---------------------------

// The fewest days the squares show, however short the history.
const MIN_DAYS = 14;

// The first of the days to show: a couple before the first backup of any plan, so a young
// install shows its few days in wide squares, not a long row of empty ones.
function firstDay(board) {
  const days = (board.days || []).length;
  const firsts = (board.plans || []).map((entry) => (entry.days || []).findIndex(Boolean)).filter((i) => i >= 0);
  if (!firsts.length) return Math.max(0, days - MIN_DAYS);
  return Math.max(0, Math.min(Math.min(...firsts) - 2, days - MIN_DAYS));
}

// A row of squares for each plan, one a day: the worst backup of that day.
function daysCard(board) {
  const from = firstDay(board);
  const days = (board.days || []).slice(from);
  const tone = { success: "ok", warning: "warn", failed: "bad", cancelled: "muted" };
  const rows = (board.plans || []).map((entry) => el("div", { class: "heat-row" },
    link(`#/plans/${entry.id}`, planName(entry.id)),
    el("div", { class: "heat", role: "img", "aria-label": t("dashboard.days_of", { name: planName(entry.id) }) },
      (entry.days || []).slice(from).map((status, i) => el("i", {
        class: status ? tone[status] : "none",
        title: `${days[i] ? days[i].day : ""} · ${status ? t(`status.${status}`) : t("dashboard.no_run")}`,
      })))));
  const legend = el("div", { class: "legend" },
    [["ok", t("status.success")], ["warn", t("status.warning")], ["bad", t("status.failed")], ["none", t("dashboard.no_run")]]
      .map(([cls, label]) => el("span", {}, el("i", { class: `heat-key ${cls}` }), label)));
  const node = card(t("dashboard.days_title", { days: days.length }), el("span", { class: "muted small", text: t("dashboard.days_help") }),
    rows.length ? el("div", { class: "heat-rows" }, rows) : empty("history", t("chart.no_data")), legend);
  node.classList.add("days-card");
  return node;
}

// ---------------------------
//   Next 24 hours
// ---------------------------

// What runs in the next 24 hours: a line with a dot for each run, then the list.
function nextCard() {
  const span = 86400;
  const body = el("div", { class: "stack" }, loading(4));
  const [zone, mine] = [zoneText(), otherZone()];
  const node = card(t("dashboard.next_title"), el("span", { class: "muted small", text: mine ? t("dashboard.zone_other", { mine, zone }) : t("dashboard.zone", { zone }) }), body);
  (async () => {
    const from = Math.floor(Date.now() / 1000);
    const answer = await api("GET", `/api/v1/calendar?from=${from}&to=${from + span}`);
    clear(body);
    if (!answer.ok) {
      body.append(el("p", { class: "error", text: errorText(answer.data) }));
      return;
    }
    const runs = answer.data.runs || [];
    if (!runs.length) {
      body.append(empty("calendar", t("dashboard.nothing_next")));
      return;
    }
    const name = (run) => (run.plan ? planName(run.plan) : repoName(run.repo));
    const track = el("div", { class: "day-track", role: "img", "aria-label": t("dashboard.next_title") },
      el("span", { class: "day-track-from", text: t("dashboard.now") }), el("span", { class: "day-track-to", text: when(from + span) }));
    for (const run of runs) {
      const dot = el("i", { class: `kind-${run.kind}`, title: `${when(run.at)} · ${t(`kind.${run.kind}`)} · ${name(run)}` });
      dot.style.left = `${(((run.at - from) / span) * 100).toFixed(2)}%`;
      track.append(dot);
    }
    // The runs of one kind at the same minute in one line: "03:00 · Backup · 6 plans".
    const lines = [];
    for (const run of runs) {
      const last = lines[lines.length - 1];
      if (last && last[0].kind === run.kind && Math.floor(last[0].at / 60) === Math.floor(run.at / 60)) last.push(run);
      else lines.push([run]);
    }
    const shown = lines.slice(0, NEXT_SHOWN);
    body.append(track, el("ul", { class: "next-list" }, shown.map((group) => {
      const run = group[0];
      const what = group.length > 1
        ? el("span", { class: "badge", title: group.map(name).join("\n"), text: t("dashboard.group_plans", { count: group.length }) })
        : run.plan ? link(`#/plans/${run.plan}`, name(run)) : name(run);
      return el("li", {},
        el("i", { class: `kind-${run.kind}`, "aria-hidden": "true" }),
        el("span", { class: "num", text: clockOrDay(run.at) }),
        el("span", { class: "grow" }, t(`kind.${run.kind}`), " · ", what),
        ticking(el("span", { class: "muted small", text: relative(run.at) }), run.at));
    })));
    const rest = lines.slice(NEXT_SHOWN).reduce((sum, group) => sum + group.length, 0);
    if (rest) body.append(el("p", { class: "muted small", text: t("dashboard.more_runs", { count: rest }) }));
  })();
  return node;
}

// The lines the list under the line shows (a line may hold several runs).
const NEXT_SHOWN = 6;

// ---------------------------
//   Storages
// ---------------------------

// The days of sizes a storage's pace is read from, the last ones, and how many of them must
// be measured: the first uploads of a plan, or a repack, grow a storage for a few days only,
// and a pace read from them would say it fills in weeks.
const GROWTH_WINDOW = 14;
const GROWTH_MIN_DAYS = 7;

// A storage's growth a month from its sizes over the days (null where unknown), or null
// when fewer than GROWTH_MIN_DAYS of the last GROWTH_WINDOW were measured. The pace is the
// median of the slopes between every two days measured (Theil-Sen): a day or two that
// jump, a plan's first backup or a prune, move it little, where the first and last days
// alone would be all jump.
function monthlyGrowth(values) {
  const start = Math.max(0, values.length - GROWTH_WINDOW);
  const known = values.map((v, i) => [i, v]).filter(([i, v]) => i >= start && typeof v === "number");
  if (known.length < GROWTH_MIN_DAYS) return null;
  const slopes = [];
  for (let a = 0; a < known.length; a += 1) {
    for (let b = a + 1; b < known.length; b += 1) slopes.push((known[b][1] - known[a][1]) / (known[b][0] - known[a][0]));
  }
  slopes.sort((x, y) => x - y);
  const middle = slopes.length >> 1;
  const median = slopes.length % 2 ? slopes[middle] : (slopes[middle - 1] + slopes[middle]) / 2;
  return median * 30;
}

// In how many days a storage with free bytes is full at monthly growth; null when it does not grow.
function daysLeft(free, monthly) {
  if (monthly === null || monthly < 1048576 || typeof free !== "number") return null;
  return Math.max(0, Math.floor(free / (monthly / 30)));
}

// A storage full within this many days is an alert.
const FULL_SOON_DAYS = 30;

// The storages in one card: a row each, its size, a line of the last days, how fast it grows
// and, when it can tell its free room, when it is full at that pace.
function storagesCard(board) {
  const rows = STATE.config.storages.map((storage) => {
    const values = (board.sizes || {})[storage.id] || [];
    const known = values.filter((v) => typeof v === "number");
    const last = known.length ? known[known.length - 1] : null;
    const monthly = monthlyGrowth(values);
    let trend = t("dashboard.storage_unknown");
    if (monthly !== null) {
      trend = Math.abs(monthly) < 1048576 ? t("dashboard.storage_flat") : t(monthly > 0 ? "dashboard.storage_grows" : "dashboard.storage_shrinks", { size: bytes(Math.abs(monthly)) });
    } else if (known.length > 1) trend = t("dashboard.storage_few");
    else if (last !== null) trend = t("dashboard.storage_one");
    const space = (board.space || {})[storage.id];
    const left = space ? daysLeft(space.free, monthly) : null;
    const room = space ? (left !== null && left < 3650 ? t("dashboard.storage_full_in", { free: bytes(space.free), count: left }) : t("dashboard.storage_free", { free: bytes(space.free) })) : null;
    return el("a", { class: "storage-row", href: `#/storages/${storage.id}` },
      el("span", { class: "storage-row-name" }, el("strong", { text: storage.name }), el("span", { class: "muted small", text: kindOf(storage).name })),
      spark(values),
      el("span", { class: "storage-row-size" }, el("strong", { class: "num", text: last === null ? "—" : bytes(last) }), el("span", { class: "muted small", text: trend }),
        room ? el("span", { class: `small ${left !== null && left < FULL_SOON_DAYS ? "warn-text" : "muted"}`, text: room }) : null));
  });
  return card(t("nav.storages"), link("#/storages", t("action.see_all")), el("div", { class: "storage-rows" }, rows));
}

// A day of the board ("2026-12-12") as the page writes dates; noon keeps it on its day.
function boardDay(text) {
  const at = Date.parse(`${text}T12:00:00`);
  return Number.isNaN(at) ? text : day(at / 1000);
}

// The sum of the values of several lines at each point; null where none is known.
function sumLines(series, length) {
  return Array.from({ length }, (_, i) => {
    const known = series.map((s) => s.values[i]).filter((v) => typeof v === "number");
    return known.length ? known.reduce((a, b) => a + b, 0) : null;
  });
}

// What the repositories take over the days: a line for each storage measured, and their sum,
// dashed, when there are several. From the day before the first measure, so a young install
// spreads its few days over the width.
function spaceCard(board) {
  const all = STATE.config.storages
    .map((storage) => ({ label: storage.name, values: (board.sizes || {})[storage.id] || [] }))
    .filter((line) => line.values.some((v) => typeof v === "number"));
  const firsts = all.map((line) => line.values.findIndex((v) => typeof v === "number"));
  const from = firsts.length ? Math.max(0, Math.min(...firsts) - 1) : 0;
  const labels = (board.days || []).slice(from).map((d) => boardDay(d.day));
  const measured = all.map((line) => ({ ...line, values: line.values.slice(from) }));
  const series = measured.length > 1 ? [{ label: t("dashboard.space_all"), values: sumLines(measured, labels.length), dashed: true }, ...measured] : measured;
  return card(t("dashboard.space_title"), el("span", { class: "muted small", text: t("dashboard.space_help") }),
    series.length ? lines(labels, series, t("dashboard.space_title")) : empty("storage", t("dashboard.space_none")));
}

// A small line of values (null where unknown), with no axes: from the day before the first
// value known, and only once two are (one alone would be a dash at the edge).
function spark(all) {
  const width = 200;
  const height = 40;
  const first = all.findIndex((v) => typeof v === "number");
  const values = first < 0 ? [] : all.slice(Math.max(0, first - 1));
  const length = values.length;
  const known = values.filter((v) => typeof v === "number");
  const chart = svg("svg", { viewBox: `0 0 ${width} ${height}`, class: "spark", preserveAspectRatio: "none", "aria-hidden": "true" });
  if (known.length < 2) return chart;
  const low = Math.min(...known);
  const high = Math.max(...known);
  const y = (v) => height - 3 - ((v - low) / (high - low || 1)) * (height - 6);
  const points = values.map((v, i) => (typeof v === "number" ? `${((i / Math.max(1, length - 1)) * width).toFixed(1)},${y(v).toFixed(1)}` : null)).filter(Boolean);
  chart.append(svg("polyline", { points: points.join(" "), class: "line c1" }));
  return chart;
}

// ---------------------------
//   Plans
// ---------------------------

// A table of the plans: state, last runs, last backup, last restore test, size.
function plansCard(board) {
  const statusPlans = (STATE.status && STATE.status.plans) || [];
  const rows = STATE.config.plans.map((plan) => {
    const entry = (board.plans || []).find((p) => p.id === plan.id) || {};
    const info = statusPlans.find((p) => p.id === plan.id) || {};
    const saved = entry.uncompressed > entry.size ? Math.round((1 - entry.size / entry.uncompressed) * 100) : 0;
    return el("tr", { class: "clickable", tabindex: 0, onclick: () => go(`plans/${plan.id}`), onkeydown: (e) => e.key === "Enter" && go(`plans/${plan.id}`) },
      el("td", {}, el("strong", { class: "block", text: plan.name }), el("span", { class: "muted small", text: planWhere(plan) })),
      el("td", {}, stateChip(plan.id)),
      el("td", {}, runStrip(entry.recent)),
      watched(`board:last:${plan.id}`, info.last_good && info.last_good.ended, ticking(el("td", { text: info.last_good ? relative(info.last_good.ended) : "—", title: info.last_good ? when(info.last_good.ended) : "" }), info.last_good && info.last_good.ended)),
      el("td", {}, restoreFailed(info)
        ? el("span", { class: "error", text: t("dashboard.tested_failed", { day: day(restoreFailed(info).ended) }) })
        : info.verified
        ? el("span", { class: "ok" }, icon("shield"), " ", day(info.verified.time))
        : el("span", { class: "muted", text: t("dashboard.tested_never") })),
      watched(`board:size:${plan.id}`, entry.size, el("td", {}, el("span", { class: "block", text: entry.size ? bytes(entry.size) : "—" }), saved ? el("span", { class: "muted small", text: t("dashboard.saved", { saved }) }) : null)));
  });
  const head = ["plan", "state", "runs", "last", "tested", "size"].map((k) => el("th", { text: t(`dashboard.col_${k}`) }));
  return card(t("dashboard.plans_title"), link("#/plans", t("action.see_all")),
    el("div", { class: "table-scroll" }, el("table", { class: "list board-plans" }, el("thead", {}, el("tr", {}, head)), el("tbody", {}, rows))));
}

// ---------------------------
//   View
// ---------------------------

VIEWS.dashboard = async (view) => {
  setHeader(t("nav.dashboard"), null,
    STATE.config.plans.length && can("restore") ? button(t("action.find_file"), () => findFile(), "secondary", "search") : null,
    can("admin") ? button(t("action.new_plan"), () => go("plans/new"), "", "plus") : null);
  document.getElementById("banners").append(...attentionBanners());
  const board = STATE.board || { days: [], plans: [], sizes: {} };
  // A storage full within FULL_SOON_DAYS at its pace.
  for (const storage of STATE.config.storages) {
    const space = (board.space || {})[storage.id];
    const left = space ? daysLeft(space.free, monthlyGrowth((board.sizes || {})[storage.id] || [])) : null;
    if (left !== null && left < FULL_SOON_DAYS) {
      document.getElementById("banners").append(banner("warning", t("dashboard.storage_full_soon", { name: storage.name, count: left })));
    }
  }
  const plans = STATE.config.plans;
  if (!STATE.config.storages.length && !plans.length) {
    view.append(el("section", { class: "welcome card" },
      el("h2", { text: t("welcome.title") }),
      el("p", { class: "muted", text: t("welcome.text") }),
      el("ol", { class: "steps" },
        el("li", {}, el("strong", { text: t("welcome.step_storage") }), el("span", { class: "muted", text: t("welcome.step_storage_help") })),
        el("li", {}, el("strong", { text: t("welcome.step_plan") }), el("span", { class: "muted", text: t("welcome.step_plan_help") })),
        el("li", {}, el("strong", { text: t("welcome.step_kit") }), el("span", { class: "muted", text: t("welcome.step_kit_help") }))),
      can("admin") ? el("div", { class: "actions" }, button(t("action.add_storage"), () => go("storages/new"), "", "plus")) : null,
      can("admin") ? el("p", { class: "muted small" }, t("welcome.lost"), " ", link("#/settings/backup", t("bring_back.title"))) : null));
    return;
  }
  if (plans.length) view.append(statusHero(board));
  const checklist = plans.length && can("admin") ? setupChecklist() : null;
  if (checklist) view.append(checklist);
  view.append(runningCard((op) => Boolean(op)), archivesCard());
  view.append(el("div", { class: "grid two" }, daysCard(board), nextCard()));
  if (plans.length) view.append(plansCard(board));
  if (STATE.config.storages.length) view.append(spaceCard(board));
  const recent = el("div", {}, loading(5));
  const recentCard = card(t("dashboard.recent"), link("#/activity", t("action.see_all")), recent);
  view.append(STATE.config.storages.length ? el("div", { class: "grid two" }, storagesCard(board), recentCard) : recentCard);
  // More than the rows shown are read, for the groups to fill them.
  const answer = await api("GET", `/api/v1/operations?limit=${RECENT_ROWS * 5}`);
  clear(recent).append(answer.ok ? recentTable(answer.data, RECENT_ROWS) : el("p", { class: "error", text: errorText(answer.data) }));
};
