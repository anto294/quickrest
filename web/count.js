"use strict";

// What a backup of the folders being chosen would take, folder by folder: the core counts it
// (a dry run: names and sizes, no file read). What is often left out (caches, downloaded
// packages, trash) is counted apart, so the page knows how much each of them is, and what is
// left with any of them chosen, without counting again.

// ---------------------------
//   Constants
// ---------------------------

// How long the folders stay as they are before they are counted by themselves.
const COUNT_AFTER_MS = 1200;
// One count runs at a time on the server: how long to wait for another one, and how often.
const COUNT_WAIT_MS = 1500;
const COUNT_WAITS = 45;
// How often a count that runs looks whether its page is still there.
const COUNT_WATCH_MS = 500;
// How many are named of the folders that the system makes up, and of those on other disks: a machine with
// btrfs may have ten subvolumes.
const MADE_UP_NAMED = 5;
const OTHERS_NAMED = 10;
// The fields that a count says what is wrong with.
const COUNTED = ["paths", "excludes", "iexcludes", "exclude_larger_than"];

// ---------------------------
//   What is asked, what is left
// ---------------------------

// The presets a draft leaves out whole: their keys.
function presetsOf(draft) {
  return EXCLUDE_PRESETS.filter(([, patterns]) => patterns.every((pattern) => draft.excludes.includes(pattern))).map(([key]) => key);
}

// What the core is asked to count for a draft. The patterns of the presets are counted apart,
// chosen or not: the answer then holds whichever of them are. Not with a pattern that takes
// back what others match (!): there, which comes first counts, and all go as they are.
function countRequest(draft) {
  const whole = draft.excludes.some((pattern) => pattern.startsWith("!"));
  const chosen = whole ? [] : presetsOf(draft);
  const apart = new Set(EXCLUDE_PRESETS.filter(([key]) => chosen.includes(key)).flatMap(([, patterns]) => patterns));
  const request = {
    id: draft.id,
    paths: draft.paths,
    excludes: draft.excludes.filter((pattern) => !apart.has(pattern)),
    iexcludes: draft.iexcludes,
    exclude_larger_than: draft.exclude_larger_than,
    exclude_caches: draft.exclude_caches,
    one_file_system: draft.one_file_system,
  };
  return whole ? request : { ...request, apart: Object.fromEntries(EXCLUDE_PRESETS) };
}

// The repositories of this machine among the folders of a plan: its own, which its backups leave out, and
// those of other plans, which they take once more unless one leaves them out (onleave).
function repositoriesTold(repos, onleave = null) {
  const own = repos.filter((repo) => repo.left_out).map((repo) => repo.path);
  const others = repos.filter((repo) => !repo.left_out);
  const names = [...new Set(others.map((repo) => planName(repo.plan)))].join(", ");
  return [
    own.length ? el("p", { class: "muted small", text: t("held.own", { paths: own.join(", ") }) }) : null,
    others.length ? banner("info", t("held.others", { names }), onleave ? button(t("held.leave_out"), () => onleave(others.map((repo) => repo.path)), "secondary small") : null) : null,
  ];
}

// Folders in words: the first ones by name, up to most; a machine with many containers has some for each.
function someFolders(paths, most) {
  const [named, more] = [paths.slice(0, most), paths.length - most];
  if (more > 0) named.push(t("plan.and_more", { count: more }));
  return named.join(", ");
}

// What the backups leave out: what is on other disks, when the plan stays on the one of its folders, and may
// be more than one thinks (a subvolume of btrfs is another too); and what is on none, by itself.
function leftOutTold(others, madeUp) {
  return [
    others.length ? banner("info", t("dry_run.other_disks", { paths: someFolders(others, OTHERS_NAMED) })) : null,
    madeUp.length ? el("p", { class: "muted small", text: t("dry_run.made_up", { paths: someFolders(madeUp, MADE_UP_NAMED) }) }) : null,
  ];
}

// What is left of a folder counted once the presets chosen are left out: { files, bytes }.
function countLeft(folder, chosen) {
  const left = { files: folder.files, bytes: folder.bytes };
  for (const part of folder.apart || []) {
    if (!part.names.some((name) => chosen.includes(name))) continue;
    left.files -= part.files;
    left.bytes -= part.bytes;
  }
  return left;
}

// The same of all the folders counted; one inside another is in the count of that one already.
function countTotal(data, chosen) {
  const total = { files: 0, bytes: 0 };
  for (const folder of data.folders) {
    if (folder.inside) continue;
    const left = countLeft(folder, chosen);
    total.files += left.files;
    total.bytes += left.bytes;
  }
  return total;
}

// ---------------------------
//   The count of a draft
// ---------------------------

