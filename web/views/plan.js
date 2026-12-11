"use strict";

// A plan's page: what it backs up and where, when, how long it keeps it and whether a
// restore was verified; its size over time; its snapshots (browse, download, restore,
// forget), its runs and its repositories (test, check, prune, restore test, key).

// ---------------------------
//   Summary
// ---------------------------

// The facts of a plan.
function planFacts(plan) {
  const info = statusPlan(plan.id);
  const verified = info.verified;
  // Only a restore test that passed is recorded: { time, files, compared }.
  const verifiedText = verified
    ? t("plan.verified_on", { time: when(verified.time), files: verified.files })
    : plan.verify_schedule ? t("plan.not_verified_yet") : t("plan.verify_off");
  return facts([
    [t("plan.what"), el("span", { class: "mono small" }, plan.paths.join("\n"))],
    [t("plan.where"), el("span", {}, planWhere(plan), plan.own_key ? el("span", { class: "badge muted", text: t("plan.own_key") }) : null)],
    [t("plan.schedule"), plan.enabled ? (plan.schedule ? describeSchedule(plan.schedule) : t("plan.manual")) : t("plan.paused_short")],
    [t("plan.next"), info.next ? `${when(info.next)} (${relative(info.next)})` : "—"],
    [t("plan.size"), sizeText(plan)],
    [t("plan.retention"), describeRetention(plan.retention, plan.forget)],
    [t("plan.checks"), [plan.prune_schedule ? `${t("kind.prune")}: ${describeSchedule(plan.prune_schedule)}` : null, plan.check_schedule ? `${t("kind.check")}: ${describeSchedule(plan.check_schedule)}` : null].filter(Boolean).join(" · ") || t("plan.no_checks")],
    [t("plan.last"), info.last ? el("span", {}, statusBadge(info.last.status), " ", when(info.last.ended)) : t("plan.never_run")],
    [t("plan.last_good"), info.last_good ? when(info.last_good.ended) : "—"],
    [t("plan.restorable"), el("span", { class: verified ? "ok" : "muted" }, verified ? icon("shield") : null, verifiedText)],
  ]);
}

// The last size measured of a plan's repository, what compression saves on it and the
// compression mode the plan asks for.
function sizeText(plan) {
  const board = boardPlan(plan.id);
  const mode = t("plan.compression_is", { mode: t(`plan.compression_${plan.compression}`) });
  if (!board.size) return el("span", {}, t("plan.size_unknown"), el("span", { class: "small muted", text: ` · ${mode}` }));
  const saved = board.uncompressed > board.size ? Math.round((1 - board.size / board.uncompressed) * 100) : 0;
  const text = saved > 0 ? t("plan.size_saved", { size: bytes(board.size), saved, raw: bytes(board.uncompressed) }) : bytes(board.size);
  return el("span", {}, text, el("span", { class: "small muted", text: ` · ${mode}` }));
}

// The charts of a plan's backups: repository size and data added per backup.
function planCharts(ops) {
  const backups = ops.filter((o) => o.kind === "backup" && o.summary && ["success", "warning"].includes(o.status)).reverse();
  if (!backups.length) return el("p", { class: "muted", text: t("chart.no_data") });
  const labels = backups.map((o) => day(o.ended || o.queued));
  const size = lines(labels, [{ label: t("plan.repo_size"), values: backups.map((o) => o.summary.repo_size ?? null) }], t("plan.repo_size"));
  const added = stackedBars(backups.map((o) => ({ label: when(o.ended), parts: { added: Math.max(1, Math.round((o.summary.data_added || 0) / 1048576)) } })), [["added", t("plan.data_added_mib"), "fill-accent"]], t("plan.data_added_mib"));
  return el("div", { class: "grid two" }, el("div", {}, el("h3", { text: t("plan.repo_size") }), size), el("div", {}, el("h3", { text: t("plan.data_added_mib") }), added));
}

// ---------------------------
//   Snapshots
// ---------------------------

