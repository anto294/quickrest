"use strict";

// The places the backups of a plan go to, for its editor: the storages to choose one from, each
// with what one chooses by (whether it works, its free space, what it shares with the files),
// how far the files and their copies are from the 3-2-1 rule, and what to warn of: a backup
// that would be lost together with the files, or that may not fit.

// ---------------------------
//   What the files stand on
// ---------------------------

// How long the folders stay as they are before the service is asked about them.
const GROUND_AFTER_MS = 500;
// The hosts of a database that are this machine; none given is this machine too.
const THIS_MACHINE = ["", "localhost", "127.0.0.1", "::1"];
// What the files and a storage can share, and would take both away (ground.rs, Shared).
const SHARED = ["disk", "disks", "server", "storage"];

// What the files of a draft share with each storage, as the service tells it; onchange runs
// when an answer comes. update() follows the draft, and the last answer stays in sight until
// the next one comes. of(id) is what is told of a storage, { same, folders, unknown }: what it
// shares, with which folders, and of which nobody can tell. offsite() is whether all the files
// are off this machine.
function filesGround(draft, onchange) {
  let asked = "";
  let told = {};
  let timer = 0;
  // The folders of this machine, or the storage the files come from. On which disks a database
  // keeps its files nobody knows.
  const request = () => {
    if (dumpsDatabase(draft)) return null;
    if (draft.from_storage) return draft.source ? { source: draft.source } : null;
    return draft.paths.length ? { paths: draft.paths } : null;
  };
  const ask = async (text) => {
    const answer = await api("POST", "/api/v1/plans/same-disk", JSON.parse(text));
    // Something else was asked meanwhile, or nothing any more.
    if (text !== asked) return;
    told = answer.ok ? answer.data : {};
    onchange();
    // Nothing told (the service is looking for somebody else): asked again at the next change.
    if (!Object.keys(told.storages || {}).length) asked = "";
  };
  return {
    update: () => {
      const body = request();
      const now = body ? JSON.stringify(body) : "";
      if (now === asked) return;
      asked = now;
      clearTimeout(timer);
      if (now) timer = setTimeout(ask, GROUND_AFTER_MS, now);
      else told = {};
    },
    of: (id) => {
      const here = dumpsDatabase(draft) && THIS_MACHINE.includes(draft.database.host || "");
      // A database of this machine is apart from what is off it, whichever its disks.
      if (here && storageOf(id).offsite) return { same: "none", folders: [], unknown: [] };
      return { same: "unknown", folders: [], unknown: [], ...(told.storages || {})[id] };
    },
    offsite: () => Boolean(told.offsite),
  };
}

// ---------------------------
//   What to warn of
// ---------------------------

// The storages chosen in a draft, each once: its own, and those of its copies.
function chosenStorages(draft) {
  return [...new Set([draft.storage, ...draft.replicas.map((replica) => replica.storage)])].filter(storageOf);
}

// Whether folders, as the service names them, are all those of a draft (none: it has none).
function allFolders(draft, folders) {
  return new Set(draft.paths.map((path) => path.replace(/\/+$/, "") || "/")).size <= folders.length || !folders.length;
}

// What a storage shares with the files of a draft, in a few words; "" for nothing, and when
// nobody can tell.
function sharedText(draft, ground, id) {
  const { same, folders } = ground.of(id);
  if (!SHARED.includes(same)) return "";
  return t(`where.same_${same}`, { what: t(allFolders(draft, folders) ? "where.all_files" : "where.some_files") });
}

// What would be left of the files, folder by folder, by the storages chosen: a Map of the folders
// that share something with one of them, or of which nobody can tell, to "lost" when they share
// something with each, "apart" when a storage has nothing in common with them, else "unknown".
// The files of a storage or of a database have one name, "".
function fatesOf(draft, ground) {
  const told = chosenStorages(draft).map((id) => ground.of(id));
  const named = [...new Set(told.flatMap(({ folders, unknown }) => [...folders, ...unknown]))];
  const shares = ({ same, folders, unknown }, name) => {
    if (folders.includes(name)) return true;
    if (unknown.includes(name)) return null;
    // Not named: it shares nothing, where the storage names others.
    return folders.length || unknown.length ? false : same === "unknown" ? null : same !== "none";
  };
  return new Map((named.length ? named : [""]).map((name) => {
    const each = told.map((one) => shares(one, name));
    return [name, each.includes(false) ? "apart" : each.includes(null) ? "unknown" : "lost"];
  }));
}

