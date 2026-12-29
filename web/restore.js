"use strict";

// Restoring files of a snapshot: where to (a new folder, a folder chosen, or back where
// they were), what happens to the files already there, a preview of what would change,
// and the restore itself.
//
// The server decides what is allowed: a new folder only in RESTORE_ROOTS, anything that
// writes over files only in RESTORE_INPLACE_ROOTS, and in place only inside what the plan
// backs up. The page shows the choices that are closed too, with the line root adds to
// open them, and never sends a restore over files before its preview was seen.

// ---------------------------
//   Names and choices
// ---------------------------

// The name proposed for a new folder: "restore-<plan>-<date>-<time>", from the plan's
// name in letters, digits and dashes.
function restoreFolderName(planName) {
  const slug = (planName || "").toLowerCase().normalize("NFKD").replace(/[^a-z0-9]+/g, "-").slice(0, 25).replace(/^-+|-+$/g, "");
  const now = new Date();
  const two = (n) => String(n).padStart(2, "0");
  const stamp = `${now.getFullYear()}${two(now.getMonth() + 1)}${two(now.getDate())}-${two(now.getHours())}${two(now.getMinutes())}`;
  return ["restore", slug, stamp].filter(Boolean).join("-");
}

// Whether path is root or inside it.
function pathWithin(path, root) {
  return root === "/" || path === root || path.startsWith(`${root}/`);
}

// The plan of a repository (its own, or one of its copies).
function planOfRepo(repo) {
  const found = (STATE.config.repos || []).find((r) => r.id === repo);
  return (STATE.config.plans || []).find((p) => p.id === (found ? found.plan : repo)) || null;
}

// Why paths cannot go back where they were, as a text to show; "" when they can. The
// server checks again: this only spares a request that would be refused.
function inPlaceClosed(plan, paths) {
  const roots = STATE.config.roots.inplace || [];
  if (!plan || (plan.database && plan.database.kind) || plan.source) return t("restore.in_place_folders_only");
  const mine = paths.filter((p) => (plan.paths || []).some((root) => pathWithin(p, root)));
  if (mine.length !== paths.length) return t("restore.in_place_outside_plan");
  if (paths.every((p) => roots.some((root) => pathWithin(p, root)))) return "";
  // The folders of the plan that hold what was chosen: what root would allow.
  const wanted = (plan.paths || []).filter((root) => paths.some((p) => pathWithin(p, root)));
  const key = inContainer() ? "restore.in_place_closed_container" : hasAllow() ? "restore.in_place_closed_command" : "restore.in_place_closed";
  return t(key, { line: allowing("RESTORE_INPLACE_ROOTS", roots, wanted, "--in-place") });
}

// Whether one path can be put back where it was with one click (inPlaceClosed says why not).
function canPutBack(repo, path) {
  return can("restore") && !inPlaceClosed(planOfRepo(repo), [path]);
}

// ---------------------------
//   Folder picker
// ---------------------------

