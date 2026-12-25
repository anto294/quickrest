"use strict";

// Four-eyes approval. With it on, a protected operation (a key, quickrest's own state,
// deleting snapshots, maintenance, the console's writes, a retention that keeps less, the
// people, the tokens, single sign-on) waits for another admin: the gateway answers
// approval_pending, api() shows a box that waits for the decision, and once approved sends
// the very same request again, so the caller gets its answer as if nothing had waited.
// The view lists the requests: another admin approves or denies them, who asked withdraws.

// ---------------------------
//   Constants
// ---------------------------

// How often a request waiting for approval is asked about (ms).
const APPROVAL_POLL_MS = 3000;
// The answers that end a wait without running the request: status → error code.
const APPROVAL_ENDS = { denied: "approval_denied", cancelled: "approval_withdrawn", expired: "approval_expired", used: "approval_used" };

// ---------------------------
//   What is asked
// ---------------------------

// A request for approval in words. The gateway keeps it as it came, before the core looks into
// it: one that is not written as the page expects shows its method and address, and hides
// none of the others.
function approvalWhat(a) {
  try {
    return approvalWords(a);
  } catch {
    return `${a.method} ${a.path}`;
  }
}

// The words of a request, from what the gateway kept (never from who asked); an error when
// its body or its address are not what such a request has.
function approvalWords(a) {
  const path = a.path.split("?")[0];
  const body = a.body || {};
  const parts = path.split("/").filter(Boolean).slice(2);
  const [what, id, sub, more] = parts;
  const repo = (r) => repoName(r) || r;
  const named = (key, params = {}) => t(`approval.what_${key}`, params);
  if (what === "key" && !id) return named("global_key");
  if (what === "key" && id === "reveal") return body.repo ? named("reveal_repo_key", { repo: repo(body.repo) }) : named("reveal_key");
  if (what === "repos" && sub === "key") return named("repo_key", { repo: repo(id) });
  if (what === "repos" && sub === "snapshots" && more === "forget") return named("forget", { count: (body.snapshots || []).length, repo: repo(id) });
  if (what === "repos" && sub === "snapshots" && more === "unpin") return named("unpin", { repo: repo(id) });
  if (what === "repos" && sub === "snapshots" && more === "adopt") return named("adopt", { repo: repo(id) });
  if (what === "repos" && sub === "maintain") return named("maintain", { repo: repo(id) });
  if (what === "repos" && sub === "restore" && !more) {
    const existing = t(`restore.existing_${["keep", "newer", "replace", "rollback"].includes(body.existing) ? body.existing : "keep"}`);
    return body.into === "folder" ? named("restore_folder", { repo: repo(id), folder: body.folder || "?", existing }) : named("restore", { repo: repo(id), existing });
  }
  if (what === "plans" && sub === "command") return named("command", { plan: planName(id) || id, args: (body.args || []).join(" ") });
  if (what === "plans" && id && !sub && a.method === "PUT") return named("plan", { plan: planName(id) || id });
  if (what === "recovery-kit") return named("kit");
  if (what === "recovery") return named("bring_back");
  if (what === "state" && id === "export") return named("export");
  if (what === "state" && id === "import") return named("import");
  if (what === "state" && id === "copies") return named(more === "restore" ? "copy_restore" : "copy_remove", { copy: sub });
  if (what === "update") return named("update");
  if (what === "users" && a.method === "POST") return named("person_add", { name: body.name || "?", roles: rolesText(body.roles || []) });
  if (what === "users" && a.method === "PUT") return named("person_change", { name: decodeURIComponent(id || "") });
  if (what === "users" && a.method === "DELETE") return named("person_remove", { name: decodeURIComponent(id || "") });
  if (what === "tokens" && a.method === "POST") return named("token_make", { name: body.name || "?", roles: rolesText(body.roles || []) });
  if (what === "tokens" && a.method === "DELETE") return named("token_revoke", { id });
  if (what === "oidc") return named(a.method === "DELETE" ? "sso_off" : "sso");
  if (what === "approvals" && id === "settings") return named("four_eyes_off");
  if (what === "settings") return named("delete_delay", { delay: delayText(body.delete_delay) });
  return `${a.method} ${a.path}`;
}

// ---------------------------
//   Asking
// ---------------------------

