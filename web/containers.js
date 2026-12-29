"use strict";

// The containers of this machine, Docker's and Podman's, in the plan editor and on a plan's page.
//
// They are chosen by name; what goes into the plan are the folders and volumes they keep their
// data in, which stay written there: what is backed up is what one reads. The plan remembers the
// containers too (containers: "docker:cloud-app-1", or "docker:cloud/*" for a whole project), and
// the service looks at each backup whether they keep something that no plan backs up. A database
// that runs in one is backed up by its dump, which takes a plan of its own.

// ---------------------------
//   What the service tells
// ---------------------------

// The names of the two programs that run containers.
const RUNTIME_NAMES = { docker: "Docker", podman: "Podman" };

// Ask the service for the containers there are now; kept in STATE.containers when it tells them.
async function loadContainers() {
  const answer = await api("GET", "/api/v1/containers");
  if (answer.ok) STATE.containers = answer.data;
  return answer;
}

// The containers last told, none before.
function knownContainers() {
  return (STATE.containers && STATE.containers.containers) || [];
}

// A container as a plan names it, and all those of its project ("" when it is of none).
function containerName(one) {
  return `${one.runtime}:${one.name}`;
}
function projectName(one) {
  return one.project ? `${one.runtime}:${one.project}/*` : "";
}

// What a plan was made for, in words: "Containers cloud", "Container wiki".
function containersText(plan, short = false) {
  const { containers } = plan;
  return t("containers.what", { names: containerNames(plan, short), count: containers.length > 1 || containers[0].endsWith("/*") ? 2 : 1 });
}

// What a plan names, for a person: "cloud, wiki-1". short leaves some of many out.
function containerNames(plan, short = false) {
  const names = (plan.containers || []).map((name) => name.replace(/^\w+:/, "").replace(/\/\*$/, ""));
  return short && names.length > 3 ? `${names.slice(0, 2).join(", ")} ${t("plan.and_more", { count: names.length - 2 })}` : names.join(", ");
}

// ---------------------------
//   Choosing in a draft
// ---------------------------

// Whether a draft was made for a container, by its name or with its project.
function containerChosen(draft, one) {
  return draft.containers.includes(containerName(one)) || draft.containers.includes(projectName(one));
}

// Whether a draft leaves out a path, or a folder it is in, by name.
function leftOutByName(draft, path) {
  return draft.excludes.some((pattern) => exactPath(pattern) && isUnder(path, exactPath(pattern)));
}

// Where the folders of a draft really are, as the service tells it of those of the plans saved: a
// path with a link in it leads elsewhere, and one that is a link is backed up as such.
function realPaths(draft) {
  const leads = (STATE.containers && STATE.containers.leads) || {};
  return draft.paths.map((path) => leads[path] ?? path).filter(Boolean);
}

// Whether a folder of a container is in one of a draft, where a backup gets to it: one that stays on
// the same disk does so only from where the disk of the folder begins.
function holdsFolder(draft, { path, filesystem = "/" }) {
  return realPaths(draft).some((other) => isUnder(path, other) && (!draft.one_file_system || isUnder(other, filesystem)));
}

// How a folder of a container stands in a draft (sourceState).
function folderState(draft, folder) {
  const paths = realPaths(draft);
  const state = sourceState({ ...draft, paths }, folder.path);
  if (!["on", "partial"].includes(state) || holdsFolder(draft, folder)) return state;
  // At most what is inside it, chosen by itself.
  return paths.some((other) => isUnder(other, folder.path)) ? "partial" : "off";
}

// Whether a draft backs a folder of a container up, whole or in part.
function backedUpHere(draft, folder) {
  return ["on", "partial"].includes(folderState(draft, folder));
}

