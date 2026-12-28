"use strict";

// The schedule picker: off, every day, every week, every month, custom, or a cron
// expression typed. It reads an expression back into its mode when it can, always shows
// the schedule in plain words and its next five runs (the core computes them: the same
// parser the scheduler uses, with L for the last day and day#n for the n-th weekday).

// ---------------------------
//   Constants
// ---------------------------

// The days of the week as cron numbers, Monday first, and their keys.
const WEEKDAYS = [[1, "mon"], [2, "tue"], [3, "wed"], [4, "thu"], [5, "fri"], [6, "sat"], [0, "sun"]];
// What "every N" offers.
const EVERY_HOURS = [1, 2, 3, 4, 6, 8, 12];
const EVERY_MINUTES = [5, 10, 15, 20, 30];

// ---------------------------
//   Reading an expression
// ---------------------------

// A number from 0 to max, or NaN.
function cronNumber(text, max) {
  return /^\d{1,2}$/.test(text) && Number(text) <= max ? Number(text) : NaN;
}

// Whether "*/n" is every n of a whole: only when n divides it. "*/45" runs at minute 0 and at
// minute 45, which no "every 45 minutes" says.
function evenSteps(n, whole) {
  return n > 0 && n < whole && whole % n === 0;
}

// The picker's state of an expression, or { mode: "cron" } when it has no simpler form.
function parseSchedule(expression) {
  const text = (expression || "").trim().replace(/\s+/g, " ");
  if (!text) return { mode: "off" };
  const macros = { "@daily": "0 0 * * *", "@midnight": "0 0 * * *", "@weekly": "0 0 * * 0", "@monthly": "0 0 1 * *", "@hourly": "0 * * * *" };
  const parts = (macros[text.toLowerCase()] || text).split(" ");
  const raw = { mode: "cron", cron: text };
  if (parts.length !== 5 || parts[3] !== "*") return raw;
  const [m, h, dom, , dow] = parts;
  const minute = cronNumber(m, 59);
  // Every N minutes, all day or within hours a-b.
  const everyMinutes = /^\*\/(\d+)$/.exec(m);
  if (everyMinutes && evenSteps(Number(everyMinutes[1]), 60) && dom === "*" && dow === "*") {
    const span = /^(\d+)-(\d+)$/.exec(h);
    if (h === "*") return { mode: "custom", kind: "minutes", every: Number(everyMinutes[1]), from: 0, to: 23 };
    if (span && Number(span[1]) <= Number(span[2]) && Number(span[2]) < 24) return { mode: "custom", kind: "minutes", every: Number(everyMinutes[1]), from: Number(span[1]), to: Number(span[2]) };
    return raw;
  }
  if (Number.isNaN(minute)) return raw;
  // Every N hours.
  const everyHours = /^\*\/(\d+)$/.exec(h);
  if (everyHours && evenSteps(Number(everyHours[1]), 24) && dom === "*" && dow === "*") return { mode: "custom", kind: "hours", every: Number(everyHours[1]), minute };
  if (h === "*" && dom === "*" && dow === "*") return { mode: "custom", kind: "hours", every: 1, minute };
  const hours = h.split(",").map((x) => cronNumber(x, 23));
  if (hours.some(Number.isNaN)) return raw;
  if (dom === "*" && dow === "*") return { mode: "daily", hours, minute };
  const nth = /^([0-7])#([1-5])$/.exec(dow);
  if (dom === "*" && nth && hours.length === 1) return { mode: "custom", kind: "nth", weekday: Number(nth[1]) % 7, nth: Number(nth[2]), hour: hours[0], minute };
  if (dom === "*" && hours.length === 1) {
    const days = dow.split(",").map((x) => cronNumber(x, 7));
    if (days.some(Number.isNaN)) return raw;
    // Sunday is 0 and 7: once, or six days would be told as seven.
    return { mode: "weekly", days: [...new Set(days.map((d) => d % 7))], hour: hours[0], minute };
  }
  if (dow === "*" && hours.length === 1) {
    if (dom.toUpperCase() === "L") return { mode: "monthly", day: "last", hour: hours[0], minute };
    const n = cronNumber(dom, 31);
    if (n >= 1) return { mode: "monthly", day: n === 1 ? "first" : String(n), hour: hours[0], minute };
  }
  return raw;
}

// ---------------------------
//   Writing an expression
// ---------------------------

