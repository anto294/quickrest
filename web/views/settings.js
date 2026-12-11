"use strict";

// Settings: the general ones (operations at once, notifications), the login (password,
// two-factor), the keys (the global key, the recovery kit) and bringing a configuration
// back from a storage on a new install. Everything that shows or changes a key asks for
// the password (and code) again: the gateway checks them before the core sees the request.

// ---------------------------
//   Re-authentication
// ---------------------------

// The password and code fields the key endpoints need; headers() gives them as headers.
function reauthBox() {
  const password = el("input", { type: "password", autocomplete: "current-password" });
  const code = textInput("", { inputmode: "numeric", autocomplete: "one-time-code" });
  const box = el("div", { class: "grid-fields reauth" },
    field(t("security.current_password"), password),
    field(t("security.code"), code, t("help.code_if_2fa")));
  box.headers = () => ({ "X-Reauth-Password": password.value, "X-Reauth-Code": code.value.trim() });
  return box;
}

// Ask for the password again, then run action(headers): it returns an error text or "".
function withReauth(title, text, actionLabel, action) {
  const box = reauthBox();
  const error = el("p", { class: "error", role: "alert" });
  const go_ = button(actionLabel, async () => {
    go_.disabled = true;
    error.textContent = await action(box.headers());
    go_.disabled = false;
  }, "", "key");
  openDialog(title, el("div", { class: "stack" }, text ? el("p", { class: "muted", text }) : null, box, error, el("div", { class: "actions" }, button(t("action.cancel"), closeDialog, "secondary"), go_)));
  box.querySelector("input").focus();
}

// Show a key once, with a warning to keep it.
function showKey(key) {
  const out = el("input", { type: "text", readonly: true, class: "key-shown mono", value: key, spellcheck: "false" });
  openDialog(t("key.shown_title"), el("div", { class: "stack" },
    banner("warning", t("key.keep_it")),
    out,
    el("div", { class: "actions" },
      button(t("action.copy"), () => navigator.clipboard && navigator.clipboard.writeText(key).then(() => toast(t("message.copied"), "ok")), "secondary", "copy"),
      button(t("action.close"), closeDialog))));
  out.select();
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
    const result = answer.data.repos[0];
    if (!result.ok) {
      error.textContent = t("key.repo_failed", { error: t(`error.${result.code}`) });
      return;
    }
    await refresh();
    if (answer.data.key) showKey(answer.data.key);
    else closeDialog();
  }, "", "key");
  const reveal = button(t("action.reveal_key"), async () => {
    const answer = await api("POST", "/api/v1/key/reveal", { repo: repo.id }, box.headers());
    if (!answer.ok) error.textContent = errorText(answer.data);
    else showKey(answer.data.key);
  }, "secondary", "eye");
  openDialog(t("key.repo_title", { name: repo.name }), el("div", { class: "stack" },
    el("p", { class: "muted small", text: t("help.key_repo") }), useGlobal, ownField, box, error,
    el("div", { class: "actions" }, reveal, el("span", { class: "spacer" }), change)));
}

// ---------------------------
//   Recovery kit
// ---------------------------

// The kit as a file to download.
function kitDownload(kit) {
  const blob = new Blob([`${JSON.stringify(kit, null, 2)}\n`], { type: "application/json" });
  const stamp = new Date().toISOString().slice(0, 10);
  const anchor = el("a", { href: URL.createObjectURL(blob), download: `quickrest-recovery-kit-${kit.host}-${stamp}.json`, class: "button secondary" }, icon("download"), t("action.download_kit"));
  return anchor;
}

