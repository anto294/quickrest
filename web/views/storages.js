"use strict";

// The storages, and the guided setup of one: pick a kind from a grid (a local folder, a
// REST server, or any rclone backend, with search and groups), fill in the form built
// from rclone's own description of that backend (web/providers.json), save, and the core
// tests it: a green dot when it answers. Secrets are write-only: the page never gets them back.

// ---------------------------
//   Kinds
// ---------------------------

// The native kinds offered before the rclone backends.
function nativeKinds() {
  return [
    { type: "local", name: t("storage.kind_local_name"), description: t("storage.kind_local"), category: "local", icon: "folder" },
    { type: "usb", name: t("storage.kind_usb_name"), description: t("storage.kind_usb"), category: "local", icon: "drive" },
    { type: "rest", name: t("storage.kind_rest_name"), description: t("storage.kind_rest"), category: "server", icon: "server" },
  ];
}
// The groups of the grid.
const CATEGORIES = ["all", "object", "server", "cloud", "local"];
// The icon of a group.
const CATEGORY_ICONS = { object: "bucket", server: "server", cloud: "cloud", local: "folder" };

// The description of a storage's kind: { type, name, category, options }.
function kindOf(storage) {
  if (storage.kind === "local" && storage.disk_uuid) return nativeKinds().find((k) => k.type === "usb");
  if (storage.kind !== "rclone") return nativeKinds().find((k) => k.type === storage.kind);
  return (STATE.providers || []).find((p) => p.type === storage.rclone_type) || { type: storage.rclone_type, name: storage.rclone_type, category: "cloud", options: [] };
}

// A short text of where a storage is.
function storageWhere(storage) {
  if (storage.kind !== "rclone") return storage.location;
  const o = storage.options || {};
  return o.endpoint || o.host || o.url || o.region || o.provider || storage.rclone_type;
}

// The logo of a kind, or of the service of an S3 storage (web/brands.json), if there is one.
function brandOf(kind, storage) {
  const brands = STATE.brands || { backends: {}, s3: {} };
  const provider = storage && storage.options && storage.options.provider;
  return (kind.type === "s3" && provider && brands.s3[provider]) || brands.backends[kind.type] || null;
}

// The open protocols, which no brand owns: a plain icon of what they are stands for them.
const PROTOCOL_ICONS = { s3: "bucket", sftp: "server", ftp: "server", smb: "drive", webdav: "cloud" };

// The tile of a kind: its own icon, its logo, the icon of its protocol, or a monogram.
function kindTile(kind, storage = null) {
  if (kind.icon) return el("span", { class: "monogram native", "aria-hidden": "true" }, icon(kind.icon));
  const brand = brandOf(kind, storage);
  if (!brand && PROTOCOL_ICONS[kind.type]) return el("span", { class: "monogram native", "aria-hidden": "true" }, icon(PROTOCOL_ICONS[kind.type]));
  if (!brand) return monogram(kind.name, kind.type);
  const node = el("span", { class: `monogram brand ink-${brand.ink}`, "aria-hidden": "true" }, brandMark(brand.path));
  node.style.setProperty("--brand", `#${brand.hex}`);
  return node;
}

// ---------------------------
//   Options of a backend
// ---------------------------

// Whether an option applies to the chosen S3 (or other) provider.
function appliesTo(option, provider) {
  if (!option.provider) return true;
  if (!provider) return false;
  const negated = option.provider.startsWith("!");
  const list = option.provider.replace(/^!/, "").split(",");
  return negated ? !list.includes(provider) : list.includes(provider);
}

// The options of a backend for a provider: one per name (the first that applies).
function optionsFor(backend, provider) {
  const seen = new Set();
  const found = [];
  for (const option of backend.options) {
    if (seen.has(option.name) || option.name === "provider" || !appliesTo(option, provider)) continue;
    seen.add(option.name);
    found.push(option);
  }
  return found;
}

// The control of one option: its value_() gives the text to send ("" for unset), or null to keep a
// saved secret (that of a secret comes with its field: optionField).
function optionControl(option, value, savedSecret) {
  let control;
  if (option.secret) {
    // Keys and credentials span lines: a text area, never shown back either.
    control = /pem|credentials/.test(option.name)
      ? el("textarea", { rows: 4, spellcheck: "false", class: "mono", placeholder: savedSecret ? t("secret.saved") : "" })
      : secretInput(savedSecret);
    control.saved_ = savedSecret;
  } else if (option.type === "bool") {
    const on = (value || option.default || "false") === "true";
    const node = toggle(option.name, on, "");
    control = node;
    control.value_ = () => {
      const text = node.input.checked ? "true" : "false";
      return text === (option.default || "false") ? "" : text;
    };
  } else if (option.examples && option.exclusive) {
    control = select([["", t("storage.default_value", { value: option.default || "—" })], ...option.examples.map((e) => [e.value, e.help ? `${e.value} — ${e.help}` : e.value])], value || "");
    control.value_ = () => control.value;
  } else {
    const list = option.examples ? el("datalist", { id: `dl-${option.name}-${Math.random().toString(36).slice(2, 7)}` }, option.examples.map((e) => el("option", { value: e.value }, e.help))) : null;
    control = textInput(value || "", { placeholder: option.default || "", list: list ? list.id : null });
    control.list_ = list;
    control.value_ = () => control.value.trim();
  }
  return control;
}

