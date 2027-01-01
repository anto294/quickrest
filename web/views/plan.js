"use strict";

// A plan's page: its state, whether a restore was verified and its last runs; what it is
// doing now; what it backs up and where, when, how long it keeps it, its maintenance and
// size, each with a way to change it; its size over time and what each backup added; its
// snapshots (browse, download, restore, forget), its runs and its repositories (test,
// check, prune, restore test, key).

// ---------------------------
//   Summary
// ---------------------------

// The line under the title: the plan's state, whether a restore was verified, its last
// backups.
function planHead(plan) {
  const info = statusPlan(plan.id);
  const verified = info.verified;
  const failed = restoreFailed(info);
  const last = info.last_good;
  return el("div", { class: "plan-head" },
    stateChip(plan.id),
    failed
      ? el("span", { class: `state ${failed.damaged ? "damaged" : "unproven"}`, title: when(failed.ended), text: t("plan.restore_failed_on", { day: day(failed.ended) }) })
      : verified
      ? el("span", { class: "state ok", title: t("plan.verified_on", { time: when(verified.time), count: verified.files }) }, icon("shield"), t("plan.restorable_on", { day: day(verified.time) }))
      : el("span", { class: "state warn", text: plan.verify_schedule ? t("plan.not_verified_yet") : t("plan.verify_off") }),
    el("span", { class: "muted small", text: last ? t("plan.last_good_was", { time: relative(last.ended) }) : t("plan.never_run_long") }),
    el("span", { class: "spacer" }),
    runStrip(boardPlan(plan.id).recent));
}

// Under the line of a plan that fails, or whose last backup ended with a warning: what went wrong
// in it, when, and a way to read its log and to run it again. Nothing when it went well, nor of what
// its containers keep, which has a note of its own that says it whole (uncoveredNote).
function planError(plan) {
  const last = statusPlan(plan.id).last;
  const warned = Boolean(last && last.status === "warning" && last.error_code && last.error_code !== "containers_uncovered");
  if (!warned && !(last && last.status === "failed" && boardPlan(plan.id).state === "failing")) return null;
  const error = last.error_code ? sayError(last.error_code) : t("status.failed");
  // Which folder, or which file: a warning says it in a few words. Those of a failure are the engine's,
  // many at times, and in its details.
  const which = warned && last.error !== last.error_code ? last.error : "";
  return el("div", { class: `plan-error${warned ? " warned" : ""}`, role: warned ? "status" : "alert" },
    icon(warned ? "warning" : "error"),
    el("div", { class: "grow" },
      el("strong", { text: error }),
      which ? el("span", { class: "small plan-error-which", title: which, text: which }) : null,
      el("span", { class: "muted small block", title: when(last.ended), text: t(warned ? "plan.warned_at" : "plan.failed_at", { time: relative(last.ended) }) })),
    button(t("action.details"), () => showOperation(last.id), "secondary small", "logs"),
    can("run") ? button(t("action.run_now"), () => queue(`/api/v1/plans/${plan.id}/run`), "small", "play") : null);
}

// Under them, the checks and the restore tests that leave the backups of the plan in doubt: of which
// repository, why, when, and a way to read the log and to make it again.
function planDoubts(plan) {
  return (statusPlan(plan.id).doubts || []).map((look) => el("div", { class: `plan-error${look.damaged ? "" : " warned"}`, role: look.damaged ? "alert" : "status" },
    icon(look.damaged ? "error" : "warning"),
    el("div", { class: "grow" },
      el("strong", { text: look.error_code ? sayError(look.error_code) : t("status.failed") }),
      el("span", { class: "muted small block", title: when(look.ended), text: t(`plan.doubt_${look.kind}`, { name: repoName(look.repo), time: relative(look.ended) }) })),
    button(t("action.details"), () => showOperation(look.id), "secondary small", "logs"),
    can("run") ? button(t("action.run_again"), () => queue(`/api/v1/repos/${look.repo}/${look.kind}`), "small", "play") : null));
}

// Above all of it, the repositories of the plan whose key is not here, with the way to enter it.
function planKeys(plan) {
  return STATE.config.repos.filter((repo) => repo.plan === plan.id && keyMissing(repo)).map((repo) => el("div", { class: "plan-error", role: "alert" },
    icon("error"),
    el("div", { class: "grow" }, el("strong", { text: t("key.missing", { name: repo.name }) })),
    can("admin") ? button(t("action.enter_key"), () => missingKeyDialog(repo), "small", "key") : null));
}

// One fact of a plan in a card: what it is, its value and a note, and a link to change it
// in the editor's section.
function factCard(plan, section, label, value, note) {
  return el("section", { class: "card fact" },
    // A plan of the file of configuration as code is changed there only.
    el("div", { class: "fact-head" }, el("span", { text: label }), section && !fromFile("plans", plan.name) && can("admin") ? button(t("action.change"), () => editPlanPanel(plan, section), "link small") : null),
    el("div", { class: "fact-value" }, value),
    note ? el("div", { class: "muted small fact-note" }, note) : null);
}

// A repository's check in words: when it last answered, or why not, or never checked.
function testedText(tested) {
  const state = (tested && tested.state) || "untested";
  if (state === "ok") return tested.at ? t("where.checked_at", { relative: relative(tested.at) }) : t("tested.ok");
  if (state === "failed") return tested.code ? testError(tested) : t("tested.failed");
  return t("tested.untested");
}

// The limits of a storage in a few words: operations at once, connections, speeds and when.
function storageLimits(storage) {
  const parts = [t("where.at_once", { count: storage.max_concurrent, n: number(storage.max_concurrent) })];
  if (storage.connections) parts.push(t("where.connections", { count: storage.connections, n: number(storage.connections) }));
  const speeds = [
    storage.limit_upload ? `↑ ${bytes(storage.limit_upload * 1024)}/s` : null,
    storage.limit_download ? `↓ ${bytes(storage.limit_download * 1024)}/s` : null,
  ].filter(Boolean);
  if (speeds.length) parts.push(storage.limit_from ? `${speeds.join(" ")} ${storage.limit_from}–${storage.limit_to}` : speeds.join(" "));
  if (storage.wake_mac) parts.push(t("where.woken"));
  return parts.join(" · ");
}

// A row of a fact card: a label and its value (text or a node).
function factRow(label, ...value) {
  return el("div", { class: "fact-row" }, el("span", { class: "muted", text: label }), el("span", {}, ...value));
}