// What a container brings into a plan: what it keeps, and with it what it was made from, which
// alone is no backup of it. Not the files of a database, which may not open again once copied
// while it runs.
function worthTaking(one) {
  const folders = one.folders.filter((folder) => !folder.problem && ["data", "recipe"].includes(folder.holds));
  return folders.some((folder) => folder.holds === "data") ? folders : [];
}

// What a container keeps that a draft neither backs up nor leaves out by name.
function looseFolders(draft, one) {
  return one.folders.filter((folder) => folder.holds === "data" && folder.problem !== "missing" && !backedUpHere(draft, folder) && !leftOutByName(draft, folder.path));
}

// Add the folders of a container to a draft, but those there already and those left out by name.
function takeFolders(draft, one) {
  for (const folder of worthTaking(one)) {
    if (!leftOutByName(draft, folder.path) && !holdsFolder(draft, folder)) draft.paths = [...draft.paths, folder.path];
  }
}

// Take what containers brought out of a draft, but what one still chosen keeps or brings too.
function dropFolders(draft, gone) {
  const still = knownContainers().filter((one) => containerChosen(draft, one));
  const kept = new Set(still.flatMap((one) => [...one.folders.filter((folder) => folder.holds !== "recipe"), ...worthTaking(one)]).map((folder) => folder.path));
  const paths = new Set(gone.flatMap((one) => one.folders.map((folder) => folder.path)).filter((path) => !kept.has(path)));
  draft.paths = draft.paths.filter((path) => !paths.has(path));
  draft.excludes = draft.excludes.filter((pattern) => !paths.has(exactPath(pattern)));
  // One of these may have held a folder of theirs.
  for (const one of still) takeFolders(draft, one);
}

// Choose a container for a draft, or no more. Of a project chosen whole the others stay, by name.
function toggleContainer(draft, one) {
  const [name, whole] = [containerName(one), projectName(one)];
  if (!containerChosen(draft, one)) {
    draft.containers = [...draft.containers, name];
    takeFolders(draft, one);
    return;
  }
  const others = draft.containers.includes(whole) ? knownContainers().filter((other) => projectName(other) === whole).map(containerName) : [];
  draft.containers = [...new Set([...draft.containers, ...others])].filter((other) => ![name, whole].includes(other));
  dropFolders(draft, [one]);
}

// Choose a project whole, with what is added to it later, or no more: ones are its containers.
function toggleProject(draft, ones) {
  const whole = projectName(ones[0]);
  const chosen = draft.containers.includes(whole);
  draft.containers = draft.containers.filter((name) => name !== whole && !ones.some((one) => containerName(one) === name));
  if (chosen) {
    dropFolders(draft, ones);
    return;
  }
  draft.containers = [...draft.containers, whole];
  for (const one of ones) takeFolders(draft, one);
}

// Leave paths out of a draft by name.
function leaveOut(draft, paths) {
  const more = paths.filter((path) => !leftOutByName(draft, path)).map(globEscape);
  draft.excludes = [...draft.excludes, ...more];
}

// Back a folder of a container up, or leave it out: by name, so that nobody is told of it again.
function toggleFolder(draft, folder) {
  const { path } = folder;
  if (backedUpHere(draft, folder)) {
    const leads = (STATE.containers && STATE.containers.leads) || {};
    draft.paths = draft.paths.filter((other) => (leads[other] ?? other) !== path);
    leaveOut(draft, [path]);
    return;
  }
  draft.excludes = draft.excludes.filter((pattern) => exactPath(pattern) !== path);
  if (!holdsFolder(draft, folder)) draft.paths = [...draft.paths, path];
}

// The database a container runs as a plan dumps it.
function databaseOf(one) {
  return { kind: one.database.kind, runtime: one.runtime, container: one.name, host: "", port: 0, user: one.database.user, name: "", os_user: "", events: false };
}

// ---------------------------
//   In words
// ---------------------------

// A folder of a container, short: its volume, or its last folders.
function folderText(folder) {
  if (folder.volume === null) return shortPath(folder.path);
  return folder.volume || t("containers.unnamed", { inside: folder.inside });
}