// The snapshots of one of a plan's repositories, with browse, restore and forget.
async function snapshotsPane(pane, plan) {
  const repos = STATE.config.repos.filter((r) => r.plan === plan.id);
  let repo = repos[0] ? repos[0].id : plan.id;
  const body = el("div");
  const picker = repos.length > 1 ? field(t("snapshot.repository"), select(repos.map((r) => [r.id, r.name]), repo, { onchange: (e) => {
    repo = e.target.value;
    load();
  } })) : null;
  pane.append(...[picker, body].filter(Boolean));
  const load = async () => {
    clear(body).append(el("p", { class: "muted", text: t("message.loading") }));
    const answer = await api("GET", `/api/v1/repos/${repo}/snapshots`);
    clear(body);
    if (!answer.ok) {
      body.append(el("p", { class: "error", text: errorText(answer.data) }));
      return;
    }
    const snaps = answer.data.filter((s) => !s.plan || s.plan === plan.id);
    if (!snaps.length) {
      body.append(empty("history", t("snapshot.none")));
      return;
    }
    const chosen = new Set();
    const protect = STATE.status && STATE.status.protect;
    const forget = button(t("action.forget_chosen"), async () => {
      if (!chosen.size) return;
      if (!(await confirmDialog(t("snapshot.forget_title"), t("snapshot.forget_text", { count: chosen.size }), t("action.forget"), true))) return;
      await queue(`/api/v1/repos/${repo}/snapshots/forget`, { snapshots: [...chosen] });
    }, "danger small", "trash");
    forget.disabled = true;
    const table = el("table", { class: "list" },
      el("thead", {}, el("tr", {}, protect ? null : el("th"), [t("snapshot.time"), t("snapshot.id"), t("snapshot.changes"), t("snapshot.added"), t("snapshot.size"), ""].map((h) => el("th", { text: h })))),
      el("tbody", {}, [...snaps].reverse().map((snap) => {
        const s = snap.summary || {};
        const box = el("input", { type: "checkbox", "aria-label": snap.short_id, onchange: (e) => {
          if (e.target.checked) chosen.add(snap.id);
          else chosen.delete(snap.id);
          forget.disabled = !chosen.size;
        } });
        const changes = s.files_new !== undefined
          ? el("span", { class: "changes" }, el("b", { class: "ok", title: t("snapshot.new"), text: `+${number(s.files_new)}` }), el("b", { class: "warn", title: t("snapshot.changed"), text: `~${number(s.files_changed)}` }))
          : "—";
        return el("tr", {},
          protect ? null : el("td", {}, box),
          el("td", { title: snap.time, text: new Date(snap.time).toLocaleString(I18N.locale, { dateStyle: "medium", timeStyle: "short" }) }),
          el("td", { class: "mono", text: snap.short_id }),
          el("td", {}, changes),
          el("td", { text: bytes(s.data_added) }),
          el("td", { text: bytes(s.total_bytes_processed) }),
          el("td", { class: "row-actions" }, button(t("action.browse"), () => browseSnapshot(repo, plan, snap, "/"), "secondary small", "folder")));
      })));
    body.append(el("div", { class: "table-scroll" }, table));
    if (!protect) body.append(el("div", { class: "actions" }, forget));
  };
  await load();
}