// The field of an option.
function optionField(option, control) {
  const label = option.type === "bool" ? null : option.name.replaceAll("_", " ");
  const help = option.help || "";
  if (option.type === "bool") {
    control.querySelector(".toggle-text span").textContent = option.name.replaceAll("_", " ");
    if (help) control.querySelector(".toggle-text").append(el("small", { class: "muted", text: help }));
    return named(`options.${option.name}`, el("div", {}, control, el("small", { class: "field-error", role: "alert" })));
  }
  const title = `${label}${option.required ? " *" : ""}`;
  if (option.secret) {
    const node = secretField(title, control.saved_, { help, wide: control.tagName === "TEXTAREA", input: control });
    control.value_ = node.value_;
    return named(`secrets.${option.name}`, node);
  }
  const node = field(title, control, help);
  if (control.list_) node.append(control.list_);
  return named(`options.${option.name}`, node);
}

// ---------------------------
//   The form of a storage
// ---------------------------

// The form of a storage of a kind (existing: the storage to change); onsaved gets the answer.
function storageForm(kind, existing, onsaved) {
  const native = ["local", "usb", "rest"].includes(kind.type) && !kind.options;
  const storage = existing || { name: "", kind: native ? (kind.type === "usb" ? "local" : kind.type) : "rclone", location: "", rclone_type: kind.type, options: {}, secret_set: [], max_concurrent: kind.type === "local" ? 4 : 2, limit_upload: 0, limit_download: 0 };
  const isRclone = storage.kind === "rclone";
  const name = textInput(storage.name || (existing ? "" : kind.name), { maxlength: 100 });
  const root = el("div", { class: "stack" });
  const errorBox = el("p", { class: "error", role: "alert" });
  const controls = {};
  const secretControls = {};
  root.append(el("div", { class: "kind-head" }, kindTile(kind), el("div", {}, el("strong", { text: kind.name }), el("p", { class: "muted small", text: kind.description === kind.name ? "" : kind.description || "" }))));
  root.append(named("name", field(t("storage.name"), name, t("storage.name_help"))));
  let location = null;
  let providerSelect = null;
  let disk = null;
  let hostKeys = null;
  let signs = null;
  if (storage.kind === "local") {
    location = textInput(storage.location, { class: "mono", placeholder: `${STATE.config.roots.repo[0] || "/backups"}/…` });
    // A disk plugged in when needed: the disk first, then the folder it is mounted at.
    if (kind.type === "usb") {
      disk = diskPart(storage, location);
      root.append(disk.node);
    }
    root.append(named("location", field(t(disk ? "disk.folder" : "storage.folder"), location, STATE.config.roots.repo.length ? t(disk ? "disk.folder_help" : "storage.folder_help", { roots: STATE.config.roots.repo.join(", ") }) : t("check.roots_unset", { name: "REPO_ROOTS" }), true)));
    if (disk) root.append(disk.onPlug);
    // Nothing of the machine is mounted where it may be: said before it is chosen.
    const { repo, inside } = STATE.config.roots;
    if (repo.length && repo.every((folder) => inside.includes(folder))) root.append(banner("warning", t("storage.folder_inside", { folder: repo.join(", ") })));
  } else if (storage.kind === "rest") {
    location = textInput(storage.location, { class: "mono", placeholder: "https://backup.example.com:8000/" });
    root.append(named("location", field(t("storage.rest_url"), location, t("storage.rest_url_help"), true)));
    for (const secret of STATE.config.rest_secrets) {
      secretControls[secret] = secretField(t(`storage.${secret.toLowerCase()}`), (storage.secret_set || []).includes(secret));
      root.append(named(`secrets.${secret}`, secretControls[secret]));
    }
  } else {
    const backend = kind;
    const providerOption = backend.options.find((o) => o.name === "provider");
    let provider = (storage.options || {}).provider || "";
    const optionsBox = el("div", { class: "stack" });
    const drawOptions = () => {
      clear(optionsBox);
      for (const key of Object.keys(controls)) delete controls[key];
      for (const key of Object.keys(secretControls)) delete secretControls[key];
      if (providerOption && !provider) {
        optionsBox.append(el("p", { class: "muted", text: t("storage.pick_provider") }));
        return;
      }
      // An SFTP server's keys have a part of their own (hostKeyPart), not a line of text, and so has what
      // Google Drive and OneDrive are asked for (signInPart).
      const apart = { sftp: ["host_keys"], drive: ["client_id", "client_secret", "scope"], onedrive: ["access_scopes"] }[backend.type] || [];
      const all = optionsFor(backend, provider).filter((o) => !apart.includes(o.name));
      // A login token (Jottacloud) signs in from the page; what has to know more than the token needs rclone authorize.
      if (all.some((o) => o.name === "login_token")) optionsBox.append(banner("info", t("storage.login_token_help")));
      else if (backend.authorize) optionsBox.append(banner("info", t("storage.oauth_help", { type: backend.type })));
      const basic = all.filter((o) => !o.advanced);
      const advanced = all.filter((o) => o.advanced);
      const add = (offered, box) => {
        const saved = (storage.secret_set || []).includes(offered.name);
        // A proxy with a login is kept among the secrets, whole.
        const option = saved ? { ...offered, secret: true } : offered;
        // A new storage starts from the option's preset, when it has one.
        const control = optionControl(option, existing ? (storage.options || {})[option.name] : option.preset, saved);
        if (option.secret) secretControls[option.name] = control;
        else controls[option.name] = control;
        box.append(optionField(option, control));
      };
      for (const option of basic) add(option, optionsBox);
      if (advanced.length) {
        const details = el("details", { class: "advanced" }, el("summary", { text: t("storage.advanced", { count: advanced.length }) }));
        const filter = textInput("", { type: "search", placeholder: t("storage.filter_options") });
        const list = el("div", { class: "stack" });
        details.append(filter, list);
        for (const option of advanced) add(option, list);
        filter.addEventListener("input", () => {
          const wanted = filter.value.toLowerCase();
          for (const node of list.children) node.hidden = wanted && !node.textContent.toLowerCase().includes(wanted);
        });
        // What a sign-in sets is nobody's choice: it is no reason to show them.
        const bySignIn = backend.sign_in ? ["token", ...({ onedrive: ["drive_id", "drive_type", "root_folder_id"], pcloud: ["hostname"] }[backend.type] || [])] : [];
        const chosen = advanced.filter((o) => !bySignIn.includes(o.name));
        const usedAdvanced = chosen.some((o) => (storage.options || {})[o.name] !== undefined || (storage.secret_set || []).includes(o.name));
        details.open = usedAdvanced;
        // Basic mode leaves the advanced options at their defaults, unless some are set.
        if (shownOption(!usedAdvanced)) optionsBox.append(details);
      }
    };
    if (providerOption) {
      const choices = [["", t("storage.choose")], ...(providerOption.examples || []).map((e) => [e.value, e.help || e.value])];
      providerSelect = select(choices, provider, { onchange: (e) => {
        provider = e.target.value;
        drawOptions();
      } });
      root.append(named("options.provider", field(t("storage.provider"), providerSelect)));
    }
    if (backend.sign_in) {
      signs = signInPart(backend, storage, !existing, () => documentNow(), (name) => (controls[name] ? controls[name].value_() : ""));
      root.append(signs.node);
    }
    root.append(optionsBox);
    drawOptions();
    // The key an SFTP server proves itself with: right under its address and login, always
    // shown, since nothing connects without one.
    if (kind.type === "sftp") {
      hostKeys = hostKeyPart(storage, () => ({ host: controls.host ? controls.host.value_() : "", port: controls.port ? controls.port.value_() : "" }));
      root.append(hostKeys.node);
    }
  }
  const concurrent = numberInput(storage.max_concurrent, 1, 32);
  const up = numberInput(storage.limit_upload, 0, 10000000);
  const down = numberInput(storage.limit_download, 0, 10000000);
  // The window of the limits: both times, or neither (the limits always hold).
  const from = textInput(storage.limit_from || "", { type: "time" });
  const to = textInput(storage.limit_to || "", { type: "time" });
  // restic's own: 2 connections to a local folder, 5 to the others.
  const connections = numberInput(storage.connections || "", 0, 64,
    { placeholder: t("storage.connections_default", { count: storage.kind === "local" ? 2 : 5 }) });
  // Basic mode keeps the limits as they are (the fields still send them), unless one is set.
  const limits = el("details", { class: "advanced" }, el("summary", { text: t("storage.limits") }),
    el("div", { class: "grid-fields" },
      named("max_concurrent", field(t("storage.max_concurrent"), concurrent, t("storage.max_concurrent_help"))),
      named("connections", field(t("storage.connections"), connections, t("storage.connections_help"))),
      named("limit_upload", field(t("storage.limit_upload"), up, t("storage.limit_help"))),
      named("limit_download", field(t("storage.limit_download"), down, t("storage.limit_help"))),
      named("limit_from", field(t("storage.limit_from"), from, t("storage.limit_window_help"))),
      named("limit_to", field(t("storage.limit_to"), to))));
  const limitsSet = storage.limit_upload || storage.limit_download || storage.connections || storage.limit_from;
  if (shownOption(!limitsSet)) root.append(limits);
  // Wake-on-LAN: a machine that sleeps is woken before each operation (none for a cloud).
  const wakeMac = textInput(storage.wake_mac || "", { placeholder: "aa:bb:cc:dd:ee:ff", spellcheck: "false" });
  const wakeBroadcast = textInput(storage.wake_broadcast || "", { placeholder: "255.255.255.255", spellcheck: "false" });
  const wakeWait = numberInput(storage.wake_wait || 120, 10, 900);
  const wake = el("details", { class: "advanced" }, el("summary", { text: t("storage.wake") }),
    el("p", { class: "muted small", text: t("storage.wake_help") }),
    el("div", { class: "grid-fields" },
      named("wake_mac", field(t("storage.wake_mac"), wakeMac)),
      named("wake_broadcast", field(t("storage.wake_broadcast"), wakeBroadcast, t("storage.wake_broadcast_help"))),
      named("wake_wait", field(t("storage.wake_wait"), wakeWait, t("storage.wake_wait_help")))));
  // Only a machine on the network wakes: a REST server, or a server reached through rclone.
  const lan = storage.kind === "rest" || (isRclone && ["sftp", "ftp", "smb", "webdav", "nfs"].includes(kind.type));
  if (lan && shownOption(!storage.wake_mac)) root.append(wake);
  // The certificates the server is trusted by besides the public authorities (none for a folder).
  // SFTP has no certificate: its server proves itself with its host key.
  const noCerts = storage.kind === "local" || (isRclone && kind.type === "sftp" && !storage.ca_cert);
  const certs = noCerts ? null : certificatePart(storage, () => (location ? location.value.trim() : ""));
  // A REST server at https always shows it: a self-signed certificate is common at home.
  if (certs && (storage.kind === "rest" || shownOption(!storage.ca_cert))) root.append(certs.node);
  // Append-only: the server keeps what it got, so a stolen password or a ransomware on this
  // machine cannot delete the backups. Always shown: it is the protection that counts most.
  const appendOnly = storage.kind === "local" ? null
    : named("append_only", toggle(t("storage.append_only"), storage.append_only, t(isRclone ? "storage.append_only_help_rclone" : "storage.append_only_help_rest")));
  // A REST server's maintenance goes to a second server that may delete: its address, kept
  // for the maintenance dialog (the login is typed there each time).
  const maintenance = storage.kind === "rest" ? textInput(storage.maintenance_location || "", { class: "mono", placeholder: "https://backup.example.com:8001/" }) : null;
  const maintenanceField = maintenance ? named("maintenance_location", field(t("storage.maintenance_location"), maintenance, t("storage.maintenance_location_help"))) : null;
  if (maintenanceField) {
    maintenanceField.hidden = !storage.append_only;
    appendOnly.input.addEventListener("change", () => (maintenanceField.hidden = !appendOnly.input.checked));
  }
  if (appendOnly) root.append(el("div", { class: "stack" }, el("h3", { text: t("storage.protection") }), appendOnly, maintenanceField));
  // The storage as the form says it now.
  const documentNow = () => {
    const documentToSend = {
      name: name.value.trim(),
      kind: storage.kind,
      max_concurrent: Number(concurrent.value) || 1,
      limit_upload: Number(up.value) || 0,
      limit_download: Number(down.value) || 0,
      limit_from: from.value,
      limit_to: to.value,
      connections: Number(connections.value) || 0,
      wake_mac: wakeMac.value.trim(),
      wake_broadcast: wakeBroadcast.value.trim(),
      wake_wait: Number(wakeWait.value) || 120,
      secrets: {},
    };
    // As this form read it: a change made elsewhere since is not undone.
    if (existing) documentToSend.rev = existing.rev;
    if (certs) documentToSend.ca_cert = certs.value();
    if (appendOnly) documentToSend.append_only = appendOnly.input.checked;
    if (maintenance) documentToSend.maintenance_location = maintenance.value.trim();
    if (location) documentToSend.location = location.value.trim();
    if (disk) Object.assign(documentToSend, disk.value());
    if (isRclone) {
      documentToSend.rclone_type = kind.type;
      documentToSend.options = providerSelect && providerSelect.value ? { provider: providerSelect.value } : {};
      for (const [key, control] of Object.entries(controls)) {
        const value = control.value_();
        if (value) documentToSend.options[key] = value;
      }
      if (hostKeys && hostKeys.value()) documentToSend.options.host_keys = hostKeys.value();
      if (signs) {
        for (const [key, value] of Object.entries(signs.options())) if (value) documentToSend.options[key] = value;
      }
    }
    for (const [key, control] of Object.entries(secretControls)) {
      const value = control.value_();
      if (value === null || value !== "") documentToSend.secrets[key] = value;
    }
    if (signs) {
      for (const [key, value] of Object.entries(signs.secrets())) if (value === null || value !== "") documentToSend.secrets[key] = value;
    }
    // Saved secrets with no field here are kept, but for those of another provider.
    const sameProvider = !providerSelect || providerSelect.value === ((storage.options || {}).provider || "");
    if (sameProvider) {
      for (const key of storage.secret_set || []) {
        const shown = key in secretControls || (signs && key in signs.secrets());
        if (!(key in documentToSend.secrets) && !shown) documentToSend.secrets[key] = null;
      }
    }
    return documentToSend;
  };
  // A folder of this machine where backups may not go: how to let them.
  const letIn = el("div", { "aria-live": "polite" });
  const save = button(existing ? t("action.save") : t("action.save_and_test"), async () => {
    const documentToSend = documentNow();
    if (signs) {
      // Signed in just now, or before; or with a token, a key or a password written by hand.
      const other = Object.keys(documentToSend.secrets).some((key) => !["client_secret", "token"].includes(key));
      const written = documentToSend.secrets.token;
      if (signs.signIn() && !written) documentToSend.sign_in = signs.signIn();
      else if (!written && !signs.signedIn() && !other) return signs.ask();
    }
    save.disabled = true;
    errorBox.textContent = "";
    clear(letIn);
    const answer = await api(existing ? "PUT" : "POST", existing ? `/api/v1/storages/${existing.id}` : "/api/v1/storages", documentToSend);
    if (!answer.ok) {
      save.disabled = false;
      showProblems(root, answer.data, errorBox);
      const outside = (answer.data.problems || []).some((problem) => problem.code === "repo_outside_roots");
      clear(letIn).append(...(outside && documentToSend.location.startsWith("/") ? [letKeep(documentToSend.location.replace(/\/+$/, ""))] : []));
      if (answer.data.error === "changed_elsewhere") await loadConfig();
      return;
    }
    // Busy until the form gives way to what comes next: pressed again while the page reads what
    // was saved, it would make a second storage.
    await onsaved(answer.data);
  }, "", "check");
  root.append(errorBox, letIn, el("div", { class: "actions sticky" }, button(t("action.cancel"), leavePanel, "secondary"), save));
  return root;
}