// Where a plan's backups go: the storage with its logo and the folder of the repository, then
// whether it answered, the key, how restic writes it, the storage's limits, and the copies.
function whereValue(plan) {
  const storage = storageOf(plan.storage);
  const repos = STATE.config.repos.filter((r) => r.plan === plan.id);
  const main = repos.find((r) => r.id === plan.id);
  const head = el("div", { class: "where-head" },
    storage ? kindTile(kindOf(storage), storage) : null,
    el("div", {},
      storage ? link(`#/storages/${storage.id}`, storage.name) : el("span", { text: plan.storage }),
      el("small", { class: "muted mono block", text: plan.path })));
  const format = [t("plan.compression_is", { mode: t(`plan.compression_${plan.compression}`) }), plan.pack_size ? t("where.packs", { size: `${plan.pack_size} MiB` }) : t("where.packs", { size: "16 MiB" })];
  const rows = el("div", { class: "fact-rows" },
    factRow(t("where.repository"), main ? dot(main.tested) : null, " ", main ? testedText(main.tested) : "—"),
    factRow(t("where.key"), plan.own_key ? t("plan.own_key") : t("plan.global_key_used")),
    factRow(t("where.format"), format.join(" · ")),
    storage ? factRow(t("where.storage"), storageLimits(storage)) : null,
    storage && storage.disk_uuid ? factRow(t("disk.title"), diskState(storage)) : null,
    ...repos.filter((r) => r.id !== plan.id).map((r) => {
      const away = storageOf(r.storage);
      const copy = copyNow(r);
      return factRow(t("plan.replica"), dot(r.tested), " ", r.name.split(" → ").pop(), away && away.disk_uuid ? el("span", {}, " ", diskState(away)) : null,
        copy.repo ? el("small", { class: `block ${copy.behind ? "warn-text" : "muted"}`, text: copyReach(copy) }) : null);
    }));
  return el("div", { class: "stack-tight" }, head, rows);
}

// The facts of a plan: what, where, when, how long it keeps it, its maintenance and size.
// The grid's files node says how many files the last backup held, once the runs are read.
function planFacts(plan) {
  const info = statusPlan(plan.id);
  const board = boardPlan(plan.id);
  const excludes = (plan.excludes || []).length + (plan.iexcludes || []).length;
  // A dump has no filters: the What card says how it is reached instead.
  const whatNote = dumpsDatabase(plan) ? [
    plan.database.runtime ? t(`db.runtime_${plan.database.runtime}`) : t("db.runtime_here"),
    plan.database.os_user ? t("db.as_user", { user: plan.database.os_user }) : null,
    plan.database.user ? t("db.login_as", { user: plan.database.user }) : null,
    plan.database.events ? t("db.with_events") : null,
  ].filter(Boolean).join(" · ") : [
    excludes ? t("plan.exclusions", { count: excludes }) : t("plan.no_exclusions"),
    plan.exclude_caches ? t("plan.caches_left_out") : null,
    plan.one_file_system && !plan.source ? t("plan.one_file_system_short") : null,
    plan.fs_snapshot && !plan.source ? t("plan.fs_snapshot_short") : null,
    standStill(plan) ? t(`containers.short_${plan.containers_meanwhile}`) : null,
  ].filter(Boolean).join(" · ");
  // The repositories among them: its own, which it leaves out, and those it takes once more.
  const repos = plan.repositories || [];
  const taken = [...new Set(repos.filter((repo) => !repo.left_out).map((repo) => planName(repo.plan)))].join(", ");
  const reposNote = [
    repos.some((repo) => repo.left_out) ? t("held.own_short") : null,
    taken ? t("held.others_short", { names: taken }) : null,
  ].filter(Boolean).join(" · ");
  // A storage's folder is backed up through its local copy: the card says where that is.
  const whatValue = dumpsDatabase(plan)
    ? el("span", {}, el("span", { text: databaseText(plan) }), el("small", { class: "muted block", text: t("db.file", { file: dumpFileName(plan.database) }) }))
    : plan.source
      ? el("span", {}, el("span", { class: "mono", text: sourceText(plan) }), el("small", { class: "muted block", text: t("source.through_copy", { path: copyPath(plan) }) }))
      : el("span", { class: "mono" }, plan.paths.join("\n") || "—");
  // Those of its containers, by name first; and what of them is left out, for who can change it.
  const ofContainers = (plan.containers || []).length > 0;
  const schedule = plan.enabled ? (plan.schedule ? describeSchedule(plan.schedule) : t("plan.manual")) : t("plan.paused_short");
  // The objective, and whether it is kept now (a backup started within it).
  // Out of it is said in amber, as the plans' list says it.
  const objective = plan.rpo_hours ? [t("plan.rpo_is", { rpo: rpoText(plan.rpo_hours) }),
    board.rpo_met === false ? el("span", { class: "warn-text", text: t("plan.rpo_missed") }) : board.rpo_met ? t("plan.rpo_met") : null] : [];
  const noteParts = [info.next ? t("plan.next_is", { time: when(info.next), relative: relative(info.next) }) : null, ...objective, plan.low_priority ? t("plan.low_priority") : null,
    otherZone() ? t("plan.zone_other", { zone: zoneText() }) : zoneText()].filter(Boolean);
  const whenNote = el("span", {}, ...noteParts.flatMap((part, i) => (i ? [" · ", part] : [part])));
  // A storage that refuses deletions keeps every snapshot: neither retention nor prune run here.
  const keptAll = appendOnlyRepo(plan.id);
  // Each task of maintenance a row: its name, then when it runs.
  const checks = [
    plan.verify_schedule ? [t("kind.verify"), describeSchedule(plan.verify_schedule)] : null,
    plan.check_schedule ? [t("kind.check"), describeSchedule(plan.check_schedule)] : null,
    keptAll ? [t("kind.prune"), t("plan.pruned_by_server")]
      : plan.prune_schedule ? [t("kind.prune"), `${describeSchedule(plan.prune_schedule)}${plan.prune_budget ? ` (${t("plan.prune_budget_is", { n: number(plan.prune_budget) })})` : ""}`] : null,
  ].filter(Boolean);
  const saved = board.uncompressed > board.size ? Math.round((1 - board.size / board.uncompressed) * 100) : 0;
  const mode = t("plan.compression_is", { mode: t(`plan.compression_${plan.compression}`) });
  const sizeNote = [saved ? t("plan.size_saved_note", { saved, raw: bytes(board.uncompressed) }) : null, mode].filter(Boolean).join(" · ");
  const files = el("span");
  const grid = el("div", { class: "facts-grid" },
    factCard(plan, "what", t("plan.what"), ofContainers ? [el("span", { text: containersText(plan) }), el("small", { class: "muted mono block" }, whatValue)] : whatValue,
      [files, whatNote, reposNote ? el("span", { class: "block", title: repos.map((repo) => repo.path).join("\n"), text: reposNote }) : null, ofContainers && can("admin") ? uncoveredNote(plan) : null]),
    factCard(plan, "where", t("plan.where"), whereValue(plan), null),
    factCard(plan, "when", t("plan.schedule"), schedule, whenNote),
    factCard(plan, "retention", t("plan.retention"), describeRetention(plan.retention, plan.forget), keptAll && plan.forget ? t("plan.retention_append_only") : null),
    factCard(plan, advancedMode() ? "checks" : null, t("plan.checks"), checks.length ? el("div", { class: "fact-rows" }, checks.map(([kind, when]) => factRow(kind, when))) : t("plan.no_checks"), null),
    factCard(plan, null, t("plan.size"), board.size ? bytes(board.size) : t("plan.size_unknown"), sizeNote));
  grid.files = files;
  return grid;
}