// One folder of a snapshot in the dialog: open folders, download files or folders, restore what is chosen.
async function browseSnapshot(repo, plan, snap, path) {
  const answer = await api("GET", `/api/v1/repos/${repo}/ls?snapshot=${encodeURIComponent(snap.id)}&path=${encodeURIComponent(path)}`);
  if (!answer.ok) {
    toast(errorText(answer.data), "error");
    return;
  }
  const chosen = new Set();
  const parent = path === "/" ? null : path.replace(/\/[^/]+\/?$/, "") || "/";
  const download = (entry, archive) => {
    const query = `snapshot=${encodeURIComponent(snap.id)}&path=${encodeURIComponent(entry.path)}${archive ? `&archive=${archive}` : ""}`;
    return el("a", { href: `/api/v1/repos/${repo}/download?${query}`, download: "", class: "small" }, archive ? archive.toUpperCase() : t("action.download"));
  };
  const rows = answer.data.entries.map((entry) => el("tr", {},
    el("td", {}, el("input", { type: "checkbox", "aria-label": entry.name, onchange: (e) => (e.target.checked ? chosen.add(entry.path) : chosen.delete(entry.path)) })),
    el("td", {}, entry.type === "dir" ? button(entry.name, () => browseSnapshot(repo, plan, snap, entry.path), "link", "folder") : el("span", { class: "file" }, icon("file"), entry.name)),
    el("td", { text: entry.type === "dir" ? "" : bytes(entry.size) }),
    el("td", { class: "small muted", text: entry.mtime ? new Date(entry.mtime).toLocaleString(I18N.locale, { dateStyle: "short", timeStyle: "short" }) : "" }),
    el("td", { class: "row-actions" }, entry.type === "dir" ? [download(entry, "zip"), " ", download(entry, "tar")] : download(entry, ""))));
  const roots = STATE.config.roots.restore;
  const rootSelect = select(roots.map((r) => [r, r]), roots[0]);
  const nameInput = textInput(`restore-${snap.short_id}`);
  const error = el("p", { class: "error", role: "alert" });
  const restore = el("div", { class: "restore-box" },
    el("h3", { text: t("restore.title") }),
    roots.length
      ? el("div", { class: "grid-fields" }, field(t("restore.root"), rootSelect), field(t("restore.name"), nameInput, t("restore.help")))
      : el("p", { class: "muted", text: t("check.roots_unset", { name: "RESTORE_ROOTS" }) }),
    error,
    roots.length ? el("div", { class: "actions" }, button(t("action.restore"), async () => {
      const paths = chosen.size ? [...chosen] : [path];
      const result = await queue(`/api/v1/repos/${repo}/restore`, { snapshot: snap.id, paths, root: rootSelect.value, name: nameInput.value });
      if (result.ok) closeDialog();
      else error.textContent = errorText(result.data);
    }, "", "restore")) : null);
  const crumbs = el("nav", { class: "path-crumbs" }, button("/", () => browseSnapshot(repo, plan, snap, "/"), "link"));
  let walked = "";
  for (const part of path.split("/").filter(Boolean)) {
    walked += `/${part}`;
    const target = walked;
    crumbs.append(el("span", { class: "muted", text: "/" }), button(part, () => browseSnapshot(repo, plan, snap, target), "link"));
  }
  openDialog(t("snapshot.browse_title", { id: snap.short_id, time: new Date(snap.time).toLocaleString(I18N.locale, { dateStyle: "medium", timeStyle: "short" }) }), el("div", { class: "stack" },
    crumbs,
    el("div", { class: "table-scroll tall" }, el("table", { class: "list" },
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
        el("div", { class: "plan-title" }, dot(repo.tested), el("strong", { text: repo.id === plan.id ? t("plan.main_repo") : t("plan.replica") }), repo.own_key ? el("span", { class: "badge muted", text: t("plan.own_key") }) : null),
        el("p", { class: "mono small muted ellipsis", text: repo.url }),
        stats ? el("p", { class: "small muted", text: t("plan.repo_size_is", { size: bytes(stats) }) }) : null),
      el("div", { class: "repo-actions" },
        button(t("action.test"), async () => {
          const answer = await api("POST", `/api/v1/repos/${repo.id}/test`);
          toast(answer.ok && answer.data.state === "ok" ? t("tested.ok") : t(`error.${(answer.data && (answer.data.code || answer.data.error)) || "unknown"}`), answer.ok && answer.data.state === "ok" ? "ok" : "error");
          await refresh();
        }, "secondary small", "check"),
        menu(t("action.more"), [
          [t("action.check_now"), "shield", () => queue(`/api/v1/repos/${repo.id}/check`)],
          [t("action.verify_now"), "restore", () => queue(`/api/v1/repos/${repo.id}/verify`)],
          [t("action.prune_now"), "trash", () => queue(`/api/v1/repos/${repo.id}/prune`)],
          [t("action.stats_now"), "history", () => queue(`/api/v1/repos/${repo.id}/stats`)],
          [t("action.unlock"), "refresh", () => queue(`/api/v1/repos/${repo.id}/unlock`)],
          [t("action.change_key"), "key", () => repoKeyDialog(repo)],
        ]))));
  }
}

