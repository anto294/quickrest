// Taking a file or a folder out of a snapshot. A file goes at once, as restic reads it. For a
// folder, or a file that is large, there are two ways, asked first: at once too, with the page left
// open until the end; or prepared on the machine of QuickRest, to be downloaded when it is ready,
// with its size known and from where it broke off (src/archives.rs).

// A file of more bytes than this is asked about, as a folder is.
const LARGE_FILE = 1024 ** 3;

// The address that streams an entry of a snapshot: a folder as a zip or a tar, a file as it is. With
// the size that the list of its folder has, the browser shows how much of a file is left, and sees
// that one is cut short.
function downloadAddress(repo, snapshot, path, archive = "", size = 0) {
  const more = archive ? `&archive=${encodeURIComponent(archive)}` : size ? `&size=${encodeURIComponent(size)}` : "";
  return `/api/v1/repos/${encodeURIComponent(repo)}/download?snapshot=${encodeURIComponent(snapshot)}&path=${encodeURIComponent(path)}${more}`;
}

// What downloads an entry ({path, type, size}) of a snapshot: a link for a file, a button that
// asks how for a folder or a large file; nothing for a link, a pipe or a device, which hold nothing
// to take and come with their folder. cls is of the look they have where they stand; back, if any,
// opens again what the question took the place of.
function downloadControl(repo, snapshot, entry, cls = "small", back = null) {
  if (!["dir", "file"].includes(entry.type)) return null;
  if (entry.type !== "dir" && (entry.size || 0) <= LARGE_FILE) {
    return el("a", { href: downloadAddress(repo, snapshot, entry.path, "", entry.size), download: "", class: cls }, cls.includes("button") ? icon("download") : null, t("action.download"));
  }
  return button(t("action.download"), () => downloadDialog(repo, snapshot, entry, back || closeDialog), cls.includes("button") ? "secondary small" : "link small", cls.includes("button") ? "download" : "");
}

// Ask how a folder or a large file is to be downloaded; over is what comes after.
function downloadDialog(repo, snapshot, entry, over) {
  const folder = entry.type === "dir";
  const name = entry.path.split("/").filter(Boolean).pop() || "/";
  const hours = STATE.config.settings.archive_hours || 24;
  let archive = folder ? "zip" : "";
  const error = el("p", { class: "error", role: "alert" });
  const now = el("a", { class: "button secondary", download: "", onclick: () => setTimeout(over) }, icon("download"), t("archive.now"));
  const draw = () => now.setAttribute("href", downloadAddress(repo, snapshot, entry.path, archive, entry.size));
  draw();
  const kinds = !folder ? null : field(t("archive.format"), segmented([["zip", "ZIP"], ["tar", "TAR"]], archive, (chosen) => {
    archive = chosen;
    draw();
  }), t("archive.format_help"));
  // For who closes the page meanwhile; not where the notifications tell of every operation.
  const notify = notifyReady() && STATE.config.settings.notify_on !== "always" ? toggle(t("archive.notify"), false, t("archive.notify_help")) : null;
  const prepare = button(t("archive.prepare"), async () => {
    error.textContent = "";
    const asked = { snapshot, path: entry.path, archive, ...(notify && notify.input.checked ? { notify: true } : {}) };
    const answer = await api("POST", `/api/v1/repos/${repo}/archives`, asked);
    if (!answer.ok) {
      error.textContent = errorText(answer.data);
      return;
    }
    over();
    toast(t("archive.preparing", { name }), "ok", [t("action.open"), () => showOperation(answer.data.id)]);
    await loadStatus();
  }, "", "storage");
  const way = (title, help, control, more = null) => el("section", { class: "way" }, el("div", { class: "way-text" }, el("strong", { text: title }), el("small", { class: "muted", text: help }), more), control);
  openDialog(t("archive.title", { name }), el("div", { class: "stack" },
    entry.size ? el("p", { class: "muted", text: bytes(entry.size) }) : null,
    kinds,
    way(t("archive.prepare_title"), t("archive.prepare_help", { count: hours, n: number(hours) }), prepare, notify),
    way(t("archive.now_title"), t(folder ? "archive.now_help" : "archive.now_help_file"), now),
    error,
    el("div", { class: "actions" }, button(t("action.cancel"), over, "secondary"))));
}