// How many files the last backup that ended held, from the plan's runs (newest first).
function lastFiles(ops) {
  const last = ops.find((o) => o.kind === "backup" && ["success", "warning"].includes(o.status) && o.summary && typeof o.summary.total_files_processed === "number");
  if (!last) return "";
  const count = last.summary.total_files_processed;
  return `${t("plan.files_count", { count, n: number(count) })} · `;
}

// The charts of a plan's backups: what the repository takes, stored and without
// compression, and what each backup added.
function planCharts(ops) {
  const backups = ops.filter((o) => o.kind === "backup" && o.summary && ["success", "warning"].includes(o.status)).reverse();
  if (!backups.length) return [card(t("plan.repo_size"), null, el("p", { class: "muted", text: t("chart.no_data") }))];
  // All on one day: the hour tells them apart, not the day.
  const first = backups[0].ended || backups[0].queued;
  const last = backups[backups.length - 1].ended || backups[backups.length - 1].queued;
  const labels = backups.map((o) => (day(first) === day(last) ? when(o.ended || o.queued) : day(o.ended || o.queued)));
  const size = lines(labels, [
    { label: t("plan.size_stored"), values: backups.map((o) => o.summary.repo_size ?? null) },
    { label: t("plan.size_raw"), values: backups.map((o) => o.summary.repo_uncompressed ?? null) },
  ], t("plan.repo_size"));
  // Named as the size's line names them: the day, or the hour when all are on one day.
  const shownLabels = labels.slice(-ADDED_SHOWN);
  const added = stackedBars(backups.slice(-ADDED_SHOWN).map((o, i) => ({ label: shownLabels[i], tip: when(o.ended), parts: { added: o.summary.data_added || 0 } })), [["added", t("plan.data_added"), "fill-accent"]], t("plan.data_added"), bytes);
  return [card(t("plan.repo_size"), null, size), card(t("plan.data_added_title"), null, added)];
}

// The backups the chart of what each one added shows.
const ADDED_SHOWN = 30;

// ---------------------------
//   Snapshots
// ---------------------------

// The folders named when those of others become a plan's: the rest are counted.
const FOLDERS_NAMED = 5;

// What comes of making the snapshots that a plan did not make its own, a sentence each: how many of all go at the next
// backup, and the folders that no backup has any more once the retention took the older ones away. snapshots: every one
// of the repository.
function adoptMeans(plan, snapshots) {
  if (!plan.forget || keepsAll(plan.retention)) return [];
  const newest = [...snapshots].sort(byAge).reverse();
  const kept = keptBy(plan.retention, newest.map((snap) => new Date(snap.time)), true);
  newest.forEach((snap, i) => (snap.pinned || snap.before_restore) && kept.add(i));
  const gone = newest.length - kept.size;
  // What the plan backs up is what its own last one has; before the first, what it says.
  const own = newest.find((snap) => snap.plan === plan.id);
  const still = own ? own.paths : plan.paths;
  const others = newest.filter((snap) => snap.plan !== plan.id).flatMap((snap) => snap.paths || []);
  const lost = [...new Set(others)].filter((path) => !still.some((folder) => isUnder(path, folder))).sort();
  const more = lost.length > FOLDERS_NAMED ? ` ${t("plan.and_more", { count: lost.length - FOLDERS_NAMED })}` : "";
  return [
    gone > 0 ? t("changes.fewer", { count: gone, n: number(gone), total: number(newest.length) }) : "",
    lost.length ? t("snapshot.adopt_folders", { folders: `${lost.slice(0, FOLDERS_NAMED).join(", ")}${more}` }) : "",
  ].filter(Boolean);
}

