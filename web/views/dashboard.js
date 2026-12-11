"use strict";

// The dashboard: what needs attention first (checks, the key, the recovery kit, plans
// late or failing), then the success rate, the backups of the month, the use of each
// storage over time, what runs now and the latest events.

// ---------------------------
//   Attention
// ---------------------------

// The banners of what needs doing, for the dashboard.
function attentionBanners() {
  const list = [];
  const status = STATE.status || {};
  if (status.broken) list.push(banner("error", t("check.broken")));
  for (const check of status.checks || []) list.push(banner("warning", t(`check.${check.code}`, check.params || {})));
  for (const problem of STATE.config.load_problems || []) list.push(banner("warning", problemText(problem)));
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
      el("span", { class: "spacer" }),
      button(t("action.details"), () => showOperation(op.id), "link"),
      iconButton("close", t("action.cancel"), async () => {
        if (!(await confirmDialog(t("operation.cancel_title"), t("operation.cancel_text", { kind: t(`kind.${op.kind}`), target }), t("action.cancel_operation"), true))) return;
        const answer = await api("POST", `/api/v1/operations/${op.id}/cancel`);
        if (!answer.ok) toast(errorText(answer.data), "error");
        await loadStatus();
      }, "ghost")));
  const fraction = typeof progress.percent_done === "number" ? progress.percent_done : null;
  if (fraction !== null) {
    row.append(el("div", { class: "progress" }, el("i", { style: null })));
    row.querySelector(".progress i").style.width = `${Math.round(fraction * 100)}%`;
  }
  const details = [];
  if (fraction !== null) details.push(percent(fraction));
  if (typeof progress.bytes_done === "number") {
    const total = progress.total_bytes || progress.estimate_bytes;
    details.push(total ? `${bytes(progress.bytes_done)} / ${bytes(total)}${progress.total_bytes ? "" : " ≈"}` : bytes(progress.bytes_done));
  }
  if (progress.seconds_remaining) details.push(t("operation.remaining", { time: duration(progress.seconds_remaining) }));
  if (progress.starts_at) details.push(t("operation.starts_at", { time: when(progress.starts_at) }));
  if (progress.retry_at) details.push(t("operation.retry_at", { time: when(progress.retry_at) }));
  if (details.length) row.append(el("p", { class: "muted small", text: details.join(" · ") }));
  if (progress.current) row.append(el("p", { class: "muted small mono ellipsis", text: progress.current }));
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

// The details of an operation: status, summary and log.
async function showOperation(id) {
  const answer = await api("GET", `/api/v1/operations/${id}`);
  if (!answer.ok) {
    toast(errorText(answer.data), "error");
    return;
  }
  const op = answer.data;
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
    const shown = /bytes|size|data_added|uncompressed/.test(key) && typeof value === "number" ? bytes(value) : typeof value === "object" ? JSON.stringify(value) : String(value);
    pairs.push([key, shown]);
  }
  const remove = OPERATION_DONE.includes(op.status)
    ? el("div", { class: "actions" }, button(t("action.remove_from_history"), async () => {
      if (await removeOperations([op.id])) {
        closeDialog();
        await render();
      }
    }, "secondary small danger", "trash"))
    : null;
  openDialog(`${t(`kind.${op.kind}`)} #${op.id}`, el("div", { class: "stack" },
    el("p", {}, statusBadge(op.status), " ", op.error || ""),
    facts(pairs),
    el("details", { open: op.status === "failed" }, el("summary", { text: t("operation.log") }), el("pre", { class: "log", text: (op.log || []).join("\n") || "—" })),
    remove));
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
  const headers = [t("operation.kind"), t("operation.target"), t("operation.status"), t("operation.when"), t("operation.duration")];
  const table = el("table", { class: "list" },
    el("thead", {}, el("tr", {}, selected ? el("th") : null, headers.map((h) => el("th", { text: h })))),
    el("tbody", {}, ops.map((op) => el("tr", { class: "clickable", tabindex: 0, onclick: () => showOperation(op.id), onkeydown: (e) => e.key === "Enter" && showOperation(op.id) },
      pick(op),
      el("td", { text: t(`kind.${op.kind}`) }),
      el("td", { text: op.plan ? planName(op.plan) : repoName(op.repo) }),
      el("td", {}, statusBadge(op.status), op.error_code ? el("small", { class: "muted block", text: t(`error.${op.error_code}`) }) : null),
      el("td", { title: when(op.started || op.queued), text: relative(op.started || op.queued) }),
      el("td", { text: op.started && op.ended ? duration(op.ended - op.started) : "—" })))));
  return el("div", { class: "table-scroll" }, table);
}

