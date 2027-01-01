"use strict";

// The plans: one row each, with its state, what it backs up and where, its schedule, its
// last and next run, the strip of its last runs and its size; actions to run it now, pause
// it, edit or delete it. #/plans/new opens the editor of a new one, #/plans/import the import
// of a repository that is already there, #/plans/<id> the plan's page.

// ---------------------------
//   Pieces
// ---------------------------

// Where a plan backs up to: "storage / path", and its replicas.
function planWhere(plan) {
  const storage = storageOf(plan.storage);
  const main = `${storage ? storage.name : plan.storage} / ${plan.path}`;
  return plan.replicas.length ? `${main} ${t("plan.and_replicas", { count: plan.replicas.length })}` : main;
}

// What a plan backs up, short; with short, each path to its last folders.
function planWhat(plan, short = false) {
  if (dumpsDatabase(plan)) return databaseText(plan);
  if (plan.source) return sourceText(plan);
  if ((plan.containers || []).length) return containersText(plan, true);
  if (!plan.paths.length) return "—";
  const paths = short ? plan.paths.map((p) => shortPath(p)) : plan.paths;
  return paths.length > 2 ? `${paths.slice(0, 2).join(", ")} ${t("plan.and_more", { count: paths.length - 2 })}` : paths.join(", ");
}

// The state chip of a plan, from the dashboard; a dot beats in it while one of the plan's
// operations runs.
function stateChip(id) {
  const state = boardPlan(id).state || "never";
  const running = ((STATE.status && STATE.status.operations) || []).some((op) => op.plan === id && op.status === "running");
  return el("span", { class: `state ${state}${running ? " busy" : ""}`, title: running ? t("status.running") : null, text: t(`plan_state.${state}`) });
}

// Pause a plan or let its schedule run again, and change nothing else of it: the answer.
function pausePlan(id, enabled) {
  return api("POST", `/api/v1/plans/${id}/${enabled ? "resume" : "pause"}`);
}

// Pause or resume a plan, and say so.
async function setEnabled(plan, enabled) {
  const answer = await pausePlan(plan.id, enabled);
  if (!answer.ok) {
    toast(errorText(answer.data), "error");
    return;
  }
  toast(enabled ? t("plan.resumed", { name: plan.name }) : t("plan.paused", { name: plan.name }), "ok");
  await refresh();
}

// Delete a plan after a confirmation (its backups stay in the storage, and so must their key somewhere).
async function deletePlan(plan) {
  const runs = ((STATE.status && STATE.status.operations) || []).some((op) => op.plan === plan.id && op.kind !== "restore");
  const ownKey = plan.own_key || (plan.replicas || []).some((replica) => replica.own_key);
  const text = [t("plan.delete_text"), ownKey ? t("key.goes") : "", runs ? t("plan.delete_running") : ""].filter(Boolean).join(" ");
  if (!(await confirmDialog(t("plan.delete_title", { name: plan.name }), text, t("action.delete"), true))) return false;
  const answer = await api("DELETE", `/api/v1/plans/${plan.id}`);
  if (!answer.ok) {
    toast(errorText(answer.data), "error");
    return false;
  }
  toast(t("plan.deleted", { name: plan.name }), "ok");
  await refresh();
  return true;
}

// How far under its button a menu opens (px), and how close to the edge of the screen it comes.
const MENU_GAP = 4;

// Put a menu that just opened by its button: under it, or over it when there is no room below;
// its end on the button's.
function placeMenu(list, by) {
  const at = by.getBoundingClientRect();
  const page = document.documentElement;
  const below = at.bottom + MENU_GAP;
  const top = below + list.offsetHeight + MENU_GAP <= page.clientHeight ? below : at.top - MENU_GAP - list.offsetHeight;
  list.style.top = `${Math.max(MENU_GAP, top)}px`;
  list.style.insetInlineEnd = `${Math.max(MENU_GAP, page.dir === "rtl" ? at.left : page.clientWidth - at.right)}px`;
}

