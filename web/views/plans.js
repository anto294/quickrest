"use strict";

// The plans: one row each, with its state, what it backs up and where, its schedule, its
// last and next run, the strip of its last runs and its size; actions to run it now, pause
// it, edit or delete it. #/plans/new opens the editor in steps, #/plans/<id> the plan's page.

// ---------------------------
//   Pieces
// ---------------------------

// Where a plan backs up to: "storage / path", and its replicas.
function planWhere(plan) {
  const storage = storageOf(plan.storage);
  const main = `${storage ? storage.name : plan.storage} / ${plan.path}`;
  return plan.replicas.length ? `${main} ${t("plan.and_replicas", { count: plan.replicas.length })}` : main;
}

// What a plan backs up, short.
function planWhat(plan) {
  if (!plan.paths.length) return "—";
  return plan.paths.length > 2 ? `${plan.paths.slice(0, 2).join(", ")} ${t("plan.and_more", { count: plan.paths.length - 2 })}` : plan.paths.join(", ");
}

// The state chip of a plan, from the dashboard.
function stateChip(id) {
  const state = boardPlan(id).state || "never";
  return el("span", { class: `state ${state}`, text: t(`plan_state.${state}`) });
}

// Pause or resume a plan's schedule: save it with enabled flipped.
async function setEnabled(plan, enabled) {
  const answer = await api("PUT", `/api/v1/plans/${plan.id}`, { ...plan, enabled });
  if (!answer.ok) {
    toast(errorText(answer.data), "error");
    return;
  }
  toast(enabled ? t("plan.resumed", { name: plan.name }) : t("plan.paused", { name: plan.name }), "ok");
  await refresh();
}

// Delete a plan after a confirmation (its backups stay in the storage).
async function deletePlan(plan) {
  if (!(await confirmDialog(t("plan.delete_title", { name: plan.name }), t("plan.delete_text"), t("action.delete"), true))) return false;
  const answer = await api("DELETE", `/api/v1/plans/${plan.id}`);
  if (!answer.ok) {
    toast(errorText(answer.data), "error");
    return false;
  }
  toast(t("plan.deleted", { name: plan.name }), "ok");
  await refresh();
  return true;
}

// A menu button: items [[label, icon, action, class]].
function menu(label, items) {
  const list = el("div", { class: "menu-list", role: "menu", hidden: true });
  const toggleButton = iconButton("more", label, (event) => {
    event.stopPropagation();
    const open = list.hidden;
    for (const other of document.querySelectorAll(".menu-list")) other.hidden = true;
    list.hidden = !open;
    toggleButton.setAttribute("aria-expanded", String(open));
    if (open) {
      const away = (e) => {
        if (!box.contains(e.target)) {
          list.hidden = true;
          document.removeEventListener("click", away);
        }
      };
      document.addEventListener("click", away);
    }
  }, "ghost");
  toggleButton.setAttribute("aria-haspopup", "menu");
  for (const [text, iconName, action, cls] of items) {
    list.append(el("button", { type: "button", role: "menuitem", class: cls || "", onclick: (e) => {
      e.stopPropagation();
      list.hidden = true;
      action();
    } }, icon(iconName), text));
  }
  const box = el("div", { class: "menu" }, toggleButton, list);
  return box;
}

// ---------------------------
//   View
// ---------------------------

VIEWS.plans = async (view) => {
  const route = STATE.route;
  if (route.id === "new") {
    await planEditorPage(view);
    return;
  }
  if (route.id) {
    await planPage(view, route.id, route.tab);
    return;
  }
  setHeader(t("nav.plans"), null, button(t("action.new_plan"), () => go("plans/new"), "", "plus"));
  const plans = STATE.config.plans;
  if (!plans.length) {
    view.append(card(null, null, STATE.config.storages.length
      ? empty("plans", t("plan.none"), button(t("action.new_plan"), () => go("plans/new"), "", "plus"))
      : empty("storage", t("plan.storage_first"), button(t("action.add_storage"), () => go("storages/new"), "", "plus"))));
    return;
  }
  const rows = plans.map((plan) => {
    const info = statusPlan(plan.id);
    const board = boardPlan(plan.id);
    const schedule = plan.schedule ? describeSchedule(plan.schedule) : t("plan.manual");
    return el("article", { class: `plan-row${plan.enabled ? "" : " paused"}` },
      el("div", { class: "plan-main" },
        el("div", { class: "plan-title" }, link(`#/plans/${plan.id}`, el("strong", { text: plan.name })), stateChip(plan.id),
          plan.problems && plan.problems.length ? el("span", { class: "badge bad", title: plan.problems.map(problemText).join("\n"), text: t("plan.has_problems") }) : null),
        el("p", { class: "muted small ellipsis" }, icon("folder"), planWhat(plan), " ", icon("arrow_right"), " ", icon("storage"), planWhere(plan))),
      el("div", { class: "plan-cell" }, el("span", { class: "label", text: t("plan.schedule") }), el("span", { text: plan.enabled ? schedule : t("plan.paused_short") })),
      el("div", { class: "plan-cell" }, el("span", { class: "label", text: t("plan.last") }), el("span", { title: when(info.last && info.last.ended), text: info.last ? relative(info.last.ended) : t("plan.never_run") })),
      el("div", { class: "plan-cell" }, el("span", { class: "label", text: t("plan.next") }), el("span", { title: when(info.next), text: info.next ? relative(info.next) : "—" })),
      el("div", { class: "plan-cell" }, el("span", { class: "label", text: t("plan.size") }), el("span", { text: bytes(board.size) })),
      el("div", { class: "plan-cell strip-cell" }, runStrip(board.recent)),
      el("div", { class: "plan-actions" },
        button(t("action.run_now"), () => queue(`/api/v1/plans/${plan.id}/run`), "secondary small", "play"),
        menu(t("action.more"), [
          [t("action.open"), "eye", () => go(`plans/${plan.id}`)],
          [t("action.edit"), "edit", () => editPlanPanel(plan)],
          plan.enabled ? [t("action.pause"), "pause", () => setEnabled(plan, false)] : [t("action.resume"), "play", () => setEnabled(plan, true)],
          [t("action.delete"), "trash", () => deletePlan(plan), "danger"],
        ])));
  });
  view.append(el("div", { class: "plan-list" }, rows));
};
