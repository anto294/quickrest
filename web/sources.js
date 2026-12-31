"use strict";

// What a plan backs up: folders of this machine, or a folder of a storage.
//
// Folders of this machine are picked in a tree of the folders and files inside BACKUP_ROOTS.
// A ticked folder or file goes into the plan's paths; unticking something inside a ticked
// folder adds its exact path to the excludes (a restic pattern anchored at "/", with the
// pattern characters escaped). Patterns typed by hand stay as they are.

// ---------------------------
//   Paths and patterns
// ---------------------------

// A path as a restic exclude pattern matching only itself.
function globEscape(path) {
  return path.replace(/[\\*?[]/g, (c) => `\\${c}`);
}

// The path an exclude pattern stands for, when it is one exact absolute path; else null.
function exactPath(pattern) {
  if (!pattern.startsWith("/")) return null;
  let out = "";
  for (let i = 0; i < pattern.length; i += 1) {
    const c = pattern[i];
    if (c === "\\") {
      i += 1;
      out += pattern[i] ?? "";
    } else if ("*?[".includes(c)) {
      return null;
    } else {
      out += c;
    }
  }
  return out.length > 1 ? out.replace(/\/+$/, "") : out;
}

// Whether path is folder itself or inside it.
function isUnder(path, folder) {
  return path === folder || path.startsWith(folder.endsWith("/") ? folder : `${folder}/`);
}

// How path stands in a draft: on (backed up), off, partial (some of it), or blocked (inside
// an excluded folder: untick that folder first).
function sourceState(draft, path) {
  const excluded = draft.excludes.map(exactPath).filter(Boolean);
  const include = draft.paths.filter((p) => isUnder(path, p)).sort((a, b) => b.length - a.length)[0];
  if (include) {
    if (excluded.includes(path)) return "off";
    if (excluded.some((e) => e !== path && isUnder(path, e) && isUnder(e, include))) return "blocked";
    return excluded.some((e) => e !== path && isUnder(e, path)) ? "partial" : "on";
  }
  return draft.paths.some((p) => isUnder(p, path)) ? "partial" : "off";
}

// Tick or untick path in a draft (changed in place).
function toggleSource(draft, path) {
  const state = sourceState(draft, path);
  const inside = (p) => p !== path && isUnder(p, path);
  // Whatever was chosen inside path is decided again by path itself.
  draft.excludes = draft.excludes.filter((e) => !(exactPath(e) && inside(exactPath(e))));
  draft.paths = draft.paths.filter((p) => !inside(p));
  if (state === "on" || state === "partial") {
    if (draft.paths.includes(path)) draft.paths = draft.paths.filter((p) => p !== path);
    else if (draft.paths.some((p) => isUnder(path, p))) draft.excludes = [...draft.excludes, globEscape(path)];
  } else if (state === "off") {
    const exact = draft.excludes.filter((e) => exactPath(e) === path);
    if (exact.length) draft.excludes = draft.excludes.filter((e) => exactPath(e) !== path);
    else draft.paths = [...draft.paths, path];
  }
}

// ---------------------------
//   The tree
// ---------------------------

// The tree of the backup roots for a draft; onchange runs after each tick. The node's
// update() redraws the ticks after the draft changed elsewhere.
function sourceTree(draft, onchange) {
  const boxes = new Map();
  const tree = el("div", { class: "tree", role: "tree", "aria-label": t("plan.paths") });
  // Every checkbox shows its path's state again.
  const update = () => {
    for (const [path, box] of boxes) {
      const state = sourceState(draft, path);
      box.checked = state === "on";
      box.indeterminate = state === "partial";
      box.disabled = state === "blocked";
      box.closest(".tree-row").classList.toggle("left-out", state === "off" || state === "blocked");
    }
  };
  // One row: a caret for folders, the checkbox, the name and, for files, the size; for a link where
  // it leads (to), since a backup has the link and not that.
  const row = (path, name, folder, size, to = "") => {
    const box = el("input", { type: "checkbox", "aria-label": name, onchange: () => {
      toggleSource(draft, path);
      update();
      onchange();
    } });
    boxes.set(path, box);
    const children = el("div", { class: "tree-children", role: "group", hidden: true });
    const caret = folder ? el("button", { type: "button", class: "tree-caret", "aria-label": t("plan.open_folder", { name }), "aria-expanded": "false", onclick: async () => {
      const open = children.hidden;
      caret.setAttribute("aria-expanded", String(open));
      caret.classList.toggle("open", open);
      children.hidden = !open;
      if (open && !children.dataset.loaded) await load(path, children);
    } }, icon("chevron")) : el("span", { class: "tree-caret" });
    const line = el("div", { class: "tree-row", role: "treeitem" }, caret, el("label", {}, box, icon(folder ? "folder" : "file"),
      el("span", { class: "tree-text" }, el("span", { class: "tree-name", text: name }), to ? el("small", { class: "muted", text: t("plan.link_to", { to }) }) : null)),
      folder || to ? null : el("span", { class: "muted small", text: bytes(size) }));
    return el("div", { class: "tree-node" }, line, children);
  };
  // Fill a folder's children from the core.
  const load = async (path, into) => {
    into.dataset.loaded = "1";
    clear(into).append(el("p", { class: "muted small", text: t("message.loading") }));
    const answer = await api("GET", `/api/v1/browse?path=${encodeURIComponent(path)}`);
    clear(into);
    if (!answer.ok) {
      into.append(el("p", { class: "error small", text: errorText(answer.data) }));
      delete into.dataset.loaded;
      return;
    }
    const base = (name) => (path ? `${path.replace(/\/$/, "")}/${name}` : name);
    for (const name of answer.data.folders) into.append(row(base(name), path ? name : base(name), true, 0));
    for (const file of answer.data.files || []) into.append(row(base(file.name), file.name, false, file.size, file.to));
    if (!answer.data.folders.length && !(answer.data.files || []).length) into.append(el("p", { class: "muted small", text: (!path && nothingThere()) || t("plan.folder_empty") }));
    if (answer.data.truncated) into.append(el("p", { class: "warning small", text: t("plan.folders_truncated") }));
    update();
  };
  if (!STATE.config.roots.backup.length) {
    tree.append(el("p", { class: "muted", text: t("check.roots_unset", { name: "BACKUP_ROOTS" }) }));
  } else {
    load("", tree).then(() => {
      // One root: open it at once.
      const carets = tree.querySelectorAll(":scope > .tree-node > .tree-row > .tree-caret");
      if (carets.length === 1) carets[0].click();
    });
  }
  tree.update = update;
  return tree;
}

// None of the folders that may be backed up is there: in words, "" when one is.
function nothingThere() {
  const missing = ((STATE.status || {}).checks || []).find((check) => check.code === "roots_missing");
  return missing ? t("check.roots_missing", missing.params) : "";
}

// ---------------------------
//   A folder of a storage
// ---------------------------

// The rclone storages a plan may back up from (a cloud, a server).
function sourceStorages() {
  return STATE.config.storages.filter((s) => s.kind === "rclone");
}

// Whether a storage shows QuickRest only the files that it makes there. So it is of Google Drive and of OneDrive,
// unless somebody lets it see the whole as the storage is made (signin.js).
function showsItsOwnAlone(storage) {
  const { rclone_type: type, options = {} } = storage || {};
  if (type === "onedrive") return OF_OWN_FOLDER.test(options.access_scopes || "");
  return type === "drive" && options.scope === DRIVE_OWN_FILES;
}

// What a plan backs up from a storage, short: "Storage: /folder".
function sourceText(plan) {
  const storage = storageOf(plan.source);
  return `${storage ? storage.name : plan.source}: /${plan.source_path || ""}`;
}

// The names of the databases a plan can dump.
const DB_KINDS = { postgresql: "PostgreSQL", mysql: "MySQL", mariadb: "MariaDB" };

// Whether a plan (or a draft) dumps a database.
function dumpsDatabase(plan) {
  return Boolean(plan.database && plan.database.kind);
}

// A plan's database, short: "PostgreSQL nextcloud in db-1".
function databaseText(plan) {
  const db = plan.database;
  const name = db.name || t("db.all");
  const where = db.container ? ` ${t("db.in_container", { container: db.container })}` : "";
  return `${DB_KINDS[db.kind] || db.kind} ${name}${where}`;
}

// The file a plan's dump is in the snapshots, as the core names it.
function dumpFileName(db) {
  const name = db.name || "all-databases";
  return db.container ? `${db.kind}-${db.container}-${name}.sql` : `${db.kind}-${name}.sql`;
}

// The local copy of a plan's storage folder: STAGING_DIR/<plan ID>.
function copyPath(draft) {
  const staging = STATE.config.staging;
  if (!staging) return "—";
  return `${staging.path.replace(/\/$/, "")}/${draft.id || t("source.plan_id")}`;
}

// The part of the editor for a folder of a storage: which storage and folder, then how a
// backup goes, in three steps, with the real place of the copy and the room there.
function storageSourcePart(draft) {
  const storages = sourceStorages();
  if (!storages.length) {
    return el("div", { class: "stack" },
      banner("info", t("source.no_storage"), button(t("action.add_storage"), () => go("storages/new"), "secondary")));
  }
  const how = el("ol", { class: "source-steps" });
  // A backup of it would find nothing of one's own.
  const alone = el("div", {});
  const drawHow = () => {
    const storage = storageOf(draft.source);
    alone.hidden = !showsItsOwnAlone(storage);
    clear(alone).append(alone.hidden ? "" : banner("warning", t("source.own_alone", { name: storage.name })));
    clear(how).append(
      el("li", {}, el("span", { text: t("source.step_download", { from: sourceText(draft) }) }), " ", el("code", { class: "mono", text: copyPath(draft) })),
      el("li", { text: t("source.step_backup") }),
      el("li", { text: draft.source_keep ? t("source.step_next_kept") : t("source.step_next_dropped") }));
  };
  const pathInput = textInput(draft.source_path, { class: "mono", placeholder: "Photos", oninput: (e) => {
    draft.source_path = e.target.value.trim();
    drawHow();
  } });
  const storageSelect = select(storages.map((s) => [s.id, s.name]), draft.source, { onchange: (e) => {
    draft.source = e.target.value;
    drawHow();
  } });
  const browse = button(t("action.browse_storage"), () => pickStoragePath(draft.source, draft.source_path, (path) => {
    draft.source_path = path;
    pathInput.value = path;
    drawHow();
  }), "secondary small", "folder");
  const staging = STATE.config.staging;
  const room = staging && typeof staging.free === "number" ? t("source.space", { free: bytes(staging.free) }) : t("source.space_unknown");
  const keep = shownOption(draft.source_keep) && toggle(t("source.keep"), draft.source_keep, t("source.keep_help"), (e) => {
    draft.source_keep = e.target.checked;
    drawHow();
  });
  drawHow();
  return el("div", { class: "stack" },
    el("div", { class: "grid-fields" },
      named("source", field(t("source.storage_field"), storageSelect)),
      named("source_path", field(t("source.path"), pathInput, t("source.path_help")))),
    alone,
    el("div", { class: "actions start" }, browse),
    el("section", { class: "source-how" },
      el("h4", { text: t("source.how_title") }),
      how,
      el("p", { class: "muted small", text: room })),
    keep);
}

// Whether the repository's storage refuses deletions (append-only): nothing is forgotten nor
// pruned there from QuickRest.
function appendOnlyRepo(repoId) {
  const repo = STATE.config.repos.find((r) => r.id === repoId);
  const storage = repo && STATE.config.storages.find((s) => s.id === repo.storage);
  return Boolean(storage && storage.append_only);
}

// A recovery point objective in words: none, hours, days or weeks.
function rpoText(hours) {
  if (!hours) return t("rpo.none");
  if (hours % 168 === 0) return t("rpo.weeks", { count: hours / 168 });
  if (hours % 24 === 0) return t("rpo.days", { count: hours / 24 });
  return t("rpo.hours", { count: hours });
}
