"use strict";

// Report: how each plan kept its recovery point objective over a period, with its backups,
// restore tests, checks, copies and retention; for an audit, as a page to print (or save as
// PDF), a CSV file or the JSON the API gives.

// The periods offered, in days.
const REPORT_PERIODS = [7, 30, 90, 180, 365];

// ---------------------------
//   Cells
// ---------------------------

// A share in percent, one decimal below 100.
function shareText(value) {
  if (typeof value !== "number") return "—";
  return `${value >= 99.95 ? "100" : value.toLocaleString(I18N.locale, { maximumFractionDigits: 1 })}%`;
}

// Good and failed counts: "12" or "12 · 1 failed".
function outcomeText(counts) {
  const good = number(counts.good);
  return counts.failed ? `${good} · ${t("report.failed_count", { count: counts.failed })}` : good;
}

// The copies of a plan in words: how many, how many away from this machine, append-only, behind.
function planCopiesText(copies) {
  const away = copies.filter((c) => c.offsite).length;
  const locked = copies.filter((c) => c.append_only).length;
  const behind = copies.filter((c) => c.behind).length;
  return [
    t("report.copies", { count: copies.length }),
    away ? t("report.offsite", { count: away }) : t("report.no_offsite"),
    locked ? t("report.append_only", { count: locked }) : null,
    behind ? t("report.copies_behind", { count: behind }) : null,
  ].filter(Boolean).join(" · ");
}

// The share of the period a plan kept its objective: a short bar and the figure, green from
// 99%, amber from 90%, red below.
function shareCell(value) {
  if (typeof value !== "number") return el("td", { class: "muted", text: "—" });
  const tone = value >= 99 ? "ok" : value >= 90 ? "warn" : "bad";
  const fill = el("i", { class: `fill-${tone}` });
  fill.style.width = `${Math.max(2, Math.min(100, value)).toFixed(1)}%`;
  return el("td", {}, el("span", { class: "share" }, el("span", { class: "share-bar", "aria-hidden": "true" }, fill), el("span", { class: "num", text: shareText(value) })));
}

// Restore tests or checks in one line: how many went well (and failed), then when the last
// good one was; a dash when none ran, its words in a tooltip.
function outcomeCell(counts) {
  if (!counts.good && !counts.failed) return el("td", { class: "muted", title: t("report.none_yet"), text: "—" });
  const last = counts.last_good ? ` · ${relative(counts.last_good)}` : "";
  return el("td", { class: counts.failed ? "warn-text" : "", title: counts.last_good ? t("report.last_good", { time: when(counts.last_good) }) : "", text: `${outcomeText(counts)}${last}` });
}

// Whether a plan keeps its objective now, as a badge.
function objectiveBadge(plan) {
  if (!plan.rpo_hours) return null;
  if (plan.met === null) return el("span", { class: "badge", text: t("report.not_measured") });
  return el("span", { class: `badge ${plan.met ? "ok" : "bad"}`, text: t(plan.met ? "report.met" : "report.missed") });
}

// ---------------------------
//   Files
// ---------------------------

// The report as a CSV file: one row per plan.
function exportReport(report) {
  const iso = (seconds) => (seconds ? new Date(seconds * 1000).toISOString() : "");
  const hours = (seconds) => (typeof seconds === "number" ? (seconds / 3600).toFixed(1) : "");
  const head = ["plan", "enabled", "rpo_hours", "met_now", "within_objective_percent", "breaches", "worst_gap_hours", "last_recovery_point", "backups_good", "backups_failed", "restore_tests_good", "restore_tests_failed", "last_restore_test", "checks_good", "checks_failed", "last_check", "copies", "offsite_copies", "append_only_copies", "retention", "copies_behind"];
  const rows = report.plans.map((p) => [
    p.name, p.enabled, p.rpo_hours, p.met ?? "", typeof p.percent === "number" ? p.percent.toFixed(2) : "", p.breaches, hours(p.worst_gap), iso(p.last_point),
    p.backups.good, p.backups.failed, p.restore_tests.good, p.restore_tests.failed, iso(p.restore_tests.last_good),
    p.checks.good, p.checks.failed, iso(p.checks.last_good),
    p.copies.length, p.copies.filter((c) => c.offsite).length, p.copies.filter((c) => c.append_only).length,
    describeRetention(p.retention, p.forget), p.copies.filter((c) => c.behind).length,
  ]);
  saveFile(csvText([head, ...rows]), datedName(`quickrest-report-${report.days}d`, "csv"), "text/csv");
}