// The snapshots of one of a plan's repositories, with browse, restore and forget.
async function snapshotsPane(pane, plan) {
  const repos = STATE.config.repos.filter((r) => r.plan === plan.id);
  // The repository shown, the page of its list and the snapshots chosen stay when the page
  // draws itself again.
  const place = placeOf("snapshots", () => ({ repo: repos[0] ? repos[0].id : plan.id, first: 0, chosen: new Set() }));
  if (!repos.some((r) => r.id === place.repo)) Object.assign(place, { repo: repos[0] ? repos[0].id : plan.id, first: 0 });
  let repo = place.repo;
  const body = el("div");
  const picker = repos.length > 1 ? field(t("snapshot.repository"), select(repos.map((r) => [r.id, r.name]), repo, { onchange: (e) => {
    repo = e.target.value;
    Object.assign(place, { repo, first: 0 });
    place.chosen.clear();
    load();
  } })) : null;
  pane.append(...[picker, body].filter(Boolean));
  // Which reading is the latest: one of another repository that comes late is not shown.
  let latest = 0;
  // fresh: read the list from the repository again (and its size), not the one kept.
  const load = async (fresh = false) => {
    const mine = latest += 1;
    clear(body).append(loading(3, t(fresh ? "snapshot.reading" : "message.loading")));
    // The deletions that wait, besides the list: both are here before anything is drawn.
    const [answer, waiting] = await Promise.all([
      api("GET", `/api/v1/repos/${repo}/snapshots?meta=1${fresh ? "&refresh=1" : ""}`),
      api("GET", "/api/v1/deletions"),
    ]);
    if (mine !== latest) return;
    clear(body);
    if (!answer.ok) {
      body.append(el("p", { class: "error", text: errorText(answer.data) }));
      return;
    }
    // When the list was read from the repository, and a way to read it again: what was
    // changed from outside QuickRest (another machine, restic by hand) shows then.
    const reread = button(t("action.reread"), async () => {
      reread.disabled = true;
      if (can("run")) api("POST", `/api/v1/repos/${repo}/stats`);
      await load(true);
    }, "secondary small", "refresh");
    body.append(el("div", { class: "snapshot-source" },
      el("span", { class: "muted small", title: t("snapshot.read_help"), text: t("snapshot.read_at", { time: relative(answer.data.at) }) }),
      reread));
    const snaps = answer.data.snapshots;
    // Those whose file is damaged, by the first letters of their names: nobody can see what they have.
    const damaged = answer.data.damaged || [];
    if (damaged.length) {
      const said = t("snapshot.damaged", { count: damaged.length, n: number(damaged.length), ids: damaged.join(", ") });
      body.append(banner("error", withCode(said, "snapshot_damaged")));
    }
    // Snapshots the plan did not make (an imported repository's, or those of the plan that was here before a
    // machine was lost): its retention leaves them alone until an admin makes them the plan's, with the
    // password again. They are listed as the others: to restore from them is what one is here for then.
    const foreign = snaps.filter((s) => s.plan !== plan.id).length;
    if (foreign) {
      const said = [t("snapshot.adopt_text", { count: foreign, n: number(foreign) }), ...adoptMeans(plan, answer.data.snapshots)];
      const adopt = () => withReauth(t("snapshot.adopt_title"), el("div", { class: "stack" }, said.map((text) => el("p", { class: "muted", text }))), t("action.adopt"), async (headers) => {
        const sent = await api("POST", `/api/v1/repos/${repo}/snapshots/adopt`, undefined, headers);
        if (!sent.ok) return errorText(sent.data);
        closeDialog();
        queuedToast(sent.data.id);
        await loadStatus();
        return "";
      });
      const may = can("admin") && !(STATE.status && STATE.status.protect) && !appendOnlyRepo(repo);
      body.append(banner("info", t("snapshot.foreign", { count: foreign, n: number(foreign) }), ...(may ? [button(t("action.adopt"), adopt, "secondary small")] : [])));
    }
    if (!snaps.length) {
      body.append(empty("history", t("snapshot.none")));
      return;
    }
    // The deletions that wait in this repository, by snapshot.
    const delay = waiting.ok ? waiting.data.delay : 0;
    const deletions = waiting.ok ? waiting.data.deletions.filter((d) => d.repo === repo) : [];
    const deletionOf = (snap) => deletions.find((d) => snap.id.startsWith(d.snapshot) || d.snapshot.startsWith(snap.id));
    // Those chosen before that are still there.
    const chosen = place.chosen;
    for (const id of chosen) if (!snaps.some((snap) => snap.id === id)) chosen.delete(id);
    const protect = STATE.status && STATE.status.protect;
    // Deleting snapshots asks for the password (and the code) again, each time.
    const forget = button(t("action.forget_chosen"), () => {
      if (!chosen.size) return;
      const text = delay
        ? t("snapshot.forget_text_delayed", { count: chosen.size, delay: delayText(delay) })
        : t("snapshot.forget_text", { count: chosen.size });
      // The same backups in the other repositories of the plan: these are deleted here alone.
      const others = STATE.config.repos.filter((one) => one.plan === plan.id && one.id !== repo).map((one) => one.name);
      const elsewhere = !others.length ? null
        : repo === plan.id ? t("snapshot.forget_copies", { names: others.join(", ") }) : t("snapshot.forget_from_copy", { name: repoName(plan.id) });
      const said = el("div", { class: "stack" }, el("p", { class: "muted", text }), elsewhere ? el("p", { class: "muted", text: elsewhere }) : null);
      withReauth(t("snapshot.forget_title"), said, t("action.delete"), async (headers) => {
        const answer = await api("POST", `/api/v1/repos/${repo}/snapshots/forget`, { snapshots: [...chosen] }, headers);
        if (!answer.ok) return errorText(answer.data);
        closeDialog();
        const sent = chosen.size;
        chosen.clear();
        drawRows();
        if (answer.data.due) {
          toast(t("snapshot.forget_delayed", { count: sent, time: when(answer.data.due) }), "ok");
          await loadStatus();
          await load();
          return "";
        }
        queuedToast(answer.data.id);
        await loadStatus();
        return "";
      });
    }, "danger small", "trash");
    forget.disabled = true;
    // Two snapshots chosen: compare the older with the newer.
    const compare = button(t("action.compare_chosen"), () => {
      const pair = snaps.filter((snap) => chosen.has(snap.id)).sort(byAge);
      if (pair.length === 2) showDiff(repo, pair[0], pair[1]);
    }, "secondary small", "history");
    compare.disabled = true;
    const ordered = [...snaps].sort(byAge);
    // What changed is told beside the one before it of the same plan or, for the first of a plan and for one that no
    // plan made, of the same folders: several jobs may have written into one repository, each its own.
    const previous = (snap) => {
      const older = ordered.slice(0, ordered.indexOf(snap)).reverse();
      return older.find((one) => snap.plan && one.plan === snap.plan) || older.find((one) => sameValue(one.paths, snap.paths));
    };
    // Comparing reads the files' names (restorers); deleting is for admins; with neither, nothing to choose.
    const canCompare = can("restore") && !protect;
    const canForget = can("admin") && !protect && !appendOnlyRepo(repo);
    const choosing = canCompare || canForget;
    // Pinning keeps more (whoever runs the plan's operations); unpinning lets the retention
    // remove the snapshot: an admin, with the password again. Not where nothing is removed.
    const canPin = can("run") && !protect && !appendOnlyRepo(repo);
    const unpin = (snap) => withReauth(t("snapshot.unpin_title"), t("snapshot.unpin_text"), t("action.unpin"), async (headers) => {
      const answer = await api("POST", `/api/v1/repos/${repo}/snapshots/unpin`, { snapshot: snap.id }, headers);
      if (!answer.ok) return errorText(answer.data);
      closeDialog();
      queuedToast(answer.data.id);
      await loadStatus();
      return "";
    });
    const pinButton = (snap) => {
      if (!canPin) return null;
      if (!snap.pinned) return button(t("action.pin"), () => queue(`/api/v1/repos/${repo}/snapshots/pin`, { snapshot: snap.id }), "secondary small", "pin");
      return can("admin") ? button(t("action.unpin"), () => unpin(snap), "secondary small", "pin") : null;
    };
    // Newest first.
    const newest = [...ordered].reverse();
    // The snapshots of the page shown.
    const onPage = () => newest.slice(place.first, place.first + savedPageSize());
    const table = () => el("table", { class: "list" },
      el("thead", {}, el("tr", {}, choosing ? headCell("", "table.choose") : null, [t("snapshot.time"), t("snapshot.id"), t("snapshot.changes"), t("snapshot.added"), t("snapshot.size"), ""].map((h) => headCell(h)))),
      el("tbody", {}, onPage().map((snap) => {
        const s = snap.summary || {};
        const box = el("input", { type: "checkbox", "aria-label": snap.short_id, onchange: (e) => {
          if (e.target.checked) chosen.add(snap.id);
          else chosen.delete(snap.id);
          showChosen();
        } });
        box.checked = chosen.has(snap.id);
        const changes = s.files_new !== undefined
          ? el("span", { class: "file-counts" }, el("b", { class: "ok", title: t("snapshot.new"), text: `+${number(s.files_new)}` }), el("b", { class: "warn", title: t("snapshot.changed"), text: `~${number(s.files_changed)}` }))
          : "—";
        const deletion = deletionOf(snap);
        return el("tr", {},
          choosing ? el("td", { class: "pick" }, box) : null,
          el("td", { title: snap.time }, new Date(snap.time).toLocaleString(I18N.locale, { dateStyle: "medium", timeStyle: "short" }),
            snap.pinned ? el("div", { class: "small block" }, el("span", { class: "state ok", title: t("snapshot.pinned_help") }, icon("pin"), t("snapshot.pinned"))) : null,
            snap.before_restore ? el("div", { class: "small block" }, el("span", { class: "state", title: t("snapshot.before_restore_help") }, icon("restore"), t("snapshot.before_restore"))) : null,
            snap.plan !== plan.id ? el("div", { class: "small block" }, el("span", { class: "state", title: t("snapshot.other_help") }, icon("plans"), t("snapshot.other"))) : null,
            snap.elsewhere ? el("div", { class: "small block" }, el("span", { class: "state warn", title: t("snapshot.elsewhere_help") }, icon("warning"), t("snapshot.elsewhere"))) : null,
            deletion ? el("div", { class: "small block" }, deletionState(deletion)) : null),
          el("td", { class: "mono", text: snap.short_id }),
          el("td", {}, changes),
          el("td", { text: bytes(s.data_added) }),
          el("td", { text: bytes(s.total_bytes_processed) }),
          el("td", { class: "row-actions" },
            pinButton(snap),
            deletion && !deletion.kept_by && can("run") ? button(t("action.keep"), () => keepDeletions([deletion.id], load), "secondary small", "shield") : null,
            previous(snap) && can("restore") ? button(t("action.changes"), () => showDiff(repo, previous(snap), snap), "secondary small", "file") : null,
            can("restore") ? button(t("action.browse"), () => browseSnapshot(repo, plan, snap, "/"), "secondary small", "folder") : null));
      })));
    const rows = el("div", { class: "table-scroll page-rows" });
    const foot = pager((by) => {
      place.first += by * savedPageSize();
      drawRows();
      backToTop(rows);
    }, () => {
      place.first = 0;
      drawRows();
    });
    // Those of a copy of this machine, for which the retention waits: one for each night, perhaps for weeks.
    const others = snaps.filter((snap) => snap.elsewhere);
    if (others.length) {
      const choose = () => {
        for (const snap of others) if (!snap.pinned) chosen.add(snap.id);
        drawRows();
      };
      body.append(banner("warning", t("snapshot.elsewhere_count", { count: others.length, n: number(others.length) }), ...(canForget ? [button(t("snapshot.elsewhere_choose", { count: others.length }), choose, "secondary small")] : [])));
    }
    body.append(rows, foot);
    // What to do with the snapshots chosen shows once one is: before, a line says how.
    const hint = el("p", { class: "muted small", text: t(canCompare && canForget ? "snapshot.choose_hint" : canForget ? "snapshot.choose_hint_delete" : "snapshot.choose_hint_compare") });
    const count = el("span", { class: "muted small grow" });
    const bar = el("div", { class: "actions chosen-actions", hidden: true }, count, canCompare ? compare : null, canForget ? forget : null);
    const showChosen = () => {
      // A pinned snapshot is not deleted: it is unpinned first.
      const pinned = snaps.some((snap) => snap.pinned && chosen.has(snap.id));
      forget.disabled = !chosen.size || pinned;
      forget.title = pinned ? t("error.snapshot_pinned") : "";
      compare.disabled = chosen.size !== 2;
      bar.hidden = !chosen.size;
      hint.hidden = Boolean(chosen.size);
      // Those of other pages are counted apart: they go too, and are not in sight.
      const away = chosen.size - onPage().filter((snap) => chosen.has(snap.id)).length;
      count.textContent = [t("snapshot.chosen_count", { count: chosen.size, n: number(chosen.size) }), away ? t("snapshot.chosen_away", { n: number(away) }) : ""].filter(Boolean).join(" · ");
    };
    // Draw the page of the list at place.first (the last one, when the list got shorter).
    const drawRows = () => {
      const size = savedPageSize();
      place.first = Math.max(0, Math.min(place.first, Math.floor((newest.length - 1) / size) * size));
      clear(rows).append(table());
      foot.show(place.first, onPage().length, newest.length);
      showChosen();
    };
    if (choosing) body.append(hint, bar);
    drawRows();
  };
  await load();
}

