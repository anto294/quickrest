"use strict";

// What changes in a plan before it is saved: each change in words, with what comes of it where
// that is not plain to see. A repository left behind, a folder no longer backed up, a schedule
// or a test turned off are shown and confirmed first; the rest is saved at once.

// ---------------------------
//   In words
// ---------------------------

// Whether two values of a document are the same.
function sameValue(a, b) {
  return JSON.stringify(a ?? null) === JSON.stringify(b ?? null);
}

// A repository's place in words: "storage / folder".
function placeText(place) {
  const storage = storageOf(place.storage);
  return `${storage ? storage.name : place.storage} / ${place.path}`;
}

// Whether a plan backs up folders of this machine.
function ofFolders(plan) {
  return !plan.source && !dumpsDatabase(plan);
}

// What a plan backs up in words, whole.
function sourceWords(plan) {
  return ofFolders(plan) ? plan.paths.join(", ") : planWhat(plan);
}

// What of two lists is only in the first, joined.
function onlyIn(list, other) {
  return (list || []).filter((item) => !(other || []).includes(item)).join(", ");
}

// ---------------------------
//   What comes of a change
// ---------------------------

// Each gives { means, warn } for a change from was to now, or nothing: what follows from it,
// and whether that takes something away that the person may count on.

// The repository somewhere else: the snapshots made so far stay behind, if there are any. Where the plan
// had a copy, that one is its repository now, with every snapshot that was copied.
function movedMeans(was, now, times) {
  if ((was.replicas || []).some((replica) => placeText(replica) === placeText(now))) return { means: t("changes.moved_to_copy", { where: placeText(was) }) };
  return times && !times.length ? {} : { means: t("changes.moved", { where: placeText(was) }), warn: true };
}

// Whether the snapshots made so far stay as they are, whatever is backed up from now on: nothing removes any, or the
// plan leaves them where they are. Else the retention counts them together with the new ones, and they go in time, those
// too that have what the new ones lack. On a storage that refuses deletions it does so at its maintenance.
function oldOnesStay(was, now) {
  return !now.forget || keepsAll(now.retention) || Boolean(STATE.status && STATE.status.protect) || placeText(was) !== placeText(now);
}

// Other files: folders gone from the list, unless another one of it holds them.
function sourceMeans(was, now, times) {
  if (sourceWords(was) === sourceWords(now) || (times && !times.length)) return {};
  const after = oldOnesStay(was, now) ? "stay" : "go";
  if (!ofFolders(was) || !ofFolders(now)) return { means: t(`changes.other_source_${after}`), warn: true };
  const gone = was.paths.filter((path) => !now.paths.some((other) => isUnder(path, other)));
  return gone.length ? { means: t(`changes.folders_gone_${after}`), warn: true } : {};
}

// A schedule taken away, of the backups or of a task: key says what no longer happens.
function offMeans(field, key, warn = true) {
  return (was, now) => (was[field] && !now[field] ? { means: t(key), warn } : {});
}

// Fewer snapshots kept. times: those there are (null: not known). The core asks for the password
// before it takes such a change, so nothing more is asked here.
function retentionMeans(was, now, times) {
  // Nothing is removed there, or not from here; and those left behind by a move stay.
  if (!times || !now.forget || keepsAll(now.retention) || appendOnlyRepo(now.id) || placeText(was) !== placeText(now)) return {};
  const kept = keptBy(now.retention, times, true);
  times.forEach((time, i) => time.pinned && kept.add(i));
  const gone = times.length - kept.size;
  return gone > 0 ? { means: t("changes.fewer", { count: gone, n: number(gone), total: number(times.length) }), warn: true, asked: true } : {};
}

// ---------------------------
//   The changes
// ---------------------------

