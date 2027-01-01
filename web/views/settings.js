"use strict";

// Settings, in tabs with icons: general (operations at once, notifications, the
// environment), the login (password, second factor), the keys (the global key, the
// recovery kit) and the backup of quickrest itself (copies on this machine, a sealed file
// to take away or bring in, a configuration brought back from a repository). Each setting is one
// row: what it is on the left, its control on the right; notifications open in the side
// panel. Everything that shows or changes a key asks for the password (and the code, when
// the second factor is on) again: the gateway checks them before the core sees the request.

// ---------------------------
//   Constants
// ---------------------------

// The notification services: [format, label].
const NOTIFY_SERVICES = [["ntfy", "ntfy"], ["gotify", "Gotify"], ["discord", "Discord"], ["slack", "Slack"], ["telegram", "Telegram"], ["json", "Webhook (JSON)"], ["email", "Email"]];
// The address of a Telegram bot's sendMessage, before its token and after it.
const TELEGRAM_API = ["https://api.telegram.org/bot", "/sendMessage?chat_id="];
// Seconds to read the warning before the global key can be changed.
const KEY_CHANGE_WAIT = 10;
// The phrase the core wants typed to change a global key that is set (keys.rs CHANGE_PHRASE).
const KEY_CHANGE_PHRASE = "CHANGE THE GLOBAL KEY";

// ---------------------------
//   Layout
// ---------------------------

// One setting: its name and what it does, then its control.
function settingRow(label, help, control, name = "") {
  const id = `s${Math.random().toString(36).slice(2, 9)}`;
  const row = el("div", { class: "setting-row" },
    el("div", { class: "setting-text" }, el("span", { class: "setting-label", id, text: label }), help ? el("small", { class: "muted", text: help }) : null),
    el("div", { class: "setting-control" }, control, el("small", { class: "field-error", role: "alert" })));
  if (name) row.dataset.field = name;
  // A control with no name of its own has the row's, for who does not see that they are side by side.
  for (const node of row.querySelectorAll("input, select, textarea")) if (!node.labels?.length && !node.hasAttribute("aria-label")) node.setAttribute("aria-labelledby", id);
  return row;
}

// A switch as the control of a row, alone on the right as every other: its name is the row's.
function rowSwitch(name, checked) {
  const node = toggle("", checked);
  node.input.setAttribute("aria-label", name);
  node.querySelector(".toggle-text").remove();
  return node;
}

// A group of settings under a title with an icon.
function settingGroup(iconName, title, ...rows) {
  return el("section", { class: "setting-group" }, el("h3", {}, icon(iconName), el("span", { text: title })), ...rows);
}

// Controls side by side.
function inline(...nodes) {
  return el("div", { class: "inline-fields" }, ...nodes);
}

// ---------------------------
//   Re-authentication
// ---------------------------

// How often the page asks whether the sign-in again at the provider is done (ms), and for how long.
const SSO_CHECK_EVERY = 1500;
const SSO_CHECK_FOR = 10 * 60 * 1000;

// For a person of single sign-on: a button that opens the provider in a window of its own
// to sign in again, and a line that says when it is done (the session may then do
// protected operations for a few minutes). The page cannot watch that window (it is of
// another site): it asks the gateway instead. headers() asks the gateway to check.
function ssoReauthBox(askReason = true) {
  const status = el("span", { class: "muted small", role: "status" });
  let timer = null;
  const fresh = async () => {
    const answer = await api("GET", "/api/v1/auth");
    return answer.ok && answer.data.fresh === true;
  };
  const done = () => {
    clearInterval(timer);
    status.textContent = t("reauth.sso_done");
    status.className = "ok small";
    again.hidden = true;
  };
  const again = button(t("action.sign_in_again"), () => {
    const popup = window.open("/login/oidc?reauth=1", "quickrest-sso", "popup,width=520,height=700");
    if (!popup) {
      status.textContent = t("reauth.sso_blocked");
      return;
    }
    status.textContent = t("reauth.sso_waiting");
    const started = Date.now();
    clearInterval(timer);
    timer = setInterval(async () => {
      if (!box.isConnected || Date.now() - started > SSO_CHECK_FOR) {
        clearInterval(timer);
        if (box.isConnected) status.textContent = t("reauth.sso_not_done");
        return;
      }
      if (await fresh()) done();
    }, SSO_CHECK_EVERY);
  }, "secondary", "people");
  const name = STATE.auth?.sso?.name || t("login.sso");
  const reason = askReason ? approvalReasonField() : null;
  const box = el("div", { class: "stack reauth" },
    reason,
    el("p", { class: "muted small", text: t("reauth.sso_help", { name }) }),
    el("div", { class: "inline-fields sso-test" }, again, status));
  fresh().then((yes) => yes && done());
  box.headers = () => ({ "X-Reauth-Sso": "1", ...(reason ? reason.header() : {}) });
  box.first = () => again;
  return box;
}

// The password field, and the code field when the second factor is on; headers() gives
// them, percent-encoded (a header carries ASCII only: a password with an accent would
// not get through). A person of single sign-on signs in again at the provider instead (ssoReauthBox).
// first() is the control to focus. With four eyes on, also why (for the approver), unless
// the action never waits for one (askReason false: approving, turning four eyes on).
function reauthBox(askReason = true) {
  if (STATE.auth?.kind === "sso") return ssoReauthBox(askReason);
  const password = el("input", { type: "password", autocomplete: "current-password" });
  const code = STATE.auth && STATE.auth.totp ? codeField() : null;
  const reason = askReason ? approvalReasonField() : null;
  const box = el("div", { class: "grid-fields reauth" },
    reason,
    field(t("security.current_password"), password),
    code);
  box.headers = () => ({ "X-Reauth-Password": encodeURIComponent(password.value), "X-Reauth-Code": code ? encodeURIComponent(code.input.value.trim()) : "", ...(reason ? reason.header() : {}) });
  box.first = () => password;
  return box;
}

// Ask for the password again, then run action(headers): it returns an error text or "".
// text is a line of help, or the nodes to show above the password (fields of the action).
// askReason: whether the action may wait for an approval (reauthBox).
function withReauth(title, text, actionLabel, action, askReason = true) {
  const box = reauthBox(askReason);
  const error = el("p", { class: "error", role: "alert" });
  const go_ = button(actionLabel, async () => {
    go_.disabled = true;
    error.textContent = await action(box.headers());
    go_.disabled = false;
  }, "", "key");
  const intro = typeof text === "string" ? (text ? el("p", { class: "muted", text }) : null) : text;
  openDialog(title, el("div", { class: "stack" }, intro, box, error, el("div", { class: "actions" }, button(t("action.cancel"), closeDialog, "secondary"), go_)));
  box.first().focus();
}

// Show a key once, with a warning to keep it.
function showKey(key) {
  const out = el("input", { type: "text", readonly: true, class: "key-shown mono", value: key, spellcheck: "false" });
  openDialog(t("key.shown_title"), el("div", { class: "stack" },
    banner("warning", t("key.keep_it")),
    out,
    el("div", { class: "actions" },
      button(t("action.copy"), () => copyText(key), "secondary", "copy"),
      button(t("action.close"), closeDialog))));
  out.select();
}

// What a key change leaves to say besides its key: that it goes on (true: there is no report
// yet), or which repositories the old key still opens.
function keyChangeTold(report) {
  if (report.running) {
    toast(t("key.running"), "warning", [t("nav.activity"), () => go("activity")]);
    return true;
  }
  const still = report.repos.filter((r) => r.ok && r.code === "key_old_kept");
  if (still.length) toast(t("key.old_kept", { names: still.map((r) => repoName(r.repo)).join(", ") }), "warning");
  return false;
}

// Whether the key of a repository is not here: its own, without which it was brought back.
function keyMissing(repo) {
  return Boolean(repo && repo.own_key && repo.password_set === false);
}

// Enter the key of a repository that is not here, the one that opens it; then call done.
function missingKeyDialog(repo) {
  const key = textInput("", { class: "mono", autocomplete: "off", spellcheck: "false" });
  withReauth(t("key.missing_title", { name: repo.name }), el("div", { class: "stack" },
    el("p", { class: "muted small", text: t("key.missing_help") }), field(t("key.missing_field"), key)), t("action.enter_key"), async (headers) => {
    if (!key.value) return t("error.key_required");
    const answer = await api("POST", `/api/v1/repos/${repo.id}/key`, { use_global: false, new: key.value }, headers);
    if (!answer.ok) return errorText(answer.data);
    if (keyChangeTold(answer.data)) {
      closeDialog();
      return "";
    }
    const result = answer.data.repos[0];
    if (!result.ok) return t(`error.${result.code}`);
    closeDialog();
    toast(t("key.entered", { name: repo.name }), "ok");
    await refresh();
    return "";
  });
}

// The banner of a repository whose key is not here, with the way to enter it.
function missingKeyBanner(repo) {
  return banner("error", t("key.missing", { name: repo.name }), can("admin") ? button(t("action.enter_key"), () => missingKeyDialog(repo), "secondary", "key") : null);
}

// Change the key of a repository: back to the global key, or a key of its own.
function repoKeyDialog(repo) {
  const useGlobal = toggle(t("key.use_global"), !repo.own_key, t("key.use_global_help"));
  const own = textInput("", { class: "mono", placeholder: t("key.generated_if_empty") });
  const ownField = field(t("key.new_own"), own, t("help.key_new"), true);
  ownField.hidden = !repo.own_key;
  useGlobal.input.addEventListener("change", () => (ownField.hidden = useGlobal.input.checked));
  const box = reauthBox();
  const error = el("p", { class: "error", role: "alert" });
  const change = button(t("action.change_key"), async () => {
    const body = { use_global: useGlobal.input.checked };
    if (!body.use_global && own.value) body.new = own.value;
    change.disabled = true;
    const answer = await api("POST", `/api/v1/repos/${repo.id}/key`, body, box.headers());
    change.disabled = false;
    if (!answer.ok) {
      error.textContent = errorText(answer.data);
      return;
    }
    if (keyChangeTold(answer.data)) {
      closeDialog();
      return;
    }
    const result = answer.data.repos[0];
    if (!result.ok) {
      error.textContent = t("key.repo_failed", { error: t(`error.${result.code}`) });
      return;
    }
    // The key shows first: it is given once, and reading the page again takes a while.
    if (answer.data.key) showKey(answer.data.key);
    else closeDialog();
    await refresh();
  }, "", "key");
  const reveal = button(t("action.reveal_key"), async () => {
    const still = stillHere();
    const answer = await api("POST", "/api/v1/key/reveal", { repo: repo.id }, box.headers());
    if (!still(answer)) return;
    if (!answer.ok) error.textContent = errorText(answer.data);
    else showKey(answer.data.key);
  }, "secondary", "eye");
  openDialog(t("key.repo_title", { name: repo.name }), el("div", { class: "stack" },
    el("p", { class: "muted small", text: t("help.key_repo") }), useGlobal, ownField, box, error,
    el("div", { class: "actions" }, reveal, el("span", { class: "spacer" }), change)));
}

