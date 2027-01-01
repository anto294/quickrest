"use strict";

// The command palette (Ctrl+K or ⌘K, or the search button of the top bar): every page,
// plan and storage, and the common actions, found by typing a few letters of them.

// ---------------------------
//   Settings
// ---------------------------

// The entries shown at most.
const PALETTE_SHOWN = 12;

// ---------------------------
//   Entries
// ---------------------------

// Every entry: {label, hint, icon, run}.
function paletteEntries() {
  const entries = [];
  const page = (label, iconName, route) => entries.push({ label, hint: t("palette.page"), icon: iconName, run: () => go(route) });
  page(t("nav.dashboard"), "dashboard", "");
  page(t("nav.plans"), "plans", "plans");
  page(t("nav.storages"), "storage", "storages");
  page(t("nav.activity"), "activity", "activity");
  for (const [key, iconName] of settingsTabs()) {
    page(`${t("nav.settings")} · ${t(`settings.tab_${key}`)}`, iconName, `settings/${key}`);
  }
  // Each setting, found only by typing: they would crowd the list shown at first.
  for (const [part, key] of settingsIndex()) {
    entries.push({ label: t(key), hint: `${t("nav.settings")} · ${t(`settings.tab_${part}`)}`, icon: "settings", deep: true, run: () => go(`settings/${part}/${key}`) });
  }
  // So is what each error means, by its code.
  for (const name of Object.keys(ERRORS).filter(hasMore)) {
    const { number } = ERRORS[name];
    entries.push({ label: `${CODE_HEAD}${number} · ${t(`error.${name}`)}`, hint: t("palette.error"), icon: "info", deep: true, run: () => explainError(number) });
  }
  const action = (label, iconName, run) => entries.push({ label, hint: t("palette.action"), icon: iconName, run });
  // On a plan's page the search starts on that plan (never on "new" or a plan gone).
  if (can("restore")) action(t("action.find_file"), "search", () => findFile(STATE.route.name === "plans" && planOf(STATE.route.id) ? STATE.route.id : null));
  if (can("admin")) {
    action(t("action.new_plan"), "plus", () => go("plans/new"));
    action(t("action.add_storage"), "plus", () => go("storages/new"));
    if (STATE.config.settings.global_key_set && STATE.config.repos.length) action(t("action.save_kit"), "shield", () => showRecoveryKit());
  }
  for (const plan of STATE.config.plans) {
    entries.push({ label: plan.name, hint: t("palette.plan"), icon: "plans", plan: plan.id, run: () => go(`plans/${plan.id}`) });
    if (can("run")) action(t("palette.run", { name: plan.name }), "play", () => queue(`/api/v1/plans/${plan.id}/run`));
  }
  for (const storage of STATE.config.storages) {
    entries.push({ label: storage.name, hint: t("palette.storage"), icon: "storage", run: () => go(`storages/${storage.id}`) });
  }
  return entries;
}

// The pages opened last in this browser, kept for the palette.
const RECENT_KEY = "recent-pages";
// How many it keeps.
const RECENT_KEPT = 5;

// Remember the page shown (its address and title) as the most recent one.
function rememberPage(hash, label) {
  if (!label) return;
  try {
    const kept = JSON.parse(localStorage.getItem(RECENT_KEY) || "[]").filter((p) => p.hash !== hash);
    localStorage.setItem(RECENT_KEY, JSON.stringify([{ hash, label }, ...kept].slice(0, RECENT_KEPT)));
  } catch {
    // Nothing to keep it in: the palette shows no recent page.
  }
}

// The pages opened last, but the one shown now.
function recentPages() {
  try {
    return JSON.parse(localStorage.getItem(RECENT_KEY) || "[]").filter((p) => p.hash !== (location.hash || "#/"));
  } catch {
    return [];
  }
}

// With nothing typed: the plans that need a look first, then the pages opened last, then
// every other entry.
function paletteStart(entries) {
  const failing = entries.filter((e) => e.plan && ["damaged", "failing", "late", "unproven", "behind", "warned"].includes(boardPlan(e.plan).state));
  const recent = recentPages().map((p) => ({ label: p.label, hint: t("palette.recent"), icon: "history", run: () => {
    location.hash = p.hash;
  } }));
  const first = [...failing, ...recent];
  const labels = new Set(first.map((e) => e.label));
  return [...first, ...entries.filter((e) => !e.deep && (!labels.has(e.label) || e.hint === t("palette.action")))];
}

// A text without case or accents, to compare.
function folded(text) {
  return text.toLowerCase().normalize("NFD").replace(/[̀-ͯ]/g, "");
}

// The entries whose label and hint hold every word typed; those starting with it first.
function paletteMatches(entries, typed) {
  const words = folded(typed).split(/\s+/).filter(Boolean);
  if (!words.length) return entries;
  const hits = entries.filter((e) => words.every((w) => folded(`${e.label} ${e.hint}`).includes(w)));
  const starts = (e) => (folded(e.label).startsWith(words[0]) ? 0 : 1);
  return hits.sort((a, b) => starts(a) - starts(b));
}

// ---------------------------
//   Dialog
// ---------------------------

