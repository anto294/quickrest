"use strict";

// Delayed deletions. With a delay set (Settings, Safeguards; or DELETE_DELAY_HOURS), a
// deletion of snapshots chosen in the page, and each snapshot a plan's retention would
// remove, waits that many hours: a notification says so, and anyone who may run the plan's
// operations keeps the snapshot from here, or from the plan's list of snapshots. Shortening
// the delay asks for the password again (and an approval, with four eyes on).

// ---------------------------
//   Constants
// ---------------------------

// The delays offered, in hours (0: deletions at once).
const DELETE_DELAYS = [0, 24, 48, 72, 168, 336, 720];

// ---------------------------
//   Words
// ---------------------------

// A delay in hours, in words: off, hours, or days when whole.
function delayText(hours) {
  if (!hours) return t("deletions.delay_off");
  if (hours % 24 === 0) return t("deletions.delay_days", { count: hours / 24 });
  return t("deletions.delay_hours", { count: hours });
}

// The choices of delay: those offered, and the one in force when it is another.
function delayChoices(current) {
  const hours = DELETE_DELAYS.includes(current) ? DELETE_DELAYS : [...DELETE_DELAYS, current].sort((a, b) => a - b);
  return hours.map((h) => [h, delayText(h)]);
}

// Whether deletions wait here: the delay in force, which DELETE_DELAY_HOURS may have set.
function deletionsWait() {
  return ((STATE.status && STATE.status.delete_delay) || 0) > 0;
}

// Where a deletion is: the plan and the repository when they differ.
function deletionWhere(d) {
  const repo = repoName(d.repo) || d.repo;
  const repoOf = (STATE.config.repos || []).find((r) => r.id === d.repo);
  const plan = repoOf ? planName(repoOf.plan) : "";
  return plan && plan !== repo ? `${plan} · ${repo}` : repo;
}

// ---------------------------
//   Keeping
// ---------------------------

// Keep the snapshots of the deletions ids; done() after (the caller redraws).
async function keepDeletions(ids, done) {
  const answer = await api("POST", "/api/v1/deletions/keep", { ids });
  if (!answer.ok) {
    toast(errorText(answer.data), "error");
    return;
  }
  toast(t("deletions.kept", { count: answer.data.kept }), "ok");
  await loadStatus();
  await done();
}

// A deletion's state: when it goes, or who kept it.
function deletionState(d) {
  if (d.kept_by) return el("span", { class: "state ok", title: t("deletions.kept_help") }, icon("shield"), t("deletions.kept_by", { who: d.kept_by }));
  return el("span", { class: "state late", title: when(d.due) }, icon("trash"), t("deletions.due", { time: relative(d.due) }));
}

// The table of deletions, with Keep for those that wait (people who may run operations).
function deletionsTable(list, done) {
  const keep = (d) => can("run") && !d.kept_by
    ? button(t("action.keep"), () => keepDeletions([d.id], done), "secondary small", "shield")
    : null;
  return el("div", { class: "table-scroll" }, el("table", { class: "list" },
    el("thead", {}, el("tr", {}, [t("deletions.where"), t("snapshot.id"), t("deletions.by"), t("deletions.state"), ""].map((h) => headCell(h)))),
    el("tbody", {}, list.map((d) => el("tr", {},
      el("td", { text: deletionWhere(d) }),
      el("td", { class: "mono", text: d.snapshot.slice(0, 8) }),
      el("td", { text: d.by === "retention" ? t("deletions.by_retention") : d.by }),
      el("td", {}, deletionState(d)),
      el("td", { class: "row-actions" }, keep(d)))))));
}

// ---------------------------
//   Settings
// ---------------------------

// The settings' group: the delay, and the deletions that wait. root and error are the
// pane's (saveSettings shows problems there).
async function deletionsGroup(root, error) {
  const answer = await api("GET", "/api/v1/deletions");
  if (!answer.ok) return null;
  const { delay, forced, deletions } = answer.data;
  const drawn = STATE.config.settings;
  const group = settingGroup("trash", t("deletions.title"), el("p", { class: "muted small", text: t("deletions.help") }));
  const picker = select(delayChoices(delay), delay, { onchange: async (e) => {
    const hours = Number(e.target.value);
    e.target.value = delay;
    await saveDelay(hours, root, error, drawn);
  } });
  picker.disabled = forced || !can("admin");
  if (forced) group.append(banner("info", t("deletions.forced", { delay: delayText(delay) })));
  group.append(settingRow(t("deletions.delay"), t("deletions.delay_help"), picker, "delete_delay"));
  if (delay && !drawn.notify_deletions) group.append(el("p", { class: "muted small", text: t("deletions.told_less") }));
  if (deletions.length) {
    const redraw = async () => {
      const fresh = await deletionsGroup(root, error);
      if (fresh) group.replaceWith(fresh);
    };
    group.append(el("div", { class: "setting-block" }, el("h4", { text: t("deletions.waiting_title") }), deletionsTable(deletions, redraw)));
  } else if (delay) {
    group.append(el("p", { class: "muted small", text: t("deletions.none") }));
  }
  return group;
}

// Save a new delay: a shorter one asks for the password again. drawn: the settings the page
// showed (putSettings).
async function saveDelay(hours, root, error, drawn) {
  const answer = await putSettings({ delete_delay: hours }, drawn);
  if (answer.ok) {
    toast(t("message.saved"), "ok");
    await refresh();
    return;
  }
  if (answer.data.error !== "reauth_required") {
    showProblems(root, answer.data, error);
    return;
  }
  const text = hours ? t("deletions.shorter_text", { delay: delayText(hours) }) : t("deletions.off_text");
  withReauth(t("deletions.shorter_title"), text, t("action.save"), async (headers) => {
    const again = await putSettings({ delete_delay: hours }, drawn, headers);
    if (!again.ok) return errorText(again.data);
    closeDialog();
    toast(t("message.saved"), "ok");
    await refresh();
    return "";
  });
}

// ---------------------------
//   Banner
// ---------------------------

// Under the bell, for whoever may keep them: snapshots wait to be deleted. Not where they are
// listed (the address, not the route: another part of the settings changes only that).
function deletionsBanner() {
  const waiting = (STATE.status && STATE.status.deletions) || {};
  const banners = document.getElementById("banners");
  const old = banners.querySelector("[data-deletions]");
  if (old) old.remove();
  if (!waiting.waiting || !can("run") || pageOf(location.hash) === "settings/safeguards") return;
  const text = t("deletions.banner", { count: waiting.waiting, time: when(waiting.next) });
  const node = banner("info", text, can("admin") ? button(t("action.open"), () => go("settings/safeguards"), "secondary small") : null);
  node.dataset.deletions = "";
  banners.append(node);
}