// Set the global key the first time, or change it: then a warning to read, the phrase to
// type and a wait before the button works, besides the password. With after, only the
// configuration is read again and after is called: the view under it is not drawn again.
function globalKeyDialog(after) {
  const set = STATE.config.settings.global_key_set;
  const newKey = textInput("", { class: "mono", placeholder: t("key.generated_if_empty"), autocomplete: "off" });
  const phrase = textInput("", { class: "mono", autocomplete: "off", spellcheck: "false", placeholder: KEY_CHANGE_PHRASE });
  const box = reauthBox();
  const error = el("p", { class: "error", role: "alert" });
  let left = set ? KEY_CHANGE_WAIT : 0;
  const caption = el("span");
  const label = () => (left > 0 ? t("key.wait", { seconds: left }) : set ? t("action.change_key") : t("action.set_key"));
  const confirm = el("button", { type: "button", class: set ? "danger" : "" }, icon("key"), caption);
  // The button works once the wait is over and the phrase matches, and not while a change goes on.
  let changing = false;
  const ready = () => {
    confirm.disabled = changing || left > 0 || (set && phrase.value.trim() !== KEY_CHANGE_PHRASE);
    caption.textContent = label();
  };
  const change = async () => {
    const body = newKey.value ? { new: newKey.value } : {};
    if (set) body.confirm = phrase.value.trim();
    changing = true;
    ready();
    const answer = await api("POST", "/api/v1/key", body, box.headers());
    changing = false;
    ready();
    if (!answer.ok) {
      error.textContent = errorText(answer.data);
      return;
    }
    if (keyChangeTold(answer.data)) {
      closeDialog();
      return;
    }
    const failed = answer.data.repos.filter((r) => !r.ok);
    if (failed.length) toast(t("key.some_kept", { names: failed.map((r) => repoName(r.repo)).join(", ") }), "warning");
    // The key shows first: it is given once, and reading the page again takes a while.
    if (answer.data.key) showKey(answer.data.key);
    else closeDialog();
    if (after) {
      await loadConfig();
      after();
    } else {
      await refresh();
    }
  };
  confirm.addEventListener("click", () => working(confirm, change()));
  phrase.addEventListener("input", ready);
  const timer = setInterval(() => {
    left = Math.max(0, left - 1);
    ready();
    if (!left) clearInterval(timer);
  }, 1000);
  ready();
  openDialog(t("key.global_title"), el("div", { class: "stack" },
    set ? banner("error", t("key.change_danger")) : el("p", { class: "muted", text: t("help.global_key_first") }),
    field(set ? t("key.new_global") : t("key.first_global"), newKey, t("help.key_new"), true),
    set ? field(t("key.type_phrase", { phrase: KEY_CHANGE_PHRASE }), phrase, "", true) : null,
    box, error,
    el("div", { class: "actions" }, button(t("action.cancel"), closeDialog, "secondary"), confirm)), () => clearInterval(timer));
  newKey.focus();
}

// ---------------------------
//   Recovery kit
// ---------------------------

// The kit as a file to download.
function kitDownload(kit) {
  const blob = new Blob([`${JSON.stringify(kit, null, 2)}\n`], { type: "application/json" });
  return el("a", { href: URL.createObjectURL(blob), download: `quickrest-recovery-kit-${kit.host}-${fileDay(kit.created)}.json`, class: "button secondary" }, icon("download"), t("action.download_kit"));
}

// Show the recovery kit (after the password), and confirm it was saved.
function showRecoveryKit() {
  withReauth(t("kit.title"), t("kit.reauth"), t("action.show_kit"), async (headers) => {
    const still = stillHere();
    const answer = await api("POST", "/api/v1/recovery-kit", undefined, headers);
    if (!still(answer)) return "";
    if (!answer.ok) return errorText(answer.data);
    const kit = answer.data;
    const sheet = el("div", { class: "kit-sheet" },
      el("h3", { text: t("kit.sheet_title", { host: kit.host }) }),
      el("p", { class: "small muted", text: t("kit.sheet_created", { time: when(kit.created) }) }),
      facts([[t("kit.global_key"), el("span", { class: "mono", text: kit.global_key || "—" })]]),
      el("h4", { text: t("kit.repositories") }),
      el("table", { class: "list" },
        el("thead", {}, el("tr", {}, [t("kit.plan"), t("kit.address"), t("kit.key"), t("kit.recovery_key")].map((h) => el("th", { text: h })))),
        el("tbody", {}, kit.repositories.map((r) => el("tr", {},
          el("td", { text: r.plan }),
          el("td", { class: "mono small", text: r.url }),
          el("td", { class: "mono small", text: r.key === "global" ? t("kit.global") : r.key }),
          el("td", { class: "mono small", text: r.recovery_key || "—" }))))),
      el("h4", { text: t("kit.storages") }),
      el("pre", { class: "log", text: JSON.stringify(kit.storages, null, 2) }),
      el("p", { class: "small muted", text: t("kit.fingerprint", { fingerprint: kit.fingerprint }) }));
    const saved = button(t("action.kit_saved"), async () => {
      const done = await api("POST", "/api/v1/recovery-kit/saved", { fingerprint: kit.fingerprint });
      if (!done.ok) {
        toast(errorText(done.data), "error");
        return;
      }
      toast(t("kit.saved"), "ok");
      closeDialog();
      await refresh();
    }, "", "check");
    openDialog(t("kit.title"), el("div", { class: "stack" },
      banner("warning", t("kit.warning")),
      sheet,
      el("div", { class: "actions" }, kitDownload(kit), button(t("action.print"), () => window.print(), "secondary", "print"), el("span", { class: "spacer" }), saved)));
    document.getElementById("dialog").classList.add("printable");
    document.getElementById("dialog").addEventListener("close", () => document.getElementById("dialog").classList.remove("printable"), { once: true });
    return "";
  });
}

// ---------------------------
//   Notifications
// ---------------------------

// The whole document of the settings with changes over those in force, so that nothing
// falls back to its default, and the revision they were read at (rev).
function settingsBody(changes) {
  const s = STATE.config.settings;
  return {
    instance_name: s.instance_name || "", max_concurrent: s.max_concurrent, notify_format: s.notify_format, notify_on: s.notify_on, notify_language: s.notify_language, notify_details: s.notify_details, notify_deletions: s.notify_deletions,
    email_host: s.email_host || "", email_port: s.email_port || 465, email_security: s.email_security || "tls",
    email_user: s.email_user || "", email_from: s.email_from || "", email_to: s.email_to || [],
    state_copy_schedule: s.state_copy_schedule ?? "15 0 * * *", state_copies: s.state_copies ?? 14, ui_mode: s.ui_mode || "",
    summary_schedule: s.summary_schedule ?? SUMMARY_DEFAULT, delete_delay: s.delete_delay ?? 0,
    archive_hours: s.archive_hours ?? 24,
    rev: s.rev,
    ...changes,
  };
}

// Send changes of the settings: the answer. Settings changed elsewhere since this page read them
// are read again first, once, and kept. drawn: those the form showed; when one of its own fields
// is another now, nothing is sent: what was typed over would be lost without a word.
async function putSettings(changes, drawn, headers = {}) {
  const theirs = () => Object.keys(changes).some((key) => JSON.stringify(STATE.config.settings[key]) !== JSON.stringify(drawn[key]));
  for (let again = false; ; again = true) {
    if (theirs()) return { ok: false, status: 409, data: { error: "changed_elsewhere", problems: [] } };
    const answer = await api("PUT", "/api/v1/settings", settingsBody(changes), headers);
    if (again || answer.ok || answer.data.error !== "changed_elsewhere") return answer;
    if (!(await loadConfig())) return answer;
  }
}

// Save settings: the whole document (settingsBody). drawn: those the form showed (putSettings).
async function saveSettings(changes, root, error, drawn = STATE.config.settings) {
  const answer = await putSettings(changes, drawn);
  if (!answer.ok) {
    showProblems(root, answer.data, error);
    return false;
  }
  error.textContent = "";
  for (const node of root.querySelectorAll(".field-error")) node.textContent = "";
  // Saved: nothing of the form is lost by drawing the page again.
  formSaved(root);
  await refresh();
  return true;
}

// When the summary of the week goes, unless the settings say otherwise: Mondays at 08:00.
const SUMMARY_DEFAULT = "0 8 * * 1";

// The choices of when the summary goes: weekly, daily, never, and the one saved if another.
function summaryChoices(saved) {
  const choices = [SUMMARY_DEFAULT, "0 8 * * *", ""];
  if (!choices.includes(saved)) choices.unshift(saved);
  return choices.map((cron) => [cron, cron ? describeSchedule(cron) : t("schedule.never")]);
}

// Where notifications go now, in a few words.
function notifySummary() {
  const s = STATE.config.settings;
  if (s.notify_on === "never") return t("settings.notify_on_never");
  const service = (NOTIFY_SERVICES.find(([f]) => f === s.notify_format) || [, s.notify_format])[1];
  if (!notifyReady()) return t("settings.notify_none");
  const where = s.notify_format === "email" ? (s.email_to || []).join(", ") : service;
  return `${where} · ${t(`settings.notify_on_${s.notify_on}`)}`;
}

// The notifications: where they go now, then a service and its address, or an email
// server; when; the summary of the week; a test.
function notificationsPane(pane) {
  const s = STATE.config.settings;
  let format = s.notify_format;
  const on = select(["failure", "always", "never"].map((x) => [x, t(`settings.notify_on_${x}`)]), s.notify_on);
  const details = rowSwitch(t("settings.notify_details"), s.notify_details);
  const deletions = rowSwitch(t("settings.notify_deletions"), s.notify_deletions);
  const summary = select(summaryChoices(s.summary_schedule ?? SUMMARY_DEFAULT), s.summary_schedule ?? SUMMARY_DEFAULT);
  let url = null;
  // Telegram: the bot's token and the chat, put together into the address at save.
  const tokenSaved = s.notify_set && s.notify_format === "telegram";
  const token = secretField(t("settings.telegram_token"), tokenSaved, { help: t("settings.telegram_token_help") });
  const chat = textInput("", { class: "mono", placeholder: "-1001234567890", autocomplete: "off", spellcheck: "false" });
  const host = textInput(s.email_host || "", { placeholder: "smtp.example.com", spellcheck: "false" });
  const port = numberInput(s.email_port || 465, 1, 65535);
  let security = s.email_security || "tls";
  const user = textInput(s.email_user || "", { autocomplete: "off", spellcheck: "false" });
  const password = secretField(t("security.password"), s.email_password_set, { help: t("help.secret_keep") });
  const from = textInput(s.email_from || "", { type: "email", placeholder: "backup@example.com", spellcheck: "false" });
  const to = listInput(s.email_to || [], { placeholder: "me@example.com", rows: 2 });
  const fields = el("div", { class: "stack" });
  const error = el("p", { class: "error", role: "alert" });
  const root = el("div", { class: "stack" });
  // The fields of the service chosen.
  const draw = () => {
    clear(fields);
    if (format === "email") {
      fields.append(
        el("div", { class: "host-port" },
          named("email_host", field(t("settings.email_host"), host, t("settings.email_host_help"))),
          named("email_port", field(t("settings.email_port"), port))),
        named("email_security", field(t("settings.email_security"), segmented([["tls", t("settings.email_tls")], ["starttls", t("settings.email_starttls")]], security, (value) => {
          // The usual port of each, unless another was typed.
          if (["465", "587", ""].includes(port.value)) port.value = value === "tls" ? "465" : "587";
          security = value;
          draw();
        }), t(`settings.email_security_${security}_help`))),
        el("div", { class: "grid-fields" },
          named("email_user", field(t("settings.email_user"), user, t("settings.email_user_help"))),
          named("email_password", password)),
        named("email_from", field(t("settings.email_from"), from)),
        named("email_to", field(t("settings.email_to"), to, t("settings.email_to_help"), true)));
    } else if (format === "telegram") {
      fields.append(named("notify_url", el("div", { class: "stack" },
        el("div", { class: "grid-fields" },
          token,
          field(t("settings.telegram_chat"), chat, t("settings.telegram_chat_help"))))));
    } else {
      // Its help is the service's; what was typed stays when another one is chosen.
      const typed = url ? url.input.value : "";
      url = secretField(t("settings.notify_url"), s.notify_set, { help: t(`settings.notify_url_help_${format}`), wide: true });
      url.input.value = typed;
      fields.append(named("notify_url", url));
    }
  };
  draw();
  const save = async () => {
    const changes = { notify_format: format, notify_on: on.value, notify_details: details.input.checked, notify_deletions: deletions.input.checked, summary_schedule: summary.value };
    if (format === "email") {
      Object.assign(changes, { email_host: host.value.trim(), email_port: Number(port.value) || 465, email_security: security, email_user: user.value.trim(), email_from: from.value.trim(), email_to: to.values() });
      changes.email_password = password.value_();
    } else if (format === "telegram") {
      // Both typed make the address; neither keeps the one saved (the core says if it names no chat).
      const typed = [token.input.value.trim(), chat.value.trim()];
      if (typed[0] || typed[1]) changes.notify_url = typed[0] && typed[1] ? `${TELEGRAM_API[0]}${typed[0]}${TELEGRAM_API[1]}${encodeURIComponent(typed[1])}` : TELEGRAM_API[0];
      else if (tokenSaved && token.value_() === "") changes.notify_url = "";
    } else {
      changes.notify_url = url.value_();
    }
    return saveSettings(changes, root, error, s);
  };
  root.append(
    settingGroup("bell", t("settings.notify_where"), el("div", { class: "setting-block stack" },
      named("notify_format", field(t("settings.notify_format"), select(NOTIFY_SERVICES, format, { onchange: (e) => {
        format = e.target.value;
        draw();
      } }))),
      fields)),
    settingGroup("calendar", t("settings.notify_when"),
      settingRow(t("settings.notify_on"), "", on, "notify_on"),
      settingRow(t("settings.notify_details"), t("settings.notify_details_help"), details, "notify_details"),
      // With deletions at once there is nothing to tell.
      deletionsWait() ? settingRow(t("settings.notify_deletions"), t("settings.notify_deletions_help"), deletions, "notify_deletions") : null,
      settingRow(t("settings.summary_schedule"), t("settings.summary_schedule_help"), summary, "summary_schedule")),
    error,
    el("div", { class: "actions" },
      button(t("action.notify_test"), async () => {
        if (!(await save())) return;
        const answer = await api("POST", "/api/v1/notify/test");
        toast(answer.ok ? t("message.notify_sent") : errorText(answer.data), answer.ok ? "ok" : "error");
      }, "secondary", "bell"),
      button(t("action.save"), async () => {
        if (!(await save())) return;
        toast(t("message.saved"), "ok");
        now.textContent = notifySummary();
      }, "", "check")));
  const now = el("strong", { text: notifySummary() });
  guardForm(root);
  pane.append(el("p", { class: "settings-now" }, el("span", { class: "muted", text: t("settings.notify_now") }), " ", now), root);
}