// The fields of a plan that change together, the name they show under, their value in words and
// what comes of a change: [fields, label, words(plan), means(was, now, times)].
const PLAN_CHANGES = [
  [["name"], "plan.name", (plan) => plan.name],
  [["paths", "source", "source_path", "database"], "plan.paths", sourceWords, sourceMeans],
  [["containers"], "containers.title", (plan) => containerNames(plan) || t("value.none")],
  [["containers_meanwhile"], "containers.meanwhile", (plan) => t(`containers.${plan.containers_meanwhile}`)],
  [["containers_minutes"], "containers.minutes", (plan) => number(plan.containers_minutes)],
  [["source_keep"], "source.keep", (plan) => onOff(plan.source_keep)],
  [["exclude_caches"], "plan.exclude_caches", (plan) => onOff(plan.exclude_caches)],
  [["one_file_system"], "plan.one_file_system", (plan) => onOff(plan.one_file_system)],
  [["exclude_larger_than"], "plan.exclude_larger_than", (plan) => plan.exclude_larger_than || t("value.none")],
  [["fs_snapshot"], "plan.fs_snapshot", (plan) => onOff(plan.fs_snapshot)],
  [["storage", "path"], "plan.where", placeText, movedMeans],
  [["own_key"], "plan.own_key", (plan) => onOff(plan.own_key)],
  [["compression"], "plan.compression", (plan) => t(`plan.compression_${plan.compression}`), () => ({ means: t("changes.new_data") })],
  [["pack_size"], "plan.pack_size", (plan) => (plan.pack_size ? `${plan.pack_size} MiB` : t("plan.pack_size_default")), () => ({ means: t("changes.new_data") })],
  [["schedule"], "plan.schedule", (plan) => (plan.schedule ? describeSchedule(plan.schedule) : t("plan.manual")), offMeans("schedule", "changes.no_schedule")],
  [["enabled"], "plan.enabled", (plan) => onOff(plan.enabled), offMeans("enabled", "changes.no_schedule")],
  [["run_missed"], "plan.run_missed", (plan) => onOff(plan.run_missed)],
  [["resume"], "plan.resume", (plan) => onOff(plan.resume)],
  [["low_priority"], "plan.low_priority", (plan) => onOff(plan.low_priority)],
  [["log_requests"], "plan.log_requests", (plan) => onOff(plan.log_requests)],
  [["start_delay"], "plan.start_delay", (plan) => (plan.start_delay ? t("plan.start_delay_up_to", { time: minutes(plan.start_delay) }) : t("plan.start_delay_none"))],
  [["rpo_hours"], "plan.rpo", (plan) => rpoText(plan.rpo_hours || 0)],
  [["copy_days"], "plan.copy_days", (plan) => copyDaysText(plan.copy_days)],
  [["retention", "forget"], "plan.retention", (plan) => describeRetention(plan.retention, plan.forget), retentionMeans],
  [["prune_schedule"], "plan.prune_schedule", (plan) => describeSchedule(plan.prune_schedule), offMeans("prune_schedule", "changes.no_prune", false)],
  [["prune_budget"], "plan.prune_budget", (plan) => (plan.prune_budget ? number(plan.prune_budget) : t("plan.prune_budget_none"))],
  [["check_schedule"], "plan.check_schedule", (plan) => describeSchedule(plan.check_schedule), offMeans("check_schedule", "changes.no_check")],
  [["check_subset"], "plan.check_subset", (plan) => checkSubsetText(plan.check_subset)],
  [["verify_schedule"], "plan.verify_schedule", (plan) => describeSchedule(plan.verify_schedule), offMeans("verify_schedule", "changes.no_verify")],
  [["retries"], "plan.retries", (plan) => (plan.retries ? t("plan.retry_times", { n: plan.retries, count: plan.retries }) : t("plan.retry_never"))],
  [["retry_delay"], "plan.retry_delay", (plan) => minutes(plan.retry_delay)],
];

// A switch in words.
function onOff(value) {
  return t(value ? "value.on" : "value.off");
}