// With four eyes on, the field that says why, for the admin who approves; null when off.
// header() gives it (percent-encoded: a header carries ASCII only).
function approvalReasonField() {
  if (!(STATE.auth && STATE.auth.four_eyes)) return null;
  const input = textInput("", { maxlength: 300, placeholder: t("approval.reason_placeholder") });
  const node = field(t("approval.reason"), input, t("approval.reason_help"));
  node.header = () => (input.value.trim() ? { "X-Approval-Reason": encodeURIComponent(input.value.trim()) } : {});
  return node;
}

// Put the box of a request waiting where it is seen: in the dialog when one is open (the rest
// of the page is out of reach then), else at the bottom of the page. It goes there too when
// that dialog closes and the wait is not over: the request runs all the same once approved,
// and a new one-time code may have to be typed in the box.
function placeApprovalBox(box) {
  const dialog = document.getElementById("dialog");
  if (dialog.open) {
    document.getElementById("dialog-body").append(box);
    dialog.addEventListener("close", () => box.over || placeApprovalBox(box), { once: true });
    return;
  }
  let shelf = document.getElementById("approval-shelf");
  if (!shelf) {
    shelf = el("div", { id: "approval-shelf" });
    document.body.append(shelf);
  }
  shelf.append(box);
}

// The box of a request waiting: what, and a button to withdraw it.
function approvalBox(approval, withdraw) {
  const state = el("span", { class: "muted small", role: "status", text: t("approval.waiting_for") });
  const title = el("strong", { text: t("approval.asked_title") });
  const box = el("div", { class: "approval-wait" },
    icon("people"),
    el("div", { class: "stack-tight" },
      title,
      el("span", { text: approvalWhat(approval) }),
      state),
    button(t("action.withdraw"), withdraw, "secondary small"));
  box.state = state;
  box.title_ = title;
  // What goes on, or (failed) what went wrong.
  box.say = (text, failed = false) => {
    state.textContent = text;
    state.className = failed ? "error small" : "muted small";
  };
  // The wait is over: the box goes, and stays away.
  box.end = () => {
    box.over = true;
    box.remove();
  };
  placeApprovalBox(box);
  return box;
}

// The waits under way, by request: a button pressed twice waits once.
const APPROVAL_WAITS = new Map();

// Wait for the decision on a request, then send it again (again(headers)) once approved:
// the answer of the request, or an error saying why it did not run. sent: the headers of
// the first try, which say how the person proved themselves (proveAgain).
function waitForApproval(approval, again, sent = {}) {
  if (!APPROVAL_WAITS.has(approval.id)) {
    const waiting = waitOnce(approval, again, sent);
    APPROVAL_WAITS.set(approval.id, waiting);
    waiting.finally(() => APPROVAL_WAITS.delete(approval.id));
  }
  return APPROVAL_WAITS.get(approval.id);
}

// Whether the person signed in at the provider a moment ago.
async function ssoFresh() {
  const answer = await apiOnce("GET", "/api/v1/auth");
  return answer.ok && answer.data.fresh === true;
}

// Once a request is approved, prove the person again when what they sent the first time
// no longer does, then send it (again(headers)): its answer. A one-time code was used by
// the first try, so a new one is typed in the box; a sign-in at the provider older than
// its few minutes is made again in a window. A wrong code can be typed again.
function proveAgain(box, by, sent, again) {
  const row = el("div", { class: "inline-fields" });
  const ask = (text) => {
    box.title_.textContent = t("approval.approved_title");
    box.say(text);
    if (!row.isConnected) box.state.after(row);
  };
  if (sent["X-Reauth-Code"]) {
    return new Promise((resolve) => {
      const typed = codeField();
      const code = typed.input;
      const run = button(t("action.run_now"), async () => {
        if (!code.value.trim()) return;
        run.disabled = true;
        const answer = await again({ "X-Reauth-Code": code.value.trim() });
        run.disabled = false;
        if (answer.status === 403 && answer.data.error === "reauth_wrong") {
          ask(t("approval.code_wrong"));
          code.value = "";
          code.focus();
          return;
        }
        resolve(answer);
      }, "small");
      code.addEventListener("keydown", (event) => event.key === "Enter" && run.click());
      row.append(typed, run);
      ask(t("approval.code_again", { by }));
      // Not from under who is writing something else in the page meanwhile.
      const writing = document.activeElement && document.activeElement.matches("input, textarea, select");
      if (box.closest("dialog") || !writing) code.focus();
    });
  }
  if (sent["X-Reauth-Sso"]) {
    return (async () => {
      if (await ssoFresh()) return again();
      return new Promise((resolve) => {
        let timer = null;
        const signIn = button(t("action.sign_in_again"), () => {
          if (!window.open("/login/oidc?reauth=1", "quickrest-sso", "popup,width=520,height=700")) {
            ask(t("reauth.sso_blocked"));
            return;
          }
          ask(t("reauth.sso_waiting"));
          clearInterval(timer);
          timer = setInterval(async () => {
            if (!box.isConnected) return clearInterval(timer);
            if (!(await ssoFresh())) return;
            clearInterval(timer);
            signIn.disabled = true;
            resolve(await again());
          }, 1500);
        }, "secondary small", "people");
        row.append(signIn);
        ask(t("approval.sso_again", { by }));
      });
    })();
  }
  return again();
}