// ---------------------------
//   Disks plugged in when needed
// ---------------------------

// A folder name made of a disk's label: letters, digits, dashes.
function folderOf(text) {
  return text.normalize("NFKD").replace(/[^\p{L}\p{N}]+/gu, "-").replace(/^-+|-+$/g, "").toLowerCase().slice(0, 40) || "usb-disk";
}

// The disk of a storage plugged in when needed: the disks plugged in now to pick from (USB
// first, the others on demand), a UUID typed where the disks cannot be listed (a container),
// and whether plugging it in backs up. Picking a disk names the folder after it, until the
// folder is typed. { node, onPlug, value() }.
function diskPart(storage, location) {
  let chosen = storage.disk_uuid || "";
  let found = null;
  const list = el("div", { class: "disk-list", role: "radiogroup", "aria-label": t("disk.pick") });
  const others = toggle(t("disk.show_others"), false, "", () => draw());
  const manual = textInput(chosen, { class: "mono", placeholder: "2f6c1b2e-9a7d-…", spellcheck: "false" });
  location.addEventListener("input", () => delete location.dataset.auto);
  const suggest = (disk) => {
    if (location.value.trim() && location.dataset.auto !== "1") return;
    location.value = `${STATE.config.roots.repo[0] || "/backups"}/${folderOf(disk.label || `usb-${disk.uuid.slice(0, 8)}`)}`;
    location.dataset.auto = "1";
  };
  const same = (uuid) => uuid.toLowerCase() === chosen.toLowerCase();
  const draw = () => {
    clear(list);
    if (!found) {
      list.append(loading(2));
      return;
    }
    if (found.disks === null) {
      list.append(banner("info", t("disk.no_udev")), field(t("disk.uuid"), manual, t("disk.uuid_help")));
      others.hidden = true;
      return;
    }
    const shown = found.disks.filter((d) => d.usb || others.input.checked || same(d.uuid));
    if (!shown.length) list.append(empty("drive", t("disk.none")));
    for (const disk of shown) {
      const taken = Boolean(disk.storage) && disk.storage !== storage.id;
      const title = disk.label || disk.model || disk.name;
      const facts = [disk.model === title ? "" : disk.model, bytes(disk.size), disk.fs_type, disk.usb ? "USB" : "", ...disk.mounts.map((path) => t("disk.mounted_at", { path }))].filter(Boolean).join(" · ");
      const input = el("input", { type: "radio", name: "disk", value: disk.uuid, checked: same(disk.uuid), disabled: taken, onchange: () => {
        chosen = disk.uuid;
        suggest(disk);
      } });
      list.append(el("label", { class: `disk-option${taken ? " taken" : ""}` }, input, icon("drive"),
        el("span", { class: "grow stack-tight" },
          el("strong", { text: title }),
          el("small", { class: "muted", text: facts }),
          taken ? el("small", { class: "muted", text: t("disk.taken") }) : null)));
    }
    if (chosen && !found.disks.some((d) => same(d.uuid))) list.append(el("p", { class: "muted small", text: t("disk.chosen_away", { uuid: chosen }) }));
  };
  const load = async () => {
    found = null;
    draw();
    const answer = await api("GET", "/api/v1/disks");
    found = answer.ok ? answer.data : { disks: [] };
    draw();
  };
  load();
  const onPlug = named("on_plug", toggle(t("disk.on_plug"), storage.on_plug !== false, t("disk.on_plug_help")));
  const node = el("div", { class: "stack" },
    el("p", { class: "muted small", text: t("disk.intro") }),
    named("disk_uuid", el("div", { class: "stack" },
      el("div", { class: "inline-fields" }, el("strong", { class: "grow", text: t("disk.pick") }), button(t("action.look_again"), load, "secondary small", "refresh")),
      list, others)));
  return { node, onPlug, value: () => ({ disk_uuid: found && found.disks === null ? manual.value.trim() : chosen, on_plug: onPlug.input.checked }) };
}

