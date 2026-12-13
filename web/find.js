"use strict";

// "I lost a file": pick a plan, type a part of the name, see every version the backups
// hold (a version is a file as it was, kept by one or more backups in a row), then
// download it or restore it into a new folder.

// ---------------------------
//   Settings
// ---------------------------

// The paths shown at most; the rest asks for more of the name.
const FIND_SHOWN = 100;

// ---------------------------
//   Versions
// ---------------------------

// The whole seconds of an RFC 3339 time, or NaN.
function wholeSeconds(time) {
  return Math.floor(Date.parse(time) / 1000);
}

// The matches grouped by path, each path's versions newest first: one version per change of
// time or size, with the snapshots that hold it. snapshots: the plan's, newest first.
function findGroups(found, snapshots) {
  const order = new Map(snapshots.map((s, i) => [s.id, i]));
  const byPath = new Map();
  for (const item of found) {
    if (!order.has(item.snapshot)) continue;
    if (!byPath.has(item.path)) byPath.set(item.path, []);
    byPath.get(item.path).push(item);
  }
  const groups = [];
  for (const [path, items] of byPath) {
    items.sort((a, b) => order.get(a.snapshot) - order.get(b.snapshot));
    const versions = [];
    for (const item of items) {
      const last = versions[versions.length - 1];
      const snap = snapshots[order.get(item.snapshot)];
      // restic may store the same time a few nanoseconds apart: seconds are compared.
      if (last && wholeSeconds(last.mtime) === wholeSeconds(item.mtime) && last.size === item.size) last.oldest = snap;
      else versions.push({ ...item, newest: snap, oldest: snap });
    }
    groups.push({ path, type: items[0].type, versions });
  }
  // The path changed most lately first.
  groups.sort((a, b) => order.get(a.versions[0].newest.id) - order.get(b.versions[0].newest.id) || a.path.localeCompare(b.path));
  return groups;
}

// ---------------------------
//   Dialog
// ---------------------------

// Open the search, on planId's backups (or the first plan's).
function findFile(planId) {
  const plans = STATE.config.plans;
  if (!plans.length) {
    toast(t("find.no_plans"), "info");
    return;
  }
  const planSelect = select(plans.map((p) => [p.id, p.name]), planId || plans[0].id);
  const name = textInput("", { placeholder: t("find.name_placeholder"), autocomplete: "off", spellcheck: "false" });
  const results = el("div", { class: "find-results", "aria-live": "polite" });
  const search = button(t("action.search"), () => runFind(planSelect.value, name.value, results, search), "", "search");
  name.addEventListener("keydown", (event) => {
    if (event.key === "Enter") search.click();
  });
  openDialog(t("find.title"), el("div", { class: "stack find" },
    el("p", { class: "muted", text: t("find.intro") }),
    el("div", { class: "find-form" },
      field(t("find.plan"), planSelect),
      field(t("find.name"), name, t("find.name_help")),
      search),
    results));
  name.focus();
}

// Search, then show the paths found and their versions.
async function runFind(planId, typed, results, search) {
  if (!typed.trim()) return;
  search.disabled = true;
  clear(results).append(el("p", { class: "muted", text: t("find.searching") }));
  // The answer has the snapshots its matches are in, read with the search.
  const answer = await api("GET", `/api/v1/repos/${planId}/find?pattern=${encodeURIComponent(typed.trim())}`);
  search.disabled = false;
  clear(results);
  if (!answer.ok) {
    results.append(el("p", { class: "error", text: errorText(answer.data) }));
    return;
  }
  const groups = findGroups(answer.data.found, answer.data.snapshots);
  if (!groups.length) {
    // Stopped before anything was found is not "nothing there": the newest backups only were searched.
    if (answer.data.truncated) results.append(el("p", { class: "warning small", text: t("find.truncated_none") }));
    else results.append(el("p", { class: "muted", text: t("find.none") }));
    return;
  }
  if (answer.data.truncated) results.append(el("p", { class: "warning small", text: t("find.truncated") }));
  results.append(el("p", { class: "muted small", text: t("find.count", { count: groups.length }) }));
  const list = el("ul", { class: "find-list" });
  for (const group of groups.slice(0, FIND_SHOWN)) list.append(findItem(planId, group));
  results.append(list);
  if (groups.length > FIND_SHOWN) results.append(el("p", { class: "muted small", text: t("find.more", { shown: FIND_SHOWN }) }));
}

// One path found: its name and folder, then each version with download and restore.
function findItem(planId, group) {
  const folder = group.type === "dir";
  const slash = group.path.lastIndexOf("/");
  const versions = el("ul", { class: "find-versions" }, group.versions.map((v) => {
    const kept = v.newest.id === v.oldest.id
      ? t("find.kept_one", { time: snapTime(v.newest) })
      : t("find.kept", { first: snapTime(v.oldest), last: snapTime(v.newest) });
    const query = `snapshot=${encodeURIComponent(v.newest.id)}&path=${encodeURIComponent(group.path)}`;
    const downloads = folder
      ? [["zip", "ZIP"], ["tar", "TAR"]].map(([kind, label]) => el("a", { href: `/api/v1/repos/${planId}/download?${query}&archive=${kind}`, download: "", class: "button secondary small", text: label }))
      : [el("a", { href: `/api/v1/repos/${planId}/download?${query}`, download: "", class: "button secondary small" }, icon("download"), t("action.download"))];
    return el("li", {},
      el("div", { class: "find-version-text" },
        el("span", { text: folder ? t("find.folder_version") : t("find.version", { size: bytes(v.size || 0), time: v.mtime ? when(Date.parse(v.mtime) / 1000) : "—" }) }),
        el("small", { class: "muted", text: kept })),
      el("div", { class: "row-actions" }, ...downloads,
        canPutBack(planId, group.path) ? button(t("action.put_back"), () => putBackDialog(planId, v.newest, group.path, !folder, () => {
          closeDialog();
          toast(t("find.restore_queued"), "ok");
        }), "secondary small", "restore") : null,
        button(t("action.restore"), () => findRestore(planId, group.path, v.newest), "small", "restore")));
  }));
  return el("li", { class: "find-item" },
    el("div", { class: "find-path" }, icon(folder ? "folder" : "file"),
      el("strong", { text: group.path.slice(slash + 1) || group.path }),
      el("span", { class: "muted small mono", text: group.path.slice(0, slash + 1) })),
    versions);
}

// Restore one path as a snapshot holds it: into a folder, or back where it was.
function findRestore(planId, path, snap) {
  openDialog(t("find.restore_title", { name: path.slice(path.lastIndexOf("/") + 1) || path }), el("div", { class: "stack" },
    el("p", { class: "muted", text: t("find.restore_text", { time: snapTime(snap), path }) }),
    restoreBox(planId, snap, () => [path], () => {
      closeDialog();
      toast(t("find.restore_queued"), "ok");
    })));
}
