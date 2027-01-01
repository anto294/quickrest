// Signing in to the service of a storage through a browser, in the storage's form. Google Drive,
// Dropbox and others give no password, but a token to who approves on their page. The core has
// rclone ask for it (src/signin.rs): what is left to a person is to approve, and to bring back
// here the address that their browser ends on. The token itself never comes to the page.
//
// Google Drive wants to know which program asks, too. An access of one's own is made on one page
// of Google's, whose file is chosen here; the one that rclone shares takes nothing to prepare, and
// is being withdrawn.
//
// OneDrive has a folder for each program, and a new storage asks for that alone. Which drive it is, and
// which folder, the core finds by itself (src/onedrive.rs).

// Google's page that makes an access for the one account that opens it: no verification to pass,
// and no end after a week, as one for others would have.
const GOOGLE_ACCESS_PAGE = "https://console.cloud.google.com/auth/overview/personal";
// The page that turns the Google Drive API on, in the project of an access.
const GOOGLE_API_PAGE = "https://console.cloud.google.com/apis/library/drive.googleapis.com";
// The permissions asked of Google: only the files that QuickRest makes; the whole Drive. Google
// ties the first to the access that made the files: with another one they would be out of sight.
// So who begins with the shared access gets the second, and finds them again with one of their own.
const DRIVE_OWN_FILES = "drive.file";
const DRIVE_WHOLE = "drive";
// What is asked of Microsoft: the folder that a program has of its own; every file of the drive.
const ONEDRIVE_OWN_FOLDER = "Files.ReadWrite.AppFolder offline_access";
const ONEDRIVE_WHOLE = "Files.ReadWrite offline_access";
// The first, as a storage that has it says, whoever wrote it.
const OF_OWN_FOLDER = /\bfiles\.readwrite\.appfolder\b/i;
// How often to look whether a browser on that very machine ended the sign-in by itself.
const SIGN_IN_LOOK_MS = 2000;

// A page of the service, opened beside this one.
function outsideLink(href, label, cls = "button secondary small") {
  return el("a", { class: cls, href, target: "_blank", rel: "noopener noreferrer" }, icon("external"), label);
}

// ---------------------------
//   The access of Google Drive
// ---------------------------

// What the file of an access says: its ID, its secret and its project; null for any other file.
function readAccessFile(text) {
  try {
    const file = JSON.parse(text).installed;
    const { client_id: id, client_secret: secret, project_id: project } = file;
    return [id, secret].every((part) => typeof part === "string" && part) ? { id, secret, project: String(project || "") } : null;
  } catch {
    return null;
  }
}