// Open the palette.
function openPalette() {
  if (!STATE.config) return;
  const entries = paletteEntries();
  const input = textInput("", { placeholder: t("palette.placeholder"), autocomplete: "off", spellcheck: "false", "aria-label": t("palette.placeholder"), role: "combobox", "aria-expanded": "true", "aria-controls": "palette-list" });
  const list = el("ul", { class: "palette-list", id: "palette-list", role: "listbox" });
  let shown = [];
  let current = 0;
  const choose = (entry) => {
    closeDialog();
    entry.run();
  };
  const draw = () => {
    shown = (input.value.trim() ? paletteMatches(entries, input.value) : paletteStart(entries)).slice(0, PALETTE_SHOWN);
    current = Math.min(current, Math.max(0, shown.length - 1));
    clear(list);
    if (!shown.length) list.append(el("li", { class: "muted palette-empty", text: t("palette.none") }));
    shown.forEach((entry, i) => {
      list.append(el("li", {
        class: i === current ? "on" : "",
        role: "option",
        "aria-selected": String(i === current),
        onclick: () => choose(entry),
        onmousemove: () => {
          if (current === i) return;
          current = i;
          draw();
        },
      }, icon(entry.icon), el("span", { class: "palette-label", text: entry.label }), entry.plan ? stateChip(entry.plan) : null, el("small", { class: "muted", text: entry.hint })));
    });
  };
  input.addEventListener("input", () => {
    current = 0;
    draw();
  });
  input.addEventListener("keydown", (event) => {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const step = event.key === "ArrowDown" ? 1 : -1;
      current = (current + step + shown.length) % Math.max(1, shown.length);
      draw();
    } else if (event.key === "Enter" && shown[current]) {
      event.preventDefault();
      choose(shown[current]);
    }
  });
  openDialog(t("palette.title"), el("div", { class: "palette" }, input, list,
    el("p", { class: "muted small palette-keys", text: t("palette.keys") })));
  draw();
  input.focus();
}

// ---------------------------
//   Shortcuts
// ---------------------------

// The pages "g" then a letter goes to: [letter, route, words].
const GO_KEYS = [["d", "", "nav.dashboard"], ["p", "plans", "nav.plans"], ["s", "storages", "nav.storages"], ["a", "activity", "nav.activity"], ["r", "report", "nav.report"], ["c", "settings", "nav.settings"]];
// How long after "g" the letter of a page is waited for (ms).
const GO_WAIT_MS = 1500;

// Whether a key pressed belongs to what is being typed or chosen, not to the page.
function typing(event) {
  const target = event.target;
  return event.ctrlKey || event.metaKey || event.altKey || target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName);
}

// The shortcuts, in a dialog: "?" opens it.
function shortcutsDialog() {
  const row = (keys, words) => el("tr", {}, el("td", {}, ...keys.flatMap((key, i) => [i ? " " : "", el("kbd", { text: key })])), el("td", { text: words }));
  const rows = [
    row(["Ctrl", "K"], t("shortcuts.search")),
    row(["/"], t("shortcuts.search")),
    ...GO_KEYS.map(([letter, , words]) => row(["g", letter], t("shortcuts.go", { page: t(words) }))),
    can("run") ? row(["r"], t("shortcuts.run")) : null,
    can("admin") ? row(["n"], t("shortcuts.new_plan")) : null,
    row(["?"], t("shortcuts.help")),
  ];
  openDialog(t("shortcuts.title"), el("table", { class: "list shortcuts" }, el("tbody", {}, ...rows.filter(Boolean))));
}

// The keys of the page, when nothing is being typed and no dialog is open: "/" searches,
// "g" then a letter opens a page, "r" runs the plan shown, "n" starts a new plan, "?" lists them.
function watchShortcuts() {
  let goSince = 0;
  document.addEventListener("keydown", (event) => {
    if (typing(event) || document.querySelector("dialog[open]") || !document.getElementById("panel").hidden || !STATE.config) return;
    const key = event.key;
    if (goSince && Date.now() - goSince < GO_WAIT_MS) {
      goSince = 0;
      const page = GO_KEYS.find(([letter]) => letter === key.toLowerCase());
      if (page) {
        event.preventDefault();
        go(page[1]);
      }
      return;
    }
    goSince = 0;
    if (key === "g") goSince = Date.now();
    else if (key === "/") {
      event.preventDefault();
      openPalette();
    } else if (key === "?") {
      event.preventDefault();
      shortcutsDialog();
    } else if (key === "r" && can("run") && STATE.route.name === "plans" && planOf(STATE.route.id)) {
      event.preventDefault();
      queue(`/api/v1/plans/${STATE.route.id}/run`);
    } else if (key === "n" && can("admin")) {
      event.preventDefault();
      go("plans/new");
    }
  });
}

// Ctrl+K (⌘K) opens the palette from anywhere, except over a dialog already open: the
// palette would take the dialog's place, and what was typed in it would be lost.
function watchPaletteKey() {
  document.addEventListener("keydown", (event) => {
    if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === "k") {
      if (document.querySelector("dialog[open]")) return;
      event.preventDefault();
      openPalette();
    }
  });
}
