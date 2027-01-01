"use strict";

// The parts of a plan as the editor shows them (editor.js): what is backed up, where it goes,
// when, how long it is kept, its maintenance and the rest. Each part is made from the draft
// and changes it in place. Of each: its fields, what it is now in a few words (the list beside
// it, which is the plan's summary too), and what it still misses.

// ---------------------------
//   Folder pickers
// ---------------------------

// A dialog to pick a folder: list(path) gives { path, folders, repo }; onpick gets the path.
async function folderDialog(title, start, list, onpick, join) {
  const show = async (path) => {
    const still = stillHere();
    const answer = await list(path);
    if (!still(answer)) return;
    if (!answer.ok) {
      toast(errorText(answer.data), "error");
      return;
    }
    const here = answer.data.path;
    const parent = here && here !== "/" ? here.replace(/\/?[^/]+\/?$/, "") : null;
    const rows = el("ul", { class: "folders" },
      here ? el("li", {}, button("..", () => show(parent || ""), "link", "arrow_left")) : null,
      answer.data.folders.map((name) => el("li", {}, button(name, () => show(join(here, name)), "link", "folder"))));
    openDialog(title, el("div", { class: "stack" },
      el("p", { class: "mono small", text: here || "/" }),
      answer.data.repo ? banner("info", t("plan.repo_here")) : null,
      answer.data.folders.length ? rows : el("p", { class: "muted", text: t("plan.no_folders") }),
      answer.data.truncated ? el("p", { class: "warning small", text: t("plan.folders_truncated") }) : null,
      el("div", { class: "actions" },
        button(t("action.cancel"), closeDialog, "secondary"),
        here ? button(t("action.choose_folder"), () => {
          closeDialog();
          onpick(here);
        }) : null)));
  };
  await show(start);
}

// Pick a folder inside a storage.
function pickStoragePath(storage, start, onpick) {
  return folderDialog(t("plan.pick_path"), start, (path) => api("GET", `/api/v1/storages/${storage}/folders?path=${encodeURIComponent(path)}`), onpick, (here, name) => (here ? `${here}/${name}` : name));
}

// ---------------------------
//   Pieces of a part
// ---------------------------

// One maintenance task in a line: its name, its schedule in words with what it does each
// time (detail(), redrawn at each change), and a button that opens the picker and the
// task's other controls (what a check reads), which most plans keep. name is its field.
function maintenanceTask(name, title, help, expression, onchange, extra = null, detail = () => "") {
  let cron = expression;
  const words = el("span", { class: "muted" });
  const draw = () => {
    const extraText = detail();
    words.textContent = extraText ? `${describeSchedule(cron)} · ${extraText}` : describeSchedule(cron);
  };
  const picker = schedulePicker(expression, true, (value) => {
    cron = value;
    onchange(value);
    draw();
  });
  const body = el("div", { class: "task-body stack" }, picker, extra);
  body.hidden = true;
  for (const kind of ["input", "change"]) body.addEventListener(kind, () => requestAnimationFrame(draw));
  const change = button(t("action.change"), () => {
    body.hidden = !body.hidden;
    change.setAttribute("aria-expanded", String(!body.hidden));
  }, "secondary small", "calendar");
  change.setAttribute("aria-expanded", "false");
  draw();
  // The task's own error first: its field's problems are looked for in the first one.
  return named(name, el("section", { class: "task" },
    el("div", { class: "task-head" },
      el("div", { class: "task-text" }, el("strong", { text: title }), words, el("small", { class: "muted", text: help })),
      change),
    el("small", { class: "field-error", role: "alert" }),
    body));
}

// What each check reads, in a few words.
function checkSubsetText(subset) {
  const preset = CHECK_SUBSETS.find(([value]) => value === subset);
  if (preset) return t(preset[1], preset[2] || {});
  return /%$/.test(subset) ? t("plan.check_percent", { n: parseFloat(subset) }) : subset;
}

// The presets of how much data a check reads: [value, label key, parameters].
const CHECK_SUBSETS = [["", "plan.check_structure"], ["*/12", "plan.check_rotating", { n: 12 }], ["*/4", "plan.check_rotating", { n: 4 }], ["10%", "plan.check_percent", { n: 10 }], ["100%", "plan.check_all"]];

// How much data each check reads: a preset, or a percentage typed by hand.
function checkSubsetField(draft) {
  const options = CHECK_SUBSETS.map(([value, key, params]) => [value, t(key, params || {})]);
  const preset = options.some(([v]) => v === draft.check_subset);
  const ownPercent = !preset && /%$/.test(draft.check_subset);
  if (!preset && !ownPercent) options.push([draft.check_subset, draft.check_subset]);
  options.push(["custom", t("plan.check_custom")]);
  const percent = numberInput(ownPercent ? parseFloat(draft.check_subset) : 5, 0.1, 100, { step: "any", "aria-label": t("plan.check_custom_percent") });
  const percentBox = el("span", { class: "percent-field" }, percent, el("span", { text: "%" }));
  percentBox.hidden = !ownPercent;
  const choice = select(options, ownPercent ? "custom" : draft.check_subset, { onchange: (e) => {
    percentBox.hidden = e.target.value !== "custom";
    draft.check_subset = e.target.value === "custom" ? `${percent.value}%` : e.target.value;
  } });
  percent.addEventListener("input", () => (draft.check_subset = `${percent.value}%`));
  return named("check_subset", field(t("plan.check_subset"), el("div", { class: "subset-fields" }, choice, percentBox), t("plan.check_subset_help")));
}

// The most a prune rewrites in one run, in GiB (0: no limit); what is left waits for the next prune.
function pruneBudgetField(draft) {
  const budget = numberInput(draft.prune_budget || "", 0, 100000, { placeholder: t("plan.prune_budget_none"),
    oninput: (e) => (draft.prune_budget = Number(e.target.value) || 0) });
  return named("prune_budget", field(t("plan.prune_budget"), budget, t("plan.prune_budget_help")));
}