// Which access Google Drive is asked with: one's own, or the shared one. onchange is told of each
// change: a sign-in is for the access that it was made with.
function driveAccess(storage, isNew, onchange) {
  const options = storage.options || {};
  const saved = (storage.secret_set || []).includes("client_secret");
  // A storage saved without an ID of its own goes through the shared one.
  let own = isNew || Boolean(options.client_id);
  let project = "";
  const id = textInput(options.client_id || "", { class: "mono", spellcheck: "false", placeholder: "….apps.googleusercontent.com" });
  const secret = secretField(t("drive.client_secret"), saved, { onchange });
  id.addEventListener("input", onchange);
  const told = el("p", { class: "small", role: "status" });
  const byHand = el("details", { class: "advanced", open: Boolean(options.client_id) }, el("summary", { text: t("drive.by_hand") }),
    el("div", { class: "grid-fields" }, named("options.client_id", field(t("drive.client_id"), id)), named("secrets.client_secret", secret)));
  const api = el("span", {});
  const drawApi = () => clear(api).append(outsideLink(project ? `${GOOGLE_API_PAGE}?project=${encodeURIComponent(project)}` : GOOGLE_API_PAGE, t("drive.open_api")));
  drawApi();
  const file = el("input", { type: "file", accept: "application/json,.json", hidden: "", "aria-hidden": "true" });
  file.addEventListener("change", async () => {
    const chosen = file.files[0];
    const found = chosen && chosen.size < 65536 ? readAccessFile(await chosen.text()) : null;
    // The same file chosen again is a change too.
    file.value = "";
    if (!chosen) return;
    told.className = found ? "small told" : "small error";
    clear(told).append(found ? icon("check") : "", t(found ? "drive.file_read" : "drive.file_wrong", { project: found ? found.project || found.id : "" }));
    if (!found) return;
    ({ project } = found);
    id.value = found.id;
    secret.input.value = found.secret;
    secret.input.dispatchEvent(new Event("input", { bubbles: true }));
    drawApi();
    onchange();
  });
  const steps = el("ol", { class: "steps" },
    el("li", {}, el("span", { text: t("drive.step_make") }), el("div", { class: "actions" }, outsideLink(GOOGLE_ACCESS_PAGE, t("drive.open_page"))),
      el("p", { class: "muted small", text: t("drive.step_make_first") })),
    el("li", {}, el("span", { text: t("drive.step_file") }), el("div", { class: "actions" }, button(t("drive.choose_file"), () => file.click(), "secondary small", "folder"), file), told, byHand),
    el("li", {}, el("span", { text: t("drive.step_api") }), el("div", { class: "actions" }, api)));
  // To back up what is in the Drive it must be seen: with the same access the files made before still are.
  const whole = toggle(t("drive.whole"), !isNew && own && options.scope !== DRIVE_OWN_FILES, t("drive.whole_help"), onchange);
  const group = `drive-access-${Math.random().toString(36).slice(2, 8)}`;
  const way = (value, title, help) => el("label", { class: "disk-option" },
    el("input", { type: "radio", name: group, value: value ? "own" : "shared", checked: own === value, onchange: () => {
      own = value;
      steps.hidden = whole.hidden = !own;
      onchange();
    } }),
    el("span", { class: "way-text" }, el("strong", { text: title }), el("small", { class: "muted", text: help })));
  steps.hidden = whole.hidden = !own;
  // With another access than the one that made its files, a storage asks for the whole Drive: they would be
  // out of sight.
  const same = () => (own ? id.value.trim() === (options.client_id || "") : !options.client_id);
  const scope = () => (own && !whole.input.checked && (isNew || same()) ? DRIVE_OWN_FILES : DRIVE_WHOLE);
  return {
    node: el("div", { class: "stack" },
      el("div", { class: "stack-tight", role: "radiogroup", "aria-label": t("drive.which") },
        way(true, t("drive.own"), t("drive.own_help")), way(false, t("drive.shared"), t("drive.shared_help"))),
      whole, steps),
    options: () => ({ client_id: own ? id.value.trim() : "", scope: scope() }),
    // The shared access has no secret of ours: one saved before goes.
    secrets: () => ({ client_secret: own ? secret.value_() : "" }),
    missing: () => own && (!id.value.trim() || secret.value_() === ""),
    // How many steps come before the sign-in.
    before: () => (own ? steps.children.length : 0),
    // Whether it asks for what the token that is saved was given for.
    same: () => same() && scope() === (options.scope || DRIVE_WHOLE),
    approve: "drive.approve",
  };
}

// ---------------------------
//   The folder in OneDrive
// ---------------------------

// What OneDrive is asked for, chosen as the storage is made: a folder of its own, or the whole. The two begin from
// different places, and a storage that is there stays as it is: its backups would be out of sight. written gives an
// option written by hand; onchange is told of each change.
function oneDriveAccess(storage, isNew, onchange, written) {
  const saved = (storage.options || {}).access_scopes || "";
  const whole = toggle(t("onedrive.whole"), false, t("onedrive.whole_help"), onchange);
  const now = el("p", { class: "muted small", text: t(OF_OWN_FOLDER.test(saved) ? "onedrive.own_now" : "onedrive.whole_now") });
  // The drive of somebody else, or the library of a SharePoint, takes what rclone asks for by itself.
  const asked = () => (written("drive_id") ? "" : whole.input.checked ? ONEDRIVE_WHOLE : ONEDRIVE_OWN_FOLDER);
  return {
    node: isNew ? whole : now,
    options: () => ({ access_scopes: isNew ? asked() : saved }),
    secrets: () => ({}),
    missing: () => false,
    before: () => 0,
    same: () => true,
    approve: "sign_in.approve",
  };
}

// ---------------------------
//   The sign-in
// ---------------------------