// The steps that make the system mount a storage's disk when it is read, and unmount it
// after: a line of /etc/fstab and its automount started, each with a copy button.
function diskSetup(storage) {
  const disk = (STATE.status && STATE.status.disks && STATE.status.disks[storage.id]) || {};
  const line = disk.fstab_line || "";
  const steps = [
    [t("disk.step_fstab"), `echo ${shellWord(line)} | sudo tee -a /etc/fstab`],
    [t("disk.step_start"), `sudo systemctl daemon-reload && sudo systemctl start "$(systemd-escape --path --suffix=automount ${shellWord(storage.location)})"`],
  ];
  return el("div", { class: "stack" },
    el("p", { class: "muted", text: t("disk.setup_intro") }),
    ...steps.map(([text, command]) => commandStep(text, command)),
    el("p", { class: "muted small", text: t("disk.setup_after") }));
}

// The state of a storage's disk: plugged in (backing up, or done), or away since when.
function diskState(storage) {
  const disk = (STATE.status && STATE.status.disks && STATE.status.disks[storage.id]) || null;
  if (!disk) return null;
  if (disk.present && disk.running.length) return el("span", { class: "state late" }, icon("activity"), t("disk.backing_up"));
  if (disk.present) return el("span", { class: "state ok", title: disk.since ? when(disk.since) : "" }, icon("drive"), t("disk.plugged"));
  return el("span", { class: "state never", title: disk.since ? when(disk.since) : "" }, t("disk.away"));
}

