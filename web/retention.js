"use strict";

// The retention editor: presets, the counts of restic forget, and a timeline of what a
// policy keeps of a daily backup over the last years (the same rules as restic: newest
// first, one snapshot per hour, day, week, month or year, as many as each count says).

// ---------------------------
//   Presets
// ---------------------------

// The presets: [key, counts].
const RETENTION_PRESETS = [
  ["recent", { keep_last: 14, keep_hourly: 0, keep_daily: 0, keep_weekly: 0, keep_monthly: 0, keep_yearly: 0, keep_within: "" }],
  ["standard", { keep_last: 0, keep_hourly: 0, keep_daily: 7, keep_weekly: 4, keep_monthly: 12, keep_yearly: 0, keep_within: "" }],
  ["long", { keep_last: 0, keep_hourly: 0, keep_daily: 7, keep_weekly: 4, keep_monthly: 12, keep_yearly: 3, keep_within: "" }],
  ["frequent", { keep_last: 0, keep_hourly: 24, keep_daily: 14, keep_weekly: 8, keep_monthly: 12, keep_yearly: 2, keep_within: "" }],
];
// The counts, in the order restic applies them.
const RETENTION_COUNTS = ["keep_last", "keep_hourly", "keep_daily", "keep_weekly", "keep_monthly", "keep_yearly"];
// Years the timeline covers.
const TIMELINE_YEARS = 3;

// ---------------------------
//   Simulation
// ---------------------------

// The ISO week of a date, as "year-week".
function isoWeek(date) {
  const d = new Date(Date.UTC(date.getFullYear(), date.getMonth(), date.getDate()));
  const dayNumber = d.getUTCDay() || 7;
  d.setUTCDate(d.getUTCDate() + 4 - dayNumber);
  const yearStart = new Date(Date.UTC(d.getUTCFullYear(), 0, 1));
  return `${d.getUTCFullYear()}-${Math.ceil(((d - yearStart) / 86400000 + 1) / 7)}`;
}

// Where a keep_within text ("1y2m3d4h") goes back to from date, on the calendar as restic
// counts it (a month is as long as it is); null when the text says nothing.
function withinStart(text, date) {
  const back = { y: 0, m: 0, d: 0, h: 0 };
  for (const [, n, unit] of (text || "").matchAll(/(\d+)([ymdh])/g)) back[unit] += Number(n);
  if (!Object.values(back).some(Boolean)) return null;
  const from = new Date(date);
  from.setFullYear(from.getFullYear() - back.y, from.getMonth() - back.m, from.getDate() - back.d);
  return new Date(from.getTime() - back.h * 3600000);
}

// Which of the snapshots (Dates, newest first) a policy keeps: a Set of their indexes. With
// all, they are all there are: restic keeps the oldest one too while a count is not used up.
function keptBy(policy, snapshots, all = false) {
  const kept = new Set();
  const buckets = {
    keep_last: (d, i) => String(i),
    keep_hourly: (d) => `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}-${d.getHours()}`,
    keep_daily: (d) => `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`,
    keep_weekly: (d) => isoWeek(d),
    keep_monthly: (d) => `${d.getFullYear()}-${d.getMonth()}`,
    keep_yearly: (d) => String(d.getFullYear()),
  };
  for (const name of RETENTION_COUNTS) {
    let left = Number(policy[name]) || 0;
    let last = null;
    snapshots.forEach((date, i) => {
      if (left <= 0) return;
      const bucket = buckets[name](date, i);
      if (bucket !== last || (all && i === snapshots.length - 1)) {
        kept.add(i);
        last = bucket;
        left -= 1;
      }
    });
  }
  const from = snapshots.length ? withinStart(policy.keep_within, snapshots[0]) : null;
  if (from) {
    snapshots.forEach((date, i) => {
      if (date > from) kept.add(i);
    });
  }
  return kept;
}

// Whether a policy keeps everything (forget does not run).
function keepsAll(policy) {
  return RETENTION_COUNTS.every((n) => !Number(policy[n])) && !policy.keep_within;
}

// ---------------------------
//   Timeline
// ---------------------------

