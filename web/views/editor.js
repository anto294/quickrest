"use strict";

// The plan editor. A new plan goes through steps (What → Where → When → Retention →
// Checks → Advanced → Summary, then "Save" or "Save and run now"); an existing one opens
// the same sections as tabs in the side panel. The core checks every value again: the
// problems it finds are shown next to their fields.

// ---------------------------
//   Defaults
// ---------------------------

// A new plan's document.
function newPlanDocument() {
  const storage = STATE.config.storages[0];
  return {
    name: "",
    storage: storage ? storage.id : "",
    path: "",
    own_key: false,
    compression: "auto",
    pack_size: 0,
    paths: [],
    source: "",
    source_path: "",
    source_keep: true,
    excludes: [],
    iexcludes: [],
    exclude_caches: true,
    one_file_system: false,
    fs_snapshot: false,
    database: { kind: "" },
    rpo_hours: 0,
    exclude_larger_than: "",
    tags: [],
    schedule: "0 3 * * *",
    run_missed: true,
    low_priority: false,
    start_delay: 0,
    resume: true,
    forget: true,
    retention: { ...RETENTION_PRESETS[1][1] },
    prune_schedule: "0 4 * * 0",
    prune_budget: 0,
    check_schedule: "0 5 1 * *",
    check_subset: "*/12",
    verify_schedule: "0 6 * * 0",
    hooks: { before: "", after: "", failure: "", restore_before: "", restore_after: "" },
    retries: 2,
    retry_delay: 10,
    replicas: [],
    enabled: true,
  };
}

// The templates a new plan can start from: [key, icon, what changes in the new document].
// Each one's paths are kept only where BACKUP_ROOTS allows them.
const PLAN_TEMPLATES = [
  ["home", "folder", { paths: ["/home"], excludes: ["**/.cache", "**/node_modules", "**/.local/share/Trash", "**/*.tmp"], schedule: "0 2 * * *", retention: RETENTION_PRESETS[1][1] }],
  ["settings", "settings", { paths: ["/etc", "/root"], excludes: [], schedule: "30 2 * * *", retention: RETENTION_PRESETS[2][1] }],
  ["services", "server", { paths: ["/srv", "/opt"], excludes: ["**/cache", "**/*.tmp"], schedule: "0 3 * * *", retention: RETENTION_PRESETS[1][1] }],
  ["docker", "storage", { paths: ["/var/lib/docker/volumes"], excludes: [], schedule: "0 3 * * *", retention: RETENTION_PRESETS[1][1] }],
];

// Whether BACKUP_ROOTS lets a plan back up path: it is a root or inside one.
function allowedPath(path) {
  return STATE.config.roots.backup.some((root) => path === root || path.startsWith(root.endsWith("/") ? root : `${root}/`));
}

// What is often left out, one chip each: [key, patterns]. A chip is on when the plan leaves
// out every pattern of it; restic matches a pattern at any depth.
const EXCLUDE_PRESETS = [
  ["caches", ["**/.cache", "**/__pycache__", "**/.thumbnails"]],
  ["packages", ["**/node_modules", "**/.venv", "**/.npm", "**/.cargo/registry", "**/.gradle/caches", "**/.m2/repository"]],
  ["trash", ["**/.local/share/Trash", "**/.Trash-*", "**/.Trashes", "**/$RECYCLE.BIN", "**/#recycle", "**/.recycle"]],
  ["temporary", ["**/*.tmp", "**/*.temp", "**/*.swp", "**/*~"]],
  ["desktop", ["**/.DS_Store", "**/Thumbs.db", "**/desktop.ini"]],
];

// A new plan's document from a template: its name, the paths BACKUP_ROOTS allows, its filters, schedule and retention.
function templateDocument(key) {
  const draft = newPlanDocument();
  const found = PLAN_TEMPLATES.find(([k]) => k === key);
  if (!found) return draft;
  const values = found[2];
  draft.name = t(`template.${key}`);
  draft.path = pathOfName(draft.name);
  draft.paths = values.paths.filter(allowedPath);
  draft.excludes = [...values.excludes];
  draft.schedule = values.schedule;
  draft.retention = { ...values.retention };
  return draft;
}

// A new plan's document for a repository that is already there (what the import page
// found): its place, its password as the plan's own key, and the folders and filters of
// its newest snapshot that this machine may back up. imported (not sent) marks it.
function importedDocument(found) {
  const draft = newPlanDocument();
  draft.storage = found.storage;
  draft.path = found.path;
  draft.name = found.path.split("/").pop();
  draft.own_key = true;
  draft.password = found.password;
  draft.paths = (found.paths || []).filter(allowedPath);
  draft.excludes = [...(found.excludes || [])];
  Object.defineProperty(draft, "imported", { value: found, enumerable: false });
  return draft;
}

// The templates to start from, as small cards: one not allowed by BACKUP_ROOTS says which folder it needs.
function templatePicker(chosen, pick) {
  const cards = PLAN_TEMPLATES.map(([key, iconName, values]) => {
    const allowed = values.paths.filter(allowedPath);
    const node = el("button", { type: "button", class: `template${chosen === key ? " on" : ""}`, disabled: !allowed.length, onclick: () => pick(key) },
      el("span", { class: "template-head" }, icon(iconName), el("strong", { text: t(`template.${key}`) })),
      el("small", { class: "muted", text: allowed.length ? t(`template.${key}_help`) : t("template.not_allowed", { paths: values.paths.join(", ") }) }));
    if (!allowed.length) node.title = t("template.not_allowed", { paths: values.paths.join(", ") });
    return node;
  });
  cards.push(el("button", { type: "button", class: `template${chosen ? "" : " on"}`, onclick: () => pick("") },
    el("span", { class: "template-head" }, icon("plus"), el("strong", { text: t("template.blank") })),
    el("small", { class: "muted", text: t("template.blank_help") })));
  return el("section", { class: "templates", "aria-label": t("template.title") }, el("h2", { class: "templates-title", text: t("template.title") }), el("div", { class: "template-list" }, cards));
}