// What changes from a plan to a draft of it: [{ name, before, after, means, warn, asked }], in
// the order of the editor. Of a list, before is what goes and after what comes. times: the
// snapshots there are, to say which ones a shorter retention removes (null: not known).
function planChanges(was, now, times = null) {
  const changes = [];
  const add = (label, before, after, more = {}) => {
    // Only the order of a list, or what its words do not tell (the port of a database).
    if (!before && !after) return;
    changes.push({ name: t(label), ...(before === after ? { before: "", after: t("changes.other_settings", { what: after }) } : { before, after }), ...more });
  };
  for (const [fields, label, words, means] of PLAN_CHANGES) {
    if (fields.every((name) => sameValue(was[name], now[name]))) continue;
    const lists = words === sourceWords && ofFolders(was) && ofFolders(now);
    add(label, lists ? onlyIn(was.paths, now.paths) : words(was), lists ? onlyIn(now.paths, was.paths) : words(now), means ? means(was, now, times) : {});
  }
  const patterns = (plan) => [...(plan.excludes || []), ...(plan.iexcludes || [])];
  if (!sameValue(was.excludes, now.excludes) || !sameValue(was.iexcludes, now.iexcludes)) add("changes.left_out", onlyIn(patterns(was), patterns(now)), onlyIn(patterns(now), patterns(was)));
  if (!sameValue(was.tags, now.tags)) add("plan.tags", onlyIn(was.tags, now.tags), onlyIn(now.tags, was.tags));
  for (const key of PLAN_HOOKS) {
    const [before, after] = [was, now].map((plan) => (plan.hooks || {})[key] || "");
    if (before !== after) add(`plan.hook_${key}`, before, after);
  }
  // The copies, each by its repository: one taken away, one somewhere else, one more.
  const copyOf = (list, id) => (list || []).find((replica) => replica.id && replica.id === id);
  for (const replica of was.replicas || []) {
    const same = copyOf(now.replicas, replica.id);
    const main = placeText(replica) === placeText(now);
    if (!same) add("plan.replica", placeText(replica), "", main ? { means: t("changes.copy_is_main") } : { means: [t("changes.copy_gone", { where: placeText(replica) }), replica.own_key ? t("key.goes") : ""].filter(Boolean).join(" "), warn: true });
    else if (placeText(same) !== placeText(replica)) add("plan.replica", placeText(replica), placeText(same), movedMeans(replica, same, times));
  }
  for (const replica of now.replicas || []) if (!copyOf(was.replicas, replica.id)) add("plan.replica", "", placeText(replica));
  // Secrets: that they change, never what they are.
  const secret = (label, value, saved) => {
    if ((value ?? null) === null || (!value && !saved)) return;
    add(label, saved ? t("changes.saved") : "", t(!value ? "value.none" : saved ? "changes.another" : "changes.set"));
  };
  secret("plan.section_monitor", now.healthcheck_url, was.healthcheck_set);
  secret("db.password", now.db_password, was.db_password_set);
  return changes;
}

// ---------------------------
//   Shown
// ---------------------------

// The changes in lines: of each its name, what goes and what comes, and what follows from it.
function changeLines(changes) {
  return el("ul", { class: "plain-list changes" }, changes.map((change) => el("li", {},
    el("span", { class: "muted small", text: change.name }),
    el("div", { class: "change" },
      change.before ? el("del", { text: change.before }) : null,
      change.before && change.after ? icon("arrow_right") : null,
      change.after ? el("ins", { text: change.after }) : null),
    change.means ? el("p", { class: `small ${change.warn ? "warning" : "muted"}`, text: change.means }) : null)));
}

// Show the changes and ask whether to save them: true when so.
function reviewChanges(name, changes) {
  return new Promise((resolve) => {
    let sure = false;
    openDialog(t("changes.title", { count: changes.length, n: number(changes.length), name }), el("div", { class: "stack" },
      changeLines(changes),
      el("div", { class: "actions" },
        button(t("action.keep_editing"), closeDialog, "secondary"),
        button(t("action.save_changes"), () => {
          sure = true;
          closeDialog();
        }, "", "check"))), () => resolve(sure));
  });
}