// A timeline of what policy keeps of a daily 03:00 backup: one column per month, a dot per snapshot kept.
function retentionTimeline(policy) {
  const now = new Date();
  const snapshots = [];
  for (let i = 0; i < TIMELINE_YEARS * 366; i += 1) snapshots.push(new Date(now.getFullYear(), now.getMonth(), now.getDate() - i, 3, 0));
  const box = el("div", { class: "timeline" });
  if (keepsAll(policy)) {
    box.append(el("p", { class: "muted", text: t("retention.keeps_all") }));
    return box;
  }
  const kept = keptBy(policy, snapshots);
  const months = new Map();
  for (const i of kept) {
    const d = snapshots[i];
    const key = `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}`;
    months.set(key, (months.get(key) || 0) + 1);
  }
  // As many months as reach the oldest snapshot kept, six at least.
  const first = snapshots[Math.max(...kept)];
  const span = Math.max(6, Math.min(TIMELINE_YEARS * 12, (now.getFullYear() - first.getFullYear()) * 12 + now.getMonth() - first.getMonth() + 1));
  const columns = [];
  for (let m = 0; m < span; m += 1) {
    const d = new Date(now.getFullYear(), now.getMonth() - m, 1);
    columns.unshift([`${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}`, d]);
  }
  const strip = el("div", { class: "timeline-strip", role: "img", "aria-label": t("retention.timeline") });
  for (const [key, date] of columns) {
    const count = months.get(key) || 0;
    const label = date.toLocaleDateString(I18N.locale, { month: "short", year: "numeric" });
    const column = el("div", { class: "timeline-month", title: `${label}: ${count}` });
    for (let i = 0; i < Math.min(count, 8); i += 1) column.append(el("i"));
    if (count > 8) column.append(el("b", { text: `+${count - 8}` }));
    strip.append(column);
  }
  const oldest = Math.max(...kept);
  box.append(
    strip,
    el("div", { class: "axis-labels" }, el("span", { text: columns[0][1].toLocaleDateString(I18N.locale, { month: "short", year: "numeric" }) }), el("span", { text: t("retention.today") })),
    el("p", { class: "muted small", text: t("retention.summary", { count: kept.size, oldest: snapshots[oldest].toLocaleDateString(I18N.locale, { dateStyle: "medium" }) }) }),
  );
  return box;
}

// ---------------------------
//   The snapshots there are
// ---------------------------

// The snapshots drawn at most, the newest: older ones are counted, not drawn.
const ACTUAL_SHOWN = 240;

// The times of a plan's snapshots in its repository, newest first; null when they cannot be
// read. Those of an imported one that the plan did not make are none of them: the retention leaves them.
// A pinned snapshot's time says so (its property pinned): no policy removes it, nor for a week one made before a
// restore over the files.
async function snapshotTimes(planId) {
  const answer = await api("GET", `/api/v1/repos/${planId}/snapshots`);
  if (!answer.ok || !Array.isArray(answer.data)) return null;
  return answer.data.filter((s) => s.plan === planId).map((s) => Object.assign(new Date(s.time), { pinned: Boolean(s.pinned || s.before_restore) })).sort((a, b) => b - a);
}

// What a policy would do to the snapshots there are (times newest first): a square each,
// oldest on the start, those it removes struck out, and how many stay and go.
function actualPreview(policy, forever, times) {
  if (!times.length) return el("p", { class: "muted small", text: t("retention.actual_none") });
  const kept = forever || keepsAll(policy) ? new Set(times.map((_, i) => i)) : keptBy(policy, times, true);
  // The pinned ones stay besides: restic counts them as any other, and keeps them anyway.
  times.forEach((time, i) => time.pinned && kept.add(i));
  const gone = times.length - kept.size;
  const shown = times.slice(0, ACTUAL_SHOWN).map((time, i) => [time, kept.has(i)]).reverse();
  const strip = el("div", { class: "actual-strip", role: "img", "aria-label": t("retention.actual", { count: times.length, kept: kept.size, gone }) },
    shown.map(([time, stays]) => el("i", { class: stays ? "kept" : "gone", title: `${time.toLocaleString(I18N.locale, { dateStyle: "medium", timeStyle: "short" })} · ${t(stays ? "retention.stays" : "retention.goes")}` })));
  return el("div", { class: "actual" },
    el("p", { class: "small" }, el("strong", { text: t("retention.actual_title") }), " ", t("retention.actual", { count: times.length, kept: kept.size, gone })),
    strip,
    el("div", { class: "actual-key small muted" }, el("span", {}, el("i", { class: "kept" }), t("retention.stays")), el("span", {}, el("i", { class: "gone" }), t("retention.goes"))),
    times.length > ACTUAL_SHOWN ? el("p", { class: "muted small", text: t("retention.actual_more", { count: times.length - ACTUAL_SHOWN }) }) : null,
    el("p", { class: "muted small", text: t("retention.actual_note") }));
}