// waitForApproval, for one request.
function waitOnce(approval, again, sent) {
  return new Promise((resolve) => {
    // Decided: nothing more to ask about, but it may still be withdrawn until it is sent again.
    let decided = false;
    const end = (answer) => {
      if (box.over) return;
      clearInterval(timer);
      box.end();
      resolve(answer);
    };
    const failed = (code, params = {}) => end({ ok: false, status: 403, data: { error: code, params, problems: [] } });
    const box = approvalBox(approval, async () => {
      const answer = await apiOnce("POST", `/api/v1/approvals/${approval.id}/deny`, {});
      if (answer.ok) {
        failed("approval_withdrawn");
        return;
      }
      // Not withdrawn: it still stands, and may still run.
      box.say(errorText(answer.data), true);
    });
    const timer = setInterval(async () => {
      const answer = await apiOnce("GET", `/api/v1/approvals/${approval.id}`);
      if (decided || box.over) return;
      if (answer.status === 404) return failed("approval_lost");
      if (!answer.ok) return;
      const now = answer.data;
      if (now.status === "approved") {
        decided = true;
        clearInterval(timer);
        box.say(t("approval.approved_running", { by: now.decided_by }));
        end(await proveAgain(box, now.decided_by, sent, again));
        return;
      }
      if (APPROVAL_ENDS[now.status]) failed(APPROVAL_ENDS[now.status], { by: now.decided_by, note: now.note || "—" });
    }, APPROVAL_POLL_MS);
    toast(t("approval.asked_toast"), "info");
  });
}

// ---------------------------
//   Deciding
// ---------------------------

// Approve a request: with one's password again (or a sign-in again) and a note.
function approveDialog(a, redraw) {
  const note = textInput("", { maxlength: 300 });
  const intro = el("div", { class: "stack" },
    el("p", { text: approvalWhat(a) }),
    el("p", { class: "muted small", text: t("approval.approve_text", { who: a.asked_by }) }),
    field(t("approval.note"), note));
  withReauth(t("approval.approve_title"), intro, t("action.approve"), async (headers) => {
    const answer = await api("POST", `/api/v1/approvals/${a.id}/approve`, { note: note.value.trim() }, headers);
    if (!answer.ok) return errorText(answer.data);
    closeDialog();
    toast(t("approval.approved", { who: a.asked_by }), "ok");
    redraw();
    return "";
  }, false);
}

// Deny a request, with a note for who asked.
function denyDialog(a, redraw) {
  const note = textInput("", { maxlength: 300 });
  const error = el("p", { class: "error", role: "alert" });
  openDialog(t("approval.deny_title"), el("div", { class: "stack" },
    el("p", { text: approvalWhat(a) }),
    field(t("approval.note"), note, t("approval.deny_help")),
    error,
    el("div", { class: "actions" }, button(t("action.cancel"), closeDialog, "secondary"), button(t("action.deny"), async () => {
      const answer = await api("POST", `/api/v1/approvals/${a.id}/deny`, { note: note.value.trim() });
      if (!answer.ok) {
        error.textContent = errorText(answer.data);
        return;
      }
      closeDialog();
      redraw();
    }, "danger", "close"))));
  note.focus();
}