// A menu button: items [[label, icon, action, class]]. The list is a popover: it shows over
// everything, a toast too, and the browser closes it on Escape, on a click elsewhere and when
// another opens.
function menu(label, items) {
  // An item left out is null.
  const list = el("div", { class: "menu-list", role: "menu", popover: "auto", "aria-label": label }, items.filter(Boolean).map(([text, iconName, action, cls]) =>
    el("button", { type: "button", role: "menuitem", class: cls || "", onclick: () => {
      list.hidePopover();
      action();
    } }, icon(iconName), text)));
  const opener = iconButton("more", label, null, "ghost");
  opener.popoverTargetElement = list;
  opener.setAttribute("aria-haspopup", "menu");
  opener.setAttribute("aria-expanded", "false");
  // It stays by its button when the page scrolls or changes size, until the button is out of sight.
  const follow = () => {
    const at = opener.getBoundingClientRect();
    if (at.bottom < 0 || at.top > document.documentElement.clientHeight) list.hidePopover();
    else placeMenu(list, opener);
  };
  list.addEventListener("beforetoggle", (event) => {
    const open = event.newState === "open";
    opener.setAttribute("aria-expanded", String(open));
    // Before it is painted, once it has a size.
    if (open) requestAnimationFrame(follow);
    // (Captured: what scrolls may be a box of the page.)
    const listen = open ? "addEventListener" : "removeEventListener";
    window[listen]("scroll", follow, true);
    window[listen]("resize", follow);
  });
  // Closed: what the view held back meanwhile is drawn.
  list.addEventListener("toggle", (event) => event.newState === "closed" && redrawIfStale());
  // The arrows go from one item to the next, and from the button to the first or the last.
  const box = el("div", { class: "menu" }, opener, list);
  box.addEventListener("keydown", (event) => {
    const step = { ArrowDown: 1, ArrowUp: -1 }[event.key];
    if (!step || !list.matches(":popover-open")) return;
    event.preventDefault();
    const buttons = [...list.children];
    const from = Math.max(buttons.indexOf(document.activeElement), step < 0 ? 0 : -1);
    buttons.at((from + step) % buttons.length).focus();
  });
  return box;
}

// ---------------------------
//   Filter and order
// ---------------------------

// The orders of the list: [key, label key].
const PLAN_SORTS = [["name", "plan.sort_name"], ["state", "plan.sort_state"], ["last", "plan.sort_last"], ["next", "plan.sort_next"], ["size", "plan.sort_size"], ["tag", "plan.sort_tag"]];
// The states a plan can be in, worst first: the order of sorting by state.
const PLAN_STATES = ["damaged", "failing", "late", "never", "unproven", "behind", "warned", "ok", "manual", "off"];

// Whether a plan passes the filter: words in its name, paths, storage or tags; a state; a storage; a tag.
function planMatches(plan, filter) {
  const words = filter.text.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const storages = [plan.storage, ...plan.replicas.map((r) => r.storage)];
  const haystack = [plan.name, ...plan.paths, plan.source ? sourceText(plan) : "", dumpsDatabase(plan) ? databaseText(plan) : "", ...storages.map((id) => (storageOf(id) || {}).name || id), plan.path, ...(plan.tags || [])].join("\n").toLowerCase();
  if (!words.every((w) => haystack.includes(w))) return false;
  if (filter.state && (boardPlan(plan.id).state || "never") !== filter.state) return false;
  if (filter.tag && !(plan.tags || []).includes(filter.tag)) return false;
  return !filter.storage || storages.includes(filter.storage);
}

// Every tag of the plans, in order.
function planTags() {
  return [...new Set(STATE.config.plans.flatMap((p) => p.tags || []))].sort((a, b) => a.localeCompare(b, I18N.locale));
}

// The plans in an order: by name, by state (worst first), by last backup (newest first),
// by next run (soonest first), by size (largest first); ties by name.
function sortPlans(plans, sort) {
  const key = {
    name: () => 0,
    state: (p) => PLAN_STATES.indexOf(boardPlan(p.id).state || "never"),
    last: (p) => -(((statusPlan(p.id).last || {}).ended) || 0),
    next: (p) => statusPlan(p.id).next || Infinity,
    size: (p) => -(boardPlan(p.id).size || 0),
  }[sort] || (() => 0);
  return [...plans].sort((a, b) => key(a) - key(b) || a.name.localeCompare(b.name, I18N.locale));
}