// The older of two snapshots first, to sort them: by when they were made, not by the text of it,
// which is in the time zone of the machine that made each.
function byAge(a, b) {
  return new Date(a.time) - new Date(b.time);
}

// The time of a snapshot, short.
function snapTime(snap) {
  return new Date(snap.time).toLocaleString(I18N.locale, { dateStyle: "medium", timeStyle: "short" });
}

// What changed from the snapshot older to newer, in the dialog: how many files were added,
// changed and removed, the bytes, then each path, a file that is in newer to download.
async function showDiff(repo, older, newer) {
  const still = stillHere();
  const answer = await api("GET", `/api/v1/repos/${repo}/diff?from=${encodeURIComponent(older.id)}&to=${encodeURIComponent(newer.id)}`);
  if (!still(answer)) return;
  if (!answer.ok) {
    toast(errorText(answer.data), "error");
    return;
  }
  const { changes, truncated, stats } = answer.data;
  const added = (stats && stats.added) || {};
  const removed = (stats && stats.removed) || {};
  const tile = (cls, value, label) => el("div", { class: `diff-tile ${cls}` }, el("strong", { class: "num", text: value }), el("span", { text: label }));
  const tone = { "+": "ok", "-": "bad", M: "warn" };
  const rows = changes.map((change) => {
    const folder = change.path.endsWith("/");
    const query = `snapshot=${encodeURIComponent(newer.id)}&path=${encodeURIComponent(change.path)}`;
    return el("tr", {},
      el("td", { class: `diff-sign ${tone[change.modifier] || "muted"}`, title: t(`snapshot.modifier_${{ "+": "added", "-": "removed", M: "changed" }[change.modifier] || "other"}`), text: change.modifier === "-" ? "−" : change.modifier }),
      el("td", { class: "mono small", text: change.path }),
      el("td", { class: "row-actions" }, change.modifier !== "-" && !folder ? el("a", { href: `/api/v1/repos/${repo}/download?${query}`, download: "", class: "small" }, t("action.download")) : null));
  });
  openDialog(t("snapshot.diff_title", { from: snapTime(older), to: snapTime(newer) }), el("div", { class: "stack" },
    el("div", { class: "diff-tiles" },
      tile("ok", `+${number(added.files || 0)}`, t("snapshot.diff_added")),
      tile("warn", `~${number((stats && stats.changed_files) || 0)}`, t("snapshot.diff_changed")),
      tile("bad", `−${number(removed.files || 0)}`, t("snapshot.diff_removed")),
      tile("", bytes(added.bytes || 0), t("snapshot.diff_bytes"))),
    rows.length
      ? el("div", { class: "table-scroll tall" }, el("table", { class: "list" }, el("tbody", {}, rows)))
      : el("p", { class: "muted", text: t("snapshot.diff_none") }),
    truncated ? el("p", { class: "warning small", text: t("snapshot.diff_truncated") }) : null));
}