// ---------------------------
//   Tabs
// ---------------------------

// Download the configuration in force as the YAML of a file of configuration as code.
async function downloadDeclared() {
  let response;
  try {
    response = await fetch("/api/v1/declared/export", { headers: { "X-Requested-With": "fetch" } });
  } catch {
    response = null;
  }
  if (!response || !response.ok) {
    toast(t("error.network"), "error");
    return;
  }
  saveFile(await response.text(), "quickrest.yaml", "application/yaml");
}

// The class of the state of the last reading of the file.
function declaredClass(state) {
  if (state === "applied" || state === "unchanged") return "ok";
  return state === "pending" || state === "applying" ? "late" : "failing";
}

// Configuration as code: the file, what its last reading made, and the configuration in
// force as YAML to start one from.
function declaredGroup() {
  const status = declared();
  const download = button(t("action.download_yaml"), downloadDeclared, "secondary small", "download");
  if (!status) return settingGroup("file", t("declared.title"), settingRow(t("declared.title"), t("declared.help_unset"), download));
  const at = status.at ? el("span", { title: when(status.at), text: `${t(`declared.why_${status.why}`)} · ${relative(status.at)}` }) : null;
  return settingGroup("file", t("declared.title"),
    settingRow(t("declared.file"), t("declared.help_set"), inline(
      el("span", { class: "mono small", text: status.file }),
      el("span", { class: `state ${declaredClass(status.state)}`, text: t(`declared.state_${status.state}`) }),
      download)),
    at ? settingRow(t("declared.last"), t("declared.reload"), at) : null,
    (status.problems || []).length ? banner("error", status.problems.join("\n")) : null,
    (status.changes || []).length ? more(t("declared.changes", { count: status.changes.length }), "", el("pre", { class: "log", text: status.changes.join("\n") })) : null);
}

// General: this install's name and mode, operations at once, updates; what the environment
// sets, folded.
function generalPane(pane) {
  const s = STATE.config.settings;
  const roots = STATE.config.roots;
  const counts = [...new Set([1, 2, 3, 4, 6, 8, 12, 16, s.max_concurrent])].sort((a, b) => a - b).map((n) => [n, String(n)]);
  const error = el("p", { class: "error", role: "alert" });
  const root = el("div", { class: "stack" });
  const concurrent = select(counts, s.max_concurrent, { onchange: async (e) => {
    if (await saveSettings({ max_concurrent: Number(e.target.value) }, root, error, s)) toast(t("message.saved"), "ok");
  } });
  const instance = textInput(s.instance_name || "", { maxlength: 60, placeholder: STATE.config.host || "" });
  const nameRow = settingRow(t("settings.instance_name"), t("settings.instance_name_help"), instance, "instance_name");
  // While it is written the page is not drawn again: another setting may be saved meanwhile. It is saved as
  // one leaves it, so there is nothing to ask about (ui.js, busy()).
  instance.addEventListener("input", () => (nameRow.dataset.editing = ""));
  instance.addEventListener("blur", () => delete nameRow.dataset.editing);
  const saveName = async () => {
    delete nameRow.dataset.editing;
    if (instance.value.trim() === (s.instance_name || "")) return;
    if (await saveSettings({ instance_name: instance.value.trim() }, root, error, s)) toast(t("message.saved"), "ok");
  };
  instance.addEventListener("change", saveName);
  const mode = select([["basic", t("mode.basic")], ["advanced", t("mode.advanced")]], advancedMode() ? "advanced" : "basic", { onchange: async (e) => {
    if (await saveSettings({ ui_mode: e.target.value }, root, error, s)) toast(t("message.saved"), "ok");
  } });
  const kept = s.archive_hours ?? 24;
  const hours = [...new Set([1, 6, 24, 72, 168, kept])].sort((a, b) => a - b).map((n) => [n, delayText(n)]);
  const archiveHours = select(hours, kept, { onchange: async (e) => {
    if (await saveSettings({ archive_hours: Number(e.target.value) }, root, error, s)) toast(t("message.saved"), "ok");
  } });
  const advanced = advancedMode();
  // A part of advanced mode is false in basic mode: left out.
  root.append(...[
    settingGroup("server", t("settings.instance"),
      nameRow,
      settingRow(t("mode.title"), t("mode.help"), mode, "ui_mode")),
    advanced && settingGroup("activity", t("settings.operations"),
      settingRow(t("settings.max_concurrent"), t("settings.max_concurrent_help"), concurrent, "max_concurrent")),
    settingGroup("file", t("archive.setting_title"),
      settingRow(t("archive.setting"), t("archive.setting_help"), archiveHours, "archive_hours")),
    settingGroup("download", t("settings.updates"), updateRow()),
    error,
    advanced && more(t("settings.environment"), t("help.environment"),
      facts([
        ["BACKUP_ROOTS", roots.backup.join(", ") || "—"],
        ["RESTORE_ROOTS", roots.restore.join(", ") || "—"],
        ["RESTORE_INPLACE_ROOTS", (roots.inplace || []).join(", ") || "—"],
        ["REPO_ROOTS", roots.repo.join(", ") || "—"],
        [t("settings.host"), STATE.config.host],
        ["PROTECT_SNAPSHOTS", STATE.config.protect ? t("value.on") : t("value.off")],
        ["UPDATE_CHECK", updateState().check ? t("value.on") : t("value.off")],
        ["UPDATE_FROM_UI", updateState().from_ui ? t("value.on") : t("value.off")],
      ])),
  ].filter(Boolean));
  pane.append(root);
}

// The recovery codes of the second factor, shown once when it is turned on: a sheet that
// says whose they are and where they log in, to print, and the same as a text file.
function showRecoveryCodes(codes) {
  const account = (STATE.auth && STATE.auth.username) || "";
  const address = location.host;
  const made = new Date();
  const title = t("security.recovery_sheet_title", { account, address });
  const lines = [title, t("security.recovery_sheet_made", { time: when(made.getTime() / 1000) }), t("security.recovery_sheet_use")];
  const url = URL.createObjectURL(new Blob([`${[...lines, "", ...codes].join("\n")}\n`], { type: "text/plain" }));
  // A file name of letters, digits and dashes: quickrest-recovery-codes-<account>-<address>-<day>.txt.
  const words = [account, address].map((part) => part.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "")).filter(Boolean);
  const name = `quickrest-recovery-codes-${[...words, fileDay(made.getTime() / 1000)].join("-")}.txt`;
  openDialog(t("security.recovery"), el("div", { class: "stack" },
    banner("warning", t("security.recovery_help")),
    el("div", { class: "kit-sheet" },
      el("h3", { text: lines[0] }),
      el("p", { class: "small muted", text: lines[1] }),
      el("p", { class: "small", text: lines[2] }),
      el("pre", { class: "log", text: codes.join("\n") })),
    el("div", { class: "actions" },
      el("a", { href: url, download: name, class: "button secondary" }, icon("download"), t("action.download")),
      button(t("action.print"), () => window.print(), "secondary", "print"),
      el("span", { class: "spacer" }),
      button(t("action.done"), closeDialog, "", "check"))));
  // Printed alone; the file's address is let go with the dialog.
  const dialog = document.getElementById("dialog");
  dialog.classList.add("printable");
  dialog.addEventListener("close", () => {
    dialog.classList.remove("printable");
    URL.revokeObjectURL(url);
  }, { once: true });
}

// The login: user name and password, and the second factor.
function securityPane(pane) {
  const auth = STATE.auth || {};
  // Change the user name or the password, in a dialog.
  // The main account changes its name too; a person added by an admin only the password.
  const owner = auth.kind === "owner";
  const credentialsDialog = () => {
    const username = textInput(auth.username || "", { autocomplete: "username", readonly: !owner });
    const password = el("input", { type: "password", autocomplete: "new-password" });
    const current = el("input", { type: "password", autocomplete: "current-password" });
    const error = el("p", { class: "error", role: "alert" });
    openDialog(t("security.credentials"), el("div", { class: "stack" },
      field(t("security.username"), username),
      field(t("security.new_password"), password, t(owner ? "security.new_password_help_owner" : "security.new_password_help")),
      field(t("security.current_password"), current),
      error,
      el("div", { class: "actions" }, button(t("action.cancel"), closeDialog, "secondary"), button(t("action.save"), async () => {
        const answer = await api("PUT", "/api/v1/auth", { username: owner ? username.value : "", password: password.value, current: current.value });
        if (!answer.ok) {
          error.textContent = errorText(answer.data);
          return;
        }
        toast(t("message.saved"), "ok");
        closeDialog();
        await refresh();
      }, "", "check"))));
  };
  // Turn the second factor on (enable) or off: the password and a code of it.
  const confirmBox = (enable) => {
    const pass = el("input", { type: "password", autocomplete: "current-password" });
    // Turned on with a code of the app; off with a recovery code too, for a phone lost.
    const code = codeField(!enable);
    const err = el("p", { class: "error", role: "alert" });
    return el("div", { class: "stack" },
      el("div", { class: "grid-fields" }, field(t("security.current_password"), pass), code),
      err,
      el("div", { class: "actions" }, button(enable ? t("action.totp_on") : t("action.totp_off"), async () => {
        const answer = await api("POST", enable ? "/api/v1/auth/totp/confirm" : "/api/v1/auth/totp/disable", { current: pass.value, code: code.input.value.trim() });
        if (!answer.ok) {
          err.textContent = errorText(answer.data);
          return;
        }
        if (answer.data.recovery) {
          showRecoveryCodes(answer.data.recovery);
        } else {
          closeDialog();
        }
        await refresh();
      }, enable ? "" : "danger")));
  };
  const totpState = auth.totp
    ? el("span", { class: "state ok" }, icon("shield"), t("security.totp_on_short"))
    : el("span", { class: "state late", text: t("security.totp_off_short") });
  const totpAction = auth.totp
    ? button(t("action.totp_off"), () => openDialog(t("security.totp"), confirmBox(false)), "secondary small")
    : button(t("action.totp_begin"), async () => {
      const still = stillHere();
      const answer = await api("POST", "/api/v1/auth/totp", {});
      if (!still(answer)) return;
      if (!answer.ok) {
        toast(errorText(answer.data), "error");
        return;
      }
      // The QR code of the address, to scan with a phone; the secret, to type when it cannot.
      openDialog(t("security.totp"), el("div", { class: "stack" },
        el("p", { text: t("security.totp_scan") }),
        answer.data.qr ? el("img", { class: "qr", src: answer.data.qr, alt: t("security.totp_qr") }) : null,
        el("input", { type: "text", readonly: true, value: answer.data.secret, class: "key-shown mono", "aria-label": t("security.totp_secret") }),
        el("p", { class: "small muted mono", text: answer.data.uri }),
        confirmBox(true)));
    }, "small", "shield");
  const login = owner && auth.source === "environment"
    ? settingRow(t("security.credentials"), t("security.from_env"), el("span", { class: "mono", text: auth.username || "" }))
    : settingRow(t("security.credentials"), t("security.credentials_help"), inline(el("span", { class: "mono", text: auth.username || "" }), button(t("action.change"), credentialsDialog, "secondary small", "edit")));
  const roles = settingRow(t("people.your_roles"), t("people.your_roles_help"), el("span", { text: rolesText(auth.roles || []) }));
  // How close the rows are: of this browser, not of the account.
  const density = select([["", t("density.comfortable")], ["compact", t("density.compact")]], savedDensity(), { onchange: (e) => setDensity(e.target.value) });
  pane.append(el("div", { class: "stack" },
    settingGroup("key", t("security.credentials"), roles, login),
    settingGroup("shield", t("security.totp"), settingRow(t("security.totp"), t("security.totp_help"), inline(totpState, totpAction))),
    settingGroup("rows", t("density.group"), settingRow(t("density.title"), t("density.help"), density))));
}