// A random key for a repository: 32 letters and digits from the browser's random source.
function randomKey() {
  const alphabet = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
  const values = crypto.getRandomValues(new Uint32Array(32));
  return Array.from(values, (v) => alphabet[v % alphabet.length]).join("");
}

// A plan's name made into a path inside a storage.
function pathOfName(name) {
  return name.normalize("NFKD").replace(/[^\p{L}\p{N} _.-]/gu, "").trim().replace(/\s+/g, "-").replace(/^[.-]+/, "").slice(0, 60);
}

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
//   Sections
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

// The database a plan dumps: which, where it runs, and how the dump logs in. Each field
// edits draft.database; the password goes as draft.db_password when typed, "" when removed.
function databaseSourcePart(draft) {
  const db = draft.database;
  const text = (key, attrs = {}) => textInput(db[key] || "", { class: "mono", spellcheck: "false", ...attrs, oninput: (e) => {
    db[key] = e.target.value.trim();
    drawFile();
  } });
  const file = el("p", { class: "muted small" });
  const drawFile = () => (file.textContent = t("db.file", { file: dumpFileName(db) }));
  const container = text("container", { placeholder: "postgres-1" });
  const containerField = named("database.container", field(t("db.container"), container, t("db.container_help")));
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
  const port = numberInput(db.port || "", 0, 65535, { placeholder: db.kind === "postgresql" ? "5432" : "3306", oninput: (e) => (db.port = Number(e.target.value) || 0) });
  const node = el("div", { class: "stack" },
    named("database.kind", field(t("db.kind"), kind)),
    named("database.runtime", field(t("db.runtime"), runtime, t("db.runtime_help"))),
    podmanProblem,
    containerField,
    named("database.name", field(t("db.name"), text("name", { placeholder: t("db.all") }), t("db.name_help"))),
    file,
    events,
    more(t("db.login"), t("db.login_help"),
      el("div", { class: "grid-fields" },
        named("database.user", field(t("db.user"), text("user"), t("db.user_help"))),
        named("db_password", password),
        named("database.host", field(t("db.host"), text("host", { placeholder: "127.0.0.1" }), t("db.host_help"))),
        named("database.port", field(t("db.port"), port)),
        osUserField)));
  drawWhere();
  drawEvents();
  drawFile();
  return node;
}