// The bar over the list: search, state, storage, order; each change redraws the rows.
function planTools(draw, count) {
  const filter = STATE.planFilter;
  const set = (name) => (e) => {
    filter[name] = e.target.value;
    draw();
  };
  const search = el("input", { type: "search", placeholder: t("plan.search"), "aria-label": t("plan.search"), spellcheck: "false", autocomplete: "off", oninput: set("text") });
  search.value = filter.text;
  const states = select([["", t("plan.all_states")], ...PLAN_STATES.map((s) => [s, t(`plan_state.${s}`)])], filter.state, { onchange: set("state"), "aria-label": t("plan.filter_state") });
  const storages = STATE.config.storages.length > 1
    ? select([["", t("plan.all_storages")], ...STATE.config.storages.map((s) => [s.id, s.name])], filter.storage, { onchange: set("storage"), "aria-label": t("plan.filter_storage") })
    : null;
  const tags = planTags();
  const tagSelect = tags.length && advancedMode()
    ? select([["", t("plan.all_tags")], ...tags.map((tag) => [tag, tag])], filter.tag, { onchange: set("tag"), "aria-label": t("plan.filter_tag") })
    : null;
  const sort = select(PLAN_SORTS.map(([k, label]) => [k, t(label)]), filter.sort, { onchange: set("sort"), "aria-label": t("plan.sort") });
  // Choose every plan shown at once (advanced mode, as choosing one).
  const all = advancedMode() && can("run")
    ? el("label", { class: "choose-all" }, el("input", { type: "checkbox", "aria-label": t("plan.choose_all"), onchange: (e) => {
      for (const plan of STATE.config.plans.filter((p) => planMatches(p, filter))) {
        if (e.target.checked) STATE.planChosen.add(plan.id);
        else STATE.planChosen.delete(plan.id);
      }
      draw();
    } }), el("span", { class: "small", text: t("plan.choose_all") }))
    : null;
  return el("div", { class: "list-tools" },
    all,
    el("label", { class: "search" }, icon("search"), search),
    states, storages, tagSelect,
    el("label", { class: "sort" }, icon("sort"), sort),
    count);
}

// The plans under a heading for each of their tags, by name; a plan with two tags shows
// under both, those without any last.
function byTag(plans) {
  const groups = planTags().map((tag) => [tag, plans.filter((p) => (p.tags || []).includes(tag))]);
  groups.push([t("plan.no_tag"), plans.filter((p) => !(p.tags || []).length)]);
  return groups.filter(([, list]) => list.length).flatMap(([tag, list]) => [
    el("h3", { class: "plan-group" }, icon("tag"), el("span", { text: tag }), el("small", { class: "muted", text: String(list.length) })),
    ...list.map(planRow),
  ]);
}

// ---------------------------
//   Rows
// ---------------------------

// A click on a row opens the plan, unless it lands on one of the row's own controls
// or ends a text selection. The keyboard reaches the plan through the name's link.
function openFromRow(plan) {
  return (e) => {
    if (e.button !== 0 || e.target.closest("a, button, input, select, [role=menu]")) return;
    if (String(window.getSelection())) return;
    go(`plans/${plan.id}`);
  };
}

