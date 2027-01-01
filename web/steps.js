"use strict";

// The extended log: what each operation did, step by step (steps.rs). That of one operation is in its details, those of all
// the operations of a plan are in the page of the plan.

// ---------------------------
//   Constants
// ---------------------------

// The lines read at a time, and when all of them are saved to a file.
const STEPS_PAGE = 200;
const STEPS_SAVED = 1000;
// The operations of a plan shown at a time.
const STEPS_OPERATIONS = 15;
// How often the new lines of an operation that runs are read.
const STEPS_EVERY_MS = 2000;
// How long one types before the lines are looked for.
const STEPS_TYPED_MS = 300;
// Who says a line, and how much of them is shown: the steps and what is worse, all, only what is worse.
const STEP_SOURCES = ["quickrest", "restic", "rclone", "hook"];
const STEP_LEVELS = ["step", "detail", "warning"];

// ---------------------------
//   Lines
// ---------------------------

// The address of a page of them, with what is chosen.
function stepsAddress(id, choice, more = {}) {
  const query = new URLSearchParams({ level: choice.level, limit: STEPS_PAGE, ...more });
  for (const key of ["source", "words"]) if (choice[key]) query.set(key, choice[key]);
  return `/api/v1/operations/${id}/steps?${query}`;
}

// A line: when, who says it, what. In the list of one day the time alone is enough; the day is a touch away.
function stepLine(step) {
  const at = new Date(step.at * 1000);
  return el("li", { class: `step ${step.level}` },
    el("time", { datetime: at.toISOString(), title: when(step.at), text: at.toLocaleTimeString(I18N.locale) }),
    el("span", { class: "step-source", text: t(`log.source_${step.source}`) }),
    el("span", { class: "step-text", text: step.text }));
}

// Whether an operation is queued or runs, as far as the page knows.
function stillRuns(id) {
  return ((STATE.status && STATE.status.operations) || []).some((op) => op.id === id);
}

// The lines of an operation, with what is chosen: the last ones, the older ones when one asks for them, and the new ones as
// they come while it runs. show() reads them, or only what is new when they are there already with the same choice.
function operationSteps(id, choice) {
  const list = el("ol", { class: "steps", tabindex: "0", "aria-label": t("steps.title") });
  const older = button(t("steps.older"), () => read("before"), "link small");
  const note = el("p", { class: "muted small" });
  const node = el("div", { class: "steps-box" }, older, list, note);
  let [first, last, asked, top, timer, chosen] = [0, 0, 0, 0, 0, ""];
  older.hidden = true;
  // Where one reads: a page that is drawn again loses it.
  list.addEventListener("scroll", () => (top = list.scrollTop));
  const read = async (side) => {
    const mine = side ? asked : ++asked;
    const answer = await api("GET", stepsAddress(id, choice, { before: { before: first }, after: { after: last } }[side]));
    // Another choice was made meanwhile.
    if (mine !== asked) return;
    if (!answer.ok) {
      note.textContent = errorText(answer.data);
      return;
    }
    const { more, levels } = answer.data;
    // Two may have asked for the same ones.
    const steps = answer.data.steps.filter((step) => (side === "after" ? step.id > last : side !== "before" || step.id < first));
    const atEnd = list.scrollTop + list.clientHeight >= list.scrollHeight - 20;
    const height = list.scrollHeight;
    if (!side) clear(list);
    list[side === "before" ? "prepend" : "append"](...steps.map(stepLine));
    if (steps.length) {
      if (side !== "after" || !first) first = steps[0].id;
      if (side !== "before") last = steps[steps.length - 1].id;
    }
    if (side !== "after") older.hidden = !more;
    const kept = Object.values(levels || {}).some(Boolean);
    list.hidden = !list.childElementCount;
    note.textContent = list.hidden ? t(kept ? "steps.none_shown" : stillRuns(id) ? "steps.none_yet" : "steps.none") : "";
    // What one reads stays where it is; who is at the end stays there.
    if (side === "before") list.scrollTop += list.scrollHeight - height;
    else if (!side || atEnd) list.scrollTop = list.scrollHeight;
    if (side === "after" && more) await read(side);
  };
  // Its new lines, and once more after its end: the last ones say how it went. Nobody sees them in a tab that is not shown.
  const follow = (ran) => {
    clearTimeout(timer);
    timer = setTimeout(async () => {
      if (!node.isConnected) return;
      const runs = stillRuns(id);
      if (!document.hidden && (ran || runs)) await read("after");
      if (runs || (document.hidden && ran)) follow(true);
    }, STEPS_EVERY_MS);
  };
  node.show = async () => {
    const same = chosen === JSON.stringify(choice);
    chosen = JSON.stringify(choice);
    if (same) list.scrollTop = top;
    await read(same ? "after" : "");
    follow(stillRuns(id));
  };
  return node;
}