// The count of a draft's folders, in node. auto: it starts by itself once the folders stay as
// they are for a moment (a new plan, whose folders were just chosen); else when asked for:
// opening a plan to change something else must not walk its folders. onchange runs when an
// answer comes, onproblems(answer) with one that says what is wrong with a field.
//
// onfollow(path, to) puts what a link leads to in the place of the link, as the person asked;
// onleave(paths) leaves these folders out.
//
// update() follows the draft; size(preset) is how much of the folders a preset matches, in
// bytes (null: not known); bytes() what a backup would take (0: not known), total() in words.
function folderCount(draft, auto, onchange, onproblems, onfollow, onleave) {
  const node = el("div", { class: "folder-count", "aria-live": "polite" });
  // The answer there is and what it was asked for ("": nothing to count, null: not looked at
  // yet); the count that runs, if one does.
  let answer = null;
  let asked = null;
  let going = null;
  let timer = 0;
  let watch = 0;
  // Stopped by hand: it does not start again by itself.
  let stopped = false;
  // The presets left out in what is shown.
  let drawn = "";

  // Whether there is something to count: only folders of this machine.
  const countable = () => draft.paths.length > 0 && !draft.from_storage && !dumpsDatabase(draft);
  const stop = () => {
    clearTimeout(timer);
    clearInterval(watch);
    timer = 0;
    if (going) going.abort();
    going = null;
  };
  const known = () => (answer && answer.ok ? answer.data : null);

  // The answer in lines: each folder when there are more, all of them, what to know of it.
  const result = (data) => {
    const chosen = presetsOf(draft);
    const words = (key, item) => t(key, { count: item.files, n: number(item.files), size: bytes(item.bytes) });
    const row = (label, value, cls = "") => el("div", { class: `count-row ${cls}`.trim() }, label, el("span", { text: value }));
    // A folder with nothing in it may be there for want of the disk, or of what a container was to be given.
    // One that is a link has a notice of its own.
    const linked = (data.links || []).map(({ path }) => path);
    const hollow = data.truncated ? [] : data.folders.filter((folder) => !folder.files && !folder.inside && !linked.includes(folder.path.replace(/\/+$/, ""))).map((folder) => folder.path);
    const each = (folder) => [words("dry_run.counted", countLeft(folder, chosen)), folder.inside ? t("dry_run.inside", { folder: folder.inside }) : null].filter(Boolean).join(", ");
    return [
      data.folders.length > 1 ? data.folders.map((folder) => row(el("span", { class: "mono", text: folder.path }), each(folder))) : null,
      row(el("strong", { text: t("dry_run.takes") }), words(data.truncated ? "dry_run.total_cut" : "dry_run.total", countTotal(data, chosen)), "total"),
      data.truncated ? banner("warning", t("dry_run.cut")) : null,
      data.missing.length ? banner("warning", t("dry_run.missing", { paths: data.missing.join(", ") })) : null,
      (data.silent || []).length ? banner("warning", t("dry_run.silent", { paths: data.silent.join(", ") })) : null,
      hollow.length ? banner("warning", t("dry_run.no_files", { paths: hollow.join(", ") })) : null,
      (data.links || []).map(({ path, to }) => banner("warning", t("dry_run.link", { path, to }), button(t("dry_run.follow"), () => onfollow(path, to), "secondary small"))),
      repositoriesTold(data.repositories || [], onleave),
      leftOutTold(data.other_disks || [], data.made_up || []),
      data.errors ? banner("warning", t("dry_run.unreadable", { count: data.errors, n: number(data.errors) })) : null,
      data.errors ? el("ul", { class: "mono small muted" }, data.unreadable.map((item) => el("li", { text: `${item.item}: ${item.error}` }))) : null,
    ].flat().filter(Boolean);
  };

  const draw = () => {
    // What is wrong with a field is said by the field.
    const byField = Boolean(answer && !answer.ok && (answer.data.problems || []).some((problem) => problem.field));
    node.hidden = !countable() || (auto && byField);
    if (going || timer) {
      clear(node).append(el("div", { class: "count-row" }, el("span", { class: "counting", text: t("dry_run.counting") }), button(t("action.stop"), () => {
        stop();
        stopped = true;
        draw();
      }, "link small")));
      return;
    }
    if (known()) {
      drawn = presetsOf(draft).join();
      clear(node).append(...result(known()));
      return;
    }
    // Not counted: how to, and why the last try gave nothing.
    clear(node).append(
      el("div", { class: "actions start" }, button(t("action.dry_run"), () => {
        stopped = false;
        return count();
      }, "secondary small", "search")),
      el("small", { class: "muted", text: t("dry_run.help") }),
      ...(answer && !answer.ok && !byField ? [el("p", { class: "error small", role: "alert", text: errorText(answer.data) })] : []));
  };

  const count = async () => {
    stop();
    const request = countRequest(draft);
    asked = JSON.stringify(request);
    drawn = "";
    answer = null;
    const mine = new AbortController();
    going = mine;
    // Another page: nobody waits for it any more, and the server stops walking the folders.
    watch = setInterval(() => node.isConnected || stop(), COUNT_WATCH_MS);
    draw();
    let got = null;
    for (let turn = 0; turn <= COUNT_WAITS; turn += 1) {
      if (turn) await new Promise((resolve) => setTimeout(resolve, COUNT_WAIT_MS));
      if (mine !== going) return null;
      got = await api("POST", "/api/v1/plans/dry-run", request, {}, mine.signal);
      // Something else was asked meanwhile, or nothing any more.
      if (mine !== going) return null;
      if (got.data.error !== "dry_run_busy") break;
    }
    stop();
    answer = got;
    draw();
    onproblems(got);
    onchange();
    return got;
  };

  // The draft as it is now: with the same folders and filters only what is left may change.
  const update = () => {
    const now = countable() ? JSON.stringify(countRequest(draft)) : "";
    if (now === asked) {
      if (known() && drawn !== presetsOf(draft).join()) draw();
      return;
    }
    stop();
    answer = null;
    asked = now;
    if (auto && !stopped && now) timer = setTimeout(count, COUNT_AFTER_MS);
    draw();
  };

  update();
  return {
    node,
    update,
    size: (preset) => {
      if (!known() || !countable()) return null;
      const parts = known().folders.filter((folder) => !folder.inside).flatMap((folder) => folder.apart || []);
      return parts.filter((part) => part.names.includes(preset)).reduce((n, part) => n + part.bytes, 0);
    },
    bytes: () => (known() && countable() ? countTotal(known(), presetsOf(draft)).bytes : 0),
    total: () => {
      if (!known() || !countable()) return "";
      const total = countTotal(known(), presetsOf(draft));
      return t(known().truncated ? "dry_run.total_cut" : "dry_run.total", { count: total.files, n: number(total.files), size: bytes(total.bytes) });
    },
  };
}