// ---------------------------
//   Secrets at rest
// ---------------------------

// How to seal the secrets at rest, by method: the commands to run on the machine, as root.
const SEALING_STEPS = {
  tpm: [
    "systemd-creds has-tpm2",
    "install -d -m 0700 /etc/credstore.encrypted\nhead -c 32 /dev/urandom | systemd-creds encrypt --with-key=auto --name=quickrest-secrets - /etc/credstore.encrypted/quickrest-secrets",
    "mkdir -p /etc/systemd/system/quickrest.service.d\ncat > /etc/systemd/system/quickrest.service.d/secrets.conf <<'EOF'\n[Service]\nLoadCredentialEncrypted=quickrest-secrets:/etc/credstore.encrypted/quickrest-secrets\nEnvironment=SECRETS_KEY=systemd-creds\nEOF\nsystemctl daemon-reload\nsystemctl restart quickrest",
  ],
  file: [
    "umask 077\nhead -c 32 /dev/urandom > quickrest-secrets.key",
    "services:\n  quickrest:\n    environment:\n      SECRETS_KEY: file:/run/secrets/quickrest-secrets\n    secrets:\n      - quickrest-secrets\nsecrets:\n  quickrest-secrets:\n    file: ./quickrest-secrets.key",
    "docker compose up -d",
  ],
  vault: [
    "vault secrets enable transit\nvault write -f transit/keys/quickrest\nvault policy write quickrest - <<'EOF'\npath \"transit/encrypt/quickrest\" { capabilities = [\"update\"] }\npath \"transit/decrypt/quickrest\" { capabilities = [\"update\"] }\npath \"transit/rewrap/quickrest\" { capabilities = [\"update\"] }\nEOF",
    "vault auth enable approle\nvault write auth/approle/role/quickrest token_policies=quickrest token_ttl=5m\nvault read -field=role_id auth/approle/role/quickrest/role-id\n(umask 077; vault write -f -field=secret_id auth/approle/role/quickrest/secret-id > /etc/quickrest/vault-secret-id)",
    "cat >> /etc/quickrest/env <<'EOF'\nSECRETS_KEY=vault\nVAULT_ADDR=https://vault.example.com:8200\nVAULT_ROLE_ID=<role_id>\nVAULT_SECRET_ID_FILE=/etc/quickrest/vault-secret-id\nEOF\nsystemctl restart quickrest",
  ],
};

// Where the key of the secrets at rest comes from, in words; null when they are not sealed.
function sealedText(source) {
  if (!source) return null;
  if (source.kind === "systemd-creds") return t("sealing.with_creds");
  if (source.kind === "file") return t("sealing.with_file", { path: source.path });
  return t("sealing.with_vault", { key: `${source.mount}/${source.key}`, addr: source.addr });
}

// How to seal the secrets at rest: one tab a method, each its steps.
function sealingDialog() {
  const pane = (method) => (node) => node.append(el("div", { class: "stack" },
    el("p", { class: "muted", text: t(`sealing.${method}_intro`) }),
    ...SEALING_STEPS[method].map((command, i) => commandStep(t(`sealing.${method}_step${i + 1}`), command)),
    el("p", { class: "muted small", text: t(`sealing.${method}_after`) })));
  openDialog(t("sealing.how_title"), el("div", { class: "stack" },
    banner("warning", t("sealing.kit_first")),
    tabs([
      ["tpm", t("sealing.tab_tpm"), pane("tpm")],
      ["file", t("sealing.tab_file"), pane("file")],
      ["vault", t("sealing.tab_vault"), pane("vault")],
    ], "tpm"),
    el("p", { class: "muted small", text: t("sealing.undo") })));
}

// The secrets at rest: sealed or not, and how.
function sealingRow() {
  const sealed = sealedText(STATE.config.settings.sealed_with);
  const state = sealed
    ? el("span", { class: "state ok" }, icon("shield"), t("sealing.sealed"))
    : el("span", { class: "state late", text: t("sealing.not_sealed") });
  return settingRow(t("sealing.title"), sealed || t("sealing.help"), inline(state, button(t(sealed ? "action.how_change" : "action.how_seal"), sealingDialog, "secondary small", "security")));
}

// The keys: the global key, the recovery kit and the secrets at rest.
function keysPane(pane) {
  const set = STATE.config.settings.global_key_set;
  const kit = (STATE.status && STATE.status.recovery_kit) || {};
  const keyState = set
    ? el("span", { class: "state ok" }, icon("check"), t("key.set"))
    : el("span", { class: "state late", text: t("key.not_set") });
  const reveal = set ? button(t("action.reveal_key"), () => withReauth(t("key.global_title"), "", t("action.reveal_key"), async (headers) => {
    const still = stillHere();
    const answer = await api("POST", "/api/v1/key/reveal", {}, headers);
    if (!still(answer)) return "";
    if (!answer.ok) return errorText(answer.data);
    showKey(answer.data.key);
    return "";
  }), "secondary small", "eye") : null;
  const change = button(set ? t("action.change_key") : t("action.set_key"), () => globalKeyDialog(), set ? "secondary small" : "small", "key");
  const kitState = el("span", { class: `state ${kit.state === "saved" ? "ok" : "late"}`, text: t(`kit.state_${kit.state || "unsaved"}`) });
  // The configuration is saved in the repositories that the global key opens: with none of them a lost machine has only the keys.
  const { repos } = STATE.config;
  const nowhere = repos.length > 0 && repos.every((repo) => repo.own_key);
  pane.append(el("div", { class: "stack" },
    settingGroup("key", t("key.global_title"),
      settingRow(t("key.global_title"), set ? t("help.key_global_short") : t("help.global_key_first"), inline(keyState, reveal, change))),
    settingGroup("shield", t("kit.title"),
      settingRow(t("kit.title"), t("kit.help"), inline(kitState, button(t("action.show_kit"), showRecoveryKit, "secondary small", "shield"))),
      (kit.missing_recovery_keys || []).length ? banner("warning", t("kit.missing_recovery", { names: kit.missing_recovery_keys.map(repoName).join(", ") })) : "",
      nowhere ? banner("warning", t("kit.no_configuration")) : ""),
    settingGroup("security", t("sealing.title"), sealingRow())));
}

// ---------------------------
//   Backup and restore
// ---------------------------

// A file of the page's own making, to download: a link that saves it.
function downloadLink(data, name, label) {
  const blob = new Blob([`${JSON.stringify(data, null, 2)}\n`], { type: "application/json" });
  return el("a", { href: URL.createObjectURL(blob), download: name, class: "button" }, icon("download"), label);
}

// The name of a file of the state: quickrest-state-<install>-<day>.json, the day its state is of.
function stateFileName(created) {
  const install = (instanceName() || STATE.config.host || "quickrest").toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
  return `quickrest-state-${install || "quickrest"}-${fileDay(created)}.json`;
}

// The passphrase of a file, typed twice; value() gives it, or "" when the two differ.
function passphraseFields() {
  const first = el("input", { type: "password", autocomplete: "new-password", class: "mono" });
  const again = el("input", { type: "password", autocomplete: "new-password", class: "mono" });
  const box = el("div", { class: "grid-fields" },
    field(t("selfbackup.passphrase"), first, t("selfbackup.passphrase_help")),
    field(t("selfbackup.passphrase_again"), again));
  box.value = () => (first.value === again.value ? first.value : "");
  return box;
}

// Take the state (now, or of a copy) away: sealed with a passphrase, after the password.
function exportState(copy = null) {
  const passphrase = passphraseFields();
  const intro = el("div", { class: "stack" }, el("p", { class: "muted", text: t("selfbackup.export_help") }), passphrase);
  withReauth(t("selfbackup.export_title"), intro, t("action.export_state"), async (headers) => {
    if (!passphrase.value()) return t("selfbackup.passphrase_differs");
    const still = stillHere();
    const answer = await api("POST", "/api/v1/state/export", { passphrase: passphrase.value(), copy: copy && copy.name }, headers);
    if (!still(answer)) return "";
    if (!answer.ok) return errorText(answer.data);
    openDialog(t("selfbackup.export_title"), el("div", { class: "stack" },
      banner("warning", t("selfbackup.export_keep")),
      el("div", { class: "actions" }, button(t("action.close"), closeDialog, "secondary"), downloadLink(answer.data, stateFileName(copy ? copy.created : undefined), t("action.download_kit")))));
    return "";
  });
}

// Bring a state in from a file: it replaces everything, after a copy of the state of now.
function importState(file) {
  const passphrase = el("input", { type: "password", autocomplete: "off", class: "mono" });
  const intro = el("div", { class: "stack" },
    banner("error", t("selfbackup.import_warning")),
    field(t("selfbackup.passphrase"), passphrase));
  withReauth(t("selfbackup.import_title"), intro, t("action.import_state"), async (headers) => {
    let sealed;
    try {
      sealed = JSON.parse(await file.text());
    } catch {
      return t("error.state_invalid");
    }
    const answer = await api("POST", "/api/v1/state/import", { file: sealed, passphrase: passphrase.value }, headers);
    if (!answer.ok) return errorText(answer.data);
    closeDialog();
    stateBroughtBack(answer.data);
    return "";
  });
}

// How many plans and storages, in words that agree with the numbers.
function stateCounts(plans, storages) {
  return { plans: t("count.plans", { count: plans }), storages: t("count.storages", { count: storages }) };
}

// Say what came back, then show it.
async function stateBroughtBack(result) {
  const said = result.before ? "selfbackup.brought_back" : "selfbackup.brought_back_broken";
  toast(t(said, { ...stateCounts(result.plans, result.storages), before: result.before }), "ok");
  for (const problem of result.problems || []) toast(problemText(problem), "warning");
  await refresh();
}