// One folder of a snapshot in the dialog: open folders, download files or folders, restore what is chosen.
async function browseSnapshot(repo, plan, snap, path) {
  const still = stillHere();
  const answer = await api("GET", `/api/v1/repos/${repo}/ls?snapshot=${encodeURIComponent(snap.id)}&path=${encodeURIComponent(path)}`);
  if (!still(answer)) return;
  if (!answer.ok) {
    toast(errorText(answer.data), "error");
    return;
  }
  const chosen = new Set();
  const kinds = new Map(answer.data.entries.map((entry) => [entry.path, entry.type]));
  const parent = path === "/" ? null : path.replace(/\/[^/]+\/?$/, "") || "/";
  // One file ticked alone can be kept beside the one restored in its place.
  const oneFile = () => chosen.size === 1 && kinds.get([...chosen][0]) !== "dir";
  const restore = restoreBox(repo, snap, () => (chosen.size ? [...chosen] : [path]), closeDialog, { oneFile });
  const tick = (entry, on) => {
    if (on) chosen.add(entry.path);
    else chosen.delete(entry.path);
    restore.changed();
  };
  const putBack = (entry) => (canPutBack(repo, entry.path) ? button(t("action.put_back"), () => putBackDialog(repo, snap, entry.path, entry.type !== "dir"), "link small") : null);
  const rows = answer.data.entries.map((entry) => el("tr", {},
    el("td", {}, el("input", { type: "checkbox", "aria-label": entry.name, onchange: (e) => tick(entry, e.target.checked) })),
    el("td", {}, entry.type === "dir" ? button(entry.name, () => browseSnapshot(repo, plan, snap, entry.path), "link", "folder") : el("span", { class: "file" }, icon("file"), entry.name)),
    el("td", { text: entry.type === "dir" ? "" : bytes(entry.size) }),
    el("td", { class: "small muted", text: entry.mtime ? new Date(entry.mtime).toLocaleString(I18N.locale, { dateStyle: "short", timeStyle: "short" }) : "" }),
    el("td", { class: "row-actions" }, downloadControl(repo, snap.id, entry, "small", () => browseSnapshot(repo, plan, snap, path)), " ", putBack(entry))));
  const crumbs = el("nav", { class: "path-crumbs" }, button("/", () => browseSnapshot(repo, plan, snap, "/"), "link"));
  let walked = "";
  for (const part of path.split("/").filter(Boolean)) {
    // No line after the root's own "/": "/ tmp / docs", not "/ / tmp / docs".
    const after = walked ? el("span", { class: "muted", text: "/" }) : null;
    walked += `/${part}`;
    const target = walked;
    crumbs.append(...[after, button(part, () => browseSnapshot(repo, plan, snap, target), "link")].filter(Boolean));
  }
  openDialog(t("snapshot.browse_title", { id: snap.short_id, time: new Date(snap.time).toLocaleString(I18N.locale, { dateStyle: "medium", timeStyle: "short" }) }), el("div", { class: "stack" },
    crumbs,
    el("div", { class: "table-scroll tall" }, el("table", { class: "list files" },
      parent ? el("tr", {}, el("td"), el("td", {}, button("..", () => browseSnapshot(repo, plan, snap, parent), "link", "arrow_left")), el("td"), el("td"), el("td")) : null,
      rows)),
    answer.data.truncated ? el("p", { class: "warning small", text: t("snapshot.truncated") }) : null,
    restore));
}

// ---------------------------
//   Repositories
// ---------------------------

// The repositories of a plan (its own, and each replica's): test, operations and key.
function repositoriesPane(pane, plan) {
  const repos = STATE.config.repos.filter((r) => r.plan === plan.id);
  for (const repo of repos) {
    const stats = repo.id === plan.id ? boardPlan(plan.id).size : null;
    pane.append(el("article", { class: "repo-row" },
      el("div", { class: "repo-main" },
        el("div", { class: "plan-title" }, dot(repo.tested), el("strong", { text: repo.id === plan.id ? t("plan.main_repo") : t("plan.replica") }), repo.own_key ? el("span", { class: "badge muted", text: t("plan.own_key") }) : null,
          appendOnlyRepo(repo.id) ? el("span", { class: "badge info", title: t("storage.append_only_badge_help"), text: t("storage.append_only_badge") }) : null),
        el("p", { class: "mono small muted ellipsis", text: repo.url }),
        stats ? el("p", { class: "small muted", text: t("plan.repo_size_is", { size: bytes(stats) }) }) : null,
        copyNow(repo).repo ? el("p", { class: `small ${copyNow(repo).behind ? "warn-text" : "muted"}`, text: copyReach(copyNow(repo)) }) : null),
      el("div", { class: "repo-actions" },
        !can("run") ? null : button(t("action.test"), async () => {
          const answer = await api("POST", `/api/v1/repos/${repo.id}/test`);
          const ok = answer.ok && answer.data.state === "ok";
          toast(ok ? t("tested.ok") : testError(answer.data), ok ? "ok" : "error");
          await refresh();
        }, "secondary small", "check"),
        menu(t("action.more"), [
          [t("action.check_now"), "shield", () => queue(`/api/v1/repos/${repo.id}/check`)],
          [t("action.verify_now"), "restore", () => queue(`/api/v1/repos/${repo.id}/verify`)],
          appendOnlyRepo(repo.id) ? [t("action.maintain"), "key", () => maintenanceDialog(repo, plan)] : [t("action.prune_now"), "trash", () => queue(`/api/v1/repos/${repo.id}/prune`)],
          [t("action.stats_now"), "history", () => queue(`/api/v1/repos/${repo.id}/stats`)],
          [t("action.unlock"), "refresh", () => queue(`/api/v1/repos/${repo.id}/unlock`)],
          keyMissing(repo) ? [t("action.enter_key"), "key", () => missingKeyDialog(repo)] : [t("action.change_key"), "key", () => repoKeyDialog(repo)],
          repo.id !== plan.id && mayUseCopy(plan) ? [t("action.make_main"), "storage", () => useCopyDialog(plan, [repo])] : null,
        ]))));
  }
}

// Whether a copy of a plan may take the place of its repository: a plan of the file of configuration as
// code is changed there only.
function mayUseCopy(plan) {
  return can("admin") && !fromFile("plans", plan.name);
}