// The databases that the containers of a runtime are known to run, to choose one from; pick(one)
// follows a click. Nothing where none is known: its name can be typed.
function databaseChips(pick) {
  const node = el("div", { class: "chips", hidden: true });
  node.show = async (runtime, name) => {
    if (runtime && !STATE.containers) await loadContainers();
    const known = knownContainers().filter((one) => one.runtime === runtime && one.database);
    clear(node).append(...known.map((one) => el("button", { type: "button", class: `chip${one.name === name ? " on" : ""}`, "aria-pressed": String(one.name === name), title: one.image, onclick: () => pick(one) },
      one.name, el("span", { class: "chip-size", text: DB_KINDS[one.database.kind] }))));
    node.hidden = !known.length;
  };
  return node;
}

// The database a plan dumps: which, where it runs, and how the dump logs in. Each field
// edits draft.database; the password goes as draft.db_password when typed, "" when removed.
// again() makes the part anew, from another database.
function databaseSourcePart(draft, again) {
  const db = draft.database;
  const text = (key, attrs = {}) => textInput(db[key] || "", { class: "mono", spellcheck: "false", ...attrs, oninput: (e) => {
    db[key] = e.target.value.trim();
    drawFile();
  } });
  const file = el("p", { class: "muted small" });
  const drawFile = () => (file.textContent = t("db.file", { file: dumpFileName(db) }));
  const container = text("container", { placeholder: "postgres-1" });
  const containerField = named("database.container", field(t("db.container"), container, t("db.container_help")));
  // What is known of the containers fills the fields: which database it is, and its user.
  const known = databaseChips((one) => {
    draft.database = databaseOf(one);
    again();
  });
  container.after(known);
  const drawKnown = () => known.show(db.runtime, db.container).then(drawPassword);
  container.addEventListener("input", () => drawKnown());
  const osUser = text("os_user", { placeholder: "postgres" });
  const osUserField = named("database.os_user", field(t("db.os_user"), osUser, t("db.os_user_help")));
  // MySQL and MariaDB keep the scheduler's events apart from the rest: dumped when asked.
  const events = named("database.events", toggle(t("db.events"), db.events, t("db.events_help"), (e) => (db.events = e.target.checked)));
  const drawEvents = () => {
    events.hidden = db.kind === "postgresql";
    if (events.hidden) {
      db.events = false;
      events.input.checked = false;
    }
  };
  // Where this install cannot run a dump inside a Podman container (the service's sandbox),
  // choosing it says why: the plan would not save.
  const podmanProblem = el("p", { class: "error small", text: STATE.config.podman_problem ? t(`error.${STATE.config.podman_problem}`) : "" });
  const drawWhere = () => {
    containerField.hidden = !db.runtime;
    drawKnown();
    podmanProblem.hidden = db.runtime !== "podman" || !STATE.config.podman_problem;
  };
  const kind = segmented(Object.entries(DB_KINDS), db.kind, (value) => {
    db.kind = value;
    // PostgreSQL lets its own user in without a password; the others need a login.
    if (value !== "postgresql" && db.os_user === "postgres") {
      db.os_user = "";
      osUser.value = "";
    }
    drawEvents();
    drawFile();
  });
  const runtime = segmented([["", t("db.runtime_here")], ["docker", "Docker"], ["podman", "Podman"]], db.runtime || "", (value) => {
    db.runtime = value;
    if (!value) db.container = "";
    container.value = db.container;
    drawWhere();
    drawFile();
  });
  const password = secretField(t("db.password"), draft.db_password_set, { help: t("db.password_help"), removed: draft.db_password === "", onchange: (value) => (draft.db_password = value) });
  // Where the container has it, for who has to type it: MySQL lets nobody in without one.
  const given = el("small", { class: "warning", role: "status", hidden: true });
  const drawPassword = () => {
    const one = knownContainers().find((other) => other.runtime === db.runtime && other.name === db.container);
    const name = one && one.database && one.database.kind === db.kind ? one.database.password : "";
    given.textContent = name ? t("db.password_given", { container: db.container, name }) : "";
    given.hidden = !name;
    if (name && !draft.db_password_set) login.open = true;
  };
  password.querySelector(".field-error").before(given);
  const port = numberInput(db.port || "", 0, 65535, { placeholder: db.kind === "postgresql" ? "5432" : "3306", oninput: (e) => (db.port = Number(e.target.value) || 0) });
  const login = more(t("db.login"), t("db.login_help"),
    el("div", { class: "grid-fields" },
      named("database.user", field(t("db.user"), text("user"), t("db.user_help"))),
      named("db_password", password),
      named("database.host", field(t("db.host"), text("host", { placeholder: "127.0.0.1" }), t("db.host_help"))),
      named("database.port", field(t("db.port"), port)),
      osUserField));
  const node = el("div", { class: "stack" },
    named("database.kind", field(t("db.kind"), kind)),
    named("database.runtime", field(t("db.runtime"), runtime, t("db.runtime_help"))),
    podmanProblem,
    containerField,
    named("database.name", field(t("db.name"), text("name", { placeholder: t("db.all") }), t("db.name_help"))),
    file,
    events,
    login);
  drawWhere();
  drawEvents();
  drawFile();
  return node;
}

// Whether a repository is known to answer at place, a plan or a replica as it is written: the
// one the import page just opened, or the saved one, whose last test went well.
function repoAnswers(place) {
  const there = (other) => Boolean(other) && other.storage === place.storage && other.path === place.path;
  if (there(place.imported)) return true;
  const repo = (STATE.config.repos || []).find((r) => r.id === place.id);
  if (!repo || !repo.tested || repo.tested.state !== "ok") return false;
  return there((STATE.config.plans || []).flatMap((p) => [p, ...(p.replicas || [])]).find((p) => p.id === place.id));
}

// The line under a folder in a storage, for the plan or the replica place ({storage, path}),
// when a REST server may not take an address with that many folders; draw() follows a change.
// Nothing where a repository answers already: a proxy before the server takes folders away.
function restDepthNote(place) {
  const node = el("p", { class: "warning small", role: "status" });
  const draw = () => {
    node.textContent = repoAnswers(place) ? "" : restDepthText(place.storage, place.path);
    node.hidden = !node.textContent;
  };
  draw();
  return { node, draw };
}

// ---------------------------
//   What
// ---------------------------

// Whether a draft backs up every folder of a template that this machine may back up.
function templateOn(draft, template) {
  const allowed = foldersOf(template).filter(allowedPath);
  return allowed.length > 0 && allowed.every((path) => draft.paths.includes(path));
}