// One plan as a row of the list; the whole row opens the plan.
function planRow(plan) {
  const info = statusPlan(plan.id);
  const board = boardPlan(plan.id);
  const schedule = plan.schedule ? describeSchedule(plan.schedule) : t("plan.manual");
  const chosen = STATE.planChosen.has(plan.id);
  // Choosing several plans at once is of advanced mode.
  return el("article", { class: `plan-row${plan.enabled ? "" : " paused"}${chosen ? " chosen" : ""}${advancedMode() ? "" : " no-pick"}`, onclick: openFromRow(plan) },
    advancedMode() && can("run") && el("input", { type: "checkbox", class: "plan-pick", checked: chosen, "aria-label": t("plan.choose", { name: plan.name }), onchange: (e) => {
      if (e.target.checked) STATE.planChosen.add(plan.id);
      else STATE.planChosen.delete(plan.id);
      e.target.closest(".plan-row").classList.toggle("chosen", e.target.checked);
      e.target.dispatchEvent(new CustomEvent("chosen", { bubbles: true }));
    } }),
    el("div", { class: "plan-main" },
      el("div", { class: "plan-title" }, link(`#/plans/${plan.id}`, el("strong", { text: plan.name })), stateChip(plan.id),
        // A tag shows only the plans that have it.
        ...(plan.tags || []).map((tag) => el("button", { type: "button", class: "tag", title: t("plan.only_tag", { tag }), text: tag, onclick: () => {
          STATE.planFilter.tag = tag;
          render();
        } })),
        fromFile("plans", plan.name) ? fromFileBadge() : null,
        plan.problems && plan.problems.length ? el("span", { class: "badge bad", title: plan.problems.map(problemText).join("\n"), text: t("plan.has_problems") }) : null,
        boardPlan(plan.id).rpo_met === false ? el("span", { class: "badge warn", title: t("plan.rpo_is", { rpo: rpoText(plan.rpo_hours) }), text: t("plan.rpo_missed_badge") }) : null),
      el("p", { class: "muted small ellipsis", title: `${planWhat(plan)} → ${planWhere(plan)}` }, icon("folder"), planWhat(plan, true), " ", icon("arrow_right"), " ", icon("storage"), planWhere(plan))),
    // When it runs next, and under it the schedule it follows.
    el("div", { class: "plan-cell" }, el("span", { class: "label", text: t("plan.next") }),
      el("span", { title: when(info.next), text: !plan.enabled ? t("plan.paused_short") : info.next ? soonText(info.next) : "—" }),
      plan.enabled ? el("span", { class: "muted small ellipsis", title: schedule, text: schedule }) : null),
    el("div", { class: "plan-cell" }, el("span", { class: "label", text: t("plan.last") }), watched(`plans:last:${plan.id}`, info.last && info.last.ended, ticking(el("span", { title: when(info.last && info.last.ended), text: info.last ? relative(info.last.ended) : t("plan.never_run") }), info.last && info.last.ended))),
    el("div", { class: "plan-cell" }, el("span", { class: "label", text: t("plan.size") }), watched(`plans:size:${plan.id}`, board.size, el("span", { text: bytes(board.size) }))),
    el("div", { class: "plan-cell strip-cell" }, runStrip(board.recent)),
    el("div", { class: "plan-actions" },
      can("run") ? button(t("action.run_now"), () => queue(`/api/v1/plans/${plan.id}/run`), "secondary small", "play") : null,
      menu(t("action.more"), [
        [t("action.open"), "eye", () => go(`plans/${plan.id}`)],
        // A plan of the file of configuration as code is changed there only; one like it is made
        // here as any other.
        ...(!can("admin") ? [] : fromFile("plans", plan.name) ? [[t("action.duplicate"), "copy", () => duplicatePlan(plan)]] : [
          [t("action.edit"), "edit", () => editPlanPanel(plan)],
          [t("action.duplicate"), "copy", () => duplicatePlan(plan)],
          plan.enabled ? [t("action.pause"), "pause", () => setEnabled(plan, false)] : [t("action.resume"), "play", () => setEnabled(plan, true)],
          [t("action.delete"), "trash", () => deletePlan(plan), "danger"],
        ]),
      ])));
}

// ---------------------------
//   Several at once
// ---------------------------

// Run action(plan) on each chosen plan, one after the other, then say how many it did.
async function onChosen(action, doneKey) {
  const plans = STATE.config.plans.filter((p) => STATE.planChosen.has(p.id));
  let done = 0;
  const failed = [];
  for (const plan of plans) {
    const answer = await action(plan);
    if (answer.ok) done += 1;
    else failed.push(`${plan.name}: ${errorText(answer.data)}`);
  }
  if (done) toast(t(doneKey, { count: done }), "ok");
  if (failed.length) toast(failed.join("\n"), "error");
  STATE.planChosen.clear();
  await refresh();
}

// The bar of the chosen plans: how many, back up, pause or resume them, or choose none.
function chosenBar(redraw) {
  const count = STATE.planChosen.size;
  const bar = el("div", { class: "chosen-bar", role: "toolbar", "aria-label": t("plan.chosen_actions") });
  bar.hidden = !count;
  if (!count) return bar;
  bar.append(...[
    el("strong", { text: t("plan.chosen", { count }) }),
    can("run") ? button(t("action.run_now"), () => onChosen((p) => api("POST", `/api/v1/plans/${p.id}/run`), "plan.chosen_queued"), "secondary small", "play") : null,
    can("run") ? button(t("action.verify_now"), () => onChosen((p) => api("POST", `/api/v1/repos/${p.id}/verify`), "plan.chosen_tested"), "secondary small", "restore") : null,
    can("admin") ? button(t("action.pause"), () => onChosen((p) => pausePlan(p.id, false), "plan.chosen_paused"), "secondary small", "pause") : null,
    can("admin") ? button(t("action.resume"), () => onChosen((p) => pausePlan(p.id, true), "plan.chosen_resumed"), "secondary small", "play") : null,
    el("span", { class: "spacer" }),
    button(t("action.choose_none"), () => {
      STATE.planChosen.clear();
      redraw();
    }, "link small"),
  ].filter(Boolean));
  return bar;
}