// ---------------------------
//   Editor
// ---------------------------

// The editor of a retention policy; the node's value() gives it.
// forget false is "forever": no snapshot is ever removed (the counts stay, unused, for a
// later change of mind). box.value() gives the counts, box.forever() the choice.
// With the times of the snapshots there are (a promise, for a plan saved), it shows too
// what the policy would do to them.
function retentionEditor(retention, forget = true, snapshots = null) {
  const policy = { ...RETENTION_PRESETS[1][1], ...(retention || {}) };
  let forever = !forget;
  const box = el("div", { class: "retention" });
  const timeline = el("div");
  const actual = el("div");
  let times = null;
  const foreverNote = el("p", { class: "muted small", text: t("retention.forever_note") });
  const inputs = {};
  const redraw = () => {
    grid.hidden = forever;
    foreverNote.hidden = !forever;
    clear(timeline).append(forever ? el("p", { class: "muted", text: t("retention.keeps_all") }) : retentionTimeline(policy));
    if (times) clear(actual).append(actualPreview(policy, forever, times));
    const match = forever ? ["forever"] : RETENTION_PRESETS.find(([, p]) => RETENTION_COUNTS.every((n) => Number(p[n]) === Number(policy[n])) && p.keep_within === policy.keep_within);
    for (const node of presets.querySelectorAll("button")) node.classList.toggle("on", Boolean(match) && node.dataset.preset === match[0]);
  };
  const preset = (key, pick) => el("button", { type: "button", class: "preset", "data-preset": key, onclick: () => {
    pick();
    redraw();
  } }, el("strong", { text: t(`retention.preset_${key}`) }), el("small", { text: t(`retention.preset_${key}_help`) }));
  const presets = el("div", { class: "presets" },
    RETENTION_PRESETS.map(([key, values]) => preset(key, () => {
      forever = false;
      Object.assign(policy, values);
      for (const [name, input] of Object.entries(inputs)) input.value = policy[name];
    })),
    preset("forever", () => (forever = true)));
  const grid = el("div", { class: "grid-fields" });
  for (const name of RETENTION_COUNTS) {
    inputs[name] = numberInput(policy[name], 0, 100000, { oninput: (e) => {
      policy[name] = Number(e.target.value) || 0;
      redraw();
    } });
    grid.append(named(`retention.${name}`, field(t(`retention.${name}`), inputs[name])));
  }
  inputs.keep_within = textInput(policy.keep_within, { placeholder: "1y6m", class: "mono", oninput: (e) => {
    policy.keep_within = e.target.value.trim();
    redraw();
  } });
  // A row of its own: its name and help are longer than a count's.
  grid.append(named("retention.keep_within", field(t("retention.keep_within"), inputs.keep_within, t("retention.keep_within_help"), true)));
  box.append(presets, grid, foreverNote, timeline, actual);
  redraw();
  if (snapshots) {
    actual.append(loading(1, t("message.loading")));
    snapshots.then((read) => {
      times = read;
      if (times) redraw();
      else clear(actual);
    });
  }
  box.value = () => ({ ...policy });
  box.forever = () => forever;
  return box;
}

// A policy in a few words.
function describeRetention(policy, forget) {
  if (!forget || keepsAll(policy)) return t("retention.everything");
  const parts = RETENTION_COUNTS.filter((n) => Number(policy[n])).map((n) => t(`retention.short_${n}`, { n: policy[n] }));
  if (policy.keep_within) parts.push(t("retention.short_within", { within: policy.keep_within }));
  return parts.join(" · ");
}