// Add a template to a draft or, when it is there, take it out. Nothing written by hand is lost:
// its folders and what it leaves out go beside those there, and only what it brought goes
// again; its schedule and retention are proposed, while nobody chose others.
function toggleTemplate(draft, template) {
  const [key, , values] = template;
  const allowed = foldersOf(template).filter(allowedPath);
  if (templateOn(draft, template)) {
    const brought = draft.brought[key] || [];
    draft.paths = draft.paths.filter((path) => !allowed.includes(path));
    draft.excludes = draft.excludes.filter((pattern) => !brought.includes(pattern));
    delete draft.brought[key];
  } else {
    draft.brought[key] = values.excludes.filter((pattern) => !draft.excludes.includes(pattern));
    draft.paths = [...draft.paths, ...allowed.filter((path) => !draft.paths.includes(path))];
    draft.excludes = [...draft.excludes, ...draft.brought[key]];
  }
  const from = PLAN_TEMPLATES.find((other) => templateOn(draft, other));
  const proposed = from ? from[2] : newPlanDocument();
  for (const name of ["schedule", "retention"]) {
    if (JSON.stringify(draft[name]) !== JSON.stringify(draft.proposed[name])) continue;
    draft[name] = structuredClone(proposed[name]);
    draft.proposed[name] = structuredClone(proposed[name]);
  }
}

// The templates to start from, a chip each, on while its folders are in the draft. One that
// this machine may not back up says which folders it needs. onpick runs after each click.
function templateChips(draft, onpick) {
  const box = el("div", { class: "chips", role: "group", "aria-label": t("template.title") });
  const said = el("p", { class: "muted small", role: "status" });
  const draw = () => {
    clear(box).append(...planTemplates().map((template) => {
      const [key, iconName, values] = template;
      const allowed = foldersOf(template).some(allowedPath);
      const on = templateOn(draft, template);
      const needs = t(STATE.config.roots.usual ? "template.not_given" : "template.not_allowed", { paths: values.paths.join(", "), line: `${values.paths[0]}:/source${values.paths[0]}:ro` });
      return el("button", { type: "button", class: `chip${on ? " on" : ""}`, "aria-pressed": String(on), "aria-disabled": allowed ? null : "true", title: allowed ? t(`template.${key}_help`) : needs, onclick: () => {
        if (allowed) toggleTemplate(draft, template);
        said.textContent = !allowed ? `${t(`template.${key}`)}: ${needs}` : templateOn(draft, template) ? t(`template.${key}_help`) : "";
        onpick();
      } }, icon(iconName), t(`template.${key}`));
    }));
  };
  draw();
  return { node: el("div", { class: "field wide" }, el("span", { text: t("template.title") }), box, said), draw };
}