// The part of a storage's form that signs in to its service. documentNow gives the storage as it
// would be saved now, written one of its options as it is in its field. What it adds to that: options(),
// secrets(), signIn().
function signInPart(kind, storage, isNew, documentNow, written) {
  const box = el("div", { class: "stack", "aria-live": "polite" });
  const error = el("p", { class: "error", role: "alert" });
  const saved = (storage.secret_set || []).includes("token");
  let current = null;
  let done = false;
  let signedIn = saved;
  // A sign-in under way, or done, is for the storage as it was: with another access it starts again.
  const again = () => {
    if (current) api("DELETE", `/api/v1/storages/sign-in/${current.id}`);
    current = null;
    done = false;
    error.textContent = "";
    drawStart();
  };
  const accessOf = { drive: driveAccess, onedrive: oneDriveAccess }[kind.type];
  const access = accessOf ? accessOf(storage, isNew, () => {
    // The token that is saved is for the access that it was given to.
    signedIn = saved && access.same();
    again();
  }, written) : null;

  // The outcome of a sign-in, as the core tells it: true when it is over.
  const settle = (outcome) => {
    if (outcome.state === "waiting") return false;
    if (outcome.state === "done") {
      done = true;
      error.textContent = "";
      clear(box).append(el("p", { class: "told" }, icon("check"), t("sign_in.done")));
    } else {
      again();
      error.textContent = problemText({ field: "", code: outcome.code, params: outcome.params });
    }
    return true;
  };

  const drawStart = () => {
    const begin = button(t(signedIn ? "sign_in.again" : "sign_in.button", { name: kind.name }), async () => {
      error.textContent = "";
      if (access && access.missing()) {
        error.textContent = t("drive.access_first");
        return;
      }
      const answer = await api("POST", "/api/v1/storages/sign-in", { ...documentNow(), ...(isNew ? {} : { storage: storage.id }) });
      if (!answer.ok) {
        error.textContent = errorText(answer.data);
        return;
      }
      current = answer.data;
      drawSteps(current);
    }, signedIn ? "secondary" : "", "external");
    const before = access ? access.before() : 0;
    const row = el("div", { class: "actions" }, begin);
    clear(box).append(signedIn ? el("p", { class: "told" }, icon("check"), t("sign_in.saved")) : "",
      before ? el("ol", { class: "steps", start: before + 1 }, el("li", {}, el("span", { text: t("sign_in.step") }), row)) : row);
  };

  const drawSteps = (mine) => {
    const address = el("textarea", { rows: 3, class: "mono", spellcheck: "false", autocomplete: "off", placeholder: `${mine.back}?state=…&code=…` });
    const finish = button(t("sign_in.finish"), async () => {
      error.textContent = "";
      const answer = await api("POST", `/api/v1/storages/sign-in/${mine.id}`, { address: address.value });
      if (current !== mine) return;
      if (answer.ok) settle(answer.data);
      else if (answer.data.error === "sign_in_over") settle({ state: "failed", code: "sign_in_over", params: {} });
      else error.textContent = errorText(answer.data);
    }, "", "check");
    clear(box).append(
      el("ol", { class: "steps", start: (access ? access.before() : 0) + 1 },
        el("li", {}, el("span", { text: t(access ? access.approve : "sign_in.approve", { name: kind.name }) }),
          el("div", { class: "actions" }, outsideLink(mine.address, t("sign_in.open", { name: kind.name }), "button small")),
          // With no access of one's own the service names rclone's, which is not what one is looking for.
          documentNow().options.client_id ? "" : el("p", { class: "muted small", text: t("sign_in.as_rclone") })),
        el("li", {}, el("span", { text: t("sign_in.bring_back", { back: mine.back }) }),
          field(t("sign_in.address"), address, "", true),
          el("div", { class: "actions" }, finish, button(t("action.cancel"), again, "secondary")))));
    // A browser on the machine of QuickRest reaches it by itself: nothing to bring back.
    const look = async () => {
      if (current !== mine || done || !box.isConnected) return;
      const answer = await api("GET", `/api/v1/storages/sign-in/${mine.id}`);
      if (current !== mine || done) return;
      if (answer.ok ? settle(answer.data) : answer.status === 404 && settle({ state: "failed", code: "sign_in_over", params: {} })) return;
      setTimeout(look, SIGN_IN_LOOK_MS);
    };
    setTimeout(look, SIGN_IN_LOOK_MS);
  };

  drawStart();
  return {
    node: el("section", { class: "stack sign-in" }, el("h3", { text: t("sign_in.title", { name: kind.name }) }), access ? access.node : null, box, error),
    options: () => (access ? access.options() : {}),
    secrets: () => (access ? access.secrets() : {}),
    // The ID of a sign-in that is done, for the core to take its token.
    signIn: () => (done && current ? current.id : null),
    // Said here when a storage is about to be saved without one.
    ask: () => {
      error.textContent = t("sign_in.first");
      error.scrollIntoView({ block: "center" });
    },
    signedIn: () => signedIn || done,
  };
}