// Show the recovery kit (after the password), and confirm it was saved.
function showRecoveryKit() {
  withReauth(t("kit.title"), t("kit.reauth"), t("action.show_kit"), async (headers) => {
    const answer = await api("POST", "/api/v1/recovery-kit", undefined, headers);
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
//   Tabs
// ---------------------------

// The general settings: operations at once, notifications, and the environment.
function generalPane(pane) {
  const s = STATE.config.settings;
  const concurrent = numberInput(s.max_concurrent, 1, 64);
  const format = select(["ntfy", "gotify", "json", "discord", "slack"].map((x) => [x, x]), s.notify_format);
  const url = secretInput(s.notify_set);
  const on = select(["failure", "always", "never"].map((x) => [x, t(`settings.notify_on_${x}`)]), s.notify_on);
  const root = el("div", { class: "stack" });
  const error = el("p", { class: "error", role: "alert" });
  const save = button(t("action.save"), async () => {
    const body = { max_concurrent: Number(concurrent.value) || 1, notify_format: format.value, notify_on: on.value, notify_language: s.notify_language };
    if (url.value) body.notify_url = url.value;
    const answer = await api("PUT", "/api/v1/settings", body);
    if (!answer.ok) {
      showProblems(root, answer.data, error);
      return;
    }
    error.textContent = "";
    toast(t("message.saved"), "ok");
    await refresh();
  }, "", "check");
  const roots = STATE.config.roots;
  root.append(
    el("h3", { text: t("settings.operations") }),
    named("max_concurrent", field(t("settings.max_concurrent"), concurrent, t("settings.max_concurrent_help"))),
    el("h3", { text: t("settings.notifications") }),
    el("div", { class: "grid-fields" },
      named("notify_format", field(t("settings.notify_format"), format)),
      named("notify_on", field(t("settings.notify_on"), on))),
    named("notify_url", field(t("settings.notify_url"), url, t("help.secret_keep"), true)),
    error,
    el("div", { class: "actions" }, button(t("action.notify_test"), async () => {
      const answer = await api("POST", "/api/v1/notify/test");
      toast(answer.ok ? t("message.notify_sent") : errorText(answer.data), answer.ok ? "ok" : "error");
    }, "secondary", "bell"), save),
    el("h3", { text: t("settings.environment") }),
    el("p", { class: "muted small", text: t("help.environment") }),
    facts([
      ["BACKUP_ROOTS", roots.backup.join(", ") || "—"],
      ["RESTORE_ROOTS", roots.restore.join(", ") || "—"],
      ["REPO_ROOTS", roots.repo.join(", ") || "—"],
      [t("settings.host"), STATE.config.host],
      ["PROTECT_SNAPSHOTS", STATE.config.protect ? t("value.on") : t("value.off")],
    ]));
  pane.append(root);
}

// The login: user name and password, and two-factor codes.
async function securityPane(pane) {
  const auth = (await api("GET", "/api/v1/auth")).data || {};
  const username = textInput(auth.username || "", { autocomplete: "username" });
  const password = el("input", { type: "password", autocomplete: "new-password" });
  const current = el("input", { type: "password", autocomplete: "current-password" });
  const error = el("p", { class: "error", role: "alert" });
  const credentials = auth.source === "environment"
    ? el("p", { class: "muted", text: t("security.from_env") })
    : el("div", { class: "stack" },
      el("div", { class: "grid-fields" }, field(t("security.username"), username), field(t("security.new_password"), password), field(t("security.current_password"), current)),
      error,
      el("div", { class: "actions" }, button(t("action.save"), async () => {
        const answer = await api("PUT", "/api/v1/auth", { username: username.value, password: password.value, current: current.value });
        error.textContent = answer.ok ? "" : errorText(answer.data);
        if (answer.ok) toast(t("message.saved"), "ok");
      }, "", "check")));
  const totp = el("div", { class: "stack" });
  const confirmBox = (enable) => {
    const pass = el("input", { type: "password", autocomplete: "current-password" });
    const code = textInput("", { inputmode: "numeric", autocomplete: "one-time-code" });
    const err = el("p", { class: "error", role: "alert" });
    return el("div", { class: "stack" },
      el("div", { class: "grid-fields" }, field(t("security.current_password"), pass), field(t("security.code"), code)),
      err,
      el("div", { class: "actions" }, button(enable ? t("action.totp_on") : t("action.totp_off"), async () => {
        const answer = await api("POST", enable ? "/api/v1/auth/totp/confirm" : "/api/v1/auth/totp/disable", { current: pass.value, code: code.value.trim() });
        if (!answer.ok) {
          err.textContent = errorText(answer.data);
          return;
        }
        if (answer.data.recovery) {
          openDialog(t("security.recovery"), el("div", { class: "stack" }, banner("warning", t("security.recovery_help")), el("pre", { class: "log", text: answer.data.recovery.join("\n") })));
        } else closeDialog();
        render();
      }, enable ? "" : "danger")));
  };
  if (auth.totp) {
    totp.append(el("p", { class: "ok" }, icon("shield"), t("security.totp_on")), confirmBox(false));
  } else {
    totp.append(el("p", { class: "muted", text: t("security.totp_off") }), el("div", { class: "actions start" }, button(t("action.totp_begin"), async () => {
      const answer = await api("POST", "/api/v1/auth/totp", {});
      if (!answer.ok) {
        toast(errorText(answer.data), "error");
        return;
      }
      openDialog(t("security.totp"), el("div", { class: "stack" },
        el("p", { text: t("security.totp_scan") }),
        el("input", { type: "text", readonly: true, value: answer.data.secret, class: "key-shown mono" }),
        el("p", { class: "small muted mono", text: answer.data.uri }),
        confirmBox(true)));
    }, "", "shield")));
  }
  pane.append(el("h3", { text: t("security.credentials") }), credentials, el("h3", { text: t("security.totp") }), totp);
}

// The keys: the global key and the recovery kit.
function keysPane(pane) {
  const set = STATE.config.settings.global_key_set;
  const kit = (STATE.status && STATE.status.recovery_kit) || {};
  const newKey = textInput("", { class: "mono", placeholder: t("key.generated_if_empty") });
  pane.append(
    el("h3", { text: t("key.global_title") }),
    el("p", { class: "muted small", text: set ? t("help.key_global") : t("help.global_key_first") }),
    field(set ? t("key.new_global") : t("key.first_global"), newKey, t("help.key_new"), true),
    el("div", { class: "actions start" },
      button(set ? t("action.change_key") : t("action.set_key"), () => withReauth(t("key.global_title"), set ? t("key.change_text") : "", set ? t("action.change_key") : t("action.set_key"), async (headers) => {
        const answer = await api("POST", "/api/v1/key", newKey.value ? { new: newKey.value } : {}, headers);
        if (!answer.ok) return errorText(answer.data);
        const failed = (answer.data.repos || []).filter((r) => !r.ok);
        if (failed.length) toast(t("key.some_kept", { names: failed.map((r) => repoName(r.repo)).join(", ") }), "warning");
        newKey.value = "";
        await refresh();
        if (answer.data.key) showKey(answer.data.key);
        else closeDialog();
        return "";
      }), "", "key"),
      set ? button(t("action.reveal_key"), () => withReauth(t("key.global_title"), "", t("action.reveal_key"), async (headers) => {
        const answer = await api("POST", "/api/v1/key/reveal", {}, headers);
        if (!answer.ok) return errorText(answer.data);
        showKey(answer.data.key);
        return "";
      }), "secondary", "eye") : null),
    el("h3", { text: t("kit.title") }),
    el("p", { class: "muted small", text: t("kit.help") }),
    el("p", {}, el("span", { class: `state ${kit.state === "saved" ? "ok" : "late"}`, text: t(`kit.state_${kit.state || "unsaved"}`) })),
    (kit.missing_recovery_keys || []).length ? banner("warning", t("kit.missing_recovery", { names: kit.missing_recovery_keys.map(repoName).join(", ") })) : "",
    el("div", { class: "actions start" }, button(t("action.show_kit"), showRecoveryKit, set ? "" : "secondary", "shield")));
}

// Bring a configuration back from a repository on a storage (a new install).
function restorePane(pane) {
  if (STATE.config.plans.length) {
    pane.append(el("p", { class: "muted", text: t("bring_back.not_empty") }));
    return;
  }
  if (!STATE.config.storages.length) {
    pane.append(el("p", { class: "muted", text: t("bring_back.storage_first") }), el("div", { class: "actions start" }, button(t("action.add_storage"), () => go("storages/new"), "", "plus")));
    return;
  }
  const storage = select(STATE.config.storages.map((s) => [s.id, s.name]), STATE.config.storages[0].id);
  const path = textInput("", { class: "mono", placeholder: "documents" });
  const key = el("input", { type: "password", autocomplete: "off", class: "mono" });
  const keys = listInput([], { class: "mono", placeholder: "a1b2c3d4=key" });
  const root = el("div", { class: "stack" },
    el("p", { class: "muted small", text: t("bring_back.help") }),
    el("div", { class: "grid-fields" }, field(t("plan.storage"), storage), field(t("bring_back.path"), path, t("bring_back.path_help"))),
    el("div", { class: "actions start" }, button(t("action.browse_storage"), () => pickStoragePath(storage.value, "", (p) => (path.value = p)), "secondary small", "folder")),
    field(t("bring_back.key"), key, t("bring_back.key_help"), true),
    field(t("bring_back.own_keys"), keys, t("bring_back.own_keys_help"), true));
  root.append(el("div", { class: "actions start" }, button(t("action.bring_back"), () => withReauth(t("bring_back.title"), "", t("action.bring_back"), async (headers) => {
    const own = {};
    for (const line of keys.values()) {
      const [id, ...rest] = line.split("=");
      if (id && rest.length) own[id.trim()] = rest.join("=").trim();
    }
    const answer = await api("POST", "/api/v1/recovery/restore", { storage: storage.value, path: path.value, key: key.value, keys: own }, headers);
    if (!answer.ok) return errorText(answer.data);
    closeDialog();
    const result = answer.data;
    toast(t("bring_back.done", { plans: result.plans, storages: result.storages }), "ok");
    if ((result.own_keys_missing || []).length) toast(t("bring_back.keys_missing", { names: result.own_keys_missing.join(", ") }), "warning");
    for (const problem of result.problems || []) toast(problemText(problem), "warning");
    await refresh();
    go("plans");
    return "";
  }), "", "restore")));
  pane.append(root);
}

// ---------------------------
//   View
// ---------------------------

VIEWS.settings = async (view) => {
  setHeader(t("nav.settings"));
  view.append(card(null, null, tabs([
    ["general", t("settings.tab_general"), generalPane],
    ["security", t("settings.tab_security"), securityPane],
    ["keys", t("settings.tab_keys"), keysPane],
    ["bring-back", t("settings.tab_bring_back"), restorePane],
  ], STATE.route.id || "general", (key) => history.replaceState(null, "", `#/settings/${key}`))));
};