// Bring a copy of this machine back (with its history when chosen), after the password.
function restoreCopy(copy) {
  const withHistory = toggle(t("selfbackup.with_history"), false, t("selfbackup.with_history_help"));
  withHistory.input.disabled = !copy.history;
  const intro = el("div", { class: "stack" },
    banner("error", t("selfbackup.restore_warning", { time: when(copy.created) })),
    withHistory);
  withReauth(t("selfbackup.restore_title"), intro, t("action.restore_copy"), async (headers) => {
    const answer = await api("POST", `/api/v1/state/copies/${encodeURIComponent(copy.name)}/restore`, { history: withHistory.input.checked }, headers);
    if (!answer.ok) return errorText(answer.data);
    closeDialog();
    stateBroughtBack(answer.data);
    return "";
  });
}

// Remove a copy of this machine, after the password (a copy is what undoes a mistake).
function removeCopy(copy, redraw) {
  withReauth(t("selfbackup.remove_title"), t("selfbackup.remove_text", { time: when(copy.created) }), t("action.delete"), async (headers) => {
    const answer = await api("DELETE", `/api/v1/state/copies/${encodeURIComponent(copy.name)}`, undefined, headers);
    if (!answer.ok) return errorText(answer.data);
    closeDialog();
    await redraw();
    return "";
  });
}

// The copies on this machine, newest first, with restore, download and remove.
function copiesTable(copies, redraw) {
  if (!copies.length) return el("p", { class: "muted", text: t("selfbackup.no_copies") });
  return el("table", { class: "list" },
    el("thead", {}, el("tr", {}, [t("selfbackup.copy_when"), t("selfbackup.copy_why"), t("selfbackup.copy_what"), t("selfbackup.copy_size"), ""].map((h) => headCell(h)))),
    el("tbody", {}, copies.map((copy) => el("tr", {},
      el("td", { title: when(copy.created), text: copy.error ? copy.name : relative(copy.created) }),
      el("td", { text: copy.error ? t(`error.${copy.error}`) : t(`selfbackup.reason_${copy.reason}`) }),
      el("td", { class: "small", text: copy.error ? "—" : t("selfbackup.copy_counts", stateCounts(copy.plans, copy.storages)) + (copy.history ? ` · ${t("selfbackup.copy_history")}` : "") }),
      el("td", { text: bytes(copy.size) }),
      el("td", { class: "row-actions" },
        copy.error ? null : button(t("action.restore_copy"), () => restoreCopy(copy), "secondary small", "restore"),
        copy.error ? null : iconButton("download", t("action.export_state"), () => exportState(copy), "ghost"),
        iconButton("trash", t("action.delete"), () => removeCopy(copy, redraw), "ghost danger"))))));
}

// The schedule of the copies in words: when, and how many are kept.
function copiesText(settings) {
  const keep = settings.state_copies ?? 14;
  if (!keep) return t("selfbackup.auto_off");
  return t("selfbackup.auto_text", { when: describeSchedule(settings.state_copy_schedule ?? "15 0 * * *"), count: keep });
}

// Change when copies are made and how many are kept, in a dialog; done() runs once saved.
function copiesDialog(done) {
  const s = STATE.config.settings;
  const schedule = schedulePicker(s.state_copy_schedule ?? "15 0 * * *", false);
  const keep = numberInput(s.state_copies ?? 14, 0, 365);
  const error = el("p", { class: "error", role: "alert" });
  const body = el("div", { class: "stack" },
    named("state_copy_schedule", field(t("selfbackup.copies_schedule"), schedule, t("selfbackup.copies_schedule_help"))),
    named("state_copies", field(t("selfbackup.copies_keep"), keep, t("selfbackup.copies_keep_help"))),
    error);
  const save = button(t("action.save"), async () => {
    // An empty box is not 0 (no copies at all): it must be said in a number.
    if (keep.value.trim() === "") {
      error.textContent = `${t("selfbackup.copies_keep")}: ${t("error.required")}`;
      keep.focus();
      return;
    }
    save.disabled = true;
    const saved = await saveSettings({ state_copy_schedule: schedule.value(), state_copies: Number(keep.value) }, body, error, s);
    save.disabled = false;
    if (!saved) return;
    closeDialog();
    toast(t("message.saved"), "ok");
    done();
  }, "", "check");
  body.append(el("div", { class: "actions" }, button(t("action.cancel"), closeDialog, "secondary"), save));
  openDialog(t("selfbackup.auto_title"), body);
}

// QuickRest's own state: copies on this machine, a file to take away or bring in, a
// configuration brought back from a repository on a new install, and configuration as code.
async function backupPane(pane) {
  const list = el("div", {}, loading());
  const where = el("p", { class: "muted small" });
  const redraw = async () => {
    const answer = await api("GET", "/api/v1/state/copies");
    if (!answer.ok) {
      clear(list).append(el("p", { class: "error", text: errorText(answer.data) }));
      return;
    }
    clear(where).append(t("selfbackup.copies_where"), " ", el("span", { class: "mono", text: answer.data.dir }));
    clear(list).append(copiesTable(answer.data.copies, redraw));
  };
  const auto = el("small", { class: "muted", text: copiesText(STATE.config.settings) });
  const change = button(t("action.change"), () => copiesDialog(() => (auto.textContent = copiesText(STATE.config.settings))), "secondary small", "calendar");
  const copyNow = button(t("action.copy_now"), async () => {
    copyNow.disabled = true;
    const answer = await api("POST", "/api/v1/state/copies");
    copyNow.disabled = false;
    if (answer.ok) toast(t("selfbackup.copied"), "ok");
    else toast(errorText(answer.data), "error");
    await redraw();
  }, "secondary small", "copy");
  // The browser's own file box is not shown: the button opens it, and choosing a file goes on.
  const file = el("input", { type: "file", accept: "application/json,.json", hidden: "" });
  file.addEventListener("change", () => {
    if (file.files.length) importState(file.files[0]);
    file.value = "";
  });
  const bringIn = button(t("action.import_state"), () => file.click(), "secondary small", "upload");
  const automatic = el("div", { class: "setting-row" },
    el("div", { class: "setting-text" }, el("span", { class: "setting-label", text: t("selfbackup.auto_title") }), auto),
    el("div", { class: "setting-control" }, inline(change, copyNow)));
  pane.append(el("div", { class: "stack" },
    settingGroup("backup", t("selfbackup.copies_title"),
      automatic,
      el("div", { class: "setting-block stack" }, list, where)),
    settingGroup("file", t("selfbackup.file_title"),
      settingRow(t("selfbackup.export_title"), t("selfbackup.export_help"), button(t("action.export_state"), () => exportState(), "secondary small", "download")),
      settingRow(t("selfbackup.import_title"), t("selfbackup.import_help"), [bringIn, file])),
    settingGroup("restore", t("bring_back.title"), ...bringBackRows()),
    // Configuration as code is of advanced mode, unless a file is in force.
    (advancedMode() || declared()) ? declaredGroup() : null));
  await redraw();
}

// The rows that bring a configuration back on a new install: with the file of the recovery kit, which is
// enough, or from one repository with the global key.
function bringBackRows() {
  if (STATE.config.plans.length) {
    return [el("div", { class: "setting-block" }, el("p", { class: "muted small", text: t("bring_back.not_empty") }))];
  }
  // For a trial beside the install that still runs, or to look at the folders first.
  const paused = toggle(t("bring_back.paused"), false, t("bring_back.paused_help"));
  // As the file of a state: the button opens the browser's own box, and choosing a file goes on.
  const file = el("input", { type: "file", accept: "application/json,.json", hidden: "" });
  file.addEventListener("change", async () => {
    const [chosen] = file.files;
    if (chosen) await bringBackWithKit(chosen, () => paused.input.checked);
    file.value = "";
  });
  return [
    el("div", { class: "setting-block stack" }, el("p", { class: "muted small", text: t("bring_back.help") }), paused),
    settingRow(t("bring_back.kit"), t("bring_back.kit_help"), [button(t("action.choose_kit"), () => file.click(), "small", "upload"), file]),
    el("div", { class: "setting-block" }, more(t("bring_back.by_hand"), t("bring_back.by_hand_help"), ...bringBackByHand(() => paused.input.checked))),
  ];
}

// Bring a configuration back with the file of a recovery kit: say first which kit it is.
async function bringBackWithKit(file, paused) {
  let kit = null;
  try {
    kit = JSON.parse(await file.text());
  } catch {
    // Not a kit: said below.
  }
  if (!kit || kit.format !== "quickrest-recovery-kit" || !Array.isArray(kit.storages)) {
    toast(t("error.kit_invalid"), "error");
    return;
  }
  const names = kit.storages.map((storage) => storage.name).join(", ");
  askToBringBack(el("div", { class: "stack-tight" },
    el("p", { text: t("bring_back.kit_of", { host: kit.host, time: when(kit.created), storages: names }) }),
    el("p", { class: "muted small", text: t("bring_back.kit_confirm") })), () => ({ kit, paused: paused() }));
}

// The form that brings a configuration back from a repository on a storage that is set up here.
function bringBackByHand(paused) {
  if (!STATE.config.storages.length) {
    return [el("p", { class: "muted", text: t("bring_back.storage_first") }), el("div", { class: "actions start" }, button(t("action.add_storage"), () => go("storages/new"), "secondary small", "plus"))];
  }
  const storage = select(STATE.config.storages.map((s) => [s.id, s.name]), STATE.config.storages[0].id);
  const path = textInput("", { class: "mono", placeholder: "documents" });
  const key = el("input", { type: "password", autocomplete: "off", class: "mono" });
  const keys = listInput([], { class: "mono", placeholder: "a1b2c3d4=key", "aria-label": t("bring_back.own_keys") });
  const where = () => {
    const own = {};
    for (const line of keys.values()) {
      const [id, ...rest] = line.split("=");
      if (id && rest.length) own[id.trim()] = rest.join("=").trim();
    }
    return { storage: storage.value, path: path.value, key: key.value, keys: own, paused: paused() };
  };
  return [
    el("div", { class: "grid-fields" },
      field(t("plan.storage"), storage),
      field(t("bring_back.path"), path, t("bring_back.path_help"))),
    el("div", { class: "actions start" }, button(t("action.browse_storage"), () => pickStoragePath(storage.value, "", (picked) => (path.value = picked)), "secondary small", "folder")),
    field(t("bring_back.key"), key, t("bring_back.key_help")),
    more(t("bring_back.own_keys"), t("bring_back.own_keys_help"), keys),
    el("div", { class: "actions" }, button(t("action.bring_back"), () => askToBringBack("", where), "", "restore")),
  ];
}

// How root lets QuickRest use the folders of the storages that could not be looked into because they are closed to it on
// this machine: what may be used is a setting of the machine, and of a lost one it is lost too. "" when none is.
function outsideText(problems) {
  const closed = (problems || []).filter((problem) => problem.code === "repo_outside_roots" && problem.params.path).map((problem) => problem.params.path);
  return closed.length ? t("bring_back.outside", { command: allowing("REPO_ROOTS", STATE.config.roots.repo, closed, "--storage") }) : "";
}

// Ask for the password, bring a configuration back from what where() says, and tell what came.
function askToBringBack(intro, where) {
  withReauth(t("bring_back.title"), intro, t("action.bring_back"), async (headers) => {
    const answer = await api("POST", "/api/v1/recovery/restore", where(), headers);
    if (!answer.ok) return [errorText(answer.data), outsideText(answer.data.problems)].filter(Boolean).join("\n");
    closeDialog();
    const result = answer.data;
    if (result.running) {
      toast(t("bring_back.running"), "warning", [t("nav.activity"), () => go("activity")]);
      return "";
    }
    // The plans that came back, for their names.
    await loadConfig();
    const { host, time, storage, path } = result.from;
    toast(`${t("bring_back.done", stateCounts(result.plans, result.storages))} ${t("bring_back.from", { host, time: when(Date.parse(time) / 1000), storage, path })}`, "ok");
    if (result.paused) toast(t("bring_back.paused_done"), "warning");
    if ((result.own_keys_missing || []).length) toast(t("bring_back.keys_missing", { names: result.own_keys_missing.map((id) => repoName(id)).join(", ") }), "warning");
    for (const problem of result.problems || []) toast(problemText(problem), "warning");
    if ((result.unread || []).length) toast([t("bring_back.unread"), ...result.unread.map(problemText), outsideText(result.unread)].filter(Boolean).join("\n"), "warning");
    await refresh();
    go("plans");
    return "";
  });
}

