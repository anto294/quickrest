"use strict";

// The restic console of a plan (advanced mode): a command typed on a line, run on one of the
// plan's repositories as an operation, its output shown as it comes. Only what the core lets
// through runs (src/console.rs): commands that read the repository, unlock, and a few that
// change it (tag, forget, prune, repair), these after the password (and one-time code) is
// entered again, each time. No shell: the line is split into words here, and the words
// are sent as a list.

// ---------------------------
//   Settings
// ---------------------------

// How often the output of a running command is read.
const CONSOLE_POLL_MS = 1000;
// The commands typed in this page, kept for the arrow keys.
const CONSOLE_HISTORY = [];
// The most lines the output pane keeps.
const CONSOLE_LINES = 2000;

// ---------------------------
//   Words
// ---------------------------

// The words of a line: split on spaces, with "..." and '...' keeping spaces in a word and
// a backslash keeping the next character. null when a quote is left open.
function consoleWords(line) {
  const words = [];
  let word = "";
  let quote = "";
  let started = false;
  for (let i = 0; i < line.length; i += 1) {
    const c = line[i];
    if (c === "\\" && quote !== "'" && i + 1 < line.length) {
      word += line[i + 1];
      i += 1;
      started = true;
    } else if (quote) {
      if (c === quote) quote = "";
      else word += c;
    } else if (c === "\"" || c === "'") {
      quote = c;
      started = true;
    } else if (/\s/.test(c)) {
      if (started) words.push(word);
      word = "";
      started = false;
    } else {
      word += c;
      started = true;
    }
  }
  if (quote) return null;
  if (started) words.push(word);
  return words;
}

// ---------------------------
//   Dialog
// ---------------------------