// The folders of RESTORE_INPLACE_ROOTS under input, to choose one by opening them: a
// list that follows what is typed in input once shown.
function restoreFolderPicker(input) {
  const list = el("div", { class: "folder-picker", hidden: true });
  // Which folder was asked for last: the answer for one before it, come late, is not shown.
  let latest = 0;
  const show = async (path) => {
    const mine = latest += 1;
    const answer = path ? await api("GET", `/api/v1/restore/folders?path=${encodeURIComponent(path)}`) : { ok: false };
    // Nothing typed, or a folder that is not there yet (it will be made): the roots instead.
    const data = answer.ok ? answer.data : (await api("GET", "/api/v1/restore/folders")).data;
    if (mine !== latest || !data || !data.folders) return;
    const at = data.path || "";
    const open = (folder) => {
      input.value = folder;
      input.dispatchEvent(new Event("input"));
      show(folder);
    };
    const above = at && (STATE.config.roots.inplace || []).includes(at) ? "" : at.replace(/\/[^/]+$/, "");
    clear(list).append(...[
      el("p", { class: "muted small", text: at ? t("restore.folders_of", { path: at }) : t("restore.folders_roots") }),
      el("ul", {},
        at ? el("li", {}, button("..", () => (above ? open(above) : show("")), "link", "arrow_left")) : null,
        data.folders.map((name) => el("li", {}, button(name, () => open(at ? `${at}/${name}` : name), "link", "folder"))),
        data.folders.length ? null : el("li", { class: "muted small", text: t("restore.folders_none") })),
      data.truncated ? el("p", { class: "warning small", text: t("snapshot.truncated") }) : null,
    ].filter(Boolean));
  };
  const toggleList = button(t("action.browse"), () => {
    list.hidden = !list.hidden;
    if (!list.hidden) show(input.value.trim());
  }, "secondary small", "folder");
  // Show the list at once: with nothing typed, the folders to start from.
  const open = () => {
    list.hidden = false;
    show(input.value.trim());
  };
  return { button: toggleList, list, open };
}

// ---------------------------
//   Preview
// ---------------------------

// How many changes of a preview the page lists.
const RESTORE_CHANGES_SHOWN = 200;

// What a restore would do, as the server previewed it: the counts, the space, and the
// first changes by name.
function restorePreviewNode(seen, writesOver) {
  // The look of the comparison of two snapshots: the same signs and colors.
  const tile = (cls, sign, count, label) => el("div", { class: `diff-tile ${cls}` }, el("strong", { class: "num", text: `${count ? sign : ""}${number(count)}` }), el("span", { text: label }));
  const short = seen.free !== null && seen.free !== undefined && seen.bytes > seen.free;
  const marks = { add: ["+", "ok"], replace: ["~", "warn"], delete: ["−", "bad"] };
  const rows = seen.changes.slice(0, RESTORE_CHANGES_SHOWN).map((c) => el("tr", {},
    el("td", { class: `diff-sign ${marks[c.action][1]}`, title: t(`restore.change_${c.action}`), text: marks[c.action][0] }),
    el("td", { class: "mono small", text: c.path })));
  const nothing = !seen.add && !seen.replace && !seen.delete;
  // What a rollback leaves though the snapshot does not hold it.
  const spared = seen.spared || [];
  return el("div", { class: "stack restore-preview" },
    el("div", { class: "diff-tiles" },
      tile(seen.add ? "ok" : "", "+", seen.add, t("restore.preview_add")),
      writesOver ? tile(seen.replace ? "warn" : "", "~", seen.replace, t("restore.preview_replace")) : null,
      writesOver ? tile(seen.delete ? "bad" : "", "−", seen.delete, t("restore.preview_delete")) : null,
      writesOver ? tile("", "", seen.same, t("restore.preview_same")) : null),
    el("p", { class: short ? "error" : "muted small", text: seen.free === null || seen.free === undefined
      ? t("restore.preview_bytes", { size: bytes(seen.bytes) })
      : t(short ? "restore.preview_no_space" : "restore.preview_space", { size: bytes(seen.bytes), free: bytes(seen.free) }) }),
    seen.partial ? banner("warning", t("restore.preview_partial")) : null,
    spared.length ? el("div", { class: "stack" },
      el("p", { class: "muted small", text: t("restore.preview_spared") }),
      el("ul", { class: "mono small" }, spared.slice(0, RESTORE_CHANGES_SHOWN).map((path) => el("li", { text: path })))) : null,
    (seen.untouched || []).length ? el("div", { class: "stack" },
      el("p", { class: "muted small", text: t("restore.preview_untouched") }),
      el("ul", { class: "mono small" }, seen.untouched.map((path) => el("li", { text: path })))) : null,
    nothing && !seen.partial ? el("p", { class: "muted", text: t("restore.preview_nothing") }) : null,
    rows.length ? el("div", { class: "table-scroll tall" }, el("table", { class: "list" }, el("tbody", {}, rows))) : null,
    seen.truncated || seen.changes.length > RESTORE_CHANGES_SHOWN ? el("p", { class: "muted small", text: t("restore.preview_more", { shown: Math.min(seen.changes.length, RESTORE_CHANGES_SHOWN) }) }) : null);
}

