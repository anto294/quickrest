"use strict";

// New releases: the alert when one is out, how to update each kind of install, and the
// update from the page (UPDATE_FROM_UI, installs from the package repository only: apt, dnf
// or pacman; the server says can_install).

// ---------------------------
//   Settings
// ---------------------------

// How often the page asks whether the update is done.
const UPDATE_POLL_MS = 3000;
// After this long the page stops waiting and says where to look.
const UPDATE_WAIT_MS = 10 * 60 * 1000;
// The command to update each kind of install by hand.
const UPDATE_COMMANDS = {
  apt: "sudo apt update && sudo apt install --only-upgrade quickrest",
  dnf: "sudo dnf upgrade --refresh quickrest",
  pacman: "sudo pacman -Syu",
  package: "sudo apt install ./quickrest_*.deb   # or: dnf install ./quickrest-*.rpm, pacman -U quickrest-*.pkg.tar.zst",
  tarball: "curl -fsSLO https://raw.githubusercontent.com/anto294/quickrest/main/packaging/get.sh\nsudo sh get.sh",
  docker: "docker compose pull && docker compose up -d",
  other: "git pull && cargo build --release --locked",
};

// ---------------------------
//   State
// ---------------------------

// The update state of the status, or {}.
function updateState() {
  return (STATE.status && STATE.status.update) || {};
}

// ---------------------------
//   Alert
// ---------------------------

// The alert of a newer release, or null.
function updateBanner() {
  const u = updateState();
  if (!u.newer || !u.latest) return null;
  return banner("info", t("update.out", { version: u.latest.version, current: u.current }),
    ...updateActions(u));
}

// The buttons for a newer release: update (when allowed) or how to, and what is new.
function updateActions(u) {
  return [
    u.can_install
      ? button(t("action.update_now"), startUpdate, "", "download")
      : button(t("action.how_to_update"), () => howToUpdate(u), "secondary", "info"),
    el("a", { href: u.latest.url, target: "_blank", rel: "noopener noreferrer", class: "button secondary", text: t("action.whats_new") }),
  ];
}

// ---------------------------
//   By hand
// ---------------------------

// The command that updates this kind of install, and how to allow the update from the page.
function howToUpdate(u) {
  const command = UPDATE_COMMANDS[u.kind] || UPDATE_COMMANDS.other;
  openDialog(t("update.how_title"), el("div", { class: "stack" },
    el("p", { class: "muted", text: t(`update.how_${u.kind}`) }),
    el("pre", { class: "log", text: command }),
    u.from_repository && !u.from_ui ? el("p", { class: "muted small", text: t("update.allow_help") }) : null,
    el("div", { class: "actions" },
      button(t("action.copy"), () => copyText(command), "secondary", "copy"),
      button(t("action.close"), closeDialog))));
}

// ---------------------------
//   From the page
// ---------------------------

// What an update does, and the backups that it would stop: a first one may have read for days.
function updateText() {
  const running = ((STATE.status && STATE.status.operations) || []).filter((op) => op.kind === "backup" && op.status === "running");
  const names = [...new Set(running.map((op) => planName(op.plan)))].join(", ");
  return el("div", { class: "stack" },
    el("p", { class: "muted", text: t("update.confirm") }),
    names ? banner("warning", t("update.under_way", { names })) : null);
}

// Ask for the password, start the update, then wait for the new version to answer.
function startUpdate() {
  const u = updateState();
  withReauth(t("update.title", { version: u.latest.version }), updateText(), t("action.update_now"), async (headers) => {
    const answer = await api("POST", "/api/v1/update/install", undefined, headers);
    if (!answer.ok) return errorText(answer.data);
    waitForUpdate(u.current);
    return "";
  });
}

// Show the update going on; reload once another version answers, or say what went wrong.
function waitForUpdate(from) {
  const text = el("p", { class: "muted", text: t("update.running") });
  openDialog(t("update.running_title"), el("div", { class: "stack" }, text));
  const started = Date.now();
  const poll = async () => {
    const answer = await api("GET", "/api/v1/status");
    if (answer.ok && answer.data.version !== from) {
      location.reload();
      return;
    }
    const run = answer.ok && answer.data.update && answer.data.update.last_run;
    if (run && run.ok === false) {
      text.textContent = t("update.failed", { error: run.error || "" });
      return;
    }
    // The package manager ended well and this is still the same version: the repository had
    // nothing newer yet.
    if (run && run.ok === true) {
      text.textContent = t("update.nothing_installed");
      return;
    }
    if (Date.now() - started > UPDATE_WAIT_MS) {
      text.textContent = t("update.too_long");
      return;
    }
    setTimeout(poll, UPDATE_POLL_MS);
  };
  setTimeout(poll, UPDATE_POLL_MS);
}

// ---------------------------
//   Settings row
// ---------------------------

// The version, the latest release and what can be done, for the settings.
function updateRow() {
  const u = updateState();
  const latest = u.latest;
  let line;
  if (!u.check) line = t("update.check_off");
  else if (!latest) line = u.failure ? t("update.check_failed", { error: u.failure }) : t("update.not_checked");
  else if (u.newer) line = t("update.out", { version: latest.version, current: u.current });
  else line = t("update.up_to_date", { time: relative(latest.checked) });
  const check = button(t("action.check_now"), async () => {
    check.disabled = true;
    const answer = await api("POST", "/api/v1/update/check");
    check.disabled = false;
    if (!answer.ok) toast(errorText(answer.data), "error");
    await refresh();
  }, "secondary small", "refresh");
  const actions = el("div", { class: "inline-fields" }, u.check ? check : null, u.newer && latest ? updateActions(u) : null);
  return settingRow(t("settings.version", { version: u.current || (STATE.status && STATE.status.version) || "" }), line, actions);
}