// Something that root does for the containers to be seen, or backed up.
function containerStep(text, command) {
  return el("section", { class: "source-how small" }, commandStep(text, command));
}

// Why some daemon told no containers, each in a banner, and what to do.
function runtimeProblems(told) {
  const states = Object.entries(told.runtimes);
  const some = states.some(([, runtime]) => runtime.state === "ok");
  const lines = states.map(([key, { state, text }]) => {
    const name = RUNTIME_NAMES[key];
    if (state === "off" && key === "podman") return containerStep(t("containers.podman_off"), "sudo systemctl enable --now podman.socket");
    if (["off", "denied", "silent"].includes(state)) return banner("warning", t(`containers.${state}`, { name, text }));
    return null;
  }).filter(Boolean);
  if (some || lines.length) return lines;
  if (told.inside) return [banner("info", t("containers.inside"))];
  return [banner("info", t(states.some(([, runtime]) => runtime.state === "unset") ? "containers.unset" : "containers.none"))];
}

// The folders of some that root would allow to be backed up: the volumes all together, each other folder by
// itself; none that is inside another one.
function worthAllowing(paths) {
  const more = paths.map((path) => path.replace(/^(.*\/volumes)\/[^/]+(\/_data)?$/, "$1"));
  return [...new Set(more)].filter((one, _, all) => !all.some((other) => other !== one && pathWithin(one, other)));
}

// Whether root lets folders in by a command of the terminal (quickrest allow): where QuickRest was installed with the
// file that it writes. Else it is a line for whatever gives QuickRest its environment.
function hasAllow() {
  return ["apt", "dnf", "pacman", "package", "tarball"].includes(((STATE.status || {}).update || {}).kind);
}

// What root does for some folders to be let in, by the setting that has them: a command, or its line. option is that of the
// command, "" for none.
function allowing(variable, roots, folders, option = "") {
  if (hasAllow()) return ["sudo quickrest allow --restart", option, ...folders.map(shellWord)].filter(Boolean).join(" ");
  const all = [...roots.filter((root) => !folders.some((folder) => pathWithin(root, folder))), ...folders];
  return `${variable}=${all.join(":")}`;
}

// The same in a box, with what it is for.
function allowStep(key, params, ...what) {
  return containerStep(t(hasAllow() ? `${key}_command` : key, params), allowing(...what));
}

// The same for folders to be backed up.
function backUpStep(paths) {
  return allowStep("containers.outside", { paths: paths.join(", ") }, "BACKUP_ROOTS", STATE.config.roots.backup, worthAllowing(paths));
}

// Whether QuickRest runs in a container, which has of the machine only what it was given.
function inContainer() {
  return ((STATE.status || {}).update || {}).kind === "docker";
}

// How folders are let be backed up that may not be, as somebody wrote them: by a line for root's file, or, in a
// container, by one for each under its volumes.
function letBackUp(paths) {
  if (!inContainer()) return backUpStep(paths);
  const inside = paths.map((path) => (path === "/" ? "/source" : `/source${path}`));
  return containerStep(t("plan.unseen", { paths: paths.join(", "), inside: inside.join(", ") }), paths.map((path, i) => `- ${path}:${inside[i]}:ro`).join("\n"));
}

// Where a container has a folder of the machine that somebody wrote as it is called there; "" when it was not
// given it, as far as one can tell.
function givenAt(path) {
  const usual = STATE.config.roots.usual || {};
  const over = Object.keys(usual).find((folder) => path === folder || path.startsWith(`${folder}/`));
  return over ? usual[over] + path.slice(over.length) : "";
}

// The same for a folder of this machine where backups are to go.
function letKeep(folder) {
  if (!inContainer()) return allowStep("storage.outside", { folder }, "REPO_ROOTS", STATE.config.roots.repo, [folder], "--storage");
  const inside = `/repositories/${folder.split("/").pop()}`;
  return containerStep(t("storage.unseen", { folder, inside }), `- ${folder}:${inside}`);
}