// Let one of some copies take the place of the repository of a plan, as when the storage of that one is
// lost: what the copy has, what only the repository of now has, and whether that one stays, as a copy.
function useCopyDialog(plan, copies) {
  const main = STATE.config.repos.find((repo) => repo.id === plan.id);
  const where = (repo) => placeText(repo.id === plan.id ? plan : plan.replicas.find((copy) => copy.id === repo.id));
  // When each backup of the plan in a repository was made, newest first: a copy of one has its time.
  const timesIn = async (repo) => {
    const answer = await api("GET", `/api/v1/repos/${repo.id}/snapshots?meta=1`);
    return answer.ok ? { times: answer.data.snapshots.filter((snap) => snap.plan === plan.id).map((snap) => snap.time) } : { error: errorText(answer.data) };
  };
  const told = (key, times) => t(key, { count: times.length, n: number(times.length), time: snapTime({ time: times[0] }) });
  let copy = copies[0];
  const text = el("p");
  const has = el("p", { class: "muted", role: "status" });
  const lacks = el("p", { class: "warning small", role: "status" });
  const error = el("p", { class: "error", role: "alert" });
  // One that is lost may take long to say so: what the copy has does not wait for it.
  const now = timesIn(main);
  const look = async () => {
    const mine = copy;
    text.textContent = t("copy.main_text", { name: plan.name, where: where(copy) });
    has.textContent = t("message.loading");
    lacks.textContent = "";
    make.disabled = true;
    const there = await timesIn(copy);
    if (mine !== copy) return;
    has.textContent = there.error || (there.times.length ? told("copy.has", there.times) : t("error.copy_empty"));
    make.disabled = !there.times || !there.times.length;
    const { times } = await now;
    if (mine !== copy || !times || make.disabled) return;
    const alone = times.filter((time) => !there.times.includes(time));
    if (alone.length) lacks.textContent = told("copy.lacks", alone);
  };
  const keep = toggle(t("copy.keep", { where: where(main) }), true, t(main.tested && main.tested.state === "ok" ? "copy.keep_help" : "copy.keep_help_away"));
  const make = button(t("action.make_main"), async () => {
    error.textContent = "";
    make.disabled = true;
    const place = where(copy);
    const answer = await api("POST", `/api/v1/repos/${copy.id}/use`, { keep: keep.input.checked });
    make.disabled = false;
    if (!answer.ok) {
      error.textContent = errorText(answer.data);
      return;
    }
    closeDialog();
    toast(t("copy.made_main", { name: plan.name, where: place }), "ok");
    await refresh();
  }, "", "storage");
  openDialog(t("copy.main_title"), el("div", { class: "stack" },
    copies.length > 1 ? field(t("copy.which"), select(copies.map((repo) => [repo.id, where(repo)]), copy.id, { onchange: (event) => {
      copy = copies.find((repo) => repo.id === event.target.value);
      look();
    } })) : null,
    text, has, lacks, keep, error,
    el("div", { class: "actions" }, button(t("action.cancel"), closeDialog, "secondary"), make)));
  look();
}

// The options of an rclone storage that log in: its secrets set, and the plain ones that name
// who logs in; a maintenance types them again, with rights to delete.
function loginOptions(storage) {
  const set = storage.options || {};
  const secrets = storage.secret_set || [];
  return optionsFor(kindOf(storage), set.provider || "")
    .filter((o) => (o.secret ? secrets.includes(o.name) : /^(user|username|account|email|client_id)$/.test(o.name) && set[o.name]));
}

// The maintenance of a repository on an append-only storage: its retention and a prune, with
// a login that may delete, typed now and never kept (and QuickRest's password, as for any
// deletion).
async function maintenanceDialog(repo, plan) {
  await loadProviders();
  const storage = STATE.config.storages.find((s) => s.id === repo.storage);
  const inputs = {};
  let address = null;
  const fields = el("div", { class: "grid-fields" });
  if (storage.kind === "rest") {
    address = textInput(storage.maintenance_location || storage.location, { class: "mono" });
    inputs.user = textInput("");
    inputs.password = el("input", { type: "password", autocomplete: "new-password" });
    fields.append(field(t("maintain.address"), address, t("maintain.address_help"), true),
      field(t("maintain.user"), inputs.user), field(t("maintain.password"), inputs.password));
  } else {
    // A key keeps its lines, and who logs in is no secret: each has the control of the storage's form.
    for (const option of loginOptions(storage)) {
      inputs[option.name] = optionControl({ ...option, examples: null }, "", false);
      fields.append(field(option.name.replaceAll("_", " "), inputs[option.name], "", inputs[option.name].tagName === "TEXTAREA"));
    }
  }
  const retention = plan.forget ? toggle(t("maintain.retention"), true, describeRetention(plan.retention, plan.forget)) : null;
  const prune = toggle(t("maintain.prune"), true, t("maintain.prune_help"));
  const intro = el("div", { class: "stack" },
    el("p", { class: "muted", text: t(storage.kind === "rest" ? "maintain.text_rest" : "maintain.text_rclone") }),
    fields, retention, prune,
    el("p", { class: "muted small", text: t("maintain.reauth") }));
  withReauth(t("maintain.title", { name: plan.name }), intro, t("action.maintain_run"), async (headers) => {
    const login = {};
    for (const [name, input] of Object.entries(inputs)) if (input.value) login[name] = input.value;
    const body = { login, retention: Boolean(retention && retention.input.checked), prune: prune.input.checked };
    if (address) body.address = address.value.trim();
    const answer = await api("POST", `/api/v1/repos/${repo.id}/maintain`, body, headers);
    if (!answer.ok) return errorText(answer.data);
    closeDialog();
    queuedToast(answer.data.id);
    await refresh();
    return "";
  });
}

// Create a repository that went missing, once confirmed: never done unasked, the place may
// be a disk not mounted.
async function createRepo(repo) {
  if (!(await confirmDialog(t("repo.create_title"), t("repo.create_text", { url: repo.url }), t("action.create_repo")))) return;
  const answer = await api("POST", `/api/v1/repos/${repo.id}/test`, { create: true });
  const ok = answer.ok && answer.data.state === "ok";
  toast(ok ? t("repo.created") : answer.ok ? testError(answer.data) : errorText(answer.data), ok ? "ok" : "error");
  await refresh();
}

// ---------------------------
//   Written for somewhere else
// ---------------------------

// A plan to be made again, on another machine or here: the command of the terminal, and a file of configuration as
// code with it alone. The service writes both, as its own terminal reads them.
async function writtenPlan(plan) {
  const here = stillHere();
  const answer = await api("GET", `/api/v1/plans/${plan.id}/written`);
  if (!here(answer)) return;
  if (!answer.ok) {
    toast(errorText(answer.data), "error");
    return;
  }
  const { command, yaml, secrets } = answer.data;
  const text = el("pre", { class: "log" });
  const help = el("p", { class: "muted small" });
  const storages = [...new Set([plan.storage, plan.source, ...(plan.replicas || []).map((copy) => copy.storage)].filter(Boolean))].map((id) => (storageOf(id) || {}).name || id).join(", ");
  const name = `${plan.name.replace(/[^\p{L}\p{N}._-]+/gu, "-")}.yaml`;
  const save = button(t("action.download"), () => saveFile(yaml, name, "application/yaml"), "secondary", "download");
  let form = "command";
  const draw = () => {
    text.textContent = form === "command" ? command : yaml;
    help.textContent = t(`written.${form}_help`, { storages });
    save.hidden = form === "command";
  };
  const forms = segmented([["command", t("written.command")], ["file", t("written.file")]], form, (key) => {
    form = key;
    draw();
  });
  forms.setAttribute("aria-label", t("action.write_plan"));
  draw();
  openDialog(t("written.title", { name: plan.name }), el("div", { class: "stack" },
    forms,
    help,
    text,
    secrets.length ? banner("info", t("written.secrets", { secrets: secrets.map((one) => t(`written.secret_${one}`)).join(", ") })) : null,
    el("div", { class: "actions" }, save, button(t("action.copy"), () => copyText(text.textContent), "", "copy"))));
}