// What a request to save a plan changes in it, in lines, as the editor says it before saving;
// null for another request, and for one whose document is not what a plan's is. What is sent
// can always be read whole.
function approvalChanges(a) {
  const [, id] = /^\/api\/v1\/plans\/([a-z0-9]{8})$/.exec(a.path.split("?")[0]) || [];
  const plan = a.method === "PUT" && a.body ? planOf(id) : null;
  if (!plan) return null;
  try {
    const changes = planChanges(plan, { ...plan, ...a.body });
    return changes.length ? changeLines(changes) : null;
  } catch {
    return null;
  }
}

// One request waiting: what, who and when, why, what is sent; the buttons one may use.
function approvalCard(a, redraw) {
  const actions = a.mine
    ? [button(t("action.withdraw"), async () => {
      await api("POST", `/api/v1/approvals/${a.id}/deny`, {});
      redraw();
    }, "secondary small")]
    : can("admin")
      ? [button(t("action.deny"), () => denyDialog(a, redraw), "secondary small", "close"), button(t("action.approve"), () => approveDialog(a, redraw), "small", "check")]
      : [];
  const sent = a.body === null
    ? el("p", { class: "muted small", text: t("approval.body_size", { size: bytes(a.body_size) }) })
    : el("pre", { class: "mono small approval-body", text: JSON.stringify(a.body, null, 2) });
  return el("div", { class: "approval-card" },
    el("div", { class: "approval-head" },
      el("strong", { text: approvalWhat(a) }),
      el("div", { class: "inline-fields" }, ...actions)),
    el("p", { class: "muted small", text: t("approval.asked_by", { who: a.asked_by, when: relative(a.asked_at) }) }),
    a.reason ? el("blockquote", { class: "approval-reason", text: a.reason }) : null,
    approvalChanges(a),
    el("details", {}, el("summary", { text: t("approval.what_is_sent") }),
      el("p", { class: "mono small", text: `${a.method} ${a.path}` }), sent,
      el("p", { class: "muted small mono", text: `SHA-256 ${a.body_sha256}` })));
}

// The requests decided (or ended), for the record.
function approvalsTable(list) {
  return el("table", { class: "list" },
    el("thead", {}, el("tr", {}, [t("approval.request"), t("approval.asked"), t("approval.state"), t("approval.decided")].map((h) => el("th", { text: h })))),
    el("tbody", {}, list.map((a) => el("tr", {},
      el("td", { text: approvalWhat(a) }),
      el("td", { text: `${a.asked_by} · ${when(a.asked_at)}` }),
      el("td", {}, el("span", { class: `badge ${a.status === "used" || a.status === "approved" ? "ok" : a.status === "denied" ? "bad" : "info"}`, text: t(`approval.status_${a.status}`) })),
      el("td", { text: a.decided_by ? `${a.decided_by}${a.note ? ` — ${a.note}` : ""}` : "—" })))));
}

// ---------------------------
//   View
// ---------------------------

VIEWS.approvals = async (view) => {
  setHeader(t("nav.approvals"));
  const root = el("div", { class: "stack", "data-live": "" });
  let shown = null;
  // Redrawn when a request comes, goes or changes: an open "what is sent" stays open meanwhile.
  const draw = async () => {
    const answer = await api("GET", "/api/v1/approvals");
    if (!answer.ok) {
      clear(root).append(el("p", { class: "error", text: errorText(answer.data) }));
      return;
    }
    const { enabled, approvals } = answer.data;
    const key = JSON.stringify([enabled, approvals.map((a) => [a.id, a.status])]);
    if (key === shown) return;
    shown = key;
    const waiting = approvals.filter((a) => a.status === "pending");
    const decided = approvals.filter((a) => a.status !== "pending");
    clear(root).append(...[
      enabled ? null : banner("info", t("approval.off")),
      card(t("approval.waiting_title"), null,
        el("p", { class: "muted small", text: t(can("admin") ? "approval.help_admin" : "approval.help") }),
        waiting.length ? el("div", { class: "stack" }, waiting.map((a) => approvalCard(a, draw))) : empty("check", t("approval.none"))),
      decided.length ? card(t("approval.decided_title"), null, approvalsTable(decided)) : null,
    ].filter(Boolean));
  };
  root.refresh = draw;
  view.append(root);
  await draw();
};