// All the lines of an operation as text, in a file: for who is asked for help, or to look for something in them.
async function saveSteps(op) {
  const lines = [];
  for (let after = 0; ;) {
    const answer = await api("GET", stepsAddress(op.id, { level: "detail" }, { after, limit: STEPS_SAVED }));
    if (!answer.ok) {
      toast(errorText(answer.data), "error");
      return;
    }
    const { steps, more } = answer.data;
    lines.push(...steps.map((step) => `${new Date(step.at * 1000).toISOString()} ${step.source.padEnd(9)} ${step.level.padEnd(7)} ${step.text}`));
    if (!more) break;
    after = steps[steps.length - 1].id;
  }
  saveFile(`${lines.join("\n")}\n`, `quickrest-${op.kind}-${op.id}.txt`, "text/plain");
}

// What chooses among the lines: how much of them, who says them, a word in them. changed is called after each choice.
function stepsTools(choice, changed, ...more) {
  let typed = null;
  const words = textInput(choice.words, { type: "search", placeholder: t("log.filter"), "aria-label": t("log.filter"), oninput: () => {
    clearTimeout(typed);
    typed = setTimeout(() => {
      choice.words = words.value.trim();
      changed();
    }, STEPS_TYPED_MS);
  } });
  const levels = segmented(STEP_LEVELS.map((level) => [level, t(`steps.level_${level}`)]), choice.level, (level) => {
    choice.level = level;
    changed();
  });
  levels.setAttribute("aria-label", t("steps.level"));
  const source = select([["", t("log.all_sources")], ...STEP_SOURCES.map((one) => [one, t(`log.source_${one}`)])], choice.source, { "aria-label": t("log.source"), onchange: (e) => {
    choice.source = e.target.value;
    changed();
  } });
  return el("div", { class: "list-tools" }, el("label", { class: "search" }, icon("search"), words), levels, source, ...more);
}

// ---------------------------
//   One operation
// ---------------------------

// The extended log of an operation, folded: it is read when it is opened.
function stepsOf(op) {
  const choice = { level: "step", source: "", words: "" };
  const lines = operationSteps(op.id, choice);
  const box = el("details", {}, el("summary", { text: t("steps.title") }),
    el("div", { class: "stack" },
      el("p", { class: "muted small", text: t("steps.operation_help") }),
      stepsTools(choice, () => lines.show(), button(t("action.download"), () => saveSteps(op), "ghost small", "download")),
      lines));
  box.addEventListener("toggle", () => {
    if (box.open) lines.show();
  });
  return box;
}

// ---------------------------
//   A plan
// ---------------------------

// Whether rclone carries what a plan stores, or reads what it backs up: each of its requests can be in the log then.
function goesByRclone(plan) {
  const places = [plan.storage, plan.source, ...(plan.replicas || []).map((copy) => copy.storage)];
  return places.some((id) => (storageOf(id) || {}).kind === "rclone");
}