// What is backed up: folders of this machine, those of its containers, a folder of a storage or a
// database, then what is left out of them.
function whatPart(draft, ctx) {
  // The folders are one list, as text; the tree opens on demand and writes the same list, and
  // so do the templates. The presets and the filters edit the draft too: each redraws the others.
  const sources = listInput(draft.paths, { class: "mono", rows: 3, placeholder: (STATE.config.roots.backup[0] || "/data") + "/…", oninput: () => {
    draft.paths = sources.values();
    synced(sources);
  } });
  // The folders left out inside the chosen ones, in a line under the list: the tree's unticks.
  const leftOut = el("p", { class: "muted small" });
  const drawLeftOut = () => {
    const out = draft.excludes.map(exactPath).filter(Boolean);
    leftOut.textContent = out.length ? t("plan.left_out_inside", { paths: out.join(", ") }) : "";
    leftOut.hidden = !out.length;
  };
  // The tree in the dialog, made again at each opening from the draft as it is.
  const browse = button(t("action.browse_folders"), () => {
    const tree = sourceTree(draft, () => synced());
    openDialog(t("plan.browse_title"), el("div", { class: "stack" },
      el("p", { class: "muted small", text: t("plan.tree_help") }),
      tree,
      el("div", { class: "actions" }, button(t("action.done"), closeDialog))), () => synced());
  }, "secondary small", "folder");
  browse.disabled = !STATE.config.roots.backup.length;
  const excludes = listInput(draft.excludes, { class: "mono", placeholder: "*.tmp\n**/node_modules", oninput: () => {
    draft.excludes = excludes.values();
    synced(excludes);
  } });
  const iexcludes = listInput(draft.iexcludes, { class: "mono", placeholder: "*.bak", oninput: () => (draft.iexcludes = iexcludes.values()) });
  const larger = textInput(draft.exclude_larger_than, { class: "mono", placeholder: "2G", oninput: (e) => (draft.exclude_larger_than = e.target.value.trim()) });
  // The presets: a click adds a preset's patterns to the list, or takes them all away. Once the
  // folders are counted, each says how much of them it is.
  const presets = el("div", { class: "chips", role: "group", "aria-label": t("plan.presets") });
  const drawPresets = () => {
    clear(presets).append(...EXCLUDE_PRESETS.map(([key, patterns]) => {
      const on = patterns.every((pattern) => draft.excludes.includes(pattern));
      const size = ctx.count.size(key);
      return el("button", { type: "button", class: `chip${on ? " on" : ""}`, "aria-pressed": String(on), title: patterns.join("\n"), onclick: () => {
        draft.excludes = on ? draft.excludes.filter((e) => !patterns.includes(e)) : [...draft.excludes, ...patterns.filter((pattern) => !draft.excludes.includes(pattern))];
        synced();
      } }, t(`plan.preset_${key}`), size ? el("span", { class: "chip-size", text: bytes(size) }) : null);
    }));
  };
  // The list of the containers, once it was opened.
  let containers = null;
  const templates = ctx.fresh && !draft.like && planTemplates().some((template) => foldersOf(template).some(allowedPath)) ? templateChips(draft, () => {
    synced();
    ctx.remake("when", "retention");
  }) : null;
  // After a change in one place: the others show it.
  const synced = (from = null) => {
    if (from !== sources) sources.value = draft.paths.join("\n");
    if (containers) containers.redraw();
    if (from !== excludes) excludes.value = draft.excludes.join("\n");
    drawLeftOut();
    drawPresets();
    // Not at each letter: half a path is outside of everything.
    clearTimeout(letInAfter);
    letInAfter = setTimeout(drawLetIn, COUNT_AFTER_MS);
    if (templates) templates.draw();
    filters.redraw();
    ctx.changed();
  };
  // Snapshots of the filesystem: offered where BACKUP_ROOTS has ZFS or btrfs, or once set.
  // Where this install cannot take or use one (the service's sandbox, a container), the
  // switch says what is missing and cannot be turned on: only off, if it was on. Basic mode
  // leaves out a switch that could not be turned on.
  const snapshotProblem = STATE.config.snapshots_problem ? t(`error.${STATE.config.snapshots_problem}`) : "";
  const snapshotToggle = (STATE.config.snapshots_possible && (advancedMode() || !snapshotProblem)) || draft.fs_snapshot
    ? named("fs_snapshot", toggle(t("plan.fs_snapshot"), draft.fs_snapshot, snapshotProblem || t("plan.fs_snapshot_help"), (e) => (draft.fs_snapshot = e.target.checked)))
    : null;
  if (snapshotToggle && snapshotProblem && !draft.fs_snapshot) snapshotToggle.input.disabled = true;
  // The list labeled as a field, the button and the line of what is left out under it.
  const roots = rootsHere().join(", ");
  const pathsHelp = () => nothingThere() || t(!roots ? "check.roots_unset" : mode === "containers" ? "containers.paths_help" : "plan.paths_help", { roots, name: "BACKUP_ROOTS" });
  const pathsField = named("paths", field(t("plan.paths"), sources, " ", true));
  const pathsNote = pathsField.querySelector("small.muted");
  // Folders that may not be backed up, once they are written: how to let them be. One that a container was
  // given under another path is to be written so.
  const letIn = el("div", { class: "stack", "aria-live": "polite" });
  let letInAfter = 0;
  const drawLetIn = () => {
    const plain = (path) => path.replace(/^(.+?)\/+$/, "$1");
    const outside = roots ? draft.paths.map(plain).filter((path) => path.startsWith("/") && !allowedPath(path)) : [];
    const [given, others] = [outside.filter(givenAt), outside.filter((path) => !givenAt(path))];
    clear(letIn).append(...[
      given.length ? banner("info", t("plan.given_at", { paths: given.join(", "), inside: given.map(givenAt).join(", ") }), button(t("plan.write_so"), () => {
        draft.paths = [...new Set(draft.paths.map((path) => (given.includes(plain(path)) ? givenAt(plain(path)) : path)))];
        synced();
        drawLetIn();
      }, "secondary small")) : null,
      others.length ? letBackUp(others) : null,
    ].filter(Boolean));
  };
  sources.after(el("div", { class: "actions start" }, browse), leftOut);
  const localPart = el("div", { class: "stack" }, pathsField, letIn, templates && templates.node, ctx.count.node);
  // Filters choose among files: a dump has none. Basic mode keeps the patterns and the caches;
  // the rarer filters only once set. Folded, they say what is set.
  const filters = moreSet(t("plan.more_filters"), t(advancedMode() ? "plan.more_filters_help" : "plan.more_filters_help_basic"),
    () => {
      const patterns = draft.excludes.length + draft.iexcludes.length;
      return [
        patterns ? t("plan.patterns", { count: patterns, n: number(patterns) }) : null,
        draft.exclude_larger_than ? t("plan.larger_than", { size: draft.exclude_larger_than }) : null,
        draft.one_file_system ? t("plan.one_file_system_short") : null,
        draft.exclude_caches ? null : t("plan.caches_taken"),
      ].filter(Boolean).join(" · ");
    },
    named("excludes", field(t("plan.excludes"), excludes, t("plan.excludes_help"), true)),
    shownOption(!draft.iexcludes.length) && named("iexcludes", field(t("plan.iexcludes"), iexcludes, t("plan.iexcludes_help"), true)),
    shownOption(!draft.exclude_larger_than) && named("exclude_larger_than", field(t("plan.exclude_larger_than"), larger, t("plan.exclude_larger_than_help"))),
    toggle(t("plan.exclude_caches"), draft.exclude_caches, t("plan.exclude_caches_help"), (e) => (draft.exclude_caches = e.target.checked)),
    shownOption(!draft.one_file_system) && toggle(t("plan.one_file_system"), draft.one_file_system, t("plan.one_file_system_help"), (e) => {
      draft.one_file_system = e.target.checked;
      synced();
    }));
  const presetPart = el("div", { class: "field wide" }, el("span", { text: t("plan.presets") }), presets, el("small", { class: "muted", text: t("plan.presets_help") }));
  const containersPart = el("div");
  const storagePart = el("div");
  const databasePart = el("div");
  // The sources keep their own choices, so going from one to another loses nothing. The choice is
  // a property the document sent leaves out (draftOf): the core reads source. The containers are
  // another way to the same list of folders, this machine's.
  let mode = dumpsDatabase(draft) ? "database" : draft.source ? "storage" : draft.containers.length ? "containers" : "local";
  let lastSource = draft.source || (sourceStorages()[0] || {}).id || "";
  let lastDatabase = dumpsDatabase(draft) ? { ...draft.database } : { kind: "postgresql", runtime: "", container: "", host: "", port: 0, user: "", name: "", os_user: "postgres", events: false };
  const kindHelp = el("p", { class: "muted small" });
  const drawKind = () => {
    const here = ["local", "containers"].includes(mode);
    kindHelp.textContent = mode === "local" ? "" : t(`source.${mode}_help`);
    kindHelp.hidden = mode === "local";
    containersPart.hidden = mode !== "containers";
    pathsNote.textContent = pathsHelp();
    localPart.hidden = !here;
    if (templates) templates.node.hidden = mode !== "local";
    storagePart.hidden = mode !== "storage";
    databasePart.hidden = mode !== "database";
    filters.hidden = mode === "database";
    presetPart.hidden = mode === "database";
    if (snapshotToggle) snapshotToggle.hidden = !here;
    if (mode === "containers" && !containers) {
      containers = containerChoice(draft, synced, ctx.fresh ? dump : null);
      containersPart.append(containers);
    }
    if (mode === "storage" && !storagePart.childElementCount) storagePart.append(storageSourcePart(draft));
    if (mode === "database" && !databasePart.childElementCount) databasePart.append(databaseSourcePart(draft, () => {
      clear(databasePart);
      drawKind();
      ctx.changed();
    }));
  };
  // The dump of a container's database, in the place of the containers.
  const dump = (one) => {
    lastDatabase = databaseOf(one);
    kinds.choose("database");
    ctx.changed();
  };
  const kinds = segmented([["local", t("source.local")], ["containers", t("source.containers")], ["storage", t("source.storage")], ["database", t("source.database")]], mode, (key) => {
    if (mode === key) return;
    if (draft.source) lastSource = draft.source;
    if (dumpsDatabase(draft)) lastDatabase = { ...draft.database };
    mode = key;
    draft.from_storage = key === "storage";
    draft.source = key === "storage" ? lastSource : "";
    draft.database = key === "database" ? { ...lastDatabase } : { kind: "" };
    clear(databasePart);
    drawKind();
  });
  kinds.setAttribute("aria-label", t("source.title"));
  kinds.classList.add("fill");
  drawLeftOut();
  drawPresets();
  drawLetIn();
  drawKind();
  const node = el("div", { class: "stack" },
    el("div", { class: "field wide" }, el("span", { text: t("source.title") }), kinds, kindHelp),
    containersPart,
    localPart,
    storagePart,
    databasePart,
    presetPart,
    filters,
    snapshotToggle);
  // The folders were counted: the presets say how much each is, and the fields what is wrong.
  node.counted = drawPresets;
  node.refused = (answer) => showProblems(node, answer.ok ? {} : answer.data, null, COUNTED);
  // What a link leads to in the place of the link, once.
  node.follow = (path, to) => {
    draft.paths = [...new Set(draft.paths.map((other) => (other.replace(/\/+$/, "") === path ? to : other)))];
    synced();
  };
  // Folders left out as they are, once each.
  node.leaveOut = (paths) => {
    draft.excludes = [...new Set([...draft.excludes, ...paths.map(globEscape)])];
    synced();
  };
  return node;
}