// The sections of the editor for a draft document (changed in place); isNew offers what only a
// new plan may set. picker, the templates of a new plan, shows only for folders of this machine.
function planSections(draft, isNew, picker = null) {
  const storages = STATE.config.storages.map((s) => [s.id, `${s.name}${s.tested && s.tested.state === "ok" ? " ✓" : ""}`]);
  const hooks = [["", t("plan.no_hook")], ...STATE.config.hooks.map((h) => [h, h])];

  // What.
  const name = textInput(draft.name, { required: true, maxlength: 100, oninput: (e) => {
    const was = pathOfName(draft.name);
    draft.name = e.target.value;
    // An imported repository stays where it is, whatever the plan is called.
    if (isNew && !draft.imported && (!draft.path || draft.path === was)) {
      draft.path = pathOfName(draft.name);
      pathInput.value = draft.path;
      depth.draw();
    }
  } });
  // What is backed up is one list, as text; the tree of the folders opens on demand and
  // writes the same list. The filters edit the draft too: each redraws the others.
  const sources = listInput(draft.paths, { class: "mono", rows: 4, placeholder: (STATE.config.roots.backup[0] || "/data") + "/…", oninput: () => {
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
  // The presets: a click adds a preset's patterns to the list, or takes them all away.
  const presets = el("div", { class: "chips", role: "group", "aria-label": t("plan.presets") });
  const drawPresets = () => {
    clear(presets).append(...EXCLUDE_PRESETS.map(([key, patterns]) => {
      const on = patterns.every((pattern) => draft.excludes.includes(pattern));
      return el("button", { type: "button", class: `chip${on ? " on" : ""}`, "aria-pressed": String(on), title: patterns.join("\n"), text: t(`plan.preset_${key}`), onclick: () => {
        draft.excludes = on ? draft.excludes.filter((e) => !patterns.includes(e)) : [...draft.excludes, ...patterns.filter((pattern) => !draft.excludes.includes(pattern))];
        synced();
      } });
    }));
  };
  // After a change in one place: the others show it.
  const synced = (from = null) => {
    if (from !== sources) sources.value = draft.paths.join("\n");
    if (from !== excludes) excludes.value = draft.excludes.join("\n");
    drawLeftOut();
    drawPresets();
  };
  drawLeftOut();
  drawPresets();
  // Where the files come from: folders of this machine, or a folder of a storage copied here
  // first. Each keeps its own choices, so going from one to the other loses nothing. The
  // choice is a property the document sent leaves out (not enumerable): the core reads source.
  Object.defineProperty(draft, "from_storage", { value: Boolean(draft.source), writable: true, enumerable: false });
  let lastSource = draft.source || (sourceStorages()[0] || {}).id || "";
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
  const pathsField = named("paths", field(t("plan.paths"), sources,
    STATE.config.roots.backup.length ? t("plan.paths_help", { roots: STATE.config.roots.backup.join(", ") }) : t("check.roots_unset", { name: "BACKUP_ROOTS" }), true));
  sources.after(el("div", { class: "actions start" }, browse), leftOut);
  const localPart = el("div", { class: "stack" }, picker, pathsField, snapshotToggle);
  // Filters choose among files: a dump has none. Basic mode keeps the patterns and the caches;
  // the rarer filters only once set.
  const filters = more(t("plan.more_filters"), t(advancedMode() ? "plan.more_filters_help" : "plan.more_filters_help_basic"),
    named("excludes", field(t("plan.excludes"), excludes, t("plan.excludes_help"), true)),
    shownOption(!draft.iexcludes.length) && named("iexcludes", field(t("plan.iexcludes"), iexcludes, t("plan.iexcludes_help"), true)),
    shownOption(!draft.exclude_larger_than) && named("exclude_larger_than", field(t("plan.exclude_larger_than"), larger, t("plan.exclude_larger_than_help"))),
    toggle(t("plan.exclude_caches"), draft.exclude_caches, t("plan.exclude_caches_help"), (e) => (draft.exclude_caches = e.target.checked)),
    shownOption(!draft.one_file_system) && toggle(t("plan.one_file_system"), draft.one_file_system, t("plan.one_file_system_help"), (e) => (draft.one_file_system = e.target.checked)));
  const presetPart = el("div", { class: "field wide" }, el("span", { text: t("plan.presets") }), presets, el("small", { class: "muted", text: t("plan.presets_help") }));
  // A dry run: what a backup of the folders and filters as they are now would take, counted
  // by the core without reading a file. Nothing is saved; the core checks the folders again.
  const dryError = el("p", { class: "error", role: "alert" });
  const dryFound = el("div", { class: "stack tight", "aria-live": "polite" });
  const dryRun = button(t("action.dry_run"), async () => {
    dryError.textContent = "";
    clear(dryFound);
    const answer = await api("POST", "/api/v1/plans/dry-run", {
      paths: draft.paths,
      excludes: draft.excludes,
      iexcludes: draft.iexcludes,
      exclude_larger_than: draft.exclude_larger_than,
      exclude_caches: draft.exclude_caches,
      one_file_system: draft.one_file_system,
    });
    if (!answer.ok) {
      showProblems(what, answer.data, dryError);
      return answer;
    }
    showProblems(what, {}, null);
    const data = answer.data;
    const counted = (item) => t("dry_run.counted", { count: item.files, n: number(item.files), size: bytes(item.bytes) });
    dryFound.append(...[
      el("p", {}, el("strong", { text: t(data.truncated ? "dry_run.total_cut" : "dry_run.total", { count: data.files, n: number(data.files), size: bytes(data.bytes) }) })),
      data.folders.length > 1 ? facts(data.folders.map((folder) => [folder.path, counted(folder)])) : null,
      data.truncated ? banner("warning", t("dry_run.cut")) : null,
      data.missing.length ? banner("warning", t("dry_run.missing", { paths: data.missing.join(", ") })) : null,
      data.errors ? banner("warning", t("dry_run.unreadable", { count: data.errors, n: number(data.errors) })) : null,
      data.errors ? el("ul", { class: "mono small muted" }, data.unreadable.map((item) => el("li", { text: `${item.item}: ${item.error}` }))) : null,
    ].filter(Boolean));
    return answer;
  }, "secondary", "search");
  const dryPart = el("div", { class: "field wide" },
    el("span", { text: t("dry_run.title") }),
    el("small", { class: "muted", text: t("dry_run.help") }),
    el("div", { class: "actions start" }, dryRun),
    dryError,
    dryFound);
  const storagePart = el("div");
  const databasePart = el("div");
  const kinds = el("div", { class: "template-list mode-list source-kinds", role: "radiogroup", "aria-label": t("source.title") });
  // The three sources keep their own choices, so going from one to another loses nothing.
  let mode = dumpsDatabase(draft) ? "database" : draft.source ? "storage" : "local";
  let lastDatabase = dumpsDatabase(draft) ? { ...draft.database } : { kind: "postgresql", runtime: "", container: "", host: "", port: 0, user: "", name: "", os_user: "postgres", events: false };
  const drawKinds = () => {
    const card = (key, iconName) => {
      const on = mode === key;
      return el("button", { type: "button", role: "radio", "aria-checked": String(on), class: `template${on ? " on" : ""}`, onclick: () => {
        if (mode === key) return;
        if (draft.source) lastSource = draft.source;
        if (dumpsDatabase(draft)) lastDatabase = { ...draft.database };
        mode = key;
        draft.from_storage = key === "storage";
        draft.source = key === "storage" ? lastSource : "";
        draft.database = key === "database" ? { ...lastDatabase } : { kind: "" };
        clear(databasePart);
        drawKinds();
      } },
      el("span", { class: "template-head" }, icon(iconName), el("strong", { text: t(`source.${key}`) })),
      el("small", { class: "muted", text: t(`source.${key}_help`) }));
    };
    clear(kinds).append(card("local", "drive"), card("storage", "cloud"), card("database", "storage"));
    localPart.hidden = mode !== "local";
    storagePart.hidden = mode !== "storage";
    databasePart.hidden = mode !== "database";
    filters.hidden = mode === "database";
    presetPart.hidden = mode === "database";
    dryPart.hidden = mode !== "local";
    if (mode === "storage" && !storagePart.childElementCount) storagePart.append(storageSourcePart(draft));
    if (mode === "database" && !databasePart.childElementCount) databasePart.append(databaseSourcePart(draft));
  };
  drawKinds();
  // First the plan's name, then where the files come from; the templates and the folders
  // only for this machine.
  const what = el("div", { class: "stack" },
    named("name", field(t("plan.name"), name, t("plan.name_help"))),
    el("h3", { text: t("source.title") }),
    kinds,
    localPart,
    storagePart,
    databasePart,
    presetPart,
    filters,
    dryPart);

  // Where.
  const depth = restDepthNote(draft);
  const pathInput = textInput(draft.path, { class: "mono", placeholder: "documents", oninput: (e) => {
    draft.path = e.target.value;
    depth.draw();
  } });
  const storageSelect = select(storages, draft.storage, { onchange: (e) => {
    draft.storage = e.target.value;
    depth.draw();
    drawKept();
  }, disabled: !isNew && !STATE.config.storages.length });
  const keyBox = el("div");
  // The global key is the safe choice: basic mode shows a key of the plan's own only once set,
  // or while there is no global key yet, so a new plan can still be saved.
  const drawKey = () => {
    clear(keyBox);
    const noGlobal = isNew && !STATE.config.settings.global_key_set;
    if (!noGlobal && !shownOption(!draft.own_key)) return;
    if (!isNew) {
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
    if (noGlobal && !draft.own_key) keyBox.append(banner("info", t("plan.global_key_needed"), button(t("action.set_key"), () => globalKeyDialog(drawKey), "", "key")));
    keyBox.append(named("own_key", el("div", {}, own, el("small", { class: "field-error", role: "alert" }))));
    if (draft.own_key) {
      const input = textInput(draft.password, { class: "mono", oninput: (e) => (draft.password = e.target.value) });
      keyBox.append(named("password", field(t("plan.own_key_value"), input, t("plan.own_key_value_help"), true)));
    }
  };
  drawKey();
  const replicasBox = el("div", { class: "stack" });
  const drawReplicas = () => {
    clear(replicasBox);
    draft.replicas.forEach((replica, index) => {
      const replicaDepth = restDepthNote(replica);
      const replicaPath = textInput(replica.path, { class: "mono", oninput: (e) => {
        replica.path = e.target.value;
        replicaDepth.draw();
      } });
      replicasBox.append(el("div", { class: "replica" },
        named(`replicas.${index}.storage`, field(t("plan.storage"), select(storages, replica.storage, { onchange: (e) => {
          replica.storage = e.target.value;
          replicaDepth.draw();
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
        }, "ghost")), replicaDepth.node);
    });
    replicasBox.append(el("div", { class: "actions start" }, button(t("action.add_replica"), () => {
      const other = STATE.config.storages.find((s) => s.id !== draft.storage) || STATE.config.storages[0];
      draft.replicas.push({ storage: other ? other.id : "", path: draft.path, own_key: false });
      drawReplicas();
    }, "secondary small", "plus")));
  };
  drawReplicas();
  const where = el("div", { class: "stack" },
    STATE.config.storages.length ? null : banner("info", t("plan.storage_first"), button(t("action.add_storage"), () => go("storages/new"), "secondary")),
    el("div", { class: "grid-fields" },
      named("storage", field(t("plan.storage"), storageSelect)),
      named("path", field(t("plan.path"), pathInput, t("plan.path_help")))),
    depth.node,
    el("div", { class: "actions start" }, button(t("action.browse_storage"), () => pickStoragePath(draft.storage, "", (path) => {
      draft.path = path;
      pathInput.value = path;
      depth.draw();
    }), "secondary small", "folder")),
    shownOption(draft.compression === "auto") && named("compression", field(t("plan.compression"), select([["auto", t("plan.compression_auto")], ["max", t("plan.compression_max")], ["off", t("plan.compression_off")]], draft.compression, { onchange: (e) => (draft.compression = e.target.value) }))),
    keyBox,
    el("h3", { text: t("plan.replicas") }),
    el("p", { class: "muted small", text: t("plan.replicas_help") }),
    replicasBox);

  // When.
  const startDelays = [...new Set([0, 1, 5, 10, 15, 30, 60, 120, draft.start_delay])].sort((a, b) => a - b).map((n) => [n, n ? t("plan.start_delay_up_to", { time: minutes(n) }) : t("plan.start_delay_none")]);
  const delay = select(startDelays, draft.start_delay, { onchange: (e) => (draft.start_delay = Number(e.target.value)) });
  // The recovery point objective: the most changes the plan may lose, watched and reported.
  const objectives = [...new Set([0, 1, 2, 4, 6, 8, 12, 24, 36, 48, 72, 168, draft.rpo_hours || 0])].sort((a, b) => a - b).map((n) => [n, rpoText(n)]);
  const rpo = select(objectives, draft.rpo_hours || 0, { onchange: (e) => (draft.rpo_hours = Number(e.target.value)) });
  const when_ = el("div", { class: "stack" },
    named("schedule", el("div", {}, schedulePicker(draft.schedule, true, (cron) => (draft.schedule = cron)), el("small", { class: "field-error", role: "alert" }))),
    // On by default and hardly ever turned off: basic mode shows them only once off.
    shownOption(draft.run_missed) && toggle(t("plan.run_missed"), draft.run_missed, t("plan.run_missed_help"), (e) => (draft.run_missed = e.target.checked)),
    shownOption(draft.resume) && toggle(t("plan.resume"), draft.resume, t("plan.resume_help"), (e) => (draft.resume = e.target.checked)),
    toggle(t("plan.low_priority"), Boolean(draft.low_priority), t("plan.low_priority_help"), (e) => (draft.low_priority = e.target.checked)),
    shownOption(!draft.start_delay) && named("start_delay", field(t("plan.start_delay"), delay, t("plan.start_delay_help"))),
    named("rpo_hours", field(t("plan.rpo"), rpo, t("plan.rpo_help"))));

  // Retention.
  // Forever (forget off) is one of the choices, next to the presets.
  // A plan saved shows too what the retention would do to the snapshots it has.
  const editor = retentionEditor(draft.retention, draft.forget, isNew || !draft.id ? null : snapshotTimes(draft.id));
  const keep = () => {
    draft.retention = editor.value();
    draft.forget = !editor.forever();
  };
  editor.addEventListener("input", keep);
  editor.addEventListener("click", keep);
  // On a storage that refuses deletions, the retention waits for its server's own maintenance.
  const keptNote = banner("info", t("plan.retention_append_only_editor"));
  const drawKept = () => {
    const storage = STATE.config.storages.find((s) => s.id === draft.storage);
    keptNote.hidden = !(storage && storage.append_only);
  };
  drawKept();
  const retention = el("div", { class: "stack" },
    keptNote,
    named("retention", el("div", {}, el("small", { class: "field-error", role: "alert" }))),
    editor);

  // Maintenance: one compact row per task, its schedule in words; its picker opens on demand.
  const checks = el("div", { class: "stack" },
    el("p", { class: "muted small", text: t("plan.maintenance_help") }),
    maintenanceTask("prune_schedule", t("plan.prune_schedule"), t("plan.prune_help"), draft.prune_schedule, (cron) => (draft.prune_schedule = cron), pruneBudgetField(draft),
      () => (draft.prune_schedule && draft.prune_budget ? t("plan.prune_budget_is", { n: number(draft.prune_budget) }) : "")),
    maintenanceTask("check_schedule", t("plan.check_schedule"), t("plan.check_help"), draft.check_schedule, (cron) => (draft.check_schedule = cron), checkSubsetField(draft),
      () => (draft.check_schedule ? checkSubsetText(draft.check_subset) : "")),
    maintenanceTask("verify_schedule", t("plan.verify_schedule"), t("plan.verify_help"), draft.verify_schedule, (cron) => (draft.verify_schedule = cron)));

  // Advanced: what most plans keep as it is, each part with what it does; the rarer
  // ones folded.
  const tags = textInput(draft.tags.join(", "), { oninput: (e) => (draft.tags = e.target.value.split(",").map((s) => s.trim()).filter(Boolean)) });
  const health = secretField(t("plan.healthcheck_url"), draft.healthcheck_set, { help: t("plan.healthcheck_help"), wide: true, removed: draft.healthcheck_url === "", onchange: (value) => (draft.healthcheck_url = value) });
  const hook = (key) => named(`hooks.${key}`, field(t(`plan.hook_${key}`), select(hooks, draft.hooks[key] || "", { onchange: (e) => (draft.hooks[key] = e.target.value) })));
  const retryCounts = [...new Set([0, 1, 2, 3, 5, 10, draft.retries])].sort((a, b) => a - b).map((n) => [n, n ? t("plan.retry_times", { n }) : t("plan.retry_never")]);
  const delays = [...new Set([1, 5, 10, 15, 30, 60, 120, 240, draft.retry_delay])].sort((a, b) => a - b).map((n) => [n, minutes(n)]);
  const retryDelay = select(delays, draft.retry_delay, { onchange: (e) => (draft.retry_delay = Number(e.target.value)) });
  const delayField = named("retry_delay", field(t("plan.retry_delay"), retryDelay));
  // The pack size of the repository: restic's own (0), or a size of its range, in MiB.
  const packSizes = [...new Set([0, 32, 64, 128, draft.pack_size || 0])].sort((a, b) => a - b)
    .map((n) => [n, n ? `${n} MiB` : t("plan.pack_size_default")]);
  const packSize = select(packSizes, draft.pack_size || 0, { onchange: (e) => (draft.pack_size = Number(e.target.value)) });
  delayField.hidden = !draft.retries;
  const advanced = el("div", { class: "stack" },
    toggle(t("plan.enabled"), draft.enabled, t("plan.enabled_help"), (e) => (draft.enabled = e.target.checked)),
    el("h3", { text: t("plan.section_failures") }),
    el("p", { class: "muted small", text: t("plan.failures_help") }),
    el("div", { class: "grid-fields" },
      named("retries", field(t("plan.retries"), select(retryCounts, draft.retries, { onchange: (e) => {
        draft.retries = Number(e.target.value);
        delayField.hidden = !draft.retries;
      } }))),
      delayField),
    Object.assign(more(t("plan.section_repository"), t("plan.repository_help"),
      named("pack_size", field(t("plan.pack_size"), packSize, t("plan.pack_size_help")))), { open: Boolean(draft.pack_size) }),
    more(t("plan.section_monitor"), t("plan.monitor_help"),
      named("healthcheck_url", health)),
    more(t("plan.section_hooks"), t("plan.hooks_help"),
      STATE.config.hooks.length
        ? el("div", { class: "grid-fields" }, hook("before"), hook("after"), hook("failure"), hook("restore_before"), hook("restore_after"))
        : el("p", { class: "muted small", text: t("plan.no_hooks") })),
    more(t("plan.tags"), t("plan.tags_more_help"),
      named("tags", field(t("plan.tags"), tags, t("plan.tags_help")))));

  // Basic mode keeps maintenance and the advanced part as they are, and says where they are.
  if (!advancedMode()) {
    retention.append(el("p", { class: "muted small", text: t("mode.more_in_advanced") }));
    return [
      ["what", t("plan.step_what"), what],
      ["where", t("plan.step_where"), where],
      ["when", t("plan.step_when"), when_],
      ["retention", t("plan.step_retention"), retention],
    ];
  }
  return [
    ["what", t("plan.step_what"), what],
    ["where", t("plan.step_where"), where],
    ["when", t("plan.step_when"), when_],
    ["retention", t("plan.step_retention"), retention],
    ["checks", t("plan.step_checks"), checks],
    ["advanced", t("plan.step_advanced"), advanced],
  ];
}

// The section a problem's field belongs to.
function sectionOf(fieldName) {
  const top = fieldName.split(".")[0];
  const map = { name: "what", paths: "what", source: "what", source_path: "what", source_keep: "what", excludes: "what", iexcludes: "what", exclude_larger_than: "what", exclude_caches: "what", one_file_system: "what", fs_snapshot: "what", database: "what", db_password: "what", storage: "where", path: "where", own_key: "where", password: "where", compression: "where", replicas: "where", schedule: "when", start_delay: "when", rpo_hours: "when", retention: "retention", prune_schedule: "checks", prune_budget: "checks", check_schedule: "checks", check_subset: "checks", verify_schedule: "checks" };
  return map[top] || "advanced";
}

// What a step still misses before the next one: problems as the core gives them.
function stepProblems(key, draft) {
  const problems = [];
  const need = (ok, fieldName, code = "required") => ok || problems.push({ field: fieldName, code });
  if (key === "what") {
    need(draft.name.trim(), "name");
    if (dumpsDatabase(draft)) {
      if (draft.database.runtime) need(draft.database.container.trim(), "database.container");
    } else if (draft.from_storage) need(draft.source, "source", "storage_none");
    else need(draft.paths.length, "paths", "paths_none");
  } else if (key === "where") {
    need(draft.storage, "storage", "storage_none");
    need(draft.path.trim(), "path");
    draft.replicas.forEach((replica, index) => {
      need(replica.storage, `replicas.${index}.storage`, "storage_none");
      need((replica.path || "").trim(), `replicas.${index}.path`);
    });
  }
  return problems;
}

// The document sent for a draft: a secret not typed nor removed keeps the saved one.
function planDocument(draft) {
  const documentToSend = { ...draft, retention: { ...draft.retention } };
  delete documentToSend.problems;
  delete documentToSend.healthcheck_set;
  if ((documentToSend.healthcheck_url ?? null) === null) delete documentToSend.healthcheck_url;
  delete documentToSend.db_password_set;
  if ((documentToSend.db_password ?? null) === null) delete documentToSend.db_password;
  if (documentToSend.database) documentToSend.database = { ...documentToSend.database };
  return documentToSend;
}

// The password (and code) asked under errorBox, for a change that may remove snapshots
// the plan kept: the headers, or null when cancelled. wrong: why the last try was refused.
function askReauthUnder(errorBox, wrong) {
  return new Promise((resolve) => {
    const box = reauthBox();
    const panel = el("div", { class: "stack" },
      banner("warning", t("plan.reauth_retention")),
      box,
      wrong ? el("p", { class: "error", role: "alert", text: wrong }) : null);
    // The form's own buttons step aside meanwhile: the panel's are the ones to use.
    let aside = null;
    const finish = (value) => {
      panel.remove();
      if (aside) aside.hidden = false;
      resolve(value);
    };
    const go_ = button(t("action.save"), () => finish(box.headers()), "danger", "key");
    box.addEventListener("keydown", (event) => {
      if (event.key === "Enter") {
        event.preventDefault();
        go_.click();
      }
    });
    panel.append(el("div", { class: "actions" }, button(t("action.cancel"), () => finish(null), "secondary"), go_));
    errorBox.textContent = "";
    errorBox.after(panel);
    const next = panel.nextElementSibling;
    if (next && next.classList.contains("actions")) {
      aside = next;
      aside.hidden = true;
    }
    box.first().focus();
  });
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

// What to say of the first repository of a plan just saved that could not be created in a
// REST server, when its address has too many folders; tested is the server's answer.
function tooDeep(plan, tested) {
  return [plan, ...(plan.replicas || [])]
    .filter((place) => ["repo_missing", "repo_init_failed"].includes((tested[place.id] || {}).code))
    .map((place) => restDepthText(place.storage, place.path))
    .find(Boolean) || "";
}

// Save a draft: the answer, with the problems shown next to their fields in root. A
// change that may remove more snapshots asks for the password, then is sent again.
async function savePlan(draft, id, root, errorBox) {
  const send = (headers = {}) => api(id ? "PUT" : "POST", id ? `/api/v1/plans/${id}` : "/api/v1/plans", planDocument(draft), headers);
  let answer = await send();
  while (!answer.ok && ["reauth_required", "reauth_wrong", "reauth_sso"].includes(answer.data.error)) {
    const headers = await askReauthUnder(errorBox, answer.data.error === "reauth_wrong" ? errorText(answer.data) : "");
    if (!headers) break;
    answer = await send(headers);
  }
  if (!answer.ok) {
    showProblems(root, answer.data, errorBox);
    // What it is now, for when it is opened again.
    if (answer.data.error === "changed_elsewhere") await loadConfig();
    return answer;
  }
  const failed = Object.values(answer.data.tested || {}).filter((r) => r.state !== "ok");
  if (failed.length) toast(t("plan.saved_untested", { error: [t(`error.${failed[0].code || "unknown"}`, failed[0].params || {}), tooDeep(answer.data.plan, answer.data.tested)].filter(Boolean).join(" ") }), "warning");
  else toast(t("plan.saved", { name: answer.data.plan.name }), "ok");
  return answer;
}

// ---------------------------
//   Steps (new plan)
// ---------------------------

// The page of a new plan: one step at a time, then a summary that opens with the plan in
// one sentence.
async function planEditorPage(view, template = "") {
  setHeader(t("plan.new_title"), ["plans", t("nav.plans")]);
  // What the import page found is used once: going back to a new plan starts empty.
  const imported = STATE.imported || null;
  STATE.imported = null;
  const draft = imported ? importedDocument(imported) : templateDocument(template);
  // The templates, in the first step, when the files are folders of this machine.
  const picker = !imported && STATE.config.roots.backup.length
    ? templatePicker(template, (key) => {
      clear(view);
      planEditorPage(view, key);
    })
    : null;
  const sections = planSections(draft, true, picker);
  const steps = [...sections, ["summary", t("plan.step_summary"), el("div")]];
  let current = 0;
  const seen = new Set();
  const where = el("span", { class: "muted small" });
  const rail = el("ol", { class: "stepper" });
  const body = el("div", { class: "step-body" });
  const errorBox = el("p", { class: "error", role: "alert" });
  const back = button(t("action.back"), () => show(current - 1), "secondary", "arrow_left");
  const next = button(t("action.next"), () => show(current + 1), "", "arrow_right");
  const save = button(t("action.save"), () => finish(false), "secondary");
  const saveRun = button(t("action.save_and_run"), () => finish(true), "", "play");
  // The summary: what the plan will do in one sentence, then each choice. The sentence waits
  // for this step: before it, most of it would be defaults not chosen yet.
  const summary = () => el("div", { class: "stack" }, el("p", { class: "plan-sentence" }, icon("info"), el("span", { text: planSentence(draft) })), facts([
    [t("plan.name"), draft.name || "—"],
    [t("plan.what"), dumpsDatabase(draft) ? databaseText(draft) : draft.source ? sourceText(draft) : draft.paths.join(", ") || "—"],
    draft.excludes.length || draft.iexcludes.length ? [t("plan.chosen_out"), [...draft.excludes, ...draft.iexcludes].join(", ")] : null,
    [t("plan.where"), `${(storageOf(draft.storage) || {}).name || "—"} / ${draft.path || "—"}${draft.replicas.length ? ` ${t("plan.and_replicas", { count: draft.replicas.length })}` : ""}`],
    [t("plan.schedule"), draft.schedule ? describeSchedule(draft.schedule) : t("plan.manual")],
    draft.rpo_hours ? [t("plan.rpo"), rpoText(draft.rpo_hours)] : null,
    draft.low_priority ? [t("plan.low_priority"), t("value.on")] : null,
    [t("plan.retention"), describeRetention(draft.retention, draft.forget)],
    [t("kind.prune"), draft.prune_schedule ? describeSchedule(draft.prune_schedule) : t("schedule.never")],
    [t("kind.check"), draft.check_schedule ? describeSchedule(draft.check_schedule) : t("schedule.never")],
    [t("kind.verify"), draft.verify_schedule ? describeSchedule(draft.verify_schedule) : t("schedule.never")],
    shownOption(!draft.own_key) ? [t("plan.own_key"), draft.own_key ? t("value.on") : t("value.off")] : null,
  ]));
  // Forward only past steps that have what they need: the first one missing something stays.
  const show = (index) => {
    errorBox.textContent = "";
    for (let i = current; i < index && i < sections.length; i += 1) {
      const problems = stepProblems(sections[i][0], draft);
      for (const node of sections[i][2].querySelectorAll(".field-error")) node.textContent = "";
      if (problems.length) {
        index = i;
        if (i !== current) show(i);
        showProblems(sections[i][2], { error: "step_incomplete", problems }, errorBox);
        if (i !== current) return;
        break;
      }
    }
    current = Math.max(0, Math.min(steps.length - 1, index));
    seen.add(current);
    clear(rail);
    // A step seen is ticked when it has what it needs, marked when something is missing.
    const state = (i) => {
      if (i === current) return "on";
      if (!seen.has(i) || i >= sections.length) return "";
      return stepProblems(sections[i][0], draft).length ? "missing" : "done";
    };
    steps.forEach(([key, label], i) => rail.append(el("li", { class: state(i) }, button(label, () => show(i), "link"))));
    where.textContent = t("plan.step_of", { n: current + 1, count: steps.length });
    // append() writes null as text: only the parts there are.
    clear(body).append(el("h2", { text: steps[current][1] }), current === steps.length - 1 ? summary() : steps[current][2]);
    back.hidden = current === 0;
    next.hidden = current === steps.length - 1;
    save.hidden = saveRun.hidden = current !== steps.length - 1;
    // The keyboard on the step; the page scrolled to it only from another step (the new page
    // stays at its top).
    body.focus({ preventScroll: seen.size === 1 });
  };
  const finish = async (run) => {
    errorBox.textContent = "";
    save.disabled = saveRun.disabled = true;
    const holder = el("div", {}, ...sections.map(([, , node]) => node));
    const answer = await savePlan(draft, null, holder, errorBox);
    save.disabled = saveRun.disabled = false;
    if (!answer.ok) {
      // The step with the first problem, the core's words kept: going to a step clears the box.
      const said = errorBox.textContent;
      const first = (answer.data.problems || [])[0];
      if (first) show(sections.findIndex(([key]) => key === sectionOf(first.field)));
      errorBox.textContent = said;
      return;
    }
    formSaved(page);
    await refresh();
    if (run) await queue(`/api/v1/plans/${answer.data.plan.id}/run`);
    go(`plans/${answer.data.plan.id}`);
  };
  body.tabIndex = -1;
  // The buttons stay at the foot of the screen, however long the step.
  // A plan half written is not lost by going to another page unasked, nor by the page drawing
  // itself again when an operation starts or ends (data-editing: ui.js, busy()).
  const page = guardForm(el("div", { class: "editor", "data-editing": "" }));
  // An imported repository: said at the top of the card, in every step.
  const notice = imported ? [banner("info", t("import.editing", { count: imported.snapshots, n: number(imported.snapshots) }))] : [];
  page.append(rail, card(null, null, ...notice, body, errorBox, el("div", { class: "actions step-actions" }, back, where, el("span", { class: "spacer" }), next, save, saveRun)));
  view.append(page);
  show(0);
}

// ---------------------------
//   Import
// ---------------------------

// The page that imports a repository that is already in a storage (made by restic, by
// another program that writes restic repositories, or by a QuickRest that is no more):
// where it is and its password, what it holds, then the editor of a new plan filled with it.
async function planImportPage(view) {
  setHeader(t("import.title"), ["plans", t("nav.plans")]);
  // A password typed for an import that was left is forgotten.
  STATE.imported = null;
  const storages = STATE.config.storages.map((s) => [s.id, s.name]);
  if (!storages.length) {
    view.append(card(null, null, empty("storage", t("plan.storage_first"), button(t("action.add_storage"), () => go("storages/new"), "", "plus"))));
    return;
  }
  const storage = select(storages, storages[0][0]);
  const path = textInput("", { class: "mono", placeholder: "backups/nas" });
  const password = secretInput(false);
  const error = el("p", { class: "error", role: "alert" });
  const found = el("div", { class: "stack" });
  const day = (time) => new Date(time).toLocaleDateString(I18N.locale, { dateStyle: "medium" });
  const form = el("div", { class: "stack" });
  const open = button(t("action.import_open"), async () => {
    error.textContent = "";
    clear(found);
    open.disabled = true;
    const where = { storage: storage.value, path: path.value.trim(), password: password.value };
    const answer = await api("POST", `/api/v1/storages/${where.storage}/repository`, { path: where.path, password: where.password });
    open.disabled = false;
    if (!answer.ok) {
      showProblems(form, answer.data, error);
      return;
    }
    showProblems(form, {}, null);
    const data = answer.data;
    found.append(...[
      el("h3", { text: t("import.found") }),
      facts([
        [t("import.snapshots"), data.snapshots ? t("import.snapshots_value", { count: data.snapshots, n: number(data.snapshots), first: day(data.first), last: day(data.last) }) : t("import.snapshots_none")],
        data.hosts.length ? [t("import.hosts"), data.hosts.join(", ")] : null,
        data.paths.length ? [t("import.paths"), data.paths.join(", ")] : null,
      ]),
      // A QuickRest configuration in it brings every plan back at once, on an empty install.
      data.config ? banner("info", t("import.has_config"), button(t("bring_back.title"), () => go("settings/backup"), "secondary small")) : null,
      el("p", { class: "muted small", text: t("import.kept") }),
      el("div", { class: "actions" }, button(t("action.import_plan"), () => {
        STATE.imported = { ...where, snapshots: data.snapshots, paths: data.paths, excludes: data.excludes };
        go("plans/new");
      }, "", "arrow_right")),
    ].filter(Boolean));
  }, "", "search");
  form.append(
    el("p", { class: "muted", text: t("import.help") }),
    el("div", { class: "grid-fields" },
      named("storage", field(t("plan.storage"), storage)),
      named("path", field(t("plan.path"), path, t("import.path_help")))),
    el("div", { class: "actions start" }, button(t("action.browse_storage"), () => pickStoragePath(storage.value, "", (picked) => (path.value = picked)), "secondary small", "folder")),
    named("password", field(t("import.password"), password, t("import.password_help"))),
    error,
    el("div", { class: "actions" }, open));
  // What was typed and found stays when an operation starts or ends (ui.js, busy()).
  view.append(el("div", { "data-editing": "" }, card(null, null, form, found)));
}

// ---------------------------
//   In one sentence
// ---------------------------

// What a plan being written will do, in one sentence: when, what, where, what it keeps, and
// where it copies. A part not chosen yet shows as a dash.
function planSentence(draft) {
  const storage = storageOf(draft.storage);
  const text = t("plan.sentence", {
    when: draft.schedule ? describeSchedule(draft.schedule) : t("plan.sentence_manual"),
    what: planWhat(draft, true),
    where: storage ? `${storage.name}${draft.path ? ` / ${draft.path}` : ""}` : "—",
    keep: !draft.forget || keepsAll(draft.retention) ? t("plan.sentence_keep_all") : describeRetention(draft.retention, draft.forget),
  });
  const copies = (draft.replicas || []).map((r) => (storageOf(r.storage) || {}).name).filter(Boolean);
  return copies.length ? `${text} ${t("plan.sentence_copies", { where: copies.join(", ") })}` : text;
}

// The sentence of a plan, kept in step with root: any typing, choice or click in it
// writes the sentence again once the draft took the change. Used by the editor of a saved
// plan, whose every value is a choice already made.
function sentenceOf(draft, root) {
  const line = el("p", { class: "plan-sentence", "aria-live": "polite" }, icon("info"), el("span", { text: planSentence(draft) }));
  const redo = () => requestAnimationFrame(() => (line.lastChild.textContent = planSentence(draft)));
  for (const kind of ["input", "change", "click"]) root.addEventListener(kind, redo);
  return line;
}

// ---------------------------
//   Side panel (existing plan)
// ---------------------------

// Edit a plan in the side panel, its sections as tabs, open on the section asked for.
function editPlanPanel(shown, section = "what") {
  // As it is now: the page that offers this may have been drawn before it changed.
  const plan = planOf(shown.id) || shown;
  const draft = JSON.parse(JSON.stringify(plan));
  const sections = planSections(draft, false);
  const errorBox = el("p", { class: "error", role: "alert" });
  const holder = el("div");
  const save = button(t("action.save"), async () => {
    errorBox.textContent = "";
    save.disabled = true;
    const answer = await savePlan(draft, plan.id, holder, errorBox);
    save.disabled = false;
    if (!answer.ok) {
      const first = (answer.data.problems || [])[0];
      if (first && sections.some(([k]) => k === sectionOf(first.field))) chooser.show(sectionOf(first.field));
      return;
    }
    closePanel();
    await refresh();
  }, "", "check");
  const chooser = { show: () => {} };
  const bar = el("div", { class: "tabbar", role: "tablist" });
  const show = (key) => {
    clear(bar);
    for (const [k, label] of sections) bar.append(el("button", { type: "button", role: "tab", class: k === key ? "on" : "", "aria-selected": String(k === key), onclick: () => show(k) }, label));
    for (const [k, , node] of sections) node.hidden = k !== key;
    // Tabs that scroll (a phone): the one shown in sight, chosen or opened by a problem.
    const on = bar.querySelector("button.on");
    if (on && bar.isConnected) on.scrollIntoView({ block: "nearest", inline: "nearest" });
  };
  chooser.show = show;
  holder.append(...sections.map(([, , node]) => node));
  openPanel(t("plan.edit_title", { name: plan.name }), el("div", { class: "stack" }, sentenceOf(draft, holder), bar, holder, errorBox, el("div", { class: "actions sticky" }, button(t("action.cancel"), leavePanel, "secondary"), save)));
  // A section basic mode leaves out opens on the first one.
  show(sections.some(([k]) => k === section) ? section : "what");
}