// ---------------------------
//   System
// ---------------------------

// How long since a time, in days, hours and minutes.
function uptime(started) {
  const minutes = Math.max(0, Math.floor((Date.now() / 1000 - started) / 60));
  const days = Math.floor(minutes / 1440);
  const hours = Math.floor((minutes % 1440) / 60);
  if (days) return t("system.uptime_days", { days, hours });
  return hours ? t("system.uptime_hours", { hours, minutes: minutes % 60 }) : t("system.uptime_minutes", { minutes });
}

// One filesystem: what is on it, a bar of the space used, the figures, then its folders.
function diskRow(disk) {
  // One on a share whose server is off: nobody can tell its room.
  const { bar, tone } = disk.silent ? { bar: null, tone: "bad" } : usedBar(disk.total, disk.free, disk.folders.map((folder) => folder.path).join(", "));
  const room = disk.silent ? t("system.silent") : t("system.disk_free", { free: bytes(disk.free), total: bytes(disk.total) });
  const uses = [...new Set(disk.folders.map((folder) => t(`system.use_${folder.use}`)))];
  return el("div", { class: "disk" },
    el("div", { class: "disk-head" },
      el("strong", { text: uses.join(" · ") }),
      el("span", { class: `num ${{ ok: "muted", warn: "warning", bad: "bad" }[tone]}`, text: room })),
    bar,
    el("ul", { class: "plain-list disk-folders" }, disk.folders.map((folder) =>
      el("li", { class: "small" }, el("span", { class: "muted", text: t(`system.use_${folder.use}`) }), " ", el("span", { class: "mono", text: folder.path })))));
}

// The proxy that servers are reached through, and what is reached without, in words (the terminal's proxy).
function proxyText(proxy) {
  const ways = proxy.https === proxy.http ? [proxy.https] : ["https", "http"].filter((kind) => proxy[kind]).map((kind) => t(`system.proxy_${kind}`, { proxy: proxy[kind] }));
  return [...ways, proxy.straight ? t("system.proxy_straight", { names: proxy.straight }) : null].filter(Boolean).join(" · ");
}

// The health of the install: what needs a look first, then programs, server and space.
async function systemPane(pane) {
  const answer = await api("GET", "/api/v1/system");
  if (!answer.ok) {
    pane.append(el("p", { class: "error", text: errorText(answer.data) }));
    return;
  }
  const s = answer.data;
  const missing = (name) => el("span", { class: "bad", text: t("system.missing", { name }) });
  const problems = [
    ...(s.broken ? [t("check.broken")] : []),
    ...(s.checks || []).map((check) => t(`check.${check.code}`, check.params || {})),
  ];
  pane.append(el("div", { class: "stack" },
    problems.length
      ? banner("warning", problems.join("\n"))
      : banner("info", t("system.checks_ok")),
    el("div", { class: "grid two" },
      settingGroup("logs", t("system.programs"), facts([
        ["QuickRest", s.version],
        ["restic", s.restic || missing("restic")],
        ["rclone", s.rclone || missing("rclone")],
      ])),
      settingGroup("server", t("system.server"), facts([
        [t("settings.host"), s.host],
        [t("system.zone"), s.zone && s.zone.offset ? zoneText() : "—"],
        [t("system.uptime"), uptime(s.started)],
        [t("system.root"), s.root ? t("value.yes") : el("span", { class: "warning", text: t("value.no") })],
        [t("system.history_size"), s.history_size === null ? "—" : bytes(s.history_size)],
        s.proxy ? [t("system.proxy"), proxyText(s.proxy)] : null,
      ]))),
    settingGroup("storage", t("system.space"), ...(s.disks.length ? s.disks.map(diskRow) : [el("p", { class: "muted", text: "—" })]))));
}

// ---------------------------
//   People
// ---------------------------

// The roles, in the order the page shows them (roles.rs).
const ROLES = ["viewer", "operator", "restorer", "admin"];

// Roles in words: "Viewer, Operator".
function rolesText(roles) {
  return roles.length ? roles.map((r) => t(`role.${r}`)).join(", ") : "—";
}

// Choose roles: everyone sees; on top, run, restore, or everything. value() gives the list.
function rolesPicker(current = ["viewer"]) {
  const switches = ["operator", "restorer", "admin"].map((role) => [role, toggle(t(`role.${role}`), current.includes(role), t(`role.${role}_help`))]);
  const admin = switches[2][1].input;
  // An admin does everything: the other two say nothing more.
  const follow = () => {
    for (const [, node] of switches.slice(0, 2)) node.input.disabled = admin.checked;
  };
  admin.addEventListener("change", follow);
  follow();
  const node = el("div", { class: "stack-tight" },
    el("p", { class: "muted small", text: t("role.viewer_always") }),
    ...switches.map(([, node]) => node));
  node.value = () => {
    if (admin.checked) return ["admin"];
    const chosen = switches.filter(([, n]) => n.input.checked).map(([role]) => role);
    return chosen.length ? chosen : ["viewer"];
  };
  return node;
}

// Add a person: a name, a first password to give them, and roles; with the admin's password.
function addPersonDialog(redraw) {
  const name = textInput("", { autocomplete: "off", maxlength: 64 });
  const password = el("input", { type: "password", autocomplete: "new-password" });
  const roles = rolesPicker();
  const box = reauthBox();
  const error = el("p", { class: "error", role: "alert" });
  openDialog(t("people.add_title"), el("div", { class: "stack" },
    field(t("people.name"), name, t("people.name_help")),
    field(t("people.first_password"), password, t("people.first_password_help")),
    field(t("people.roles"), roles),
    box, error,
    el("div", { class: "actions" }, button(t("action.cancel"), closeDialog, "secondary"), button(t("action.add_person"), async () => {
      const answer = await api("POST", "/api/v1/users", { name: name.value.trim(), password: password.value, roles: roles.value() }, box.headers());
      if (!answer.ok) {
        error.textContent = errorText(answer.data);
        return;
      }
      closeDialog();
      toast(t("people.added", { name: name.value.trim() }), "ok");
      redraw();
    }, "", "plus"))));
  name.focus();
}

// Change a person: roles, a new password, the second factor removed (a lost phone).
function changePersonDialog(person, redraw) {
  const roles = rolesPicker(person.roles);
  const shown = roles.value();
  const password = el("input", { type: "password", autocomplete: "new-password", placeholder: t("people.password_keep") });
  const totpOff = person.totp ? toggle(t("people.totp_off"), false, t("people.totp_off_help")) : null;
  const box = reauthBox();
  const error = el("p", { class: "error", role: "alert" });
  openDialog(t("people.change_title", { name: person.name }), el("div", { class: "stack" },
    field(t("people.roles"), roles),
    field(t("people.new_password"), password, t("people.new_password_help")),
    totpOff,
    el("p", { class: "muted small", text: t("people.sessions_end") }),
    box, error,
    el("div", { class: "actions" }, button(t("action.cancel"), closeDialog, "secondary"), button(t("action.save"), async () => {
      // The roles only when they were changed here: those given elsewhere since this page was
      // read, or taken away, are not brought back by a new password.
      const chosen = roles.value();
      const body = chosen.join() === shown.join() ? {} : { roles: chosen };
      if (password.value) body.password = password.value;
      if (totpOff && totpOff.input.checked) body.totp_off = true;
      const answer = await api("PUT", `/api/v1/users/${encodeURIComponent(person.name)}`, body, box.headers());
      if (!answer.ok) {
        error.textContent = errorText(answer.data);
        return;
      }
      closeDialog();
      toast(t("message.saved"), "ok");
      redraw();
    }, "", "check"))));
}

// Remove a person, with the admin's password.
function removePersonDialog(person, redraw) {
  withReauth(t("people.remove_title", { name: person.name }), t("people.remove_text"), t("action.remove"), async (headers) => {
    const answer = await api("DELETE", `/api/v1/users/${encodeURIComponent(person.name)}`, undefined, headers);
    if (!answer.ok) return errorText(answer.data);
    closeDialog();
    toast(t("people.removed", { name: person.name }), "ok");
    redraw();
    return "";
  });
}

// ---------------------------
//   API tokens
// ---------------------------

// How long a new token lives: [days or "", label key]; "" never ends.
const TOKEN_DAYS = [["30", "token.days_30"], ["90", "token.days_90"], ["365", "token.days_365"], ["", "token.days_never"]];

// Show a token made just now, once, with how a script sends it.
function showToken(token, plans) {
  const out = el("input", { type: "text", readonly: true, class: "key-shown mono", value: token, spellcheck: "false" });
  const plan = plans && plans.length ? plans[0] : "<plan>";
  const example = `curl -X POST -H "Authorization: Bearer ${token}" ${location.origin}/api/v1/plans/${plan}/run`;
  openDialog(t("token.shown_title"), el("div", { class: "stack" },
    banner("warning", t("token.shown_once")),
    out,
    el("p", { class: "muted small", text: t("token.example") }),
    el("pre", { class: "log", text: example }),
    el("div", { class: "actions" },
      button(t("action.copy"), () => copyText(token), "secondary", "copy"),
      button(t("action.close"), closeDialog))));
  out.select();
}

// Make a token: what it is for, its roles, every plan or some, how long it lives; with the admin's password.
function newTokenDialog(redraw) {
  const name = textInput("", { maxlength: 64, placeholder: t("token.name_placeholder") });
  const roles = rolesPicker(["operator"]);
  const some = toggle(t("token.some_plans"), false, t("token.some_plans_help"));
  const picks = STATE.config.plans.map((plan) => {
    const box = el("input", { type: "checkbox", value: plan.id });
    return [plan.id, box, el("label", { class: "check" }, box, el("span", { text: plan.name }))];
  });
  const list = el("div", { class: "stack-tight token-plans" }, picks.map(([, , node]) => node));
  list.hidden = true;
  some.input.addEventListener("change", () => (list.hidden = !some.input.checked));
  const days = select(TOKEN_DAYS.map(([value, key]) => [value, t(key)]), "90");
  const box = reauthBox();
  const error = el("p", { class: "error", role: "alert" });
  openDialog(t("token.new_title"), el("div", { class: "stack" },
    field(t("token.name"), name, t("token.name_help")),
    field(t("people.roles"), roles),
    some, list,
    field(t("token.lives"), days),
    box, error,
    el("div", { class: "actions" }, button(t("action.cancel"), closeDialog, "secondary"), button(t("action.make_token"), async () => {
      const plans = some.input.checked ? picks.filter(([, b]) => b.checked).map(([id]) => id) : null;
      if (plans && !plans.length) {
        error.textContent = t("error.token_plans_invalid");
        return;
      }
      const body = { name: name.value.trim(), roles: roles.value(), plans, days: days.value ? Number(days.value) : null };
      const answer = await api("POST", "/api/v1/tokens", body, box.headers());
      if (!answer.ok) {
        error.textContent = errorText(answer.data);
        return;
      }
      redraw();
      showToken(answer.data.token, plans);
    }, "", "key"))));
  name.focus();
}

// Revoke a token, with the admin's password.
function revokeTokenDialog(token, redraw) {
  withReauth(t("token.revoke_title", { name: token.name }), t("token.revoke_text"), t("action.revoke"), async (headers) => {
    const answer = await api("DELETE", `/api/v1/tokens/${encodeURIComponent(token.id)}`, undefined, headers);
    if (!answer.ok) return errorText(answer.data);
    closeDialog();
    toast(t("token.revoked", { name: token.name }), "ok");
    redraw();
    return "";
  });
}