// ---------------------------
//   Where
// ---------------------------

// Where the backups go: the storage and the folder of the repository, its key, the copies.
function wherePart(draft, ctx) {
  const storages = STATE.config.storages.map((s) => [s.id, `${s.name}${s.tested && s.tested.state === "ok" ? " ✓" : ""}`]);
  const depth = restDepthNote(draft);
  const pathInput = textInput(draft.path, { class: "mono", placeholder: "documents", oninput: (e) => {
    draft.path = e.target.value;
    depth.draw();
    first.draw();
  } });
  // The folder of a new plan follows its name, until somebody writes it.
  const first = firstFolderNote(draft, ctx, (top) => ctx.fresh && givePath(draft, folderByName(draft, draft.name, top)), () => {
    pathInput.value = draft.path;
    depth.draw();
  });
  const choice = STATE.config.storages.length ? storageChoice(draft, ctx.ground, first.moved) : null;
  // What to warn of, under the storages: a backup lost together with the files, one that may
  // not fit. Neither holds up a save: it may be what one wants, or all there is.
  const together = banner("warning", "");
  const tight = el("p", { class: "warning small", role: "status" });
  const drawWarnings = () => {
    const lost = lostTogether(draft, ctx.ground);
    together.hidden = !lost;
    if (lost) together.querySelector("p").textContent = t(`where.lost_${lost.same}`, { what: allFolders(draft, lost.folders) ? t("where.the_files") : lost.folders.join(", ") });
    tight.textContent = ctx.arrives() ? tightText(ctx.count.bytes(), draft.storage) : "";
    tight.hidden = !tight.textContent;
  };
  const keyBox = el("div");
  // The global key is the safe choice: basic mode shows a key of the plan's own only once set,
  // or while there is no global key yet, so a new plan can still be saved.
  const drawKey = () => {
    clear(keyBox);
    const noGlobal = ctx.isNew && !STATE.config.settings.global_key_set;
    if (!noGlobal && !shownOption(!draft.own_key)) return;
    if (!ctx.isNew) {
      // Read only once made: named as every other field.
      keyBox.append(el("div", { class: "field" }, el("span", { text: t("where.key") }), el("small", { class: "muted", text: draft.own_key ? t("plan.own_key_set") : t("plan.global_key_used") })));
      return;
    }
    const own = toggle(t("plan.own_key"), draft.own_key, t("plan.own_key_help"), (e) => {
      draft.own_key = e.target.checked;
      if (draft.own_key && !draft.password) draft.password = randomKey();
      if (!draft.own_key) delete draft.password;
      drawKey();
    });
    // Set here, the global key leaves the plan as it is written: the view is not drawn again.
    if (noGlobal && !draft.own_key) keyBox.append(banner("info", t("plan.global_key_needed"), button(t("action.set_key"), () => globalKeyDialog(() => {
      drawKey();
      ctx.changed();
    }), "", "key")));
    keyBox.append(named("own_key", el("div", {}, own, el("small", { class: "field-error", role: "alert" }))));
    if (draft.own_key) {
      const input = textInput(draft.password, { class: "mono", oninput: (e) => (draft.password = e.target.value) });
      keyBox.append(named("password", field(t("plan.own_key_value"), input, t("plan.own_key_value_help"), true)));
    }
  };
  drawKey();
  const marks = ruleMarks(draft, ctx.ground);
  const replicasBox = el("div", { class: "stack" });
  // Each copy as it is drawn: under it, what its storage shares with the files, and whether it
  // may not fit; place() shows its folder again.
  let replicaLines = [];
  const drawReplicas = () => {
    clear(replicasBox);
    replicaLines = [];
    draft.replicas.forEach((replica, index) => {
      const replicaDepth = restDepthNote(replica);
      const replicaPath = textInput(replica.path, { class: "mono", oninput: (e) => {
        replica.path = e.target.value;
        replicaDepth.draw();
        replicaFirst.draw();
      } });
      // That of a new copy is called as the plan's own, until somebody writes it.
      const replicaFirst = firstFolderNote(replica, ctx, (top) => {
        if (replica.id) return;
        const own = withoutFirst(draft.storage, draft.path);
        givePath(replica, replica.beside ? folderByName(replica, draft.name, top) : own && [top, own].filter(Boolean).join("/"));
      }, () => {
        replicaPath.value = replica.path;
        replicaDepth.draw();
      });
      replicasBox.append(el("div", { class: "replica" },
        named(`replicas.${index}.storage`, field(t("plan.storage"), select(storages, replica.storage, { onchange: (e) => {
          replica.storage = e.target.value;
          replicaFirst.moved();
        }, disabled: Boolean(replica.id) }))),
        named(`replicas.${index}.path`, field(t("plan.path"), replicaPath)),
        replica.id ? null : named(`replicas.${index}.own_key`, el("div", {}, toggle(t("plan.own_key"), replica.own_key, "", (e) => {
          replica.own_key = e.target.checked;
          if (replica.own_key) replica.password = randomKey();
          else delete replica.password;
          drawReplicas();
        }), replica.own_key ? field(t("plan.own_key_value"), textInput(replica.password, { class: "mono", oninput: (e) => (replica.password = e.target.value) })) : null, el("small", { class: "field-error", role: "alert" }))),
        iconButton("trash", t("action.remove"), () => {
          draft.replicas.splice(index, 1);
          drawReplicas();
        }, "ghost")), replicaDepth.node, replicaFirst.node);
      const note = el("p", { class: "warning small", role: "status" });
      replicaLines.push({ replica, note, place: replicaFirst.follow });
      replicasBox.append(note);
      replicaFirst.moved();
    });
    replicasBox.append(el("div", { class: "actions start" }, button(t("action.add_replica"), () => {
      const other = STATE.config.storages.find((s) => s.id !== draft.storage) || STATE.config.storages[0];
      draft.replicas.push({ storage: other ? other.id : "", path: "", own_key: false });
      drawReplicas();
    }, "secondary small", "plus")));
    if (draft.replicas.length) replicasBox.append(copyDaysField(draft));
    drawNotes();
  };
  const drawNotes = () => {
    for (const { replica, note } of replicaLines) {
      const shared = sharedText(draft, ctx.ground, replica.storage);
      note.textContent = [shared ? `${shared}.` : "", replica.id ? "" : tightText(ctx.count.bytes(), replica.storage)].filter(Boolean).join(" ");
      note.hidden = !note.textContent;
    }
  };
  drawReplicas();
  const node = el("div", { class: "stack" },
    choice || named("storage", el("div", { class: "field wide" },
      banner("info", t("plan.storage_first"), button(t("action.add_storage"), () => go("storages/new"), "secondary")),
      el("small", { class: "field-error", role: "alert" }))),
    together,
    tight,
    named("path", field(t("plan.path"), pathInput, t("plan.path_help"))),
    depth.node,
    first.node,
    el("div", { class: "actions start" }, button(t("action.browse_storage"), () => {
      // One that does not show its top is looked into from the bucket or the share that is known.
      const shown = ctx.tops.there.get(draft.storage);
      const start = shown && !shown.length ? firstFolder(draft.storage, ctx.tops) : "";
      pickStoragePath(draft.storage, start, (path) => {
        draft.path = path;
        pathInput.value = path;
        depth.draw();
        first.draw();
        ctx.changed();
      });
    }, "secondary small", "folder")),
    shownOption(draft.compression === "auto") && named("compression", field(t("plan.compression"), select([["auto", t("plan.compression_auto")], ["max", t("plan.compression_max")], ["off", t("plan.compression_off")]], draft.compression, { onchange: (e) => (draft.compression = e.target.value) }))),
    keyBox,
    el("h3", { text: t("plan.replicas") }),
    el("p", { class: "muted small", text: t("plan.replicas_help") }),
    marks,
    replicasBox);
  // The folders follow the name of a new plan, until they are written.
  node.placed = () => {
    first.follow();
    for (const line of replicaLines) line.place();
  };
  // What is known of the files, their size and the storages chosen: each time the draft or an
  // answer of the service changes.
  node.redraw = () => {
    if (choice) choice.redraw();
    drawWarnings();
    drawNotes();
    marks.redraw();
  };
  node.redraw();
  first.moved();
  return node;
}