// The plans as a CSV file: one row each, what an audit or a spreadsheet wants.
function exportPlans() {
  const head = ["name", "state", "enabled", "tags", "paths", "storage", "repository_path", "replicas", "schedule", "schedule_words", "retention", "last_backup", "last_status", "next_run", "size_bytes", "restore_tested"];
  const iso = (seconds) => (seconds ? new Date(seconds * 1000).toISOString() : "");
  const rows = STATE.config.plans.map((plan) => {
    const info = statusPlan(plan.id);
    const board = boardPlan(plan.id);
    return [
      plan.name,
      board.state || "never",
      plan.enabled ? "yes" : "no",
      (plan.tags || []).join(" "),
      planWhat(plan),
      (storageOf(plan.storage) || {}).name || plan.storage,
      plan.path,
      plan.replicas.map((r) => `${(storageOf(r.storage) || {}).name || r.storage}:${r.path}`).join(" "),
      plan.schedule,
      plan.schedule ? describeSchedule(plan.schedule) : "",
      describeRetention(plan.retention, plan.forget),
      iso(info.last && info.last.ended),
      (info.last && info.last.status) || "",
      iso(info.next),
      board.size || "",
      iso(info.verified && info.verified.time),
    ];
  });
  saveFile(csvText([head, ...rows]), datedName("quickrest-plans", "csv"), "text/csv");
}

// ---------------------------
//   View
// ---------------------------

VIEWS.plans = async (view) => {
  const route = STATE.route;
  if (route.id === "new" && can("admin")) {
    await planEditorPage(view);
    return;
  }
  if (route.id === "import" && can("admin")) {
    await planImportPage(view);
    return;
  }
  if (route.id) {
    await planPage(view, route.id, route.tab);
    return;
  }
  const plans = STATE.config.plans;
  setHeader(t("nav.plans"), null,
    plans.length && advancedMode() ? button(t("action.export_csv"), exportPlans, "secondary", "download") : null,
    can("admin") && STATE.config.storages.length ? button(t("action.import_repository"), () => go("plans/import"), "secondary", "upload") : null,
    can("admin") ? button(t("action.new_plan"), () => go("plans/new"), "", "plus") : null);
  if (!plans.length) {
    view.append(card(null, null, STATE.config.storages.length
      ? empty("plans", t("plan.none"), can("admin") ? button(t("action.new_plan"), () => go("plans/new"), "", "plus") : null)
      : empty("storage", t("plan.storage_first"), can("admin") ? button(t("action.add_storage"), () => go("storages/new"), "", "plus") : null)));
    return;
  }
  const filter = STATE.planFilter;
  const list = el("div", { class: "plan-list" });
  const count = el("span", { class: "muted small" });
  let bar = el("div");
  // The chosen plans that no longer exist, or that the filter hides, are let go: an action
  // never reaches a plan not on screen. The bar follows the choice.
  const drawBar = () => {
    for (const id of STATE.planChosen) {
      const plan = planOf(id);
      if (!plan || !planMatches(plan, filter)) STATE.planChosen.delete(id);
    }
    const fresh = chosenBar(draw);
    bar.replaceWith(fresh);
    bar = fresh;
  };
  list.addEventListener("chosen", drawBar);
  // Draw the rows that pass the filter, in the chosen order.
  const draw = () => {
    seen = JSON.stringify([STATE.config.plans, STATE.status && STATE.status.plans, STATE.board && STATE.board.plans]);
    const shown = sortPlans(STATE.config.plans.filter((plan) => planMatches(plan, filter)), filter.sort);
    count.textContent = t(shown.length === STATE.config.plans.length ? "plan.count_all" : "plan.count_shown", { n: shown.length, total: STATE.config.plans.length });
    clear(list).append(...(shown.length ? (filter.sort === "tag" ? byTag(shown) : shown.map(planRow)) : [el("p", { class: "muted", text: t("plan.none_match") })]));
    drawBar();
  };
  // On each status the rows are drawn again only if a plan, its state or its runs changed.
  let seen = "";
  list.dataset.live = "1";
  list.refresh = () => {
    const now = JSON.stringify([STATE.config.plans, STATE.status && STATE.status.plans, STATE.board && STATE.board.plans]);
    if (now !== seen) draw();
  };
  view.append(planTools(draw, count), bar, list);
  draw();
};
