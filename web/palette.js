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
  for (const [key, iconName] of [["general", "settings"], ["security", "security"], ["keys", "key"], ["backup", "restore"], ["system", "server"]]) {
    page(`${t("nav.settings")} · ${t(`settings.tab_${key}`)}`, iconName, `settings/${key}`);
  }
  const action = (label, iconName, run) => entries.push({ label, hint: t("palette.action"), icon: iconName, run });
  // On a plan's page the search starts on that plan (never on "new" or a plan gone).
  action(t("action.find_file"), "search", () => findFile(STATE.route.name === "plans" && planOf(STATE.route.id) ? STATE.route.id : null));
  action(t("action.new_plan"), "plus", () => go("plans/new"));
  action(t("action.add_storage"), "plus", () => go("storages/new"));
  if (STATE.config.settings.global_key_set && STATE.config.repos.length) action(t("action.save_kit"), "shield", () => showRecoveryKit());
  for (const plan of STATE.config.plans) {
    entries.push({ label: plan.name, hint: t("palette.plan"), icon: "plans", run: () => go(`plans/${plan.id}`) });
    action(t("palette.run", { name: plan.name }), "play", () => queue(`/api/v1/plans/${plan.id}/run`));
  }
  for (const storage of STATE.config.storages) {
    entries.push({ label: storage.name, hint: t("palette.storage"), icon: "storage", run: () => go(`storages/${storage.id}`) });
  }
  return entries;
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
    shown = paletteMatches(entries, input.value).slice(0, PALETTE_SHOWN);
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
      }, icon(entry.icon), el("span", { class: "palette-label", text: entry.label }), el("small", { class: "muted", text: entry.hint })));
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

// Ctrl+K (⌘K) opens the palette from anywhere, except over a dialog already open: the
// palette would take the dialog's place, and what was typed in it would be lost.
function watchPaletteKey() {
  document.addEventListener("keydown", (event) => {
    if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === "k") {
      if (document.getElementById("dialog").open) return;
      event.preventDefault();
      openPalette();
    }
  });
}