// ---------------------------
//   When
// ---------------------------

// When it runs: the schedule, a run missed, a restart in the middle, and the objective.
function whenPart(draft) {
  const startDelays = [...new Set([0, 1, 5, 10, 15, 30, 60, 120, draft.start_delay])].sort((a, b) => a - b).map((n) => [n, n ? t("plan.start_delay_up_to", { time: minutes(n) }) : t("plan.start_delay_none")]);
  const delay = select(startDelays, draft.start_delay, { onchange: (e) => (draft.start_delay = Number(e.target.value)) });
  // The recovery point objective: the most changes the plan may lose, watched and reported.
  const objectives = [...new Set([0, 1, 2, 4, 6, 8, 12, 24, 36, 48, 72, 168, draft.rpo_hours || 0])].sort((a, b) => a - b).map((n) => [n, rpoText(n)]);
  const rpo = select(objectives, draft.rpo_hours || 0, { onchange: (e) => (draft.rpo_hours = Number(e.target.value)) });
  const others = othersHours(draft);
  return el("div", { class: "stack" },
    named("schedule", el("div", {}, schedulePicker(draft.schedule, true, (cron) => (draft.schedule = cron), others.follow), el("small", { class: "field-error", role: "alert" }))),
    others,
    // On by default and hardly ever turned off: basic mode shows them only once off.
    shownOption(draft.run_missed) && toggle(t("plan.run_missed"), draft.run_missed, t("plan.run_missed_help"), (e) => (draft.run_missed = e.target.checked)),
    shownOption(draft.resume) && toggle(t("plan.resume"), draft.resume, t("plan.resume_help"), (e) => (draft.resume = e.target.checked)),
    toggle(t("plan.low_priority"), Boolean(draft.low_priority), t("plan.low_priority_help"), (e) => (draft.low_priority = e.target.checked)),
    shownOption(!draft.start_delay) && named("start_delay", field(t("plan.start_delay"), delay, t("plan.start_delay_help"))),
    named("rpo_hours", field(t("plan.rpo"), rpo, t("plan.rpo_help"))));
}

// ---------------------------
//   Retention
// ---------------------------