// ---------------------------
//   Certificates
// ---------------------------

// Days before its end a certificate is shown as ending soon.
const CERT_SOON_DAYS = 30;

// One certificate: its subject, who signed it, until when, and its fingerprint.
function certificateRow(info) {
  const now = Date.now() / 1000;
  const ended = info.not_after && info.not_after < now;
  const soon = !ended && info.not_after && info.not_after < now + CERT_SOON_DAYS * 86400;
  const until = info.not_after ? t(ended ? "cert.ended" : "cert.until", { date: when(info.not_after) }) : "";
  return el("div", { class: "cert-row" },
    el("div", { class: "cert-head" }, icon("shield"), el("strong", { text: info.subject || t("cert.no_name") }),
      el("span", { class: "muted small", text: info.self_signed ? t("cert.self_signed") : t("cert.issued_by", { issuer: info.issuer || "?" }) })),
    until ? el("span", { class: `small${ended || soon ? " warn-text" : " muted"}`, text: until }) : null,
    el("code", { class: "mono small cert-print", text: `SHA-256 ${info.sha256}` }));
}

// A file of certificates as PEM text: a PEM file as it is, a DER file (.cer, .der) encoded.
async function pemOfFile(file) {
  const data = new Uint8Array(await file.arrayBuffer());
  const text = new TextDecoder().decode(data);
  if (text.includes("-----BEGIN")) return text;
  let binary = "";
  for (const byte of data) binary += String.fromCharCode(byte);
  const lines = btoa(binary).match(/.{1,64}/g) || [];
  return `-----BEGIN CERTIFICATE-----\n${lines.join("\n")}\n-----END CERTIFICATE-----\n`;
}