// The files that would be lost together with every backup of them, as { same, folders }: what
// they share with the storage of the draft, and which they are. null when there are none.
function lostTogether(draft, ground) {
  const lost = [...fatesOf(draft, ground)].filter(([, fate]) => fate === "lost").map(([name]) => name);
  return lost.length && storageOf(draft.storage) ? { same: ground.of(draft.storage).same, folders: lost.filter(Boolean) } : null;
}

// What was counted of the files is more than what is free in a storage: in words, "" when it
// fits and when nobody can tell.
function tightText(size, id) {
  const room = ((STATE.board && STATE.board.space) || {})[id];
  if (!size || !room || size <= room.free) return "";
  return t("where.too_small", { size: bytes(size), free: bytes(room.free), storage: storageOf(id).name });
}

// ---------------------------
//   The 3-2-1 rule
// ---------------------------

// How a draft stands with the 3-2-1 rule: how many copies there are, the files being one;
// whether all the files have one on other disks than theirs; whether something is off this
// machine. null: nobody can tell.
function ruleOf(draft, ground) {
  const chosen = chosenStorages(draft);
  const fates = [...fatesOf(draft, ground).values()];
  return {
    copies: 1 + chosen.length,
    disks: !chosen.length || fates.includes("lost") ? false : fates.includes("unknown") ? null : true,
    off: ground.offsite() || chosen.some((id) => Boolean(storageOf(id).offsite)),
  };
}

// The rule in three marks, that fill as one chooses.
function ruleMarks(draft, ground) {
  const node = el("ul", { class: "rule", "aria-label": t("rule.title") });
  const mark = (met, text) => {
    const state = met === null ? "unsure" : met ? "met" : "missing";
    return el("li", { class: `rule-mark ${state}`, title: met === null ? t("rule.unsure_help") : null },
      el("span", { class: "visually-hidden", text: t(`rule.${state}`) }), el("span", { text }));
  };
  node.redraw = () => {
    const { copies, disks, off } = ruleOf(draft, ground);
    clear(node).append(
      mark(copies >= 3, copies >= 3 ? t("rule.copies") : t("rule.copies_of", { n: copies })),
      mark(disks, t("rule.disks")),
      mark(off, t("rule.off")));
  };
  node.redraw();
  return node;
}

// ---------------------------
//   The first folder
// ---------------------------

// On some storages the first folder of a path is none to make as one likes: it is a bucket, a container
// or a share, which is there already (first_folder of the storage says what). A plan's folder goes in one.

// The most of them offered under a path.
const TOPS_OFFERED = 8;

// What an editor knows of them, by the storage's ID: there, those that each storage has, once it answered
// (none when it does not show them); chosen, the one that somebody chose.
function topFolders() {
  return { there: new Map(), chosen: new Map() };
}

// Ask a storage for them, once.
async function readTops(storageId, { there }) {
  const answer = await api("GET", `/api/v1/storages/${storageId}/folders?path=`);
  there.set(storageId, answer.ok ? answer.data.folders : []);
}

// The one to propose a plan's folder in: that chosen, else that of the plan made last on the storage, else
// the only one there is. "" where any folder will do, and when it is for a person to say.
function firstFolder(storageId, tops) {
  if (!(storageOf(storageId) || {}).first_folder) return "";
  const places = (STATE.config.plans || []).flatMap((plan) => [plan, ...(plan.replicas || [])]);
  const used = places.filter((place) => place.storage === storageId && place.path.includes("/")).map((place) => place.path.split("/")[0]);
  const there = tops.there.get(storageId) || [];
  return tops.chosen.get(storageId) || used.pop() || (there.length === 1 ? there[0] : "");
}

// A path without the one it starts with on its storage.
function withoutFirst(storageId, path) {
  return (storageOf(storageId) || {}).first_folder && path.includes("/") ? path.slice(path.indexOf("/") + 1) : path;
}

// What the path of a place, a plan or a copy, lacks on such a storage: what: "bucket", "container" or
// "share"; first: the folder that is none of those there are, rest: those after it. null when it lacks nothing, or
// when a repository answers there.
function lacksFirst(place, tops) {
  const what = (storageOf(place.storage) || {}).first_folder;
  if (!what || repoAnswers(place)) return null;
  const [first = "", ...rest] = place.path.split("/").map((part) => part.trim()).filter(Boolean);
  const there = tops.there.get(place.storage) || [];
  return there.includes(first) || (rest.length && !there.length) ? null : { what, first, rest };
}

// What to say of that, in words.
function firstText({ what, first, rest }) {
  return t(rest.length ? `where.no_${what}` : `where.first_${what}`, { name: first });
}