// Open the console on a plan's repositories (its main one first).
function resticConsole(plan) {
  const repos = STATE.config.repos.filter((r) => r.plan === plan.id).sort((a, b) => (a.id === plan.id ? -1 : b.id === plan.id ? 1 : 0));
  const repoSelect = select(repos.map((r) => [r.id, r.id === plan.id ? `${t("plan.main_repo")} · ${r.url}` : `${t("plan.replica")} · ${r.url}`]), plan.id, { "aria-label": t("console.repository") });
  const output = el("pre", { class: "console-output", role: "log", "aria-live": "polite" });
  const input = textInput("", { class: "mono", placeholder: "snapshots --latest 3", autocomplete: "off", spellcheck: "false", "aria-label": t("console.command") });
  const run = button(t("console.run"), () => start(), "", "play");
  const stop = button(t("action.cancel"), () => cancel(), "secondary", "close");
  stop.hidden = true;
  let running = null;
  let timer = 0;
  let closed = false;
  let back = CONSOLE_HISTORY.length;
  // Lines in the output: one node each, the oldest dropped past CONSOLE_LINES.
  const write = (text, kind = "") => {
    output.append(el("span", { class: `console-line ${kind}`, text: `${text}\n` }));
    while (output.childNodes.length > CONSOLE_LINES) output.firstChild.remove();
    output.scrollTop = output.scrollHeight;
  };
  const busy = (on) => {
    input.disabled = run.disabled = repoSelect.disabled = on;
    stop.hidden = !on;
    if (!on) input.focus();
  };
  // Show the lines of the operation not shown yet; when it ended, how it ended. The log
  // keeps only its last lines, and the summary counts those dropped (log_dropped), so
  // next is the place in the whole output of the next line to show: null until the
  // command line is found (what restic wrote comes after it).
  let next = null;
  const follow = async () => {
    const answer = await api("GET", `/api/v1/operations/${running}`);
    // Closed while the server answered: nothing is followed any more.
    if (closed) return;
    if (!answer.ok) {
      write(errorText(answer.data), "bad");
      finish();
      return;
    }
    const op = answer.data;
    const log = op.log || [];
    const dropped = (op.summary && op.summary.log_dropped) || 0;
    if (next === null) {
      const at = log.findIndex((l) => l.startsWith("$ restic "));
      if (at >= 0) next = dropped + at + 1;
      // The command line itself was dropped already: everything kept is output.
      else if (dropped > 0) next = 0;
    }
    if (next !== null) {
      if (next < dropped) {
        write(t("console.skipped", { count: dropped - next }), "muted");
        next = dropped;
      }
      for (const line of log.slice(next - dropped)) write(line);
      next = dropped + log.length;
    }
    if (["success", "warning"].includes(op.status)) {
      finish();
    } else if (["failed", "cancelled", "interrupted"].includes(op.status)) {
      write(op.error_code ? t(`error.${op.error_code}`) : t(`status.${op.status}`), "bad");
      finish();
    } else {
      timer = setTimeout(follow, CONSOLE_POLL_MS);
    }
  };
  const finish = () => {
    clearTimeout(timer);
    running = null;
    busy(false);
  };
  // A command that changes the repository: the password (and code) asked under the line,
  // then the command sent again to the path the gateway checks them on. Never kept.
  const confirm = el("div", { class: "console-confirm stack" });
  confirm.hidden = true;
  const ask = (words) => {
    const box = reauthBox();
    const problem = el("p", { class: "error", role: "alert" });
    const go_ = button(t("console.confirm_run"), async () => {
      go_.disabled = true;
      const answer = await api("POST", `/api/v1/plans/${plan.id}/command/write`, { repo: repoSelect.value, args: words }, box.headers());
      go_.disabled = false;
      if (!answer.ok && ["reauth_wrong", "reauth_required", "reauth_sso", "too_many_attempts"].includes(answer.data.error)) {
        problem.textContent = errorText(answer.data);
        return;
      }
      clear(confirm).hidden = true;
      started(answer);
    }, "danger", "key");
    const back_ = button(t("action.cancel"), () => {
      clear(confirm).hidden = true;
      write(t("console.not_run"), "muted");
      busy(false);
    }, "secondary");
    box.addEventListener("keydown", (event) => {
      if (event.key === "Enter") {
        event.preventDefault();
        go_.click();
      }
    });
    clear(confirm).append(banner("warning", t("console.writes")), box, problem, el("div", { class: "actions" }, back_, go_));
    confirm.hidden = false;
    // Nothing runs yet: the stop button of the line has nothing to stop.
    stop.hidden = true;
    box.first().focus();
  };
  // The answer to a command sent: follow the operation, or say why it did not start.
  const started = (answer) => {
    if (!answer.ok) {
      write(errorText(answer.data), "bad");
      busy(false);
      return;
    }
    running = answer.data.id;
    next = null;
    follow();
  };
  const start = async () => {
    const words = consoleWords(input.value.trim());
    if (words === null) {
      write(t("console.open_quote"), "bad");
      return;
    }
    if (!words.length) return;
    CONSOLE_HISTORY.push(input.value.trim());
    back = CONSOLE_HISTORY.length;
    write(`$ restic ${words.filter((w, i) => i || w !== "restic").join(" ")}`, "prompt");
    input.value = "";
    busy(true);
    const answer = await api("POST", `/api/v1/plans/${plan.id}/command`, { repo: repoSelect.value, args: words });
    if (!answer.ok && answer.data.error === "reauth_required") ask(words);
    else started(answer);
  };
  const cancel = async () => {
    if (running) await api("POST", `/api/v1/operations/${running}/cancel`);
  };
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      start();
    } else if (event.key === "ArrowUp" && back > 0) {
      event.preventDefault();
      back -= 1;
      input.value = CONSOLE_HISTORY[back];
    } else if (event.key === "ArrowDown" && back < CONSOLE_HISTORY.length) {
      event.preventDefault();
      back += 1;
      input.value = CONSOLE_HISTORY[back] || "";
    }
  });
  write(t("console.welcome"), "muted");
  const body = el("div", { class: "stack" },
    repos.length > 1 ? field(t("console.repository"), repoSelect) : null,
    output,
    el("div", { class: "console-line-input" }, el("span", { class: "mono muted", text: "restic" }), input, run, stop),
    confirm,
    el("p", { class: "muted small", text: t("console.help") }));
  // Closing stops following; a running command goes on, in Activity.
  openDialog(t("console.title", { name: plan.name }), body, () => {
    closed = true;
    clearTimeout(timer);
  });
  input.focus();
}