// ---------------------------
//   While their files are read
// ---------------------------

// For how many minutes the containers of a plan stand still at most, unless it says otherwise.
const STILL_MINUTES = 60;

// Whether the containers of a plan stand still while its files are read, stopped or paused.
function standStill(plan) {
  return (plan.containers || []).length > 0 && ["stop", "pause"].includes(plan.containers_meanwhile);
}

// Whether a container does so for a draft: one that is chosen, that runs, and may write to what is backed up.
function standsStillFor(draft, one) {
  const writes = one.folders.some((folder) => folder.writes && folder.holds !== "machine" && !folder.problem && backedUpHere(draft, folder));
  return standStill(draft) && containerChosen(draft, one) && ["running", "restarting"].includes(one.state) && writes;
}

// What the containers of a draft do while their files are read, and for how long at most. onpick runs after each choice;
// redraw() follows the draft.
function meanwhileChoice(draft, onpick) {
  const may = STATE.config.containers_stop !== false;
  const kinds = ["run", "stop", "pause"];
  const choice = select(kinds.map((key) => [key, t(`containers.${key}`)]), draft.containers_meanwhile, { onchange: () => {
    draft.containers_meanwhile = choice.value;
    onpick();
  } });
  for (const option of choice.options) option.disabled = !may && option.value !== "run";
  const node = named("containers_meanwhile", field(t("containers.meanwhile"), choice, " ", true));
  const help = node.querySelector("small.muted");
  const limit = numberInput(draft.containers_minutes, 0, 1440, { oninput: () => {
    draft.containers_minutes = limit.value.trim() === "" ? STILL_MINUTES : Number(limit.value);
  } });
  const most = named("containers_minutes", field(t("containers.minutes"), limit, t("containers.minutes_help")));
  const both = el("div", { class: "stack" }, node, most);
  both.redraw = () => {
    const kind = kinds.includes(draft.containers_meanwhile) ? draft.containers_meanwhile : "run";
    choice.value = kind;
    both.hidden = !draft.containers.length;
    // Where the field is not shown the words say what it holds.
    const shown = kind !== "run" && shownOption(draft.containers_minutes === STILL_MINUTES);
    most.hidden = !shown;
    const words = [may ? t(`containers.${kind}_help`) : t("containers.stop_off")];
    if (may && kind !== "run" && !shown) words.push(t("containers.stop_limit", { time: minutes(STILL_MINUTES) }));
    help.textContent = words.join(" ");
  };
  return both;
}

// ---------------------------
//   The list
// ---------------------------

// Up to so many containers all are in sight; with more they scroll, and can be searched.
const CONTAINERS_IN_SIGHT = 8;