// The operations of a plan and of its repositories, newest first, each with its lines once it is opened. The newest is open at
// first, and so is each that runs. read(plan) brings what is new since: the page of a plan is drawn again whenever an
// operation starts or ends, and these are kept, for who reads them to stay where they are.
function planSteps() {
  const choice = { level: "step", source: "", words: "" };
  const shown = new Map();
  let plan = null;
  const list = el("div", { class: "steps-plan" }, loading());
  const tell = el("div");
  const older = button(t("steps.more"), () => read(Math.min(...shown.keys())), "secondary small");
  older.hidden = true;
  // Nothing of each request is there unless the plan asks for it: a choice of the advanced mode.
  const hint = () => {
    clear(tell);
    if (choice.level !== "detail" || plan.log_requests || !goesByRclone(plan) || !advancedMode() || !can("admin") || fromFile("plans", plan.name)) return;
    tell.append(el("div", { class: "hint" }, icon("info"), el("p", { class: "grow", text: t("steps.requests_off") }),
      button(t("action.edit_plan"), () => editPlanPanel(plan, "advanced"), "secondary small", "edit")));
  };
  const showOpen = () => {
    for (const { box, lines } of shown.values()) if (box.open) lines.show();
  };
  // An operation: how it went in a line, and under it its lines. draw(op) writes the first again.
  const row = (op) => {
    const lines = operationSteps(op.id, choice);
    const [line, why] = [el("summary"), el("p", { class: "small" })];
    const box = el("details", { class: "step-op" }, line,
      el("div", { class: "stack" }, why, lines,
        el("div", { class: "actions start" }, button(t("steps.details"), () => showOperation(op.id), "link small"), button(t("action.download"), () => saveSteps(op), "link small"))));
    const draw = (now) => {
      const took = now.started && now.ended ? ` · ${duration(now.ended - now.started)}` : "";
      clear(line).append(statusBadge(now.status), el("strong", { text: `${t(`kind.${now.kind}`)} #${now.id}` }), el("span", { class: "muted small", text: `${when(now.started || now.queued)}${took}` }));
      why.textContent = (now.status !== "success" && now.error) || "";
      why.hidden = !why.textContent;
    };
    box.addEventListener("toggle", () => {
      if (box.open) lines.show();
    });
    draw(op);
    shown.set(op.id, { box, lines, draw });
    return box;
  };
  // The newest, or those before one.
  const read = async (before) => {
    const answer = await api("GET", operationsAddress({ plan: plan.id }, { all: 1, limit: STEPS_OPERATIONS + 1, ...(before ? { before } : {}) }));
    if (!answer.ok) {
      clear(tell).append(el("p", { class: "error", text: errorText(answer.data) }));
      return;
    }
    const ops = answer.data.slice(0, STEPS_OPERATIONS);
    // None that is there already: some between them are not known, and it begins again.
    if (!before && !ops.some((op) => shown.has(op.id))) {
      shown.clear();
      clear(list);
    }
    const anew = !shown.size;
    if (before || anew) older.hidden = answer.data.length <= STEPS_OPERATIONS;
    const isNew = ops.filter((op) => !shown.has(op.id));
    for (const op of ops) if (shown.has(op.id)) shown.get(op.id).draw(op);
    list[before || anew ? "append" : "prepend"](...isNew.map(row));
    if (!shown.size) list.append(empty("activity", t("operation.none")));
    for (const op of isNew) if (stillRuns(op.id) || (anew && op === ops[0])) shown.get(op.id).box.open = true;
  };
  const again = () => {
    hint();
    showOpen();
  };
  const node = el("div", {}, el("p", { class: "muted small steps-help", text: t("steps.help") }), stepsTools(choice, again), tell, list, older);
  return {
    node,
    read: async (now) => {
      plan = now;
      again();
      await read(0);
    },
  };
}

// The page's Log of a plan.
async function stepsPane(pane, plan) {
  const kept = placeOf("steps", planSteps);
  pane.append(kept.node);
  // The pane is put in the page right after this: only there a list has a place to go back to.
  await null;
  await kept.read(plan);
}