// Which snapshots stay. Forever (forget off) is one of the choices, next to the presets. A plan
// saved shows too what the retention would do to the snapshots it has.
function retentionPart(draft, ctx) {
  const editor = retentionEditor(draft.retention, draft.forget, ctx.times);
  const keep = () => {
    draft.retention = editor.value();
    draft.forget = !editor.forever();
  };
  editor.addEventListener("input", keep);
  editor.addEventListener("click", keep);
  // On a storage that refuses deletions, the retention waits for its server's own maintenance.
  const keptNote = banner("info", t("plan.retention_append_only_editor"));
  const node = el("div", { class: "stack" },
    keptNote,
    named("retention", el("div", {}, el("small", { class: "field-error", role: "alert" }))),
    editor);
  node.redraw = () => {
    const storage = STATE.config.storages.find((s) => s.id === draft.storage);
    keptNote.hidden = !(storage && storage.append_only);
  };
  node.redraw();
  return node;
}

// ---------------------------
//   Maintenance
// ---------------------------

// One compact row per task, its schedule in words; its picker opens on demand.
function checksPart(draft) {
  return el("div", { class: "stack" },
    el("p", { class: "muted small", text: t("plan.maintenance_help") }),
    maintenanceTask("prune_schedule", t("plan.prune_schedule"), t("plan.prune_help"), draft.prune_schedule, (cron) => (draft.prune_schedule = cron), pruneBudgetField(draft),
      () => (draft.prune_schedule && draft.prune_budget ? t("plan.prune_budget_is", { n: number(draft.prune_budget) }) : "")),
    maintenanceTask("check_schedule", t("plan.check_schedule"), t("plan.check_help"), draft.check_schedule, (cron) => (draft.check_schedule = cron), checkSubsetField(draft),
      () => (draft.check_schedule ? checkSubsetText(draft.check_subset) : "")),
    maintenanceTask("verify_schedule", t("plan.verify_schedule"), t("plan.verify_help"), draft.verify_schedule, (cron) => (draft.verify_schedule = cron)));
}

// ---------------------------
//   Advanced
// ---------------------------

// The hooks of a plan, in the order they run.
const PLAN_HOOKS = ["before", "after", "failure", "restore_before", "restore_after"];

// Whether a draft calls an address of its own at each backup: one saved and not removed, or one typed.
function callsHealth(draft) {
  return (draft.healthcheck_url ?? null) === null ? Boolean(draft.healthcheck_set) : Boolean(draft.healthcheck_url);
}

// What most plans keep as it is, each group with what it is for or, once something is set in
// it, with what that is; the rarer ones folded.
function advancedPart(draft) {
  const hooks = [["", t("plan.no_hook")], ...STATE.config.hooks.map((h) => [h, h])];
  const tags = textInput(draft.tags.join(", "), { oninput: (e) => (draft.tags = e.target.value.split(",").map((s) => s.trim()).filter(Boolean)) });
  const health = secretField(t("plan.healthcheck_url"), draft.healthcheck_set, { help: t("plan.healthcheck_help"), wide: true, removed: draft.healthcheck_url === "", onchange: (value) => (draft.healthcheck_url = value) });
  const hook = (key) => named(`hooks.${key}`, field(t(`plan.hook_${key}`), select(hooks, draft.hooks[key] || "", { onchange: (e) => (draft.hooks[key] = e.target.value) })));
  const retryCounts = [...new Set([0, 1, 2, 3, 4, 5, draft.retries])].sort((a, b) => a - b).map((n) => [n, n ? t("plan.retry_times", { n }) : t("plan.retry_never")]);
  const delays = [...new Set([1, 5, 10, 15, 30, 60, 120, 240, draft.retry_delay])].sort((a, b) => a - b).map((n) => [n, minutes(n)]);
  const retryDelay = select(delays, draft.retry_delay, { onchange: (e) => (draft.retry_delay = Number(e.target.value)) });
  const delayField = named("retry_delay", field(t("plan.retry_delay"), retryDelay));
  // The pack size of the repository: restic's own (0), or a size of its range, in MiB.
  const packSizes = [...new Set([0, 32, 64, 128, draft.pack_size || 0])].sort((a, b) => a - b)
    .map((n) => [n, n ? `${n} MiB` : t("plan.pack_size_default")]);
  const packSize = select(packSizes, draft.pack_size || 0, { onchange: (e) => (draft.pack_size = Number(e.target.value)) });
  delayField.hidden = !draft.retries;
  return el("div", { class: "stack" },
    toggle(t("plan.enabled"), draft.enabled, t("plan.enabled_help"), (e) => (draft.enabled = e.target.checked)),
    el("h3", { text: t("plan.section_failures") }),
    el("p", { class: "muted small", text: t("plan.failures_help") }),
    el("div", { class: "grid-fields" },
      named("retries", field(t("plan.retries"), select(retryCounts, draft.retries, { onchange: (e) => {
        draft.retries = Number(e.target.value);
        delayField.hidden = !draft.retries;
      } }))),
      delayField),
    moreSet(t("plan.section_repository"), t("plan.repository_help"), () => (draft.pack_size ? t("where.packs", { size: `${draft.pack_size} MiB` }) : ""),
      named("pack_size", field(t("plan.pack_size"), packSize, t("plan.pack_size_help")))),
    moreSet(t("plan.section_monitor"), t("plan.monitor_help"), () => (callsHealth(draft) ? t("value.on") : ""),
      named("healthcheck_url", health)),
    moreSet(t("steps.title"), t("plan.section_log_help"), () => (draft.log_requests ? t("plan.log_requests") : ""),
      toggle(t("plan.log_requests"), Boolean(draft.log_requests), t("plan.log_requests_help"), (e) => (draft.log_requests = e.target.checked))),
    moreSet(t("plan.section_hooks"), t("plan.hooks_help"), () => PLAN_HOOKS.filter((key) => draft.hooks[key]).map((key) => `${t(`plan.hook_${key}`)}: ${draft.hooks[key]}`).join(" · "),
      STATE.config.hooks.length
        ? el("div", { class: "grid-fields" }, ...PLAN_HOOKS.map(hook))
        : el("p", { class: "muted small", text: t("plan.no_hooks") })),
    moreSet(t("plan.tags"), t("plan.tags_more_help"), () => draft.tags.join(", "),
      named("tags", field(t("plan.tags"), tags, t("plan.tags_help")))));
}

// ---------------------------
//   All of them
// ---------------------------