// The containers of this machine to choose for a draft, project by project. onpick runs after
// each choice; dump(one) makes the draft the dump of a container's database, offered while it
// has no folder. redraw() follows the draft, changed elsewhere.
function containerChoice(draft, onpick, dump) {
  const label = el("span", { text: t("containers.title") });
  const again = button(t("action.reread"), () => load(), "link small", "refresh");
  const body = el("div", { class: "stack" });
  const node = named("containers", el("div", { class: "field wide" },
    el("div", { class: "container-top" }, label, again),
    body,
    el("small", { class: "field-error", role: "alert" })));
  // What to draw again after a change: each row, and what is said of all of them.
  let drawn = [];

  const changed = (change) => () => {
    change();
    node.redraw();
    onpick();
  };

  // A folder of a chosen container: on while it is backed up; off, it is left out by name.
  const folderChip = (folder) => {
    const chip = el("button", { type: "button", class: "chip", title: [folder.path, folder.inside].filter(Boolean).join(" → "), onclick: changed(() => toggleFolder(draft, folder)) }, folderText(folder));
    chip.redraw = () => {
      const on = backedUpHere(draft, folder);
      chip.classList.toggle("on", on);
      chip.classList.toggle("left-out", leftOutByName(draft, folder.path));
      chip.setAttribute("aria-pressed", String(on));
      chip.disabled = Boolean(folder.problem) || folderState(draft, folder) === "blocked";
    };
    return chip;
  };

  // What is said of the database of a container: who makes its dump, or how to have it. One that
  // nobody wants is left out by the name of its files, and nobody is told of it again.
  const databaseLine = (one) => {
    const kept = one.folders.filter((folder) => folder.holds === "database");
    const files = kept.map((folder) => folder.path);
    const words = el("span");
    const make = button(t("containers.dump_here"), () => dump(one), "secondary small", "storage");
    const leave = button(t("containers.leave"), changed(() => leaveOut(draft, files)), "link small");
    const back = button(t("containers.take_back"), changed(() => (draft.excludes = draft.excludes.filter((pattern) => !files.includes(exactPath(pattern))))), "link small");
    const line = el("div", { class: "container-database small" }, words, make, leave, back);
    line.redraw = () => {
      const chosen = containerChosen(draft, one);
      const makers = one.database.plans.map((id) => (planOf(id) || {}).name).filter(Boolean);
      const copied = kept.some((folder) => backedUpHere(draft, folder));
      const left = files.length > 0 && files.every((path) => leftOutByName(draft, path));
      const key = makers.length ? "dumped_by" : copied ? "files_live" : left ? "db_left_out" : chosen && draft.paths.length ? "dump_later" : "dump_first";
      words.textContent = t(`containers.${key}`, { kind: DB_KINDS[one.database.kind], plans: makers.join(", ") });
      words.className = key === "files_live" ? "warning" : "muted";
      make.hidden = !dump || key !== "dump_first" || draft.paths.length > 0;
      leave.hidden = !chosen || !files.length || !["dump_first", "dump_later"].includes(key);
      back.hidden = key !== "db_left_out";
    };
    return line;
  };

  // A container: whether it is chosen, what it keeps, and what of it no plan backs up.
  const containerRow = (one) => {
    const input = el("input", { type: "checkbox", onchange: changed(() => toggleContainer(draft, one)) });
    const running = ["running", "paused", "restarting", ""].includes(one.state);
    // What its project was made from is said once, with the project.
    const mine = one.folders.filter((folder) => folder.holds === "data" || (folder.holds === "recipe" && !one.project));
    const keeps = el("small", { class: "muted", text: mine.map(folderText).join(" · ") || (one.database ? "" : t("containers.nothing")) });
    const chips = el("div", { class: "chips" }, mine.map(folderChip));
    const loose = el("p", { class: "warning small" });
    const act = (key, change) => button(t(key), changed(() => looseFolders(draft, one).forEach(change)), "link small");
    const take = act("containers.take", (folder) => folder.problem || toggleFolder(draft, folder));
    const leave = act("containers.leave", ({ path }) => leaveOut(draft, [path]));
    const loosely = el("div", { class: "container-loose" }, loose, el("div", { class: "actions start" }, take, leave));
    const database = one.database ? databaseLine(one) : null;
    const still = el("p", { class: "muted small" });
    const row = el("li", { class: "container-row" },
      el("label", { class: "container-head" }, input,
        el("span", { class: "container-title" }, el("strong", { text: one.name }),
          el("small", { class: "muted", text: [one.image, running ? "" : t("containers.stopped")].filter(Boolean).join(" · ") }))),
      el("div", { class: "container-more" }, keeps, chips, still, database, loosely));
    row.redraw = () => {
      const chosen = containerChosen(draft, one);
      input.checked = chosen;
      row.classList.toggle("on", chosen);
      keeps.hidden = !keeps.textContent || (chosen && mine.length > 0);
      chips.hidden = !chosen || !mine.length;
      for (const chip of chips.children) chip.redraw();
      if (database) database.redraw();
      still.hidden = !standsStillFor(draft, one);
      still.textContent = still.hidden ? "" : t(`containers.will_${draft.containers_meanwhile}`);
      const left = chosen ? looseFolders(draft, one) : [];
      loosely.hidden = !left.length;
      loose.textContent = left.length ? t("containers.loose", { paths: left.map((folder) => folder.path).join(", ") }) : "";
      take.hidden = !left.some((folder) => !folder.problem);
    };
    return Object.assign(row, { words: `${one.name} ${one.image} ${one.project}` });
  };

  // The containers of a project under it, which can be chosen whole; the others by themselves.
  const group = (ones, alone) => {
    const rows = ones.map(containerRow);
    const { project } = ones[0];
    const whole = project ? el("input", { type: "checkbox", onchange: changed(() => toggleProject(draft, ones)) }) : null;
    const count = t("containers.count", { count: ones.length, n: number(ones.length) });
    // What it was made from, the same for all of them: compose.yaml, .env.
    const recipe = whole ? ones.flatMap((one) => one.folders).filter((folder, at, all) => folder.holds === "recipe" && all.findIndex((other) => other.path === folder.path) === at) : [];
    const made = el("div", { class: "container-more container-recipe" }, el("div", { class: "chips" }, recipe.map(folderChip)));
    const section = el("section", { class: "container-group", "aria-label": project || t("containers.others") },
      whole ? el("label", { class: "container-head container-project" }, whole, el("span", { class: "container-title" }, el("strong", { text: project }), el("small", { class: "muted", text: count })))
        : alone ? null : el("p", { class: "muted small", text: t("containers.others") }),
      made,
      el("ul", { class: "plain-list" }, rows));
    section.redraw = () => {
      if (whole) {
        whole.checked = draft.containers.includes(projectName(ones[0]));
        whole.indeterminate = !whole.checked && ones.some((one) => containerChosen(draft, one));
      }
      made.hidden = !recipe.length || !ones.some((one) => containerChosen(draft, one));
      for (const chip of made.firstChild.children) chip.redraw();
      for (const row of rows) row.redraw();
    };
    return Object.assign(section, { rows });
  };

  // What root has to open, and what this service was not given, of the containers chosen; of all,
  // where none of them can be backed up.
  const closedFolders = (all) => {
    const box = el("div", { class: "stack" });
    box.redraw = () => {
      const chosen = all.filter((one) => containerChosen(draft, one));
      const folders = (ones) => ones.flatMap((one) => one.folders).filter((folder) => folder.holds === "data");
      const open = folders(all).some((folder) => !folder.problem);
      const those = (problem) => [...new Set(folders(chosen.length || open ? chosen : all).filter((folder) => folder.problem === problem && !leftOutByName(draft, folder.path)).map((folder) => folder.path))];
      const [outside, unseen, missing, away] = ["outside", "unseen", "missing", "away"].map(those);
      clear(box).append(...[
        outside.length ? backUpStep(outside) : null,
        missing.length ? el("p", { class: "warning small", text: t("containers.missing", { paths: missing.join(", ") }) }) : null,
        away.length ? el("p", { class: "warning small", text: t("containers.away", { paths: away.join(", ") }) }) : null,
        unseen.length ? containerStep(t("containers.unseen", { paths: unseen.join(", ") }), unseen.map((path) => `- ${path}:/source${path}:ro`).join("\n")) : null,
      ].filter(Boolean));
      box.hidden = !box.childElementCount;
    };
    return box;
  };

  // What the plan names and is not there any more, or was not told.
  const goneNames = (told) => {
    const box = el("div", { class: "chips" });
    box.redraw = () => {
      const all = told.containers;
      const names = draft.containers.filter((name) => !all.some((one) => [containerName(one), projectName(one)].includes(name)));
      clear(box).append(...names.map((name) => {
        const asked = (told.runtimes[name.split(":")[0]] || {}).state === "ok";
        return el("button", { type: "button", class: "chip on", title: t(asked ? "containers.gone_help" : "containers.untold_help"), onclick: changed(() => (draft.containers = draft.containers.filter((other) => other !== name))) },
          t(asked ? "containers.gone" : "containers.untold", { name: containerNames({ containers: [name] }) }), icon("close"));
      }));
      box.hidden = !names.length;
    };
    return box;
  };

  const draw = (answer) => {
    clear(body);
    if (!answer.ok) {
      body.append(el("p", { class: "error small", role: "alert", text: errorText(answer.data) }));
      drawn = [];
      return;
    }
    const all = answer.data.containers;
    const projects = [...new Set(all.map((one) => one.project && projectName(one)))];
    const groups = projects.map((name) => all.filter((one) => projectName(one) === name)).filter((ones) => ones.length).map((ones) => group(ones, projects.length === 1));
    const rows = groups.flatMap((section) => section.rows);
    const none = el("p", { class: "muted small", role: "status", text: t("containers.search_none"), hidden: true });
    const many = rows.length > CONTAINERS_IN_SIGHT;
    const search = many ? textInput("", { type: "search", placeholder: t("containers.search"), "aria-label": t("containers.search"), oninput: () => {
      const words = search.value.trim().toLocaleLowerCase(I18N.locale);
      for (const row of rows) row.hidden = !row.words.toLocaleLowerCase(I18N.locale).includes(words);
      for (const section of groups) section.hidden = section.rows.every((row) => row.hidden);
      none.hidden = rows.some((row) => !row.hidden);
    } }) : null;
    const some = Object.values(answer.data.runtimes).some((runtime) => runtime.state === "ok");
    const [closed, gone] = [closedFolders(all), goneNames(answer.data)];
    const meanwhile = meanwhileChoice(draft, changed(() => {}));
    drawn = [...groups, closed, gone, meanwhile];
    body.append(...[
      ...runtimeProblems(answer.data),
      gone,
      search,
      rows.length ? el("div", { class: `container-list${many ? " many" : ""}` }, groups, none) : some ? el("p", { class: "muted", text: t("containers.empty") }) : null,
      closed,
      meanwhile,
    ].filter(Boolean));
    node.redraw();
  };

  const load = async () => {
    again.disabled = true;
    if (!drawn.length) clear(body).append(el("p", { class: "muted small", role: "status", text: t("containers.looking") }));
    const answer = await loadContainers();
    again.disabled = false;
    draw(answer);
  };
  node.redraw = () => drawn.forEach((part) => part.redraw());
  load();
  return node;
}

// ---------------------------
//   On a plan's page
// ---------------------------

// What the containers of a plan keep that no plan backs up, a line each with what to do of it;
// empty until the service told, and when nothing is left out.
function uncoveredNote(plan) {
  const node = el("div", { class: "uncovered", role: "status", hidden: true });
  loadContainers().then((answer) => {
    const gaps = (answer.ok && answer.data.uncovered[plan.id]) || [];
    for (const { container, code, what } of gaps) {
      const [runtime, name] = [container.split(":")[0], containerNames({ containers: [container] })];
      const one = knownContainers().find((other) => containerName(other) === container);
      const words = t(`uncovered.${code}${code === "gone" && container.endsWith("/*") ? "_project" : ""}`, { name, what: DB_KINDS[what] || what, runtime: RUNTIME_NAMES[runtime] });
      node.append(el("div", { class: "uncovered-line" },
        icon("warning"),
        el("span", { text: words }),
        code === "dump" && one ? button(t("containers.dump_plan"), () => dumpPlan(plan, one), "secondary small", "plus") : null));
    }
    node.hidden = !gaps.length;
  });
  return node;
}