// The expression of a picker state ("" for off).
function scheduleCron(state) {
  switch (state.mode) {
    case "off":
      return "";
    case "daily":
      return `${state.minute} ${[...new Set(state.hours)].sort((a, b) => a - b).join(",")} * * *`;
    case "weekly":
      return `${state.minute} ${state.hour} * * ${[...state.days].sort((a, b) => a - b).join(",")}`;
    case "monthly": {
      const dom = state.day === "last" ? "L" : state.day === "first" ? "1" : state.day;
      return `${state.minute} ${state.hour} ${dom} * *`;
    }
    case "custom":
      if (state.kind === "minutes") return state.from === 0 && state.to === 23 ? `*/${state.every} * * * *` : `*/${state.every} ${state.from}-${state.to} * * *`;
      if (state.kind === "hours") return state.every === 1 ? `${state.minute} * * * *` : `${state.minute} */${state.every} * * *`;
      return `${state.minute} ${state.hour} * * ${state.weekday}#${state.nth}`;
    default:
      return state.cron || "";
  }
}

// ---------------------------
//   In words
// ---------------------------

// A time of day, local style.
function clock(hour, minute) {
  return new Date(2000, 0, 1, hour, minute).toLocaleTimeString(I18N.locale, { hour: "2-digit", minute: "2-digit" });
}

// The name of a weekday (cron number), long.
function weekdayName(number) {
  // 2000-01-02 was a Sunday.
  return new Date(2000, 0, 2 + number).toLocaleDateString(I18N.locale, { weekday: "long" });
}

// A schedule in plain words.
function describeSchedule(expression) {
  const state = parseSchedule(expression);
  switch (state.mode) {
    case "off":
      return t("schedule.never");
    case "daily":
      return t("schedule.text_daily", { times: state.hours.map((h) => clock(h, state.minute)).join(", ") });
    case "weekly":
      return state.days.length === 7
        ? t("schedule.text_daily", { times: clock(state.hour, state.minute) })
        : t("schedule.text_weekly", { days: WEEKDAYS.filter(([n]) => state.days.includes(n)).map(([n]) => weekdayName(n)).join(", "), time: clock(state.hour, state.minute) });
    case "monthly":
      if (state.day === "last") return t("schedule.text_last_day", { time: clock(state.hour, state.minute) });
      if (state.day === "first") return t("schedule.text_first_day", { time: clock(state.hour, state.minute) });
      return t("schedule.text_monthly", { day: state.day, time: clock(state.hour, state.minute) });
    case "custom":
      if (state.kind === "minutes") {
        return state.from === 0 && state.to === 23
          ? t("schedule.text_every_minutes", { n: state.every })
          : t("schedule.text_every_minutes_window", { n: state.every, from: clock(state.from, 0), to: clock(state.to, 59) });
      }
      if (state.kind === "hours") return t("schedule.text_every_hours", { n: state.every, minute: String(state.minute).padStart(2, "0") });
      return t("schedule.text_nth", { nth: t(`schedule.nth_${state.nth}`), day: weekdayName(state.weekday), time: clock(state.hour, state.minute) });
    default:
      return t("schedule.text_cron", { cron: state.cron });
  }
}

// ---------------------------
//   The picker
// ---------------------------

// Two drop-down lists, hour and minute (minute omitted when minute is null); onchange gets [hour, minute].
function timeInput(hour, minute, onchange) {
  const pad = (n) => String(n).padStart(2, "0");
  const hours = select(Array.from({ length: 24 }, (_, h) => [h, pad(h)]), hour, { "aria-label": t("schedule.hour") });
  const minutes = minute === null ? null : select(Array.from({ length: 60 }, (_, m) => [m, pad(m)]), minute, { "aria-label": t("schedule.minute") });
  const send = () => onchange([Number(hours.value), minutes ? Number(minutes.value) : null]);
  hours.addEventListener("change", send);
  if (minutes) minutes.addEventListener("change", send);
  return el("div", { class: "time-input" }, hours, minutes ? [el("span", { "aria-hidden": "true", text: ":" }), minutes] : null);
}

// A minute of the hour as a drop-down list; onchange gets the number.
function minuteInput(minute, onchange) {
  const list = select(Array.from({ length: 60 }, (_, m) => [m, String(m).padStart(2, "0")]), minute, { "aria-label": t("schedule.minute") });
  list.addEventListener("change", () => onchange(Number(list.value)));
  return el("div", { class: "time-input" }, list);
}