// The parts: [key, its title, what makes its fields, what it is now: { text, note, warn }].
const PLAN_PARTS = [
  ["what", "plan.step_what", whatPart, whatNow],
  ["where", "plan.step_where", wherePart, whereNow],
  ["when", "plan.step_when", whenPart, whenNow],
  ["retention", "plan.step_retention", retentionPart, retentionNow],
  ["checks", "plan.step_checks", checksPart, checksNow],
  ["advanced", "plan.step_advanced", advancedPart, advancedNow],
];
// The parts that basic mode keeps as they are, and does not show.
const ADVANCED_PARTS = ["checks", "advanced"];

// The parts the page shows.
function planParts() {
  return PLAN_PARTS.filter(([key]) => advancedMode() || !ADVANCED_PARTS.includes(key));
}

// The part a problem's field belongs to; "" for the name, which stands over all of them.
function partOf(fieldName) {
  const top = fieldName.split(".")[0];
  const map = { name: "", paths: "what", containers: "what", containers_meanwhile: "what", containers_minutes: "what", source: "what", source_path: "what", source_keep: "what", excludes: "what", iexcludes: "what", exclude_larger_than: "what", exclude_caches: "what", one_file_system: "what", fs_snapshot: "what", database: "what", db_password: "what", storage: "where", path: "where", own_key: "where", password: "where", compression: "where", replicas: "where", copy_days: "where", schedule: "when", start_delay: "when", rpo_hours: "when", retention: "retention", prune_schedule: "checks", prune_budget: "checks", check_schedule: "checks", check_subset: "checks", verify_schedule: "checks" };
  return map[top] ?? "advanced";
}

// What a part still misses before the plan can be saved: problems as the core gives them.
function partProblems(key, draft) {
  const problems = [];
  const need = (ok, fieldName, code = "required") => ok || problems.push({ field: fieldName, code });
  if (key === "what") {
    if (dumpsDatabase(draft)) {
      if (draft.database.runtime) need(draft.database.container.trim(), "database.container");
    } else if (draft.from_storage) need(draft.source, "source", "storage_none");
    else need(draft.paths.length, "paths", "paths_none");
  } else if (key === "where") {
    need(draft.storage, "storage", "storage_none");
    need(draft.path.trim(), "path");
    need(draft.id || draft.own_key || STATE.config.settings.global_key_set, "own_key", "global_key_unset");
    draft.replicas.forEach((replica, index) => {
      need(replica.storage, `replicas.${index}.storage`, "storage_none");
      need((replica.path || "").trim(), `replicas.${index}.path`);
    });
  }
  return problems;
}

// ---------------------------
//   What each one is now
// ---------------------------

// What a draft backs up, in a few words, with how much it is once counted.
function whatNow(draft, { count }) {
  if (partProblems("what", draft).length) return { text: t(draft.from_storage ? "plan.choose_source" : dumpsDatabase(draft) ? "plan.choose_container" : "plan.choose_what"), note: "" };
  const out = dumpsDatabase(draft) ? 0 : draft.excludes.length + draft.iexcludes.length;
  return { text: planWhat(draft, true), note: [count.total(), out ? t("plan.exclusions", { count: out }) : null].filter(Boolean).join(" · ") };
}

// Where a draft's backups go, and their copies; warn: they would be lost together with the
// files, or may not fit.
function whereNow(draft, { ground, count, arrives, tops }) {
  const storage = storageOf(draft.storage);
  if (!storage) return { text: t("plan.choose_storage"), note: "" };
  const copies = draft.replicas.map((r) => (storageOf(r.storage) || {}).name).filter(Boolean);
  const noKey = partProblems("where", draft).some((problem) => problem.field === "own_key");
  // Of a plan with no name yet, which has no folder either, nothing is said.
  const lacks = [draft, ...draft.replicas].filter((place) => place.path.trim()).map((place) => lacksFirst(place, tops)).find(Boolean);
  const mayNotFit = arrives() && tightText(count.bytes(), draft.storage) ? t("where.may_not_fit") : "";
  return {
    text: `${storage.name} / ${draft.path || "…"}`,
    note: noKey ? t("plan.key_missing") : copies.length ? t("plan.copied_to", { where: copies.join(", ") }) : t("plan.no_copy"),
    warn: lacks ? t(`where.lacks_${lacks.what}`) : lostTogether(draft, ground) ? sharedText(draft, ground, draft.storage) : mayNotFit,
  };
}

// When a draft runs.
function whenNow(draft) {
  return {
    text: draft.schedule ? describeSchedule(draft.schedule) : t("plan.manual"),
    note: [draft.enabled ? null : t("plan.paused_short"), draft.rpo_hours ? t("plan.rpo_is", { rpo: rpoText(draft.rpo_hours) }) : null, draft.low_priority ? t("plan.low_priority") : null].filter(Boolean).join(" · "),
  };
}

// How long a draft keeps its snapshots.
function retentionNow(draft) {
  // A count stays on the line of its word.
  return { text: describeRetention(draft.retention, draft.forget).replace(/(\d) /g, "$1\u00a0"), note: "" };
}

// The tasks of maintenance of a draft: those that run by themselves, and those that are off.
function checksNow(draft) {
  const tasks = [["prune_schedule", "plan.prune_schedule"], ["check_schedule", "plan.check_schedule"], ["verify_schedule", "plan.verify_schedule"]];
  const names = (on) => tasks.filter(([key]) => Boolean(draft[key]) === on).map(([, label]) => t(label)).join(", ");
  return { text: names(true) || t("plan.no_checks"), note: names(false) ? t("plan.tasks_off", { names: names(false) }) : "" };
}

// What of the advanced part is not as in a new plan.
function advancedNow(draft) {
  const usual = newPlanDocument();
  const hooks = PLAN_HOOKS.filter((key) => draft.hooks[key]).length;
  const set = [
    draft.enabled ? null : t("plan.paused_short"),
    draft.retries !== usual.retries || (draft.retries && draft.retry_delay !== usual.retry_delay) ? t("plan.section_failures") : null,
    draft.pack_size ? t("plan.section_repository") : null,
    callsHealth(draft) ? t("plan.section_monitor") : null,
    draft.log_requests ? t("steps.title") : null,
    hooks ? t("plan.section_hooks") : null,
    draft.tags.length ? t("plan.tags") : null,
  ].filter(Boolean);
  return { text: set.length ? set.join(", ") : t("plan.defaults"), note: "" };
}
