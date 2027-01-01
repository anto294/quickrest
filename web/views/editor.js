"use strict";

// The plan editor: the parts of a plan in a list, each with what it is now, and one of them
// open beside it (parts.js). The list is the plan's summary too: a new plan can be saved as
// soon as it says what to back up and where, the rest starts from good defaults. Where there
// is no room for both, on a phone, it is the list or a part. A new plan is a page, a saved one
// opens in the side panel. The core checks every value again: the problems it finds are shown
// next to their fields.

// ---------------------------
//   Defaults
// ---------------------------

// A new plan's document; on the storage given, when there is one, else on the first.
function newPlanDocument(on = "") {
  const storage = storageOf(on) || STATE.config.storages[0];
  return {
    name: "",
    storage: storage ? storage.id : "",
    path: "",
    own_key: false,
    compression: "auto",
    pack_size: 0,
    paths: [],
    containers: [],
    containers_meanwhile: "run",
    containers_minutes: 60,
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
    copy_days: 35,
    exclude_larger_than: "",
    tags: [],
    schedule: "0 3 * * *",
    run_missed: true,
    low_priority: false,
    log_requests: false,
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

// The templates a new plan can start from: [key, icon, what each brings to it]. Of its paths,
// only those that BACKUP_ROOTS allows.
const PLAN_TEMPLATES = [
  ["home", "folder", { paths: ["/home"], excludes: ["**/.cache", "**/node_modules", "**/.local/share/Trash", "**/*.tmp"], schedule: "0 2 * * *", retention: RETENTION_PRESETS[1][1] }],
  ["settings", "settings", { paths: ["/etc", "/root"], excludes: [], schedule: "30 2 * * *", retention: RETENTION_PRESETS[2][1] }],
  ["services", "server", { paths: ["/srv", "/opt"], excludes: ["**/cache", "**/*.tmp"], schedule: "0 3 * * *", retention: RETENTION_PRESETS[1][1] }],
  ["docker", "storage", { paths: ["/var/lib/docker/volumes"], excludes: [], schedule: "0 3 * * *", retention: RETENTION_PRESETS[1][1] }],
];

// The templates that make sense on this machine: not one of a folder that may be backed up and is not there, as the
// volumes of Docker where there is no Docker.
function planTemplates() {
  const { absent } = STATE.config.roots;
  return PLAN_TEMPLATES.filter((template) => foldersOf(template).some((path) => !absent.includes(path)) || !foldersOf(template).length);
}

// The folders that may be backed up and are there; all of them where none is.
function rootsHere() {
  const { backup, absent } = STATE.config.roots;
  const here = backup.filter((root) => !absent.includes(root));
  return here.length ? here : backup;
}

// Whether BACKUP_ROOTS lets a plan back up path: it is a root or inside one.
function allowedPath(path) {
  return STATE.config.roots.backup.some((root) => path === root || path.startsWith(root.endsWith("/") ? root : `${root}/`));
}

// The folders of a template, as this machine has them. A container has the ones that it was given, under
// another path: "/home" at "/source/home".
function foldersOf([, , values]) {
  const { usual } = STATE.config.roots;
  return usual ? values.paths.map((path) => usual[path]).filter(Boolean) : values.paths;
}

// What is often left out, one chip each: [key, patterns]. A chip is on when the plan leaves
// out every pattern of it; restic matches a pattern at any depth.
const EXCLUDE_PRESETS = [
  ["caches", ["**/.cache", "**/__pycache__", "**/.thumbnails"]],
  ["packages", ["**/node_modules", "**/.venv", "**/.npm", "**/.cargo/registry", "**/.gradle/caches", "**/.m2/repository"]],
  ["trash", ["**/.local/share/Trash", "**/.Trash-*", "**/.Trashes", "**/$RECYCLE.BIN", "**/#recycle", "**/.recycle"]],
  ["temporary", ["**/*.tmp", "**/*.temp", "**/*.swp", "**/*~"]],
  ["desktop", ["**/.DS_Store", "**/Thumbs.db", "**/desktop.ini"]],
  ["snapshots", ["**/.snapshots", "**/.zfs", "**/.snapshot", "**/#snapshot", "**/timeshift/snapshots", "**/timeshift-btrfs/snapshots"]],
];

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

// A new plan's document with the choices of another plan. What is of that one alone stays with
// it: its snapshots and its keys (a key of its own is a new one here), the address that its
// monitoring watches, the password of its database, which the page never reads. Its folders are
// beside the other's, by the new name: like (not sent) is the plan, within the folder over them.
function duplicateDocument(plan, name = nextName(plan.name)) {
  const own = ["id", "rev", "problems", "healthcheck_set", "db_password_set", "repositories"];
  const draft = Object.fromEntries(Object.entries(structuredClone(plan)).filter(([name]) => !own.includes(name)));
  draft.name = name;
  draft.enabled = true;
  draft.replicas = plan.replicas.map(({ storage, path, own_key }) => ({ storage, path, own_key }));
  for (const place of [draft, ...draft.replicas]) {
    const within = place.path.replace(/[^/]*$/, "");
    Object.defineProperty(place, "beside", { value: { storage: place.storage, within }, enumerable: false });
    place.path = "";
    givePath(place, folderByName(place, draft.name));
    if (place.own_key) place.password = randomKey();
  }
  Object.defineProperty(draft, "like", { value: plan, enumerable: false });
  return draft;
}

// The longest name of a plan.
const PLAN_NAME_MAX = 80;

// A document as a draft: with what the page remembers while it is written and does not send
// (not enumerable). from_storage: the files come from a storage, even with none to choose yet;
// named: somebody wrote the name; proposed: the schedule and the retention nobody chose yet;
// brought: the patterns each template added.
function draftOf(plan, named = true) {
  const kept = { from_storage: Boolean(plan.source), named, proposed: { schedule: plan.schedule, retention: { ...plan.retention } }, brought: {} };
  for (const [name, value] of Object.entries(kept)) Object.defineProperty(plan, name, { value, writable: true, enumerable: false });
  return plan;
}

// The last folder of a path, to make a name of it; "" for the root.
function lastFolder(path) {
  return path.split("/").filter(Boolean).pop() || "";
}

// A name for what a draft backs up, until somebody writes one: that of its template, of its
// folders, of its containers, of its storage or of its database. When a plan has it already, a number follows.
function proposedName(draft) {
  const capital = (text) => text.charAt(0).toLocaleUpperCase(I18N.locale) + text.slice(1);
  let name = "";
  if (dumpsDatabase(draft)) {
    name = capital(draft.database.name || draft.database.container || DB_KINDS[draft.database.kind] || "");
  } else if (draft.containers.length && !draft.from_storage) {
    name = capital(containerNames({ containers: draft.containers.slice(0, 1) }));
    if (draft.containers.length > 1) name = t("plan.name_and_more", { name, count: draft.containers.length - 1 });
  } else if (draft.from_storage) {
    name = capital(lastFolder(draft.source_path || "") || (storageOf(draft.source) || {}).name || "");
  } else if (draft.paths.length) {
    const template = PLAN_TEMPLATES.find((one) => templateOn(draft, one) && draft.paths.every((path) => foldersOf(one).includes(path)));
    // All of the machine, that a container was given at /source.
    const whole = (path) => !lastFolder(path) || (STATE.config.roots.usual && path === "/source");
    const [first, second] = draft.paths.map((path) => (whole(path) ? t("plan.name_everything") : lastFolder(path)));
    if (template) name = t(`template.${template[0]}`);
    else if (draft.paths.length > 2) name = t("plan.name_and_more", { name: capital(first), count: draft.paths.length - 1 });
    else name = second ? t("plan.name_and", { name: capital(first), other: second }) : capital(first);
  }
  name = name.slice(0, PLAN_NAME_MAX - 4).trim();
  return name && nameTaken(name) ? nextName(name) : name;
}

// Whether a plan has this name.
function nameTaken(name) {
  return STATE.config.plans.some((plan) => plan.name.toLowerCase() === name.toLowerCase());
}

// The first free name after this one: "Documents 2" after "Documents", then "Documents 3".
function nextName(name) {
  const [, base, last] = name.match(/^(.*\S) (\d{1,2})$/) || [null, name, "1"];
  const start = base.slice(0, PLAN_NAME_MAX - 4).trim();
  let n = Number(last) + 1;
  while (nameTaken(`${start} ${n}`)) n += 1;
  return `${start} ${n}`;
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

// The folder of a plan's repository, or of a copy of it, by the plan's name: beside that of the plan
// it is a duplicate of, as long as it is on the same storage; else in first, the bucket or the share that
// firstFolder proposes, if any.
function folderByName(place, name, first = "") {
  const { storage, within } = place.beside || {};
  const own = pathOfName(name);
  return own && `${storage === place.storage ? within : first && `${first}/`}${own}`;
}

// ---------------------------
//   Saving
// ---------------------------

// The document sent for a draft: a secret not typed nor removed keeps the saved one.
function planDocument(draft) {
  const documentToSend = { ...draft, retention: { ...draft.retention } };
  delete documentToSend.problems;
  delete documentToSend.repositories;
  delete documentToSend.healthcheck_set;
  if ((documentToSend.healthcheck_url ?? null) === null) delete documentToSend.healthcheck_url;
  delete documentToSend.db_password_set;
  if ((documentToSend.db_password ?? null) === null) delete documentToSend.db_password;
  if (documentToSend.database) documentToSend.database = { ...documentToSend.database };
  return documentToSend;
}

// Ask the password (and code) for a change that may remove snapshots the plan kept: the
// headers, or null when it is given up. wrong: why the last try was refused.
function askRetentionPassword(wrong) {
  return new Promise((resolve) => {
    let headers = null;
    const box = reauthBox();
    const save = button(t("action.save"), () => {
      headers = box.headers();
      closeDialog();
    }, "danger", "key");
    box.addEventListener("keydown", (event) => {
      if (event.key !== "Enter") return;
      event.preventDefault();
      save.click();
    });
    openDialog(t("plan.fewer_title"), el("div", { class: "stack" },
      banner("warning", t("plan.reauth_retention")),
      box,
      wrong ? el("p", { class: "error", role: "alert", text: wrong }) : null,
      el("div", { class: "actions" }, button(t("action.cancel"), closeDialog, "secondary"), save)), () => resolve(headers));
    box.first().focus();
  });
}

// What to say of the first repository of a plan just saved that could not be created in a
// REST server, when its address has too many folders; tested is the server's answer.
function tooDeep(plan, tested) {
  return [plan, ...(plan.replicas || [])]
    .filter((place) => NOT_MADE.includes((tested[place.id] || {}).code))
    .map((place) => restDepthText(place.storage, place.path))
    .find(Boolean) || "";
}

// Save a draft (id: of the plan it changes, null for a new one): the core's answer, its problems
// next to their fields in root and the rest given to say. A change that may remove more
// snapshots asks for the password, then is sent again.
async function savePlan(draft, id, root, say) {
  const send = (headers = {}) => api(id ? "PUT" : "POST", id ? `/api/v1/plans/${id}` : "/api/v1/plans", planDocument(draft), headers);
  let answer = await send();
  while (!answer.ok && ["reauth_required", "reauth_wrong", "reauth_sso"].includes(answer.data.error)) {
    const headers = await askRetentionPassword(answer.data.error === "reauth_wrong" ? errorText(answer.data) : "");
    if (!headers) break;
    answer = await send(headers);
  }
  if (!answer.ok) {
    const said = el("p");
    showProblems(root, answer.data, said);
    say(said.textContent);
    // What it is now, for when it is opened again.
    if (answer.data.error === "changed_elsewhere") await loadConfig();
    return answer;
  }
  const failed = Object.values(answer.data.tested || {}).filter((r) => r.state !== "ok");
  if (failed.length) toast(t("plan.saved_untested", { error: [testError(failed[0]), tooDeep(answer.data.plan, answer.data.tested)].filter(Boolean).join(" ") }), "warning");
  else if ((answer.data.missing || []).length) toast(`${t("plan.saved", { name: answer.data.plan.name })} ${t("dry_run.missing", { paths: answer.data.missing.join(", ") })}`, "warning");
  else if ((answer.data.links || []).length) toast(`${t("plan.saved", { name: answer.data.plan.name })} ${t("dry_run.link", answer.data.links[0])}`, "warning");
  else toast(t("plan.saved", { name: answer.data.plan.name }), "ok");
  return answer;
}

// ---------------------------
//   The editor
// ---------------------------

// The parts of a draft that are not as they are in the plan saved: their keys, "" for the name.
function changedParts(draft, was) {
  const same = (name) => JSON.stringify(draft[name] ?? null) === JSON.stringify(was[name] ?? null);
  return new Set(Object.keys(draft).filter((name) => !same(name)).map(partOf));
}

// The editor of a draft. was: the plan as it is saved, null for a new one. section: the part to
// open; a phone shows it at once, or the list when a saved plan is opened as a whole. notice:
// what to say over all of it. done(plan, run) follows a save that went well, run when a backup is asked
// for with it; leave() is Cancel.
function planEditor(draft, was, { section = "", notice = null, done, leave = null }) {
  const isNew = !was;
  const parts = planParts();
  const nodes = {};
  const rows = {};
  // Basic mode may leave out the part asked for: then the list says where it is.
  const asked = parts.some(([key]) => key === section);
  let open = asked ? section : parts[0][0];
  // Once a save was tried, a part that misses something is marked, not only empty.
  let tried = false;
  // Once it went well, nothing is left to lose: what comes later (a count, an answer) does not
  // mark the plan as changed again, or leaving would ask what to do of the changes.
  let saved = false;
  let due = 0;
  const start = JSON.stringify(draft);

  // An error is said where one looks: under the list and at the foot of the part, one of the two
  // being out of sight on a phone.
  const errors = [0, 1].map(() => el("p", { class: "error", role: "alert" }));
  const say = (text) => errors.forEach((box) => (box.textContent = text));

  // Drawn again for what comes a moment later: not once the editor is closed, when the panel
  // may be another plan's.
  const answered = () => node.isConnected && redraw();

  const ctx = {
    isNew,
    // A plan that starts here: neither saved nor imported.
    fresh: isNew && !draft.imported,
    // The draft was changed where the editor does not hear it: in a dialog.
    changed: () => {
      cancelAnimationFrame(due);
      due = requestAnimationFrame(answered);
    },
    // Parts to make again from the draft, which another part changed.
    remake: (...keys) => keys.forEach(make),
    // When the snapshots of a saved plan were made (a promise), for what a retention does to them.
    times: isNew ? null : snapshotTimes(draft.id),
    // What the storages with buckets or shares have at their top, once they answered (places.js).
    tops: topFolders(),
    // Whether the backups are to come to the storage whole: those of a plan that starts, or
    // that goes to another one.
    arrives: () => (isNew ? !draft.imported : draft.storage !== was.storage),
  };
  let times = null;
  if (ctx.times) ctx.times.then((read) => (times = read));
  ctx.count = folderCount(draft, ctx.fresh, () => {
    nodes.what.counted();
    answered();
  }, (answer) => nodes.what.refused(answer), (path, to) => nodes.what.follow(path, to), (paths) => nodes.what.leaveOut(paths));
  ctx.ground = filesGround(draft, answered);

  // The name, over all the parts: until somebody writes one, it follows what is backed up; and
  // the folders in the storages follow it, until they are written too.
  const setName = (name) => {
    draft.name = name;
    if (ctx.fresh) nodes.where.placed();
  };
  const nameInput = textInput(draft.name, { required: true, maxlength: PLAN_NAME_MAX, autocomplete: "off", oninput: () => {
    draft.named = Boolean(nameInput.value.trim());
    setName(nameInput.value);
  } });
  // Emptied to write another one, it stays empty until one leaves it.
  nameInput.addEventListener("blur", ctx.changed);
  const nameField = named("name", field(t("plan.name"), nameInput, t(ctx.fresh ? "plan.name_proposed" : "plan.name_help")));

  // The list: a row for each part, with what it is now.
  const list = el("ul", { class: "outline-rows" });
  for (const [key, label] of parts) {
    const text = el("strong", { class: "outline-now" });
    const warn = el("small", { class: "warning" });
    const note = el("small", { class: "muted" });
    const changed = isNew ? null : el("span", { class: "badge info", text: t("plan.part_changed"), hidden: true });
    rows[key] = el("button", { type: "button", class: "outline-row", onclick: () => show(key) },
      el("span", { class: "outline-mark", "aria-hidden": "true" }),
      el("span", { class: "outline-text" }, el("span", { class: "outline-name" }, t(label), changed), text, warn, note),
      icon("chevron"));
    Object.assign(rows[key], { text, warn, note, changed });
    list.append(el("li", {}, rows[key]));
  }
  const drawRows = () => {
    const changed = isNew ? new Set() : changedParts(draft, was);
    for (const [key, , , now] of parts) {
      const row = rows[key];
      const { text, note, warn = "" } = now(draft, ctx);
      // The folder in the storage comes with the name, and that with what to back up.
      const missing = partProblems(key, draft).some((problem) => problem.field !== "path" || Boolean(draft.name));
      row.text.textContent = text;
      row.note.textContent = note;
      row.note.hidden = !note;
      row.warn.textContent = warn;
      row.warn.hidden = !warn;
      row.classList.toggle("warned", Boolean(warn) && !missing);
      row.classList.toggle("todo", missing);
      row.classList.toggle("missing", missing && tried);
      if (row.changed) row.changed.hidden = !changed.has(key);
      if (key === open) row.setAttribute("aria-current", "true");
      else row.removeAttribute("aria-current");
    }
  };

  // Everything that follows the draft: the name proposed, the count, the list, and whether
  // there is something to lose.
  const redraw = () => {
    if (saved) return;
    if (ctx.fresh && !draft.named && document.activeElement !== nameInput) {
      const name = proposedName(draft);
      if (name !== draft.name) {
        setName(name);
        nameInput.value = name;
      }
    }
    ctx.count.update();
    ctx.ground.update();
    nodes.where.redraw();
    nodes.retention.redraw();
    drawRows();
    const count = isNew ? 0 : planChanges(was, draft, times).length;
    changes.hidden = !count;
    changes.textContent = t("changes.see", { count, n: number(count) });
    const holder = isNew ? node : document.getElementById("panel");
    if (JSON.stringify(draft) === start) delete holder.dataset.dirty;
    else holder.dataset.dirty = "1";
  };

  // The part that is open.
  const title = el("h2");
  const body = el("div", { class: "part-body" });
  const make = (key) => {
    const made = parts.find(([k]) => k === key)[2](draft, ctx);
    made.hidden = key !== open;
    if (nodes[key]) nodes[key].replaceWith(made);
    else body.append(made);
    nodes[key] = made;
  };

  // What a part misses, said next to its fields; whether it misses nothing.
  const complete = (key) => {
    const problems = partProblems(key, draft);
    showProblems(nodes[key], { problems }, null);
    say(problems.length ? t("error.step_incomplete") : "");
    return !problems.length;
  };
  const following = () => parts[parts.findIndex(([key]) => key === open) + 1];
  const toList = () => {
    grid.dataset.at = "list";
    rows[open].focus({ preventScroll: true });
    backToTop(node);
  };
  const back = button(t("plan.outline"), toList, "secondary to-list", "arrow_left");
  const next = isNew ? button("", () => complete(open) && show(following()[0]), "secondary", "arrow_right") : null;
  // Open a part, the keyboard on it.
  const show = (key) => {
    open = key;
    say("");
    grid.dataset.at = "part";
    drawPart();
    drawRows();
    partCard.focus({ preventScroll: true });
    backToTop(partCard);
  };
  const drawPart = () => {
    for (const [key, label] of parts) {
      nodes[key].hidden = key !== open;
      if (key !== open) continue;
      title.textContent = t(label);
      partCard.setAttribute("aria-label", t(label));
    }
    if (!next) return;
    next.hidden = !following();
    if (following()) next.lastChild.textContent = t("plan.next_part", { part: t(following()[1]) });
    // After the last part, the plan as a whole is where to go.
    back.classList.toggle("secondary", !next.hidden);
    partCard.classList.toggle("last", next.hidden);
  };

  // Save: once everything needed is there. reviewed: the changes were just shown. The answer,
  // or null when nothing was sent.
  const save = async (reviewed) => {
    tried = true;
    say("");
    redraw();
    const lacking = parts.find(([key]) => partProblems(key, draft).length);
    if (lacking) {
      show(lacking[0]);
      complete(lacking[0]);
      return null;
    }
    if (!draft.name.trim()) {
      toList();
      showProblems(outline, { problems: [{ field: "name", code: "required" }] }, null);
      say(t("error.step_incomplete"));
      return null;
    }
    // What takes something away is shown first; for fewer snapshots the password is asked.
    const said = was && !reviewed ? planChanges(was, draft, times) : [];
    if (said.some((change) => change.warn && !change.asked) && !(await reviewChanges(was.name, said))) return null;
    const answer = await savePlan(draft, was ? was.id : null, node, say);
    if (!answer.ok) {
      // The part with the first problem, the core's words kept: opening a part clears them.
      const words = errors[0].textContent;
      const first = (answer.data.problems || [])[0];
      const at = first ? partOf(first.field) : null;
      if (at === "") toList();
      else if (at && nodes[at]) show(at);
      say(words);
    }
    return answer;
  };
  // One save at a time, whichever button asked for it.
  const savers = [];
  const finish = async (run, reviewed = false) => {
    for (const other of savers) other.disabled = true;
    const answer = await save(reviewed);
    for (const other of savers) other.disabled = false;
    if (answer && answer.ok) {
      saved = true;
      await done(answer.data.plan, run);
    }
    return answer;
  };
  const saver = (label, run, cls, iconName) => {
    const made = button(label, () => finish(run), cls, iconName);
    savers.push(made);
    return made;
  };
  // How many changes there are to save, and what they are.
  const changes = button("", async () => {
    if (await reviewChanges(was.name, planChanges(was, draft, times))) await finish(false, true);
  }, "link small changes-link");
  const buttons = isNew
    ? [saver(t("action.save"), false, "secondary", ""), saver(t("action.save_and_run"), true, "", "play")]
    : [button(t("action.cancel"), leave, "secondary"), saver(t("action.save"), false, "", "check")];
  // On a phone a saved plan can be saved from the part one came to change.
  const saveHere = isNew ? null : saver(t("action.save"), false, "save-here", "check");

  const outline = el("section", { class: "card plan-outline", "aria-label": t("plan.outline") },
    nameField,
    list,
    ctx.fresh ? el("p", { class: "muted small", text: t("plan.outline_help") }) : null,
    advancedMode() ? null : el("p", { class: "muted small", text: t("mode.more_in_advanced") }),
    changes,
    errors[0],
    el("div", { class: "actions editor-foot" }, ...buttons));
  const partCard = el("section", { class: "card plan-part", tabindex: "-1" },
    title,
    body,
    errors[1],
    el("div", { class: "actions editor-foot" }, back, next, saveHere));
  const grid = el("div", { class: "editor-grid", "data-at": isNew || asked ? "part" : "list" }, outline, partCard);
  // A plan half written is not lost by the page drawing itself again when an operation starts
  // or ends (data-editing: ui.js, busy()).
  const node = el("div", { class: `plan-editor${isNew ? "" : " saved"}`, "data-editing": isNew ? "" : null }, notice, grid);
  for (const [key] of parts) make(key);
  drawPart();
  redraw();
  for (const kind of ["input", "change", "click"]) node.addEventListener(kind, ctx.changed);
  return node;
}

// ---------------------------
//   New plan
// ---------------------------

// A new plan with the choices of another one, to change what differs.
function duplicatePlan(plan) {
  STATE.planLike = plan.id;
  go("plans/new");
}

// What a duplicate starts from, and what it does not take from its plan.
function duplicateNotice(plan) {
  return banner("info", [
    t("duplicate.notice", { name: plan.name }),
    plan.own_key || plan.replicas.some((replica) => replica.own_key) ? t("duplicate.new_key") : null,
    plan.healthcheck_set ? t("duplicate.no_healthcheck") : null,
    plan.db_password_set ? t("duplicate.no_db_password") : null,
  ].filter(Boolean).join(" "));
}

// A new plan for the dump of a container's database, with the storage, the schedule and the
// retention of the plan that was made for the container.
function dumpPlan(plan, one) {
  STATE.planDump = one;
  duplicatePlan(plan);
}

// Its document: like a duplicate, of nothing that is about files. The name comes from the container.
function dumpDocument(plan, one) {
  const { paths, containers, containers_meanwhile, containers_minutes, excludes, iexcludes, exclude_larger_than, fs_snapshot, hooks } = newPlanDocument();
  const its = { paths, containers, containers_meanwhile, containers_minutes, excludes, iexcludes, exclude_larger_than, fs_snapshot, hooks, database: databaseOf(one) };
  return Object.assign(duplicateDocument(plan, proposedName(its)), its);
}

// The page of a new plan: from nothing, from another plan, or from what the import page found.
async function planEditorPage(view) {
  setHeader(t("plan.new_title"), ["plans", t("nav.plans")]);
  // What the import page found, the plan to make another one like, or the storage a new plan
  // was asked for on, is used once: going back to a new plan starts empty.
  const { imported, planStorage, planDump } = STATE;
  const like = planOf(STATE.planLike);
  Object.assign(STATE, { imported: null, planStorage: "", planLike: "", planDump: null });
  const draft = imported ? draftOf(importedDocument(imported))
    : like && planDump ? draftOf(dumpDocument(like, planDump), false)
      : like ? draftOf(duplicateDocument(like)) : draftOf(newPlanDocument(planStorage), false);
  // Leaving it half written is asked about first.
  const page = guardForm(planEditor(draft, null, {
    notice: imported ? banner("info", t("import.editing", { count: imported.snapshots, n: number(imported.snapshots) }))
      : like && planDump ? banner("info", t("containers.dump_notice", { name: like.name, container: planDump.name }))
        : like ? duplicateNotice(like) : null,
    done: async (plan, run) => {
      formSaved(page);
      await refresh();
      if (run) await queue(`/api/v1/plans/${plan.id}/run`);
      go(`plans/${plan.id}`);
    },
  }));
  view.append(page);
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
//   Side panel (existing plan)
// ---------------------------

// Change a plan in the side panel, open on the part asked for.
function editPlanPanel(shown, section = "") {
  // As it is now: the page that offers this may have been drawn before it changed.
  const plan = planOf(shown.id) || shown;
  const editor = planEditor(draftOf(JSON.parse(JSON.stringify(plan))), plan, {
    section,
    done: async () => {
      closePanel();
      await refresh();
    },
    leave: leavePanel,
  });
  openPanel(t("plan.edit_title", { name: plan.name }), editor, null, true);
}