// Give a place a path of the page's own, unless somebody wrote another one there.
function givePath(place, path) {
  if (place.path && place.path !== place.given) return;
  place.path = path;
  Object.defineProperty(place, "given", { value: path, writable: true, configurable: true, enumerable: false });
}

// The line under the path of a place that lacks its bucket, container or share, with those there are to
// put it in. propose(first) gives the place its path in one; written() shows it again. follow() proposes it
// anew, moved() does after a choice of the storage, and asks what it has; draw() follows what is written.
function firstFolderNote(place, ctx, propose, written) {
  const words = el("p", { class: "warning small", role: "status" });
  const choices = el("div", { class: "actions start" });
  const node = el("div", { class: "stack first-folder", hidden: true }, words, choices);
  const draw = () => {
    const lacks = lacksFirst(place, ctx.tops);
    node.hidden = !lacks;
    if (!lacks) return;
    words.textContent = firstText(lacks);
    clear(choices).append(...(ctx.tops.there.get(place.storage) || []).slice(0, TOPS_OFFERED).map((name) => button(name, () => {
      ctx.tops.chosen.set(place.storage, name);
      follow();
      // A path that somebody wrote is not proposed anew: what was written goes in the one chosen.
      if (place.path && place.path !== place.given) place.path = [name, ...(lacks.rest.length ? lacks.rest : [lacks.first])].join("/");
      written();
      draw();
    }, "secondary small", "folder")));
    choices.hidden = !choices.childElementCount;
  };
  const follow = () => {
    propose(firstFolder(place.storage, ctx.tops));
    written();
    draw();
  };
  const moved = async () => {
    follow();
    const chosen = place.storage;
    if (!(storageOf(chosen) || {}).first_folder || ctx.tops.there.has(chosen) || repoAnswers(place)) return;
    await readTops(chosen, ctx.tops);
    if (place.storage !== chosen) return;
    follow();
    ctx.changed();
  };
  return { node, draw, follow, moved };
}

// ---------------------------
//   Choosing a storage
// ---------------------------

// Up to so many storages all are in sight; with more they scroll, and can be searched.
const STORAGES_IN_SIGHT = 8;

// The storages to choose that of a draft from, a row each: what it is, whether it works, its
// free space, what it shares with the files. onpick runs after a choice; redraw() follows what
// is known of the files.
function storageChoice(draft, ground, onpick) {
  // Of this choice alone: the radio buttons of a page with one name are one group.
  const group = `s${Math.random().toString(36).slice(2, 9)}`;
  const label = el("span", { id: group, text: t("plan.storage") });
  const rows = STATE.config.storages.map((storage) => {
    const room = ((STATE.board && STATE.board.space) || {})[storage.id];
    const kind = el("small", { class: "muted" });
    const shared = el("span", { class: "badge warn", hidden: true });
    const works = Object.assign(testedChip(storage.tested), { id: `${group}-works-${storage.id}` });
    const facts = el("span", { class: "storage-facts", id: `${group}-facts-${storage.id}` },
      kind,
      diskState(storage),
      storage.append_only ? el("span", { class: "badge info", title: t("storage.append_only_badge_help"), text: t("storage.append_only_badge") }) : null,
      storage.inside ? el("span", { class: "badge bad", title: t("storage.folder_inside", { folder: storage.location }), text: t("where.inside") }) : null,
      shared);
    const input = el("input", { type: "radio", name: group, value: storage.id, checked: storage.id === draft.storage, "aria-label": storage.name, "aria-describedby": `${works.id} ${facts.id}`, onchange: () => {
      draft.storage = storage.id;
      onpick();
    } });
    const row = el("label", { class: "storage-option" }, input,
      el("span", { class: "storage-text" }, el("span", { class: "storage-title" }, el("strong", { text: storage.name }), works), facts, room ? roomBar(room, storage.name) : null));
    return Object.assign(row, { shared, storage, kind });
  });
  // What each is, with its logo: rclone's are known once the list of its providers is read, a
  // moment later the first time.
  const describe = () => {
    for (const row of rows) {
      const kind = kindOf(row.storage);
      row.kind.textContent = `${kind.name} · ${t(row.storage.offsite ? "where.off" : "where.here")}`;
      if (row.tile) row.tile.remove();
      row.tile = kindTile(kind, row.storage);
      row.firstChild.after(row.tile);
    }
  };
  describe();
  if (!STATE.providers) loadProviders().then(describe, () => {});
  const none = el("p", { class: "muted small", role: "status", text: t("where.search_none"), hidden: true });
  const list = el("div", { class: `storage-choice${rows.length > STORAGES_IN_SIGHT ? " many" : ""}`, role: "radiogroup", "aria-labelledby": group }, rows, none);
  const search = rows.length > STORAGES_IN_SIGHT ? textInput("", { type: "search", placeholder: t("where.search"), "aria-label": t("where.search"), spellcheck: "false", autocomplete: "off", oninput: () => {
    const words = search.value.trim().toLocaleLowerCase(I18N.locale);
    for (const row of rows) row.hidden = !`${row.storage.name} ${kindOf(row.storage).name}`.toLocaleLowerCase(I18N.locale).includes(words);
    none.hidden = rows.some((row) => !row.hidden);
  } }) : null;
  const node = named("storage", el("div", { class: "field wide" }, label, search, list, el("small", { class: "field-error", role: "alert" })));
  node.redraw = () => {
    for (const row of rows) {
      const text = sharedText(draft, ground, row.storage.id);
      row.shared.textContent = text;
      row.shared.hidden = !text;
      row.shared.title = ground.of(row.storage.id).folders.join("\n");
    }
  };
  // Of many, the one chosen is in sight when they first show: the part may open later.
  if (search) {
    const shows = new ResizeObserver(() => {
      if (!list.clientHeight) return;
      shows.disconnect();
      const chosen = rows.find((row) => row.storage.id === draft.storage);
      if (chosen) list.scrollTop = chosen.offsetTop - list.offsetTop;
    });
    shows.observe(list);
  }
  node.redraw();
  return node;
}