// ---------------------------
//   The restore box
// ---------------------------

// Restore what paths() gives of a snapshot: where to, what happens to the files there,
// the preview and the button. done() runs once the restore is queued. preset opens it on
// a choice: { into, existing, keepCurrent } (the one-click "put back").
function restoreBox(repo, snap, paths, done = closeDialog, preset = {}) {
  const plan = planOfRepo(repo);
  const roots = STATE.config.roots;
  const newRoots = roots.restore || [];
  const overRoots = roots.inplace || [];
  // With the plan's own repository lost, or its disk away, which is what one restores from a copy
  // for, nothing can be backed up first.
  const main = STATE.config.repos.find((one) => plan && one.id === plan.id && one.id !== repo);
  const disk = main && STATE.status && STATE.status.disks && STATE.status.disks[main.storage];
  const lost = Boolean(main && ((disk && !disk.present) || (main.tested && main.tested.state === "failed")));
  const state = {
    into: preset.into || (newRoots.length ? "new" : overRoots.length ? "folder" : "new"),
    existing: preset.existing || "keep",
    fullPaths: false,
    backupFirst: !lost,
    keepCurrent: preset.keepCurrent !== false,
    // Asked for where the disk is not mounted, once the page said so.
    withoutDisk: false,
    // Which of the two it was: restore_unmounted, or restore_inside for the files of the container.
    refused: "",
    previewed: null,
    understood: false,
  };
  const rootSelect = select(newRoots.map((r) => [r, r]), newRoots[0]);
  const nameInput = textInput(restoreFolderName(plan && plan.name), { maxlength: 64 });
  const folderInput = textInput("", { placeholder: overRoots[0] ? `${overRoots[0]}/…` : "", class: "mono" });
  const picker = restoreFolderPicker(folderInput);
  const error = el("p", { class: "error", role: "alert" });
  const options = el("div", { class: "stack" });
  const result = el("div", { class: "stack", "aria-live": "polite" });
  const actions = el("div", { class: "stack" });

  // What is chosen now, and whether it is one file alone (which can be kept beside the
  // one restored): preset.oneFile says so, or tells when asked.
  const chosen = () => paths();
  const oneFile = () => (typeof preset.oneFile === "function" ? preset.oneFile() : Boolean(preset.oneFile));
  const writesOver = () => state.into !== "new";
  const oneFolder = () => {
    const list = chosen();
    const above = (p) => p.replace(/\/[^/]+$/, "") || "/";
    return !list.includes("/") && list.every((p) => above(p) === above(list[0])) && above(list[0]) !== "/";
  };
  // The body of the request for the choices as they are.
  const body = () => {
    const data = { snapshot: snap.id, paths: chosen(), into: state.into };
    if (state.into === "new") Object.assign(data, { root: rootSelect.value, name: nameInput.value, full_paths: state.fullPaths || !oneFolder() });
    if (state.into === "folder") Object.assign(data, { folder: folderInput.value.trim(), existing: state.existing, full_paths: state.fullPaths || !oneFolder() });
    if (state.into === "in_place") {
      const keeps = state.keepCurrent && ["newer", "replace"].includes(state.existing) && oneFile();
      Object.assign(data, { existing: state.existing, backup_first: state.backupFirst, keep_current: Boolean(keeps) });
    }
    if (state.withoutDisk) data.without_disk = true;
    return data;
  };
  // Any change of a choice makes the preview seen stale.
  const changed = () => {
    state.previewed = null;
    state.understood = false;
    state.withoutDisk = false;
    error.textContent = "";
    clear(result);
    drawActions();
  };
  for (const input of [rootSelect, nameInput, folderInput]) input.addEventListener("input", changed);

  const closed = () => (state.into === "in_place" ? inPlaceClosed(plan, chosen()) : state.into === "folder" && !overRoots.length
    ? t(hasAllow() ? "restore.folder_closed_command" : "restore.folder_closed", { line: allowing("RESTORE_INPLACE_ROOTS", [], [newRoots[0] || "/srv/restore"], "--in-place") })
    : state.into === "new" && !newRoots.length ? t("check.roots_unset", { name: "RESTORE_ROOTS" }) : "");

  // The fields under the destination: they depend on it.
  const drawOptions = () => {
    clear(options);
    const why = closed();
    if (why) {
      options.append(banner("info", why));
      return;
    }
    if (state.into === "new") options.append(el("div", { class: "grid-fields" }, field(t("restore.root"), rootSelect), field(t("restore.name"), nameInput, t("restore.help"))));
    if (state.into === "folder") {
      options.append(field(t("restore.folder"), el("div", { class: "folder-field" }, folderInput, picker.button), t("restore.folder_help"), true), picker.list);
      // Nothing typed yet: the folders to choose from, without a click.
      if (!folderInput.value.trim() && picker.list.hidden) picker.open();
    }
    if (state.into === "in_place") options.append(el("p", { class: "muted small", text: [t("restore.in_place_help"), plan && standStill(plan) ? t("restore.containers_help") : ""].filter(Boolean).join(" ") }));
    if (state.into !== "in_place" && oneFolder()) {
      options.append(toggle(t("restore.full_paths"), state.fullPaths, t("restore.full_paths_help", { path: chosen()[0] }), (e) => {
        state.fullPaths = e.target.checked;
        changed();
      }));
    }
    if (writesOver()) {
      const kinds = ["keep", "newer", "replace", ...(state.into === "in_place" ? ["rollback"] : [])];
      if (!kinds.includes(state.existing)) state.existing = "keep";
      const help = el("small", { class: state.existing === "rollback" ? "warning" : "muted", text: t(`restore.existing_${state.existing}_help`) });
      options.append(field(t("restore.existing"), segmented(kinds.map((k) => [k, t(`restore.existing_${k}`)]), state.existing, (value) => {
        state.existing = value;
        drawOptions();
        changed();
      }), "", true), help);
    }
    if (state.into === "in_place") {
      options.append(toggle(t("restore.backup_first"), state.backupFirst, t(lost ? "restore.backup_first_lost" : "restore.backup_first_help"), (e) => {
        state.backupFirst = e.target.checked;
        changed();
      }));
      if (oneFile() && ["newer", "replace"].includes(state.existing)) {
        options.append(toggle(t("restore.keep_current"), state.keepCurrent, t("restore.keep_current_help"), (e) => {
          state.keepCurrent = e.target.checked;
          changed();
        }));
      }
    }
  };

  // Ask the server what the restore would do, and show it.
  const preview = async () => {
    error.textContent = "";
    clear(result).append(el("p", { class: "muted", text: t("restore.previewing") }));
    const sent = JSON.stringify(body());
    const answer = await api("POST", `/api/v1/repos/${repo}/restore/preview`, body());
    // A choice changed while the server worked: this answer is for another restore.
    if (sent !== JSON.stringify(body())) return;
    clear(result);
    if (!answer.ok) {
      refused(answer.data);
      return;
    }
    state.previewed = answer.data;
    if (state.withoutDisk) result.append(banner("warning", t(state.refused === "restore_inside" ? "restore.inside_note" : "restore.without_disk_note")));
    result.append(restorePreviewNode(answer.data, writesOver()));
    drawActions();
  };

  // Say why the server refused. Where the disk is not mounted, or nothing is and the files would stay inside the
  // container, one may go on all the same, after a preview that says how much room there is on the disk under it.
  const refused = (data) => {
    state.refused = data.error;
    if (!["restore_unmounted", "restore_inside"].includes(data.error)) {
      error.textContent = errorText(data);
      return;
    }
    clear(result).append(banner("warning", errorText(data), button(t("restore.without_disk"), () => {
      state.withoutDisk = true;
      preview();
    }, "secondary small")));
  };

  // Queue the restore; over files, with the password (and a second admin, with four eyes on).
  const run = async (headers = {}) => {
    const answer = await api("POST", `/api/v1/repos/${repo}/restore`, body(), headers);
    await loadStatus();
    if (answer.ok) {
      queuedToast(answer.data.id);
      done();
      return;
    }
    refused(answer.data);
  };

  // The buttons: a new folder is restored at once (a preview is offered); a restore over
  // files only after its preview, with the password again.
  const drawActions = () => {
    clear(actions);
    if (closed()) return;
    if (!writesOver()) {
      actions.append(el("div", { class: "actions" },
        button(t("action.preview"), preview, "secondary", "search"),
        button(t("action.restore"), () => {
          error.textContent = "";
          return run();
        }, "", "restore")));
      return;
    }
    const seen = state.previewed;
    if (!seen) {
      actions.append(el("p", { class: "muted small", text: t("restore.preview_first") }), el("div", { class: "actions" }, button(t("action.preview"), preview, "", "search")));
      return;
    }
    const short = seen.free !== null && seen.free !== undefined && seen.bytes > seen.free;
    const nothing = !seen.add && !seen.replace && !seen.delete && !seen.partial;
    if (nothing) {
      actions.append(el("div", { class: "actions" }, button(t("action.preview_again"), preview, "secondary", "refresh")));
      return;
    }
    const box = reauthBox();
    const go_ = button(t(state.existing === "rollback" ? "action.roll_back" : "action.restore"), async () => {
      go_.disabled = true;
      error.textContent = "";
      await run(box.headers());
      go_.disabled = false;
    }, state.existing === "rollback" || seen.delete ? "danger" : "", "restore");
    // A preview that was stopped did not see everything, and what does not seem to fit may be holes,
    // which take no room: said, and agreed to, before going on.
    const agree = seen.partial || short ? toggle(t(short ? "restore.short_agree" : "restore.partial_agree"), false, short ? t("restore.short_agree_help") : "", (e) => (go_.disabled = !e.target.checked)) : null;
    go_.disabled = Boolean(agree);
    actions.append(...[
      el("p", { class: "muted small", text: t("restore.reauth") }),
      box, agree,
      el("div", { class: "actions" }, button(t("action.preview_again"), preview, "secondary", "refresh"), go_),
    ].filter(Boolean));
  };

  const kinds = [["new", t("restore.into_new")], ["folder", t("restore.into_folder")], ["in_place", t("restore.into_in_place")]];
  const where = segmented(kinds, state.into, (value) => {
    state.into = value;
    drawOptions();
    changed();
  });
  drawOptions();
  drawActions();
  const node = el("div", { class: "restore-box" },
    el("h3", { text: t("restore.title") }),
    field(t("restore.into"), where, "", true),
    options, result, error, actions);
  // The list of what is chosen may change under the box (ticks in the browser): the
  // caller says so, and the preview seen no longer holds.
  node.changed = () => {
    drawOptions();
    changed();
  };
  return node;
}

// Put one file or folder of a snapshot back where it was: the restore box opened on
// that choice, with the file in place kept beside the one restored.
function putBackDialog(repo, snap, path, isFile, done = closeDialog) {
  const name = path.slice(path.lastIndexOf("/") + 1) || path;
  openDialog(t("restore.put_back_title", { name }), el("div", { class: "stack" },
    el("p", { class: "muted", text: t("restore.put_back_text", { path }) }),
    restoreBox(repo, snap, () => [path], done, { into: "in_place", existing: "replace", oneFile: isFile })));
}