// A schedule picker for an expression; allowOff offers "off". The node's value() gives the expression.
function schedulePicker(expression, allowOff = true, onchange = null) {
  let state = parseSchedule(expression);
  if (state.mode === "off" && !allowOff) state = { mode: "daily", hours: [3], minute: 0 };
  const defaults = {
    off: { mode: "off" },
    daily: { mode: "daily", hours: [3], minute: 0 },
    weekly: { mode: "weekly", days: [1], hour: 3, minute: 0 },
    monthly: { mode: "monthly", day: "first", hour: 3, minute: 0 },
    custom: { mode: "custom", kind: "hours", every: 6, minute: 0 },
    cron: { mode: "cron", cron: expression || "0 3 * * *" },
  };
  const box = el("div", { class: "schedule" });
  const modes = el("div");
  const body = el("div", { class: "schedule-body" });
  const words = el("p", { class: "schedule-words" });
  const runs = el("ul", { class: "schedule-runs" });
  let timer = 0;
  const changed = () => {
    const cron = scheduleCron(state);
    words.textContent = describeSchedule(cron);
    clearTimeout(timer);
    timer = setTimeout(() => nextRuns(cron, runs), 250);
    if (onchange) onchange(cron);
  };
  const draw = () => {
    clear(body);
    if (state.mode === "daily") {
      // One minute for every hour (a single cron line): the first row sets it, the others add hours.
      const rows = el("div", { class: "time-rows" });
      state.hours.forEach((hour, index) => {
        const remove = index ? iconButton("close", t("schedule.remove_time"), () => {
          state.hours = state.hours.filter((_, i) => i !== index);
          draw();
          changed();
        }) : null;
        rows.append(el("div", { class: "time-row" }, timeInput(hour, index ? null : state.minute, ([h, m]) => {
          state.hours = state.hours.map((x, i) => (i === index ? h : x));
          if (m !== null) {
            state.minute = m;
            draw();
          }
          changed();
        }), index ? el("span", { class: "muted small", text: `:${String(state.minute).padStart(2, "0")}` }) : null, remove));
      });
      const free = Array.from({ length: 24 }, (_, h) => h).filter((h) => !state.hours.includes(h));
      body.append(
        field(t("schedule.times"), rows, t("schedule.times_help"), true),
        free.length ? el("div", { class: "actions start" }, button(t("schedule.add_time"), () => {
          const last = state.hours[state.hours.length - 1];
          state.hours = [...state.hours, free.find((h) => h > last) ?? free[0]];
          draw();
          changed();
        }, "secondary small", "plus")) : "",
      );
    } else if (state.mode === "weekly") {
      const days = new Set(state.days);
      body.append(
        field(t("schedule.days"), chips(WEEKDAYS.map(([n, key]) => [n, t(`schedule.day_${key}`)]), days, (set) => {
          state.days = set.size ? [...set] : [state.days[0]];
          if (!set.size) draw();
          changed();
        }), "", true),
        field(t("schedule.time"), timeInput(state.hour, state.minute, ([h, m]) => {
          state.hour = h;
          state.minute = m;
          changed();
        })),
      );
    } else if (state.mode === "monthly") {
      const days = [["first", t("schedule.first_day")], ["last", t("schedule.last_day")], ...Array.from({ length: 30 }, (_, i) => [String(i + 2), String(i + 2)])];
      body.append(
        field(t("schedule.day_of_month"), select(days, state.day, { onchange: (e) => {
          state.day = e.target.value;
          changed();
        } }), t("schedule.day_of_month_help")),
        field(t("schedule.time"), timeInput(state.hour, state.minute, ([h, m]) => {
          state.hour = h;
          state.minute = m;
          changed();
        })),
      );
    } else if (state.mode === "custom") {
      const kinds = [["hours", t("schedule.every_hours")], ["minutes", t("schedule.every_minutes")], ["nth", t("schedule.nth_weekday")]];
      body.append(field(t("schedule.repeat"), select(kinds, state.kind, { onchange: (e) => {
        state = e.target.value === "hours" ? { mode: "custom", kind: "hours", every: 6, minute: 0 }
          : e.target.value === "minutes" ? { mode: "custom", kind: "minutes", every: 30, from: 0, to: 23 }
            : { mode: "custom", kind: "nth", weekday: 1, nth: 1, hour: 3, minute: 0 };
        draw();
        changed();
      } })));
      if (state.kind === "hours") {
        body.append(
          field(t("schedule.every"), select(EVERY_HOURS.map((n) => [n, t("schedule.n_hours", { n })]), state.every, { onchange: (e) => {
            state.every = Number(e.target.value);
            changed();
          } })),
          field(t("schedule.minute"), minuteInput(state.minute, (m) => {
            state.minute = m;
            changed();
          })),
        );
      } else if (state.kind === "minutes") {
        const hours = Array.from({ length: 24 }, (_, h) => [h, clock(h, 0)]);
        // One typed as cron and not offered (every 2 minutes) is in the list too.
        const steps = [...new Set([...EVERY_MINUTES, state.every])].sort((a, b) => a - b);
        body.append(
          field(t("schedule.every"), select(steps.map((n) => [n, t("schedule.n_minutes", { n })]), state.every, { onchange: (e) => {
            state.every = Number(e.target.value);
            changed();
          } })),
          field(t("schedule.from"), select(hours, state.from, { onchange: (e) => {
            state.from = Math.min(Number(e.target.value), state.to);
            changed();
          } })),
          field(t("schedule.to"), select(hours.map(([h]) => [h, clock(h, 59)]), state.to, { onchange: (e) => {
            state.to = Math.max(Number(e.target.value), state.from);
            changed();
          } })),
        );
      } else {
        body.append(
          field(t("schedule.which"), select([1, 2, 3, 4, 5].map((n) => [n, t(`schedule.nth_${n}`)]), state.nth, { onchange: (e) => {
            state.nth = Number(e.target.value);
            changed();
          } })),
          field(t("schedule.weekday"), select(WEEKDAYS.map(([n]) => [n, weekdayName(n)]), state.weekday, { onchange: (e) => {
            state.weekday = Number(e.target.value);
            changed();
          } })),
          field(t("schedule.time"), timeInput(state.hour, state.minute, ([h, m]) => {
            state.hour = h;
            state.minute = m;
            changed();
          })),
        );
      }
    } else if (state.mode === "cron") {
      body.append(field(t("schedule.cron"), textInput(state.cron, { class: "mono", placeholder: "0 3 * * *", oninput: (e) => {
        state.cron = e.target.value;
        changed();
      } }), t("schedule.cron_help"), true));
    }
  };
  // Basic mode offers custom and cron only to a schedule that already is one.
  const list = [["daily", t("schedule.mode_daily")], ["weekly", t("schedule.mode_weekly")], ["monthly", t("schedule.mode_monthly")], ["custom", t("schedule.mode_custom")], ["cron", t("schedule.mode_cron")]]
    .filter(([mode]) => !["custom", "cron"].includes(mode) || shownOption(state.mode !== mode));
  if (allowOff) list.unshift(["off", t("schedule.mode_off")]);
  modes.append(segmented(list, state.mode, (mode) => {
    state = mode === "cron" ? { mode: "cron", cron: scheduleCron(state) || defaults.cron.cron } : { ...defaults[mode] };
    draw();
    changed();
  }));
  box.append(modes, body, el("div", { class: "schedule-preview" }, words, runs, zoneNote()));
  draw();
  changed();
  box.value = () => scheduleCron(state);
  return box;
}

// Under the next runs of a schedule: whose time it goes by. In a browser of another time zone the runs are
// in that one, and a container is often in none: how to give it one.
function zoneNote() {
  const [zone, mine] = [zoneText(), otherZone()];
  if (!zone) return null;
  const name = mine && inContainer() ? new Intl.DateTimeFormat().resolvedOptions().timeZone : "";
  return el("small", { class: "muted", text: [
    mine ? t("schedule.zone_other", { zone, mine }) : t("dashboard.zone", { zone }),
    name ? t("schedule.zone_container", { name }) : "",
  ].filter(Boolean).join(" ") });
}

// Fill list with the next runs of an expression, or its error. The answer for an expression
// changed meanwhile is not shown.
async function nextRuns(cron, list) {
  clear(list);
  list.dataset.cron = cron;
  if (!cron) return;
  const answer = await api("GET", `/api/v1/cron?expr=${encodeURIComponent(cron)}`);
  if (list.dataset.cron !== cron) return;
  clear(list);
  if (!answer.ok) {
    list.append(el("li", { class: "error", text: t(`error.${answer.data.error}`, answer.data.params || {}) }));
    return;
  }
  for (const run of answer.data.runs) list.append(el("li", { text: when(run) }));
}