// The tokens as a table: what each is for, may do, reaches, when it ends and was last used.
function tokensTable(tokens, redraw) {
  if (!tokens.length) return el("p", { class: "muted", text: t("token.none") });
  const reach = (token) => (token.plans ? token.plans.map(planName).join(", ") : t("token.every_plan"));
  const ends = (token) => (token.expired ? el("span", { class: "state bad", text: t("token.expired") }) : token.expires ? el("span", { title: when(token.expires), text: relative(token.expires) }) : t("token.days_never"));
  return el("table", { class: "list" },
    el("thead", {}, el("tr", {}, [t("token.name"), t("people.roles"), t("token.reach"), t("token.ends"), t("token.last_used"), ""].map((h) => headCell(h)))),
    el("tbody", {}, tokens.map((token) => el("tr", {},
      el("td", { title: t("token.made_by", { by: token.by, time: when(token.created) }) }, el("strong", { text: token.name }), " ", el("span", { class: "mono small muted", text: token.id })),
      el("td", { text: rolesText(token.roles) }),
      el("td", { class: "small", text: reach(token) }),
      el("td", {}, ends(token)),
      el("td", { title: when(token.last_used), text: token.last_used ? relative(token.last_used) : t("token.never_used") }),
      el("td", { class: "row-actions" }, iconButton("trash", t("action.revoke"), () => revokeTokenDialog(token, redraw), "ghost danger"))))));
}

// The second factor of a person, as a state.
function totpState(on) {
  return on ? el("span", { class: "state ok" }, icon("shield"), t("security.totp_on_short")) : el("span", { class: "state late", text: t("security.totp_off_short") });
}

// Read what a pane shows, from one or more addresses; null, with the error said in the
// pane, when one of them fails.
async function paneData(pane, ...paths) {
  pane.append(loading());
  const answers = await Promise.all(paths.map((path) => api("GET", path)));
  clear(pane);
  const failed = answers.find((answer) => !answer.ok);
  if (failed) {
    pane.append(el("p", { class: "error", text: errorText(failed.data) }));
    return null;
  }
  return answers.map((answer) => answer.data);
}

// The people who log in here: the main account, those an admin added (with their roles),
// what each role may do (folded), and who is signed in now.
async function peoplePane(pane) {
  const redraw = () => peoplePane(clear(pane));
  const read = await paneData(pane, "/api/v1/users");
  if (!read) return;
  const [data] = read;
  const row = (name, badges, roles, totp, ...actions) => el("tr", {},
    el("td", {}, el("strong", { text: name }), " ", ...badges),
    el("td", { text: roles }),
    el("td", {}, totp),
    el("td", { class: "row-actions" }, ...actions));
  const people = el("table", { class: "list" },
    el("thead", {}, el("tr", {}, [t("people.name"), t("people.roles"), t("security.totp"), ""].map((h) => headCell(h)))),
    el("tbody", {},
      row(data.owner.name, [el("span", { class: "badge info", title: t("people.owner_help"), text: t("people.owner") })], rolesText(["admin"]), totpState(data.owner.totp)),
      data.users.map((person) => row(person.name, [], rolesText(person.roles), totpState(person.totp),
        button(t("action.change"), () => changePersonDialog(person, redraw), "secondary small", "edit"),
        iconButton("trash", t("action.remove"), () => removePersonDialog(person, redraw), "ghost danger")))));
  const sessions = el("table", { class: "list" },
    el("thead", {}, el("tr", {}, [t("people.name"), t("people.kind"), t("people.last_seen")].map((h) => el("th", { text: h })))),
    el("tbody", {}, data.sessions.map((s) => el("tr", {},
      el("td", { text: s.name }),
      el("td", { text: t(`people.kind_${s.kind}`) }),
      el("td", { text: relative(Date.now() / 1000 - s.idle) })))));
  pane.append(el("div", { class: "stack" },
    data.broken ? banner("error", t("people.broken")) : null,
    settingGroup("people", t("people.title"),
      el("p", { class: "muted small", text: t("people.help") }),
      people,
      el("div", { class: "actions start" }, data.broken ? null : button(t("action.add_person"), () => addPersonDialog(redraw), "", "plus")),
      more(t("people.roles_title"), "", facts(ROLES.map((role) => [t(`role.${role}`), t(`role.${role}_help`)])))),
    settingGroup("activity", t("people.sessions"), sessions)));
}

// Signing in from elsewhere: single sign-on through a provider, and the API tokens of
// scripts and monitoring.
async function accessPane(pane) {
  const redraw = () => accessPane(clear(pane));
  const read = await paneData(pane, "/api/v1/oidc", "/api/v1/tokens");
  if (!read) return;
  const [sso, tokens] = read;
  pane.append(el("div", { class: "stack" },
    ssoGroup(sso, redraw),
    settingGroup("key", t("token.title"),
      el("p", { class: "muted small", text: t("token.help") }),
      tokens.broken ? banner("error", t("token.broken")) : tokensTable(tokens.tokens, redraw),
      el("div", { class: "actions start" }, tokens.broken ? null : button(t("action.new_token"), () => newTokenDialog(redraw), "secondary", "plus")))));
}

// The safeguards against a mistake or an intruder: a second admin approves what can destroy,
// and deletions of snapshots wait.
async function safeguardsPane(pane) {
  const redraw = () => safeguardsPane(clear(pane));
  const read = await paneData(pane, "/api/v1/approvals");
  if (!read) return;
  const [eyes] = read;
  const error = el("p", { class: "error", role: "alert" });
  const root = el("div", { class: "stack" }, fourEyesGroup(eyes, redraw));
  const deletions = await deletionsGroup(root, error);
  root.append(...[deletions, error].filter(Boolean));
  pane.append(root);
}

// ---------------------------
//   Single sign-on
// ---------------------------

// The roles a rule can give, from the least: a select is enough (an admin does everything).
const SSO_ROLE_SETS = [["viewer"], ["operator"], ["restorer"], ["operator", "restorer"], ["admin"]];

// The address the provider sends the browser back to: this page's, as the browser sees it.
function ssoCallback() {
  return `${location.origin}/login/oidc/callback`;
}

// A rule in words: "Group admins → Admin".
function ssoRuleText(rule) {
  const who = rule.group ? t("sso.rule_group_named", { name: rule.group })
    : rule.email ? t("sso.rule_email_named", { name: rule.email }) : t("sso.rule_user_named", { name: rule.user });
  return `${who} → ${rolesText(rule.roles)}`;
}

// The roles of a rule; roles() gives the list.
function ssoRolesSelect(current) {
  const keys = SSO_ROLE_SETS.map((r) => r.join(","));
  const key = (current && current.length ? current : ["viewer"]).join(",");
  if (!keys.includes(key)) keys.push(key);
  const node = select(keys.map((k) => [k, rolesText(k.split(","))]), key);
  node.roles = () => node.value.split(",");
  return node;
}

// One rule of the editor: a group, a username or an email, its name, the roles; value()
// gives the rule. What it names says which claim it is compared with: an address typed
// as a username is offered as an email, which is what it most likely is.
function ssoRuleRow(rule) {
  const kind = select([["group", t("sso.rule_group")], ["user", t("sso.rule_user")], ["email", t("sso.rule_email")]],
    rule.email ? "email" : rule.user ? "user" : "group", { "aria-label": t("sso.rule_kind") });
  const name = textInput(rule.group || rule.user || rule.email || "", { maxlength: 256, placeholder: t("sso.rule_placeholder"), "aria-label": t("sso.rule_name") });
  name.addEventListener("change", () => {
    if (kind.value === "user" && /^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(name.value.trim())) kind.value = "email";
  });
  const roles = ssoRolesSelect(rule.roles);
  roles.setAttribute("aria-label", t("people.roles"));
  const row = el("div", { class: "inline-fields sso-rule" }, kind, name, roles,
    iconButton("trash", t("action.remove"), () => row.remove(), "ghost danger"));
  row.value = () => {
    const text = name.value.trim();
    return { group: "", user: "", email: "", [kind.value]: text, roles: roles.roles() };
  };
  return row;
}

// Set up or change single sign-on: the provider, QuickRest's client there, who gets which
// roles, and whether passwords still log in; checked with the provider before saving.
function ssoDialog(status, redraw) {
  const s = status.settings || {};
  const name = textInput(s.name || "", { maxlength: 64, placeholder: "Keycloak" });
  const issuer = textInput(s.issuer || "", { class: "mono", placeholder: "https://id.example.com/realms/home" });
  const clientId = textInput(s.client_id || "", { class: "mono", placeholder: "quickrest" });
  const secret = secretInput(s.secret_set);
  const noSecret = s.secret_set ? toggle(t("sso.secret_remove"), false, t("sso.secret_remove_help")) : null;
  const redirect = textInput(s.redirect_url || ssoCallback(), { class: "mono" });
  const scopes = textInput(s.scopes || "openid profile email", { class: "mono" });
  const userClaim = textInput(s.username_claim || "preferred_username", { class: "mono" });
  const groupsClaim = textInput(s.groups_claim || "groups", { class: "mono" });
  const ca = el("textarea", { class: "mono small", rows: "4", spellcheck: "false", placeholder: "-----BEGIN CERTIFICATE-----" });
  ca.value = s.ca || "";
  const rules = el("div", { class: "stack-tight" });
  for (const rule of s.rules && s.rules.length ? s.rules : [{ group: "", user: "", email: "", roles: ["admin"] }]) rules.append(ssoRuleRow(rule));
  const addRule = button(t("action.add_rule"), () => rules.append(ssoRuleRow({ group: "", user: "", email: "", roles: ["viewer"] })), "secondary small", "plus");
  // Passwords go off only from a session of the provider: proof that its login works.
  const viaSso = STATE.auth?.kind === "sso";
  const local = toggle(t("sso.local_login"), s.local_login !== false, t(viaSso ? "sso.local_login_help" : "sso.local_login_untested"));
  local.input.disabled = !viaSso && local.input.checked;
  const tested = el("p", { class: "small", role: "status" });
  const test = button(t("action.test"), async () => {
    test.disabled = true;
    tested.className = "muted small";
    tested.textContent = t("sso.testing");
    const answer = await api("POST", "/api/v1/oidc/test", { issuer: issuer.value.trim(), ca: ca.value });
    test.disabled = false;
    const ok = answer.ok && answer.data.ok;
    tested.className = ok ? "ok small" : "error small";
    tested.textContent = !answer.ok ? errorText(answer.data) : ok ? t("sso.test_ok") : t("sso.test_failed", { detail: answer.data.detail });
  }, "secondary", "check");
  const box = reauthBox();
  const error = el("p", { class: "error", role: "alert" });
  const save = button(t("action.save"), async () => {
    const body = {
      // As this dialog read them: rules changed elsewhere since do not come back.
      rev: s.rev,
      name: name.value.trim(), issuer: issuer.value.trim(), client_id: clientId.value.trim(),
      client_secret: secret.value ? secret.value : noSecret && noSecret.input.checked ? "" : null,
      redirect_url: redirect.value.trim(), scopes: scopes.value.trim(), username_claim: userClaim.value.trim(),
      groups_claim: groupsClaim.value.trim(), rules: [...rules.children].map((row) => row.value()),
      ca: ca.value.trim(), local_login: local.input.checked,
    };
    save.disabled = true;
    const answer = await api("PUT", "/api/v1/oidc", body, box.headers());
    save.disabled = false;
    if (!answer.ok) {
      error.textContent = errorText(answer.data);
      // What it is now, for when this is opened again.
      if (answer.data.error === "changed_elsewhere") redraw();
      return;
    }
    closeDialog();
    toast(t("message.saved"), "ok");
    redraw();
  }, "", "check");
  openDialog(t("sso.dialog_title"), el("div", { class: "stack" },
    el("p", { class: "muted small", text: t("sso.dialog_help") }),
    field(t("sso.redirect"), redirect, t("sso.redirect_help"), true),
    field(t("sso.name"), name, t("sso.name_help")),
    field(t("sso.issuer"), issuer, t("sso.issuer_help"), true),
    el("div", { class: "inline-fields sso-test" }, test, tested),
    field(t("sso.client_id"), clientId),
    field(t("sso.client_secret"), secret, t("sso.client_secret_help")),
    noSecret,
    el("div", { class: "field wide" }, el("span", { class: "setting-label", text: t("sso.rules") }),
      el("small", { class: "muted", text: t("sso.rules_help") }), rules, el("div", { class: "actions start" }, addRule)),
    local,
    el("details", { class: "advanced" }, el("summary", { text: t("sso.advanced") }),
      el("div", { class: "stack" },
        field(t("sso.scopes"), scopes, t("sso.scopes_help")),
        field(t("sso.username_claim"), userClaim, t("sso.username_claim_help")),
        field(t("sso.groups_claim"), groupsClaim, t("sso.groups_claim_help")),
        field(t("sso.ca"), ca, t("sso.ca_help"), true))),
    box, error,
    el("div", { class: "actions" }, button(t("action.cancel"), closeDialog, "secondary"), save)));
  (s.issuer ? name : issuer).focus();
}

