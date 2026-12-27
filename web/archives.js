// Taking a file or a folder out of a snapshot. A file goes at once, as restic reads it. For a
// folder, or a file that is large, there are two ways, asked first: at once too, with the page left
// open until the end; or prepared on the machine of QuickRest, to be downloaded when it is ready,
// with its size known and from where it broke off (src/archives.rs).

// A file of more bytes than this is asked about, as a folder is.
const LARGE_FILE = 1024 ** 3;

// The address that streams an entry of a snapshot: a file as it is, a folder as a zip or a tar.
function downloadAddress(repo, snapshot, path, archive = "") {
  return `/api/v1/repos/${encodeURIComponent(repo)}/download?snapshot=${encodeURIComponent(snapshot)}&path=${encodeURIComponent(path)}${archive ? `&archive=${encodeURIComponent(archive)}` : ""}`;
}

// What downloads an entry ({path, type, size}) of a snapshot: a link for a file, a button that
// asks how for a folder or a large file. cls is of the look they have where they stand; back, if
// any, opens again what the question took the place of.
function downloadControl(repo, snapshot, entry, cls = "small", back = null) {
  if (entry.type !== "dir" && (entry.size || 0) <= LARGE_FILE) {
    return el("a", { href: downloadAddress(repo, snapshot, entry.path), download: "", class: cls }, cls.includes("button") ? icon("download") : null, t("action.download"));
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
  const draw = () => now.setAttribute("href", downloadAddress(repo, snapshot, entry.path, archive));
  draw();
  const kinds = !folder ? null : field(t("archive.format"), segmented([["zip", "ZIP"], ["tar", "TAR"]], archive, (chosen) => {
    archive = chosen;
    draw();
  }), t("archive.format_help"));
  const prepare = button(t("archive.prepare"), async () => {
    error.textContent = "";
    const answer = await api("POST", `/api/v1/repos/${repo}/archives`, { snapshot, path: entry.path, archive });
    if (!answer.ok) {
      error.textContent = errorText(answer.data);
      return;
    }
    over();
    toast(t("archive.preparing", { name }), "ok", [t("action.open"), () => showOperation(answer.data.id)]);
    await loadStatus();
  }, "", "storage");
  const way = (title, help, control) => el("section", { class: "way" }, el("div", { class: "way-text" }, el("strong", { text: title }), el("small", { class: "muted", text: help })), control);
  openDialog(t("archive.title", { name }), el("div", { class: "stack" },
    entry.size ? el("p", { class: "muted", text: bytes(entry.size) }) : null,
    kinds,
    way(t("archive.prepare_title"), t("archive.prepare_help", { count: hours, n: number(hours) }), prepare),
    way(t("archive.now_title"), t("archive.now_help"), now),
    error,
    el("div", { class: "actions" }, button(t("action.cancel"), over, "secondary"))));
}

// ---------------------------
//   Those that are ready
// ---------------------------

// The card of a plan's files that are ready, from its repository and its copies: it is not there
// when there is none, and is read again when the status says that they changed.
function archivesCard(plan) {
  const body = el("ul", { class: "rows archives" });
  const node = card(t("archive.ready_title"), null, el("p", { class: "muted small", text: t("archive.ready_help") }), body);
  node.dataset.live = "1";
  node.hidden = true;
  let read = null;
  let asked = 0;
  const load = async () => {
    const mine = ++asked;
    const repos = STATE.config.repos.filter((repo) => repo.plan === plan.id);
    const answers = await Promise.all(repos.map((repo) => api("GET", `/api/v1/repos/${repo.id}/archives`)));
    // They were asked for again meanwhile.
    if (mine !== asked) return;
    const ready = answers.flatMap((answer) => (answer.ok ? answer.data.archives : [])).sort((a, b) => b.made - a.made);
    node.hidden = !ready.length;
    clear(body).append(...ready.map((one) => archiveRow(one, load)));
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

// One that is ready: what it is, for how long yet, to download or to delete now.
function archiveRow(one, changed) {
  const place = `/api/v1/repos/${one.repo}/archives/${one.id}`;
  const left = ticking(el("span", { text: relative(one.ends) }), one.ends);
  return el("li", {},
    el("div", { class: "way-text" },
      el("strong", { class: "break", text: one.name }),
      el("small", { class: "muted" }, `${bytes(one.size)} · `, one.by ? `${t("archive.by", { name: one.by })} · ` : "", t("archive.goes"), " ", left),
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