// The free space of a storage: the figures, and a bar of what is used.
function roomBar(room, name) {
  const { bar, tone } = usedBar(room.total, room.free, name);
  return el("span", { class: "storage-room" }, bar, el("small", { class: tone === "ok" ? "muted" : tone === "warn" ? "warning" : "bad", text: t("system.disk_free", { free: bytes(room.free), total: bytes(room.total) }) }));
}

// ---------------------------
//   How far behind the copies are
// ---------------------------

// The limits offered, in days, each with its words: a week is one and a day, a month is one and some days,
// for a disk that comes on the first Sunday of each month never to be late.
const COPY_LIMITS = [[8, "week"], [16, "two_weeks"], [35, "month"], [95, "three_months"], [0, "never"]];

// After how long a copy is behind, in words.
function copyDaysText(days) {
  const known = COPY_LIMITS.find(([limit]) => limit === days);
  return known ? t(`plan.copy_days_${known[1]}`) : t("plan.copy_days_after", { count: days });
}

// The choice of it for a draft, with a number of days that somebody else wrote among the others.
function copyDaysField(draft) {
  const limits = COPY_LIMITS.map(([limit]) => limit);
  const all = limits.includes(draft.copy_days) ? limits : [draft.copy_days, ...limits];
  const choice = select(all.map((limit) => [limit, copyDaysText(limit)]), draft.copy_days, { onchange: (e) => (draft.copy_days = Number(e.target.value)) });
  return named("copy_days", field(t("plan.copy_days"), choice, t("plan.copy_days_help")));
}

// What the status says of a copy by its repository: { has, lacks, behind }.
function copyNow(repo) {
  return (statusPlan(repo.plan).copies || []).find((copy) => copy.repo === repo.id) || {};
}

// The copies of a plan that are behind: [repository, what is known of it].
function copiesBehind(plan) {
  return STATE.config.repos.filter((repo) => repo.plan === plan && repo.id !== plan).map((repo) => [repo, copyNow(repo)]).filter(([, copy]) => copy.behind);
}

// The name of the storage that a copy is on.
function copyName(repo) {
  return (storageOf(repo.storage) || {}).name || repo.storage;
}

// Up to when a copy has the backups, in a few words.
function copyReach(copy) {
  if (!copy.has) return t("copy.nothing");
  return t(copy.lacks ? "copy.up_to" : "copy.up_to_date", { time: when(copy.has) });
}

// A copy that is behind, in words, and what to do when its disk is away.
function copyBehindText(repo, copy) {
  const storage = storageOf(repo.storage) || {};
  const disk = ((STATE.status || {}).disks || {})[storage.id];
  const known = copy.has ? t("copy.behind", { name: copyName(repo), time: when(copy.has) }) : t("copy.behind_none", { name: copyName(repo), time: when(copy.lacks) });
  return disk && !disk.present ? `${known} ${t(storage.on_plug ? "copy.plug_in_starts" : "copy.plug_in")}` : known;
}