// Turn single sign-on off: passwords log in again, the provider's sessions end.
function removeSsoDialog(redraw) {
  withReauth(t("sso.remove_title"), t("sso.remove_text"), t("action.remove"), async (headers) => {
    const answer = await api("DELETE", "/api/v1/oidc", undefined, headers);
    if (!answer.ok) return errorText(answer.data);
    closeDialog();
    toast(t("sso.removed"), "ok");
    redraw();
    return "";
  });
}

// The group of single sign-on in the sign-in tab: what is set, and the address to give the provider.
function ssoGroup(status, redraw) {
  const s = status.settings;
  const callback = el("code", { class: "mono", text: s ? s.redirect_url : ssoCallback() });
  const copy = iconButton("copy", t("action.copy"), () => copyText(callback.textContent), "ghost");
  const actions = status.from_env ? null : el("div", { class: "actions start" },
    button(s ? t("action.change") : t("action.set_up_sso"), () => ssoDialog(status, redraw), s ? "secondary" : "", s ? "edit" : "plus"),
    s ? button(t("action.remove"), () => removeSsoDialog(redraw), "secondary danger", "trash") : null);
  return settingGroup("shield", t("sso.title"),
    el("p", { class: "muted small", text: t("sso.help") }),
    status.problem ? banner("error", t("sso.broken", { problem: status.problem })) : null,
    status.from_env ? banner("info", t("sso.from_env")) : null,
    status.forced_local ? banner("info", t("sso.forced_local")) : null,
    s ? facts([
      [t("sso.name"), s.name],
      [t("sso.issuer"), el("span", { class: "mono", text: s.issuer })],
      [t("sso.client_id"), el("span", { class: "mono", text: s.client_id })],
      [t("sso.client_secret"), s.secret_set ? t("sso.secret_set") : t("sso.public_client")],
      [t("sso.rules"), el("div", { class: "stack-tight" }, s.rules.map((rule) => el("span", { text: ssoRuleText(rule) })))],
      [t("sso.local_login"), status.local_login ? t("value.yes") : t("value.no")],
    ]) : null,
    settingRow(t("sso.redirect"), t("sso.redirect_help"), inline(callback, copy)),
    actions);
}

// ---------------------------
//   Four eyes
// ---------------------------

// Turn four-eyes approval on or off: on with one's password again; off waits itself for
// another admin's approval.
function fourEyesDialog(on, redraw) {
  withReauth(t(on ? "four_eyes.on_title" : "four_eyes.off_title"), t(on ? "four_eyes.on_text" : "four_eyes.off_text"), t(on ? "action.turn_on" : "action.turn_off"), async (headers) => {
    const answer = await api("PUT", "/api/v1/approvals/settings", { enabled: on }, headers);
    if (!answer.ok) return errorText(answer.data);
    closeDialog();
    await loadAuth();
    drawNav();
    toast(t(on ? "four_eyes.turned_on" : "four_eyes.turned_off"), "ok");
    redraw();
    return "";
  }, !on);
}

// The group of four-eyes approval in the safeguards' tab: what it does, whether it is on, and
// whether a second admin exists to approve.
function fourEyesGroup(data, redraw) {
  const state = rowSwitch(t("four_eyes.toggle"), data.enabled);
  state.input.disabled = data.forced || (!data.enabled && data.admins < 2);
  state.input.addEventListener("change", () => {
    state.input.checked = data.enabled;
    fourEyesDialog(!data.enabled, redraw);
  });
  return settingGroup("people", t("four_eyes.title"),
    el("p", { class: "muted small", text: t("four_eyes.help") }),
    data.forced ? banner("info", t(data.enabled ? "four_eyes.forced_on" : "four_eyes.forced_off")) : null,
    !data.enabled && data.admins < 2 ? banner("info", t("four_eyes.needs_two")) : null,
    data.enabled && data.admins < 2 ? banner("error", t("four_eyes.alone")) : null,
    settingRow(t("four_eyes.toggle"), t("four_eyes.toggle_help"), state, "four_eyes"),
    data.enabled ? el("div", { class: "actions start" }, button(t("nav.approvals"), () => go("approvals"), "secondary", "people")) : null);
}

// ---------------------------
//   View
// ---------------------------

// The parts of the settings this person sees: [key, icon, pane, section], in the order of
// the menu. Someone who is not an admin sees their own account only; the health of the
// install is of advanced mode.
function settingsTabs() {
  if (!can("admin")) return [["security", "security", securityPane, "access"]];
  return [
    ["general", "settings", generalPane, "install"],
    ["notifications", "bell", notificationsPane, "install"],
    ["backup", "restore", backupPane, "install"],
    advancedMode() ? ["system", "server", systemPane, "install"] : null,
    ["security", "security", securityPane, "access"],
    ["people", "people", peoplePane, "access"],
    ["access", "key", accessPane, "access"],
    ["keys", "key", keysPane, "protection"],
    ["safeguards", "shield", safeguardsPane, "protection"],
  ].filter(Boolean);
}

// The settings the search finds, by part: [part, key of the words shown]. Opening one goes
// to its part and lights it up (settingsPage).
const SETTINGS_INDEX = [
  ["general", ["settings.instance_name", "mode.title", "settings.max_concurrent", "archive.setting", "settings.updates", "settings.environment"]],
  ["notifications", ["settings.notify_format", "settings.notify_url", "settings.email_host", "settings.notify_on", "settings.notify_details", "settings.notify_deletions", "settings.summary_schedule"]],
  ["backup", ["selfbackup.copies_title", "selfbackup.export_title", "selfbackup.import_title", "bring_back.title", "declared.title"]],
  ["system", ["system.programs", "system.server", "system.space"]],
  ["security", ["security.credentials", "security.totp", "density.title"]],
  ["people", ["people.title", "people.roles_title", "people.sessions"]],
  ["access", ["sso.title", "token.title"]],
  ["keys", ["key.global_title", "kit.title", "sealing.title"]],
  ["safeguards", ["four_eyes.title", "deletions.title", "deletions.delay"]],
];

// The settings this person may open, for the search: [part, key].
function settingsIndex() {
  const parts = new Set(settingsTabs().map(([key]) => key));
  const shown = (key) => key !== "settings.notify_deletions" || deletionsWait();
  return SETTINGS_INDEX.filter(([part]) => parts.has(part)).flatMap(([part, keys]) => keys.filter(shown).map((key) => [part, key]));
}

// Light up the setting named words in a part drawn: its row, group or field, scrolled into
// sight (a folded part opens). Nothing when the part does not show it (basic mode).
function findSetting(body, words) {
  const names = body.querySelectorAll(".setting-group h3 span, .setting-label, .field > label, .more-title, h4");
  const name = [...names].find((node) => node.textContent.trim() === words);
  if (!name) return;
  const place = name.closest(".setting-row, .field, details, .setting-group") || name;
  if (place.tagName === "DETAILS") place.open = true;
  place.scrollIntoView({ block: "center" });
  place.classList.remove("changed");
  requestAnimationFrame(() => place.classList.add("changed"));
}

// Addresses that lead to another part: bringing a configuration back is in its configuration.
const SETTINGS_MOVED = { "bring-back": "backup" };
// The parts that are one form: their title and fields in a column of reading width, centered.
const SETTINGS_FORMS = ["notifications"];

// The settings in one card: on top the menu of its parts, grouped by section (named for a
// screen reader; a row that scrolls on a narrow screen), then the part chosen: its title, a
// line on what it holds, its groups.
// Choosing another part changes the address, not the history.
function settingsPage(list, chosen, find = "") {
  const menu = el("nav", { class: "settings-menu", "aria-label": t("nav.settings") });
  const head = el("div", { class: "settings-head" });
  let body = el("div", { class: "settings-body" });
  const page = el("section", { class: "card settings-page" });
  const show = async (key, words = "") => {
    const [, iconName, pane] = list.find(([k]) => k === key);
    for (const item of menu.querySelectorAll("button")) {
      const on = item.dataset.key === key;
      item.classList.toggle("on", on);
      if (on) {
        item.setAttribute("aria-current", "page");
        // Once drawn: on a narrow screen the row scrolls to the part chosen.
        requestAnimationFrame(() => item.scrollIntoView({ block: "nearest", inline: "nearest" }));
      } else {
        item.removeAttribute("aria-current");
      }
    }
    page.classList.toggle("form-part", SETTINGS_FORMS.includes(key));
    clear(head).append(el("h2", {}, icon(iconName), el("span", { text: t(`settings.tab_${key}`) })), el("p", { class: "muted", text: t(`settings.about_${key}`) }));
    STATE.pageLabel = `${t("nav.settings")} · ${t(`settings.tab_${key}`)}`;
    // Each part in a box of its own: one still reading from the API when another is chosen
    // then writes into a box no longer in the page, not under the other.
    const part = el("div", { class: "settings-body" });
    body.replaceWith(part);
    body = part;
    await pane(part);
    if (words) findSetting(part, words);
  };
  const sections = [...new Set(list.map(([, , , section]) => section))];
  for (const section of sections) {
    const items = list.filter(([, , , part]) => part === section).map(([key, iconName]) =>
      el("button", { type: "button", class: "settings-item", "data-key": key, onclick: async () => {
        if (!(await leaveView())) return;
        history.replaceState(null, "", `#/settings/${key}`);
        rememberPage(location.hash, `${t("nav.settings")} · ${t(`settings.tab_${key}`)}`);
        show(key);
      } }, icon(iconName), el("span", { text: t(`settings.tab_${key}`) })));
    menu.append(el("div", { class: "settings-menu-group", role: "group", "aria-label": t(`settings.section_${section}`) }, ...items));
  }
  // A setting asked for by the search (#/settings/<part>/<key>): lit up once drawn.
  const known = SETTINGS_INDEX.some(([part, keys]) => part === chosen && keys.includes(find));
  show(chosen, known ? t(find) : "");
  page.append(...[list.length > 1 ? menu : null, head, body].filter(Boolean));
  return page;
}

VIEWS.settings = async (view) => {
  setHeader(t("nav.settings"));
  const list = settingsTabs();
  const wanted = SETTINGS_MOVED[STATE.route.id] || STATE.route.id;
  const chosen = list.some(([key]) => key === wanted) ? wanted : list[0][0];
  const find = STATE.route.tab;
  // The address keeps the part only: the setting asked for is lit up once, not remembered.
  if (find || wanted !== STATE.route.id) history.replaceState(null, "", `#/settings/${chosen}`);
  view.append(settingsPage(list, chosen, find));
};