// ---------------------------
//   View
// ---------------------------

// The page of the plan id, on a tab (snapshots, runs, repositories, log); above them, what it
// is doing now.
async function planPage(view, id, tab) {
  const plan = planOf(id);
  if (!plan) {
    setHeader(t("plan.not_found"), ["plans", t("nav.plans")]);
    view.append(empty("plans", t("plan.not_found")));
    return;
  }
  const declaredPlan = fromFile("plans", plan.name);
  setHeader(plan.name, ["plans", t("nav.plans")],
    can("run") ? button(t("action.run_now"), () => queue(`/api/v1/plans/${plan.id}/run`), "", "play") : null,
    declaredPlan || !can("admin") ? null : button(t("action.edit"), () => editPlanPanel(plan), "secondary", "edit"),
    // On a phone the search is its icon alone: the four buttons stay on one row.
    can("restore") ? Object.assign(button(el("span", { class: "phone-hidden", text: t("action.find_file") }), () => findFile(plan.id), "secondary", "search"), { title: t("action.find_file"), ariaLabel: t("action.find_file") }) : null,
    can("run") ? menu(t("action.more"), [
      declaredPlan || !can("admin") ? null : plan.enabled ? [t("action.pause"), "pause", () => setEnabled(plan, false)] : [t("action.resume"), "play", () => setEnabled(plan, true)],
      plan.forget && !appendOnlyRepo(plan.id) ? [t("action.forget_now"), "history", () => queue(`/api/v1/plans/${plan.id}/forget`)] : null,
      advancedMode() && can("admin") ? [t("console.open"), "logs", () => resticConsole(plan)] : null,
      can("admin") ? [t("action.duplicate"), "copy", () => duplicatePlan(plan)] : null,
      can("admin") ? [t("action.write_plan"), "download", () => writtenPlan(plan)] : null,
      declaredPlan || !can("admin") ? null : [t("action.delete"), "trash", async () => {
        if (await deletePlan(plan)) go("plans");
      }, "danger"],
    ]) : null);
  // Its state next to the way back, in the top bar that stays while the page scrolls.
  document.getElementById("crumb").append(" ", stateChip(plan.id));
  const banners = document.getElementById("banners");
  if (fromFile("plans", plan.name)) banners.append(fromFileBanner("plan"));
  // Its storage is a disk that is away: the backups wait for it, not a failure.
  const onDisk = storageOf(plan.storage);
  if (onDisk && onDisk.disk_uuid && diskState(onDisk) && !STATE.status.disks[onDisk.id].present) {
    banners.append(banner("info", t(onDisk.on_plug ? "disk.plan_away_plug" : "disk.plan_away", { name: onDisk.name })));
  }
  if (!plan.enabled) banners.append(banner("info", t("plan.paused_banner"), declaredPlan || !can("admin") ? null : button(t("action.resume"), () => setEnabled(plan, true), "secondary")));
  for (const problem of plan.problems || []) banners.append(banner("warning", problemText(problem)));
  for (const [repo, copy] of copiesBehind(plan.id)) banners.append(banner("warning", copyBehindText(repo, copy)));
  for (const repo of STATE.config.repos.filter((r) => r.plan === plan.id && r.tested && NOT_MADE.includes(r.tested.code))) {
    const place = repo.id === plan.id ? plan : (plan.replicas || []).find((r) => r.id === repo.id) || {};
    const words = { name: repo.id === plan.id ? t("plan.main_repo") : t("plan.replica"), url: repo.url };
    const { code, params } = repo.tested;
    const told = NO_FIRST.includes(code) ? testError(repo.tested) : params && params.text ? `(${params.text})` : "";
    const why = restDepthText(place.storage, place.path) || told;
    // Its own, with a copy that has the snapshots: an empty one in its place is not what one wants.
    const copies = STATE.config.repos.filter((r) => r.plan === plan.id && r.id !== plan.id && r.tested && r.tested.state === "ok");
    const copied = repo.id === plan.id && code === "repo_missing" && !why && copies.length > 0;
    banners.append(banner("error", why ? `${t("repo.not_created", words)} ${why}` : t(copied ? "repo.missing_copied" : code === "repo_missing" ? "repo.missing" : "repo.not_created", words),
      copied && mayUseCopy(plan) ? button(t("action.use_copy"), () => useCopyDialog(plan, copies), "", "storage") : null,
      can("admin") ? button(t("action.create_repo"), () => createRepo(repo), "secondary", "plus") : null,
      NO_FIRST.includes(code) && !declaredPlan && can("admin") ? button(t("action.edit_plan"), () => editPlanPanel(plan, "where"), "secondary", "edit") : null));
  }
  const charts = el("div", { class: "grid two" }, card(null, null, loading(1, t("message.loading"), true)), card(null, null, loading(1, t("message.loading"), true)));
  // What the plan is doing now: its backups, and the work on its repositories.
  const repos = new Set(STATE.config.repos.filter((r) => r.plan === plan.id).map((r) => r.id));
  const facts = planFacts(plan);
  view.append(planHead(plan), ...planKeys(plan), planError(plan) || "", ...planDoubts(plan), runningCard((op) => op.plan === plan.id || repos.has(op.repo)), archivesCard(plan), facts, charts);
  const panes = el("div");
  view.append(card(null, null, panes));
  const ops = await api("GET", `/api/v1/operations?plan=${plan.id}&limit=200`);
  clear(charts).append(...(ops.ok ? planCharts(ops.data) : [card(null, null, el("p", { class: "error", text: errorText(ops.data) }))]));
  if (ops.ok) facts.files.textContent = lastFiles(ops.data);
  panes.append(tabs([
    ["snapshots", t("plan.tab_snapshots"), (pane) => snapshotsPane(pane, plan)],
    ["runs", t("plan.tab_runs"), (pane) => {
      const list = operationsList(() => ({ plan: plan.id }));
      pane.append(list);
      list.load();
    }],
    ["repositories", t("plan.tab_repositories"), (pane) => repositoriesPane(pane, plan)],
    ["log", t("plan.tab_log"), (pane) => stepsPane(pane, plan)],
  ], tab || "snapshots", (key) => history.replaceState(null, "", `#/plans/${plan.id}/${key}`)));
}