// Create a repository that went missing, once confirmed: never done unasked, the place may
// be a disk not mounted.
async function createRepo(repo) {
  if (!(await confirmDialog(t("repo.create_title"), t("repo.create_text", { url: repo.url }), t("action.create_repo")))) return;
  const answer = await api("POST", `/api/v1/repos/${repo.id}/test`, { create: true });
  const ok = answer.ok && answer.data.state === "ok";
  toast(ok ? t("repo.created") : errorText(answer.ok ? { error: answer.data.code } : answer.data), ok ? "ok" : "error");
  await refresh();
}

// ---------------------------
//   View
// ---------------------------

// The page of the plan id, on a tab (snapshots, runs, repositories); above them, what it
// is doing now.
async function planPage(view, id, tab) {
  const plan = planOf(id);
  if (!plan) {
    setHeader(t("plan.not_found"), ["plans", t("nav.plans")]);
    view.append(empty("plans", t("plan.not_found")));
    return;
  }
  setHeader(plan.name, ["plans", t("nav.plans")],
    button(t("action.run_now"), () => queue(`/api/v1/plans/${plan.id}/run`), "", "play"),
    button(t("action.edit"), () => editPlanPanel(plan), "secondary", "edit"),
    menu(t("action.more"), [
      plan.enabled ? [t("action.pause"), "pause", () => setEnabled(plan, false)] : [t("action.resume"), "play", () => setEnabled(plan, true)],
      [t("action.forget_now"), "history", () => queue(`/api/v1/plans/${plan.id}/forget`)],
      [t("action.delete"), "trash", async () => {
        if (await deletePlan(plan)) go("plans");
      }, "danger"],
    ]));
  const banners = document.getElementById("banners");
  if (!plan.enabled) banners.append(banner("info", t("plan.paused_banner"), button(t("action.resume"), () => setEnabled(plan, true), "secondary")));
  for (const problem of plan.problems || []) banners.append(banner("warning", problemText(problem)));
  for (const repo of STATE.config.repos.filter((r) => r.plan === plan.id && r.tested && r.tested.code === "repo_missing")) {
    banners.append(banner("error", t("repo.missing", { name: repo.id === plan.id ? t("plan.main_repo") : t("plan.replica"), url: repo.url }),
      button(t("action.create_repo"), () => createRepo(repo), "secondary", "plus")));
  }
  const charts = el("div", {}, el("p", { class: "muted", text: t("message.loading") }));
  // What the plan is doing now: its backups, and the work on its repositories.
  const repos = new Set(STATE.config.repos.filter((r) => r.plan === plan.id).map((r) => r.id));
  view.append(runningCard((op) => op.plan === plan.id || repos.has(op.repo)));
  view.append(el("div", { class: "grid two" }, card(t("plan.summary"), stateChip(plan.id), planFacts(plan)), card(t("plan.history"), runStrip(boardPlan(plan.id).recent), charts)));
  const panes = el("div");
  view.append(card(null, null, panes));
  const ops = await api("GET", `/api/v1/operations?plan=${plan.id}&limit=200`);
  clear(charts).append(ops.ok ? planCharts(ops.data) : el("p", { class: "error", text: errorText(ops.data) }));
  panes.append(tabs([
    ["snapshots", t("plan.tab_snapshots"), (pane) => snapshotsPane(pane, plan)],
    ["runs", t("plan.tab_runs"), (pane) => pane.append(ops.ok ? operationsTable(ops.data.slice(0, 50)) : el("p", { class: "error", text: errorText(ops.data) }))],
    ["repositories", t("plan.tab_repositories"), (pane) => repositoriesPane(pane, plan)],
  ], tab || "snapshots", (key) => history.replaceState(null, "", `#/plans/${plan.id}/${key}`)));
}