// ---------------------------
//   Those that are ready
// ---------------------------

// The address of one that is ready.
function archiveAddress(repo, id) {
  return `/api/v1/repos/${encodeURIComponent(repo)}/archives/${encodeURIComponent(id)}`;
}

// The name of what an operation prepares, as who asked for it knows it.
function archiveName(op) {
  return ((op.summary || {}).path || "").split("/").filter(Boolean).pop() || "/";
}

// Begin to download one that is ready, as a click on its link does.
function takeArchive(repo, id) {
  const taken = el("a", { href: archiveAddress(repo, id), download: "", hidden: "" });
  document.body.append(taken);
  taken.click();
  taken.remove();
}

// What the window of an operation that prepared one offers, once it is over: to download it, while it is there;
// to prepare the same one again when it is not, or could not be made.
async function archiveOffer(op) {
  if (op.kind !== "archive" || !can("restore") || !OPERATION_DONE.includes(op.status)) return null;
  const { ready, path, archive = "", snapshot_id: snapshot } = op.summary || {};
  let gone = null;
  if (ready) {
    const answer = await api("GET", "/api/v1/archives");
    if (answer.ok && answer.data.archives.some((one) => one.id === ready)) {
      return el("a", { class: "button small", href: archiveAddress(op.repo, ready), download: "" }, icon("download"), t("action.download"));
    }
    gone = el("span", { class: "muted small", text: t(answer.ok ? "error.archive_gone" : `error.${answer.data.error}`) });
  }
  const there = path && snapshot && STATE.config.repos.some((repo) => repo.id === op.repo);
  return [gone, there ? button(t("archive.again"), () => queue(`/api/v1/repos/${encodeURIComponent(op.repo)}/archives`, { snapshot, path, archive }), "secondary small", "storage") : null];
}

// The card of the files that are ready: those of a plan, from its repository and its copies, or
// without one those of every plan, for the dashboard. It is not there when there is none, and is read
// again when the status says that they changed.
function archivesCard(plan = null) {
  const body = el("ul", { class: "rows archives" });
  const node = card(t("archive.ready_title"), null, el("p", { class: "muted small", text: t(plan ? "archive.ready_help" : "archive.ready_help_all") }), body);
  node.dataset.live = "1";
  node.hidden = true;
  let read = null;
  let asked = 0;
  const load = async () => {
    const mine = ++asked;
    const answer = await api("GET", "/api/v1/archives");
    // They were asked for again meanwhile.
    if (mine !== asked) return;
    const plans = new Map(STATE.config.repos.map((repo) => [repo.id, repo.plan]));
    const ready = (answer.ok ? answer.data.archives : []).filter((one) => !plan || plans.get(one.repo) === plan.id);
    node.hidden = !ready.length;
    clear(body).append(...ready.map((one) => archiveRow(one, plan ? "" : plans.get(one.repo), load)));
  };
  node.refresh = () => {
    const now = STATE.status ? STATE.status.archives : null;
    if (now === read) return;
    read = now;
    load();
  };
  if (can("restore")) node.refresh();
  else node.refresh = () => {};
  return node;
}

// One that is ready: what it is, of which plan (where they are all together), for how long yet, to
// download or to delete now.
function archiveRow(one, planId, changed) {
  const place = archiveAddress(one.repo, one.id);
  const left = ticking(el("span", { text: relative(one.ends) }), one.ends);
  return el("li", {},
    el("div", { class: "way-text" },
      el("strong", { class: "break", text: one.name }),
      el("small", { class: "muted" }, planId ? [link(`#/plans/${planId}`, planName(planId)), " · "] : null, `${bytes(one.size)} · `, one.by ? `${t("archive.by", { name: one.by })} · ` : "", t("archive.goes"), " ", left),
      el("small", { class: "muted mono break", text: one.path })),
    el("div", { class: "row-actions" },
      el("a", { class: "button small", href: place, download: "" }, icon("download"), t("action.download")),
      button(t("archive.delete_now"), async () => {
        const answer = await api("DELETE", place);
        // Gone by itself meanwhile: it is what was wanted.
        if (!answer.ok && answer.status !== 404) toast(errorText(answer.data), "error");
        else toast(t("archive.deleted", { name: one.name }), "ok");
        await changed();
      }, "secondary small", "trash")));
}