// Print the report alone (the browser saves it as PDF too).
function printReport() {
  document.body.classList.add("print-view");
  const done = () => {
    document.body.classList.remove("print-view");
    window.removeEventListener("afterprint", done);
  };
  window.addEventListener("afterprint", done);
  window.print();
}

// ---------------------------
//   View
// ---------------------------

VIEWS.report = async (view) => {
  const days = Number(STATE.route.id) || 30;
  const period = select(REPORT_PERIODS.map((n) => [n, t("report.days", { count: n })]), days, { onchange: (e) => go(`report/${e.target.value}`), "aria-label": t("report.period") });
  const answer = await api("GET", `/api/v1/report?days=${days}`);
  // Another page was drawn meanwhile: its title and its buttons are not this one's to change.
  if (!view.isConnected) return;
  if (!answer.ok) {
    setHeader(t("nav.report"));
    view.append(el("p", { class: "error", text: errorText(answer.data) }));
    return;
  }
  const report = answer.data;
  setHeader(t("nav.report"), null,
    period,
    button(t("action.export_csv"), () => exportReport(report), "secondary", "download"),
    button(t("action.export_json"), () => saveFile(`${JSON.stringify(report, null, 2)}\n`, datedName(`quickrest-report-${report.days}d`, "json"), "application/json"), "secondary", "download"),
    button(t("action.print"), printReport, "", "print"));
  const totals = report.totals;
  view.append(card(t("report.title", { days: report.days }), null,
    el("p", { class: "muted report-intro", text: t("report.intro") }),
    facts([
      [t("report.instance"), report.instance || "—"],
      [t("report.period"), `${when(report.from)} – ${when(report.to)}`],
      [t("report.generated"), `${when(report.generated)} · QuickRest ${report.version}`],
      [t("report.plans"), number(totals.plans)],
      [t("report.with_objective"), number(totals.with_objective)],
      [t("report.meeting"), totals.with_objective ? `${number(totals.meeting)} / ${number(totals.with_objective)}` : "—"],
      [t("report.average"), shareText(totals.average_percent)],
      [t("report.encryption"), t("report.encryption_text")],
    ])));
  if (!report.plans.length) {
    view.append(card(null, null, empty("plans", t("plan.none"))));
    return;
  }
  const head = ["report.plan", "report.objective", "report.within", "report.breaches", "report.worst_gap", "report.last_point", "report.backups", "report.restore_tests", "report.checks", "report.protection", "plan.retention"]
    .map((key) => el("th", { text: t(key) }));
  const rows = report.plans.map((p) => el("tr", {},
    el("td", {}, el("strong", { text: p.name }), p.enabled ? null : el("small", { class: "muted block", text: t("plan.paused_short") })),
    el("td", {}, el("span", { class: "block", text: rpoText(p.rpo_hours) }), objectiveBadge(p)),
    shareCell(p.percent),
    el("td", { class: p.rpo_hours && p.breaches ? "bad" : "", text: p.rpo_hours ? number(p.breaches) : "—" }),
    el("td", { text: p.worst_gap ? duration(p.worst_gap) : "—" }),
    el("td", { title: when(p.last_point), text: p.last_point ? relative(p.last_point) : t("plan.never_run") }),
    el("td", { text: outcomeText(p.backups) }),
    outcomeCell(p.restore_tests),
    outcomeCell(p.checks),
    el("td", { class: p.copies.some((c) => c.behind) ? "warn-text" : "", text: planCopiesText(p.copies) }),
    el("td", { text: describeRetention(p.retention, p.forget) })));
  view.append(card(t("report.by_plan"), null,
    stickyHead(el("table", { class: "list report-table" }, el("thead", {}, el("tr", {}, head)), el("tbody", {}, rows))),
    el("p", { class: "muted small", text: t("report.how") })));
};