// The certificates of a storage: shown, taken from the server (trusted only once the user
// compared the fingerprint), read from a file, pasted, or taken away. address() is the
// server's address now in the form. value() gives the PEM text to save.
function certificatePart(storage, address) {
  let pem = storage.ca_cert || "";
  const list = el("div", { class: "stack-tight" });
  const pending = el("div", { class: "stack-tight" });
  const errorBox = el("p", { class: "error", role: "alert" });
  const text = el("textarea", { class: "mono small", rows: "6", spellcheck: "false", placeholder: "-----BEGIN CERTIFICATE-----" });
  text.value = pem;
  const draw = (infos) => {
    clear(list);
    if (!pem) list.append(el("p", { class: "muted small", text: t("cert.none") }));
    for (const info of infos) list.append(certificateRow(info));
    remove.hidden = !pem;
    text.value = pem;
  };
  // Check PEM text with the core and keep it (only its certificates).
  const take = async (candidate) => {
    errorBox.textContent = "";
    const answer = await api("POST", "/api/v1/certificates", { pem: candidate });
    if (!answer.ok) {
      errorBox.textContent = errorText(answer.data);
      return;
    }
    pem = answer.data.pem;
    clear(pending);
    draw(answer.data.certs);
  };
  const fetchIt = button(t("cert.fetch"), async () => {
    errorBox.textContent = "";
    clear(pending);
    if (!address().startsWith("https://")) {
      errorBox.textContent = t("error.cert_needs_https");
      return;
    }
    fetchIt.disabled = true;
    const answer = await api("POST", "/api/v1/certificates", { address: address() });
    fetchIt.disabled = false;
    if (!answer.ok) {
      errorBox.textContent = errorText(answer.data);
      return;
    }
    // Not trusted yet: the user compares the fingerprint with the server's own first.
    pending.append(banner("warning", t("cert.compare")), ...answer.data.certs.map(certificateRow),
      el("div", { class: "actions" },
        button(t("action.cancel"), () => clear(pending), "secondary small"),
        button(t("cert.trust"), () => take(answer.data.pem), "small", "check")));
  }, "secondary small", "download");
  const file = el("input", { type: "file", accept: ".pem,.crt,.cer,.der,application/x-pem-file,application/x-x509-ca-cert", hidden: "" });
  file.addEventListener("change", async () => {
    const chosen = file.files[0];
    file.value = "";
    if (chosen) await take(await pemOfFile(chosen));
  });
  const fromFile = button(t("cert.import"), () => file.click(), "secondary small", "upload");
  const remove = button(t("cert.remove"), () => {
    pem = "";
    clear(pending);
    draw([]);
  }, "secondary small", "trash");
  const pasted = more(t("cert.paste"), t("cert.paste_help"), text,
    el("div", { class: "actions" }, button(t("cert.use_text"), () => take(text.value), "secondary small", "check")));
  const node = el("details", { class: "advanced" }, el("summary", { text: t("cert.title") }),
    el("p", { class: "muted small", text: t(storage.kind === "rest" ? "cert.help_rest" : "cert.help_rclone") }),
    list, pending, errorBox,
    el("div", { class: "actions" }, storage.kind === "rest" ? fetchIt : null, fromFile, file, remove),
    pasted);
  node.open = Boolean(pem);
  draw(storage.ca_certs || []);
  return { node, value: () => pem };
}

// ---------------------------
//   Host keys of an SFTP server
// ---------------------------

// The file of an OpenSSH server holding its public key of each type.
const HOST_KEY_FILES = { "ssh-ed25519": "ssh_host_ed25519_key.pub", "ssh-rsa": "ssh_host_rsa_key.pub" };

// One key: its type and its fingerprint, as `ssh-keygen -l` prints it on the server.
function hostKeyRow(info) {
  return el("div", { class: "cert-row" },
    el("div", { class: "cert-head" }, icon("key"), el("strong", { text: info.kind })),
    el("code", { class: "mono small cert-print", text: info.sha256 }));
}

// The keys an SFTP storage's server may show: listed, taken from the server (trusted only
// once the user compared the fingerprint), pasted, or taken away. server() is the host and
// port now in the form. value() gives the text to save as the host_keys option.
function hostKeyPart(storage, server) {
  let keys = (storage.options || {}).host_keys || "";
  const list = el("div", { class: "stack-tight" });
  const pending = el("div", { class: "stack-tight" });
  const errorBox = el("p", { class: "error", role: "alert" });
  const text = el("textarea", { class: "mono small", rows: "4", spellcheck: "false", placeholder: "nas.lan ssh-ed25519 AAAAC3NzaC1lZDI1NTE5…" });
  const draw = (infos) => {
    clear(list);
    // Without a key of its own, a saved storage is checked against known_hosts, as before.
    if (!keys) list.append(el("p", { class: "muted small", text: t(storage.id ? "hostkey.none_saved" : "hostkey.none") }));
    for (const info of infos) list.append(hostKeyRow(info));
    remove.hidden = !keys;
  };
  // Keep what the core answered: the keys written again, and what to show of each.
  const keep = (data) => {
    keys = data.keys;
    text.value = "";
    clear(pending);
    draw(data.list);
  };
  const fetchIt = button(t("hostkey.fetch"), async () => {
    errorBox.textContent = "";
    clear(pending);
    const { host, port } = server();
    if (!host) {
      errorBox.textContent = t("hostkey.need_host");
      return;
    }
    fetchIt.disabled = true;
    const answer = await api("POST", "/api/v1/host-keys", { host, port });
    fetchIt.disabled = false;
    if (!answer.ok) {
      errorBox.textContent = errorText(answer.data);
      return;
    }
    // Not trusted yet: the user compares the fingerprint with the server's own first.
    const shown = answer.data.list[0] || {};
    const file = HOST_KEY_FILES[shown.kind] || "ssh_host_ecdsa_key.pub";
    pending.append(banner("warning", t("hostkey.compare", { file })), ...answer.data.list.map(hostKeyRow),
      el("div", { class: "actions" },
        button(t("action.cancel"), () => clear(pending), "secondary small"),
        button(t("hostkey.trust"), () => keep(answer.data), "small", "check")));
  }, "secondary small", "download");
  const remove = button(t("hostkey.remove"), () => {
    keys = "";
    clear(pending);
    draw([]);
  }, "secondary small", "trash");
  // Pasted text is checked by the core, and added to the keys already there.
  const usePasted = button(t("hostkey.use_text"), async () => {
    errorBox.textContent = "";
    const answer = await api("POST", "/api/v1/host-keys", { text: [keys, text.value].filter(Boolean).join("\n") });
    if (!answer.ok) {
      errorBox.textContent = errorText(answer.data);
      return;
    }
    keep(answer.data);
  }, "secondary small", "check");
  const pasted = more(t("hostkey.paste"), t("hostkey.paste_help"), text, el("div", { class: "actions" }, usePasted));
  const node = named("options.host_keys", el("div", { class: "stack-tight" },
    el("h3", { text: t("hostkey.title") }),
    el("p", { class: "muted small", text: t("hostkey.help") }),
    list,
    el("div", { class: "actions" }, fetchIt, remove),
    pending, errorBox,
    pasted));
  draw(storage.host_key_list || []);
  return { node, value: () => keys };
}