// ---------------------------
//   View
// ---------------------------

VIEWS.dashboard = async (view) => {
  setHeader(t("nav.dashboard"), null, button(t("action.new_plan"), () => go("plans/new"), "", "plus"));
  document.getElementById("banners").append(...attentionBanners());
  const board = STATE.board || { days: [], plans: [], sizes: {} };
  const plans = STATE.config.plans;
  if (!STATE.config.storages.length && !plans.length) {
    view.append(el("section", { class: "welcome card" },
      el("h2", { text: t("welcome.title") }),
      el("p", { class: "muted", text: t("welcome.text") }),
      el("ol", { class: "steps" },
        el("li", {}, el("strong", { text: t("welcome.step_storage") }), el("span", { class: "muted", text: t("welcome.step_storage_help") })),
        el("li", {}, el("strong", { text: t("welcome.step_plan") }), el("span", { class: "muted", text: t("welcome.step_plan_help") })),
        el("li", {}, el("strong", { text: t("welcome.step_kit") }), el("span", { class: "muted", text: t("welcome.step_kit_help") }))),
      el("div", { class: "actions" }, button(t("action.add_storage"), () => go("storages/new"), "", "plus"))));
    return;
  }
  const states = {};
  for (const p of board.plans || []) states[p.state] = (states[p.state] || 0) + 1;
  const attention = (states.late || 0) + (states.failing || 0);
  const protectedBytes = (board.plans || []).reduce((sum, p) => sum + (p.size || 0), 0);
  view.append(el("div", { class: "tiles" },
    el("div", { class: "tile" }, gauge(board.success_rate, t("dashboard.success_rate")), el("small", { class: "muted", text: t("dashboard.last_30_days") })),
    el("div", { class: "tile" }, el("span", { class: "tile-label", text: t("dashboard.backups") }), el("strong", { class: "tile-value", text: number(board.backups) }), el("small", { class: "muted", text: t("dashboard.last_30_days") })),
    el("div", { class: "tile" }, el("span", { class: "tile-label", text: t("dashboard.protected") }), el("strong", { class: "tile-value", text: bytes(protectedBytes) }), el("small", { class: "muted", text: t("dashboard.plans_count", { count: plans.length }) })),
    el("a", { class: `tile${attention ? " alert" : ""}`, href: "#/plans" }, el("span", { class: "tile-label", text: t("dashboard.attention") }), el("strong", { class: "tile-value", text: number(attention) }),
      el("small", { class: "muted", text: attention ? t("dashboard.attention_detail", { late: states.late || 0, failing: states.failing || 0 }) : t("dashboard.all_good") }))));
  const columns = (board.days || []).map((d) => ({ label: d.day, parts: d.counts }));
  const bars = stackedBars(columns, [["success", t("status.success"), "fill-ok"], ["warning", t("status.warning"), "fill-warn"], ["failed", t("status.failed"), "fill-bad"], ["cancelled", t("status.cancelled"), "fill-muted"]], t("dashboard.backups_per_day"));
  const labels = (board.days || []).map((d) => d.day);
  const series = STATE.config.storages.map((s) => ({ label: s.name, values: (board.sizes || {})[s.id] || [] }));
  view.append(el("div", { class: "grid two" },
    card(t("dashboard.backups_per_day"), null, bars),
    card(t("dashboard.storage_use"), null, lines(labels, series, t("dashboard.storage_use")))));
  const watch = (board.plans || []).filter((p) => ["late", "failing", "never"].includes(p.state));
  const watchCard = card(t("dashboard.needs_attention"), null, watch.length
    ? el("ul", { class: "rows" }, watch.map((p) => el("li", {}, el("span", { class: `state ${p.state}`, text: t(`plan_state.${p.state}`) }), link(`#/plans/${p.id}`, planName(p.id)), el("span", { class: "spacer" }), button(t("action.run_now"), () => queue(`/api/v1/plans/${p.id}/run`), "secondary small", "play"))))
    : empty("check", t("dashboard.all_good")));
  const recent = el("div", {}, el("p", { class: "muted", text: t("message.loading") }));
  view.append(el("div", { class: "grid two" }, runningCard(), watchCard), card(t("dashboard.recent"), link("#/activity", t("action.see_all")), recent));
  const answer = await api("GET", "/api/v1/operations?limit=8");
  clear(recent).append(answer.ok ? operationsTable(answer.data) : el("p", { class: "error", text: errorText(answer.data) }));
};