// ---------------------------
//   The guided setup
// ---------------------------

// The kinds most chosen, first in the grid when nothing is searched: this machine, a disk,
// the servers of one's own, the common clouds.
const POPULAR_KINDS = ["local", "usb", "rest", "sftp", "smb", "webdav", "s3", "b2", "drive", "onedrive"];

// The grid of kinds, with search and groups; onpick gets the kind. With nothing searched in
// every group, the most chosen come first under a title of their own.
function kindGrid(onpick) {
  const all = [...nativeKinds(), ...(STATE.providers || [])];
  let category = "all";
  const search = textInput("", { type: "search", placeholder: t("storage.search"), "aria-label": t("storage.search") });
  const grid = el("div", { class: "kind-grid" });
  const tile = (kind) => el("button", { type: "button", class: "kind", onclick: () => onpick(kind) }, kindTile(kind), el("span", { class: "kind-name", text: kind.name }), el("small", { class: "muted", text: kind.type }));
  const draw = () => {
    const wanted = search.value.trim().toLowerCase();
    clear(grid);
    const shown = all.filter((k) => (category === "all" || k.category === category) && (!wanted || `${k.name} ${k.type} ${k.description || ""}`.toLowerCase().includes(wanted)));
    if (category === "all" && !wanted) {
      const popular = POPULAR_KINDS.map((type) => shown.find((k) => k.type === type)).filter(Boolean);
      grid.append(el("h3", { class: "kind-group", text: t("storage.most_used") }), ...popular.map(tile),
        el("h3", { class: "kind-group", text: t("storage.every_kind") }), ...shown.filter((k) => !popular.includes(k)).map(tile));
      return;
    }
    for (const kind of shown) grid.append(tile(kind));
    if (!shown.length) grid.append(el("p", { class: "muted", text: t("storage.no_match") }));
  };
  search.addEventListener("input", draw);
  const groups = segmented(CATEGORIES.map((c) => [c, t(`storage.category_${c}`)]), category, (c) => {
    category = c;
    draw();
  });
  draw();
  return el("div", { class: "stack" }, search, groups, grid);
}

// Whether a test says that the storage lets the login in and does not show it its top, as a key made for one
// bucket: nothing is wrong with that.
function notShown(tested) {
  return tested.code === "storage_not_shown";
}

// What to say of the test of a storage that did not go well.
function testFailed(tested) {
  return notShown(tested) ? testError(tested) : t("storage.test_failed", { error: testError(tested) });
}

// Of one that went well: ready, or a folder that is not there yet, which the first plan makes.
function testWell(tested) {
  return t(tested.code === "storage_new" ? "storage.test_new" : "storage.test_ok");
}

// After a save: the test's outcome, and the next steps.
function savedStep(answer) {
  const storage = answer.storage;
  const tested = answer.tested || {};
  const ok = tested.state === "ok";
  const kind = kindOf({ ...storage });
  // A disk away is not tested: what to do to make it work comes first.
  const away = tested.waiting === "disk_absent";
  const fstab = storage.disk_uuid && STATE.status && STATE.status.disks && STATE.status.disks[storage.id] && STATE.status.disks[storage.id].fstab;
  return el("div", { class: "stack" },
    el("div", { class: "kind-head" }, kindTile(kind, storage), el("div", {}, el("strong", { text: storage.name }), el("p", { class: "muted small mono", text: storageWhere(storage) }))),
    away ? banner("info", t("disk.saved_away")) : ok ? banner("info", testWell(tested)) : banner(notShown(tested) ? "warning" : "error", testFailed(tested)),
    storage.disk_uuid && fstab !== true ? diskSetup(storage) : null,
    el("div", { class: "actions" },
      ok || away ? null : button(t("action.edit"), () => editStoragePanel({ ...storage, secret_set: storage.secret_names }), "secondary", "edit"),
      ok && storage.kind !== "rest" && tested.code !== "storage_new" ? button(t("action.browse_storage"), () => pickStoragePath(storage.id, "", () => {}), "secondary", "folder") : null,
      button(t("action.new_plan_here"), () => {
        closePanel();
        STATE.planStorage = storage.id;
        go("plans/new");
      }, "", "plus"),
      button(t("action.done"), closePanel, "secondary")));
}

// The guided setup in the side panel: kind, then form, then the test.
async function newStoragePanel() {
  await loadProviders();
  const body = el("div");
  const toForm = (kind) => {
    clear(body).append(button(t("action.back"), () => clear(body).append(kindGrid(toForm)), "link", "arrow_left"), storageForm(kind, null, async (answer) => {
      await refresh();
      clear(body).append(savedStep(answer));
      panelSaved();
    }));
  };
  body.append(kindGrid(toForm));
  openPanel(t("storage.new_title"), body, (goes) => {
    if (!goes && pageOf(location.hash) === "storages/new") history.replaceState(null, "", "#/storages");
  });
}

// Change a storage in the side panel.
async function editStoragePanel(shown) {
  await loadProviders();
  // As it is now: the page that offers this may have been drawn before it changed.
  const storage = storageOf(shown.id) || shown;
  const kind = kindOf(storage);
  const body = el("div");
  if (fromFile("storages", storage.name)) body.append(fromFileBanner("storage"));
  body.append(storageForm(kind, storage, async (answer) => {
    await refresh();
    clear(body).append(savedStep(answer));
    panelSaved();
  }));
  openPanel(t("storage.edit_title", { name: storage.name }), body);
}

// Test a storage now.
async function testStorage(storage) {
  const answer = await api("POST", `/api/v1/storages/${storage.id}/test`);
  if (answer.ok && answer.data.waiting === "disk_absent") {
    toast(t("disk.away_test"), "info");
    return;
  }
  const ok = answer.ok && answer.data.state === "ok";
  toast(ok ? testWell(answer.data) : testFailed(answer.data), ok ? "ok" : notShown(answer.data) ? "warning" : "error");
  await refresh();
}

// Delete a storage after a confirmation (its data stays).
async function deleteStorage(storage) {
  if (!(await confirmDialog(t("storage.delete_title", { name: storage.name }), t("storage.delete_text"), t("action.delete"), true))) return;
  const answer = await api("DELETE", `/api/v1/storages/${storage.id}`);
  if (!answer.ok) toast(errorText(answer.data), "error");
  else toast(t("storage.deleted", { name: storage.name }), "ok");
  await refresh();
}

// ---------------------------
//   View
// ---------------------------

VIEWS.storages = async (view) => {
  setHeader(t("nav.storages"), null, can("admin") ? button(t("action.add_storage"), () => go("storages/new"), "", "plus") : null);
  await loadProviders();
  // Another page was drawn meanwhile, and the address is that page's.
  if (!view.isConnected) return;
  const storages = STATE.config.storages;
  const sizes = (STATE.board && STATE.board.sizes) || {};
  if (!storages.length) {
    view.append(card(null, null, empty("storage", t("storage.none"), can("admin") ? button(t("action.add_storage"), () => go("storages/new"), "", "plus") : null)));
  } else {
    view.append(el("div", { class: "storage-grid" }, storages.map((storage) => {
      const kind = kindOf(storage);
      const used = [...(sizes[storage.id] || [])].reverse().find((v) => typeof v === "number");
      return el("article", { class: "card storage", "data-id": storage.id },
        el("div", { class: "storage-head" }, kindTile(kind, storage), el("div", { class: "grow" }, el("strong", { text: storage.name }),
          el("p", { class: "storage-sub" }, el("span", { class: "muted small", text: kind.name }), testedChip(storage.tested)))),
        storage.append_only || fromFile("storages", storage.name) ? el("p", { class: "inline-badges" },
          storage.append_only ? el("span", { class: "badge info", title: t("storage.append_only_badge_help"), text: t("storage.append_only_badge") }) : null,
          fromFile("storages", storage.name) ? fromFileBadge() : null) : null,
        el("p", { class: "mono small muted ellipsis", title: storageWhere(storage), text: storageWhere(storage) }),
        storage.disk_uuid ? el("p", {}, diskState(storage)) : null,
        storage.inside ? el("p", { class: "small warning" }, icon("warning"), " ", t("storage.folder_inside", { folder: storage.location })) : null,
        // The system does not mount the disk yet: the steps, one click away.
        storage.disk_uuid && can("admin") && STATE.status.disks && STATE.status.disks[storage.id] && STATE.status.disks[storage.id].fstab === false
          ? el("div", { class: "stack-tight" },
            el("p", { class: "small warning" }, icon("warning"), " ", t("disk.not_set_up")),
            button(t("action.how_set_up"), () => openDialog(t("disk.setup_title", { name: storage.name }), diskSetup(storage)), "link small"))
          : null,
        facts([[t("storage.plans"), number(storage.plans)], [t("storage.used"), bytes(used)], [t("storage.max_concurrent"), number(storage.max_concurrent)]]),
        el("div", { class: "actions" },
          can("run") ? button(t("action.test"), () => testStorage(storage), "secondary small", "check") : null,
          can("admin") ? button(t("action.edit"), () => editStoragePanel(storage), "secondary small", "edit") : null,
          // A disk away has no folders to show (looking would only try to mount it).
          can("admin") && storage.kind !== "rest" && !(storage.disk_uuid && !(STATE.status.disks[storage.id] || {}).present)
            ? iconButton("folder", t("action.browse_storage"), () => pickStoragePath(storage.id, "", () => {}), "ghost") : null,
          can("admin") ? iconButton("trash", t("action.delete"), () => deleteStorage(storage), "ghost danger") : null));
    })));
  }
  if (STATE.route.id === "new" && can("admin")) await newStoragePanel();
  // A storage named by the address (from the dashboard or a plan's page): shown and lit up once.
  const named = STATE.route.id && STATE.route.id !== "new" ? view.querySelector(`.storage[data-id="${CSS.escape(STATE.route.id)}"]`) : null;
  if (named) {
    named.scrollIntoView({ block: "center" });
    requestAnimationFrame(() => named.classList.add("changed"));
  }
};
