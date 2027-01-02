// @ts-check
// The page itself, on a phone and on a desktop, in Chromium and in WebKit, the engine of
// Safari (the projects of playwright.config.js): nothing runs out of its box, and what beats
// goes on beating when its row is drawn again. They come after the tests of "flow", whose
// plan and snapshot they look at, and change nothing.
const crypto = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");
const { test, expect } = require("@playwright/test");

const root = /** @type {string} */ (process.env.E2E_ROOT);

// The pages looked at, as the fragments of their addresses.
const PAGES = ["", "plans", "plans/new", "storages", "storages/new", "activity", "report", "approvals", "settings", "settings/keys", "settings/security", "settings/backup", "settings/safeguards", "settings/notifications"];
// A setting with a path longer than a phone is wide: the line a closed restore names.
const LONG_ROOT = "/srv/a-folder-with-a-name-longer-than-the-screen-of-a-phone/and-another-one-in-it";

/** Log in with the test account, and wait for the dashboard. */
async function logIn(page) {
  await page.goto("/");
  await page.getByLabel("Username").fill("e2e");
  await page.getByLabel("Password", { exact: true }).fill("e2e-password-123");
  await page.getByRole("button", { name: "Log in" }).click();
  await expect(page.getByRole("heading", { name: "Dashboard" })).toBeVisible();
}

/** Change the JSON the server answers to GET address, before the page reads it. */
async function answerWith(page, address, change) {
  await page.route(`**${address}`, async (route) => {
    if (route.request().method() !== "GET") return route.continue();
    const response = await route.fetch();
    const data = await response.json();
    change(data);
    return route.fulfill({ response, json: data });
  });
}

/** The alerts under the bell, open. They open by themselves for an alert not seen yet in this
 * session (one whose words changed is such an alert), so the bell is pressed only when they
 * are closed, once it says how many there are. */
async function showAlerts(page) {
  await expect(page.locator("#alerts-button")).toHaveAttribute("aria-label", /attention/);
  if (!(await page.locator("#alerts").evaluate((node) => node.matches(":popover-open")))) await page.locator("#alerts-button").click();
}

/** The one-time code of a base32 secret now, as an authenticator app makes it (RFC 6238: SHA-1, six digits, 30 seconds). */
function oneTimeCode(secret) {
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
  const bits = [...secret].map((letter) => alphabet.indexOf(letter).toString(2).padStart(5, "0")).join("");
  const key = Buffer.from((bits.match(/.{8}/g) || []).map((byte) => parseInt(byte, 2)));
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30_000)));
  const mac = crypto.createHmac("sha1", key).update(counter).digest();
  const offset = mac[mac.length - 1] & 15;
  return String((mac.readUInt32BE(offset) & 0x7fffffff) % 1_000_000).padStart(6, "0");
}

/** What runs out of its box, or of the screen, in words; what scrolls in its own box is fine. */
function overflows(page) {
  return page.evaluate(() => {
    const found = [];
    const html = document.documentElement;
    if (html.scrollWidth > html.clientWidth) found.push(`the page is ${html.scrollWidth} wide on ${html.clientWidth}`);
    const boxes = document.querySelectorAll(".banner, .card, .hint, .field, .setting-group, .restore-box, #dialog-body");
    for (const box of boxes) {
      const edge = box.getBoundingClientRect().right + 1;
      for (const node of box.querySelectorAll("*")) {
        const place = node.getBoundingClientRect();
        if (!place.width || place.right <= edge) continue;
        let scrolls = false;
        for (let up = node.parentElement; up && up !== box && !scrolls; up = up.parentElement) scrolls = getComputedStyle(up).overflowX !== "visible";
        if (!scrolls) found.push(`${node.tagName}.${node.className} is ${Math.round(place.right - edge)} out of ${box.className || box.id}`);
      }
    }
    return found;
  });
}

/** Serve a history of count operations, the newest first, as the core does: the filters look at
 * all of it. The oldest is the only restore; every fifth failed. What was asked, in asked. */
async function longHistory(page, count, asked = []) {
  const state = { operations: [] };
  await page.route("**/api/v1/operations?*", async (route) => {
    const response = await route.fetch();
    const query = new URL(route.request().url()).searchParams;
    asked.push(query);
    if (!state.operations.length) {
      const config = await (await page.request.get("/api/v1/config")).json();
      const plan = config.plans[0].id;
      const now = Math.floor(Date.now() / 1000);
      state.operations = Array.from({ length: count }, (_, n) => ({ id: count - n, kind: n === count - 1 ? "restore" : "backup", plan, repo: plan, trigger: "schedule", status: n % 5 === 4 ? "failed" : "success", queued: now - n * 3600, started: now - n * 3600, ended: now - n * 3600 + 60, attempt: 1, summary: null, error: null, error_code: null }));
    }
    const all = state.operations.filter((op) => ["plan", "repo", "kind", "status"].every((key) => !query.get(key) || op[key] === query.get(key)));
    const before = Number(query.get("before")) || Infinity;
    const operations = all.filter((op) => op.id < before).slice(0, Math.min(500, Number(query.get("limit") || 100)));
    const json = query.get("meta") === "1"
      ? { operations, total: all.length, newer: all.filter((op) => op.id >= before).length, kinds: [...new Set(state.operations.map((op) => op.kind))].sort() }
      : operations;
    return route.fulfill({ response, json });
  });
  return state;
}

/** The page sees an operation that goes on elsewhere while .running is true. */
async function operationElsewhere(page) {
  const state = { running: false };
  await answerWith(page, "/api/v1/status", (status) => {
    status.operations = state.running ? [{ id: 999999, kind: "check", plan: null, repo: "other", status: "running", queued: 1, started: 1 }] : [];
  });
  return state;
}

/** Wait until the page has read the status twice more: what one of them changes is drawn. */
async function twoStatuses(page) {
  for (let turn = 0; turn < 2; turn += 1) await page.waitForResponse("**/api/v1/status");
}

/** Hold the pages that come next, as a machine with much to do does: count() says how many wait,
 * release() draws them, and those after them as they come. */
async function holdPages(page) {
  await page.evaluate(() => {
    const held = Object.assign(window, { held: [] }).held;
    document.startViewTransition = (draw) => /** @type {any} */ ({ ready: Promise.resolve(held.push(draw)) });
  });
  return {
    count: () => page.evaluate(() => /** @type {any} */ (window).held.length),
    release: () => page.evaluate(() => {
      document.startViewTransition = undefined;
      return Promise.all(/** @type {any} */ (window).held.splice(0).map((draw) => draw()));
    }),
  };
}

/** The names of values left in the texts of the page ("{address}"): their value was not given. */
function placeholders(page) {
  return page.evaluate(() => document.body.innerText.match(/\{[a-z_]+\}/g) || []);
}

/** The list of the parts of the plan editor, which a phone shows in place of the one that is open. */
async function openList(editor) {
  await expect(editor.locator(".editor-grid")).toBeVisible();
  const back = editor.getByRole("button", { name: "The plan", exact: true });
  if (await back.isVisible()) await back.click();
}

/** Open a part of the plan editor from the list of them. A page that has just come fades in, and
 * a click on it in that moment is lost: it is made again, as a person does. */
async function openPart(editor, name) {
  await openList(editor);
  await expect(async () => {
    await editor.getByRole("button", { name: new RegExp(`^${name}\\b`) }).click({ timeout: 5000 });
    await expect(editor.getByRole("heading", { name, level: 2, exact: true })).toBeVisible({ timeout: 2000 });
  }).toPass();
}

/** Choose a storage in a plan's Where. That one is on the disk of the files is said a moment later: a row may move
 * under a click, which is then of none. */
async function chooseStorage(view, name) {
  const one = view.page().getByRole("radio", { name, exact: true });
  await expect(async () => {
    await view.locator(".storage-option", { has: one }).click({ timeout: 5000 });
    await expect(view.getByRole("radio", { name, exact: true })).toBeChecked({ timeout: 1000 });
  }).toPass();
}

/** What the list of the plan editor says of its parts: { What: "…", Where: "…" }. */
function outline(page) {
  return page.locator(".outline-row").evaluateAll((rows) => Object.fromEntries(rows.map((row) => [
    row.querySelector(".outline-name").firstChild.textContent,
    [...row.querySelectorAll(".outline-now, small:not([hidden]), .badge:not([hidden])")].map((node) => node.textContent).join(" | ").replace(/\s/g, " "),
  ])));
}

/** Leave a form half written for another page, as a person does: the page asks first, and goes
 * there once its question is answered. */
async function leaveHalfWritten(page, address) {
  await page.goto(address);
  const question = page.getByRole("dialog", { name: "Discard the changes?" });
  await question.getByRole("button", { name: "Discard" }).click();
  await expect(question).toBeHidden();
  await expect(page).toHaveURL(new RegExp(`${address}$`));
}

/** Open the page of the plan the "flow" tests made. */
async function openPlan(page) {
  await page.goto("/#/plans");
  await page.getByText("Documents", { exact: true }).first().click();
  await expect(page.getByRole("heading", { name: "Documents", level: 1 })).toBeVisible();
}

/** What went wrong in the scripts of the page during a test: nothing may. */
let wrong = [];
test.beforeEach(({ page }) => {
  wrong = [];
  page.on("pageerror", (error) => wrong.push(String(error)));
});
test.afterEach(async ({ page }) => {
  expect(await placeholders(page), "texts whose values were not given").toEqual([]);
  expect(wrong, "errors of the page's scripts").toEqual([]);
  // An answer changed on its way (answerWith) may be under way still: that the page is gone is no failure.
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("one goes from page to page faster than they fade in, and nothing goes wrong", async ({ page }) => {
  await logIn(page);
  await page.evaluate(() => ["plans", "storages", "activity", "report", "settings", "plans"].forEach((name) => (location.hash = `#/${name}`)));
  await expect(page.getByRole("heading", { name: "Plans", level: 1 })).toBeVisible();
  await expect(page.locator("#view > .view-page")).toHaveCount(1);
});

test("no page runs out of the screen", async ({ page }) => {
  await logIn(page);
  for (const [turn, name] of PAGES.entries()) {
    // A new address, not only a new fragment: the page is loaded, and what it reads has come.
    await page.goto(`/?page=${turn}#/${name}`, { waitUntil: "networkidle" });
    await expect(page.locator("#view > *").first()).toBeVisible();
    await expect(page.locator("#view .skeleton")).toHaveCount(0);
    expect(await overflows(page), `#/${name}`).toEqual([]);
    expect(await placeholders(page), `#/${name}`).toEqual([]);
  }
});

/** What somebody who does not see the page is told only the kind of: a button, a field, the head of a
 * column with no name; what is called otherwise than what is written on it, which is what somebody who
 * speaks to the computer says; and the titles that come after one more than a level above them. */
async function nameless(page) {
  const tree = await page.locator("body").ariaSnapshot();
  const kinds = /^(button|link|textbox|searchbox|combobox|listbox|checkbox|radio|switch|spinbutton|slider|progressbar|tab|menuitem|dialog|region|columnheader)(?=:| \[|$)/;
  const without = tree.split("\n").map((line) => line.trim().replace(/^- /, "")).filter((line) => kinds.test(line));
  const skipped = await page.evaluate(() => {
    const titles = [...document.querySelectorAll("h1, h2, h3, h4, h5, h6")].filter((node) => node.checkVisibility()).map((node) => [Number(node.tagName[1]), node.textContent]);
    return titles.filter(([level], at) => at && level > titles[at - 1][0] + 1).map(([level, text]) => `h${level} "${text}"`);
  });
  const otherwise = await page.evaluate(() => {
    const plain = (text) => text.toLowerCase().replace(/\s+/g, " ").trim();
    return [...document.querySelectorAll("a[aria-label], button[aria-label], summary[aria-label], [role][aria-label]")]
      .filter((node) => node.matches("a, button, summary, [role=button], [role=link], [role=tab], [role=menuitem]") && node.checkVisibility() && !plain(node.ariaLabel).includes(plain(node.innerText)))
      .map((node) => `"${plain(node.innerText)}" is called "${node.ariaLabel}"`);
  });
  return [...without, ...otherwise, ...skipped];
}

test("everything one can press, fill in or read by columns has a name, on every page", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => (config.settings.ui_mode = "advanced"));
  await logIn(page);
  await openPlan(page);
  const plan = new URL(page.url()).hash.replace("#/", "");
  for (const [turn, name] of [...PAGES, plan, `${plan}/runs`, "activity/calendar", "activity/log", "settings/general", "settings/system", "settings/people", "settings/access", "plans/import"].entries()) {
    await page.goto(`/?page=${turn}#/${name}`, { waitUntil: "networkidle" });
    await expect(page.locator("#view > *").first()).toBeVisible();
    await expect(page.locator("#view .skeleton")).toHaveCount(0);
    expect(await nameless(page), `#/${name}`).toEqual([]);
  }
});

test("the compliance table scrolls with the keyboard", async ({ page }) => {
  await answerWith(page, "/api/v1/report?**", (report) => (report.plans = Array.from({ length: 60 }, (_, at) => ({ ...report.plans[0], name: `Plan ${at + 1}` }))));
  await logIn(page);
  await page.goto("/#/report");
  const table = page.locator("#view .table-scroll");
  await expect(table.getByText("Plan 60", { exact: true })).toBeAttached();
  // A page that opens gives the keyboard to its title.
  await expect(page.locator("#title")).toBeFocused();
  await table.focus();
  await expect(table).toBeFocused();
  // On a desktop the box scrolls, and may go on under the window (Firefox does not bring it whole into
  // sight); on a phone it is as long as its rows, and the page does.
  const under = () => table.getByText("Plan 60", { exact: true }).evaluate((node) => {
    const box = node.closest(".table-scroll");
    return node.getBoundingClientRect().bottom > (box.scrollHeight > box.clientHeight ? box.getBoundingClientRect().bottom : innerHeight);
  });
  expect(await under()).toBe(true);
  await page.keyboard.press("End");
  await expect.poll(under).toBe(false);
});

test("the dates under a chart do not run into each other", async ({ page }) => {
  await logIn(page);
  await page.goto("/#/plans");
  await page.getByText("Documents", { exact: true }).first().click();
  const chart = page.locator(".card", { has: page.getByRole("heading", { name: "Added by each backup" }) });
  await expect(chart.locator(".axis-labels span").last()).not.toBeEmpty();
  for (const axis of await page.locator(".axis-labels").all()) {
    // Each label's words, not its box: a word wider than its box shows outside it.
    const words = await axis.evaluate((node) => [...node.querySelectorAll("span")].filter((label) => label.textContent).map((label) => {
      const range = document.createRange();
      range.selectNodeContents(label);
      const { left, right, height } = range.getBoundingClientRect();
      return { left, right, lines: Math.round(height / (parseFloat(getComputedStyle(label).fontSize) * 1.45)) };
    }));
    for (let i = 1; i < words.length; i++) expect(words[i].left - words[i - 1].right).toBeGreaterThan(4);
    for (const { lines } of words) expect(lines).toBeLessThanOrEqual(2);
  }
  expect(await overflows(page)).toEqual([]);
});

test("the files new and changed in a snapshot are counted on one line", async ({ page }) => {
  await logIn(page);
  await openPlan(page);
  const counts = page.locator(".file-counts").first();
  await expect(counts).toHaveText(/^\+\d+~\d+$/);
  const [added, changed] = await counts.evaluate((node) => [...node.children].map((one) => one.getBoundingClientRect().top));
  expect(added).toBe(changed);
});

test("the first date of a chart is under its first bar, and the last one under the last", async ({ page }) => {
  await logIn(page);
  // Few of them leave room on their left; from ten on they fill the chart.
  for (const count of [3, 8, 10, 14, 30]) {
    const under = await page.evaluate((n) => {
      const chart = stackedBars(Array.from({ length: n }, (_, i) => ({ label: `Dec ${i + 1}`, parts: { added: 5 } })), [["added", "Data added", "fill-accent"]], "Data added");
      document.getElementById("view").replaceChildren(chart);
      const edges = (node) => {
        const range = document.createRange();
        range.selectNodeContents(node);
        return range.getBoundingClientRect();
      };
      const [first, last] = [...chart.querySelectorAll(".axis-labels span")].map(edges);
      const bars = [...chart.querySelectorAll(".bar .hit")].map((bar) => bar.getBoundingClientRect());
      const within = (x, bar) => x >= bar.left - 1 && x <= bar.right + 1;
      return [within(first.left, bars[0]), within(last.right, bars.at(-1))];
    }, count);
    expect(under, `of ${count}`).toEqual([true, true]);
  }
});

test("a notice keeps a long setting inside its box", async ({ page }) => {
  // A server where a restore over files is closed, but for a folder with a long name.
  let kind = "package";
  await answerWith(page, "/api/v1/status", (status) => (status.update.kind = kind));
  await answerWith(page, "/api/v1/config", (config) => {
    config.roots.inplace = [LONG_ROOT];
  });
  await logIn(page);
  await page.goto("/#/plans");
  await page.getByText("Documents", { exact: true }).first().click();
  await page.getByRole("button", { name: "Browse", exact: true }).first().click();
  const snapshot = page.getByRole("dialog");
  const parts = path.join(root, "data", "docs").split("/").filter(Boolean);
  for (const [depth, part] of parts.entries()) {
    await snapshot.locator("table.files").getByRole("button", { name: part, exact: true }).click();
    await expect(snapshot.locator(".path-crumbs button")).toHaveCount(depth + 2);
  }
  await snapshot.getByRole("radio", { name: "Where they were" }).click();
  const notice = snapshot.locator(".banner");
  await expect(notice).toContainText(`sudo quickrest allow --restart --in-place ${root}/data`);
  expect(await overflows(page)).toEqual([]);
  // One that was not installed with that file has a line for whatever gives it its environment.
  kind = "other";
  await page.evaluate(() => refresh());
  await snapshot.getByRole("radio", { name: "A new folder" }).click();
  await snapshot.getByRole("radio", { name: "Where they were" }).click();
  await expect(notice).toContainText(`RESTORE_INPLACE_ROOTS=${LONG_ROOT}`);
  await expect(notice).toContainText("/etc/quickrest/env");
  // In a container the folders are read only as well, as its compose file has them.
  kind = "docker";
  await page.evaluate(() => refresh());
  await snapshot.getByRole("radio", { name: "A new folder" }).click();
  await snapshot.getByRole("radio", { name: "Where they were" }).click();
  await expect(notice).toContainText("take :ro away from the volumes that hold them");
  await expect(notice).toContainText(`RESTORE_INPLACE_ROOTS=${LONG_ROOT}`);
  expect(await overflows(page)).toEqual([]);
});

test("a failed operation says which disk is full, once, and what to do", async ({ page }) => {
  const log = ["Started backup", "Save(<data/aa>) failed: write /repo/data/64/aa-tmp-596: no space left on device", "Fatal: unable to save snapshot"];
  let code = "storage_full";
  await answerWith(page, "/api/v1/operations/*", (op) => Object.assign(op, { status: "failed", error_code: code, error: log.at(-1), log }));
  await logIn(page);
  const { id } = await page.evaluate(async () => {
    const plan = STATE.config.plans.find((one) => one.name === "Documents");
    return (await api("GET", `/api/v1/operations?kind=backup&plan=${plan.id}&limit=1`)).data.at(-1);
  });
  const details = page.getByRole("dialog");
  const open = async () => {
    await page.evaluate((one) => showOperation(one), id);
    await expect(details.locator("pre.log")).toContainText("no space left on device");
  };
  await open();
  await expect(details.getByText("The storage is full")).toHaveCount(1);
  // What is there comes back all the same: said first, for who looks for a file.
  await expect(details.locator(".hint")).toContainText("What is in it can be restored. To back up there again, free some room in it, or keep fewer snapshots and prune.");
  await expect(details.locator(".hint").getByRole("button", { name: "Open the storage" })).toBeVisible();
  expect(await overflows(page)).toEqual([]);
  // On a phone too the words are no column of some letters beside the button.
  const [box, words] = await Promise.all([".hint", ".hint p"].map((one) => details.locator(one).boundingBox()));
  expect(words.width).toBeGreaterThan(box.width / 2);
  code = "storage_read_only";
  await open();
  await expect(details.locator(".hint")).toContainText("restore what you need first, then look at the disk");
  // The disk of a restore, or this machine's own, is not the storage; an older one says it by its log alone.
  for (const [now, words, hints] of [["storage_read_only", "The storage is read-only: nothing can be written there.", 1], ["restore_full", "The disk where the files go is full", 0], ["machine_full", "A disk of this machine is full", 0], ["storage_auth", "The server no longer takes the login that the storage has", 1], ["restic_failed", "The storage is full: free some room, or prune the repository.", 1]]) {
    code = now;
    await open();
    await expect(details.getByText(words)).toHaveCount(1);
    await expect(details.locator(".hint")).toHaveCount(hints);
  }
});

test("a restore where the disk is not mounted is refused, and goes on only if one says so", async ({ page }) => {
  const asked = [];
  const refused = { error: "restore_unmounted", problems: [{ field: "", code: "restore_unmounted", params: { text: "nas.lan:/a-share-with-a-long-name is not mounted at /mnt/nas" } }] };
  const seen = { add: 1, replace: 0, delete: 0, same: 0, bytes: 20, free: 5e9, changes: [], truncated: false, partial: false, spared: [] };
  await page.route("**/api/v1/repos/*/restore**", (route) => {
    const body = route.request().postDataJSON();
    asked.push([route.request().url().endsWith("/preview") ? "preview" : "restore", body.into, Boolean(body.without_disk)]);
    if (!body.without_disk) return route.fulfill({ status: 409, json: refused });
    return asked.at(-1)[0] === "preview" ? route.fulfill({ json: seen }) : route.fulfill({ status: 202, json: { id: 1, kind: "restore", status: "queued" } });
  });
  await logIn(page);
  await openPlan(page);
  const { id } = (await (await page.request.get("/api/v1/config")).json()).plans.find((plan) => plan.name === "Documents");
  const [newest] = await (await page.request.get(`/api/v1/repos/${id}/snapshots`)).json();
  const folder = path.join(root, "data", "docs");
  await page.evaluate(([plan, snapshot, at]) => browseSnapshot(plan, planOf(plan), snapshot, at), [id, newest, folder]);
  const box = page.getByRole("dialog").locator(".restore-box");
  const button = (name) => box.getByRole("button", { name, exact: true });
  const notice = box.locator(".banner");
  // Over files the preview comes first: it says so, and there is nothing to press but that.
  await box.getByRole("radio", { name: "Where they were" }).click();
  await button("Preview").click();
  await expect(notice).toContainText("not mounted: they would be written on the disk under it");
  await expect(notice).toContainText("nas.lan:/a-share-with-a-long-name is not mounted at /mnt/nas");
  await expect(button("Restore")).toHaveCount(0);
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".restore-box .banner")).toEqual([]);
  // Asked so: the preview, with what it means still in sight, then the restore.
  await button("Write there all the same").click();
  await expect(notice).toHaveText("The disk or the share is not mounted: the files go on the disk under it.");
  await expect(box.locator(".restore-preview")).toBeVisible();
  // Another choice is another restore: one says it again.
  await box.getByRole("radio", { name: "Replace the older" }).click();
  await expect(notice).toHaveCount(0);
  await button("Preview").click();
  await expect(button("Write there all the same")).toBeVisible();
  // A new folder is restored at once, and says it then.
  await box.getByRole("radio", { name: "A new folder" }).click();
  await button("Restore").click();
  await button("Write there all the same").click();
  await expect(box.locator(".restore-preview")).toBeVisible();
  await button("Restore").click();
  await expect(box).toBeHidden();
  expect(asked).toEqual([
    ["preview", "in_place", false], ["preview", "in_place", true], ["preview", "in_place", false],
    ["restore", "new", false], ["preview", "new", true], ["restore", "new", true],
  ]);
});

test("a restore over files that does not seem to fit goes on once one agrees", async ({ page }) => {
  // The thin disk of a virtual machine: 3 GiB in size, and most of it holes.
  const GIB = 1024 ** 3;
  const seen = { add: 1, replace: 0, delete: 0, same: 0, bytes: 3 * GIB, free: GIB, changes: [], truncated: false, partial: false, spared: [], untouched: ["/srv/repos/documents"] };
  let restored = 0;
  await page.route("**/api/v1/repos/*/restore**", (route) => {
    if (route.request().url().endsWith("/preview")) return route.fulfill({ json: seen });
    restored += 1;
    return route.fulfill({ status: 202, json: { id: 1, kind: "restore", status: "queued" } });
  });
  await logIn(page);
  await openPlan(page);
  const { id } = (await (await page.request.get("/api/v1/config")).json()).plans.find((plan) => plan.name === "Documents");
  const [newest] = await (await page.request.get(`/api/v1/repos/${id}/snapshots`)).json();
  await page.evaluate(([plan, snapshot, at]) => browseSnapshot(plan, planOf(plan), snapshot, at), [id, newest, path.join(root, "data", "docs")]);
  const box = page.getByRole("dialog").locator(".restore-box");
  const button = (name) => box.getByRole("button", { name, exact: true });
  await box.getByRole("radio", { name: "Where they were" }).click();
  await button("Preview").click();
  await expect(box).toContainText("3 GiB to write, but only 1 GiB free there: not enough space.");
  await expect(button("Restore")).toBeDisabled();
  // A repository inside what is restored is left alone, and named.
  await expect(box.locator(".restore-preview")).toContainText("or a file of its own./srv/repos/documents");
  expect(await overflows(page)).toEqual([]);
  await box.getByText("Go on though it may not fit").click();
  await box.getByLabel("Password").fill("e2e-password-123");
  await button("Restore").click();
  await expect(box).toBeHidden();
  expect(restored).toBe(1);
});

test("a file downloaded from a backup is in the audit log, with who took it", async ({ page }) => {
  // The log is of advanced mode; the server saves nothing.
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
  });
  await logIn(page);
  const lines = async (since = 0) => (await page.request.get(`/api/v1/logs?since=${since}`)).json();
  const last = (await lines()).at(-1).seq;
  await openPlan(page);
  const { id } = (await (await page.request.get("/api/v1/config")).json()).plans.find((plan) => plan.name === "Documents");
  const [newest] = await (await page.request.get(`/api/v1/repos/${id}/snapshots`)).json();
  // The snapshot opened at the file's folder: every folder above it takes restic a second.
  const folder = path.join(root, "data", "docs");
  await page.evaluate(([plan, snapshot, at]) => browseSnapshot(plan, planOf(plan), snapshot, at), [id, newest, folder]);
  const row = page.getByRole("dialog").locator("table.files tr").filter({ has: page.getByText("note.txt", { exact: true }) });
  const [file] = await Promise.all([page.waitForEvent("download"), row.getByRole("link", { name: "Download" }).click()]);
  const text = fs.readFileSync(await file.path());
  expect(text.toString()).toContain("the end-to-end test");
  // With its size, for the browser to tell how much is left, and one that is cut short.
  expect(new URL(file.url()).searchParams.get("size")).toBe(String(text.length));
  // One line for one download, and none for the folders opened on the way.
  const taken = (await lines(last)).filter((line) => line.source === "audit" && line.text.startsWith("Download"));
  expect(taken.map((line) => line.text)).toEqual([expect.stringMatching(/^Download from snapshot [0-9a-f]{8} of Documents by "e2e" from "[0-9a-f.:]+": ".+"$/)]);
  expect(taken[0].text).toContain(`: "${folder}/note.txt"`);
  await page.goto("/#/activity/log");
  await page.getByLabel("Source").selectOption({ label: "Audit: who did what" });
  await expect(page.locator("pre.log")).toContainText(taken[0].text);
  await expect(page.locator("pre.log")).not.toContainText("[gateway]");
});

test("a REST server's address with too many folders is said where the plan is written and where it failed", async ({ page }) => {
  // The plan of the flow, as if it were on a REST server that refused three folders.
  await answerWith(page, "/api/v1/config", (config) => {
    config.storages.push({ ...config.storages[0], id: "restrest", name: "REST", kind: "rest", location: "https://backup.example.com:8000/nas" });
    config.plans[0].storage = "restrest";
    config.plans[0].path = "home/docs";
    config.repos[0] = { ...config.repos[0], storage: "restrest", url: "rest:https://backup.example.com:8000/nas/home/docs", tested: { state: "failed", code: "repo_init_failed", at: 1 } };
  });
  await page.route("**/api/v1/operations?*", async (route) => {
    const response = await route.fetch();
    const json = await response.json();
    // The list alone, or a page of it with how many there are (meta=1).
    for (const op of Array.isArray(json) ? json : json.operations) Object.assign(op, { status: "failed", error_code: "repo_missing" });
    return route.fulfill({ response, json });
  });
  await answerWith(page, "/api/v1/operations/*", (op) => Object.assign(op, { status: "failed", error: "Fatal: repository does not exist", error_code: "repo_missing", log: ["Fatal: repository does not exist: unable to open config file"] }));
  await logIn(page);
  const said = /3 folders deep \(nas\/home\/docs\).*at most 2/;

  // On the plan's page, then in the details of a run that failed.
  await page.goto("/#/plans");
  await page.getByText("Documents", { exact: true }).first().click();
  await expect(page.locator("#banners").getByText(said)).toBeAttached();
  await page.getByRole("tab", { name: "Runs" }).click();
  await page.locator("#view tr.clickable").first().click();
  const details = page.getByRole("dialog");
  await expect(details.locator(".hint")).toContainText(said);
  expect(await overflows(page)).toEqual([]);

  // In the editor: the notice follows what is written, and the storage chosen.
  await details.getByRole("button", { name: "Edit the plan" }).click();
  const editor = page.locator("#panel");
  const folder = editor.getByLabel("Folder in the storage").first();
  const notice = editor.getByText(said);
  await folder.scrollIntoViewIfNeeded();
  await expect(notice).toBeVisible();
  expect(await overflows(page)).toEqual([]);
  await folder.fill("docs");
  await expect(notice).toBeHidden();
  await folder.fill("home/docs");
  await expect(notice).toBeVisible();
  // A local folder may be as deep as one likes.
  await editor.getByRole("radio", { name: "Local folder", exact: true }).check();
  await expect(notice).toBeHidden();
});

test("a repository that answers at an address with many folders gets no warning", async ({ page }) => {
  // A proxy before the REST server takes a folder away: the plan of the flow works there.
  let paths = [];
  await answerWith(page, "/api/v1/config", (config) => {
    const place = { storage: "restrest", path: "home/docs" };
    config.storages = [{ ...config.storages[0], id: "restrest", name: "REST", kind: "rest", location: "https://backup.example.com/nas" }];
    Object.assign(config.plans[0], place);
    config.repos[0] = { ...config.repos[0], ...place, url: "rest:https://backup.example.com/nas/home/docs", tested: { state: "ok", code: "", at: 1 } };
    paths = config.plans[0].paths;
  });
  await logIn(page);
  const notice = page.getByText(/folders deep \(nas\/home\//);

  // The editor: silent on the address that works, not on another one.
  await page.goto("/#/plans");
  await page.getByText("Documents", { exact: true }).first().click();
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  const editor = page.locator("#panel");
  await openPart(editor, "Where");
  const folder = editor.getByLabel("Folder in the storage").first();
  await expect(folder).toHaveValue("home/docs");
  await expect(notice).toHaveCount(0);
  await folder.fill("home/other");
  await expect(notice).toBeVisible();
  await folder.fill("home/docs");
  await expect(notice).toHaveCount(0);

  // A repository just opened by the import works there too.
  await page.route("**/api/v1/storages/restrest/repository", (route) => route.fulfill({ json: { snapshots: 1, first: "2026-01-01T00:00:00Z", last: "2026-01-01T00:00:00Z", hosts: ["nas"], paths, excludes: [], config: false } }));
  await page.reload();
  await page.goto("/#/plans/import");
  await page.getByLabel("Folder in the storage").fill("home/old");
  await page.getByLabel("Its password").fill("the-password-of-it");
  await page.getByRole("button", { name: "Open the repository" }).click();
  await page.getByRole("button", { name: "Make a plan of it" }).click();
  await page.getByRole("button", { name: "Next" }).click();
  const imported = page.getByLabel("Folder in the storage").first();
  await expect(imported).toHaveValue("home/old");
  await expect(notice).toHaveCount(0);
  await imported.fill("home/new");
  await expect(notice).toBeVisible();
});

test("the maintenance of an append-only storage asks for the login that may delete", async ({ page }) => {
  // The plan's storage is an append-only bucket, then an SFTP server that is given a key.
  let kind = { rclone_type: "s3", options: { provider: "AWS" }, secret_set: ["access_key_id", "secret_access_key"] };
  await answerWith(page, "/api/v1/config", (config) => {
    for (const storage of config.storages) Object.assign(storage, { kind: "rclone", append_only: true }, kind);
  });
  let sent = null;
  await page.route("**/api/v1/repos/*/maintain", (route) => {
    sent = route.request().postDataJSON();
    return route.fulfill({ status: 400, json: { error: "login_invalid", problems: [] } });
  });
  const open = async () => {
    await page.goto("/#/plans");
    await page.reload();
    await page.getByText("Documents", { exact: true }).first().click();
    await page.getByRole("tab", { name: "Repositories" }).click();
    await page.locator(".repo-row").getByRole("button", { name: "More" }).click();
    await page.getByRole("menuitem", { name: "Maintenance" }).click();
  };
  const dialog = page.locator("#dialog");
  const run = async () => {
    await dialog.locator("input[autocomplete=current-password]").fill("e2e-password-123");
    await dialog.getByRole("button", { name: "Run the maintenance" }).click();
    await expect.poll(() => sent).not.toBeNull();
  };
  await logIn(page);
  await open();
  // A bucket's keys: both, neither shown as it is typed.
  await dialog.getByLabel("access key id").fill("AKIATEST");
  await dialog.getByLabel("secret access key").fill("may-delete");
  await expect(dialog.getByLabel("secret access key")).toHaveAttribute("type", "password");
  expect(await overflows(page)).toEqual([]);
  await run();
  expect(sent.login).toEqual({ access_key_id: "AKIATEST", secret_access_key: "may-delete" });

  // A user is typed in clear, and a private key keeps its lines.
  kind = { rclone_type: "sftp", options: { host: "nas.lan", user: "writer" }, secret_set: ["key_pem"] };
  sent = null;
  await open();
  await dialog.getByLabel("user", { exact: true }).fill("admin");
  await dialog.getByLabel("key pem").fill("-----BEGIN KEY-----\nabc\n-----END KEY-----\n");
  expect(await overflows(page)).toEqual([]);
  await run();
  expect(sent.login).toEqual({ user: "admin", key_pem: "-----BEGIN KEY-----\nabc\n-----END KEY-----\n" });
});

test("a restore says what it waits for, and what becomes of the files when it is stopped", async ({ page }) => {
  await answerWith(page, "/api/v1/status", (status) => {
    const plan = status.plans[0]?.id || null;
    status.operations = [
      { id: 999998, kind: "check", plan: null, repo: plan, status: "running", queued: 1, started: 1, progress: {} },
      { id: 999999, kind: "restore", plan: null, repo: plan, status: "queued", queued: 2, progress: { phase: "waits_repository" } },
    ];
  });
  await logIn(page);
  const row = (kind) => page.locator(".op").filter({ hasText: kind });
  await expect(row("Restore")).toContainText("Waiting for an operation that has the repository alone");
  // What can be done with each stays on one line, at its end, however narrow it is.
  for (const kind of ["Restore", "Check"]) {
    const [details, stop, whole] = await Promise.all([row(kind).getByRole("button", { name: "Details" }), row(kind).getByRole("button", { name: "Cancel" }), row(kind)].map((one) => one.boundingBox()));
    expect(Math.abs(details.y + details.height / 2 - stop.y - stop.height / 2)).toBeLessThan(6);
    expect(whole.x + whole.width - stop.x - stop.width).toBeLessThan(12);
  }
  for (const [kind, told] of [["Restore", true], ["Check", false]]) {
    await row(kind).getByRole("button", { name: "Cancel" }).click();
    const dialog = page.locator("dialog[open]");
    await expect(dialog).toContainText("restic stops cleanly");
    expect((await dialog.innerText()).includes("The files it has written so far stay")).toBe(told);
    expect(await overflows(page)).toEqual([]);
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
  }
});

test("the dot of a running operation keeps its beat when its row is drawn again", async ({ page }) => {
  // A backup that runs for as long as the test looks: the page draws it again on each status.
  await answerWith(page, "/api/v1/status", (status) => {
    status.operations = [{ id: 999999, kind: "backup", plan: status.plans[0]?.id || null, repo: null, status: "running", queued: 1, started: 1, progress: { percent_done: 0.5 } }];
  });
  await logIn(page);
  await expect(page.locator(".op .badge.busy").first()).toBeVisible();
  // For three redraws: where on the page's clock the beat of each new dot began.
  const beats = await page.evaluate(async () => {
    const seen = new Map();
    const until = performance.now() + 13_000;
    while (performance.now() < until) {
      await new Promise(requestAnimationFrame);
      const badge = document.querySelector(".op .badge.busy");
      if (!badge || seen.has(badge)) continue;
      const beat = document.getAnimations().find((animation) => animation.effect.target === badge && animation.effect.pseudoElement === "::before");
      if (!beat || beat.currentTime === null) continue;
      const { duration } = beat.effect.getTiming();
      seen.set(badge, { duration, began: (((document.timeline.currentTime - beat.currentTime) % duration) + duration) % duration });
    }
    return [...seen.values()];
  });
  expect(beats.length).toBeGreaterThanOrEqual(3);
  for (const { duration, began } of beats) {
    const apart = Math.abs(began - beats[0].began);
    expect(Math.min(apart, duration - apart)).toBeLessThan(50);
  }
});

test("the operations show a page at a time, and the filters look at all of them", async ({ page }) => {
  const asked = [];
  const state = await longHistory(page, 130, asked);
  await page.route("**/api/v1/operations/remove", (route) => {
    const { ids } = route.request().postDataJSON();
    state.operations = state.operations.filter((op) => !ids.includes(op.id));
    return route.fulfill({ json: { removed: ids } });
  });
  // Choosing rows and the CSV are of advanced mode.
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
  });
  await logIn(page);
  await page.goto("/#/activity");
  const rows = page.locator("table.ops tbody tr");
  const foot = page.locator(".pager");
  const newer = foot.getByRole("button", { name: "Newer" });
  const older = foot.getByRole("button", { name: "Older" });
  await expect(rows).toHaveCount(25);
  await expect(foot).toContainText("1–25 of 130");
  await expect(newer).toBeDisabled();
  expect(await overflows(page)).toEqual([]);

  // The arrows are on one line, next to the rows they turn, and apart from each other.
  const [left, right] = [await newer.boundingBox(), await older.boundingBox()];
  expect(left && right && left.y === right.y && left.x + left.width <= right.x).toBe(true);

  // The next page takes the place of the first, its top in sight, and the way back is there.
  await older.click();
  await expect(foot).toContainText("26–50 of 130");
  await expect(rows).toHaveCount(25);
  await expect(page.getByRole("checkbox", { name: "Choose operation #105" })).toBeVisible();
  await expect(rows.first()).toBeInViewport();
  await newer.click();
  await expect(foot).toContainText("1–25 of 130");

  // The size of a page is kept in the browser.
  await foot.getByLabel("Rows per page").selectOption("100");
  await expect(rows).toHaveCount(100);
  await page.reload();
  await expect(foot).toContainText("1–100 of 130");
  await older.click();
  await expect(rows).toHaveCount(30);
  await expect(older).toBeDisabled();
  await foot.getByLabel("Rows per page").selectOption("25");
  await expect(foot).toContainText("1–25 of 130");

  // The only restore is the oldest operation: offered as a filter and found from the first page.
  await page.getByLabel("Operation", { exact: true }).selectOption({ label: "Restore" });
  await expect(rows).toHaveCount(1);
  await expect(foot).toBeHidden();
  await page.getByLabel("Result", { exact: true }).selectOption({ label: "Queued" });
  await expect(page.getByText("No operation matches these filters.")).toBeVisible();
  await page.getByLabel("Operation", { exact: true }).selectOption({ label: "Every operation" });
  await page.getByLabel("Result", { exact: true }).selectOption({ label: "Failed" });
  await expect(foot).toContainText("1–25 of 26");

  // The CSV holds every failed one, not the page: a line for each, and the names of the columns.
  const saved = page.waitForEvent("download");
  await page.getByRole("button", { name: "Export CSV" }).click();
  const csv = fs.readFileSync(await (await saved).path(), "utf8");
  expect(csv.trim().split(/\r?\n/)).toHaveLength(27);

  // What is chosen is of the page in sight: turning it chooses nothing unseen.
  await older.click();
  await expect(rows).toHaveCount(1);
  await newer.click();
  await page.getByRole("checkbox", { name: "Choose operation #126" }).check();
  await expect(page.getByText("1 chosen")).toBeVisible();
  await older.click();
  await expect(rows).toHaveCount(1);
  await expect(page.getByText("1 chosen")).toBeHidden();
  // The last row of the last page removed: the page before it shows.
  await rows.getByRole("checkbox").check();
  await page.getByRole("button", { name: "Remove from the history" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Delete" }).click();
  await expect(rows).toHaveCount(25);
  await expect(foot).toBeHidden();
  expect(state.operations).toHaveLength(129);
  expect(await overflows(page)).toEqual([]);
});

test("a plan's runs go past the latest ones, and stay on their page when the plan is drawn again", async ({ page }) => {
  await longHistory(page, 70);
  const elsewhere = await operationElsewhere(page);
  await logIn(page);
  await page.goto("/#/plans");
  await page.getByText("Documents", { exact: true }).first().click();
  await page.getByRole("tab", { name: "Runs" }).click();
  const rows = page.locator("table.ops tbody tr");
  const foot = page.locator(".pager");
  const older = foot.getByRole("button", { name: "Older" });
  await older.click();
  await expect(foot).toContainText("26–50 of 70");
  await older.click();
  await expect(foot).toContainText("51–70 of 70");
  await expect(rows).toHaveCount(20);
  // An operation starts elsewhere: the plan's page is drawn again, on the page it was.
  await rows.first().evaluate((node) => node.setAttribute("data-old", "1"));
  elsewhere.running = true;
  await expect(page.locator("[data-old]")).toHaveCount(0);
  await expect(foot).toContainText("51–70 of 70");
  // Another page and back: from the newest.
  await page.goto("/#/plans");
  await expect(page.getByRole("heading", { name: "Plans", level: 1 })).toBeVisible();
  await page.getByText("Documents", { exact: true }).first().click();
  await page.getByRole("tab", { name: "Runs" }).click();
  await expect(foot).toContainText("1–25 of 70");
});

test("the snapshots show a page at a time, and those chosen stay chosen", async ({ page }) => {
  const hex = (n) => n.toString(16).padStart(8, "0");
  await answerWith(page, "/api/v1/repos/*/snapshots?*", (answer) => {
    const one = answer.snapshots[0];
    answer.snapshots = Array.from({ length: 60 }, (_, n) => ({ ...one, id: hex(n + 1).repeat(8), short_id: hex(n + 1), time: new Date(Date.UTC(2026, 0, 1 + n)).toISOString() }));
  });
  const elsewhere = await operationElsewhere(page);
  await logIn(page);
  await page.goto("/#/plans");
  await page.getByText("Documents", { exact: true }).first().click();
  const rows = page.locator(".tabpane table.list tbody tr");
  const foot = page.locator(".pager");
  await expect(rows).toHaveCount(25);
  await expect(foot).toContainText("1–25 of 60");
  // The newest first; the oldest, on the last page, has none before it to compare with.
  await page.getByRole("checkbox", { name: hex(60) }).check();
  await foot.getByRole("button", { name: "Older" }).click();
  await foot.getByRole("button", { name: "Older" }).click();
  await expect(rows).toHaveCount(10);
  await expect(foot).toContainText("51–60 of 60");
  await expect(rows.first()).toBeInViewport();
  await page.getByRole("checkbox", { name: hex(1) }).check();
  const bar = page.locator(".chosen-actions");
  await expect(bar).toContainText("2 chosen · 1 on other pages");
  await expect(bar.getByRole("button", { name: "Compare" })).toBeEnabled();
  const [arrows, under] = [await foot.boundingBox(), await bar.boundingBox()];
  expect(arrows && under && under.y - (arrows.y + arrows.height)).toBeGreaterThan(4);
  const [left, right] = [await foot.getByRole("button", { name: "Newer" }).boundingBox(), await foot.getByRole("button", { name: "Older" }).boundingBox()];
  expect(left && right && left.y).toBe(right && right.y);
  expect(await overflows(page)).toEqual([]);
  // An operation starts elsewhere: the plan's page is drawn again, the same rows and choice.
  await rows.first().evaluate((node) => node.setAttribute("data-old", "1"));
  elsewhere.running = true;
  await expect(page.locator("[data-old]")).toHaveCount(0);
  await expect(foot).toContainText("51–60 of 60");
  await expect(page.getByRole("checkbox", { name: hex(1) })).toBeChecked();
  await expect(bar).toContainText("2 chosen · 1 on other pages");
  // The two compared are those chosen, the older first.
  const compared = page.waitForRequest("**/diff?*");
  await bar.getByRole("button", { name: "Compare" }).click();
  const query = new URL((await compared).url()).searchParams;
  expect([query.get("from"), query.get("to")]).toEqual([hex(1).repeat(8), hex(60).repeat(8)]);
});

test("two snapshots of the hour that comes twice are compared the older first", async ({ page }) => {
  // The end of the daylight saving time: 02:50, then 02:10 of the hour after.
  const [older, newer] = [["aaaaaaaa", "2026-10-25T02:50:00+02:00"], ["bbbbbbbb", "2026-10-25T02:10:00+01:00"]];
  await answerWith(page, "/api/v1/repos/*/snapshots?*", (answer) => {
    const one = answer.snapshots[0];
    answer.snapshots = [newer, older].map(([id, time]) => ({ ...one, id: id.repeat(8), short_id: id, time }));
  });
  await logIn(page);
  await openPlan(page);
  for (const [id] of [newer, older]) await page.getByRole("checkbox", { name: id }).check();
  const compared = page.waitForRequest("**/diff?*");
  await page.locator(".chosen-actions").getByRole("button", { name: "Compare" }).click();
  const query = new URL((await compared).url()).searchParams;
  expect([query.get("from"), query.get("to")]).toEqual([older, newer].map(([id]) => id.repeat(8)));
});

test("the calendar shows the runs of a month long past, and says when it cannot read them", async ({ page }) => {
  // A server whose latest operations are all of today, and whose last month had a failed backup.
  await longHistory(page, 600);
  const now = new Date();
  const at = new Date(now.getFullYear(), now.getMonth() - 1, 10, 3, 0).getTime() / 1000;
  let broken = false;
  await page.route("**/api/v1/calendar/past?*", async (route) => {
    if (broken) return route.fulfill({ status: 500, json: { error: "internal_error" } });
    const query = new URL(route.request().url()).searchParams;
    const inside = at >= Number(query.get("from")) && at <= Number(query.get("to"));
    return route.fulfill({ json: { runs: inside ? [{ id: 1, at, kind: "backup", plan: null, repo: null, status: "failed" }] : [], truncated: false } });
  });
  await logIn(page);
  await page.goto("/#/activity/calendar");
  await page.getByRole("button", { name: "Previous month" }).click();
  await expect(page.locator(".calendar .event.failed")).toHaveCount(1);
  await expect(page.locator(".calendar-day", { has: page.locator(".event.failed") }).locator(".calendar-date")).toHaveText("10");
  const problem = page.locator(".tabpane > p.error");
  await expect(problem).toBeHidden();
  broken = true;
  await page.getByRole("button", { name: "Previous month" }).click();
  await expect(problem).toBeVisible();
  expect(await overflows(page)).toEqual([]);
});

test("a newer release comes with the command of the program that installed this one", async ({ page }) => {
  let kind = "";
  await answerWith(page, "/api/v1/status", (status) => {
    status.update = { ...status.update, kind, newer: true, can_install: false, from_ui: false, current: "0.0.1", latest: { version: "9.9.9", url: "https://github.com/anto294/quickrest/releases/tag/v9.9.9" } };
  });
  for (const [installed, command] of [["apt", "sudo apt update && sudo apt install --only-upgrade quickrest"], ["dnf", "sudo dnf upgrade --refresh quickrest"], ["pacman", "sudo pacman -Syu"]]) {
    kind = installed;
    // The alerts open by themselves the first time an alert shows, then from the bell.
    if (installed === "apt") await logIn(page);
    else {
      await page.reload();
      await page.locator("#alerts-button").click();
    }
    await page.getByRole("button", { name: "How to update" }).first().click();
    const dialog = page.getByRole("dialog");
    await expect(dialog.locator("pre")).toHaveText(command);
    await expect(dialog).not.toContainText("update.how_");
    await expect(dialog).toContainText("repository");
    expect(await overflows(page)).toEqual([]);
  }
});

test("the alerts close with the last of them, and stay open while the page is read again", async ({ page }) => {
  await answerWith(page, "/api/v1/status", (status) => {
    status.update = { ...status.update, kind: "apt", newer: true, can_install: false, from_ui: false, current: "0.0.1", latest: { version: "9.9.9", url: "https://github.com/anto294/quickrest/releases/tag/v9.9.9" } };
  });
  await logIn(page);
  const alerts = page.locator("#alerts");
  await expect(alerts).toContainText("9.9.9");
  await page.evaluate(() => refresh());
  await expect(alerts).toContainText("9.9.9");
  await expect(alerts).toBeVisible();
  // To a page with none of its own, by its address: no click closes them on the way.
  await page.evaluate(() => { location.hash = "#/storages"; });
  await expect(page.getByRole("heading", { name: "Storages", level: 1 })).toBeVisible();
  await expect(alerts).toBeHidden();
  expect(await overflows(page)).toEqual([]);
});

test("an install from the package repository, with apt, dnf or pacman, can be updated from the page", async ({ page }) => {
  let kind = "";
  let allowed = false;
  let running = [];
  await answerWith(page, "/api/v1/status", (status) => {
    status.operations = running;
    status.update = { ...status.update, kind, from_repository: true, newer: true, can_install: allowed, from_ui: allowed, current: "0.0.1", latest: { version: "9.9.9", url: "https://github.com/anto294/quickrest/releases/tag/v9.9.9" } };
  });
  for (const installed of ["apt", "dnf", "pacman"]) {
    kind = installed;
    allowed = false;
    if (installed === "apt") await logIn(page);
    else await page.reload();
    // Not allowed yet: the command, and how to allow the update from the page.
    await showAlerts(page);
    await page.getByRole("button", { name: "How to update" }).first().click();
    const help = page.getByRole("dialog");
    await expect(help).toContainText("add UPDATE_FROM_UI=true to /etc/quickrest/env");
    // The dialog's own Close, below what it says (the cross at its top is named Close too).
    await help.getByRole("button", { name: "Close" }).last().click();
    // Allowed: Update now, which says what the server does, for every package manager.
    allowed = true;
    await page.reload();
    await showAlerts(page);
    await page.getByRole("button", { name: "Update now" }).first().click();
    const confirm = page.getByRole("dialog", { name: "Update to QuickRest 9.9.9" });
    await expect(confirm).toContainText("installs the new release from the package repository, checked against the repository's key");
    await expect(confirm).not.toContainText("APT");
    await expect(confirm).not.toContainText("Under way now");
    expect(await overflows(page)).toEqual([]);
    await confirm.getByRole("button", { name: "Cancel" }).click();
    // A backup that it would stop is named: a first one may have read for days. One that waits is not.
    const plan = await page.evaluate(() => STATE.config.plans[0].id);
    const op = { plan, repo: plan, trigger: "manual", queued: 1, progress: {} };
    running = [{ ...op, id: 9001, kind: "backup", status: "running", started: 1 }, { ...op, id: 9002, kind: "check", status: "running", started: 1 }];
    await page.reload();
    await showAlerts(page);
    await page.getByRole("button", { name: "Update now" }).first().click();
    await expect(confirm.locator(".banner")).toHaveText("Under way now: Documents. If it has run for hours or days, let it end first.");
    expect(await overflows(page)).toEqual([]);
    await confirm.getByRole("button", { name: "Cancel" }).click();
    running = [];
  }
});

test("a schedule made with the picker is one that the server takes, and is read back as it was made", async ({ page }) => {
  await logIn(page);
  const made = await page.evaluate(() => {
    const states = [{ mode: "off" }];
    for (const minute of [0, 7, 59]) {
      for (const hours of [[0], [3, 15], [1, 9, 23]]) states.push({ mode: "daily", hours, minute });
      for (const days of [[0], [1, 3, 5], [0, 1, 2, 3, 4, 5, 6]]) states.push({ mode: "weekly", days, hour: 23, minute });
      for (const day of ["first", "last", "2", "31"]) states.push({ mode: "monthly", day, hour: 0, minute });
      for (const every of EVERY_HOURS) states.push({ mode: "custom", kind: "hours", every, minute });
      for (const nth of [1, 5]) for (const [weekday] of WEEKDAYS) states.push({ mode: "custom", kind: "nth", weekday, nth, hour: 12, minute });
    }
    for (const every of EVERY_MINUTES) for (const [from, to] of [[0, 23], [8, 18], [9, 9]]) states.push({ mode: "custom", kind: "minutes", every, from, to });
    return states.map((state) => ({ state, cron: scheduleCron(state), again: parseSchedule(scheduleCron(state)), words: describeSchedule(scheduleCron(state)) }));
  });
  for (const { state, cron, again, words } of made) {
    expect(again, cron).toEqual(state);
    expect(words, cron).not.toMatch(/\{|undefined|NaN|Invalid/);
  }
  for (const { cron } of made.filter((one) => one.cron)) {
    expect((await page.request.get(`/api/v1/cron?expr=${encodeURIComponent(cron)}`)).status(), cron).toBe(200);
  }
  // Sunday written twice is one day: Saturday is not in it.
  expect(await page.evaluate(() => describeSchedule("30 2 * * 0,1,2,3,4,5,7"))).toMatch(/^(?!.*Saturday).*Friday, Sunday/);
});

test("whatever a plan or a storage is offered to choose, the server takes", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
  });
  await logIn(page);
  // The choices of each list, and the least and the most of each number, by the field they are of.
  const offered = (place) => place.evaluate((node) => {
    for (const part of node.querySelectorAll("details")) part.open = true;
    const found = [];
    // The lists of a schedule make one expression together.
    for (const field of node.querySelectorAll("[data-field]:not([data-field$=schedule])")) {
      const list = field.querySelector("select");
      const box = field.querySelector('input[type="number"]');
      if (list) found.push([field.dataset.field, [...list.options].map((option) => option.value)]);
      if (!list && box && box.min) found.push([field.dataset.field, [box.min, box.max]]);
    }
    return found;
  });
  // Without a name nothing is saved, and the server says what else is wrong.
  const refused = async (address, draft, fields) => {
    const wrong = [];
    for (const [field, values] of fields) {
      for (const value of values.filter((one) => one !== "custom")) {
        const data = structuredClone(draft);
        const place = field.split(".").slice(0, -1).reduce((at, key) => at[key], data);
        const last = field.split(".").at(-1);
        place[last] = typeof place[last] === "number" ? Number(value) : value;
        const answer = await page.request.post(address, { headers: { "X-Requested-With": "fetch" }, data });
        const { problems } = await answer.json();
        expect(problems.map((problem) => problem.field)).toContain("name");
        wrong.push(...problems.filter((problem) => problem.field === field).map((problem) => `${field} ${value}: ${problem.code}`));
      }
    }
    return wrong;
  };
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  const ofPlan = [];
  for (const part of ["Where", "When", "Retention", "Maintenance", "Advanced"]) {
    await openPart(view, part);
    ofPlan.push(...await offered(view));
  }
  const names = ofPlan.map(([name]) => name);
  expect(names).toEqual(expect.arrayContaining(["compression", "start_delay", "rpo_hours", "retries", "retry_delay", "pack_size", "check_subset", "prune_budget"]));
  expect(await refused("/api/v1/plans", await page.evaluate(() => newPlanDocument()), ofPlan)).toEqual([]);
  await page.goto("/#/storages/new");
  const panel = page.getByRole("dialog", { name: "New storage" });
  await panel.getByRole("button", { name: /^REST server/ }).click();
  await expect(panel.getByRole("button", { name: "Save and test" })).toBeVisible();
  const ofStorage = await offered(panel);
  expect(ofStorage.map(([name]) => name)).toEqual(expect.arrayContaining(["max_concurrent", "connections", "limit_upload", "limit_download", "wake_wait"]));
  const storage = { name: "", kind: "rest", location: "https://backup.example.com/", max_concurrent: 1, connections: 0, limit_upload: 0, limit_download: 0, wake_wait: 120 };
  expect(await refused("/api/v1/storages", storage, ofStorage)).toEqual([]);
});

test("a secret of more than one line is told to go on one line, not to be shorter", async ({ page }) => {
  // The advanced options shown, as to an admin who chose them; the server saves nothing.
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
  });
  await logIn(page);
  await page.goto("/#/storages/new");
  const panel = page.getByRole("dialog", { name: "New storage" });
  await panel.getByRole("button", { name: /^Google Drive/ }).click();
  await panel.getByText(/^Advanced options/).click();
  // Text on several lines that is not the JSON this option holds (JSON is put on one line).
  await panel.getByLabel("service account credentials").fill("not a service account\non two lines\n");
  await panel.getByRole("button", { name: "Save and test" }).click();
  const said = panel.locator('[data-field="secrets.service_account_credentials"] .field-error');
  await expect(said).toHaveText("Put it on one line: a secret cannot hold a line break.");
  await expect(panel.getByRole("button", { name: "Save and test" })).toBeVisible();
  expect(await overflows(page)).toEqual([]);
});

test("an SFTP private key is pasted as it is, on its lines", async ({ page }) => {
  // The storage saved is taken away again at the end: these tests change nothing. The key is
  // made up, only its form counts; nothing listens at port 1, so the test fails at once.
  const sent = [];
  const made = [];
  await page.route("**/api/v1/storages", async (route) => {
    if (route.request().method() !== "POST") return route.continue();
    sent.push(route.request().postDataJSON());
    const response = await route.fetch();
    const data = await response.json();
    if (data.storage) made.push(data.storage.id);
    return route.fulfill({ response, json: data });
  });
  await logIn(page);
  await page.goto("/#/storages/new");
  const panel = page.getByRole("dialog", { name: "New storage" });
  await panel.getByRole("button", { name: /^SSH\/SFTP/ }).click();
  await panel.getByLabel("host *").fill("127.0.0.1");
  await panel.getByLabel("port").fill("1");
  const key = "-----BEGIN OPENSSH PRIVATE KEY-----\r\nb3BlbnNzaC1rZXktdjEAAAAA\r\nQUJDRA==\r\n-----END OPENSSH PRIVATE KEY-----\r\n";
  await panel.getByLabel("key pem").focus();
  await page.keyboard.insertText(key);
  await panel.getByRole("button", { name: "Save and test" }).click();
  try {
    await expect(panel.getByRole("button", { name: "New plan on it" })).toBeVisible();
    await expect(panel.locator(".field-error:not(:empty)")).toHaveCount(0);
    // Sent as pasted, with its lines; the core puts it on one.
    expect(sent[0].secrets.key_pem.split("\n").length).toBeGreaterThan(3);
    expect(made).toHaveLength(1);
    expect(await overflows(page)).toEqual([]);
  } finally {
    for (const id of made) {
      const gone = await page.request.delete(`/api/v1/storages/${id}`, { headers: { "X-Requested-With": "fetch" } });
      expect.soft(gone.ok(), `the storage ${id} is taken away`).toBe(true);
    }
  }
});

test("a JSON credential is pasted as it is, on its lines", async ({ page }) => {
  // As the key above: the storage saved is taken away again at the end. The service account
  // is made up, only its form counts: the storage's test fails, its save does not.
  const sent = [];
  const made = [];
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
  });
  await page.route("**/api/v1/storages", async (route) => {
    if (route.request().method() !== "POST") return route.continue();
    sent.push(route.request().postDataJSON());
    const response = await route.fetch();
    const data = await response.json();
    if (data.storage) made.push(data.storage.id);
    return route.fulfill({ response, json: data });
  });
  await logIn(page);
  await page.goto("/#/storages/new");
  const panel = page.getByRole("dialog", { name: "New storage" });
  await panel.getByRole("button", { name: /^Google Drive/ }).click();
  await panel.getByText(/^Advanced options/).click();
  // A service account's file as Google gives it: on several lines.
  await panel.getByLabel("service account credentials").fill('{\n  "type": "service_account",\n  "project_id": "e2e"\n}\n');
  await panel.getByRole("button", { name: "Save and test" }).click();
  try {
    await expect(panel.getByRole("button", { name: "New plan on it" })).toBeVisible();
    await expect(panel.locator(".field-error:not(:empty)")).toHaveCount(0);
    // Sent as pasted, with its lines; the core puts it on one.
    expect(sent[0].secrets.service_account_credentials.split("\n").length).toBeGreaterThan(3);
    expect(made).toHaveLength(1);
    expect(await overflows(page)).toEqual([]);
  } finally {
    for (const id of made) {
      const gone = await page.request.delete(`/api/v1/storages/${id}`, { headers: { "X-Requested-With": "fetch" } });
      expect.soft(gone.ok(), `the storage ${id} is taken away`).toBe(true);
    }
  }
});

test("a server that refuses the connection is said so, with its address, and its panel saved closes without asking", async ({ page }) => {
  // The storage saved is taken away again at the end: these tests change nothing. Nothing
  // listens at port 1, so the server refuses the connection at once.
  const made = [];
  await page.route("**/api/v1/storages", async (route) => {
    if (route.request().method() !== "POST") return route.continue();
    const response = await route.fetch();
    const data = await response.json();
    if (data.storage) made.push(data.storage.id);
    return route.fulfill({ response, json: data });
  });
  await logIn(page);
  await page.goto("/#/storages/new");
  const panel = page.getByRole("dialog", { name: "New storage" });
  await panel.getByRole("button", { name: /^WebDAV/ }).click();
  await panel.getByLabel("url *").fill("http://127.0.0.1:1/");
  await panel.getByRole("button", { name: "Save and test" }).click();
  const words = "The server refuses the connection at 127.0.0.1:1: nothing listens on that port, or a firewall refuses it.";
  try {
    await expect(panel.getByText(`Cannot connect: ${words}`)).toBeVisible();
    expect(made).toHaveLength(1);
    expect(await overflows(page)).toEqual([]);
    // Saved: Escape closes the panel and asks nothing, there being nothing to lose.
    const discard = page.getByRole("dialog", { name: "Discard the changes?" });
    await page.keyboard.press("Escape");
    await expect(panel).toBeHidden();
    await expect(discard).toHaveCount(0);
    // In the list too, on the storage's dot.
    const card = page.locator(`article.storage[data-id="${made[0]}"]`);
    await expect(card.getByRole("img")).toHaveAttribute("aria-label", /· The server refuses the connection at 127\.0\.0\.1:1: nothing listens on that port/);
    // The same in the panel that changes it, closed by its own button.
    await card.getByRole("button", { name: "Edit" }).click();
    const edit = page.getByRole("dialog", { name: /^Edit / });
    await edit.getByLabel("url *").fill("http://127.0.0.1:1/");
    await edit.getByRole("button", { name: "Save", exact: true }).click();
    await expect(edit.getByText(`Cannot connect: ${words}`)).toBeVisible();
    await page.locator("#panel-close").click();
    await expect(edit).toBeHidden();
    await expect(discard).toHaveCount(0);
    // Something typed and not saved is still asked about.
    await card.getByRole("button", { name: "Edit" }).click();
    await edit.getByLabel("url *").fill("http://127.0.0.1:2/");
    await page.keyboard.press("Escape");
    await expect(discard).toBeVisible();
    await discard.getByRole("button", { name: "Discard" }).click();
    await expect(edit).toBeHidden();
  } finally {
    for (const id of made) {
      const gone = await page.request.delete(`/api/v1/storages/${id}`, { headers: { "X-Requested-With": "fetch" } });
      expect.soft(gone.ok(), `the storage ${id} is taken away`).toBe(true);
    }
  }
});

test("the proxy that servers are reached through is told in Settings, System, and what fails at it", async ({ page }) => {
  let proxy = null;
  await answerWith(page, "/api/v1/system", (system) => (system.proxy = proxy));
  await answerWith(page, "/api/v1/config", (config) => (config.settings.ui_mode = "advanced"));
  await logIn(page);
  const at = async (told) => {
    proxy = told;
    await page.goto("about:blank");
    await page.goto("/#/settings/system");
    await expect(page.getByText("Runs as root")).toBeVisible();
    return page.locator("dl.facts dt", { hasText: /^Proxy$/ }).evaluateAll((names) => names.map((name) => name.nextElementSibling.textContent));
  };
  const [one, other] = ["http://a-proxy-with-a-rather-long-name.example.com:3128", "socks5://other.example.com:1080"];
  expect(await at(null)).toEqual([]);
  expect(await at({ https: one, http: one, straight: "nas.lan,.a-network-with-a-rather-long-name.example.com,10.0.0.0/8" })).toEqual([`${one} · not for nas.lan,.a-network-with-a-rather-long-name.example.com,10.0.0.0/8`]);
  expect(await overflows(page)).toEqual([]);
  expect(await at({ https: one, http: other, straight: "" })).toEqual([`${one}, for https · ${other}, for http`]);
  expect(await at({ https: null, http: other, straight: "" })).toEqual([`${other}, for http`]);
  // Where a storage fails at the proxy, its row says so, with the address of the proxy.
  const words = await page.evaluate(() => ["proxy_unreachable", "proxy_refused", "proxy_login"].map((code) => testedText({ state: "failed", code, params: { address: "proxy.example.com:3128", server: "s3.example.com:443" } })));
  for (const text of words) expect(text).toMatch(/^The proxy (at|does not answer at) proxy\.example\.com:3128\b/);
});

test("the space tells what each folder is for, those of the files prepared for download too", async ({ page }) => {
  const uses = { config: "QuickRest's data", staging: "Copies of storage folders", downloads: "Files prepared for download", repo: "Local repositories", restore: "Restores" };
  const long = "/srv/a-disk-of-its-own-with-a-rather-long-name/and-a-folder-in-it-with-another-one";
  await answerWith(page, "/api/v1/system", (system) => (system.disks = [
    { total: 4e12, free: 1e12, folders: ["config", "staging", "repo", "restore"].map((use) => ({ use, path: `/srv/${use}` })) },
    { total: 2e12, free: 5e11, folders: [{ use: "downloads", path: long }] },
    { total: null, free: null, silent: true, folders: [{ use: "repo", path: "/mnt/nas/backups" }] },
  ]));
  await answerWith(page, "/api/v1/config", (config) => (config.settings.ui_mode = "advanced"));
  await logIn(page);
  await page.goto("/#/settings/system");
  const disks = page.locator(".disk");
  await expect(disks).toHaveCount(3);
  await expect(disks.nth(1).locator("strong")).toHaveText(uses.downloads);
  await expect(disks.locator("li .muted")).toHaveText([uses.config, uses.staging, uses.repo, uses.restore, uses.downloads, uses.repo]);
  await expect(disks.nth(1).locator("li .mono")).toHaveText(long);
  // One on a share whose server is off: its room is not made up.
  await expect(disks.nth(2).locator(".disk-head")).toHaveText(`${uses.repo}does not answer`);
  await expect(disks.locator(".meter")).toHaveCount(2);
  expect(await overflows(page)).toEqual([]);
});

test("an error with the system's words is said once, with them", async ({ page }) => {
  // Nothing is saved. The host key of a server that is not there: the core's own answer.
  await logIn(page);
  await page.goto("/#/storages/new");
  const panel = page.getByRole("dialog", { name: "New storage" });
  await panel.getByRole("button", { name: /^SSH\/SFTP/ }).click();
  await panel.getByLabel("host *").fill("127.0.0.1");
  await panel.getByLabel("port").fill("1");
  await panel.getByRole("button", { name: "Get it from the server" }).click();
  const refused = "The server refuses the connection at 127.0.0.1:1: nothing listens on that port, or a firewall refuses it.";
  const part = panel.locator('[data-field="options.host_keys"]');
  await expect(part.getByText(refused)).toHaveText(`${refused} (Connection refused (os error 111)) (QR-3002)`);
  // Below the form too; a problem that says something else keeps its own line.
  const problems = [
    { field: "", code: "host_key_none", params: { text: "words of the server" } },
    { field: "nowhere", code: "password_too_short", params: { min: 8, max: 256 } },
  ];
  await page.route("**/api/v1/storages", (route) => (route.request().method() === "POST" ? route.fulfill({ status: 502, json: { error: "host_key_none", problems } }) : route.continue()));
  const texts = await (await page.request.get("/static/i18n/en.json")).json();
  await panel.getByRole("button", { name: "Save and test" }).click();
  const lengths = texts["error.password_too_short"].replace("{min}", "8").replace("{max}", "256");
  const said = panel.locator("p.error").filter({ hasText: "words of the server" });
  await expect(said).toHaveText(`${texts["error.host_key_none"]} (words of the server) (QR-3026)\nnowhere: ${lengths}`, { useInnerText: true });
  expect(await overflows(page)).toEqual([]);
});

test("a REST server that refuses the connection is said so too, with its address", async ({ page }) => {
  // As above, without rclone: QuickRest connects to a REST server itself.
  const made = [];
  await page.route("**/api/v1/storages", async (route) => {
    if (route.request().method() !== "POST") return route.continue();
    const response = await route.fetch();
    const data = await response.json();
    if (data.storage) made.push(data.storage.id);
    return route.fulfill({ response, json: data });
  });
  await logIn(page);
  await page.goto("/#/storages/new");
  const panel = page.getByRole("dialog", { name: "New storage" });
  await panel.getByRole("button", { name: /^REST server/ }).click();
  await panel.getByLabel("Address", { exact: true }).fill("http://127.0.0.1:1/");
  await panel.getByRole("button", { name: "Save and test" }).click();
  try {
    await expect(panel.getByText("Cannot connect: The server refuses the connection at 127.0.0.1:1: nothing listens on that port, or a firewall refuses it.")).toBeVisible();
    expect(made).toHaveLength(1);
    expect(await overflows(page)).toEqual([]);
  } finally {
    for (const id of made) {
      const gone = await page.request.delete(`/api/v1/storages/${id}`, { headers: { "X-Requested-With": "fetch" } });
      expect.soft(gone.ok(), `the storage ${id} is taken away`).toBe(true);
    }
  }
});

test("turning on the second factor shows a QR code to scan", async ({ page }) => {
  // Nothing is turned on: the dialog is left before a code is confirmed, and the secret
  // shown is never in force.
  await logIn(page);
  await page.goto("/#/settings/security");
  const shown = page.waitForResponse((r) => r.url().endsWith("/api/v1/auth/totp") && r.request().method() === "POST");
  await page.getByRole("button", { name: "Turn on", exact: true }).click();
  const answer = await (await shown).json();
  const dialog = page.getByRole("dialog", { name: "Second factor" });
  const code = dialog.getByRole("img", { name: "QR code of the secret, for an authenticator app" });
  await expect(code).toBeVisible();
  expect(answer.qr).toMatch(/^data:image\/svg\+xml;base64,/);
  expect(await code.getAttribute("src")).toBe(answer.qr);
  // Drawn, square, and large enough for a phone's camera, on a phone too.
  const size = await code.evaluate((node) => ({ natural: node.naturalWidth, ...node.getBoundingClientRect().toJSON() }));
  expect(size.natural).toBeGreaterThan(0);
  expect(size.width).toBeGreaterThanOrEqual(160);
  expect(Math.abs(size.width - size.height)).toBeLessThan(1);
  // The secret, to type by hand.
  await expect(dialog.getByRole("textbox", { name: "The secret, to type in the app" })).toHaveValue(answer.secret);
  expect(await overflows(page)).toEqual([]);
});

test("the recovery codes of the second factor are downloaded and printed", async ({ page }) => {
  // The second factor is turned on, then off again with one of its recovery codes: these
  // tests change nothing.
  await logIn(page);
  await page.goto("/#/settings/security");
  const begun = page.waitForResponse((r) => r.url().endsWith("/api/v1/auth/totp") && r.request().method() === "POST");
  await page.getByRole("button", { name: "Turn on", exact: true }).click();
  const { secret } = await (await begun).json();
  const setup = page.getByRole("dialog", { name: "Second factor" });
  await setup.getByLabel("Current password").fill("e2e-password-123");
  await setup.getByLabel("One-time code").fill(oneTimeCode(secret));
  const confirmed = page.waitForResponse((r) => r.url().endsWith("/api/v1/auth/totp/confirm"));
  await setup.getByRole("button", { name: "Confirm and turn on" }).click();
  const answer = await confirmed;
  const codes = answer.ok() ? (await answer.json()).recovery : [];
  try {
    expect(codes).toHaveLength(8);
    const sheet = page.getByRole("dialog", { name: "Recovery codes" });
    await expect(sheet.getByRole("heading", { name: /^QuickRest recovery codes · e2e at localhost:\d+$/ })).toBeVisible();
    await expect(sheet.locator("pre.log")).toHaveText(codes.join("\n"));
    expect(await overflows(page)).toEqual([]);
    // Downloaded: the sheet as a text file, named for whose codes they are.
    const [file] = await Promise.all([page.waitForEvent("download"), sheet.getByRole("link", { name: "Download" }).click()]);
    expect(file.suggestedFilename()).toMatch(/^quickrest-recovery-codes-e2e-localhost-\d+-\d{4}-\d{2}-\d{2}\.txt$/);
    const text = fs.readFileSync(/** @type {string} */ (await file.path()), "utf8");
    expect(text).toMatch(/^QuickRest recovery codes · e2e at localhost:\d+\nMade .+\nEach code works once, /);
    expect(text.endsWith(`\n\n${codes.join("\n")}\n`)).toBe(true);
    // Printed: the browser is asked to, and only the sheet goes on paper, black on white
    // whatever the theme.
    await page.evaluate(() => {
      window.print = () => document.body.setAttribute("data-printed", "yes");
    });
    await sheet.getByRole("button", { name: "Print" }).click();
    await expect(page.locator("body")).toHaveAttribute("data-printed", "yes");
    await page.emulateMedia({ media: "print" });
    await expect(sheet.locator("pre.log")).toBeVisible();
    await expect(sheet.getByRole("button", { name: "Print" })).toBeHidden();
    await expect(sheet.locator(".banner")).toBeHidden();
    await expect(page.locator("#view")).toBeHidden();
    const ink = await sheet.evaluate((node) => {
      const codesStyle = getComputedStyle(/** @type {Element} */ (node.querySelector("pre.log")));
      return { text: codesStyle.color, paper: getComputedStyle(node).backgroundColor };
    });
    expect(ink).toEqual({ text: "rgb(0, 0, 0)", paper: "rgb(255, 255, 255)" });
    await page.emulateMedia({ media: null });
  } finally {
    if (codes.length) {
      const off = await page.request.post("/api/v1/auth/totp/disable", {
        data: { current: "e2e-password-123", code: codes[0] },
        headers: { "X-Requested-With": "fetch" },
      });
      expect.soft(off.ok(), "the second factor is turned off again").toBe(true);
    }
  }
});

test("a sheet printed is black on white whatever the theme, every line of it", async ({ page }) => {
  // The recovery kit, shown and printed: nothing is marked as saved.
  await logIn(page);
  await page.goto("/#/settings/keys");
  const show = page.getByRole("button", { name: "Show the recovery kit" });
  await expect(show).toBeVisible();
  // From down the page, which stays there: of a page that is shorter on paper the browser goes back to the top, but a
  // moment after.
  await page.evaluate(() => {
    document.documentElement.style.minHeight = "3000px";
    window.scrollTo(0, 200);
  });
  await show.click();
  const kit = page.getByRole("dialog", { name: "Recovery kit" });
  await kit.getByLabel("Current password").fill("e2e-password-123");
  await kit.getByRole("button", { name: "Show the recovery kit" }).click();
  await expect(kit.locator(".kit-sheet")).toBeVisible();
  await page.emulateMedia({ media: "print" });
  const printed = await kit.evaluate((node) => {
    const storages = getComputedStyle(/** @type {Element} */ (node.querySelector(".kit-sheet pre.log")));
    // From the top of the page, not of the window.
    const top = Math.round(node.getBoundingClientRect().top + window.scrollY);
    return { text: storages.color, paper: getComputedStyle(node).backgroundColor, height: storages.maxHeight, overflow: storages.overflowY, top };
  });
  // At the top of the paper, not in its middle.
  expect(printed).toEqual({ text: "rgb(0, 0, 0)", paper: "rgb(255, 255, 255)", height: "none", overflow: "visible", top: 0 });
  await page.emulateMedia({ media: null });
});

test("the page has the icons a phone or a browser asks for to install it as an app", async ({ page, playwright, baseURL, browserName }) => {
  // What a browser or a phone reads without the login's cookie: the manifest and every icon.
  const anonymous = await playwright.request.newContext({ baseURL });
  /** The width and height of a PNG, read in its header, as a manifest writes them. */
  const size = (/** @type {Buffer} */ png) => `${png.readUInt32BE(16)}x${png.readUInt32BE(20)}`;
  try {
    const manifest = await (await anonymous.get("/static/manifest.webmanifest")).json();
    /** What an icon is for: "any" when it says nothing. */
    const purposes = (icon) => (icon.purpose || "any").split(" ");
    const pngs = manifest.icons.filter((icon) => icon.type === "image/png");
    // Chrome asks for 192 and 512 pixels; Android cuts a maskable icon to a shape of its own.
    expect(pngs.filter((icon) => purposes(icon).includes("any")).map((icon) => icon.sizes).sort()).toEqual(["192x192", "512x512"]);
    expect(pngs.filter((icon) => purposes(icon).includes("maskable")).map((icon) => icon.sizes)).toEqual(["512x512"]);
    for (const icon of manifest.icons) {
      const answer = await anonymous.get(icon.src);
      expect(answer.status(), icon.src).toBe(200);
      expect(answer.headers()["content-type"], icon.src).toBe(icon.type);
      if (icon.type === "image/png") expect(size(await answer.body()), icon.src).toBe(icon.sizes);
    }
    // The iPhone's icon, named by the login page and by the page.
    await page.goto("/login");
    const named = [await page.locator('link[rel="apple-touch-icon"]').getAttribute("href")];
    await logIn(page);
    named.push(await page.locator('link[rel="apple-touch-icon"]').getAttribute("href"));
    expect(named).toEqual(["/static/apple-touch-icon.png", "/static/apple-touch-icon.png"]);
    const apple = await anonymous.get("/static/apple-touch-icon.png");
    expect([apple.status(), apple.headers()["content-type"], size(await apple.body())]).toEqual([200, "image/png", "180x180"]);
  } finally {
    await anonymous.dispose();
  }
  // Their pixels, as the browser draws them. The maskable icon and the iPhone's fill their
  // square, since an iPhone makes black what is transparent; out of the circle that Android
  // always keeps (80% of the side) the maskable one has only its background, and out of the
  // circle in the square the iPhone's too, so its rounded corners cut nothing.
  const looked = await page.evaluate(async () => {
    /** An icon drawn: its pixels not opaque, how far from its corner's color those out of the
     * circle of radius share × side go, and whether something is drawn in that circle. */
    async function look(src, share) {
      const image = new Image();
      image.src = src;
      await image.decode();
      const side = image.naturalWidth;
      const canvas = document.createElement("canvas");
      canvas.width = side;
      canvas.height = side;
      const context = /** @type {CanvasRenderingContext2D} */ (canvas.getContext("2d"));
      context.drawImage(image, 0, 0);
      const { data } = context.getImageData(0, 0, side, side);
      const corner = [data[0], data[1], data[2]];
      let notOpaque = 0;
      let outside = 0;
      let drawn = 0;
      for (let at = 0; at < data.length; at += 4) {
        const x = (at / 4) % side;
        const y = Math.floor(at / 4 / side);
        if (data[at + 3] < 255) notOpaque++;
        const away = Math.max(...corner.map((value, i) => Math.abs(data[at + i] - value)));
        if (Math.hypot(x + 0.5 - side / 2, y + 0.5 - side / 2) > share * side) outside = Math.max(outside, away);
        else if (away > 64) drawn++;
      }
      return { notOpaque, outside, drawn: drawn > (side * side) / 100 };
    }
    return { maskable: await look("/static/icon-maskable-512.png", 0.4), apple: await look("/static/apple-touch-icon.png", 0.5) };
  });
  // A browser may move a color by a step or two when it draws it.
  for (const icon of [looked.maskable, looked.apple]) {
    expect(icon.notOpaque).toBe(0);
    expect(icon.outside).toBeLessThanOrEqual(2);
    expect(icon.drawn).toBe(true);
  }
  if (browserName === "chromium") {
    // Chromium reads the manifest without an error, a member or a value it does not take being one.
    const cdp = await page.context().newCDPSession(page);
    expect((await cdp.send("Page.getAppManifest")).errors).toEqual([]);
  }
});

test("a plan being written, or a repository being imported, stays when an operation starts or ends", async ({ page }) => {
  const elsewhere = await operationElsewhere(page);
  await logIn(page);
  for (const [name, field] of [["plans/new", "paths"], ["plans/import", "path"]]) {
    await page.goto(`/#/${name}`);
    const typed = page.locator(`[data-field="${field}"]`).locator("input, textarea");
    await typed.fill("some/folder");
    for (const running of [true, false]) {
      elsewhere.running = running;
      await twoStatuses(page);
      await expect(typed, `${name}, running: ${running}`).toHaveValue("some/folder");
    }
    // Left unsaved, it is asked about: a new plan's page.
    if (name === "plans/new") {
      page.once("dialog", (dialog) => dialog.accept());
      await page.reload();
    }
  }
});

test("from the panel of a new storage one goes where one chose to, and back", async ({ page }) => {
  await logIn(page);
  await page.goto("/#/plans");
  const panel = page.locator("#panel");
  const open = async () => {
    await page.evaluate(() => (location.hash = "#/storages/new"));
    await expect(panel.getByRole("heading", { name: "New storage" })).toBeVisible();
  };
  // Closed, it leaves the page of the storages it is over.
  await open();
  await panel.getByRole("button", { name: "Close" }).first().click();
  await expect(panel).toBeHidden();
  await expect(page).toHaveURL(/#\/storages$/);
  // Left for another page, that one opens; so does the one before, with the browser's button.
  for (const leave of [() => page.evaluate(() => (location.hash = "#/activity")), () => page.goBack()]) {
    await page.evaluate(() => (location.hash = "#/activity"));
    await expect(page.getByRole("heading", { name: "Activity", level: 1 })).toBeVisible();
    await open();
    await leave();
    await expect(panel).toBeHidden();
    await expect(page.getByRole("heading", { name: "Activity", level: 1 })).toBeVisible();
    await expect(page).toHaveURL(/#\/activity$/);
  }
  // So it is once what was written in it is given up.
  await open();
  await panel.getByRole("button", { name: /^Local folder/ }).first().click();
  await panel.getByLabel("Name", { exact: true }).fill("Attic");
  await page.evaluate(() => (location.hash = "#/activity"));
  await page.getByRole("dialog", { name: "Discard the changes?" }).getByRole("button", { name: "Discard" }).click();
  await expect(panel).toBeHidden();
  await expect(page.getByRole("heading", { name: "Activity", level: 1 })).toBeVisible();
  await expect(page).toHaveURL(/#\/activity$/);
});

test("a page that draws itself again stays where one reads it", async ({ page }) => {
  const elsewhere = await operationElsewhere(page);
  // A repository that is not read at once, as one that is far away.
  await page.route("**/api/v1/repos/*/snapshots?*", async (route) => {
    await new Promise((done) => setTimeout(done, 600));
    await route.continue().catch(() => {});
  });
  await answerWith(page, "/api/v1/report?**", (report) => (report.plans = Array.from({ length: 60 }, (_, at) => ({ ...report.plans[0], name: `Plan ${at + 1}` }))));
  await logIn(page);
  await openPlan(page);
  /** Mark what is drawn, do something, and wait for the page to be drawn anew and whole. */
  const drawnAgain = async (act) => {
    await page.locator("#view .view-page").evaluate((node) => (node.dataset.before = "1"));
    await act();
    await expect(page.locator("#view [data-before]")).toHaveCount(0);
    await expect(page.locator("#view .skeleton")).toHaveCount(0);
  };
  const whole = page.getByRole("tabpanel").getByRole("button", { name: "Browse", exact: true });
  await expect(whole.first()).toBeVisible();
  const at = await page.evaluate(() => {
    window.scrollTo(0, Math.round((document.documentElement.scrollHeight - window.innerHeight) * 0.8));
    const seen = Object.assign(window, { seen: [] }).seen;
    window.addEventListener("scroll", () => seen.push(window.scrollY));
    return window.scrollY;
  });
  expect(at).toBeGreaterThan(100);
  await page.waitForTimeout(100);
  // Where the page has been since, but for a few pixels: a time in words may take another line.
  const away = () => page.evaluate((y) => [.../** @type {any} */ (window).seen.splice(0), window.scrollY].filter((other) => Math.abs(other - y) > 40), at);
  expect(await away()).toEqual([]);
  for (const running of [true, false]) {
    await drawnAgain(async () => (elsewhere.running = running));
    await expect(whole.first()).toBeVisible();
    expect(await away(), running ? "an operation started" : "it ended").toEqual([]);
  }
  // Whole again, the page is as tall as what it holds: nothing holds it any more.
  await expect.poll(() => page.locator("#view").evaluate((node) => node.style.minHeight)).toBe("");
  // A table that scrolls in a box of its own; on a phone it is the page that does.
  await page.goto("/#/report");
  const table = page.locator("#view .table-scroll");
  await expect(table.getByText("Plan 60", { exact: true })).toBeAttached();
  const top = await table.evaluate((node) => {
    node.scrollTop = 500;
    return node.scrollTop;
  });
  await drawnAgain(() => page.evaluate(() => go("report")));
  await expect(table.getByText("Plan 60", { exact: true })).toBeAttached();
  await expect.poll(() => table.evaluate((node) => node.scrollTop)).toBe(top);
});

test("a page that the status drew first is not drawn again by its cross-fade", async ({ page }) => {
  // An operation starts while the page that one goes to is still to come: the status has it drawn.
  const elsewhere = await operationElsewhere(page);
  await logIn(page);
  await twoStatuses(page);
  const pages = await holdPages(page);
  await page.goto("/#/plans/import");
  await expect.poll(pages.count).toBe(1);
  elsewhere.running = true;
  const typed = page.locator('[data-field="path"]').locator("input, textarea");
  await typed.fill("some/folder");
  await pages.release();
  await expect(typed).toHaveValue("some/folder");
  await expect(typed).toBeFocused();
});

test("the times shown move on by themselves, and nothing else of a page does", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => (config.settings.ui_mode = "advanced"));
  await logIn(page);
  /** What a page is made of and its words, but for the times, are the same once these moved on. */
  const same = async (what) => {
    const [before, after] = await page.evaluate(() => {
      const parts = () => {
        const nodes = [...document.querySelectorAll("#view *, #panel *")];
        const words = nodes.filter((node) => !node.childElementCount && !node.closest("[data-since]")).map((node) => node.textContent);
        return { nodes: nodes.length, words: words.join("|") };
      };
      const were = parts();
      tickTimes();
      return [were, parts()];
    });
    expect(before.nodes, what).toBeGreaterThan(5);
    expect(after, what).toEqual(before);
  };
  for (const [turn, name] of PAGES.entries()) {
    await page.goto(`/?page=${turn}#/${name}`, { waitUntil: "networkidle" });
    await expect(page.locator("#view > *").first()).toBeVisible();
    await expect(page.locator("#view .skeleton")).toHaveCount(0);
    await same(`#/${name}`);
  }
  // A plan being changed, in the panel: what is written stays, whichever part shows.
  await openPlan(page);
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  const panel = page.locator("#panel");
  await openPart(panel, "When");
  await same("a part of a plan");
  await openList(panel);
  await panel.getByLabel("Name", { exact: true }).fill("Papers");
  await same("the list of a plan");
  await expect(panel.getByLabel("Name", { exact: true })).toHaveValue("Papers");
});

test("what changes under a dialog is drawn once the dialog is closed", async ({ page }) => {
  const history = await longHistory(page, 3);
  const elsewhere = await operationElsewhere(page);
  await logIn(page);
  const rows = page.locator("table.list tbody tr", { hasText: "Restore test" });
  await expect(page.locator("table.list tbody tr").first()).toBeVisible();
  await expect(rows).toHaveCount(0);
  await page.locator("#search-button").click();
  const dialog = page.locator("#dialog");
  await expect(dialog).toBeVisible();
  history.operations.unshift({ ...history.operations[0], id: 4, kind: "verify", queued: Date.now() / 1000 });
  elsewhere.running = true;
  await twoStatuses(page);
  await page.locator("#dialog-close").click();
  await expect(dialog).toBeHidden();
  await expect(rows).toHaveCount(1);
});

test("an operation in which the clock was set back took no time, not a day less", async ({ page }) => {
  await answerWith(page, "/api/v1/operations?*", (told) => {
    for (const op of Array.isArray(told) ? told : told.operations) op.started = op.ended + 3600;
  });
  await logIn(page);
  await page.goto("/#/activity");
  await expect(page.locator(".op-duration").first()).toHaveText("0s");
});

test("how an operation ended is told under the bell, and to a screen reader", async ({ page }) => {
  // The status, as the core gives it, has only what is under way: one that ends is no longer in it.
  const elsewhere = await operationElsewhere(page);
  const ended = [];
  await page.route("**/api/v1/operations?*", async (route) => {
    const response = await route.fetch();
    const json = await response.json();
    if (Array.isArray(json)) json.unshift(...ended);
    return route.fulfill({ response, json });
  });
  await logIn(page);
  await page.goto("/#/plans");
  const messages = page.locator("#messages");
  elsewhere.running = true;
  await twoStatuses(page);
  await expect(messages.locator("li")).toHaveCount(0);
  ended.push({ id: 999999, kind: "check", plan: null, repo: "other", status: "failed", queued: 1, started: 1, ended: 2, summary: null, error: "damaged", error_code: null });
  elsewhere.running = false;
  await expect(messages).toContainText("Check · other: Failed");
  await expect(page.locator("[aria-live=polite]").filter({ hasText: "Check · other: Failed" })).toBeAttached();
  // Told once.
  await twoStatuses(page);
  await expect(messages.locator("li")).toHaveCount(1);
});

test("a menu shows over the page's messages, and stays until it is closed", async ({ page }) => {
  const elsewhere = await operationElsewhere(page);
  await logIn(page);
  await openPlan(page);
  await page.getByRole("tab", { name: "Repositories" }).click();
  const actions = page.locator(".repo-actions");
  await actions.scrollIntoViewIfNeeded();
  // A message at the foot of the screen, that stays: over the buttons there.
  await page.evaluate(() => toast("A message of more than one line.\n".repeat(8), "error"));
  const more = actions.getByRole("button", { name: "More" });
  await more.focus();
  await page.keyboard.press("Enter");
  const menu = page.getByRole("menu");
  await expect(menu).toBeVisible();
  await expect(more).toHaveAttribute("aria-expanded", "true");
  // Each of its items is on the screen, with nothing over it (from the first frame it shows
  // in: that is when it is put by its button).
  const covered = () => menu.evaluate((list) => [...list.children].filter((item) => {
    const place = item.getBoundingClientRect();
    return !item.contains(document.elementFromPoint(place.x + place.width / 2, place.y + place.height / 2));
  }).map((item) => item.textContent));
  await expect.poll(covered).toEqual([]);
  // The arrows go from the button to its items, and around them.
  const items = menu.getByRole("menuitem");
  await page.keyboard.press("ArrowDown");
  await expect(items.first()).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await expect(items.last()).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await expect(items.first()).toBeFocused();
  // It stays by its button when the page scrolls.
  const gap = () => menu.evaluate((list) => {
    const [mine, button] = [list, list.previousElementSibling].map((node) => /** @type {Element} */ (node).getBoundingClientRect());
    return Math.round(Math.min(Math.abs(mine.top - button.bottom), Math.abs(button.top - mine.bottom)));
  });
  await expect.poll(gap).toBe(4);
  await page.evaluate(() => window.scrollBy(0, -30));
  await expect(menu).toBeVisible();
  await expect.poll(gap).toBe(4);
  // The page is not drawn again under it, only after.
  await actions.evaluate((node) => node.setAttribute("data-old", "1"));
  elsewhere.running = true;
  await twoStatuses(page);
  await expect(menu).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(menu).toBeHidden();
  await expect(page.locator("[data-old]")).toHaveCount(0);
  await expect(more).toHaveAttribute("aria-expanded", "false");
  // An item of it does what it says, and closes it.
  await page.locator("#toasts .toast").getByRole("button", { name: "Close" }).click();
  await more.click();
  await page.getByRole("menuitem", { name: "Change the key" }).click();
  await expect(menu).toBeHidden();
  await expect(page.getByRole("dialog", { name: "Key of Documents" })).toBeVisible();
});

test("a part of the settings that is read late does not show under the next one", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
  });
  /** @type {() => void} */
  let go = () => {};
  const held = new Promise((resolve) => (go = () => resolve(undefined)));
  await page.route("**/api/v1/system", async (route) => {
    await held;
    return route.continue();
  });
  await logIn(page);
  await page.goto("/#/settings/keys");
  const parts = page.locator(".settings-menu");
  const body = page.locator(".settings-body");
  await expect(body.getByRole("button", { name: "Show the recovery kit" })).toBeVisible();
  await parts.getByRole("button", { name: "System", exact: true }).click();
  await parts.getByRole("button", { name: "Keys and recovery", exact: true }).click();
  await expect(body.getByRole("button", { name: "Show the recovery kit" })).toBeVisible();
  const before = await body.innerText();
  const answered = page.waitForResponse("**/api/v1/system");
  go();
  await (await answered).finished();
  await twoStatuses(page);
  expect(await body.innerText()).toBe(before);
});

test("the snapshots read late are not shown as another repository's", async ({ page }) => {
  // The plan with a copy, whose list comes at once; the main repository's comes late.
  await answerWith(page, "/api/v1/config", (config) => {
    const main = config.repos[0];
    config.repos.push({ ...main, id: "copy0001", name: "The copy", url: "/a/copy" });
  });
  /** @type {() => void} */
  let go = () => {};
  const held = new Promise((resolve) => (go = () => resolve(undefined)));
  const one = (id) => ({ at: 1, snapshots: [{ id: id.repeat(64), short_id: id.repeat(8), time: "2026-01-02T03:04:05Z", plan: null, summary: null }] });
  await page.route("**/api/v1/repos/*/snapshots?*", async (route) => {
    if (route.request().url().includes("copy0001")) return route.fulfill({ json: one("c") });
    await held;
    return route.fulfill({ json: one("a") });
  });
  await logIn(page);
  await openPlan(page);
  await page.getByLabel("Repository", { exact: true }).selectOption("The copy");
  const list = page.locator(".tabpane");
  await expect(list).toContainText("cccccccc");
  const answered = page.waitForResponse((r) => r.url().includes("/snapshots?") && !r.url().includes("copy0001"));
  go();
  await (await answered).finished();
  await twoStatuses(page);
  await expect(list).toContainText("cccccccc");
  await expect(list).not.toContainText("aaaaaaaa");
});

test("a new key is shown even when the page cannot be read again after it", async ({ page }) => {
  await logIn(page);
  await openPlan(page);
  await page.getByRole("tab", { name: "Repositories" }).click();
  // The answers are made up: no key changes. From the change on, the configuration is not answered.
  const key = "a-key-made-up-for-this-test-1234";
  let changed = false;
  await page.route(/\/api\/v1\/repos\/[a-z0-9]{8}\/key$/, (route) => {
    changed = true;
    return route.fulfill({ json: { repos: [{ repo: "x", ok: true, code: "" }], generated: true, key } });
  });
  await page.route("**/api/v1/config", (route) => (changed ? new Promise(() => {}) : route.continue()));
  await page.locator(".repo-actions").getByRole("button", { name: "More" }).click();
  await page.getByRole("menuitem", { name: "Change the key" }).click();
  const dialog = page.getByRole("dialog", { name: "Key of Documents" });
  await dialog.getByText("Use the global key", { exact: true }).click();
  await dialog.getByLabel("Current password").fill("e2e-password-123");
  await dialog.getByRole("button", { name: "Change the key" }).click();
  await expect(page.locator("dialog[open] input.key-shown")).toHaveValue(key);
});

test("a button at work for long shows it, also one that its own action stops, and says why it failed", async ({ page }) => {
  // The answers are made up, and come when the test says so: nothing is saved.
  let answer = () => {};
  const asked = new Promise((resolve) => (answer = () => resolve(null)));
  await page.route(/\/api\/v1\/plans\/[a-z0-9]{8}$/, async (route) => {
    const plan = { ...route.request().postDataJSON(), id: route.request().url().slice(-8) };
    await asked;
    const tested = { [plan.id]: { state: "failed", code: "storage_no_answer", params: { address: "nas.example:445" }, at: 1 } };
    return route.fulfill({ json: { plan, tested } });
  });
  await logIn(page);
  await openPlan(page);
  await page.getByRole("button", { name: "Edit", exact: true }).click();
  const save = page.locator("#panel").getByRole("button", { name: "Save", exact: true });
  await save.click();
  await expect(save).toHaveAttribute("aria-busy", "true");
  await expect(save).toBeDisabled();
  expect(await save.evaluate((node) => getComputedStyle(node, "::before").animationName)).toBe("spin");
  answer();
  await expect(page.locator("#toasts").getByText("Saved, but the repository test failed: The server does not answer at nas.example:445")).toBeVisible();
  await expect(page.locator("#panel")).toBeHidden();
});

test("a global key being changed is not changed twice", async ({ page }) => {
  // The answer is made up, and comes when the test says so: no key changes.
  let answer = () => {};
  const asked = new Promise((resolve) => (answer = () => resolve(null)));
  let sent = 0;
  await page.route("**/api/v1/key", async (route) => {
    sent += 1;
    await asked;
    return route.fulfill({ status: 403, json: { error: "reauth_wrong" } });
  });
  await page.clock.install();
  await logIn(page);
  await page.goto("/#/settings/keys");
  await page.getByRole("button", { name: "Change the key" }).click();
  const dialog = page.getByRole("dialog", { name: "Global encryption key" });
  const phrase = dialog.getByPlaceholder("CHANGE THE GLOBAL KEY");
  await phrase.fill("CHANGE THE GLOBAL KEY");
  await dialog.getByLabel("Current password").fill("e2e-password-123");
  await page.clock.runFor(11_000);
  const change = dialog.locator("button.danger");
  await expect(change).toBeEnabled();
  await change.click();
  await expect(change).toHaveAttribute("aria-busy", "true");
  // What is typed meanwhile does not give the button back.
  await phrase.fill("CHANGE THE GLOBAL");
  await phrase.fill("CHANGE THE GLOBAL KEY");
  await expect(change).toBeDisabled();
  answer();
  await expect(change).toBeEnabled();
  await expect(change).not.toHaveAttribute("aria-busy", "true");
  await expect(dialog.getByText("Wrong password or code.")).toBeVisible();
  expect(sent).toBe(1);
});

test("what the page could not read when it opened is said, and read once the server gives it", async ({ page }) => {
  // The status comes first, with an operation under way: its plan has no name yet.
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await logIn(page);
  await answerWith(page, "/api/v1/status", (status) => {
    status.operations = [{ id: 999999, kind: "check", plan: "aaaaaaaa", repo: "aaaaaaaa", status: "running", queued: 1, started: 1 }];
  });
  let down = true;
  const refuse = (route) => (down ? route.fulfill({ status: 500, json: { error: "internal_error" } }) : route.continue());
  for (const address of ["config", "auth", "dashboard?*"]) await page.route(`**/api/v1/${address}`, refuse);
  await page.goto("/?again=1#/storages");
  await expect(page.locator("#view").getByText("The server did not give what this page shows.")).toBeVisible();
  await expect(page).toHaveTitle(/aaaaaaaa/);
  expect(await overflows(page)).toEqual([]);
  down = false;
  // By itself, with what an admin may do.
  await expect(page.getByRole("heading", { name: "Storages", level: 1 })).toBeVisible();
  await expect(page.locator("#view").getByRole("button", { name: "Edit" }).first()).toBeVisible();
  expect(errors).toEqual([]);
});

for (const [how, answer] of [
  ["an error while it starts again", { status: 503, contentType: "text/html", body: "<h1>503</h1>" }],
  ["the page of a login of its own", { status: 200, contentType: "text/html", body: "<h1>Log in to go on</h1>" }],
  ["an answer with nothing in it", { status: 200, body: "" }],
  ["an answer cut halfway", { status: 200, contentType: "application/json", body: '{"version": "9.9.9", "opera' }],
]) {
  test(`a proxy that answers for QuickRest is not taken for QuickRest: ${how}`, async ({ page }) => {
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await logIn(page);
    const version = await page.locator("#version").textContent();
    let down = true;
    await page.route("**/api/v1/status", (route) => (down ? route.fulfill(answer) : route.continue()));
    await expect(page.getByText(/^QuickRest does not answer since /)).toBeVisible();
    await expect(page.locator("#version")).toHaveText(version);
    down = false;
    await expect(page.locator("#toasts").getByText("QuickRest answers again.")).toBeVisible();
    await expect(page.getByText(/^QuickRest does not answer since /)).toHaveCount(0);
    expect(errors).toEqual([]);
  });
}

for (const [how, copies] of [["a page open over plain HTTP", true], ["a browser that refuses", false]]) {
  test(`copying works, or says that it did not: ${how}`, async ({ page }) => {
    // Over HTTP, from another machine, a browser gives the page no clipboard. What Ctrl+C
    // would copy is caught as it is copied; a browser that refuses copies nothing.
    await page.addInitScript((works) => {
      Object.defineProperty(Navigator.prototype, "clipboard", { get: () => undefined });
      if (!works) document.execCommand = () => false;
      document.addEventListener("copy", () => {
        const field = /** @type {HTMLTextAreaElement} */ (document.activeElement);
        document.documentElement.dataset.copied = field.value.slice(field.selectionStart, field.selectionEnd);
      });
    }, copies);
    const lines = ["the first line", "  and one after it"];
    await answerWith(page, "/api/v1/operations/*", (op) => Object.assign(op, { log: lines }));
    await logIn(page);
    await openPlan(page);
    await page.getByRole("tab", { name: "Runs" }).click();
    await page.locator("#view tr.clickable").first().click();
    const details = page.getByRole("dialog");
    await details.getByText("Log", { exact: true }).click();
    const copy = details.getByRole("button", { name: "Copy the log" });
    await copy.click();
    const said = copies ? "Copied." : "The browser did not let it be copied: select it and copy it by hand.";
    await expect(page.locator("#toasts").getByText(said)).toBeVisible();
    if (copies) await expect(page.locator("html")).toHaveAttribute("data-copied", lines.join("\n"));
    await expect(copy).toBeFocused();
    await expect(details.locator("textarea")).toHaveCount(0);
  });
}

test("the log of a plan has each step of what ran for it", async ({ page }) => {
  await logIn(page);
  await openPlan(page);
  await page.getByRole("tab", { name: "Log", exact: true }).click();
  const view = page.locator("#view");
  const open = view.locator(".step-op[open]");
  // The newest is open, and no other one is read.
  await expect(open).toHaveCount(1);
  const steps = open.locator(".step");
  await expect(steps.last()).toBeVisible();
  const backup = view.locator(".step-op", { hasText: "Backup #" }).last();
  if (!(await backup.evaluate((node) => /** @type {HTMLDetailsElement} */ (node).open))) await backup.locator("summary").click();
  const lines = backup.locator(".step");
  const words = async () => (await lines.locator(".step-text").allInnerTexts()).join("\n");
  await expect.poll(words).toMatch(/^Backup #\d+ of Documents, on .+\. Started by: Manual\n/);
  expect(await words()).toMatch(/\nStart: restic backup --json [^]+\nEnd: restic backup ended well, after [^]+\nSuccess, after [\d.]+ s$/);
  expect(await words()).not.toContain("Told as always");
  expect(await overflows(page)).toEqual([]);
  // All of it, or only what went wrong; of one source; with some words.
  const level = view.getByRole("radiogroup", { name: "How much of it" });
  await level.getByRole("radio", { name: "Everything" }).click();
  await expect.poll(words).toContain("Told as always: ");
  await level.getByRole("radio", { name: "Problems" }).click();
  await expect(backup.getByText("No line of it is what you chose.")).toBeVisible();
  await expect(backup.locator(".steps")).toBeHidden();
  await level.getByRole("radio", { name: "Steps" }).click();
  await view.getByLabel("Source").selectOption({ label: "QuickRest" });
  await expect.poll(words).not.toContain("restic");
  await expect.poll(words).toContain("Backing up");
  await view.getByLabel("Filter", { exact: true }).fill("success, AFTER");
  await expect(lines).toHaveCount(1);
  // A file has all of it, whatever is shown.
  const [file] = await Promise.all([page.waitForEvent("download"), backup.getByRole("button", { name: "Download" }).click()]);
  expect(file.suggestedFilename()).toMatch(/^quickrest-backup-\d+\.txt$/);
  const text = fs.readFileSync(/** @type {string} */ (await file.path()), "utf8");
  expect(text).toMatch(/^\d{4}-\d\d-\d\dT[\d:.]+Z quickrest step {4}Backup #\d+ of Documents/);
  expect(text).toMatch(/ restic {4}detail {2}Told as always: /);
  // The same one in the details of the operation, read once it is opened there.
  await backup.getByRole("button", { name: "Details of the operation" }).click();
  const details = page.getByRole("dialog");
  await expect(details.locator(".step")).toHaveCount(0);
  await details.getByText("Extended log", { exact: true }).click();
  await expect(details.locator(".step-text").first()).toHaveText(/^Backup #\d+ of Documents/);
  expect(await overflows(page)).toEqual([]);
});

test("the log of an operation that runs goes on by itself, and older lines come when they are asked for", async ({ page }) => {
  const state = { runs: new Set([999999]), last: 450, asked: [], more: [], ends: 0 };
  const runs = (id) => state.runs.has(id);
  const op = (id) => ({ id, kind: "backup", trigger: "schedule", status: runs(id) ? "running" : "success", queued: 1_800_000_000, started: 1_800_000_000, ended: runs(id) ? null : 1_800_000_060, attempt: 1, summary: null, error: null, error_code: null });
  let plan = "";
  await answerWith(page, "/api/v1/config", (config) => (plan = config.plans[0].id));
  await answerWith(page, "/api/v1/status", (status) => {
    status.operations = [...state.more, 999999].filter(runs).map((id) => ({ ...op(id), plan, repo: plan }));
    // The last lines are there from when it is said that it ended.
    state.last = Math.max(state.last, state.runs.size ? 0 : state.ends);
  });
  await page.route("**/api/v1/operations?*", (route) => {
    const query = new URL(route.request().url()).searchParams;
    if (query.get("all") !== "1") return route.continue();
    const before = Number(query.get("before")) || Infinity;
    const all = [...state.more, 999999, ...Array.from({ length: 20 }, (_, n) => 90 - n)].filter((id) => id < before);
    return route.fulfill({ json: all.slice(0, Number(query.get("limit"))).map((id) => ({ ...op(id), plan, repo: plan })) });
  });
  await page.route("**/api/v1/operations/*/steps?*", (route) => {
    const query = new URL(route.request().url()).searchParams;
    state.asked.push(query);
    const all = Array.from({ length: state.last }, (_, n) => ({ id: n + 1, at: 1_800_000_000 + n / 10, source: "rclone", level: ["step", "detail", "warning", "error"][n % 4], text: `line ${n + 1}` }));
    const [after, before, limit] = ["after", "before", "limit"].map((name) => Number(query.get(name)));
    const some = after || query.has("after") ? all.filter((step) => step.id > after).slice(0, limit) : all.filter((step) => step.id < (before || Infinity)).slice(-limit);
    const more = query.has("after") ? some.length > 0 && some[some.length - 1].id < state.last : some.length > 0 && some[0].id > 1;
    return route.fulfill({ json: { steps: some, more, levels: { detail: 0, step: state.last, warning: 0, error: 0 } } });
  });
  await logIn(page);
  await openPlan(page);
  await page.getByRole("tab", { name: "Log", exact: true }).click();
  const view = page.locator("#view");
  const box = view.locator(".step-op").first();
  const texts = async () => (await box.locator(".step-text").allInnerTexts()).map((text) => Number(text.slice(5)));
  const upTo = (first, last) => Array.from({ length: last - first + 1 }, (_, n) => first + n);
  await expect.poll(texts).toEqual(upTo(251, 450));
  const list = box.locator(".steps");
  expect(await faintWords(page, ".step-op")).toEqual([]);
  const atEnd = () => list.evaluate((node) => node.scrollHeight - node.scrollTop - node.clientHeight < 5);
  await expect.poll(atEnd).toBe(true);
  // New ones are added, and who is at the end stays there.
  state.last = 460;
  await expect.poll(texts).toEqual(upTo(251, 460));
  await expect.poll(atEnd).toBe(true);
  // Older ones go before those one reads, which do not move.
  await list.evaluate((node) => (node.scrollTop = 15));
  const first = list.locator(".step", { hasText: /line 251$/ });
  const place = async () => Math.round((await first.boundingBox()).y - (await list.boundingBox()).y);
  const at = await place();
  await box.getByRole("button", { name: "Older lines" }).click();
  await expect.poll(texts).toEqual(upTo(51, 460));
  expect(Math.abs((await place()) - at)).toBeLessThan(3);
  await box.getByRole("button", { name: "Older lines" }).click();
  await expect.poll(texts).toEqual(upTo(1, 460));
  await expect(box.getByRole("button", { name: "Older lines" })).toBeHidden();
  // It ends: the whole page is drawn again, and who reads stays where they are. The last lines come, and nothing is asked
  // for any more.
  await list.evaluate((node) => (node.scrollTop = 1234));
  Object.assign(state, { runs: new Set(), last: 470 });
  await expect(box.getByText("Success")).toBeVisible();
  await expect.poll(texts).toEqual(upTo(1, 470));
  expect(await list.evaluate((node) => node.scrollTop)).toBe(1234);
  await expect(async () => {
    const before = state.asked.length;
    await page.waitForTimeout(2500);
    expect(state.asked.length).toBe(before);
  }).toPass();
  // Fifteen operations at a time.
  await expect(view.locator(".step-op")).toHaveCount(15);
  await view.getByRole("button", { name: "Older operations" }).click();
  await expect(view.locator(".step-op")).toHaveCount(21);
  await expect(view.getByRole("button", { name: "Older operations" })).toBeHidden();
  // An answer that comes after another choice was made is of nobody.
  let late = null;
  await page.route("**/steps?*level=warning*", (route) => (late = route));
  const level = view.getByRole("radiogroup", { name: "How much of it" });
  await level.getByRole("radio", { name: "Problems" }).click();
  await expect.poll(() => late !== null).toBe(true);
  await level.getByRole("radio", { name: "Steps" }).click();
  await expect.poll(texts).toEqual(upTo(271, 470));
  await late.fulfill({ json: { steps: [], more: false, levels: { detail: 0, step: 470, warning: 0, error: 0 } } });
  await page.waitForTimeout(300);
  expect(await texts()).toEqual(upTo(271, 470));
  await expect(list).toBeVisible();
  await list.evaluate((node) => (node.scrollTop = 1234));
  // So it is after another of the plan's tabs.
  await page.getByRole("tab", { name: "Runs" }).click();
  await expect(list).toHaveCount(0);
  await page.getByRole("tab", { name: "Log", exact: true }).click();
  await expect(view.locator(".step-op")).toHaveCount(21);
  await expect.poll(texts).toEqual(upTo(271, 470));
  expect(await list.evaluate((node) => node.scrollTop)).toBe(1234);
  // One that begins meanwhile is there by itself, open.
  await expect(view.locator(".step-op[open]")).toHaveCount(1);
  Object.assign(state, { runs: new Set([1_000_001]), more: [1_000_001] });
  await expect(view.locator(".step-op")).toHaveCount(22);
  await expect(view.locator(".step-op[open] summary").first()).toContainText("Backup #1000001");
  // In the details of an operation nothing is drawn again as it ends: its last lines come there too.
  await page.route("**/api/v1/operations/1000001", (route) => route.fulfill({ json: { ...op(1_000_001), plan, repo: plan, log: [], progress: {} } }));
  await view.locator(".step-op").first().getByRole("button", { name: "Details of the operation" }).click();
  const details = page.getByRole("dialog");
  await details.getByText("Extended log", { exact: true }).click();
  await expect(details.locator(".step-text").last()).toHaveText("line 470");
  Object.assign(state, { runs: new Set(), ends: 475 });
  await expect(details.locator(".step-text").last()).toHaveText("line 475");
});

test("every request of rclone is in the log where the plan asks for it", async ({ page }) => {
  let cloud = false;
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
    if (cloud) Object.assign(config.storages.find((storage) => storage.id === config.plans[0].storage), { kind: "rclone", rclone_type: "drive" });
  });
  const sent = [];
  await page.route("**/api/v1/plans/*", (route) => {
    if (route.request().method() !== "PUT") return route.fallback();
    sent.push(route.request().postDataJSON());
    return route.fulfill({ status: 400, json: { error: "invalid_config", problems: [] } });
  });
  await logIn(page);
  const hint = page.locator("#view .hint", { hasText: "The requests of rclone to the storage are not in the log of this plan." });
  const everything = async () => {
    await openPlan(page);
    await page.getByRole("tab", { name: "Log", exact: true }).click();
    await expect(page.locator("#view .step").first()).toBeVisible();
    await expect(hint).toHaveCount(0);
    await page.locator("#view").getByRole("radio", { name: "Everything" }).click();
    await expect(page.locator("#view .step-text", { hasText: "Told as always" }).first()).toBeVisible();
  };
  // A storage that rclone does not carry has none.
  await everything();
  await expect(hint).toHaveCount(0);
  cloud = true;
  await page.reload();
  await everything();
  await expect(hint).toBeVisible();
  expect(await overflows(page)).toEqual([]);
  await hint.getByRole("button", { name: "Edit the plan" }).click();
  const panel = page.locator("#panel");
  await expect(panel.getByRole("heading", { name: "Advanced", level: 2, exact: true })).toBeVisible();
  const part = panel.locator("details.more", { hasText: "Extended log" });
  await expect(part.locator("summary")).toContainText("Each step of what runs for this plan is under Log, on its page.");
  await part.locator("summary").click();
  await part.locator(".toggle", { hasText: "Log every request of rclone" }).click();
  await expect(part.getByRole("switch")).toBeChecked();
  await expect(part.locator("summary")).toContainText("Log every request of rclone");
  // It is one of the changes that are shown before they are saved.
  await openList(panel);
  const change = panel.getByRole("button", { name: "One change to save" });
  await change.click();
  const review = page.getByRole("dialog", { name: "One change to Documents" });
  await expect(review).toContainText("Log every request of rclone");
  await page.keyboard.press("Escape");
  await expect(review).toBeHidden();
  expect(await overflows(page)).toEqual([]);
  await openList(panel);
  await panel.getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() => sent.length).toBe(1);
  expect(sent[0].log_requests).toBe(true);
});

test("the code of an error says what it means and what to do, over whatever is open", async ({ page }) => {
  const failed = { state: "failed", at: 1, code: "storage_no_answer", params: { address: "nas.lan:22" } };
  await page.route("**/api/v1/storages/*/test", (route) => route.fulfill({ json: failed }));
  await logIn(page);
  await page.goto("/#/storages");
  await page.getByRole("button", { name: "Test", exact: true }).first().click();
  const toast = page.locator("#toasts .toast", { hasText: "The server does not answer at nas.lan:22" });
  const code = toast.getByRole("link", { name: "QR-3003", exact: true });
  // Opened in another tab it is the same in the documentation.
  await expect(code).toHaveAttribute("href", "https://docs.drsprojects.app/quickrest/errors/#qr-3003");
  expect(await faintWords(page, "#toasts .toast")).toEqual([]);
  await code.click();
  const explained = page.getByRole("dialog", { name: "QR-3003" });
  await expect(explained).toContainText("The server does not answer at …: it may be off");
  await expect(explained).toContainText("Nothing came back in 20 seconds.");
  await expect(explained.getByRole("link", { name: "More in the documentation" })).toHaveAttribute("href", "https://docs.drsprojects.app/quickrest/storages/#test-it-the-green-dot");
  expect(await overflows(page)).toEqual([]);
  await page.keyboard.press("Escape");
  await expect(explained).toHaveCount(0);
  await expect(toast).toBeVisible();
  await expect(code).toBeFocused();
  // Over the side panel, with something written in it: that one stays open under it.
  await page.route("**/api/v1/storages/*", (route) => {
    if (route.request().method() !== "PUT") return route.fallback();
    const problems = [{ field: "location", code: "repo_outside_roots", params: { path: "/srv/else" } }, { field: "name", code: "required", params: null }];
    return route.fulfill({ status: 400, json: { error: "invalid_config", number: "QR-9002", problems } });
  });
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  const panel = page.locator("#panel");
  await panel.getByLabel("Name", { exact: true }).fill("Another name");
  await panel.getByRole("button", { name: /^Save/ }).first().click();
  // Where the words say all there is, no code is beside them.
  await expect(panel.getByText("Required.", { exact: true })).toBeVisible();
  await panel.getByRole("link", { name: "QR-3071", exact: true }).click();
  await expect(page.getByRole("dialog", { name: "QR-3071" })).toContainText("sudo quickrest allow --restart --storage FOLDER");
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog", { name: "QR-3071" })).toHaveCount(0);
  await expect(panel.getByLabel("Name", { exact: true })).toHaveValue("Another name");
  // One that is in a log too; what only looks like a code stays as it is.
  await answerWith(page, "/api/v1/operations/*", (op) => Object.assign(op, { status: "failed", error_code: "restic_failed", error: "broken", log: ["Failed (QR-4013): broken", "part QR-3999 of 7"] }));
  await page.reload();
  await openPlan(page);
  await page.getByRole("tab", { name: "Runs" }).click();
  await page.locator("#view tr.clickable").first().click();
  const details = page.getByRole("dialog", { name: /^Backup #/ });
  await expect(details.getByRole("link", { name: "QR-4013", exact: true })).toHaveCount(2);
  await expect(details.locator("pre.log")).toContainText("Failed (QR-4013): broken");
  await expect(details.getByRole("link", { name: "QR-3999" })).toHaveCount(0);
  await details.getByRole("link", { name: "QR-4013", exact: true }).last().click();
  await expect(page.getByRole("dialog", { name: "QR-4013" })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(details).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(details).toBeHidden();
  // By its number in the search, for who was told it.
  await page.locator("#search-button").click();
  await page.keyboard.type("QR-4001");
  await expect(page.getByRole("option", { name: /^QR-4001 · There is no repository at this address\./ })).toBeVisible();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("dialog", { name: "QR-4001" })).toBeVisible();
});

test("the login says what to do about an error that needs more than its words", async ({ page }) => {
  const answers = [{ error: "wrong_credentials" }, { error: "too_many_attempts" }];
  await page.route("**/api/v1/login", (route) => route.fulfill({ status: 403, json: { ...answers.shift(), problems: [] } }));
  await page.goto("/login?sso_error=sso_failed");
  const [error, why] = [page.locator("#login-error"), page.locator("#login-why")];
  await expect(error).toHaveText("The provider's answer could not be checked: the log says why. (QR-2042)");
  await expect(why).toContainText("What came back from the provider did not pass the checks.");
  const logsIn = async () => {
    await page.getByLabel("Username").fill("e2e");
    await page.getByLabel("Password", { exact: true }).fill("not this one");
    await page.getByRole("button", { name: "Log in" }).click();
  };
  await logsIn();
  await expect(error).toHaveText("Wrong username or password.");
  await expect(why).toHaveText("");
  await logsIn();
  await expect(error).toHaveText("Too many attempts: wait a few minutes. (QR-2006)");
  await expect(why).toContainText("There were 10 wrong passwords from this address within 15 minutes");
  expect(await overflows(page)).toEqual([]);
});

test.describe("half past midnight in Rome, still the day before in UTC", () => {
  test.use({ timezoneId: "Europe/Rome" });

  test("a file is named for the day it is here, and an old copy for its own", async ({ page }) => {
    // The copies and their files are made up: nothing is exported.
    await page.clock.setFixedTime(new Date("2026-03-09T23:30:00Z"));
    const copy = { name: "state-old.json", created: Date.parse("2026-01-20T23:30:00Z") / 1000, reason: "schedule", size: 1000, plans: 1, storages: 1, history: false };
    await page.route("**/api/v1/state/copies", (route) => route.fulfill({ json: { dir: "/etc/quickrest/copies", copies: [copy] } }));
    const taken = [];
    await page.route("**/api/v1/state/export", (route) => {
      taken.push(route.request().postDataJSON().copy);
      return route.fulfill({ json: { made: "up" } });
    });
    await logIn(page);
    const exported = async (open) => {
      await open.click();
      const dialog = page.getByRole("dialog", { name: "Export to a file" });
      await dialog.getByLabel("Passphrase", { exact: true }).fill("a passphrase of this test");
      await dialog.getByLabel("Passphrase again").fill("a passphrase of this test");
      await dialog.getByLabel("Current password").fill("e2e-password-123");
      await dialog.getByRole("button", { name: "Export" }).click();
      const [file] = await Promise.all([page.waitForEvent("download"), dialog.getByRole("link", { name: "Download" }).click()]);
      await dialog.getByRole("button", { name: "Close" }).last().click();
      return file.suggestedFilename();
    };
    await page.goto("/#/settings/backup");
    const row = page.locator("tr", { hasText: "Restore" }).filter({ has: page.getByRole("button", { name: "Export" }) });
    expect(await exported(row.getByRole("button", { name: "Export" }))).toMatch(/^quickrest-state-.+-2026-01-21\.json$/);
    expect(await exported(page.locator(".setting-row").getByRole("button", { name: "Export" }))).toMatch(/^quickrest-state-.+-2026-03-10\.json$/);
    expect(taken).toEqual(["state-old.json", null]);
    await page.goto("/#/report");
    const [list] = await Promise.all([page.waitForEvent("download"), page.getByRole("button", { name: "Export CSV" }).click()]);
    expect(list.suggestedFilename()).toMatch(/^quickrest-report-\d+d-2026-03-10\.csv$/);
  });
});

test.describe("in Rome, with a server that keeps the time of another place", () => {
  test.use({ timezoneId: "Europe/Rome" });

  test("the times of the page say whose they are", async ({ page }) => {
    let zone = { name: null, offset: "+00:00" };
    let kind = "docker";
    await answerWith(page, "/api/v1/status", (status) => Object.assign(status, { zone, update: { ...status.update, kind } }));
    await page.route("**/api/v1/calendar?*", (route) => route.fulfill({ json: { runs: [{ at: Math.floor(Date.now() / 1000) + 3600, kind: "backup" }] } }));
    await logIn(page);
    const next = page.locator(".card", { hasText: "Next 24 hours" });
    await expect(next).toContainText(/Your time · Europe\/Rome \(UTC\+0[12]:00\)\. The server is at UTC\+00:00/);
    expect(await overflows(page)).toEqual([]);
    const inEditor = async () => {
      await page.goto("/#/plans/new");
      await openPart(page.locator("#view"), "When");
    };
    const note = page.locator(".schedule-preview").first();
    await inEditor();
    await expect(note).toContainText(/The hour goes by the server's time, UTC\+00:00\. The runs above are in yours, Europe\/Rome \(UTC\+0[12]:00\)\./);
    await expect(note).toContainText("set TZ=Europe/Rome in the environment of the container.");
    expect(await overflows(page)).toEqual([]);
    await openPlan(page);
    await expect(page.locator("#view")).toContainText("· the schedule goes by UTC+00:00");
    // Not in a container it is the time of the machine; and with the same one there is nothing to explain.
    kind = "package";
    await page.evaluate(() => refresh());
    await page.goto("/#/");
    await inEditor();
    await expect(note).toContainText("The runs above are in yours");
    await expect(note).not.toContainText("TZ=");
    zone = { name: "Europe/Rome", offset: await page.evaluate(() => offsetHere()) };
    await page.evaluate(() => refresh());
    await page.goto("/#/");
    await expect(next).toContainText("Server time · Europe/Rome (UTC+0");
    await inEditor();
    await expect(note).toContainText("Server time · Europe/Rome (UTC+0");
    await expect(note).not.toContainText("in yours");
  });
});

/** The configuration as the server has it, and a change made in it from elsewhere: another
 * page, another person. path: of the item; item: how it is found; change: its new fields. */
async function changeElsewhere(page, path, item, change) {
  const config = async () => (await page.request.get("/api/v1/config")).json();
  const { rev, ...now } = item(await config());
  const answer = await page.request.put(path(now), { headers: { "X-Requested-With": "fetch", "X-Reauth-Password": "e2e-password-123" }, data: { ...now, ...change } });
  expect(answer.status(), await answer.text()).toBe(200);
  return async () => item(await config());
}

test("a page left open does not undo what was changed elsewhere", async ({ page }) => {
  const plan = (config) => config.plans.find((p) => p.name.startsWith("Documents"));
  const ofPlan = (p) => `/api/v1/plans/${p.id}`;
  const settings = (config) => config.settings;
  // A page that has not read again yet that the configuration is another one.
  await answerWith(page, "/api/v1/status", (status) => {
    delete status.config_rev;
  });
  await logIn(page);
  await openPlan(page);
  const was = plan(await (await page.request.get("/api/v1/config")).json());
  try {
    // One click on a plan that is another now: only what it is for changes.
    let now = await changeElsewhere(page, ofPlan, plan, { excludes: ["*.iso"], schedule: "15 5 * * *" });
    await page.getByRole("button", { name: "More", exact: true }).first().click();
    await page.getByRole("menuitem", { name: "Pause" }).click();
    await expect(page.locator("#toasts")).toContainText("paused");
    expect(await now()).toMatchObject({ enabled: false, excludes: ["*.iso"], schedule: "15 5 * * *" });
    // An editor open while it changed: nothing is saved, and it says why; open again, it is right.
    await page.getByRole("button", { name: "Edit", exact: true }).first().click();
    const panel = page.locator("#panel");
    now = await changeElsewhere(page, ofPlan, plan, { excludes: ["*.iso", "*.img"] });
    await panel.locator('[data-field="name"] input').fill("Documents of the old page");
    await panel.getByRole("button", { name: "Save", exact: true }).click();
    await expect(panel.getByRole("alert").filter({ hasText: "Changed elsewhere" })).toBeVisible();
    expect(await now()).toMatchObject({ name: "Documents", excludes: ["*.iso", "*.img"] });
    await panel.getByRole("button", { name: "Close" }).click();
    await page.locator("#dialog").getByRole("button", { name: "Discard" }).click();
    await page.getByRole("button", { name: "Edit", exact: true }).first().click();
    await expect(panel.locator('[data-field="excludes"] textarea')).toHaveValue("*.iso\n*.img");
    await panel.getByRole("button", { name: "Close" }).click();
    // A setting: the others are as they were made elsewhere.
    await page.goto("/#/settings/general");
    now = await changeElsewhere(page, () => "/api/v1/settings", settings, { summary_schedule: "0 8 * * *" });
    await page.locator('[data-field="instance_name"] input').fill("Old page");
    await page.locator('[data-field="instance_name"] input').press("Tab");
    await expect(page.locator("#instance")).toHaveText("Old page");
    expect(await now()).toMatchObject({ instance_name: "Old page", summary_schedule: "0 8 * * *" });
    // A form with a field that is another now: nothing is sent.
    await page.locator(".settings-menu").getByRole("button", { name: "Notifications", exact: true }).click();
    const when = page.locator('[data-field="notify_on"] select');
    await expect(when).toBeVisible();
    now = await changeElsewhere(page, () => "/api/v1/settings", settings, { summary_schedule: "" });
    await when.selectOption("always");
    await page.locator(".settings-page").getByRole("button", { name: "Save", exact: true }).click();
    await expect(page.locator(".settings-page .error").filter({ hasText: "Changed elsewhere" })).toBeVisible();
    expect(await now()).toMatchObject({ notify_on: "failure", summary_schedule: "" });
  } finally {
    await changeElsewhere(page, ofPlan, plan, { name: was.name, enabled: was.enabled, excludes: was.excludes, schedule: was.schedule });
    await changeElsewhere(page, () => "/api/v1/settings", settings, { instance_name: "", notify_on: "failure", summary_schedule: "0 8 * * 1" });
  }
});

test("a plan is paused and resumed with nothing else of it sent, alone or among the chosen ones", async ({ page }) => {
  // The checkboxes of the plans are of advanced mode; the server saves nothing.
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
  });
  await logIn(page);
  await openPlan(page);
  const plan = async () => {
    const { rev, ...fields } = (await (await page.request.get("/api/v1/config")).json()).plans.find((p) => p.name === "Documents");
    return fields;
  };
  const was = await plan();
  const sent = [];
  page.on("request", (request) => {
    if (request.method() !== "GET") sent.push([request.method(), new URL(request.url()).pathname, request.postDataJSON() || {}]);
  });
  const paused = page.getByText("This plan is paused");
  const toasts = page.locator("#toasts");
  try {
    // From its menu, and back from the notice on its page.
    await page.getByRole("button", { name: "More", exact: true }).first().click();
    await page.getByRole("menuitem", { name: "Pause", exact: true }).click();
    await expect(toasts).toContainText("Documents paused.");
    await expect(paused).toBeVisible();
    expect(await plan()).toEqual({ ...was, enabled: false });
    await page.getByRole("button", { name: "Resume", exact: true }).click();
    await expect(toasts).toContainText("Documents resumed.");
    await expect(paused).toBeHidden();
    expect(await plan()).toEqual(was);
    // Among the chosen ones, in the list.
    await page.goto("/#/plans");
    const bar = page.getByRole("toolbar", { name: "The chosen plans" });
    for (const [action, said, enabled] of [["Pause", "One plan paused.", false], ["Resume", "One plan resumed.", true]]) {
      await page.getByRole("checkbox", { name: "Choose Documents" }).check();
      await bar.getByRole("button", { name: action, exact: true }).click();
      await expect(toasts).toContainText(said);
      await expect(bar).toBeHidden();
      expect(await plan()).toEqual({ ...was, enabled });
    }
    expect(sent).toEqual(["pause", "resume", "pause", "resume"].map((action) => ["POST", `/api/v1/plans/${was.id}/${action}`, {}]));
  } finally {
    await page.request.post(`/api/v1/plans/${was.id}/${was.enabled ? "resume" : "pause"}`, { headers: { "X-Requested-With": "fetch" } });
  }
});

test("a new password from a page left open does not bring back the roles of then", async ({ page }) => {
  const headers = { "X-Requested-With": "fetch", "X-Reauth-Password": "e2e-password-123" };
  const person = async () => (await (await page.request.get("/api/v1/users")).json()).users.find((one) => one.name === "eve");
  await logIn(page);
  await page.request.post("/api/v1/users", { headers, data: { name: "eve", password: "the-password-of-eve", roles: ["admin"] } });
  try {
    await page.goto("/#/settings/people");
    const row = page.locator("tr").filter({ hasText: "eve" });
    await expect(row).toBeVisible();
    // Another admin takes the role away.
    await page.request.put("/api/v1/users/eve", { headers, data: { roles: ["viewer"] } });
    await row.getByRole("button", { name: "Change" }).click();
    const dialog = page.locator("#dialog");
    await dialog.getByLabel("New password").fill("another-password-of-eve");
    await dialog.getByLabel("Current password").fill("e2e-password-123");
    await dialog.getByRole("button", { name: "Save", exact: true }).click();
    await expect(dialog).toBeHidden();
    expect((await person()).roles).toEqual(["viewer"]);
    // A role changed here is.
    await row.getByRole("button", { name: "Change" }).click();
    await dialog.getByText("Operator", { exact: true }).click();
    await dialog.getByLabel("Current password").fill("e2e-password-123");
    await dialog.getByRole("button", { name: "Save", exact: true }).click();
    await expect(dialog).toBeHidden();
    expect((await person()).roles).toEqual(["operator"]);
  } finally {
    await page.request.delete("/api/v1/users/eve", { headers });
  }
});

test("single sign-on changed elsewhere is not written over, and shows when it is opened again", async ({ page }) => {
  // The server's part, which its own tests try: what was read before the last change is refused.
  // The one here may have single sign-on from the environment, and then nobody changes it.
  const rule = (group) => ({ group, user: "", email: "", roles: ["admin"] });
  const server = { turn: 1, settings: {
    name: "Provider", issuer: "https://id.example.com", client_id: "quickrest", redirect_url: "https://nas.example.com/login/oidc/callback",
    scopes: "openid profile", username_claim: "preferred_username", groups_claim: "groups", rules: [rule("everyone")], ca: "", local_login: true,
  } };
  await page.route("**/api/v1/oidc", async (route) => {
    if (route.request().method() === "PUT") {
      const { rev, ...asked } = route.request().postDataJSON();
      if (rev !== `turn ${server.turn}`) return route.fulfill({ status: 409, json: { error: "changed_elsewhere" } });
      Object.assign(server, { turn: server.turn + 1, settings: asked });
      return route.fulfill({ json: { ok: true } });
    }
    const response = await route.fetch();
    const settings = { ...server.settings, client_secret: null, secret_set: false, rev: `turn ${server.turn}` };
    return route.fulfill({ response, json: { ...(await response.json()), from_env: false, problem: "", settings } });
  });
  await logIn(page);
  await page.goto("/#/settings/access");
  const change = page.locator(".setting-group").filter({ hasText: "https://id.example.com" }).getByRole("button", { name: "Change", exact: true });
  await expect(change).toBeVisible();
  // Another admin gives the Admin role to fewer people.
  Object.assign(server, { turn: 2, settings: { ...server.settings, rules: [rule("admins")] } });
  await change.click();
  const dialog = page.locator("#dialog");
  const rename = async () => {
    await dialog.getByLabel("Name on the login page").fill("Our people");
    await dialog.getByLabel("Current password").fill("e2e-password-123");
    await dialog.getByRole("button", { name: "Save", exact: true }).click();
  };
  await rename();
  await expect(dialog.getByRole("alert").filter({ hasText: "Changed elsewhere" })).toBeVisible();
  expect(server.settings.rules).toEqual([rule("admins")]);
  // Opened again, it is as the other one left it, and it can be saved.
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await change.click();
  await rename();
  await expect(dialog).toBeHidden();
  expect([server.settings.name, server.settings.rules]).toEqual(["Our people", [rule("admins")]]);
});

test("a change made elsewhere shows by itself", async ({ page }) => {
  const plan = (config) => config.plans.find((p) => p.name.startsWith("Documents"));
  await logIn(page);
  await openPlan(page);
  await changeElsewhere(page, (p) => `/api/v1/plans/${p.id}`, plan, { name: "Documents renamed" });
  try {
    await expect(page.getByRole("heading", { name: "Documents renamed", level: 1 })).toBeVisible();
  } finally {
    await changeElsewhere(page, (p) => `/api/v1/plans/${p.id}`, plan, { name: "Documents" });
  }
});

test("a double click does a thing once", async ({ page }) => {
  /** @type {string[]} */
  const sent = [];
  page.on("request", (request) => {
    if (request.method() === "POST") sent.push(new URL(request.url()).pathname);
  });
  const tokens = async () => (await (await page.request.get("/api/v1/tokens")).json()).tokens.filter((one) => one.name === "clicked twice");
  await logIn(page);
  await page.goto("/#/settings/access");
  await page.getByRole("button", { name: "New token" }).click();
  const dialog = page.locator("#dialog");
  await dialog.getByLabel("What it is for").fill("clicked twice");
  await dialog.getByLabel("Current password").fill("e2e-password-123");
  sent.length = 0;
  await dialog.getByRole("button", { name: "Make the token" }).dblclick();
  await expect(dialog.locator(".key-shown")).toBeVisible();
  // Time for a second one to be asked for, and made.
  await page.waitForTimeout(1500);
  const made = await tokens();
  for (const token of made) {
    await page.request.delete(`/api/v1/tokens/${token.id}`, { headers: { "X-Requested-With": "fetch", "X-Reauth-Password": "e2e-password-123" } });
  }
  expect([sent, made.length]).toEqual([["/api/v1/tokens"], 1]);
  await dialog.getByRole("button", { name: "Close" }).last().click();
  // One that is over at once, before the second click comes.
  await page.route("**/api/v1/storages/*/test", (route) => route.fulfill({ json: { state: "ok" } }));
  await page.goto("/#/storages");
  sent.length = 0;
  await page.locator(".storage").first().getByRole("button", { name: "Test", exact: true }).dblclick({ delay: 120 });
  await page.waitForTimeout(1000);
  expect(sent.length).toBe(1);
});

test("a storage saved is not saved twice while the page reads it", async ({ page }) => {
  await logIn(page);
  const folder = path.join(root, "repos", "once");
  fs.mkdirSync(folder, { recursive: true });
  const made = async () => (await (await page.request.get("/api/v1/config")).json()).storages.filter((one) => one.location === folder);
  await page.goto("/#/storages/new");
  const panel = page.locator("#panel");
  await panel.getByRole("button", { name: /^Local folder/ }).first().click();
  await panel.getByLabel("Name").fill("Once");
  await panel.getByLabel("Folder").fill(folder);
  // A slow line: the page reads again what it shows, for a while.
  await page.route("**/api/v1/dashboard**", async (route) => {
    await new Promise((done) => setTimeout(done, 2500));
    await route.continue().catch(() => {});
  });
  const save = panel.getByRole("button", { name: "Save and test" });
  const saved = page.waitForResponse((answer) => answer.request().method() === "POST" && answer.url().endsWith("/api/v1/storages"));
  await save.click();
  await saved;
  await page.waitForTimeout(500);
  await save.click({ force: true });
  await expect(panel.getByRole("button", { name: "New plan on it" })).toBeVisible();
  const found = await made();
  for (const one of found) await page.request.delete(`/api/v1/storages/${one.id}`, { headers: { "X-Requested-With": "fetch" } });
  expect(found.length).toBe(1);
});

test("what comes late opens nothing over what the person went on to", async ({ page }) => {
  /** The answers of path given 1.5 s later than they come. */
  const late = (glob) => page.route(glob, async (route) => {
    await new Promise((done) => setTimeout(done, 1500));
    await route.continue().catch(() => {});
  });
  const dialog = page.locator("#dialog");
  await logIn(page);
  await page.goto("/#/storages");
  // The folders of a storage, after Cancel.
  await page.locator(".storage").first().getByRole("button", { name: "Browse the storage" }).click();
  await expect(dialog.locator(".folders button").last()).toBeVisible();
  await late("**/folders?**");
  await dialog.locator(".folders button").last().click();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await page.waitForTimeout(2500);
  await expect(dialog).toBeHidden();
  // An operation asked for on a page left meanwhile.
  await late(/\/api\/v1\/operations\/\d+$/);
  await page.goto("/#/activity");
  await page.locator("table.ops tbody tr").first().click();
  await page.waitForTimeout(200);
  await page.goto("/#/settings/keys");
  await page.waitForTimeout(2500);
  await expect(dialog).toBeHidden();
  // The key, once its dialog was closed; shown when it is waited for.
  await late("**/api/v1/key/reveal");
  for (const closed of [true, false]) {
    await page.getByRole("button", { name: "Show the key" }).click();
    await dialog.getByLabel("Current password").fill("e2e-password-123");
    await dialog.getByRole("button", { name: "Show the key" }).click();
    if (closed) {
      await page.waitForTimeout(200);
      await page.keyboard.press("Escape");
      await page.waitForTimeout(2500);
      await expect(dialog).toBeHidden();
    } else await expect(dialog.locator(".key-shown")).toBeVisible();
  }
  await dialog.getByRole("button", { name: "Close" }).last().click();
  // The report, read when another page is there already: its title is not written over.
  await page.route("**/api/v1/report**", async (route) => {
    await new Promise((done) => setTimeout(done, 3500));
    await route.continue().catch(() => {});
  });
  await page.goto("/#/report");
  await page.waitForTimeout(200);
  await page.goto("/#/plans");
  await page.waitForTimeout(4500);
  await expect(page.locator("#title")).toHaveText("Plans");
});

test("a session that ends while something is written keeps it, and goes on after the login", async ({ page }) => {
  let asked = 0;
  page.on("dialog", async (question) => {
    asked += 1;
    await question.dismiss();
  });
  await logIn(page);
  await page.goto("/#/plans/new");
  const folders = page.getByLabel("What to back up");
  await folders.fill("/srv/half-written");
  await page.context().clearCookies();
  const band = page.getByText(/^Your session is over/);
  await expect(band).toBeVisible();
  // Read again more than once: said once, and never asked to leave.
  await page.waitForTimeout(5000);
  await expect(band).toHaveCount(1);
  expect(await overflows(page)).toEqual([]);
  // The login of another tab is this page's too.
  await page.request.post("/api/v1/login", { headers: { "X-Requested-With": "fetch" }, data: { username: "e2e", password: "e2e-password-123" } });
  await expect(page.locator("#toasts").getByText("You are logged in again")).toBeVisible();
  await expect(band).toHaveCount(0);
  await expect(folders).toHaveValue("/srv/half-written");
  expect(asked).toBe(0);
  // With nothing written, the login comes by itself, as before.
  await page.evaluate(() => {
    for (const node of document.querySelectorAll("#view [data-dirty]")) delete (/** @type {HTMLElement} */ (node)).dataset.dirty;
  });
  await page.context().clearCookies();
  await expect(page).toHaveURL(/\/login#\/plans\/new$/);
});

test("a storage tested by hand says which address does not answer", async ({ page }) => {
  await page.route("**/api/v1/storages/*/test", (route) => route.fulfill({ json: { state: "failed", code: "storage_refused", params: { address: "nas.example:22" } } }));
  await logIn(page);
  await page.goto("/#/storages");
  await page.locator("article.storage").first().getByRole("button", { name: "Test", exact: true }).click();
  await expect(page.locator("#toasts")).toContainText("The server refuses the connection at nas.example:22:");
});

test("a recovery code can be typed on a phone, at the login and where the password is asked again", async ({ page }) => {
  // A phone shows only digits for a one-time code; a recovery code has letters.
  const sent = [];
  await page.route("**/api/v1/login", (route) => {
    sent.push(route.request().postDataJSON());
    return route.fulfill({ status: 401, json: { error: sent.length > 1 ? "wrong_code" : "code_required", problems: [] } });
  });
  await page.goto("/");
  await page.getByLabel("Username").fill("e2e");
  await page.getByLabel("Password", { exact: true }).fill("e2e-password-123");
  await expect(page.getByRole("button", { name: "Use a recovery code" })).toBeHidden();
  await page.getByRole("button", { name: "Log in" }).click();
  await expect(page.getByLabel("One-time code")).toHaveAttribute("inputmode", "numeric");
  await page.getByRole("button", { name: "Use a recovery code" }).click();
  const recovery = page.getByLabel("Recovery code");
  await expect(recovery).toHaveAttribute("inputmode", "text");
  await expect(recovery).toBeFocused();
  expect(await overflows(page)).toEqual([]);
  await recovery.fill("ABCDE-23456");
  await page.getByRole("button", { name: "Log in" }).click();
  await expect.poll(() => sent.at(-1).code).toBe("ABCDE-23456");
  await page.getByRole("button", { name: "Use a code of the app" }).click();
  await expect(page.getByLabel("One-time code")).toHaveAttribute("inputmode", "numeric");
  await page.unroute("**/api/v1/login");

  // In the page, with the second factor on.
  await answerWith(page, "/api/v1/auth", (auth) => {
    if (auth.username) auth.totp = true;
  });
  await logIn(page);
  await page.goto("/#/settings/keys");
  await page.getByRole("button", { name: "Show the recovery kit" }).click();
  const dialog = page.getByRole("dialog", { name: "Recovery kit" });
  await expect(dialog.getByLabel("One-time code")).toHaveAttribute("inputmode", "numeric");
  await dialog.getByRole("button", { name: "Use a recovery code" }).click();
  await expect(dialog.getByLabel("Recovery code")).toHaveAttribute("inputmode", "text");
  await dialog.getByLabel("Recovery code").fill("ABCDE-23456");
  await dialog.getByLabel("Current password").fill("e2e-password-123");
  expect(await overflows(page)).toEqual([]);
  const asked = page.waitForRequest("**/api/v1/recovery-kit");
  await page.route("**/api/v1/recovery-kit", (route) => route.fulfill({ status: 403, json: { error: "reauth_wrong", problems: [] } }));
  await dialog.getByRole("button", { name: "Show the recovery kit" }).click();
  expect((await asked).headers()["x-reauth-code"]).toBe("ABCDE-23456");
});

test("a request not written as the page expects does not hide the others waiting for an approval", async ({ page }) => {
  // The gateway keeps a request as it came: the core looks into it only once it is approved.
  const asked = { asked_by: "bob", asked_at: 1, status: "pending", mine: false, body_size: 9, body_sha256: "00", reason: "", decided_by: "", note: "" };
  const odd = [
    { method: "POST", path: "/api/v1/users", body: { name: "eve", roles: "admin" } },
    { method: "POST", path: "/api/v1/plans/documents/command", body: { args: "forget" } },
    { method: "DELETE", path: "/api/v1/users/%zz", body: null },
  ];
  await answerWith(page, "/api/v1/approvals", (answer) => {
    answer.enabled = true;
    answer.approvals = [...odd, { method: "POST", path: "/api/v1/recovery-kit", body: null }].map((a, i) => ({ id: `a${i}`, ...asked, ...a }));
  });
  await logIn(page);
  await page.goto("/#/approvals");
  await expect(page.locator(".approval-card")).toHaveCount(4);
  // What cannot be put in words is shown as it was sent.
  const heads = page.locator(".approval-head strong");
  for (const [i, request] of odd.entries()) await expect(heads.nth(i)).toHaveText(`${request.method} ${request.path}`);
  await expect(page.getByRole("button", { name: "Approve" })).toHaveCount(4);
  expect(await overflows(page)).toEqual([]);
});

test("a request approved and not run yet can still be withdrawn, and its wait ends", async ({ page }) => {
  await answerWith(page, "/api/v1/auth", (auth) => {
    if (auth.username) Object.assign(auth, { totp: true, four_eyes: true });
  });
  const approval = { id: "a1b2c3d4", method: "POST", path: "/api/v1/key/reveal", body: {}, asked_by: "e2e", status: "pending" };
  await page.route("**/api/v1/key/reveal", (route) => route.fulfill({ status: 403, json: { error: "approval_pending", approval, problems: [] } }));
  await page.route("**/api/v1/approvals/a1b2c3d4", (route) => route.fulfill({ json: approval }));
  // The first try does not get through: the request is not withdrawn, and the page says so.
  let refused = true;
  await page.route("**/api/v1/approvals/a1b2c3d4/deny", (route) => (refused
    ? route.fulfill({ status: 500, json: { error: "save_failed", problems: [] } })
    : route.fulfill({ json: { ...approval, status: "cancelled" } })));
  await logIn(page);
  await page.goto("/#/settings/keys");
  await page.getByRole("button", { name: "Show the key", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Global encryption key" });
  await dialog.getByLabel("Current password").fill("e2e-password-123");
  await dialog.getByLabel("One-time code").fill("111111");
  await dialog.getByRole("button", { name: "Show the key", exact: true }).click();
  const waiting = dialog.locator(".approval-wait");
  Object.assign(approval, { status: "approved", decided_by: "ann" });
  await expect(waiting.getByRole("button", { name: "Run it" })).toBeVisible();
  await waiting.getByRole("button", { name: "Withdraw" }).click();
  await expect(waiting.getByRole("status")).toHaveClass(/error/);
  await expect(waiting.getByRole("button", { name: "Run it" })).toBeVisible();
  refused = false;
  await waiting.getByRole("button", { name: "Withdraw" }).click();
  await expect(waiting).toHaveCount(0);
  await expect(dialog.getByRole("alert").filter({ hasText: "withdrawn" })).toBeVisible();
});

test("a new plan refused once still says what a part misses", async ({ page }) => {
  await page.route("**/api/v1/plans", (route) => (route.request().method() === "POST"
    ? route.fulfill({ status: 400, json: { error: "invalid_config", problems: [{ field: "path", code: "repo_path_invalid", params: {} }] } })
    : route.fallback()));
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  const folders = page.getByLabel("What to back up");
  const place = page.getByLabel("Folder in the storage");
  const missing = page.getByRole("alert").filter({ hasText: "Fill in what is marked before going on." });
  const save = page.getByRole("button", { name: "Save", exact: true });
  // Saved with nothing in it: the part that misses something opens, and says it by the field.
  await openList(view);
  await save.click();
  await expect(folders).toBeVisible();
  await expect(missing).toBeVisible();
  await expect(page.locator('[data-field="paths"] .field-error')).toHaveText("Tick at least one folder or file.");
  await folders.fill(path.join(root, "data", "docs"));
  await page.getByRole("button", { name: "Next: Where" }).click();
  await expect(missing).toHaveCount(0);
  await expect(place).toHaveValue("Docs");
  await openList(view);
  await save.click();
  // Refused by the core: the part of the problem, with its words; what is missing there is said
  // again at the next try.
  await expect(place).toBeVisible();
  await expect(page.locator('[data-field="path"] .field-error')).not.toBeEmpty();
  await place.fill("");
  await page.getByRole("button", { name: "Next: When" }).click();
  await expect(missing).toBeVisible();
  await expect(place).toBeVisible();
  await openList(view);
  await save.click();
  await expect(missing).toBeVisible();
  await expect(place).toBeVisible();
  expect(await overflows(page)).toEqual([]);
});

test("a request that waits for another admin stays in sight when its dialog closes", async ({ page }) => {
  // The answers of an install with four eyes and the second factor on.
  const texts = await (await page.request.get("/static/i18n/en.json")).json();
  await answerWith(page, "/api/v1/auth", (auth) => {
    if (auth.username) Object.assign(auth, { totp: true, four_eyes: true });
  });
  const approval = { id: "a1b2c3d4", method: "POST", path: "/api/v1/key/reveal", body: {}, asked_by: "e2e", status: "pending" };
  await page.route("**/api/v1/key/reveal", (route) => (route.request().headers()["x-reauth-code"] === "222222"
    ? route.fulfill({ json: { key: "the-key-shown-once" } })
    : route.fulfill({ status: 403, json: { error: "approval_pending", approval, problems: [] } })));
  await page.route("**/api/v1/approvals/a1b2c3d4", (route) => route.fulfill({ json: approval }));
  await logIn(page);
  await page.goto("/#/settings/keys");
  await page.getByRole("button", { name: "Show the key", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Global encryption key" });
  await dialog.getByLabel("Current password").fill("e2e-password-123");
  await dialog.getByLabel("One-time code").fill("111111");
  await dialog.getByRole("button", { name: "Show the key", exact: true }).click();
  await expect(dialog.locator(".approval-wait")).toContainText(texts["approval.asked_title"]);
  const above = await dialog.locator(".approval-wait").evaluate((box) => box.getBoundingClientRect().top - /** @type {Element} */ (box.previousElementSibling).getBoundingClientRect().bottom);
  expect(above).toBeGreaterThan(8);
  // Its dialog closed, to go on working: the request waits on, in the page.
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  const waiting = page.locator(".approval-wait");
  await expect(waiting).toBeVisible();
  await expect(waiting.getByRole("button", { name: "Withdraw" })).toBeVisible();
  expect(await overflows(page)).toEqual([]);
  // Approved: the code used to ask is over, a new one is typed there, and it runs.
  Object.assign(approval, { status: "approved", decided_by: "ann" });
  await expect(waiting).toContainText(texts["approval.approved_title"]);
  // A message that stays covers nothing of it, and the button is under the field.
  await page.evaluate(() => toast("A message that stays until it is closed.", "error"));
  await expect(page.locator(".toast.error")).toBeVisible();
  const places = await waiting.evaluate((box) => [...box.querySelectorAll("input, button")].map((node) => {
    const place = node.getBoundingClientRect();
    const seen = node.contains(document.elementFromPoint(place.x + place.width / 2, place.y + place.height / 2));
    return { name: node.textContent || node.tagName, seen, top: Math.round(place.top), bottom: Math.round(place.bottom) };
  }));
  expect(places.filter((place) => !place.seen)).toEqual([]);
  const [code, run] = ["INPUT", "Run it"].map((name) => /** @type {{ top: number, bottom: number }} */ (places.find((place) => place.name === name)));
  expect(run.top).toBeGreaterThanOrEqual(code.bottom);
  expect(await overflows(page)).toEqual([]);
  await waiting.getByLabel("One-time code").fill("222222");
  await waiting.getByRole("button", { name: "Run it" }).click();
  await expect(page.getByRole("dialog").locator(".key-shown")).toHaveValue("the-key-shown-once");
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toBeHidden();
  await expect(waiting).toHaveCount(0);
});

for (const how of ["the button", "Enter"]) {
  test(`a login sent before the page is ready waits for it, and its password is in no address: ${how}`, async ({ page }) => {
    /** @type {string[]} */
    const opened = [];
    page.on("request", (request) => {
      if (request.isNavigationRequest()) opened.push(request.url());
    });
    /** @type {() => void} */
    let answer = () => {};
    const late = new Promise((done) => {
      answer = () => done(undefined);
    });
    await page.route("**/api/v1/auth", async (route) => {
      await late;
      await route.continue();
    });
    await page.goto("/login");
    await page.getByLabel("Username").fill("e2e");
    const password = page.getByLabel("Password", { exact: true });
    await password.fill("e2e-password-123");
    if (how === "Enter") await password.press("Enter");
    else await page.getByRole("button", { name: "Log in" }).click();
    await expect(page.locator("#login-button")).toBeDisabled();
    answer();
    await expect(page.getByRole("heading", { name: "Dashboard" })).toBeVisible();
    expect(opened.map((address) => new URL(address).search)).toEqual(["", ""]);
  });
}

test("the cursor of the login is where one starts from, and stays where it is put", async ({ page }) => {
  /** The field with the cursor, once the page has been drawn again a few times. */
  const cursor = () => page.evaluate(async () => {
    for (let frame = 0; frame < 5; frame++) await new Promise((drawn) => requestAnimationFrame(drawn));
    return document.activeElement?.getAttribute("name");
  });
  // Reached from another page of the same tab, as when a session ends.
  await page.goto("/login");
  await page.goto("/");
  expect(await page.evaluate(() => document.activeElement?.getAttribute("name"))).toBe("username");
  await page.getByLabel("Password", { exact: true }).focus();
  expect(await cursor()).toBe("password");
  // The first setup starts from the code of the log.
  await page.route("**/api/v1/auth", (route) => route.fulfill({ json: { enabled: false } }));
  await page.goto("/");
  await expect(page.getByLabel("Setup code")).toBeVisible();
  expect(await cursor()).toBe("code");
});

test("what was typed before the page asks for the first setup is not sent", async ({ page }) => {
  /** @type {string[]} */
  const sent = [];
  page.on("request", (request) => {
    if (request.method() === "POST") sent.push(request.url());
  });
  await page.route("**/api/v1/auth", async (route) => {
    await page.locator("#login-button:disabled").waitFor();
    await route.fulfill({ json: { enabled: false } });
  });
  await page.goto("/login");
  await page.getByLabel("Password", { exact: true }).fill("e2e-password-123");
  await page.getByRole("button", { name: "Log in" }).click();
  await expect(page.getByLabel("Setup code")).toBeFocused();
  await expect(page.getByRole("button", { name: "Create", exact: true })).toBeEnabled();
  expect(sent).toEqual([]);
});

test("a provider that cannot be reached is told with the other way in, where there is one", async ({ page }) => {
  let passwords = true;
  await page.route("**/api/v1/auth", (route) => route.fulfill({ json: { enabled: true, source: "file", username: "", totp: false, local_login: passwords, sso: { enabled: true, name: "Keycloak" }, four_eyes: false } }));
  const [error, password] = [page.locator("#login-error"), page.getByLabel("Password", { exact: true })];
  await page.goto("/login?sso_error=sso_unavailable");
  await expect(error).toHaveText("The provider cannot be reached: try again, or log in with the password. (QR-2040)");
  await expect(password).toBeVisible();
  // Only the provider logs in: no password is asked for, nor told of.
  passwords = false;
  await page.goto("/login?sso_error=sso_unavailable&again=1");
  await expect(error).toHaveText(/^The provider cannot be reached: try again in a moment\. .*WEBUI_LOCAL_LOGIN=true\.$/);
  await expect(password).toBeHidden();
  await page.goto("/login?sso_error=sso_expired");
  await expect(error).toHaveText("The sign-in took too long, or was started elsewhere: try again.");
  expect(await overflows(page)).toEqual([]);
});

test("a login page whose script did not come sends nothing by itself", async ({ page }) => {
  await page.route("**/static/login.js", (route) => route.abort());
  await page.goto("/login");
  // What the browser refuses to do; asked once, before: after a form it did not send, Chrome's
  // driver waits for the page that form would have opened.
  const refused = page.evaluate(() => new Promise((done) => {
    document.addEventListener("securitypolicyviolation", (event) => done(event.effectiveDirective));
  }));
  await page.locator('input[name="username"]').fill("e2e");
  await page.locator('input[name="password"]').fill("e2e-password-123");
  await page.keyboard.press("Enter");
  expect(await refused).toBe("form-action");
  expect(new URL(page.url()).search).toBe("");
});

test("the first setup says how long a password may be", async ({ page }) => {
  // The answers of an install without an account, whose setup refuses a short password.
  await page.route("**/api/v1/auth", (route) => route.fulfill({ json: { enabled: false } }));
  await page.route("**/api/v1/setup", (route) => route.fulfill({ status: 400, json: { error: "password_too_short", params: { min: 8, max: 256 }, problems: [] } }));
  await page.goto("/login");
  await page.getByLabel("Setup code").fill("1234");
  await page.getByLabel("Password", { exact: true }).fill("short");
  await page.getByLabel("Password again").fill("short");
  await page.getByRole("button", { name: "Create", exact: true }).click();
  await expect(page.locator("#login-error")).toHaveText("A password has between 8 and 256 characters.");
});

test("the link to HTTPS of the login leads to the page asked for", async ({ page, baseURL }) => {
  // Plain HTTP on a name that is not this machine's: the pages are those of the server under test.
  await page.route("http://quickrest.test/**", async (route) => {
    const url = route.request().url().replace("http://quickrest.test", /** @type {string} */ (baseURL));
    return route.fulfill({ response: await route.fetch({ url }) });
  });
  await page.goto("http://quickrest.test/login#/plans/abcd1234/runs");
  await expect(page.getByRole("link", { name: "Use HTTPS" })).toHaveAttribute("href", "https://quickrest.test/login#/plans/abcd1234/runs");
});

test("the notice that snapshots wait to be deleted does not show over their list", async ({ page }) => {
  await answerWith(page, "/api/v1/status", (status) => {
    status.deletions = { waiting: 2, next: Math.floor(Date.now() / 1000) + 3600 };
  });
  await logIn(page);
  await page.goto("/#/settings/general");
  // Among the alerts under the bell, which open by themselves for a new one, over the menu on a phone.
  const notice = page.locator("#banners").getByText("2 snapshots wait to be deleted");
  await expect(notice).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(notice).toBeHidden();
  const parts = page.locator(".settings-menu");
  await parts.getByRole("button", { name: "Safeguards", exact: true }).click();
  await expect(notice).toHaveCount(0);
  await parts.getByRole("button", { name: "General", exact: true }).click();
  await expect(notice).toHaveCount(1);
});

test("one snapshot that waits to be deleted is not told as many", async ({ page }) => {
  await answerWith(page, "/api/v1/status", (status) => {
    status.deletions = { waiting: 1, next: Math.floor(Date.now() / 1000) + 3600 };
  });
  await answerWith(page, "/api/v1/deletions", (answer) => {
    answer.delay = 24;
  });
  await logIn(page);
  await page.goto("/#/settings/general");
  await expect(page.locator("#banners").getByText("One snapshot waits to be deleted")).toBeVisible();
  await page.keyboard.press("Escape");
  await page.locator(".settings-menu").getByRole("button", { name: "Safeguards", exact: true }).click();
  await expect(page.locator('[data-field="delete_delay"] option:checked')).toHaveText("1 day");
});

test("a new plan is saved as soon as it says what to back up, and nothing written is lost to a template", async ({ page }) => {
  // The templates' folders are allowed here, and the server saves nothing.
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
    config.roots.backup = ["/home", "/etc", "/srv", path.join(root, "data")];
  });
  const sent = [];
  await page.route("**/api/v1/plans", (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    sent.push(route.request().postDataJSON());
    return route.fulfill({ status: 400, json: { error: "invalid_config", problems: [] } });
  });
  await page.route("**/api/v1/plans/dry-run", (route) => route.fulfill({ status: 409, json: { error: "dry_run_unavailable" } }));
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  const folders = page.getByLabel("What to back up");
  const name = page.locator('[data-field="name"] input');
  const start = view.getByRole("group", { name: "Start from" });
  await expect(folders).toBeVisible();
  // The folders come first: no scrolling to them, on a phone either.
  expect((await folders.boundingBox()).y).toBeLessThan(400);
  expect(await outline(page)).toMatchObject({ What: "Choose what to back up", When: "Every day at 03:00 AM", Advanced: "The defaults" });
  await folders.fill("/srv/photos");
  await expect(name).toHaveValue("Photos");
  // A template beside what is written, then another; each one goes as it came.
  await start.getByRole("button", { name: "Home folders" }).click();
  await expect(folders).toHaveValue("/srv/photos\n/home");
  await expect(name).toHaveValue("Photos and home");
  await expect.poll(() => outline(page)).toMatchObject({ What: "/srv/photos, /home | 4 exclusions", Where: "Local folder / Photos-and-home | No copy elsewhere", When: "Every day at 02:00 AM" });
  await start.getByRole("button", { name: "Server settings" }).click();
  await expect(folders).toHaveValue("/srv/photos\n/home\n/etc");
  await start.getByRole("button", { name: "Home folders" }).click();
  await expect(folders).toHaveValue("/srv/photos\n/etc");
  await expect.poll(() => outline(page)).toMatchObject({ What: "/srv/photos, /etc", When: "Every day at 02:30 AM", Retention: "7 daily · 4 weekly · 12 monthly · 3 yearly" });
  // One that this machine may not back up says why, and changes nothing; one of a folder that is not there is not shown.
  await start.getByRole("button", { name: "Docker volumes" }).click({ force: true });
  await expect(view.getByText("Docker volumes: Needs /var/lib/docker/volumes in BACKUP_ROOTS.")).toBeVisible();
  expect(await page.evaluate(() => {
    const { roots } = STATE.config;
    const shown = (backup, absent) => {
      STATE.config.roots = { ...roots, backup, absent };
      const told = [planTemplates().map(([key]) => key).join(" "), rootsHere().join(" ")];
      STATE.config.roots = roots;
      return told;
    };
    const all = ["/etc", "/home", "/srv", "/opt", "/var/lib/docker/volumes"];
    return [shown(all, []), shown(all, ["/var/lib/docker/volumes", "/opt"]), shown(["/etc"], []), shown(["/etc"], ["/etc"])];
  })).toEqual([
    ["home settings services docker", "/etc /home /srv /opt /var/lib/docker/volumes"],
    ["home settings services", "/etc /home /srv"],
    ["home settings services docker", "/etc"],
    ["home settings services docker", "/etc"],
  ]);
  await expect(folders).toHaveValue("/srv/photos\n/etc");
  // A name, a schedule somebody chose: no template touches them any more. Emptied to write
  // another one, the name stays empty; left empty, it is proposed again.
  await openList(view);
  await name.fill("");
  await page.waitForTimeout(200);
  await expect(name).toHaveValue("");
  await name.press("Tab");
  await expect(name).toHaveValue("Photos and etc");
  await name.fill("The family archive");
  await openPart(view, "When");
  await view.getByRole("radio", { name: "Every week" }).click();
  await openPart(view, "What");
  await start.getByRole("button", { name: "Home folders" }).click();
  await expect(name).toHaveValue("The family archive");
  await expect.poll(() => outline(page)).toMatchObject({ Where: "Local folder / The-family-archive | No copy elsewhere", When: /^Every Monday/ });
  expect(await overflows(page)).toEqual([]);
  await openList(view);
  await view.getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() => sent.length).toBe(1);
  expect(sent[0]).toMatchObject({ name: "The family archive", path: "The-family-archive", paths: ["/srv/photos", "/etc", "/home"], schedule: "0 3 * * 1", retention: { keep_yearly: 0 } });
  expect(Object.keys(sent[0]).filter((key) => ["named", "proposed", "brought", "from_storage"].includes(key))).toEqual([]);
});

test("the folders chosen are counted once, and each click on what is left out says what is left", async ({ page }) => {
  const asked = [];
  let answer = null;
  await page.route("**/api/v1/plans/dry-run", (route) => {
    asked.push(route.request().postDataJSON());
    return route.fulfill(answer);
  });
  const GIB = 1024 ** 3;
  const folder = (at, files, size, apart = []) => ({ path: at, files, dirs: 1, others: 0, bytes: size * GIB, apart: apart.map(([names, n, big]) => ({ names, files: n, bytes: big * GIB })) });
  // A cache inside downloaded packages is of both: leaving out one of them takes it away, both once.
  answer = { json: { files: 110, dirs: 2, others: 0, bytes: 30 * GIB, missing: ["/srv/gone"], errors: 0, unreadable: [], truncated: false,
    folders: [folder("/srv/a", 100, 20, [[["caches"], 10, 4], [["caches", "packages"], 5, 2], [["packages"], 20, 6]]), folder("/srv/b", 10, 10)] } };
  await logIn(page);
  await page.goto("/#/plans/new");
  const folders = page.getByLabel("What to back up");
  const box = page.locator(".folder-count");
  await expect(folders).toBeVisible();
  await expect(box).toBeHidden();
  await folders.fill("/srv/a\n/srv/b\n/srv/gone");
  await expect(box).toContainText("Counting the files…");
  await expect(box.locator(".total")).toHaveText("A backup would take110 files, 30 GiB");
  await expect(box.locator(".count-row")).toHaveText(["/srv/a100 files, 20 GiB", "/srv/b10 files, 10 GiB", /^A backup would take/]);
  await expect(box.locator(".banner")).toContainText("/srv/gone");
  const chip = (name) => page.getByRole("button", { name, exact: false }).and(page.locator(".chip"));
  await expect(chip("Caches")).toHaveText("Caches6 GiB");
  await expect(chip("Downloaded packages")).toHaveText("Downloaded packages8 GiB");
  await expect(chip("Trash")).toHaveText("Trash");
  await expect(chip("Snapshots of the disk")).toHaveAttribute("title", /^\*\*\/\.snapshots\n\*\*\/\.zfs\n/);
  // Each click only sums again: nothing more is asked.
  await chip("Caches").click();
  await expect(box.locator(".total")).toHaveText("A backup would take95 files, 24 GiB");
  await chip("Downloaded packages").click();
  await expect(box.locator(".total")).toHaveText("A backup would take75 files, 18 GiB");
  await chip("Caches").click();
  await expect(box.locator(".total")).toHaveText("A backup would take85 files, 22 GiB");
  await expect.poll(async () => (await outline(page)).What).toBe("/srv/a, /srv/b and 1 more | 85 files, 22 GiB · 6 exclusions");
  await page.waitForTimeout(1500);
  expect(asked).toHaveLength(1);
  expect(asked[0]).toMatchObject({ paths: ["/srv/a", "/srv/b", "/srv/gone"], excludes: [] });
  expect(Object.keys(asked[0].apart)).toEqual(["caches", "packages", "trash", "temporary", "desktop", "snapshots"]);
  expect(await overflows(page)).toEqual([]);
  // A pattern of one's own changes the question; one that takes others back wants all of them.
  await page.locator("summary", { hasText: "Filters" }).click();
  const patterns = page.getByLabel("Leave out, by pattern", { exact: true });
  await patterns.fill(`${await patterns.inputValue()}\n*.iso`);
  await expect.poll(() => asked.length).toBe(2);
  expect(asked[1]).toMatchObject({ excludes: ["*.iso"] });
  await patterns.fill(`${await patterns.inputValue()}\n!keep.iso`);
  await expect.poll(() => asked.length).toBe(3);
  expect(asked[2].excludes).toHaveLength(8);
  expect(asked[2].apart).toBeUndefined();
  // What is wrong with a folder is said under the folders, and which one it is.
  answer = { status: 400, json: { error: "invalid_config", problems: [{ field: "paths", code: "path_outside_roots", params: { path: "/opt/x" } }] } };
  await folders.fill("/srv/a\n/opt/x");
  await expect(page.locator('[data-field="paths"] .field-error')).toHaveText("Outside the allowed folders. (/opt/x) (QR-5049)");
  await expect(box).toBeHidden();
});

test("a pattern that cannot be read is told by its field, as the files are counted and as the plan is saved", async ({ page }) => {
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  await page.getByLabel("What to back up").fill(path.join(root, "data", "docs"));
  await page.locator("summary", { hasText: "Filters" }).click();
  const patterns = page.getByLabel("Leave out, by pattern", { exact: true });
  const said = page.locator('[data-field="excludes"] .field-error');
  const words = /^"photos\[2024" cannot be used\. A \[ needs its \], .* write \\\[ or \\\\\. /;
  await patterns.fill("*.iso\nphotos[2024");
  await expect(said).toHaveText(words);
  // Said again, and not saved, with another part open.
  await page.getByRole("button", { name: "Next: Where" }).click();
  await expect(page.getByLabel("Folder in the storage")).toHaveValue("Docs");
  await openList(view);
  const refused = page.waitForResponse((response) => response.url().endsWith("/api/v1/plans") && response.request().method() === "POST");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  expect((await refused).status()).toBe(400);
  await expect(patterns).toBeVisible();
  await expect(said).toHaveText(words);
  expect(await overflows(page)).toEqual([]);
  await patterns.fill("*.iso\nphotos\\[2024");
  await expect(said).toBeEmpty();
});

test("a folder that is a link is told while one chooses, and what it leads to can take its place", async ({ page }) => {
  const asked = [];
  const folder = (at, files) => ({ path: at, files, dirs: 0, others: files ? 0 : 1, bytes: files * 1024 });
  await page.route("**/api/v1/plans/dry-run", (route) => {
    const { paths } = route.request().postDataJSON();
    asked.push(paths);
    const links = paths.filter((at) => at.startsWith("/srv/films")).map(() => ({ path: "/srv/films", to: "/srv/disk/films" }));
    const folders = paths.map((at) => folder(at, at.startsWith("/srv/films") ? 0 : 6));
    return route.fulfill({ json: { files: 6, dirs: 0, others: 0, bytes: 6 * 1024, folders, missing: [], links, errors: 0, unreadable: [], truncated: false } });
  });
  await page.route("**/api/v1/browse?*", (route) => route.fulfill({ json: { path: "/srv", folders: ["docs"], files: [{ name: "films", size: 15, to: "/srv/disk/films" }, { name: "note.txt", size: 2048 }], truncated: false } }));
  await logIn(page);
  await page.goto("/#/plans/new");
  const folders = page.getByRole("textbox", { name: "What to back up" });
  // In the tree it is no file of a few bytes.
  await page.getByRole("button", { name: "Choose in the folders" }).click();
  const tree = page.getByRole("dialog").getByRole("tree");
  await expect(tree.getByText("link to /srv/disk/films")).toBeVisible();
  await expect(tree.getByText("films", { exact: true })).toBeVisible();
  await expect(tree.getByText("2 KiB").first()).toBeVisible();
  expect(await overflows(page)).toEqual([]);
  await page.getByRole("dialog").getByRole("button", { name: "Done" }).click();
  await folders.fill("/srv/docs\n/srv/films/");
  const told = page.locator(".folder-count .banner");
  await expect(told).toContainText("/srv/films is a link: a backup has the link alone, and nothing of what it leads to, /srv/disk/films.");
  expect(await overflows(page)).toEqual([]);
  await told.getByRole("button", { name: "Back up that folder" }).click();
  await expect(folders).toHaveValue("/srv/docs\n/srv/disk/films");
  await expect(told).toHaveCount(0);
  await expect(page.locator(".folder-count .total")).toContainText("12 files");
  expect(asked).toEqual([["/srv/docs", "/srv/films/"], ["/srv/docs", "/srv/disk/films"]]);
});

test("a count that is no longer waited for is given up, and one can be stopped", async ({ page }) => {
  // The server never answers: what is given up shows as a request that failed.
  const given = [];
  let asked = 0;
  page.on("requestfailed", (request) => request.url().endsWith("/dry-run") && given.push(request.postDataJSON().paths));
  await page.route("**/api/v1/plans/dry-run", () => {
    asked += 1;
  });
  await logIn(page);
  await page.goto("/#/plans/new");
  const folders = page.getByLabel("What to back up");
  const box = page.locator(".folder-count");
  await folders.fill("/srv/a");
  await expect.poll(() => asked).toBe(1);
  await folders.fill("/srv/b");
  await expect.poll(() => given).toEqual([["/srv/a"]]);
  await expect.poll(() => asked).toBe(2);
  // Stopped by hand: it waits to be asked for.
  await box.getByRole("button", { name: "Stop" }).click();
  await expect.poll(() => given).toEqual([["/srv/a"], ["/srv/b"]]);
  const again = box.getByRole("button", { name: "Count what a backup would take" });
  await folders.fill("/srv/c");
  await page.waitForTimeout(1800);
  expect(asked).toBe(2);
  await again.click();
  await expect.poll(() => asked).toBe(3);
  // Another page: nobody waits for it.
  await leaveHalfWritten(page, "/#/plans");
  await expect.poll(() => given).toEqual([["/srv/a"], ["/srv/b"], ["/srv/c"]]);
  // Opening a plan to change it counts nothing by itself.
  await openPlan(page);
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  await openPart(page.locator("#panel"), "What");
  await expect(page.locator("#panel").getByRole("button", { name: "Count what a backup would take" })).toBeVisible();
  await page.waitForTimeout(1800);
  expect(asked).toBe(3);
});

test("a plan is duplicated with its choices, and without what is its own", async ({ page }) => {
  // A plan with something in every field, paused, inside a folder of its storage and of its copy.
  let original = null;
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
    config.hooks = ["dump.sh"];
    config.roots.backup.push("/home");
    config.storages.push({ ...config.storages[0], id: "nasnasna", name: "NAS" });
    config.plans.push({ ...config.plans[0], id: "otherpla", name: "documents 2", path: "other" });
    original = Object.assign(config.plans[0], {
      path: "family/Documents", own_key: true, compression: "max", pack_size: 64, excludes: ["*.iso"], iexcludes: ["*.bak"], exclude_caches: false, one_file_system: true, exclude_larger_than: "2G", tags: ["family"],
      schedule: "15 4 * * 1", run_missed: false, resume: false, low_priority: true, log_requests: true, start_delay: 15, rpo_hours: 48, retention: { ...config.plans[0].retention, keep_daily: 9, keep_yearly: 4 },
      prune_schedule: "", prune_budget: 7, check_schedule: "0 6 2 * *", check_subset: "10%", verify_schedule: "", hooks: { before: "dump.sh", after: "", failure: "dump.sh", restore_before: "", restore_after: "" },
      retries: 5, retry_delay: 30, enabled: false, healthcheck_set: true, problems: [{ field: "paths", code: "required" }],
      replicas: [{ id: "copyone1", storage: "nasnasna", path: "copies/of/Documents", own_key: true }, { id: "copytwo2", storage: "nasnasna", path: "elsewhere", own_key: false }],
    });
    original = JSON.parse(JSON.stringify(original));
  });
  const sent = [];
  await page.route("**/api/v1/plans", (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    sent.push(route.request().postDataJSON());
    return route.fulfill({ status: 400, json: { error: "invalid_config", problems: [] } });
  });
  await page.route("**/api/v1/plans/dry-run", (route) => route.fulfill({ status: 409, json: { error: "dry_run_unavailable" } }));
  await logIn(page);
  await openPlan(page);
  await page.getByRole("button", { name: "More", exact: true }).first().click();
  await page.getByRole("menuitem", { name: "Duplicate", exact: true }).click();
  const view = page.locator("#view");
  await expect(page.getByRole("heading", { name: "New plan", level: 1 })).toBeVisible();
  await expect(view.locator(".plan-editor > .banner")).toHaveText("A new plan with the choices of Documents: change what differs, then save it. The snapshots of Documents stay with it, and this one starts from its first backup. It gets a key of its own, a new one. It has no address for outside monitoring: two plans would answer for one check.");
  // The first number that is free, whatever the case; the folders beside the plan's own.
  const name = page.locator('[data-field="name"] input');
  await expect(name).toHaveValue("Documents 3");
  await expect.poll(async () => (await outline(page)).Where).toBe("Local folder / family/Documents-3 | Copied to NAS, NAS");
  // It is no plan that starts from nothing: no template takes its schedule away.
  await expect(view.getByRole("group", { name: "Start from" })).toHaveCount(0);
  expect(await overflows(page)).toEqual([]);
  // The folders follow the name until they are written.
  await openList(view);
  await name.fill("Papers");
  await openPart(view, "Where");
  const folders = view.getByLabel("Folder in the storage");
  await expect(folders.nth(0)).toHaveValue("family/Papers");
  await expect(folders.nth(1)).toHaveValue("copies/of/Papers");
  await expect(folders.nth(2)).toHaveValue("Papers");
  await folders.nth(1).fill("copies/mine");
  await openList(view);
  await name.fill("Old papers");
  await openPart(view, "Where");
  await expect(folders.nth(0)).toHaveValue("family/Old-papers");
  await expect(folders.nth(1)).toHaveValue("copies/mine");
  await openList(view);
  await view.getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() => sent.length).toBe(1);
  const [plan] = sent;
  expect(plan.password).toMatch(/^[A-Za-z0-9]{32}$/);
  expect(plan.replicas).toEqual([{ storage: "nasnasna", path: "copies/mine", own_key: true, password: expect.stringMatching(/^[A-Za-z0-9]{32}$/) }, { storage: "nasnasna", path: "Old-papers", own_key: false }]);
  expect(plan.replicas[0].password).not.toBe(plan.password);
  expect(plan).toMatchObject({ name: "Old papers", path: "family/Old-papers", enabled: true });
  // Every other field as the plan has it, and none that only the page knows of.
  const own = ["id", "rev", "problems", "healthcheck_set", "db_password_set", "repositories", "name", "path", "password", "replicas", "enabled"];
  const rest = (document) => Object.fromEntries(Object.entries(document).filter(([field]) => !own.includes(field)));
  expect(rest(plan)).toEqual(rest(original));
  const fields = await page.evaluate(() => Object.keys(newPlanDocument()));
  expect(Object.keys(plan).filter((field) => !fields.includes(field))).toEqual(["password"]);

  // Asked for once: a new plan starts from nothing again. From the list of the plans too.
  await leaveHalfWritten(page, "/#/plans");
  await page.goto("/#/plans/new");
  await expect(name).toHaveValue("");
  await expect(view.locator(".plan-editor > .banner")).toHaveCount(0);
  await expect(view.getByRole("group", { name: "Start from" })).toBeVisible();
  await page.goto("/#/plans");
  const row = view.locator(".plan-row", { hasText: "documents 2" });
  await row.getByRole("button", { name: "More", exact: true }).click();
  await page.getByRole("menuitem", { name: "Duplicate", exact: true }).click();
  await expect(name).toHaveValue("documents 3");
});

test("changes given up are not asked about again while the next page is still to come", async ({ page }) => {
  // What shares a disk with the files is told once the plan was given up, and the next page is
  // drawn when the test says so: on a machine with much to do both take their time.
  let tell = () => {};
  const told = new Promise((resolve) => (tell = () => resolve(null)));
  let asked = 0;
  await page.route("**/api/v1/plans/same-disk", async (route) => {
    asked += 1;
    await told;
    return route.fulfill({ json: { offsite: false, storages: {} } });
  });
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  await openPart(view, "What");
  await view.getByLabel("What to back up").fill("/home");
  await expect.poll(() => asked).toBeGreaterThan(0);
  const pages = await holdPages(page);
  await leaveHalfWritten(page, "/#/plans");
  await expect.poll(pages.count).toBe(1);
  const answer = page.waitForResponse("**/api/v1/plans/same-disk");
  tell();
  await answer;
  // The editor that was given up hears the answer, in the frame after it.
  await page.evaluate(() => new Promise((heard) => setTimeout(() => requestAnimationFrame(() => requestAnimationFrame(heard)), 50)));
  await expect(view.locator(".plan-editor")).toHaveCount(1);
  await page.goto("/#/plans/new");
  await expect.poll(pages.count).toBe(2);
  await pages.release();
  await expect(view.getByLabel("What to back up")).toHaveValue("");
  await expect(page.locator("#dialog")).toBeHidden();
  // What is written in this one is asked about as ever.
  await openPart(view, "What");
  await view.getByLabel("What to back up").fill("/home");
  await leaveHalfWritten(page, "/#/plans");
});

test("the last page one chose opens, however soon after another, with changes to give up", async ({ page }) => {
  await logIn(page);
  const written = async () => {
    await page.goto("/#/plans/new");
    await openPart(page.locator("#view"), "What");
    await page.getByLabel("What to back up").fill("/home");
  };
  /** Give up the changes as long as it is asked, and see which page opens. */
  const opens = async (name, address) => {
    await expect(async () => {
      await page.evaluate(() => /** @type {any} */ (document.querySelector("#dialog[open] .danger"))?.click());
      await expect(page.getByRole("heading", { name, level: 1 })).toBeVisible({ timeout: 300 });
    }).toPass();
    await expect(page.locator("#dialog")).toBeHidden();
    await expect(page).toHaveURL(new RegExp(`#/${address}$`));
  };
  // Two in the same moment.
  await written();
  await page.evaluate(() => ["#/activity", "#/storages"].forEach((to) => (location.hash = to)));
  await opens("Storages", "storages");
  // One in the moment the changes to go to another are given up.
  await written();
  await page.evaluate(() => (location.hash = "#/activity"));
  await expect(page.getByRole("dialog", { name: "Discard the changes?" })).toBeVisible();
  await page.evaluate(() => {
    /** @type {any} */ (document.querySelector("#dialog .danger")).click();
    location.hash = "#/report";
  });
  await opens("Report", "report");
  // So it is where a part of the page has an address of its own: a section of the settings, asked
  // for before the changes in another are given up, and written over the page's after.
  for (const first of ["the page", "the answer"]) {
    await page.goto("/#/settings/notifications");
    await page.locator('[data-field="notify_url"] input').fill("https://ntfy.sh/made-up");
    await page.evaluate((order) => {
      const press = (one) => /** @type {any} */ (document.querySelector(one)).click();
      press('.settings-item[data-key="general"]');
      if (order === "the answer") press("#dialog .danger");
      location.hash = "#/storages";
      if (order === "the page") press("#dialog .danger");
    }, first);
    await opens("Storages", "storages");
  }
  // Kept, one stays where one was, whichever was asked for last.
  await written();
  await page.evaluate(() => ["#/activity", "#/storages"].forEach((to) => (location.hash = to)));
  await page.getByRole("dialog", { name: "Discard the changes?" }).getByRole("button", { name: "Cancel" }).click();
  await expect(page.locator("#dialog")).toBeHidden();
  await expect(page).toHaveURL(/#\/plans\/new$/);
  await expect(page.getByLabel("What to back up")).toHaveValue("/home");
});

test("the browser's Back closes a dialog: it does not stay over another page", async ({ page }) => {
  await logIn(page);
  await page.goto("/#/activity");
  await expect(page.getByRole("heading", { name: "Activity", level: 1 })).toBeVisible();
  await page.goto("/#/storages");
  await page.locator("article.storage").first().getByRole("button", { name: "Delete" }).click();
  await expect(page.locator("#dialog")).toBeVisible();
  await page.goBack();
  await expect(page.getByRole("heading", { name: "Activity", level: 1 })).toBeVisible();
  await expect(page.locator("#dialog")).toBeHidden();
});

test("the folder of a copy follows the name of a new plan, as that of the plan does", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => {
    config.storages.push({ ...config.storages[0], id: "nasnasna", name: "NAS" });
  });
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  await page.getByLabel("What to back up").fill("/srv/photos");
  await openPart(view, "Where");
  await view.getByRole("button", { name: "Add a copy" }).click();
  const folders = view.getByLabel("Folder in the storage");
  await expect(folders.nth(1)).toHaveValue("Photos");
  await openList(view);
  await page.locator('[data-field="name"] input').fill("Family photos");
  await openPart(view, "Where");
  await expect(folders.nth(0)).toHaveValue("Family-photos");
  await expect(folders.nth(1)).toHaveValue("Family-photos");
});

test("a plan just saved is left without a question, whatever comes in meanwhile", async ({ page }) => {
  // The server answers in the core's place, that the plan of the test was saved.
  let count = () => {};
  const counted = new Promise((resolve) => (count = resolve));
  let asked = 0;
  let saved = false;
  await page.route("**/api/v1/config", async (route) => {
    // The new configuration comes after the count of the folders.
    if (saved) {
      count();
      await new Promise((resolve) => setTimeout(resolve, 500));
    }
    return route.continue();
  });
  await page.route("**/api/v1/plans/dry-run", async (route) => {
    asked += 1;
    await counted;
    return route.fulfill({ json: { files: 1, dirs: 1, others: 0, bytes: 1, missing: [], errors: 0, unreadable: [], truncated: false, folders: [{ path: "/srv/photos", files: 1, bytes: 1, apart: [] }] } });
  });
  await logIn(page);
  const plan = await page.evaluate(() => STATE.config.plans[0]);
  await page.route("**/api/v1/plans", (route) => {
    saved = true;
    return route.fulfill({ status: 201, json: { plan, tested: {} } });
  });
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  await page.getByLabel("What to back up").fill("/srv/photos");
  await expect.poll(() => asked).toBe(1);
  await openList(view);
  await view.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.getByRole("heading", { name: "Documents", level: 1 })).toBeVisible();
  await expect(page).toHaveURL(new RegExp(`#/plans/${plan.id}$`));
  await expect(page.getByRole("dialog", { name: "Discard the changes?" })).toHaveCount(0);
});

test("a new plan asked for on a storage goes to that storage", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => {
    config.storages.push({ ...config.storages[0], id: "secondst", name: "The second one" });
  });
  await logIn(page);
  await page.goto("/#/storages");
  await page.evaluate(() => openPanel("New storage", savedStep({ storage: STATE.config.storages[1], tested: { state: "ok" } })));
  await page.locator("#panel").getByRole("button", { name: "New plan on it" }).click();
  await expect.poll(async () => (await outline(page)).Where).toContain("The second one / ");
  // Once: the next one starts from the first storage, as ever.
  await page.goto("/#/plans");
  await page.goto("/#/plans/new");
  await expect.poll(async () => (await outline(page)).Where).toContain("Local folder / ");
});

/** Storages where the first folder of a path is a bucket or a share, besides the disk of the test, and what
 * each has at its top (null: it does not show it). The tops asked for are kept in the list returned. */
async function storagesWithTops(page, tops, more = () => {}) {
  const asked = [];
  await answerWith(page, "/api/v1/config", (config) => {
    config.roots.backup = ["/srv"];
    const [one] = config.storages;
    for (const [name, [what]] of Object.entries(tops)) config.storages.push({ ...one, id: name.toLowerCase().padEnd(8, "0"), name, kind: "rclone", rclone_type: what === "share" ? "smb" : "s3", location: "", first_folder: what, tested: { state: "ok", at: 1, code: "" } });
    more(config);
  });
  for (const [name, [, there]] of Object.entries(tops)) {
    await page.route(`**/api/v1/storages/${name.toLowerCase().padEnd(8, "0")}/folders?path=`, (route) => {
      asked.push(name);
      return there ? route.fulfill({ json: { path: "", folders: there, truncated: false, repo: false } }) : route.fulfill({ status: 400, json: { error: "storage_not_shown", problems: [] } });
    });
  }
  return asked;
}

test("the folder of a new plan is proposed in a bucket or a share, where the first one has to be that", async ({ page }) => {
  const asked = await storagesWithTops(page, { Nas: ["share", ["backup"]], Cloud: ["bucket", ["photos", "work"]], Closed: ["bucket", null] });
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  const path = view.getByLabel("Folder in the storage").first();
  const note = view.locator(".first-folder").first();
  const where = () => outline(page).then((now) => now.Where);
  await page.getByLabel("What to back up").fill("/srv/docs");
  await openPart(view, "Where");
  // Any folder will do on a disk; on a NAS it goes in the only share there is.
  await expect(path).toHaveValue("Docs");
  await expect(note).toBeHidden();
  expect(asked).toEqual([]);
  await chooseStorage(view, "Nas");
  await expect(path).toHaveValue("backup/Docs");
  await expect(note).toBeHidden();
  // Of two buckets a person chooses; the folder still follows the name, and the storage it is on. Before
  // there is a name, and so a folder, the list of the parts says nothing of it.
  await chooseStorage(view, "Cloud");
  await expect(path).toHaveValue("Docs");
  await expect(note).toHaveText("On this storage the first folder is the bucket: put the plan's in one, as in my-bucket/documents.photoswork");
  await expect.poll(where).toBe("Cloud / Docs | The folder has to be in a bucket | No copy elsewhere");
  expect(await overflows(page)).toEqual([]);
  await note.getByRole("button", { name: "work" }).click();
  await expect(path).toHaveValue("work/Docs");
  await expect(note).toBeHidden();
  await expect.poll(where).toBe("Cloud / work/Docs | No copy elsewhere");
  await openList(view);
  await page.locator('[data-field="name"] input').fill("Letters");
  await openPart(view, "Where");
  await expect(path).toHaveValue("work/Letters");
  // A copy has the folder of the plan, in a bucket or a share of its own.
  await view.getByRole("button", { name: "Add a copy" }).click();
  const copy = view.locator(".replica");
  await expect(copy.getByLabel("Folder in the storage")).toHaveValue("Letters");
  await copy.getByLabel("Storage", { exact: true }).selectOption({ label: "Nas ✓" });
  await expect(copy.getByLabel("Folder in the storage")).toHaveValue("backup/Letters");
  await copy.getByLabel("Storage", { exact: true }).selectOption({ label: "Closed ✓" });
  await expect(copy.getByLabel("Folder in the storage")).toHaveValue("Letters");
  await expect.poll(where).toBe("Cloud / work/Letters | The folder has to be in a bucket | Copied to Closed");
  await copy.getByLabel("Folder in the storage").fill("mine/letters");
  await expect.poll(where).toBe("Cloud / work/Letters | Copied to Closed");
  await copy.getByRole("button", { name: "Remove" }).click();
  // Somebody writes the folder: in a bucket that is not there it is said, and what was written goes in the one chosen.
  await path.fill("home/letters/old");
  await expect(note).toHaveText("This storage has no bucket named home. Create it there, or put the plan's folder in one that it has.photoswork");
  await note.getByRole("button", { name: "photos" }).click();
  await expect(path).toHaveValue("photos/letters/old");
  await expect(note).toBeHidden();
  // One that does not show its top: what to write is said, and is taken for good.
  await chooseStorage(view, "Closed");
  await expect(note).toBeHidden();
  await path.fill("letters");
  await expect(note).toHaveText("On this storage the first folder is the bucket: put the plan's in one, as in my-bucket/documents.");
  await path.fill("mine/letters");
  await expect(note).toBeHidden();
  // Each storage was asked once.
  expect(asked).toEqual(["Nas", "Cloud", "Closed"]);
  await leaveHalfWritten(page, "/#/plans");
});

test("a new plan goes in the bucket that the plans of the storage use, and a duplicate beside its own", async ({ page }) => {
  await storagesWithTops(page, { Cloud: ["bucket", ["photos", "work"]], Nas: ["share", ["backup", "media"]] }, (config) => {
    Object.assign(config.plans.find((plan) => plan.name === "Documents"), { storage: "cloud000", path: "work/home/Documents" });
  });
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  const path = view.getByLabel("Folder in the storage").first();
  await page.getByLabel("What to back up").fill("/srv/docs");
  await openPart(view, "Where");
  await chooseStorage(view, "Cloud");
  await expect(path).toHaveValue("work/Docs");
  await leaveHalfWritten(page, "/#/plans");
  await page.getByText("Documents", { exact: true }).first().click();
  await page.getByRole("button", { name: "More" }).first().click();
  await page.getByRole("menuitem", { name: "Duplicate", exact: true }).click();
  await openPart(view, "Where");
  await expect(path).toHaveValue("work/home/Documents-2");
  // On another storage it is not the folder of the first plan that it goes in.
  await chooseStorage(view, "Nas");
  await expect(path).toHaveValue("Documents-2");
  await expect(view.locator(".first-folder").first()).toContainText("one of the shares of the server");
  await chooseStorage(view, "Cloud");
  await expect(path).toHaveValue("work/home/Documents-2");
});

test("what a server said stands beside the words of a test that failed", async ({ page }) => {
  const why = "mkdir \"/documents\" failed: permission denied";
  let tested = { state: "failed", at: 1, code: "repo_init_failed", params: { text: why } };
  await answerWith(page, "/api/v1/config", (config) => {
    config.storages[0].tested = { state: "failed", at: 1, code: "rclone_failed", params: { text: "no such thing" } };
    const plan = config.plans.find((one) => one.name === "Documents");
    config.repos.find((repo) => repo.id === plan.id).tested = tested;
  });
  await page.route("**/api/v1/storages/*/test", (route) => route.fulfill({ json: { state: "failed", at: 1, code: "rclone_failed", params: { text: "still no such thing" } } }));
  await logIn(page);
  await page.goto("/#/storages");
  await expect(page.locator(".tested-chip .dot").first()).toHaveAttribute("aria-label", /Rclone failed\. \(no such thing\) \(QR-3044\)$/);
  await page.getByRole("button", { name: "Test", exact: true }).first().click();
  await expect(page.locator("#toasts").getByText("Cannot connect: Rclone failed. (still no such thing)")).toBeVisible();
  // A key made for one bucket is no failure.
  await page.unroute("**/api/v1/storages/*/test");
  await page.route("**/api/v1/storages/*/test", (route) => route.fulfill({ json: { state: "failed", at: 1, code: "storage_not_shown" } }));
  await page.getByRole("button", { name: "Test", exact: true }).first().click();
  await expect(page.locator("#toasts .warning, #toasts .toast.warning").filter({ hasText: /^The storage does not show this login what is at its top/ })).toBeVisible();
  // On the page of a plan whose repository could not be made.
  await openPlan(page);
  const notice = page.locator("#banners .banner").filter({ hasText: "the repository could not be created at" });
  await expect(notice).toContainText(`(${why})`);
  await expect(notice.getByRole("button", { name: "Edit the plan" })).toHaveCount(0);
  // In no share of the server: it says so, and leads to where the folder is written.
  tested = { state: "failed", at: 1, code: "share_missing", params: { name: "documents" } };
  await page.reload();
  await expect(notice).toContainText("The server has no share named documents. On this storage the first folder is one of the shares of the server");
  await expect(notice.getByRole("button", { name: "Create the repository" })).toBeVisible();
  expect(await overflows(page)).toEqual([]);
  await notice.getByRole("button", { name: "Edit the plan" }).click();
  await expect(page.locator("#panel").getByRole("heading", { name: "Where", level: 2, exact: true })).toBeVisible();
});

/** Three storages to choose from, as the server would tell them: the disk of the test, a NAS, a
 * small disk that is plugged in when needed, and those that more(config) adds; and what each
 * shares with the files, as told(body) says by the name of the storage. What is asked is kept in
 * the list returned. */
async function threeStorages(page, told, more = () => {}) {
  const GIB = 1024 ** 3;
  const asked = [];
  let ids = {};
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
    config.roots.backup = ["/srv"];
    const [one] = config.storages;
    config.storages = [
      { ...one, name: "Backup disk", offsite: false },
      { ...one, id: "nasnasna", name: "NAS", kind: "rest", location: "https://nas.example.com/", offsite: true, append_only: true, tested: { state: "failed", at: 1, code: "storage_auth" } },
      { ...one, id: "usbusbus", name: "Disk in the drawer", disk_uuid: "1234-ABCD", offsite: false },
    ];
    more(config);
    ids = Object.fromEntries(config.storages.map((storage) => [storage.name, storage.id]));
  });
  await answerWith(page, "/api/v1/status", (status) => {
    status.disks = { usbusbus: { present: false, since: 1, running: [], fstab: true } };
  });
  await answerWith(page, "/api/v1/dashboard*", (board) => {
    const [own] = Object.keys(board.sizes);
    board.space = { usbusbus: { total: 100 * GIB, free: 5 * GIB, at: 1 }, [own]: { total: 100 * GIB, free: 60 * GIB, at: 1 } };
  });
  await page.route("**/api/v1/plans/dry-run", (route) => route.fulfill({ json: { files: 10, dirs: 1, others: 0, bytes: 20 * GIB, missing: [], errors: 0, unreadable: [], truncated: false, folders: [{ path: "/srv/docs", files: 10, bytes: 20 * GIB, apart: [] }] } }));
  await page.route("**/api/v1/plans/same-disk", async (route) => {
    const body = route.request().postDataJSON();
    asked.push(body);
    const answer = await told(body);
    if (!answer) return route.fulfill({ status: 500, json: { error: "internal_error" } });
    const storages = Object.fromEntries(Object.entries(ids).map(([name, id]) => {
      const [same = "unknown", folders = [], unknown = []] = answer[name] || [];
      return [id, { same, folders, unknown }];
    }));
    return route.fulfill({ json: { offsite: Boolean(answer.offsite), storages } });
  });
  return asked;
}

test("a storage is chosen by what is told of it, and a backup that would be lost with its files is said", async ({ page }) => {
  const asked = await threeStorages(page, () => ({ "Backup disk": ["disk", ["/srv/docs"]], NAS: ["none"], "Disk in the drawer": ["unknown"] }));
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  const lost = view.getByText("The files and the backup are on the same disk: if it breaks, both are lost.");
  const marks = view.locator(".rule-mark");
  await page.getByLabel("What to back up").fill("/srv/docs");
  await expect.poll(async () => (await outline(page)).Where).toBe("Backup disk / Docs | Same disk as the files | No copy elsewhere");
  await openPart(view, "Where");
  const row = (name) => view.locator(".storage-option", { has: page.getByRole("radio", { name, exact: true }) });
  await expect(view.getByRole("radiogroup", { name: "Storage" }).getByRole("radio")).toHaveCount(3);
  await expect(row("Backup disk")).toHaveText("Backup diskWorksLocal folder · on this machineSame disk as the files60 GiB free of 100 GiB");
  await expect(row("NAS")).toHaveText("NASFailsREST server · off this machineAppend-only");
  await expect(row("Disk in the drawer")).toHaveText("Disk in the drawerWorksUSB disk · on this machineNot plugged in5 GiB free of 100 GiB");
  await expect(row("Backup disk").getByRole("radio")).toBeChecked();
  // Read aloud: why it fails too.
  await expect(row("NAS").getByRole("radio")).toHaveAccessibleDescription(/^Connection failed .* Fails REST server · off this machine Append-only$/);
  await expect(lost).toBeVisible();
  await expect(marks).toHaveText(["Missing:2 of 3 copies", "Missing:2 different disks", "Missing:1 off this machine"]);
  expect(await overflows(page)).toEqual([]);

  // A copy elsewhere: the backup outlives the disk, and the rule is kept. What the storage
  // shares with the files stays said beside it, and where the copy is chosen too.
  await view.getByRole("button", { name: "Add a copy" }).click();
  await expect(lost).toBeHidden();
  await expect(marks).toHaveText(["Done:3 copies", "Done:2 different disks", "Done:1 off this machine"]);
  await expect(row("Backup disk")).toContainText("Same disk as the files");
  await expect.poll(async () => (await outline(page)).Where).toBe("Backup disk / Docs | Copied to NAS");
  const copy = view.locator(".replica").getByLabel("Storage", { exact: true });
  await expect(copy.locator("option:checked")).toContainText("NAS");
  await copy.selectOption({ index: 0 });
  await expect(lost).toBeVisible();
  await expect(view.locator(".replica ~ .warning:not([hidden])")).toHaveText("Same disk as the files.");
  await expect(marks).toHaveText(["Missing:2 of 3 copies", "Missing:2 different disks", "Missing:1 off this machine"]);
  await view.locator(".replica").getByRole("button", { name: "Remove" }).click();

  // The one elsewhere, then one whose disk nobody knows, and too small: said, and never refused.
  await chooseStorage(view, "NAS");
  await expect(lost).toBeHidden();
  await expect(marks).toHaveText(["Missing:2 of 3 copies", "Done:2 different disks", "Done:1 off this machine"]);
  await chooseStorage(view, "Disk in the drawer");
  await expect(marks).toHaveText(["Missing:2 of 3 copies", "Not known:2 different disks", "Missing:1 off this machine"]);
  await expect(view.getByText("The files are 20 GiB and Disk in the drawer has 5 GiB free: they may not fit, even compressed.")).toBeVisible();
  await expect.poll(async () => (await outline(page)).Where).toBe("Disk in the drawer / Docs | It may not fit | No copy elsewhere");
  expect(await overflows(page)).toEqual([]);
  // The folders were asked about once: choosing asks nothing.
  expect(asked).toEqual([{ paths: ["/srv/docs"] }]);
});

test("what a storage shares with the files follows the folders, and nothing is said when nobody can tell", async ({ page }) => {
  let hold = null;
  let failures = 1;
  const asked = await threeStorages(page, async (body) => {
    if (body.source) return { offsite: true, Cloud: ["storage"], NAS: ["none"], "Backup disk": ["none"] };
    if (body.paths.includes("/srv/slow")) await hold;
    if (body.paths.includes("/srv/broken") && failures > 0) {
      failures -= 1;
      return null;
    }
    const gone = body.paths.filter((path) => path === "/srv/gone");
    const none = gone.length ? "unknown" : "none";
    return { "Backup disk": body.paths.includes("/srv/docs") ? ["disks", ["/srv/docs"], gone] : [none, [], gone], NAS: body.paths.includes("/srv/nas") ? ["server", ["/srv/nas"], gone] : [none, [], gone] };
  }, (config) => {
    config.storages.push({ ...config.storages[0], id: "cloudsto", name: "Cloud", kind: "rclone", rclone_type: "drive", offsite: true });
  });
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  const folders = page.getByLabel("What to back up");
  const where = () => outline(page).then((now) => now.Where);
  // Two folders, one of them there: which one is said.
  await folders.fill("/srv/docs\n/srv/nas");
  await expect.poll(where).toBe("Backup disk / Docs-and-nas | Same disks as some of the files | No copy elsewhere");
  await openPart(view, "Where");
  await expect(view.getByText("/srv/docs and the backup are on the same disks: if they are lost, so is the backup.")).toBeVisible();
  // Each of the two storages has something in common with a folder: neither folder with both.
  await view.getByRole("button", { name: "Add a copy" }).click();
  await expect(view.locator(".banner.warning")).toBeHidden();
  await expect(view.locator(".replica ~ .warning:not([hidden])")).toHaveText("Same server as some of the files.");
  await expect.poll(where).toBe("Backup disk / Docs-and-nas | Copied to NAS");
  await expect(view.locator(".rule-mark")).toHaveText(["Done:3 copies", "Done:2 different disks", "Done:1 off this machine"]);
  await view.locator(".replica").getByRole("button", { name: "Remove" }).click();
  // One of which nobody can tell: it says nothing of the other, that has its backup elsewhere.
  await openPart(view, "What");
  await folders.fill("/srv/docs\n/srv/gone");
  await openPart(view, "Where");
  await view.getByRole("radio", { name: "NAS", exact: true }).check();
  await expect(view.locator(".rule-mark").nth(1)).toHaveText("Not known:2 different disks");
  await expect(view.locator(".banner.warning")).toBeHidden();
  await view.getByRole("radio", { name: "Backup disk", exact: true }).check();
  await expect(view.locator(".rule-mark").nth(1)).toHaveText("Missing:2 different disks");
  await expect(view.getByText("/srv/docs and the backup are on the same disks")).toBeVisible();
  asked.length = 0;
  // An answer that comes late, for folders that are others by then, is not taken.
  await openPart(view, "What");
  let release = () => {};
  hold = new Promise((resolve) => (release = resolve));
  await folders.fill("/srv/docs\n/srv/slow");
  await expect.poll(() => asked.length).toBe(1);
  await folders.fill("/srv/photos");
  await expect.poll(() => asked.length).toBe(2);
  await expect.poll(where).toBe("Backup disk / Photos | No copy elsewhere");
  release();
  await page.waitForTimeout(400);
  expect(await where()).toBe("Backup disk / Photos | No copy elsewhere");
  // Written without a pause, it is asked once, and not at each letter (a busy machine may make a pause of its
  // own between two). An answer that fails is asked again at the next change, whatever that is, and once
  // it came no more.
  await folders.fill("");
  await folders.pressSequentially("/srv/broken", { delay: 20 });
  await expect.poll(() => asked.at(-1)).toEqual({ paths: ["/srv/broken"] });
  const before = asked.length;
  expect(before).toBeLessThan(2 + "/srv/broken".length / 2);
  await openPart(view, "Where");
  await expect.poll(() => asked.length).toBe(before + 1);
  await expect(view.locator(".rule-mark")).toHaveText(["Missing:2 of 3 copies", "Done:2 different disks", "Missing:1 off this machine"]);
  await page.waitForTimeout(700);
  expect(asked).toHaveLength(before + 1);
  // A database of this machine is apart from what is off it, whichever disks it is on.
  await openPart(view, "What");
  await view.getByRole("radio", { name: "A database", exact: true }).click();
  await openPart(view, "Where");
  await view.getByRole("radio", { name: "NAS", exact: true }).check();
  await expect(view.locator(".rule-mark")).toHaveText(["Missing:2 of 3 copies", "Done:2 different disks", "Done:1 off this machine"]);
  // The files of a storage: their copy on this machine is away from them.
  await openPart(view, "What");
  await view.getByRole("radio", { name: "A storage", exact: true }).click();
  await expect.poll(() => asked.at(-1)).toEqual({ source: "cloudsto" });
  await openPart(view, "Where");
  await view.getByRole("radio", { name: "Cloud", exact: true }).check();
  await expect.poll(where).toContain("Same storage as the files");
  await expect(view.getByText("The files and the backup are in the same storage: if it is lost, both are.")).toBeVisible();
  await expect(view.locator(".storage-option", { hasText: "Cloud" })).toHaveText("CloudWorksGoogle Drive · off this machineSame storage as the files");
  await view.getByRole("radio", { name: "Backup disk", exact: true }).check();
  await expect(view.locator(".rule-mark")).toHaveText(["Missing:2 of 3 copies", "Done:2 different disks", "Done:1 off this machine"]);
});

test("a storage that shows only the files that QuickRest makes says so where a plan takes its files from it", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => {
    const cloud = (id, name, rclone_type, options) => ({ ...config.storages[0], id, name, kind: "rclone", rclone_type, options });
    config.storages.push(cloud("driveown", "Drive", "drive", { scope: "drive.file" }), cloud("driveall", "All of Drive", "drive", { scope: "drive" }),
      cloud("oneown00", "OneDrive", "onedrive", { access_scopes: "Files.ReadWrite.AppFolder offline_access" }), cloud("oneall00", "All of OneDrive", "onedrive", { access_scopes: "Files.ReadWrite offline_access" }), cloud("nasnasna", "NAS", "sftp", {}));
  });
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  await view.getByRole("radio", { name: "A storage", exact: true }).click();
  const told = view.locator(".banner", { hasText: "shows QuickRest only the files that it makes there, and none of yours." });
  for (const [name, alone] of [["Drive", true], ["All of Drive", false], ["OneDrive", true], ["All of OneDrive", false], ["NAS", false], ["Drive", true]]) {
    await view.getByRole("combobox", { name: "Storage", exact: true }).selectOption({ label: name });
    await expect(told).toHaveCount(alone ? 1 : 0);
    if (alone) await expect(told).toContainText(`${name} shows QuickRest only`);
  }
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, "#view .banner")).toEqual([]);
});

test("a saved plan may not fit only where it goes to, and so its copies", async ({ page }) => {
  // On the small disk since ever, and copied there too: what it holds is there already.
  await threeStorages(page, () => ({ "Backup disk": ["none"], NAS: ["none"], "Disk in the drawer": ["none"] }), (config) => {
    Object.assign(config.plans[0], { storage: "usbusbus", replicas: [{ id: "copyone1", storage: "usbusbus", path: "copy", own_key: false }] });
  });
  await logIn(page);
  await openPlan(page);
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  const panel = page.locator("#panel");
  await openPart(panel, "What");
  await panel.getByRole("button", { name: "Count what a backup would take" }).click();
  await expect(panel.locator(".folder-count .total")).toBeVisible();
  await openPart(panel, "Where");
  const tight = panel.getByText(/they may not fit/);
  await expect(panel.locator(".rule-mark").nth(1)).toHaveText("Done:2 different disks");
  await expect(tight).toHaveCount(0);
  expect((await outline(page)).Where).toBe("Disk in the drawer / Documents | Copied to Disk in the drawer");
  // A copy that starts there comes whole, as a plan that moves there.
  await panel.getByRole("button", { name: "Add a copy" }).click();
  await expect(tight).toHaveCount(0);
  await panel.locator(".replica").nth(1).getByLabel("Storage", { exact: true }).selectOption("usbusbus");
  await expect(tight).toHaveCount(1);
  await panel.locator(".replica").nth(1).getByRole("button", { name: "Remove" }).click();
  await panel.getByRole("radio", { name: "Backup disk", exact: true }).check();
  await expect(tight).toHaveCount(0);
  expect(await overflows(page)).toEqual([]);
});

test("the plan of this test is on the disk of its files, and the service says so", async ({ page }) => {
  // Nothing is made up here: its folder and its storage are in the same folder of this machine.
  await logIn(page);
  await openPlan(page);
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  const panel = page.locator("#panel");
  await expect.poll(async () => (await outline(page)).Where).toMatch(/^Local folder \/ Documents \| Same disks? as the files \| No copy elsewhere$/);
  await openPart(panel, "Where");
  await expect(panel.locator(".banner.warning", { hasText: /The files and the backup are on the same disk/ })).toBeVisible();
  // To know it is no change to the plan.
  await expect(panel.locator(".changes-link")).toBeHidden();
  expect(await overflows(page)).toEqual([]);
});

test("an answer that comes once a plan's editor is closed does not touch the next one", async ({ page }) => {
  let asked = 0;
  let release = () => {};
  const held = new Promise((resolve) => (release = resolve));
  await page.route("**/api/v1/plans/same-disk", async (route) => {
    asked += 1;
    if (asked === 1) await held;
    await route.fulfill({ json: { offsite: false, storages: {} } });
  });
  await logIn(page);
  await openPlan(page);
  const panel = page.locator("#panel");
  const edit = page.getByRole("button", { name: "Edit", exact: true }).first();
  await edit.click();
  await expect.poll(() => asked).toBe(1);
  await openList(panel);
  await panel.locator('[data-field="name"] input').fill("Papers");
  await expect(panel).toHaveAttribute("data-dirty", "1");
  await page.evaluate(() => closePanel());
  await expect(panel).toBeHidden();
  // Opened again, nothing changed in it: closing it has nothing to ask about.
  await edit.click();
  await expect.poll(() => asked).toBe(2);
  release();
  await page.waitForTimeout(300);
  await expect(panel).not.toHaveAttribute("data-dirty");
});

test("a schedule that is written another way is not changed by looking at it", async ({ page }) => {
  // As the terminal, a file of configuration as code or the API may have written them.
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
    Object.assign(config.plans[0], { schedule: "@daily", verify_schedule: "@weekly", prune_schedule: "0 4 * * SUN" });
  });
  await logIn(page);
  await openPlan(page);
  const panel = page.locator("#panel");
  const edit = page.getByRole("button", { name: "Edit", exact: true }).first();
  await edit.click();
  await openPart(panel, "When");
  await expect(panel.locator(".schedule-words").first()).toHaveText("Every day at 12:00 AM");
  await page.waitForTimeout(500);
  await expect(panel).not.toHaveAttribute("data-dirty");
  await expect(panel.locator(".changes-link")).toBeHidden();
  await panel.getByRole("button", { name: "Close" }).click();
  await expect(panel).toBeHidden();
  // What somebody chooses is a change.
  await edit.click();
  await openPart(panel, "When");
  await panel.getByRole("radio", { name: "Every week" }).click();
  await expect(panel).toHaveAttribute("data-dirty", "1");
  await panel.getByRole("button", { name: "Close" }).click();
  await page.getByRole("dialog", { name: "Discard the changes?" }).getByRole("button", { name: "Discard" }).click();
});

test("among many storages one is found by its name or its kind", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => {
    config.storages[0].name = "Attic";
    for (let i = 1; i <= 20; i += 1) config.storages.push({ ...config.storages[0], id: `site${String(i).padStart(4, "0")}`, name: `Site ${i}`, kind: i % 2 ? "rest" : "local", location: "https://nas.example.com/", offsite: Boolean(i % 2) });
    config.plans[0].storage = "site0018";
  });
  await logIn(page);
  await openPlan(page);
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  const panel = page.locator("#panel");
  await openPart(panel, "Where");
  const list = panel.getByRole("radiogroup", { name: "Storage" });
  const shown = () => list.locator(".storage-option:visible strong").allTextContents();
  // Of many, the one chosen is in sight.
  await expect(list.getByRole("radio", { name: "Site 18", exact: true })).toBeChecked();
  await expect(list.getByRole("radio", { name: "Site 18", exact: true })).toBeInViewport();
  expect((await list.boundingBox()).height).toBeLessThan(450);
  const search = panel.getByRole("searchbox", { name: "Find a storage" });
  await search.fill("SITE 2");
  await expect.poll(shown).toEqual(["Site 2", "Site 20"]);
  await search.fill("rest server");
  expect(await shown()).toHaveLength(10);
  await search.fill("nowhere");
  await expect(panel.getByText("No storage has that name.")).toBeVisible();
  await search.fill("attic");
  await list.getByRole("radio", { name: "Attic", exact: true }).check();
  await expect.poll(async () => (await outline(page)).Where).toContain("Changed | Attic / Documents");
  expect(await overflows(page)).toEqual([]);
});

/** The containers the service tells, made up: a project of two, one of them a database, and two on
 * their own. more changes the answer; asked counts the questions. */
async function someContainers(page, more = () => {}) {
  const one = (runtime, project, name, image, folders, database = null) => ({ runtime, project, name, image, state: "running", database: database && { password: "", plans: [], ...database },
    folders: folders.map(([path, volume, holds = "data", problem = ""]) => ({ path, volume, inside: "/inside", holds, writes: holds !== "recipe", problem, plans: [] })) });
  const state = { asked: 0 };
  await page.route("**/api/v1/containers", (route) => {
    state.asked += 1;
    const told = {
      inside: false,
      runtimes: { docker: { state: "ok", text: "" }, podman: { state: "none", text: "" } },
      containers: [
        one("docker", "shop", "shop-app-1", "nginx:alpine", [["/srv/volumes/shop_html/_data", "shop_html"], ["/srv/shop/config", null], ["/mnt/photos", null, "data", "outside"], ["/etc/localtime", null, "machine", "outside"], ["/srv/shop/compose.yaml", null, "recipe"]]),
        one("docker", "shop", "shop-db-1", "postgres:17", [["/srv/volumes/shop_db/_data", "shop_db", "database"], ["/srv/shop/compose.yaml", null, "recipe"]], { kind: "postgresql", user: "shop" }),
        one("docker", "", "ledger", "mariadb:11", [["/srv/volumes/ledger/_data", "ledger", "database"], ["/srv/ledger/my.cnf", null]], { kind: "mariadb", user: "root", password: "MARIADB_ROOT_PASSWORD" }),
        one("docker", "", "wiki", "wiki:2", [["/srv/volumes/abc/_data", ""], ["/srv/shop/config", null]]),
      ],
      uncovered: {},
    };
    more(told);
    return route.fulfill({ json: told });
  });
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
    config.roots.backup = ["/srv"];
  });
  await page.route("**/api/v1/plans/dry-run", (route) => route.fulfill({ status: 409, json: { error: "dry_run_unavailable" } }));
  return state;
}

test("containers are chosen by name, and what they keep goes into the plan", async ({ page }) => {
  await someContainers(page);
  const sent = [];
  await page.route("**/api/v1/plans", (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    sent.push(route.request().postDataJSON());
    return route.fulfill({ status: 400, json: { error: "invalid_config", problems: [] } });
  });
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  await view.getByRole("radio", { name: "Containers", exact: true }).click();
  const row = (name) => view.locator(".container-row", { has: page.getByText(name, { exact: true }) });
  const box = (name) => view.getByRole("checkbox", { name: new RegExp(`^${name} `) });
  const paths = view.getByLabel("What to back up");
  // Not chosen, each says what it keeps: a volume by its name, a folder by its last ones, and
  // nothing of what it was lent of the machine.
  await expect(row("shop-app-1").locator(".container-more > small")).toHaveText("shop_html · /srv/shop/config · /mnt/photos");
  await expect(row("wiki").locator(".container-more > small")).toHaveText("unnamed volume (/inside) · /srv/shop/config");
  await expect(view.getByText("localtime")).toHaveCount(0);

  // The project whole: what may be backed up is, but the files of the database.
  await box("shop").check();
  await expect(paths).toHaveValue("/srv/volumes/shop_html/_data\n/srv/shop/config\n/srv/shop/compose.yaml");
  for (const name of ["shop-app-1", "shop-db-1"]) await expect(box(name)).toBeChecked();
  // What the project was made from is said once, with it; a click leaves it out as any other.
  const recipe = view.getByRole("button", { name: "/srv/shop/compose.yaml" });
  await expect(recipe).toHaveCount(1);
  await expect(view.locator(".container-group").first().locator(".container-recipe").getByRole("button")).toHaveText(["/srv/shop/compose.yaml"]);
  await recipe.click();
  await expect(paths).toHaveValue("/srv/volumes/shop_html/_data\n/srv/shop/config");
  await recipe.click();
  await expect(recipe).toHaveAttribute("aria-pressed", "true");
  await expect.poll(async () => (await outline(page)).What).toContain("Containers shop");
  await expect(page.locator('[data-field="name"] input')).toHaveValue("Shop");
  await expect(row("shop-db-1")).toContainText("PostgreSQL: its dump is backed up, not its files, and takes a plan of its own.");
  // One of which nobody wants the dump is left out by the name of its files, and taken back.
  await row("shop-db-1").getByRole("button", { name: "Leave it out" }).click();
  await expect(row("shop-db-1")).toContainText("PostgreSQL: left out, its dump and its files.");
  await row("shop-db-1").getByRole("button", { name: "Take it back" }).click();
  await expect(row("shop-db-1").getByRole("button", { name: "Leave it out" })).toBeVisible();
  await expect(row("ledger")).toContainText("MariaDB: its dump is what to back up, not its files.");
  await expect(row("ledger").getByRole("button", { name: "Leave it out" })).toBeHidden();
  // What is outside the roots is said, with the line that opens it, until it is left out by name.
  const loose = row("shop-app-1").locator(".container-loose");
  await expect(loose).toContainText("Not backed up: /mnt/photos");
  await expect(loose.getByRole("button", { name: "Back it up too" })).toBeHidden();
  await expect(view.locator(".source-how pre")).toHaveText("BACKUP_ROOTS=/srv:/mnt/photos");
  await expect(row("shop-app-1").getByRole("button", { name: "/mnt/photos" })).toBeDisabled();
  expect(await overflows(page)).toEqual([]);
  await loose.getByRole("button", { name: "Leave it out" }).click();
  await expect(loose).toBeHidden();
  await expect(view.locator(".source-how pre")).toHaveCount(0);

  // One more, that has a folder of the first: it is there once, and stays when the other goes.
  await box("wiki").check();
  await expect(paths).toHaveValue("/srv/volumes/shop_html/_data\n/srv/shop/config\n/srv/shop/compose.yaml\n/srv/volumes/abc/_data");
  await expect(page.locator('[data-field="name"] input')).toHaveValue("Shop and 1 more");
  // One taken out of the project: the other stays, by its own name.
  await box("shop-app-1").uncheck();
  await expect(paths).toHaveValue("/srv/shop/config\n/srv/volumes/abc/_data");
  await expect(box("shop")).not.toBeChecked();
  expect(await box("shop").evaluate((node) => node.indeterminate)).toBe(true);
  await expect.poll(async () => (await outline(page)).What).toContain("Containers wiki, shop-db-1");
  await box("shop-app-1").check();

  // A folder left out, and taken again; and one left out, saved so.
  const config = row("shop-app-1").getByRole("button", { name: "/srv/shop/config" });
  await expect(config).toHaveAttribute("aria-pressed", "true");
  await config.click();
  await expect(config).toHaveAttribute("aria-pressed", "false");
  await expect(paths).toHaveValue("/srv/volumes/abc/_data\n/srv/volumes/shop_html/_data\n/srv/shop/compose.yaml");
  await config.click();
  await expect(config).toHaveAttribute("aria-pressed", "true");
  await config.click();
  // Written by hand, a folder is one of theirs too.
  await paths.fill("/srv/volumes/abc/_data\n/srv/shop/compose.yaml\n/srv/more");
  await expect(row("shop-app-1").locator(".container-loose")).toContainText("Not backed up: /srv/volumes/shop_html/_data, /mnt/photos");
  await row("shop-app-1").getByRole("button", { name: "Back it up too" }).click();
  await expect(paths).toHaveValue("/srv/volumes/abc/_data\n/srv/shop/compose.yaml\n/srv/more\n/srv/volumes/shop_html/_data");
  expect(await overflows(page)).toEqual([]);
  await openList(view);
  await view.getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() => sent.length).toBe(1);
  expect(sent[0]).toMatchObject({
    name: "Wiki and 2 more", source: "", database: { kind: "" },
    containers: ["docker:wiki", "docker:shop-db-1", "docker:shop-app-1"],
    paths: ["/srv/volumes/abc/_data", "/srv/shop/compose.yaml", "/srv/more", "/srv/volumes/shop_html/_data"],
    excludes: ["/srv/shop/config"],
  });
});

test("a file of the page's own that does not arrive is asked for again", async ({ page }) => {
  // Each fails once, as on a phone that changes network while the page opens.
  let failed = new Set();
  await page.route(/\/static\/(i18n\/en|providers|brands)\.json$/, (route) => {
    const path = new URL(route.request().url()).pathname;
    if (failed.has(path)) return route.fallback();
    failed.add(path);
    return route.abort();
  });
  await logIn(page);
  expect([...failed]).toEqual(["/static/i18n/en.json"]);
  failed = new Set();
  await page.goto("/#/storages/new");
  await page.reload();
  await expect(page.getByRole("dialog", { name: "New storage" }).getByRole("button", { name: /^Google Drive/ })).toBeVisible();
  expect([...failed].sort()).toEqual(["/static/brands.json", "/static/i18n/en.json", "/static/providers.json"]);
  // Without the logos, which something in the browser may keep out, the page does as well.
  await page.route("**/static/brands.json", (route) => route.abort());
  await page.reload();
  await expect(page.getByRole("dialog", { name: "New storage" }).getByRole("button", { name: /^Google Drive/ })).toBeVisible();
});

test("the containers of a plan stand still while their files are read, when it says so", async ({ page }) => {
  let mode = "basic";
  let may = true;
  await someContainers(page, (told) => {
    // One that may only read what is backed up, and one that does not run.
    const [app, , , wiki] = told.containers;
    told.containers.push({ ...app, name: "shop-web-1", folders: [{ ...app.folders[1], writes: false }] });
    wiki.state = "exited";
  });
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = mode;
    config.roots.backup = ["/srv"];
    config.containers_stop = may;
  });
  const sent = [];
  await page.route("**/api/v1/plans", (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    sent.push(route.request().postDataJSON());
    return route.fulfill({ status: 400, json: { error: "invalid_config", problems: [{ field: "containers_meanwhile", code: "containers_stop_off", params: {} }] } });
  });
  await logIn(page);
  const view = page.locator("#view");
  const meanwhile = view.getByLabel("While their files are read");
  const limit = view.getByLabel("For at most (minutes)");
  const field = view.locator('[data-field="containers_meanwhile"]');
  const still = view.locator(".container-row", { hasText: /(stopped|paused) while its files are read/ }).locator("strong");
  const open = async () => {
    await page.goto("/#/plans/new");
    await page.reload();
    await view.getByRole("radio", { name: "Containers", exact: true }).click();
    await expect(view.getByRole("checkbox", { name: /^shop / })).toBeVisible();
  };
  await open();
  // Of a plan of no container there is nothing to say; once some are chosen they run on, unless it is said otherwise.
  await expect(meanwhile).toBeHidden();
  for (const name of [/^shop /, /^wiki /]) await view.getByRole("checkbox", { name }).check();
  await expect(meanwhile).toHaveValue("run");
  await expect(field).toContainText("One that keeps a database in files (SQLite) is safer stopped.");
  await expect(still).toHaveCount(0);
  await meanwhile.selectOption("stop");
  // Neither the one that only reads, nor the database whose files are not backed up, nor one that does not run.
  await expect(still).toHaveText(["shop-app-1"]);
  await expect(field).toContainText("After 1 h they go on, whatever is left to read, and the backup says so.");
  await expect(limit).toBeHidden();
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, '[data-field="containers"]')).toEqual([]);
  await meanwhile.selectOption("pause");
  await expect(field).toContainText("The files are as after a power cut");
  await expect(view.getByText("paused while its files are read")).toHaveCount(1);

  // In advanced mode the time is a field, and the words leave it to that.
  mode = "advanced";
  await open();
  await view.getByRole("checkbox", { name: /^shop / }).check();
  await expect(limit).toBeHidden();
  await meanwhile.selectOption("stop");
  await expect(limit).toHaveValue("60");
  await expect(field).not.toContainText("After 1 h");
  await limit.fill("15");
  expect(await overflows(page)).toEqual([]);
  await openList(view);
  await view.getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() => sent.length).toBe(1);
  expect(sent[0]).toMatchObject({ containers: ["docker:shop/*"], containers_meanwhile: "stop", containers_minutes: 15 });
  // What the service says of it is beside it.
  await expect(field.locator(".field-error")).toHaveText("Root lets no plan stop a container of this machine (STOP_CONTAINERS). (QR-5032)");

  // Where root forbids it, it is said, and cannot be chosen.
  may = false;
  await open();
  await view.getByRole("checkbox", { name: /^shop / }).check();
  await expect(field).toContainText("Root lets no plan stop a container of this machine (STOP_CONTAINERS).");
  expect(await meanwhile.locator("option").evaluateAll((all) => all.map((one) => [one.value, one.disabled]))).toEqual([["run", false], ["stop", true], ["pause", true]]);
});

test("what a save says of a field stays when the count of the folders ends after it", async ({ page }) => {
  await someContainers(page);
  let count = null;
  await page.route("**/api/v1/plans/dry-run", (route) => (count = route));
  await page.route("**/api/v1/plans", (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    return route.fulfill({ status: 400, json: { error: "invalid_config", problems: [{ field: "containers_meanwhile", code: "containers_stop_off", params: {} }] } });
  });
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  await view.getByRole("radio", { name: "Containers", exact: true }).click();
  await view.getByRole("checkbox", { name: /^shop / }).check();
  await view.getByLabel("While their files are read").selectOption("stop");
  // The folders are being counted when the plan is saved, and refused.
  await expect.poll(() => count !== null).toBe(true);
  await openList(view);
  await view.getByRole("button", { name: "Save", exact: true }).click();
  const error = (field) => view.locator(`[data-field="${field}"] > .field-error`);
  const said = "Root lets no plan stop a container of this machine (STOP_CONTAINERS). (QR-5032)";
  await expect(error("containers_meanwhile")).toHaveText(said);
  await count.fulfill({ json: { files: 6, dirs: 0, others: 0, bytes: 6144, folders: [{ path: "/srv/shop/config", files: 6, dirs: 0, others: 0, bytes: 6144 }], missing: [], errors: 0, unreadable: [], truncated: false } });
  await expect(view.locator(".folder-count .total")).toBeVisible();
  await expect(error("containers_meanwhile")).toHaveText(said);
  // Of the folders the count says what is wrong, and takes it back.
  const paths = view.getByLabel("What to back up");
  const again = async (folders, answer) => {
    count = null;
    await paths.fill(folders);
    await expect.poll(() => count !== null).toBe(true);
    await count.fulfill(answer);
  };
  await again("/opt/x", { status: 400, json: { error: "invalid_config", problems: [{ field: "paths", code: "path_outside_roots", params: { path: "/opt/x" } }] } });
  await expect(error("paths")).toHaveText("Outside the allowed folders. (/opt/x) (QR-5049)");
  await expect(error("containers_meanwhile")).toHaveText(said);
  await again("/srv/more", { json: { files: 1, dirs: 0, others: 0, bytes: 1, folders: [{ path: "/srv/more", files: 1, dirs: 0, others: 0, bytes: 1 }], missing: [], errors: 0, unreadable: [], truncated: false } });
  await expect(error("paths")).toHaveText("");
});

test("the page of a plan says why its last backup ended with a warning", async ({ page }) => {
  const last = { id: 1, status: "warning", error_code: "part_unmounted", error: "/srv/nas is empty", ended: Math.floor(Date.now() / 1000) - 7200 };
  await answerWith(page, "/api/v1/status", (status) => Object.assign(status.plans[0], { last }));
  await logIn(page);
  await openPlan(page);
  const said = page.locator(".plan-error");
  await expect(said).toContainText("the disk or the share they are on is not mounted, and they are empty");
  await expect(said).toContainText("The last backup ended with a warning 2 hours ago");
  await expect(said).toContainText("/srv/nas is empty");
  await expect(said.getByRole("button", { name: "Details" })).toBeVisible();
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".plan-error")).toEqual([]);
  // The words have the width of the page, not what the buttons beside them leave on a phone.
  const wide = (node) => node.evaluate((one) => one.getBoundingClientRect().width);
  expect(await wide(said.locator("strong"))).toBeGreaterThan((await wide(said)) * 0.6);
  // Which folders, however long: cut after a few lines, and within the page.
  Object.assign(last, { error_code: "backup_incomplete", error: `Missing: ${Array(12).fill(`/srv/${"a-long-name-".repeat(9)}`).join(", ")} (and 9 more)` });
  await page.evaluate(() => refresh());
  const which = said.locator(".plan-error-which");
  await expect(said.locator("strong")).toHaveText("The backup is not complete: a folder was not there, or some files could not be read. (QR-5006)");
  await expect(which).toContainText("Missing: /srv/a-long-name-");
  expect(await which.evaluate((node) => Math.round(node.clientHeight / parseFloat(getComputedStyle(node).lineHeight)))).toBe(4);
  expect(await overflows(page)).toEqual([]);
  // The words of a failure are in its details.
  Object.assign(last, { status: "failed", error_code: "restic_failed", error: "Fatal: a line\nand another" });
  await page.evaluate(() => refresh());
  await expect(which).toHaveCount(0);
  // What the containers keep has a note of its own.
  Object.assign(last, { status: "warning", error_code: "containers_uncovered" });
  await page.evaluate(() => refresh());
  await expect(said).toHaveCount(0);
  Object.assign(last, { status: "success", error_code: null });
  await page.evaluate(() => refresh());
  await expect(said).toHaveCount(0);
});

test("the dashboard is not green when a backup ended with a warning", async ({ page }) => {
  const last = { id: 1, kind: "backup", status: "warning", error_code: "replica_failed", error: "the server is off", ended: Math.floor(Date.now() / 1000) - 7200 };
  let state = "warned";
  await answerWith(page, "/api/v1/status", (status) => Object.assign(status.plans[0], { last, last_good: last }));
  await answerWith(page, "/api/v1/dashboard?*", (board) => board.plans.forEach((plan) => (plan.state = state)));
  await logIn(page);
  const hero = page.locator(".hero");
  await expect(hero.getByRole("heading")).toHaveText("A backup ended with a warning");
  await expect(hero).toHaveClass(/ warn( |$)/);
  await expect(hero.locator(".hero-plans li").first()).toContainText(/^Documents.* · 2 hours ago$/);
  // It was made on time all the same.
  await expect(hero.locator(".hero-line")).toContainText(/(\d+) of \1 plans on time/);
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".hero-plans")).toEqual([]);
  // In the list of the plans too, where it can be asked for.
  await page.goto("/#/plans");
  const chip = page.locator("#view .state.warned").first();
  await expect(chip).toHaveText("Warning");
  expect(await faintWords(page, "#view .state.warned")).toEqual([]);
  await expect(page.getByLabel("Filter by state").locator("option", { hasText: "Warning" })).toHaveCount(1);
  state = "ok";
  await page.goto("/#/");
  await page.evaluate(() => refresh());
  await expect(hero.getByRole("heading")).toHaveText("Everything is protected");
});

test("errors that a check finds in the backups are said before anything else", async ({ page }) => {
  const look = { id: 7, kind: "check", status: "failed", error_code: "repo_damaged", error: "Fatal: repository contains errors", ended: Math.floor(Date.now() / 1000) - 7200, damaged: true };
  let state = "damaged";
  let of = "";
  // Beside it a plan that is failing: what was found in the backups there are is said first.
  let other = "failing";
  await answerWith(page, "/api/v1/config", (config) => config.plans.push({ ...config.plans[0], id: "photosxx", name: "Photos" }));
  await answerWith(page, "/api/v1/status", (status) => {
    Object.assign(status.plans[0], { doubts: state === "ok" ? [] : [{ ...look, repo: of || status.plans[0].id }], verified: { time: look.ended - 90000, files: 5 } });
    status.plans.push({ ...status.plans[0], id: "photosxx", doubts: [] });
  });
  await answerWith(page, "/api/v1/dashboard?*", (board) => {
    board.plans.forEach((plan) => (plan.state = state));
    board.plans.push({ ...board.plans[0], id: "photosxx", state: other });
  });
  await logIn(page);
  const hero = page.locator(".hero");
  await expect(hero.getByRole("heading")).toHaveText("Errors were found in the backups");
  await expect(hero).toHaveClass(/ bad( |$)/);
  await expect(hero.locator(".hero-plans li").first()).toContainText(/^Documents.*Check: The check found errors in the repository.* · 2 hours ago$/);
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".hero-plans")).toEqual([]);
  // The page of the plan says of which repository, and checks it again.
  await openPlan(page);
  const said = page.locator(".plan-error");
  await expect(said).toContainText("some of the backups may not be restorable");
  await expect(said).toContainText("The last check of Documents failed 2 hours ago");
  await expect(said.getByRole("button", { name: "Details" })).toBeVisible();
  await expect(page.locator(".plan-head")).toContainText("Errors found");
  await expect(page.locator(".plan-head")).toContainText("Restorable");
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".plan-error")).toEqual([]);
  let asked = "";
  await page.route("**/api/v1/repos/*/check", (route) => {
    asked = new URL(route.request().url()).pathname;
    return route.fulfill({ status: 202, json: { operation: { id: 8 } } });
  });
  await said.getByRole("button", { name: "Run again" }).click();
  await expect.poll(() => asked).toMatch(/^\/api\/v1\/repos\/[a-z0-9]{8}\/check$/);
  // A restore test that failed is not told as restorable by the one before it.
  Object.assign(look, { kind: "verify", error_code: "restore_test_failed" });
  await page.evaluate(() => refresh());
  await expect(said).toContainText("The last restore test of Documents failed 2 hours ago");
  await expect(page.locator(".plan-head")).toContainText("Restore test failed");
  await expect(page.locator(".plan-head")).not.toContainText("Restorable");
  expect(await faintWords(page, ".plan-head")).toEqual([]);
  // That of a copy says nothing of the plan's own repository.
  of = "copycopy";
  await page.evaluate(() => refresh());
  await expect(page.locator(".plan-head")).toContainText("Restorable");
  await expect(said).toBeVisible();
  of = "";
  // One that could not be made is a warning, and says so everywhere.
  Object.assign(look, { kind: "check", error_code: "repo_locked", damaged: false });
  state = "unproven";
  other = "ok";
  await page.evaluate(() => refresh());
  await expect(said).toHaveClass(/ warned( |$)/);
  await expect(said).toHaveRole("status");
  await page.goto("/#/");
  await page.evaluate(() => refresh());
  await expect(hero.getByRole("heading")).toHaveText("A check or a restore test could not be made");
  await expect(hero).toHaveClass(/ warn( |$)/);
  await page.goto("/#/plans");
  await expect(page.locator("#view .state.unproven").first()).toHaveText("Not proven");
  expect(await faintWords(page, "#view .state.unproven")).toEqual([]);
  await expect(page.getByLabel("Filter by state").locator("option", { hasText: "Errors found" })).toHaveCount(1);
  state = "ok";
  await page.goto("/#/");
  await page.evaluate(() => refresh());
  await expect(hero.getByRole("heading")).toHaveText("Everything is protected");
});

test("a backup says which copies wait for their disk, and does not call them made", async ({ page }) => {
  const now = Math.floor(Date.now() / 1000);
  await page.route("**/api/v1/operations/778", (route) => route.fulfill({ json: { id: 778, kind: "backup", plan: "p", repo: "p", trigger: "schedule", status: "success", queued: now, started: now, ended: now + 60, attempt: 1, error: null, error_code: null, log: [], summary: { replicas: [{ repo: "USB disk", ok: true, waiting: "disk_absent" }, { repo: "NAS", ok: true }] } } }));
  await logIn(page);
  await page.evaluate(() => showOperation(778));
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("USB disk: Waits for its disk");
  await expect(dialog).toContainText("NAS: Success");
});

test("a copy that has lacked the backups for long is said, and how far each copy is", async ({ page }) => {
  // A plan with a copy on a disk that is away since a month and a half: each backup is a success.
  const day = 86400;
  const now = Math.floor(Date.now() / 1000);
  let copy = { has: now - 46 * day, lacks: now - 45 * day, behind: true };
  let days = 35;
  let present = false;
  let state = "behind";
  let id = "";
  await answerWith(page, "/api/v1/config", (config) => {
    const plan = config.plans.find((one) => one.name === "Documents");
    ({ id } = plan);
    config.storages.push({ ...config.storages[0], id: "usbusbus", name: "USB disk", disk_uuid: "2f6c1b2e-9a7d", on_plug: true });
    plan.replicas = [{ id: "copycopy", storage: "usbusbus", path: "documents", own_key: false }];
    plan.copy_days = days;
    config.repos.push({ id: "copycopy", plan: id, storage: "usbusbus", name: "Documents → USB disk", url: "/mnt/usb/documents", own_key: false, tested: { state: "ok", at: now, code: "", params: null } });
  });
  await answerWith(page, "/api/v1/status", (status) => {
    for (const plan of status.plans) plan.copies = plan.id === id ? [{ repo: "copycopy", ...copy }] : [];
    status.disks = { ...status.disks, usbusbus: { present, running: [], since: now - 45 * day, last: null, fstab: true } };
  });
  await answerWith(page, "/api/v1/dashboard?*", (board) => {
    for (const plan of board.plans) plan.state = plan.id === id ? state : "ok";
  });
  await logIn(page);
  await page.evaluate(() => refresh());
  const hero = page.locator(".hero");
  await expect(hero.getByRole("heading")).toHaveText("A copy is behind");
  await expect(hero).toHaveClass(/ warn( |$)/);
  await expect(hero.locator(".hero-plans li")).toHaveText(/^Documents.*USB disk: up to (?!date).*\d/);
  await expect(hero).toContainText(/(\d+) of \1 plans on time/);
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".hero-plans")).toEqual([]);
  // In the plan: since when, what to do, and beside the copy.
  await openPlan(page);
  const said = page.locator("#banners .banner", { hasText: "is behind" });
  await expect(said).toHaveText(/^The copy on USB disk is behind: it has the backups up to .*\d.* only\. Its disk is not plugged in: plug it in, and it is brought up to date at once\.$/);
  await expect(page.locator(".plan-head")).toContainText("Copy behind");
  const beside = page.locator(".fact-row", { hasText: "USB disk" }).locator("small");
  await expect(beside).toHaveText(/^up to (?!date).*\d/);
  await expect(beside).toHaveClass(/ warn-text$/);
  await page.getByRole("tab", { name: "Repositories" }).click();
  const row = page.locator(".repo-row", { hasText: "/mnt/usb/documents" });
  await expect(row).toContainText(/up to (?!date).*\d/);
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, "#view")).toEqual([]);
  // Where a plan is asked for by its state.
  await page.goto("/#/plans");
  await expect(page.locator("#view .state.behind")).toHaveText("Copy behind");
  expect(await faintWords(page, "#view .state.behind")).toEqual([]);
  // In the color of the other warnings.
  const colors = await page.locator("#view .state.behind").evaluate((chip) => ["behind", "warned"].map((one) => {
    chip.className = `state ${one}`;
    return getComputedStyle(chip).color;
  }));
  expect(colors[0]).toBe(colors[1]);
  await expect(page.getByLabel("Filter by state").locator("option", { hasText: "Copy behind" })).toHaveCount(1);
  // The search offers it among the first, with nothing typed.
  await page.evaluate(() => openPalette());
  await expect(page.getByRole("dialog").getByRole("option").first()).toHaveText(/^Documents.*Copy behind/);
  await page.keyboard.press("Escape");
  // The report counts it, and so does the last column of its CSV.
  await answerWith(page, "/api/v1/report?**", (report) => {
    for (const plan of report.plans) plan.copies = [true, false].map((main) => ({ repo: main ? id : "copycopy", main, offsite: false, append_only: false, behind: main ? null : plan.name === "Documents" }));
  });
  await page.goto("/#/report");
  const counted = page.locator(".report-table td", { hasText: "1 behind" });
  await expect(counted).toHaveText("2 copies · none off this machine · 1 behind");
  await expect(counted).toHaveClass("warn-text");
  const [list] = await Promise.all([page.waitForEvent("download"), page.getByRole("button", { name: "Export CSV" }).click()]);
  const columns = fs.readFileSync(/** @type {string} */ (await list.path()), "utf8").split(/\r?\n/).map((line) => line.slice(1, -1).split('","'));
  expect(columns.map((line) => [line[0], line.at(-1)])).toEqual(expect.arrayContaining([["plan", "copies_behind"], ["Documents", "1"]]));

  // Never copied; then the disk is back.
  copy = { has: null, lacks: now - 45 * day, behind: true };
  await openPlan(page);
  await page.evaluate(() => refresh());
  await expect(page.locator("#banners .banner", { hasText: "Nothing has been copied to USB disk yet." })).toBeVisible();
  await expect(beside).toHaveText("nothing copied yet");
  copy = { has: now, lacks: null, behind: false };
  present = true;
  state = "ok";
  await page.evaluate(() => refresh());
  await expect(beside).toHaveText(/^up to date, /);
  await expect(beside).toHaveClass(/ muted$/);
  await expect(page.locator("#banners .banner", { hasText: "USB disk" })).toHaveCount(0);

  // After how long is chosen beside the copies, and is there only with one.
  let sent = null;
  await page.route(`**/api/v1/plans/${id}`, (route) => {
    sent = route.request().postDataJSON();
    return route.fulfill({ status: 409, json: { error: "changed_elsewhere", problems: [] } });
  });
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  const panel = page.locator("#panel");
  await openPart(panel, "Where");
  const choice = panel.getByLabel("Tell me when a copy is behind");
  await expect(choice.locator("option:checked")).toHaveText("After a month");
  expect(await choice.locator("option").allTextContents()).toEqual(["After a week", "After two weeks", "After a month", "After three months", "Never"]);
  await choice.selectOption("After a week");
  expect(await overflows(page)).toEqual([]);
  await openList(panel);
  await panel.locator(".changes-link").click();
  const changes = page.locator("#dialog .changes");
  await expect(changes).toContainText("Tell me when a copy is behind");
  await expect(changes.locator("del")).toHaveText("After a month");
  await expect(changes.locator("ins")).toHaveText("After a week");
  await page.locator("#dialog").getByRole("button", { name: "Keep editing" }).click();
  await panel.getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() => sent && sent.copy_days).toBe(8);
  await page.unroute(`**/api/v1/plans/${id}`);
  await leaveHalfWritten(page, "/#/plans");
  // A number that somebody wrote elsewhere stays as it is.
  days = 20;
  await page.evaluate(() => refresh());
  await openPlan(page);
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  await openPart(panel, "Where");
  await expect(choice.locator("option:checked")).toHaveText("After 20 days");
  await expect(choice.locator("option")).toHaveCount(6);
  await page.keyboard.press("Escape");
  await expect(panel).toBeHidden();
  await page.goto("/#/plans/new");
  await openPart(page.locator("#view"), "Where");
  await expect(page.getByRole("button", { name: "Add a copy" })).toBeVisible();
  await expect(page.getByLabel("Tell me when a copy is behind")).toHaveCount(0);
  await page.getByRole("button", { name: "Add a copy" }).click();
  await expect(page.getByLabel("Tell me when a copy is behind")).toHaveValue("35");
});

test("notifications that do not get through are said on the dashboard", async ({ page }) => {
  let undelivered = { since: Math.floor(Date.now() / 1000) - 90000, at: Math.floor(Date.now() / 1000), text: "ntfy.example: 401 Unauthorized" };
  await answerWith(page, "/api/v1/status", (status) => (status.undelivered = undelivered));
  await logIn(page);
  const said = page.locator("#banners .banner", { hasText: "No notification has gone through since" });
  await expect(said).toContainText(": ntfy.example: 401 Unauthorized");
  expect(await overflows(page)).toEqual([]);
  await said.getByRole("button", { name: "Open the settings" }).click();
  await expect(page).toHaveURL(/#\/settings\/notifications$/);
  undelivered = null;
  await page.goto("/#/");
  await page.evaluate(() => refresh());
  await expect(page.getByRole("heading", { name: "Everything is protected" })).toBeVisible();
  await expect(said).toHaveCount(0);
  // Who may not change where they go reads it, and is not sent there.
  undelivered = { since: 1, at: 2, text: "no route" };
  await answerWith(page, "/api/v1/auth", (auth) => (auth.roles = ["viewer"]));
  await page.reload();
  await expect(said).toBeVisible();
  await expect(said.getByRole("button", { name: "Open the settings" })).toHaveCount(0);
});

test("what is inside the container is said: the configuration, a storage, the files of a restore", async ({ page }) => {
  // As the service tells it in a container that was given nothing of the machine.
  await answerWith(page, "/api/v1/status", (status) => (status.checks = [{ code: "config_inside", params: { folder: "/config" } }]));
  await answerWith(page, "/api/v1/config", (config) => {
    config.roots.inside = [...config.roots.repo, ...config.roots.restore];
    config.storages[0].inside = true;
  });
  await logIn(page);
  await expect(page.locator("#banners .banner", { hasText: "inside the container and goes away with it" })).toContainText("give /config a folder of the machine");
  expect(await overflows(page)).toEqual([]);
  // Beside the storage, in the form of a new one before it is chosen, and where a plan chooses it.
  await page.goto("/#/storages");
  const said = "what is backed up there is inside the container, and goes away with it at the next update of the image.";
  await expect(page.locator(".card.storage").first().locator(".warning")).toContainText(said);
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".card.storage .warning")).toEqual([]);
  await page.goto("/#/storages/new");
  await page.getByRole("button", { name: /^Local folder/ }).click();
  await expect(page.locator(".banner", { hasText: said })).toBeVisible();
  await page.goto("/#/plans/new");
  await page.getByLabel("What to back up").fill("/srv/docs");
  await openPart(page.locator("#view"), "Where");
  const badge = page.locator(".storage-option .badge.bad").first();
  await expect(badge).toHaveText("inside the container");
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".storage-option .badge.bad")).toEqual([]);

  // A restore there: refused, and written all the same by who says so.
  const refused = { error: "restore_inside", problems: [{ field: "", code: "restore_inside", params: { text: "/restore is inside the container" } }] };
  const seen = { add: 1, replace: 0, delete: 0, same: 0, bytes: 20, free: 5e9, changes: [], truncated: false, partial: false, spared: [] };
  await page.route("**/api/v1/repos/*/restore**", (route) => (route.request().postDataJSON().without_disk
    ? route.fulfill({ json: seen }) : route.fulfill({ status: 409, json: refused })));
  await leaveHalfWritten(page, "/#/plans");
  await openPlan(page);
  const { id } = (await (await page.request.get("/api/v1/config")).json()).plans.find((plan) => plan.name === "Documents");
  const [newest] = await (await page.request.get(`/api/v1/repos/${id}/snapshots`)).json();
  await page.evaluate(([plan, snapshot, at]) => browseSnapshot(plan, planOf(plan), snapshot, at), [id, newest, path.join(root, "data", "docs")]);
  const box = page.getByRole("dialog").locator(".restore-box");
  await box.getByRole("radio", { name: "A new folder" }).click();
  await box.getByRole("button", { name: "Restore", exact: true }).click();
  await expect(box.locator(".banner")).toContainText("out of sight from the machine");
  await box.getByRole("button", { name: "Write there all the same" }).click();
  await expect(box.locator(".banner")).toHaveText("The files stay inside the container: copy them out of it before it is made again.");
  expect(await overflows(page)).toEqual([]);
});

test("a folder with a long name stays inside its dialog, in the path over its files and in the words of a restore", async ({ page }) => {
  // One word of it is wider than a phone, and has no place where to break.
  const folder = `/srv/${"a_folder_with_a_long_name_".repeat(4)}/inside`;
  await page.route("**/api/v1/repos/*/ls?**", (route) => route.fulfill({ json: { entries: [{ name: "note.txt", path: `${folder}/note.txt`, type: "file", size: 5 }], truncated: false } }));
  await logIn(page);
  await openPlan(page);
  await page.evaluate((at) => {
    const plan = STATE.config.plans.find((one) => one.name === "Documents");
    return browseSnapshot(plan.id, plan, { id: "a".repeat(64), short_id: "aaaaaaaa", time: new Date().toISOString() }, at);
  }, folder);
  await expect(page.getByRole("dialog").locator(".toggle-text small")).toContainText(folder);
  expect(await overflows(page)).toEqual([]);
});

test("what is written while the page is still being drawn stays, when it was to be drawn once more", async ({ page }) => {
  await logIn(page);
  await page.goto("/#/plans/new");
  await expect(page.getByLabel("What to back up")).toBeVisible();
  // As on a slow network: something changed elsewhere, the page is asked for again before it was all there.
  const kept = await page.evaluate(async () => {
    const field = () => [...document.querySelectorAll("#view textarea")].find((node) => node.labels.length && node.labels[0].textContent === "What to back up");
    const both = [render(), render()];
    field().value = "/srv/docs";
    field().dispatchEvent(new Event("input", { bubbles: true }));
    await Promise.all(both);
    return field().value;
  });
  expect(kept).toBe("/srv/docs");
  // With nothing written, and on another page, it is drawn as it is then.
  await page.goto("/#/");
  await page.locator("#dialog").getByRole("button", { name: "Discard" }).click();
  await expect(page.locator("#title")).toHaveText("Dashboard");
  const again = await page.evaluate(async () => {
    const both = [render(), render()];
    const before = drawn;
    await Promise.all(both);
    return drawn - before;
  });
  expect(again).toBe(1);
});

test("the editor shows when the other plans begin, and which do so together with this one", async ({ page }) => {
  // The server's clock is five hours ahead of UTC: the hours are those of its schedules, whatever the browser's are.
  const ahead = 5 * 3600;
  const midnight = Math.ceil((Date.now() / 1000 + ahead) / 86400) * 86400 - ahead;
  const at = (hour, minute = 0, day = 0) => midnight + day * 86400 + hour * 3600 + minute * 60;
  let others = [];
  let own = [at(3), at(3, 0, 1)];
  const asked = [];
  await answerWith(page, "/api/v1/status", (status) => (status.zone = { name: "Asia/Tashkent", offset: "+05:00" }));
  await answerWith(page, "/api/v1/config", (config) => {
    const [plan] = config.plans;
    config.storages[0].max_concurrent = 2;
    const other = (id, name, storage) => ({ ...plan, id, name, storage: storage || plan.storage });
    config.plans.push(other("photos00", "Photos"), other("musics00", "Music"), other("mails000", "Mail", "elsewhere"));
  });
  await page.route("**/api/v1/cron?*", (route) => route.fulfill({ json: { runs: own } }));
  await page.route("**/api/v1/calendar?*", (route) => {
    asked.push(new URL(route.request().url()).searchParams);
    return route.fulfill({ json: { from: 0, to: 0, runs: others, truncated: false } });
  });
  await logIn(page);
  const plan = (await (await page.request.get("/api/v1/config")).json()).plans.find((one) => one.name === "Documents");
  const editor = page.locator("#panel");
  const said = editor.getByRole("status").filter({ hasText: "half an hour" });
  const bars = editor.locator(".hours");
  const heights = () => bars.locator(".hour").evaluateAll((all) => Object.fromEntries(all.map((one, hour) => [hour, one.firstChild.style.height]).filter(([, height]) => height !== "0%")));
  const open = async () => {
    await page.goto("/#/plans");
    await page.reload();
    await page.getByText("Documents", { exact: true }).first().click();
    await page.locator(".fact", { has: page.getByText("Schedule", { exact: true }) }).getByRole("button", { name: "Change" }).click();
    await expect(editor.locator(".schedule")).toBeVisible();
  };
  // With no other plan there is nothing to show.
  others = [{ at: at(3), kind: "backup", plan: plan.id, repo: plan.id }];
  await open();
  await expect.poll(() => asked.length).toBeGreaterThan(0);
  await expect(bars).toBeHidden();
  // Each hour as high as many begin in it, each plan once: this one is not among them, but has its own marked.
  const run = (kind, id, time) => ({ at: time, kind, plan: id, repo: id });
  others.push(run("backup", "photos00", at(3, 10)), run("backup", "photos00", at(3, 10, 1)), run("prune", "mails000", at(3, 20)), run("backup", "musics00", at(23)));
  // Later than the week that is shown, and together with a run of this one all the same.
  others.push(run("check", "musics00", at(3, 5, 9)));
  own = [at(3), at(3, 0, 9)];
  await open();
  await expect(bars).toBeVisible();
  await expect.poll(heights).toEqual({ 3: "100%", 23: "50%" });
  await expect(bars.locator(".hour.own")).toHaveCount(1);
  await expect(bars.locator(".hour").nth(3)).toHaveClass("hour own");
  await expect(bars.locator(".hour").nth(3)).toHaveAttribute("title", /\nPhotos\nMail \(Prune\)$/);
  await expect(bars).toHaveAttribute("aria-label", /: 2, .*: 1$/);
  await expect(said).toHaveText("Within half an hour of this one begin too: Photos, Mail (Prune), Music (Check).");
  expect(Number(asked.at(-1).get("to"))).toBeGreaterThan(at(3, 5, 9));
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, "#panel .field")).toEqual([]);
  // More of them than the storage takes at once: some wait.
  others.push(run("backup", "musics00", at(3, 15)));
  await open();
  await expect(said).toContainText("Disk takes 2 at a time: the others wait for their turn.".replace("Disk", (await page.evaluate(() => STATE.config.storages[0].name))));
  await expect(said).not.toHaveClass(/muted/);
  // Alone at its hour; and without a schedule there is nothing to say of it.
  own = [at(12)];
  await open();
  await expect(said).toHaveText("No other plan begins within half an hour of this one.");
  await expect(bars.locator(".hour").nth(12)).toHaveClass("hour own");
  await editor.getByRole("radio", { name: "Off", exact: true }).click();
  await expect(bars.locator(".hour.own")).toHaveCount(0);
  await expect(said).toHaveCount(0);
  await expect(bars).toBeVisible();
});

test("a plan is copied as the command that makes it, or as a file", async ({ page }) => {
  await logIn(page);
  await openPlan(page);
  const more = async () => {
    await page.getByRole("button", { name: "More", exact: true }).first().click();
    await page.getByRole("menuitem", { name: "Copy as a command or a file" }).click();
  };
  await more();
  const dialog = page.getByRole("dialog");
  const text = dialog.locator("pre");
  await expect(dialog.getByRole("heading", { name: "Documents, to be made again" })).toBeVisible();
  await expect(text).toContainText("sudo quickrest add-plan Documents \\\n    paths=");
  await expect(dialog.getByRole("button", { name: "Download" })).toBeHidden();
  await expect(dialog.getByText("for it is a secret")).toHaveCount(0);
  expect(await overflows(page)).toEqual([]);
  await dialog.getByRole("radio", { name: "File", exact: true }).click();
  await expect(text).toContainText("mode: merge\nplans:\n  - name: Documents\n");
  const [download] = await Promise.all([page.waitForEvent("download"), dialog.getByRole("button", { name: "Download" }).click()]);
  expect(download.suggestedFilename()).toBe("Documents.yaml");
  expect(fs.readFileSync(await download.path(), "utf8")).toBe(await text.textContent());
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, "#dialog")).toEqual([]);
  await page.keyboard.press("Escape");
  // What it has and does not tell is said, by its name.
  await page.route("**/written", async (route) => {
    const answer = await route.fetch();
    return route.fulfill({ json: { ...(await answer.json()), secrets: ["password", "healthcheck_url"] } });
  });
  await more();
  await expect(dialog.getByText("Not in it, for it is a secret: a key of its own, the address that its backups call.")).toBeVisible();
});

test("a folder that may not be backed up, or have backups in it, comes with what allows it", async ({ page }) => {
  let kind = "package";
  await answerWith(page, "/api/v1/status", (status) => (status.update.kind = kind));
  await answerWith(page, "/api/v1/config", (config) => (config.roots = { ...config.roots, backup: ["/etc", "/srv"], repo: ["/srv/repos"] }));
  await logIn(page);
  const line = page.locator(".source-how pre");
  const inPlan = async (folders) => {
    await page.goto("/#/plans/new");
    await page.getByLabel("What to back up").fill(folders);
  };
  await inPlan("/srv/docs\n/mnt/photos/\n/etcetera\n/mnt/photos/old\n/mnt/a (b)");
  await expect(line).toHaveText("sudo quickrest allow --restart /mnt/photos /etcetera '/mnt/a (b)'");
  await expect(page.locator(".source-how")).toContainText("This server may not back up /mnt/photos, /etcetera, /mnt/photos/old, /mnt/a (b). To allow it, root runs this on the machine");
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".source-how")).toEqual([]);
  // All of the machine, that holds the others.
  await page.getByLabel("What to back up").fill("/");
  await expect(line).toHaveText("sudo quickrest allow --restart /");
  // Without a file that the command writes it is a line, with what there is.
  kind = "other";
  await page.evaluate(() => refresh());
  await inPlan("/srv/docs\n/mnt/photos\n/etcetera");
  await expect(line).toHaveText("BACKUP_ROOTS=/etc:/srv:/mnt/photos:/etcetera");
  await page.getByLabel("What to back up").fill("/");
  await expect(line).toHaveText("BACKUP_ROOTS=/");
  kind = "apt";
  await page.evaluate(() => refresh());
  // Nothing of it once every folder is one that may.
  await page.getByLabel("What to back up").fill("/srv/docs");
  await expect(line).toHaveCount(0);
  const inStorage = async () => {
    await page.goto("/#/storages/new");
    await page.locator("#dialog").getByRole("button", { name: "Discard" }).click();
    const panel = page.locator("#panel");
    await panel.getByRole("button", { name: /^Local folder/ }).click();
    await panel.getByLabel("Name", { exact: true }).fill("NAS");
    await panel.getByLabel("Folder", { exact: true }).fill("/mnt/nas/backups");
    await panel.getByRole("button", { name: "Save and test" }).click();
    await expect(panel.locator(".field-error", { hasText: "Outside REPO_ROOTS." })).toBeVisible();
    return panel;
  };
  const panel = await inStorage();
  await expect(line).toHaveText("sudo quickrest allow --restart --storage /mnt/nas/backups");
  expect(await overflows(page)).toEqual([]);
  // In a container the folder is not there at all: it is to be given to it.
  await panel.getByRole("button", { name: "Cancel" }).click();
  await page.locator("#dialog").getByRole("button", { name: "Discard" }).click();
  kind = "docker";
  await page.evaluate(() => refresh());
  await inPlan("/mnt/photos");
  await expect(line).toHaveText("- /mnt/photos:/source/mnt/photos:ro");
  await expect(page.locator(".source-how")).toContainText("and write /source/mnt/photos here.");
  await page.getByLabel("What to back up").fill("/");
  await expect(line).toHaveText("- /:/source:ro");
  await expect(page.locator(".source-how")).toContainText("and write /source here.");
  await inStorage();
  await expect(line).toHaveText("- /mnt/nas/backups:/repositories/backups");
});

test("in a container a plan starts from the folders that it was given", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => {
    config.roots = { ...config.roots, backup: ["/source"], usual: { "/etc": "/source/etc", "/home": "/source/home" } };
  });
  await page.route("**/api/v1/plans/dry-run", (route) => route.fulfill({ status: 409, json: { error: "dry_run_unavailable" } }));
  await logIn(page);
  await page.goto("/#/plans/new");
  const start = page.getByRole("group", { name: "Start from" });
  const [folders, name] = [page.getByLabel("What to back up"), page.locator('[data-field="name"] input')];
  await start.getByRole("button", { name: "Home folders" }).click();
  await expect(folders).toHaveValue("/source/home");
  await expect(name).toHaveValue("Home folders");
  // Of the two folders of a template it has one.
  await start.getByRole("button", { name: "Server settings" }).click();
  await expect(folders).toHaveValue("/source/home\n/source/etc");
  await start.getByRole("button", { name: "Home folders" }).click();
  await expect(folders).toHaveValue("/source/etc");
  await expect(name).toHaveValue("Server settings");
  await start.getByRole("button", { name: "Services and apps" }).click({ force: true });
  await expect(page.locator("#view")).toContainText("Services and apps: This container was not given /srv, /opt: they go among its volumes, as /srv:/source/srv:ro.");
  await expect(folders).toHaveValue("/source/etc");
  expect(await overflows(page)).toEqual([]);
  await folders.fill("/source");
  await expect(name).toHaveValue("Everything");
  // One written as the machine calls it: the container has it already, under its own path.
  await folders.fill("/home/ann/photos/\n/source/etc\n/home\n/homes");
  const notice = page.locator(".banner", { hasText: "QuickRest runs in a container, which has /home/ann/photos, /home at /source/home/ann/photos, /source/home." });
  await expect(notice).toBeVisible();
  await expect(page.locator(".source-how pre")).toHaveText(/\/homes$/);
  expect(await overflows(page)).toEqual([]);
  await notice.getByRole("button", { name: "Write it so" }).click();
  await expect(folders).toHaveValue("/source/home/ann/photos\n/source/etc\n/source/home\n/homes");
  await expect(notice).toHaveCount(0);
});

test("a storage in a folder that is not there yet is ready, and says who makes it", async ({ page }) => {
  await logIn(page);
  await page.goto("/#/storages/new");
  const panel = page.locator("#panel");
  await panel.getByRole("button", { name: /^Local folder/ }).click();
  await panel.getByLabel("Name", { exact: true }).fill("Not there yet");
  await panel.getByLabel("Folder", { exact: true }).fill(path.join(root, "repos", `new-${Date.now()}`, "deeper"));
  await panel.getByRole("button", { name: "Save and test" }).click();
  await expect(panel.locator(".banner")).toHaveText("Ready: the folder is not there yet, and the first plan makes it. If it is to be on another disk or on a share, mount that first.");
  await expect(panel.locator(".banner.info")).toBeVisible();
  await expect(panel.getByRole("button", { name: "New plan on it" })).toBeVisible();
  // There is nothing to look at in it.
  await expect(panel.getByRole("button", { name: "Browse the storage" })).toHaveCount(0);
  expect(await overflows(page)).toEqual([]);
  await panel.getByRole("button", { name: "Done" }).click();
  const card = page.locator(".card.storage", { hasText: "Not there yet" });
  await expect(card.locator(".tested-chip")).toHaveText("Works");
  await card.getByRole("button", { name: "Delete" }).click();
  await page.locator("#dialog").getByRole("button", { name: "Delete" }).click();
  await expect(card).toHaveCount(0);
});

test("the snapshot that a restore can be undone from says so in the list, and the retention leaves it", async ({ page }) => {
  await answerWith(page, "/api/v1/repos/*/snapshots?*", (answer) => {
    const [one] = answer.snapshots;
    answer.snapshots = [one, { ...one, id: "d".repeat(64), short_id: "dddddddd", before_restore: true }];
  });
  await logIn(page);
  await openPlan(page);
  const mark = page.locator("tr").filter({ has: page.locator(".state", { hasText: "Before a restore" }) });
  await expect(mark).toHaveCount(1);
  await expect(mark).toContainText("dddddddd");
  await expect(mark.locator(".state", { hasText: "Before a restore" })).toHaveAttribute("title", /it undoes that\. The retention leaves it for a week/);
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, "tr .state")).toEqual([]);
  // What a retention would do counts it among those that stay.
  const left = await page.evaluate(async () => {
    const answer = [{ time: "2026-12-31T10:00:00Z", before_restore: true }, { time: "2026-12-31T09:00:00Z", pinned: true }, { time: "2026-12-31T08:00:00Z" }].map((snap) => ({ ...snap, plan: "x" }));
    const real = window.api;
    window.api = async () => ({ ok: true, data: answer });
    const times = await snapshotTimes("x");
    window.api = real;
    return times.map((time) => time.pinned);
  });
  expect(left).toEqual([true, true, false]);
});

test("the snapshots of the plan that was here before are listed, each said to be of another", async ({ page }) => {
  // A plan deleted, or a machine lost, and the plan made again on the repository that was there: at first all are of the one before.
  let own = 0;
  await answerWith(page, "/api/v1/repos/*/snapshots?*", (answer) => {
    const [one] = answer.snapshots;
    const made = (n, plan, paths = one.paths) => ({ ...one, id: `${n}`.repeat(64), short_id: `${n}`.repeat(8), time: new Date(Date.UTC(2026, 11, 20 + n, 3)).toISOString(), plan, paths, pinned: false });
    answer.snapshots = [made(1, "gone0000"), made(2, "gone0000"), made(3, null, ["/srv/films"]), ...(own ? [made(4, one.plan)] : [])];
  });
  const compared = [];
  await page.route("**/api/v1/repos/*/diff?*", (route) => {
    const asked = new URL(route.request().url()).searchParams;
    compared.push([asked.get("from"), asked.get("to")].map((id) => id[0]).join(" to "));
    return route.fulfill({ json: { changes: [], statistics: {}, truncated: false } });
  });
  await logIn(page);
  await openPlan(page);
  for (own of [0, 1]) {
    await page.reload();
    const rows = page.locator("#view table.list tbody tr");
    await expect(rows).toHaveCount(3 + own);
    await expect(rows.locator(".state", { hasText: /^Of another plan$/ })).toHaveCount(3);
    await expect(rows.first().locator(".state", { hasText: "Of another plan" })).toHaveCount(own ? 0 : 1);
    await expect(page.locator("#view").getByText("3 snapshots here were not made by this plan")).toBeVisible();
    // To browse them and to restore from them is what one is here for.
    await expect(rows.last().getByRole("button", { name: "Browse" })).toBeEnabled();
    expect(await overflows(page)).toEqual([]);
    expect(await faintWords(page, "#view table.list .state")).toEqual([]);
  }
  // Each beside the one before it of its plan, or of the same folders; not the only one of others.
  const changes = page.locator("#view table.list tbody tr").getByRole("button", { name: "Changes" });
  await expect(changes).toHaveCount(2);
  const told = page.getByRole("dialog");
  for (const n of [0, 1]) {
    await changes.nth(n).click();
    // It opens once the answer is there: closed before that, it would stand over the next button.
    await expect(told).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(told).toBeHidden();
  }
  expect(compared).toEqual(["2 to 4", "1 to 2"]);
});

test("a snapshot whose file is damaged is named over the list of the others", async ({ page }) => {
  let damaged = ["1a2b3c4d"];
  await answerWith(page, "/api/v1/repos/*/snapshots?*", (answer) => {
    if (damaged.length) answer.damaged = damaged;
  });
  await logIn(page);
  await openPlan(page);
  const view = page.locator("#view");
  const told = view.locator(".banner", { hasText: "damaged" });
  await expect(told).toContainText("One snapshot is not in this list, for its file is damaged: 1a2b3c4d. The others can be restored. (QR-4060)");
  await expect(view.locator("table.list tbody tr").first().getByRole("button", { name: "Browse" })).toBeEnabled();
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, "#view .banner")).toEqual([]);
  // What to do is there where it is said.
  await told.getByRole("link", { name: "QR-4060", exact: true }).click();
  await expect(page.getByRole("dialog", { name: "QR-4060" })).toContainText("repair snapshots --forget 1a2b3c4d");
  await page.keyboard.press("Escape");
  damaged = ["1a2b3c4d", "5e6f7a8b"];
  await page.reload();
  await expect(told).toContainText("2 snapshots are not in this list, for their files are damaged: 1a2b3c4d, 5e6f7a8b.");
  damaged = [];
  await page.reload();
  await expect(view.locator("table.list tbody tr").first()).toBeVisible();
  await expect(told).toHaveCount(0);
});

test("what is said over the list of the snapshots stands apart from the list", async ({ page }) => {
  await answerWith(page, "/api/v1/repos/*/snapshots?*", (answer) => {
    const [one] = answer.snapshots;
    const other = (n, more) => ({ ...one, id: `${n}`.repeat(64), short_id: `${n}`.repeat(8), pinned: false, ...more });
    answer.damaged = ["1a2b3c4d"];
    answer.snapshots = [other(2, {}), other(3, { plan: null }), other(4, { elsewhere: true })];
  });
  await logIn(page);
  await openPlan(page);
  await expect(page.locator(".snapshot-source ~ .banner")).toHaveCount(3);
  await expect(page.locator("#view table.list tbody tr")).toHaveCount(3);
  const rooms = await page.locator(".snapshot-source").evaluate((first) => {
    const parts = [...first.parentElement.children].slice(0, 5).map((part) => part.getBoundingClientRect());
    return parts.slice(1).map((part, i) => part.top - parts[i].bottom);
  });
  expect(Math.min(...rooms)).toBeGreaterThan(8);
});

test("the buttons beside a snapshot do not touch each other", async ({ page }) => {
  await answerWith(page, "/api/v1/repos/*/snapshots?*", (answer) => {
    const [one] = answer.snapshots;
    answer.snapshots = [2, 1].map((n) => ({ ...one, id: `${n}`.repeat(64), short_id: `${n}`.repeat(8), time: new Date(Date.UTC(2026, 11, 20 + n, 3)).toISOString(), pinned: false }));
  });
  await logIn(page);
  await openPlan(page);
  const buttons = page.locator("#view table.list tbody tr").first().getByRole("button");
  await expect(buttons).toHaveText(["Pin", "Changes", "Browse"]);
  const rooms = await buttons.evaluateAll((all) => all.slice(1).map((button, i) => button.getBoundingClientRect().left - all[i].getBoundingClientRect().right));
  expect(Math.min(...rooms)).toBeGreaterThan(4);
  expect(await overflows(page)).toEqual([]);
});

test("before the snapshots of an imported repository are the plan's, it is said how many go, and which folders go with them", async ({ page }) => {
  // Three folders, each with a snapshot a night for thirty nights, as three jobs of restic make them; the plan backs up one.
  const day = (n, hour) => new Date(Date.UTC(2026, 11, 30 - n, hour)).toISOString();
  let folders = ["/srv/home", "/srv/films", "/srv/photos"];
  await answerWith(page, "/api/v1/repos/*/snapshots?*", (answer) => {
    const [one] = answer.snapshots;
    const others = folders.flatMap((folder, i) => Array.from({ length: 30 }, (_, n) => ({ ...one, id: `${i}${n}`.padStart(64, "a"), short_id: `${i}${n}`.padStart(8, "a"), time: day(n, 1 + i), paths: [folder], plan: null, pinned: false })));
    answer.snapshots = [{ ...one, time: day(-1, 1), paths: ["/srv/home"], pinned: false }, ...others];
  });
  let forget = true;
  await answerWith(page, "/api/v1/config", (config) => {
    for (const plan of config.plans) Object.assign(plan, { forget, retention: { keep_last: 0, keep_hourly: 0, keep_daily: 7, keep_weekly: 4, keep_monthly: 12, keep_yearly: 0, keep_within: "" } });
  });
  await logIn(page);
  await openPlan(page);
  const dialog = page.locator("#dialog");
  const ask = async () => {
    await page.getByRole("button", { name: "Make them the plan's" }).click();
    await expect(dialog).toBeVisible();
    return (await dialog.locator("p.muted").allTextContents()).filter((text) => text);
  };
  const said = await ask();
  // The numbers are those of restic for the same nights: the last of each day, week and month, and the oldest.
  expect(said[0]).toMatch(/^The plan's retention will count these 90 snapshots as its own/);
  expect(said[1]).toMatch(/^8\d of the 91 snapshots there are go after the next backup\.$/);
  expect(said[2]).toBe("It counts them all together, whatever folders they have, and the older ones go in time. This plan does not back up /srv/films, /srv/photos: then no backup has that any more. To keep it, leave these snapshots as they are, or pin one that has it first.");
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, "#dialog p")).toEqual([]);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  // Many folders: some are named, the others counted.
  folders = Array.from({ length: 8 }, (_, n) => `/srv/${n}`);
  await page.reload();
  expect((await ask())[2]).toContain("does not back up /srv/0, /srv/1, /srv/2, /srv/3, /srv/4 and 3 more: ");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  // A plan that keeps everything takes nothing away.
  forget = false;
  await page.reload();
  expect(await ask()).toHaveLength(1);
});

test("a key of its own goes out of the recovery kit with the plan, or with the copy, and that is said", async ({ page }) => {
  let own = true;
  await answerWith(page, "/api/v1/config", (config) => Object.assign(config.plans[0], { own_key: own }));
  await logIn(page);
  await openPlan(page);
  const dialog = page.locator("#dialog");
  const ask = async () => {
    await page.getByRole("button", { name: "More", exact: true }).first().click();
    await page.getByRole("menuitem", { name: "Delete" }).click();
    const text = await dialog.locator("p").first().textContent();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    return text;
  };
  const goes = "A key of its own opens them, which the next recovery kit will not have any more: keep the kit that has it, or show that key first and write it down.";
  expect(await ask()).toBe(`The plan goes; its backups stay in the storage, and can be brought back. ${goes}`);
  own = false;
  await page.reload();
  expect(await ask()).toBe("The plan goes; its backups stay in the storage, and can be brought back.");
  const told = await page.evaluate(() => {
    const copy = { id: "copyone1", storage: STATE.config.storages[0].id, path: "far" };
    return [true, false].map((own_key) => planChanges({ ...STATE.config.plans[0], replicas: [{ ...copy, own_key }] }, { ...STATE.config.plans[0], replicas: [] })[0].means);
  });
  expect(told.map((means) => means.endsWith(goes))).toEqual([true, false]);
  expect(told[1]).toMatch(/^The copies made so far stay in .* \/ far\. No new one is made there\.$/);
});

test("with a key of its own for each repository the kit does not bring the plans back, and that is said", async ({ page }) => {
  let own = () => true;
  await answerWith(page, "/api/v1/config", (config) => {
    const [one] = config.repos;
    config.repos = [one, { ...one, id: "another1" }].map((repo, i) => ({ ...repo, own_key: own(i) }));
  });
  await logIn(page);
  await page.goto("/#/settings/keys");
  const notice = page.locator(".banner", { hasText: "Every repository has a key of its own" });
  await expect(notice).toContainText("Keep an export of the state too (Settings, Configuration).");
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".banner")).toEqual([]);
  // One on the global key has it.
  own = (i) => i === 1;
  await page.reload();
  await expect(page.getByRole("button", { name: "Show the recovery kit" })).toBeVisible();
  await expect(notice).toHaveCount(0);
});

test("a snapshot that another machine made of the same plan says so in the list", async ({ page }) => {
  let others = 1;
  await answerWith(page, "/api/v1/repos/*/snapshots?*", (answer) => {
    const [one] = answer.snapshots;
    const more = Array.from({ length: others }, (_, i) => ({ ...one, id: `${i}`.padStart(64, "e"), short_id: `${i}`.padStart(8, "e"), elsewhere: true, pinned: i === 3 }));
    answer.snapshots = [{ ...one, id: "f".repeat(64), short_id: "ffffffff" }, ...more, one];
  });
  await answerWith(page, "/api/v1/status", (status) => {
    for (const plan of status.plans) if (plan.last && others) Object.assign(plan.last, { status: "warning", error_code: "made_elsewhere", error: "1 of the snapshots since 2026-12-28 02:00 was not made here, the last one on 2026-12-28 02:00 by a-server-with-a-long-name" });
  });
  await logIn(page);
  await openPlan(page);
  const mark = page.locator("tr").filter({ has: page.locator(".state", { hasText: "Not made here" }) });
  await expect(mark).toHaveCount(1);
  await expect(mark).toContainText("eeeeeee0");
  // Whole on a phone too, where the row is a card.
  const [row, badge] = [await mark.boundingBox(), await mark.locator(".state", { hasText: "Not made here" }).boundingBox()];
  expect(badge.x + badge.width).toBeLessThanOrEqual(row.x + row.width);
  await expect(page.locator("#view").getByText("Backed up, but another QuickRest backs up this plan too, in the same place")).toBeVisible();
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, "tr .state")).toEqual([]);
  // A copy that went on for a month: all of its own are chosen at once, those of other pages too, but for a pinned one.
  const notice = page.locator("#view .banner", { hasText: "made by another QuickRest with this plan" });
  await notice.getByRole("button", { name: "Choose it" }).click();
  await expect(page.locator(".chosen-actions")).toContainText("1 chosen");
  others = 31;
  await page.reload();
  await expect(notice).toContainText("31 snapshots here were made by another QuickRest with this plan, and the retention waits");
  await notice.getByRole("button", { name: "Choose them" }).click();
  await expect(page.locator(".chosen-actions")).toContainText(/30 chosen · \d+ on other pages/);
  await expect(page.getByRole("button", { name: "Delete the chosen snapshots" })).toBeEnabled();
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, "#view .banner")).toEqual([]);
  others = 0;
  await page.reload();
  await expect(page.locator("tr", { hasText: "ffffffff" })).toBeVisible();
  await expect(mark).toHaveCount(0);
  await expect(notice).toHaveCount(0);
});

test("a folder without files is said when it is counted, and so is that none is there to be backed up", async ({ page }) => {
  const folder = (at, files, more = {}) => ({ path: at, files, dirs: 1, others: 0, bytes: files, apart: [], ...more });
  let truncated = false;
  let silent = [];
  await page.route("**/api/v1/plans/dry-run", (route) => route.fulfill({ json: { files: 3, dirs: 2, others: 0, bytes: 3, missing: [], silent, errors: 0, unreadable: [], truncated,
    folders: [folder("/srv/a", 3), folder("/srv/hmoe", 0), folder("/srv/a/in", 0, { inside: "/srv/a" })] } }));
  await logIn(page);
  await page.goto("/#/plans/new");
  const folders = page.getByLabel("What to back up");
  const box = page.locator(".folder-count");
  await folders.fill("/srv/a\n/srv/hmoe\n/srv/a/in");
  await expect(box.locator(".banner")).toHaveText("There is no file in /srv/hmoe. Is it the right folder, and is what should be there mounted?");
  // One that the count did not come to is not without files.
  truncated = true;
  await folders.fill("/srv/a\n/srv/hmoe");
  await expect(box.locator(".banner")).toContainText("The count was stopped");
  await expect(box.locator(".banner")).toHaveCount(1);
  // One on a share whose server is off is not counted, and that is said.
  [truncated, silent] = [false, ["/mnt/nas/photos"]];
  await folders.fill("/srv/a\n/mnt/nas/photos\n/srv/a/in");
  await expect(box.locator(".banner", { hasText: "do not answer" })).toHaveText("Not counted, since they do not answer: /mnt/nas/photos. The server of the share that they are on is off, perhaps: a backup would leave them out.");
  // Nothing was mounted: under the folders, and in the tree of them.
  await answerWith(page, "/api/v1/status", (status) => (status.checks = [{ code: "roots_missing", params: { folders: "/source" } }]));
  await page.route("**/api/v1/browse**", (route) => route.fulfill({ json: { path: "", folders: [], files: [], truncated: false } }));
  await page.goto("/#/");
  await page.reload();
  await page.goto("/#/plans/new");
  const said = "There is nothing to back up yet: /source is not there. In a container, mount the folders to back up in it, as /home:/source/home:ro.";
  await expect(page.locator("#view").getByText(said)).toBeVisible();
  await page.getByRole("button", { name: "Choose in the folders" }).click();
  await expect(page.getByRole("dialog").getByText(said)).toBeVisible();
  expect(await overflows(page)).toEqual([]);
});

test("the repositories among the folders of a plan are told, and those of others can be left out", async ({ page }) => {
  let held = [];
  await answerWith(page, "/api/v1/config", (config) => {
    const [plan] = config.plans;
    config.plans.push({ ...plan, id: "photosxx", name: "Photos", replicas: [] });
    held = [{ path: "/srv/repos/documents", plan: plan.id, left_out: true }, { path: "/srv/repos/[p]hotos", plan: "photosxx", left_out: false }];
    plan.repositories = held;
  });
  const asked = [];
  await page.route("**/api/v1/plans/dry-run", (route) => {
    const body = route.request().postDataJSON();
    asked.push(body);
    const left = held.filter((repo) => repo.left_out || !body.excludes.length);
    return route.fulfill({ json: { files: 3, dirs: 1, others: 0, bytes: 9, folders: [{ path: "/srv", files: 3, dirs: 1, others: 0, bytes: 9, inside: "", apart: [] }], missing: [], links: [], repositories: left, made_up: ["/srv/proc", "/srv/sys", "/srv/a/sys", "/srv/b/sys", "/srv/c/sys", "/srv/d/sys"], other_disks: ["/srv/home", "/srv/nas"], errors: 0, unreadable: [], truncated: false } });
  });
  await logIn(page);
  await openPlan(page);
  await expect(page.locator(".fact-note").first()).toContainText("Its own repository left out · With the repositories of Photos");
  expect(await overflows(page)).toEqual([]);
  await page.locator(".fact").first().getByRole("button", { name: "Change" }).click();
  const panel = page.getByRole("dialog");
  await panel.getByRole("button", { name: "Count" }).click();
  await expect(panel).toContainText("Not backed up, since it would grow by itself at each backup: /srv/repos/documents");
  await expect(panel).toContainText("Left out by itself: /srv/proc, /srv/sys, /srv/a/sys, /srv/b/sys, /srv/c/sys, and 1 more. The system makes up what is there");
  await expect(panel.locator(".banner")).toContainText(["Not backed up, since the plan stays on the same disk: /srv/home, /srv/nas. Each is another disk, a share, or a subvolume of its own."]);
  const others = panel.locator(".banner", { hasText: "The backups of other plans are in these folders, and are backed up once more: Photos" });
  expect(await faintWords(page, ".count-row, .banner")).toEqual([]);
  await others.getByRole("button", { name: "Leave them out" }).click();
  await expect(panel.getByLabel("Leave out, by pattern", { exact: true })).toHaveValue("/srv/repos/\\[p]hotos");
  await panel.getByRole("button", { name: "Count" }).click();
  await expect(panel).toContainText("Not backed up, since it would grow by itself");
  await expect(others).toHaveCount(0);
  expect(asked.map((body) => body.excludes.length)).toEqual([0, 1]);
  expect(asked[0].id).toMatch(/^[a-z0-9]{8}$/);
  // What is only told of a plan is not sent back with it.
  let saved = null;
  await page.route("**/api/v1/plans/*", (route) => {
    if (route.request().method() !== "PUT") return route.fallback();
    saved = route.request().postDataJSON();
    return route.fulfill({ status: 400, json: { error: "invalid_config", problems: [] } });
  });
  await panel.getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() => saved && saved.excludes).toEqual(["/srv/repos/\\[p]hotos"]);
  expect(Object.keys(saved)).not.toContain("repositories");
});

test("snapshots deleted here are said to stay in the copies", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => {
    const [plan] = config.plans;
    const main = config.repos.find((repo) => repo.id === plan.id);
    config.repos.push({ ...main, id: "copycopy", name: "Documents → Cloud" });
  });
  await logIn(page);
  await openPlan(page);
  await page.locator("#view input[type=checkbox]").first().check();
  await page.getByRole("button", { name: "Delete the chosen snapshots" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Delete this snapshot? This cannot be undone.");
  await expect(dialog).toContainText("The copies of this plan keep them: Documents → Cloud. To leave none, delete them there too.");
  expect(await overflows(page)).toEqual([]);
  await dialog.getByRole("button", { name: "Cancel" }).click();
});

test("the key of a repository that is not here is asked for", async ({ page }) => {
  let missing = true;
  await answerWith(page, "/api/v1/config", (config) => {
    const repo = config.repos.find((one) => one.name === "Documents");
    if (missing) Object.assign(repo, { own_key: true, password_set: false });
  });
  let sent = null;
  await page.route("**/api/v1/repos/*/key", (route) => {
    sent = route.request().postDataJSON();
    missing = sent.new !== "the-key-of-the-kit";
    const repo = new URL(route.request().url()).pathname.split("/")[4];
    return route.fulfill({ json: { generated: false, repos: [{ repo, ok: !missing, code: missing ? "repo_wrong_password" : "" }] } });
  });
  await logIn(page);
  const words = "The key of Documents is not here: until it is entered nothing is backed up there, nor can be restored.";
  await expect(page.locator("#banners .banner", { hasText: words }).getByRole("button", { name: "Enter the key" })).toBeVisible();
  await openPlan(page);
  const said = page.locator(".plan-error", { hasText: words });
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".plan-error")).toEqual([]);
  // So is the choice of the repository itself, where there would be a key to change.
  await page.getByRole("tab", { name: "Repositories" }).click();
  await page.locator("#view").getByRole("button", { name: "More", exact: true }).last().click();
  await expect(page.getByRole("menuitem", { name: "Enter the key" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "Change the key" })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await said.getByRole("button", { name: "Enter the key" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("it is in the recovery kit");
  const enter = dialog.getByRole("button", { name: "Enter the key" });
  await enter.click();
  await expect(dialog.getByRole("alert")).toHaveText("Enter the key.");
  expect(sent).toBeNull();
  await dialog.getByLabel("Its key").fill("another-key-altogether");
  await enter.click();
  await expect(dialog.getByRole("alert")).toHaveText("Wrong encryption key. (QR-4003)");
  await dialog.getByLabel("Its key").fill("the-key-of-the-kit");
  await enter.click();
  await expect(dialog).toBeHidden();
  expect(sent).toEqual({ use_global: false, new: "the-key-of-the-kit" });
  await expect(page.locator("#toasts").getByText("The key opens Documents, and is saved.")).toBeVisible();
  await expect(said).toHaveCount(0);
});

test("a folder of a container that a backup does not get to is not told as backed up", async ({ page }) => {
  // The volumes are on a disk of their own; one folder of a saved plan is a link, another leads elsewhere.
  await someContainers(page, (told) => {
    for (const { folders } of told.containers) for (const folder of folders) folder.filesystem = folder.path.startsWith("/srv/volumes/") ? "/srv/volumes" : "/";
    told.leads = { "/srv/link": "", "/srv/apps": "/srv/volumes" };
  });
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  const paths = view.getByLabel("What to back up");
  await paths.fill("/srv");
  await view.getByRole("radio", { name: "Containers", exact: true }).click();
  await view.getByRole("checkbox", { name: /^wiki / }).check();
  const row = view.locator(".container-row", { has: page.getByText("wiki", { exact: true }) });
  const loose = row.locator(".container-loose");
  const volume = row.getByRole("button", { name: "unnamed volume (/inside)" });
  // Under a folder of the plan: nothing more to take, until the plan stays on one disk.
  await expect(paths).toHaveValue("/srv");
  await expect(loose).toBeHidden();
  await page.locator("summary", { hasText: "Filters" }).click();
  await view.getByText("Stay on the same disk", { exact: true }).click();
  await expect(loose).toContainText("Not backed up: /srv/volumes/abc/_data");
  await expect(volume).toHaveAttribute("aria-pressed", "false");
  expect(await overflows(page)).toEqual([]);
  await loose.getByRole("button", { name: "Back it up too" }).click();
  await expect(paths).toHaveValue("/srv\n/srv/volumes/abc/_data");
  await expect(loose).toBeHidden();
  await expect(volume).toHaveAttribute("aria-pressed", "true");
  // From the top of its disk it gets there; a link gets nowhere, one halfway where it leads.
  for (const [written, told] of [["/srv/volumes", true], ["/srv/link", false], ["/srv/apps", true]]) {
    await paths.fill(`${written}\n/srv/shop/config`);
    if (told) await expect(loose).toBeHidden();
    else await expect(loose).toContainText("Not backed up: /srv/volumes/abc/_data");
  }
});

test("the database of a container is backed up by its dump, filled in by itself", async ({ page }) => {
  await someContainers(page);
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  await view.getByRole("radio", { name: "Containers", exact: true }).click();
  const row = (name) => view.locator(".container-row", { has: page.getByText(name, { exact: true }) });
  // Offered while there is no folder to back up: a plan is of files or of a dump.
  await view.getByRole("checkbox", { name: /^wiki / }).check();
  await expect(row("ledger").getByRole("button", { name: "Back up its dump" })).toBeHidden();
  await view.getByRole("checkbox", { name: /^wiki / }).uncheck();
  // One of a project chosen alone brings nothing, not even the file the project was made from.
  await view.getByRole("checkbox", { name: /^shop-db-1 / }).check();
  await expect(view.getByLabel("What to back up")).toHaveValue("");
  await expect(row("shop-db-1").getByRole("button", { name: "Back up its dump" })).toBeVisible();
  await view.getByRole("checkbox", { name: /^shop-db-1 / }).uncheck();
  // One that keeps something besides brings that, and not the files of its database.
  await view.getByRole("checkbox", { name: /^ledger / }).check();
  await expect(view.getByLabel("What to back up")).toHaveValue("/srv/ledger/my.cnf");
  await view.getByRole("checkbox", { name: /^ledger / }).uncheck();
  await row("ledger").getByRole("button", { name: "Back up its dump" }).click();
  await expect(view.getByRole("radio", { name: "A database", exact: true })).toHaveAttribute("aria-checked", "true");
  for (const name of ["MariaDB", "Docker"]) await expect(view.getByRole("radio", { name, exact: true })).toHaveAttribute("aria-checked", "true");
  const container = view.getByLabel("Container", { exact: true });
  await expect(container).toHaveValue("ledger");
  await expect(view.locator('[data-field="database.user"] input')).toHaveValue("root");
  // Its password has to be typed: where it goes is in sight.
  await expect(view.locator('[data-field="db_password"] input')).toBeVisible();
  await expect(view.locator('[data-field="db_password"]')).toContainText("ledger needs it, and was given it as MARIADB_ROOT_PASSWORD.");
  await expect(page.locator('[data-field="name"] input')).toHaveValue("Ledger");
  await expect.poll(async () => (await outline(page)).What).toContain("MariaDB every database in ledger");
  expect(await overflows(page)).toEqual([]);
  // Another of the databases there are, with a click; one that is typed is known too.
  await view.getByRole("button", { name: /^shop-db-1/ }).click();
  await expect(container).toHaveValue("shop-db-1");
  await expect(view.getByRole("radio", { name: "PostgreSQL", exact: true })).toHaveAttribute("aria-checked", "true");
  await expect(view.getByText(/was given it as/)).toBeHidden();
  await container.fill("ledger");
  await expect(view.getByRole("button", { name: /^ledger/ })).toHaveAttribute("aria-pressed", "true");
  // Back to the containers: none is chosen, and nothing was lost.
  await view.getByRole("radio", { name: "Containers", exact: true }).click();
  await expect(row("ledger").getByRole("button", { name: "Back up its dump" })).toBeVisible();
});

test("the page of a plan says what its containers keep that no plan backs up, and plans a dump", async ({ page }) => {
  const gaps = [
    { container: "docker:shop-app-1", code: "folder", what: "/mnt/photos" },
    { container: "docker:shop-db-1", code: "dump", what: "postgresql" },
    { container: "docker:old/*", code: "gone", what: "" },
    { container: "podman:", code: "silent", what: "nobody answers at its socket" },
  ];
  let own = "";
  const state = await someContainers(page, (told) => (told.uncovered = { [own]: gaps }));
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
    const [plan] = config.plans;
    own = plan.id;
    Object.assign(plan, { containers: ["docker:shop/*", "docker:old/*", "podman:pod"], paths: ["/srv/shop/config"], excludes: ["*.iso"], hooks: { ...plan.hooks, before: "x" }, schedule: "15 4 * * 1" });
  });
  await logIn(page);
  await openPlan(page);
  const what = page.locator(".fact").first();
  await expect(what).toContainText("Containers shop, old, pod");
  await expect(what).toContainText("/srv/shop/config");
  await expect(what.locator(".uncovered-line > span")).toHaveText([
    "shop-app-1 keeps data in /mnt/photos, and no plan backs it up.",
    "shop-db-1 runs a database (PostgreSQL), and no plan makes its dump.",
    "Docker has no container of old any more: what they kept is backed up as long as it is there.",
    "Podman did not tell its containers, so nobody knows whether they keep something else: nobody answers at its socket",
  ]);
  expect(await overflows(page)).toEqual([]);

  // Opened to be changed, it is on its containers; what is not there any more can be taken out.
  await what.getByRole("button", { name: "Change" }).click();
  const panel = page.locator("#panel");
  await expect(panel.getByRole("radio", { name: "Containers", exact: true })).toHaveAttribute("aria-checked", "true");
  await expect(panel.locator(".container-row").first()).toBeVisible();
  await expect(panel.getByRole("button", { name: "old is not there any more" })).toBeVisible();
  await panel.getByRole("button", { name: "pod, not told now" }).click();
  await expect(panel.getByRole("button", { name: "pod, not told now" })).toBeHidden();
  await openList(panel);
  await expect(panel.locator(".outline-row .badge:not([hidden])")).toHaveText("Changed");
  await panel.getByRole("button", { name: "One change to save" }).click();
  await expect(page.locator("#dialog .changes")).toContainText("Containers");
  await expect(page.locator("#dialog .changes del")).toHaveText("shop, old, pod");
  await expect(page.locator("#dialog .changes ins")).toHaveText("shop, old");
  await page.locator("#dialog").getByRole("button", { name: "Keep editing" }).click();
  await panel.getByRole("button", { name: "Cancel" }).click();
  await page.getByRole("button", { name: "Discard" }).click();

  // The dump, with the choices of this plan that are not about files.
  await what.getByRole("button", { name: "Plan its dump" }).click();
  await expect(page.getByRole("heading", { name: "New plan", level: 1 })).toBeVisible();
  await expect(page.locator(".plan-editor > .banner")).toHaveText("The dump of shop-db-1, stored, scheduled and kept as in Documents. Change what differs, and save.");
  await expect(page.locator('[data-field="name"] input')).toHaveValue("Shop-db-1");
  await expect.poll(async () => (await outline(page)).What).toContain("PostgreSQL every database in shop-db-1");
  expect((await outline(page)).When).toContain("Monday");
  expect((await outline(page)).Advanced).toBe("The defaults");
  expect(state.asked).toBe(2);
  // Nothing was written: left without a question. And that was once: the same plan duplicated after
  // it is the plan, with its containers.
  await openPlan(page);
  await page.getByRole("button", { name: "More", exact: true }).first().click();
  await page.getByRole("menuitem", { name: "Duplicate", exact: true }).click();
  await expect(page.locator(".plan-editor > .banner")).toContainText("A new plan with the choices of Documents");
  await expect.poll(async () => (await outline(page)).What).toContain("Containers shop, old, pod");
  // Who may not change it reads the names, and asks for nothing.
  await answerWith(page, "/api/v1/auth", (auth) => (auth.roles = ["viewer"]));
  const before = state.asked;
  await page.goto("/#/plans");
  await page.reload();
  await openPlan(page);
  await expect(what).toContainText("Containers shop, old, pod");
  await expect(what.locator(".uncovered-line")).toHaveCount(0);
  expect(state.asked).toBe(before);
});

test("where no container is told, the page says why and what to do", async ({ page }) => {
  let told = {};
  await someContainers(page, (answer) => Object.assign(answer, { containers: [] }, told));
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  const runtimes = (docker, podman, text = "") => ({ docker: { state: docker, text }, podman: { state: podman, text } });
  const said = view.locator('[data-field="containers"]');
  let first = true;
  for (const [answer, words, command] of [
    [{ runtimes: runtimes("none", "none") }, "Neither Docker nor Podman is on this machine. QuickRest lists the containers of the machine it runs on: to back up those of another one, install it there."],
    [{ runtimes: runtimes("none", "none"), inside: true }, "QuickRest runs in a container itself, and was not given the socket of Docker or Podman."],
    [{ runtimes: runtimes("unset", "unset") }, "Root wants neither Docker nor Podman asked for their containers (DOCKER_SOCKET, PODMAN_SOCKET)."],
    [{ runtimes: runtimes("off", "none") }, "Docker is on this machine and does not answer: is it running?"],
    [{ runtimes: runtimes("denied", "none") }, "QuickRest may not open the socket of Docker."],
    [{ runtimes: runtimes("silent", "none", "it did not answer in 10 seconds") }, "Docker did not tell its containers: it did not answer in 10 seconds"],
    [{ runtimes: runtimes("none", "off") }, "Podman is on this machine, and does not listen.", "sudo systemctl enable --now podman.socket"],
    [{ runtimes: runtimes("ok", "off") }, "There is no container on this machine.", "sudo systemctl enable --now podman.socket"],
    [{ runtimes: runtimes("ok", "none") }, "There is no container on this machine."],
  ]) {
    told = answer;
    if (first) await view.getByRole("radio", { name: "Containers", exact: true }).click();
    else await said.getByRole("button", { name: "Read again" }).click();
    first = false;
    await expect(said).toContainText(words);
    if (command) await expect(said.locator("pre")).toHaveText(command);
    else await expect(said.locator("pre")).toHaveCount(0);
    expect(await overflows(page), words).toEqual([]);
  }
  // One whose folders are in another machine, as with Docker Desktop.
  const folder = { path: "/var/lib/docker/volumes/x/_data", volume: "x", inside: "/x", holds: "data", problem: "missing", plans: [] };
  told = { runtimes: runtimes("ok", "none"), containers: [{ runtime: "docker", name: "far", project: "", image: "x", state: "running", database: null, folders: [folder] }] };
  await said.getByRole("button", { name: "Read again" }).click();
  await expect(said).toContainText("Not on this machine, where they are said to be: /var/lib/docker/volumes/x/_data. Docker Desktop keeps its volumes in a virtual machine of its own.");
  await said.getByRole("checkbox", { name: /^far / }).check();
  await expect(said.getByRole("button", { name: "x", exact: true })).toBeDisabled();
  // An answer that is none.
  await page.route("**/api/v1/containers", (route) => route.fulfill({ status: 500, json: { error: "internal_error" } }));
  await said.getByRole("button", { name: "Read again" }).click();
  await expect(said.locator(".error")).toBeVisible();
  await expect(said.locator(".container-row")).toHaveCount(0);
});

test("among many containers one is found by its name, its image or its project", async ({ page }) => {
  await someContainers(page, (told) => {
    const [app] = told.containers;
    for (let n = 1; n < 12; n += 1) told.containers.unshift({ ...app, name: `media-${n}`, project: "media", image: `site/player-${n}:latest` });
  });
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  await view.getByRole("radio", { name: "Containers", exact: true }).click();
  const seen = view.locator(".container-row:visible strong");
  await expect(seen).toHaveCount(15);
  const search = view.getByRole("searchbox", { name: "Find a container" });
  for (const [words, names] of [["wiki", ["wiki"]], ["POSTGRES", ["shop-db-1"]], ["player-11", ["media-11"]], ["shop", ["shop-app-1", "shop-db-1"]]]) {
    await search.fill(words);
    await expect(seen).toHaveText(names);
  }
  // Only the projects that have one of them.
  await expect(view.locator(".container-group:visible")).toHaveCount(1);
  await search.fill("nothing of the sort");
  await expect(seen).toHaveCount(0);
  await expect(view.getByText("No container has that name.")).toBeVisible();
  await search.fill("");
  await expect(seen).toHaveCount(15);
  expect(await overflows(page)).toEqual([]);
});

test("every part of the plan editor stays in the screen, in the page and in the panel", async ({ page }) => {
  // All of it shown: every option, a long folder, two copies, the kinds of source.
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
    config.hooks = ["a-program-with-a-rather-long-name-to-run-before-the-backup.sh"];
    config.roots.backup = ["/home", "/etc", LONG_ROOT];
    config.storages.push({ ...config.storages[0], id: "cloudsto", name: "A cloud with a long name of its own", kind: "rclone", rclone_type: "s3", first_folder: "bucket" });
    const copy = { storage: "cloudsto", path: "a/folder/with/a/rather/long/path/in/the/storage" };
    Object.assign(config.plans[0], { paths: [LONG_ROOT, "/etc"], replicas: [{ id: "copyone1", ...copy }, { id: "copytwo2", ...copy }], tags: ["family"], hooks: { ...config.plans[0].hooks, before: config.hooks[0] } });
  });
  // Buckets with long names, none of them that of the copies.
  await page.route("**/api/v1/storages/cloudsto/folders?path=", (route) => route.fulfill({ json: { path: "", folders: Array.from({ length: 12 }, (_, n) => `${n}-a-bucket-whose-name-is-as-long-as-the-name-of-a-bucket-may-be`), truncated: false, repo: false } }));
  // Containers with long names, that keep something outside the roots.
  await page.route("**/api/v1/containers", (route) => {
    const long = "a-container-with-a-name-longer-than-the-screen-of-a-phone-is-wide";
    const folder = (path, volume, problem) => ({ path, volume, inside: "/inside", holds: "data", problem, plans: [] });
    const one = (name, project, database) => ({ runtime: "docker", name, project, image: `registry.example.com/${long}/image:1.2.3-with-a-long-tag`, state: "exited", database, folders: [folder(LONG_ROOT, null, ""), folder(`/var/lib/docker/volumes/${long}/_data`, long, "outside"), folder(`/mnt/${long}/${long}`, null, "unseen")] });
    const database = { kind: "postgresql", user: "x", password: "", plans: [] };
    return route.fulfill({ json: { inside: true, runtimes: { docker: { state: "ok", text: "" }, podman: { state: "off", text: "" } }, containers: [one(`${long}-1`, long, null), one(`${long}-2`, "", database)], uncovered: {} } });
  });
  /** What sticks out of the editor on either side, but for what scrolls or is cut on purpose. */
  const outside = (editor) => editor.evaluate((node) => [...node.querySelectorAll(".plan-outline, .plan-outline *, .plan-part, .plan-part *")].filter((one) => {
    const [at, box] = [one.getBoundingClientRect(), one.closest(".plan-outline, .plan-part").getBoundingClientRect()];
    return at.width && one.checkVisibility() && !one.closest(".visually-hidden, .toggle input, .timeline-strip") && (at.left < box.left - 5 || at.right > box.right + 5);
  }).map((one) => `${one.tagName}.${one.className} of ${one.closest(".plan-part") ? "a part" : "the list"}`));
  await logIn(page);
  const { width, height } = page.viewportSize();
  for (const where of ["page", "panel"]) {
    if (where === "page") {
      await page.goto("/#/plans/new");
    } else {
      await openPlan(page);
      await page.getByRole("button", { name: "Edit", exact: true }).first().click();
    }
    const editor = page.locator(where === "page" ? "#view" : "#panel");
    // The narrowest phone, or a window made smaller, besides the size of this project.
    for (const wide of width < 640 ? [320, width] : [820, 1024, width]) {
      await page.setViewportSize({ width: wide, height });
      for (const name of ["What", "Where", "When", "Retention", "Maintenance", "Advanced"]) {
        await openPart(editor, name);
        expect(await overflows(page), `${name}, ${where}, ${wide}`).toEqual([]);
        expect(await outside(editor), `${name}, ${where}, ${wide}`).toEqual([]);
      }
    }
    await openPart(editor, "What");
    for (const source of ["Containers", "A storage", "A database", "This machine"]) {
      await editor.getByRole("radio", { name: source, exact: true }).click();
      if (source === "Containers") for (const box of await editor.locator(".container-head input").all()) await box.check();
      expect(await outside(editor), `${source}, ${where}`).toEqual([]);
    }
    await openList(editor);
    expect(await outside(editor), `the list, ${where}`).toEqual([]);
    expect(await overflows(page), `the list, ${where}`).toEqual([]);
    if (where === "page") {
      await openPart(editor, "What");
      await editor.getByLabel("What to back up").fill("/etc");
      await leaveHalfWritten(page, "/#/plans");
    }
  }
});

/** The words under root that stand out too little from what is behind them: less than 4.5 to 1. */
function faintWords(page, root) {
  return page.evaluate((selector) => {
    const pen = document.createElement("canvas").getContext("2d", { willReadFrequently: true });
    const color = (css) => {
      pen.clearRect(0, 0, 1, 1);
      pen.fillStyle = css;
      pen.fillRect(0, 0, 1, 1);
      return [...pen.getImageData(0, 0, 1, 1).data];
    };
    const light = (rgb) => {
      const [r, g, b] = rgb.map((value) => (value / 255 <= 0.03928 ? value / 255 / 12.92 : ((value / 255 + 0.055) / 1.055) ** 2.4));
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    const faint = [];
    const box = document.querySelector(selector);
    const words = document.createTreeWalker(box, NodeFilter.SHOW_TEXT);
    while (words.nextNode()) {
      const text = words.currentNode.textContent.trim();
      const node = words.currentNode.parentElement;
      if (!text || !node.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true }) || node.closest(":disabled, [aria-disabled=true]")) continue;
      // What is behind it, down to the first that lets nothing through: a tint is one more layer.
      const layers = [];
      for (let up = node; up; up = up.parentElement) {
        layers.push(color(getComputedStyle(up).backgroundColor));
        if (layers.at(-1)[3] === 255) break;
      }
      const ground = layers.reduceRight((under, [r, g, b, a]) => [r, g, b].map((value, i) => (value * a) / 255 + under[i] * (1 - a / 255)), [255, 255, 255]);
      let whole = 1;
      for (let up = node; up !== box; up = up.parentElement) whole *= Number(getComputedStyle(up).opacity);
      const ink = color(getComputedStyle(node).color).map((value, i) => value * whole + ground[i] * (1 - whole));
      const [high, low] = [light(ink.slice(0, 3)), light(ground.slice(0, 3))].sort((a, b) => b - a);
      if ((high + 0.05) / (low + 0.05) < 4.5) faint.push(`${text.slice(0, 40)}: ${((high + 0.05) / (low + 0.05)).toFixed(2)}`);
    }
    return faint;
  }, root);
}

test("every word of the plan editor reads on what is behind it, and of what changes in a plan", async ({ page }) => {
  await someContainers(page);
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
    config.roots.backup = ["/home", "/srv"];
    config.storages.push({ ...config.storages[0], id: "nasnasna", name: "NAS" });
  });
  await page.route("**/api/v1/plans/dry-run", (route) => route.fulfill({ json: { files: 9, bytes: 9e9, missing: ["/srv/gone"], errors: 0, unreadable: [], truncated: true,
    folders: [{ path: "/home", files: 9, bytes: 9e9, apart: [{ names: ["caches"], files: 2, bytes: 5e9 }, { names: ["trash"], files: 2, bytes: 1e9 }] }] } }));
  // The storage would be lost with the files, and is too small for them.
  await answerWith(page, "/api/v1/dashboard*", (board) => {
    board.space = Object.fromEntries(Object.keys(board.sizes).map((id) => [id, { total: 1e10, free: 1e9, at: 1 }]));
  });
  await page.route("**/api/v1/plans/same-disk", async (route) => {
    const { storages } = await page.evaluate(() => ({ storages: STATE.config.storages.map((storage) => storage.id) }));
    return route.fulfill({ json: { offsite: false, storages: Object.fromEntries(storages.map((id) => [id, { same: "disk", folders: ["/home"], unknown: [] }])) } });
  });
  await logIn(page);
  await page.goto("/#/plans/new");
  const view = page.locator("#view");
  const words = async (root, when) => expect(await faintWords(page, root), when).toEqual([]);
  // Nothing chosen, then saved so, then chosen and counted, with something left out.
  await openList(view);
  await words("#view", "nothing chosen");
  await view.getByRole("button", { name: "Save", exact: true }).click();
  await words("#view", "what is missing");
  await view.getByRole("button", { name: "Home folders" }).click();
  await expect(view.locator(".folder-count .total")).toBeVisible();
  await view.locator(".chip", { hasText: "Caches" }).click();
  await expect(view.locator(".chip.on", { hasText: "Caches" })).toBeVisible();
  await expect.poll(async () => (await outline(page)).Where).toContain("Same disk as the files");
  // A button changes color in a moment: once it has.
  await page.waitForTimeout(400);
  for (const name of ["What", "Where", "When", "Retention", "Maintenance", "Advanced"]) {
    await openPart(view, name);
    if (name === "Where") await expect(view.getByText(/they may not fit/)).toBeVisible();
    await words("#view", name);
  }
  // The containers: chosen or not, with a folder left out and one that cannot be backed up.
  await openPart(view, "What");
  await view.getByRole("radio", { name: "Containers", exact: true }).click();
  await words("#view", "the containers");
  await view.getByRole("checkbox", { name: /^shop / }).check();
  await view.getByRole("button", { name: "/srv/shop/config" }).click();
  await page.mouse.move(0, 0);
  await page.waitForTimeout(400);
  await words("#view", "the containers chosen");
  // On a phone the list, with what it warns of, is another screen.
  await openList(view);
  await words("#view", "a part warned of");
  await leaveHalfWritten(page, "/#/plans");
  await openPlan(page);
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  const panel = page.locator("#panel");
  await openPart(panel, "Where");
  await panel.getByRole("radio", { name: "NAS", exact: true }).check();
  await openList(panel);
  await expect(panel.locator(".outline-row .badge:not([hidden])")).toHaveText("Changed");
  await words("#panel", "a part changed");
  await panel.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.locator("#dialog .changes")).toBeVisible();
  await expect.poll(() => page.locator("#dialog").evaluate((node) => getComputedStyle(node).opacity)).toBe("1");
  await words("#dialog", "what changes");
});

test("a part that basic mode leaves out is asked for: the list says where it is", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "basic";
  });
  await logIn(page);
  await openPlan(page);
  await page.evaluate(() => editPlanPanel(STATE.config.plans[0], "checks"));
  const panel = page.locator("#panel");
  await expect(panel.getByRole("button", { name: /^What/ })).toBeVisible();
  await expect(panel.getByRole("button", { name: /^Maintenance/ })).toHaveCount(0);
  await expect(panel.getByText("Maintenance, retries, hooks, tags and the rarer filters are in advanced mode")).toBeVisible();
  // One that it has opens at once.
  await page.evaluate(() => editPlanPanel(STATE.config.plans[0], "when"));
  await expect(panel.getByRole("heading", { name: "When", level: 2 })).toBeVisible();
  await expect(panel.getByRole("radio", { name: "Every day", exact: true })).toBeVisible();
});

test("the folded parts of a plan say what is set in them", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
    config.hooks = ["dump.sh"];
    Object.assign(config.plans[0], { tags: ["family", "yearly"], healthcheck_set: true, hooks: { ...config.plans[0].hooks, before: "dump.sh" }, excludes: ["*.iso", "**/.cache"], exclude_larger_than: "2G", pack_size: 0 });
  });
  await logIn(page);
  await openPlan(page);
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  const panel = page.locator("#panel");
  await expect.poll(async () => (await outline(page)).Advanced).toBe("Outside monitoring, Commands before and after, Tags");
  await openPart(panel, "Advanced");
  const folded = (title) => panel.locator("summary", { hasText: title });
  await expect(folded("Tags")).toHaveText("Tagsfamily, yearly");
  await expect(folded("Outside monitoring")).toHaveText("Outside monitoringOn");
  await expect(folded("Commands before and after")).toHaveText("Commands before and afterBefore the backup: dump.sh");
  // Nothing set: what it is for. It follows what is chosen in it.
  await expect(folded("Repository")).toHaveText("RepositoryHow restic writes the repository on the storage.");
  await folded("Repository").click();
  await panel.getByLabel("Pack size").selectOption("64");
  await expect(folded("Repository")).toHaveText("Repositorypacks of 64 MiB");
  await folded("Tags").click();
  await panel.getByLabel("Tags", { exact: true }).fill("");
  await expect(folded("Tags")).toHaveText("TagsLabels added to every snapshot of this plan.");
  await openPart(panel, "What");
  await expect(folded("Filters")).toHaveText("Filters2 patterns left out · nothing larger than 2G");
  expect(await overflows(page)).toEqual([]);
});

test("what a change to a plan leaves behind is said before it is saved", async ({ page }) => {
  // The server answers in the core's place: nothing is saved.
  const sent = [];
  await answerWith(page, "/api/v1/config", (config) => {
    config.storages.push({ ...config.storages[0], id: "nasnasna", name: "NAS" });
    Object.assign(config.plans[0], { paths: ["/srv/docs", "/srv/old"] });
  });
  await page.route(/\/api\/v1\/plans\/[a-z0-9]{8}$/, (route) => {
    sent.push(route.request().postDataJSON());
    return route.fulfill({ status: 400, json: { error: "invalid_config", problems: [] } });
  });
  await logIn(page);
  await openPlan(page);
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  const panel = page.locator("#panel");
  const dialog = page.locator("#dialog");
  const save = panel.getByRole("button", { name: "Save", exact: true });
  // Nothing taken away: saved at once.
  await openList(panel);
  await panel.locator('[data-field="name"] input').fill("Papers");
  await expect(panel.getByRole("button", { name: "One change to save" })).toBeVisible();
  await save.click();
  await expect.poll(() => sent.length).toBe(1);
  // To another storage, with a folder less: said, and nothing sent until it is confirmed.
  await openPart(panel, "Where");
  await panel.getByRole("radio", { name: "NAS", exact: true }).check();
  await openPart(panel, "What");
  await panel.getByLabel("What to back up").fill("/srv/docs\n/srv/new");
  await openList(panel);
  await expect.poll(() => outline(page)).toMatchObject({ What: "Changed | /srv/docs, /srv/new", Where: /^Changed \| NAS \/ Documents/, When: "Every day at 03:00 AM" });
  await save.click();
  await expect(dialog.getByRole("heading", { name: "3 changes to Documents" })).toBeVisible();
  const lines = dialog.locator(".changes > li");
  await expect(lines).toHaveCount(3);
  await expect(lines.nth(0)).toHaveText("NameDocumentsPapers");
  await expect(lines.nth(1)).toHaveText("What to back up/srv/old/srv/newThe snapshots that hold it keep it. New ones will not have it.");
  await expect(lines.nth(2)).toContainText("The snapshots made so far stay in Local folder / Documents, and this plan no longer shows or cleans them.");
  expect(await overflows(page)).toEqual([]);
  await dialog.getByRole("button", { name: "Keep editing" }).click();
  await expect(dialog).toBeHidden();
  expect(sent).toHaveLength(1);
  // Looked at from the list, and saved from there: not asked twice.
  await panel.getByRole("button", { name: "3 changes to save" }).click();
  await dialog.getByRole("button", { name: "Save the changes" }).click();
  await expect.poll(() => sent.length).toBe(2);
  await expect(dialog).toBeHidden();
  expect(sent[1]).toMatchObject({ name: "Papers", storage: "nasnasna", paths: ["/srv/docs", "/srv/new"] });
});

test("with the storage of a plan lost the page says how a copy takes its place", async ({ page }) => {
  // The plan's own repository is not there any more. Its copy is, or not even that.
  let copy = "ok";
  let main = "failed";
  await answerWith(page, "/api/v1/config", (config) => {
    const [plan] = config.plans;
    config.storages.push({ ...config.storages[0], id: "farfarfa", name: "Far" });
    plan.replicas = [{ id: "copyone1", storage: "farfarfa", path: "copies/docs", own_key: false }];
    const own = config.repos.find((repo) => repo.id === plan.id);
    const tested = (state) => ({ state, at: 1, code: state === "ok" ? "" : "repo_missing" });
    config.repos.push({ ...own, id: "copyone1", name: `${plan.name} → Far`, storage: "farfarfa", tested: tested(copy) });
    if (main === "ok") {
      plan.replicas.push({ id: "copytwo2", storage: "farfarfa", path: "more/docs", own_key: false });
      config.repos.push({ ...own, id: "copytwo2", name: `${plan.name} → Far`, storage: "farfarfa", tested: tested("ok") });
    }
    Object.assign(own, { tested: tested(main) });
  });
  await logIn(page);
  await openPlan(page);
  const place = page.getByText("do not create it again, empty: a copy of this plan has its snapshots, and can take its place");
  await expect(place).toBeVisible();
  expect(await overflows(page)).toEqual([]);
  // The notice is under the bell, and closes when its button is used: who gives up with the keyboard goes
  // on from the bell, not from the top of the page.
  await page.getByRole("button", { name: "Use the copy" }).press("Enter");
  const dialog = page.getByRole("dialog", { name: "Make this copy the main repository?" });
  await expect(dialog).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await expect(page.locator("#alerts-button")).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(place).toBeVisible();
  // A restore from the copy, where the files were: nothing can be backed up first, and it says why.
  const backUpFirst = page.getByRole("switch", { name: /^Back up first/ });
  const restoreFrom = (repo) => page.evaluate((id) => {
    const [plan] = STATE.config.plans;
    openDialog("Restore", restoreBox(id || plan.id, { id: "0".repeat(64) }, () => [plan.paths[0]], closeDialog, { into: "in_place", existing: "replace" }));
  }, repo);
  await restoreFrom("copyone1");
  await expect(backUpFirst).not.toBeChecked();
  await expect(page.getByRole("dialog").getByText("The plan's own repository cannot be used now, so nothing can be backed up")).toBeVisible();
  expect(await overflows(page)).toEqual([]);
  await restoreFrom("");
  await expect(backUpFirst).toBeChecked();
  // Nor with the disk of that repository away.
  await page.evaluate(() => {
    const [main] = STATE.config.repos;
    main.tested = { state: "ok", at: 1, code: "" };
    STATE.status.disks = { [main.storage]: { present: false, running: [] } };
  });
  await restoreFrom("copyone1");
  await expect(backUpFirst).not.toBeChecked();
  await page.evaluate(() => (STATE.status.disks = {}));
  await restoreFrom("copyone1");
  await expect(backUpFirst).toBeChecked();
  await page.keyboard.press("Escape");
  copy = "failed";
  await page.reload();
  const again = page.getByText("If its storage is reachable and the folder was emptied, create it again");
  await expect(again).toHaveCount(2);
  await expect(place).toHaveCount(0);
  // A copy that is lost is made again, whatever the others are: the next backup fills it.
  main = "ok";
  await page.reload();
  await expect(again).toHaveCount(1);
  await expect(place).toHaveCount(0);
  main = "failed";
  await page.reload();
  await expect(again).toHaveCount(2);
  // The changes to save: the copy becomes the repository, and nothing starts from zero. With a place
  // where there is none, it does, and the copy that is taken away stays behind.
  const told = await page.evaluate(() => {
    const [plan] = STATE.config.plans;
    const [replica] = plan.replicas;
    const means = (now) => planChanges(plan, { ...plan, ...now }).map((change) => [change.name, change.means || "", Boolean(change.warn)]);
    const fresh = { storage: plan.storage, path: plan.path };
    return { swapped: means({ storage: replica.storage, path: replica.path, replicas: [fresh] }), moved: means({ path: "elsewhere", replicas: [] }) };
  });
  expect(told.swapped).toEqual([
    ["Where", expect.stringMatching(/^The copy that is there becomes the plan's repository.*nothing starts from zero/), false],
    ["Copy", "It is the plan's own repository now, with every snapshot that was copied there.", false],
    ["Copy", "", false],
  ]);
  expect(told.moved).toEqual([
    ["Where", expect.stringMatching(/the next backup starts from zero there\.$/), true],
    ["Copy", "The copies made so far stay in Far / copies/docs. No new one is made there.", true],
  ]);
});

test("a configuration comes back with the file of the recovery kit, on an install without plans", async ({ page }) => {
  // A new install, with nothing on it until the configuration is back; then one with a storage alone.
  let [empty, storages] = [true, []];
  await answerWith(page, "/api/v1/config", (config) => {
    if (empty) Object.assign(config, { plans: [], storages, repos: [] });
  });
  const sent = [];
  let answer = { status: 409, json: { error: "kit_leads_nowhere", problems: [
    { field: "Nas", code: "storage_refused", params: { address: "nas.lan:22" } },
    { field: "Cloud/documents", code: "config_backup_missing", params: {} },
    { field: "Disk", code: "repo_outside_roots", params: { path: "/mnt/backup" } },
  ] } };
  await page.route("**/api/v1/recovery/restore", (route) => {
    sent.push(route.request().postDataJSON());
    empty = answer.status !== 200;
    return route.fulfill(answer);
  });
  await logIn(page);
  // The first page says where it is, and no more: who starts anew has three steps to take.
  const welcome = page.locator(".welcome");
  await expect(welcome.getByText("Here after a machine was lost?")).toBeVisible();
  expect(await overflows(page)).toEqual([]);
  await welcome.getByRole("link", { name: "Bring a configuration back" }).click();
  const group = page.locator(".setting-group", { hasText: "Bring a configuration back" });
  const byHand = group.getByText("Add the storage that holds the backups first.");
  await expect(byHand).toBeHidden();
  await group.getByText("Without the file of the kit").click();
  await expect(byHand).toBeVisible();
  expect(await overflows(page)).toEqual([]);
  expect(await nameless(page)).toEqual([]);

  // A file that is no kit is not sent.
  const toasts = page.locator("#toasts");
  const choose = (text) => group.locator('input[type="file"]').setInputFiles({ name: "kit.json", mimeType: "application/json", buffer: Buffer.from(text) });
  for (const other of ["not a kit", "[]", '{"format": "quickrest-config-sealed"}']) {
    await choose(other);
    await expect(toasts).toContainText("This is not the file of a recovery kit");
    await toasts.getByRole("button", { name: "Close" }).click();
    await expect(toasts.locator(".toast")).toHaveCount(0);
  }
  const kit = { format: "quickrest-recovery-kit", version: 1, host: "old-server", created: 1766631600, global_key: "k", storages: [{ id: "a", name: "Nas" }, { id: "b", name: "Cloud" }], repositories: [] };
  const paused = group.getByRole("switch", { name: /^Keep the schedules paused/ });
  await group.getByText("Keep the schedules paused").click();
  await expect(paused).toBeChecked();
  await choose(JSON.stringify(kit));
  const dialog = page.getByRole("dialog", { name: "Bring a configuration back" });
  await expect(dialog.getByText(/^Recovery kit of old-server, saved .*2025.*: Nas, Cloud\.$/)).toBeVisible();
  await dialog.getByLabel("Current password").fill("e2e-password-123");
  await dialog.getByRole("button", { name: "Bring it back" }).click();
  // Why of each place, one under the other.
  const alert = dialog.getByRole("alert");
  await expect(alert).toContainText("No configuration could be read with this kit.");
  // For a folder that is closed to QuickRest on the new machine, how root opens it.
  const lines = (await alert.innerText()).split("\n").slice(-4);
  expect(lines.slice(0, 3)).toEqual([
    "Nas: The server refuses the connection at nas.lan:22: nothing listens on that port, or a firewall refuses it. (QR-3002)",
    "Cloud/documents: There is no QuickRest configuration in this repository. (QR-1036)",
    "Disk: Outside REPO_ROOTS. (QR-3071)",
  ]);
  expect(lines[3]).toMatch(/^On this machine QuickRest may not use that folder yet\. Root lets it in: REPO_ROOTS=.*:\/mnt\/backup$/);
  expect(await overflows(page)).toEqual([]);
  answer = { status: 200, json: { plans: 1, storages: 1, paused: true, problems: [], own_keys_missing: [], unread: [{ field: "Nas", code: "test_timeout", params: {} }], from: { host: "old-server", time: "2025-12-25T03:00:00.123456789+01:00", storage: "Cloud", path: "documents" } } };
  await dialog.getByRole("button", { name: "Bring it back" }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByRole("heading", { name: "Plans", level: 1 })).toBeVisible();
  const saved = await page.evaluate(() => when(Date.parse("2025-12-25T03:00:00.123+01:00") / 1000));
  await expect(toasts).toContainText(`Configuration brought back: 1 plan, 1 storage. It was saved on old-server, ${saved}, in Cloud (documents).`);
  await expect(toasts).toContainText("The schedules are paused:");
  await expect(toasts).toContainText("These could not be looked into, and a newer configuration may be there:");
  await expect(toasts).toContainText("Nas: The test took too long.");
  expect(sent).toEqual([{ kit, paused: true }, { kit, paused: true }]);
  // With plans it is not offered.
  await page.goto("/#/settings/backup");
  await expect(group.getByText("This install already has plans, so it is not offered here")).toBeVisible();
  await expect(group.getByRole("button")).toHaveCount(0);

  // Without the file: from a repository of a storage that is here, with the global key and the others typed.
  [empty, storages] = [true, [{ id: "nasnasna", name: "Nas", kind: "local", location: "/mnt/nas", options: {}, secret_set: {}, tested: { state: "ok", at: 1, code: "" } }]];
  await page.reload();
  await group.getByText("Without the file of the kit").click();
  await group.getByLabel("Folder of a repository").fill("documents");
  await group.getByLabel("Global key").fill("the-global-key");
  await group.getByText("Keys of their own (optional)").click();
  await group.getByRole("textbox", { name: "Keys of their own (optional)" }).fill("a1b2c3d4=one=two\n nothing\n");
  expect(await overflows(page)).toEqual([]);
  expect(await nameless(page)).toEqual([]);
  answer = { status: 409, json: { error: "config_key_wrong", problems: [] } };
  await group.getByRole("button", { name: "Bring it back" }).click();
  await dialog.getByLabel("Current password").fill("e2e-password-123");
  await dialog.getByRole("button", { name: "Bring it back" }).click();
  await expect(alert).toContainText("This key does not open the configuration saved there");
  expect(sent.pop()).toEqual({ storage: "nasnasna", path: "documents", key: "the-global-key", keys: { a1b2c3d4: "one=two" }, paused: false });
});

test("a copy is made the main repository from the notice or from its menu, once it is told what it has", async ({ page }) => {
  // The plan's own repository is lost, and has a snapshot that its first copy lacks; the second has none.
  const days = { main: [26, 25, 24], copyone1: [25, 24], copytwo2: [] };
  let [plan, declared] = ["", false];
  await answerWith(page, "/api/v1/config", (config) => {
    const [first] = config.plans;
    plan = first.id;
    config.storages.push({ ...config.storages[0], id: "farfarfa", name: "Far" });
    first.replicas = [{ id: "copyone1", storage: "farfarfa", path: "copies/docs", own_key: false }, { id: "copytwo2", storage: "farfarfa", path: "more/docs", own_key: false }];
    const own = config.repos.find((repo) => repo.id === plan);
    for (const { id } of first.replicas) config.repos.push({ ...own, id, name: `${first.name} → Far`, storage: "farfarfa", tested: { state: "ok", at: 1, code: "" } });
    own.tested = { state: "failed", at: 1, code: "repo_missing" };
  });
  await answerWith(page, "/api/v1/status", (status) => {
    if (declared) status.declared = { file: "/etc/quickrest/quickrest.yaml", state: "unchanged", plans: ["Documents"], storages: [] };
  });
  await page.route("**/api/v1/repos/*/snapshots?**", (route) => {
    const repo = new URL(route.request().url()).pathname.split("/")[4];
    const snapshots = days[repo === plan ? "main" : repo].map((day) => ({ id: `${day}`.repeat(32), short_id: `${day}`.repeat(4), time: `2026-12-${day}T03:00:00.123456789+01:00`, paths: [], tags: [], plan, pinned: false, summary: {} }));
    return route.fulfill({ json: { snapshots, at: Date.now() / 1000, cached: false } });
  });
  const sent = [];
  let answer = { status: 409, json: { error: "plan_busy", problems: [] } };
  await page.route("**/api/v1/repos/*/use", (route) => {
    sent.push([new URL(route.request().url()).pathname.split("/")[4], route.request().postDataJSON()]);
    return route.fulfill(answer);
  });
  await logIn(page);
  await openPlan(page);
  const dialog = page.getByRole("dialog", { name: "Make this copy the main repository?" });
  const make = dialog.getByRole("button", { name: "Make it the main repository" });
  const notice = page.locator("#banners .banner", { hasText: "can take its place" });
  await notice.getByRole("button", { name: "Use the copy" }).click();
  await expect(dialog.getByText("Documents backs up to Far / copies/docs from then on, and restores from there.")).toBeVisible();
  const time = (day) => page.evaluate((at) => snapTime({ time: at }), `2026-12-${day}T03:00:00.123+01:00`);
  await expect(dialog.getByText(`It has 2 snapshots, the newest of ${await time(25)}.`)).toBeVisible();
  await expect(dialog.getByText(`One snapshot, of ${await time(26)}, is in the repository of now alone.`)).toBeVisible();
  await expect(dialog.getByText("It does not answer now. Keep it if its storage comes back")).toBeVisible();
  expect(await overflows(page)).toEqual([]);
  expect(await nameless(page)).toEqual([]);
  // The other one has nothing: it cannot take the place.
  const which = dialog.getByLabel("Which copy");
  await expect(which.locator("option")).toHaveText(["Far / copies/docs", "Far / more/docs"]);
  await which.selectOption("copytwo2");
  await expect(dialog.getByText("This copy has no snapshot of the plan yet: back the plan up first.")).toBeVisible();
  await expect(dialog.getByText("in the repository of now alone")).toHaveCount(0);
  await expect(make).toBeDisabled();
  await which.selectOption("copyone1");
  await make.click();
  await expect(dialog.getByRole("alert")).toHaveText("An operation of this plan is queued or running: try again when it ends, or stop it in Activity.");
  answer = { status: 200, json: { plan: {}, tested: {} } };
  const keep = dialog.getByRole("switch", { name: /^Keep .* as a copy/ });
  await expect(keep).toBeChecked();
  await dialog.getByText(/^Keep .* as a copy$/).click();
  await expect(keep).not.toBeChecked();
  await make.click();
  await expect(dialog).toBeHidden();
  await expect(page.locator("#toasts")).toContainText("Documents now backs up to Far / copies/docs.");
  expect(sent).toEqual([["copyone1", { keep: true }], ["copyone1", { keep: false }]]);
  // Out of the way: among what else can be done with a copy, and not with the main one.
  await page.getByRole("tab", { name: "Repositories" }).click();
  const rows = page.locator(".repo-row");
  await expect(rows).toHaveCount(3);
  const entry = page.getByRole("menuitem", { name: "Make it the main repository" });
  await rows.nth(0).getByRole("button", { name: "More" }).click();
  await expect(page.getByRole("menuitem", { name: "Check now" })).toBeVisible();
  await expect(entry).toHaveCount(0);
  await page.keyboard.press("Escape");
  await rows.nth(2).getByRole("button", { name: "More" }).click();
  await entry.click();
  await expect(dialog.getByText("Documents backs up to Far / more/docs from then on")).toBeVisible();
  await expect(which).toHaveCount(0);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  // A plan of the file is changed there.
  declared = true;
  await page.reload();
  await showAlerts(page);
  await expect(notice.getByRole("button", { name: "Create the repository" })).toBeVisible();
  await expect(notice.getByRole("button", { name: "Use the copy" })).toHaveCount(0);
});

test("every field of a plan that changes is told, and a secret only that it does", async ({ page }) => {
  await logIn(page);
  await expect.poll(() => page.evaluate(() => Boolean(STATE.config))).toBe(true);
  const { silent, words, off } = await page.evaluate(() => {
    const plan = JSON.parse(JSON.stringify(STATE.config.plans[0]));
    // Another value of every field, whatever its kind is: one added to the plan and forgotten in
    // the words would go unsaid here.
    const other = (value) => (typeof value === "boolean" ? !value : typeof value === "number" ? value + 1 : typeof value === "string" ? `${value}x` : value);
    const special = {
      compression: "max", check_subset: "10%", schedule: "", prune_schedule: "", check_schedule: "", verify_schedule: "", source: "abcd1234",
      paths: ["/srv/other"], containers: ["docker:shop/*"], excludes: ["*.iso"], iexcludes: ["*.ISO"], tags: ["x"], database: { kind: "mysql", name: "shop" },
      retention: { ...plan.retention, keep_daily: 1 }, hooks: { ...plan.hooks, before: "dump.sh" }, replicas: [{ storage: plan.storage, path: "copy" }],
    };
    const outside = ["id", "rev", "problems", "healthcheck_set", "db_password_set", "repositories", "declared"];
    const silent = Object.keys(plan).filter((name) => !outside.includes(name) && !(name === "source_path"))
      .filter((name) => !planChanges(plan, { ...plan, [name]: special[name] ?? other(plan[name]) }).length);
    const secret = planChanges({ ...plan, healthcheck_set: true }, { ...plan, healthcheck_url: "https://hc.example/ping/very-secret", db_password: "very-secret" });
    const off = planChanges(plan, { ...plan, enabled: false, verify_schedule: "", check_schedule: "", prune_schedule: "" }).map((change) => [change.name, Boolean(change.warn), Boolean(change.means)]);
    return { silent, words: JSON.stringify(secret), off };
  });
  expect(silent).toEqual([]);
  expect(words).not.toContain("very-secret");
  expect(words).toContain("The one saved");
  expect(off).toEqual([["Run on schedule", true, true], ["Prune", false, true], ["Check", true, true], ["Restore test", true, true]]);
  // The snapshots a shorter retention takes, as restic counts them; none of a move, or of no change.
  const fewer = await page.evaluate(() => {
    const times = Array.from({ length: 40 }, (_, n) => new Date(Date.UTC(2026, 11, 20, 12) - n * 86_400_000));
    const plan = { ...STATE.config.plans[0], forget: true };
    const to = (more) => (planChanges(plan, { ...plan, ...more }, times).find((change) => change.name === "Retention") || {}).means || "";
    const last = { keep_last: 5, keep_hourly: 0, keep_daily: 0, keep_weekly: 0, keep_monthly: 0, keep_yearly: 0, keep_within: "" };
    return [to({ retention: last }), to({ retention: last, path: "elsewhere" }), to({ retention: last, forget: false })];
  });
  expect(fewer).toEqual(["35 of the 40 snapshots there are go after the next backup.", "", ""]);
  // A folder that the plan has no more: its snapshots go in time with the others, and it is said so, unless nothing
  // removes any or the plan leaves them where they are. One that another folder holds says nothing.
  const gone = await page.evaluate(() => {
    const plan = { ...STATE.config.plans[0], paths: ["/srv/films", "/srv/music"], forget: true, source: "", database: {} };
    const says = (more) => {
      const found = planChanges(plan, { ...plan, ...more }).find((change) => change.name === t("plan.paths"));
      return [found.after, found.means || "", Boolean(found.warn)];
    };
    const next = { paths: ["/srv/photos"] };
    const told = [says(next), says({ ...next, forget: false }), says({ ...next, path: "elsewhere" }), says({ paths: ["/srv"] }), says({ paths: [], source: "abcd1234" }), says({ paths: [], source: "abcd1234", forget: false })];
    STATE.status.protect = true;
    return [...told, says(next)];
  });
  const [go, stay] = [/^New snapshots will not have it, and the older ones go in time: .* leave it in the plan, or pin a snapshot that has it\.$/, "The snapshots that hold it keep it. New ones will not have it."];
  expect(gone).toEqual([
    ["/srv/photos", expect.stringMatching(go), true],
    ["/srv/photos", stay, true],
    ["/srv/photos", stay, true],
    ["/srv", "", false],
    [expect.any(String), expect.stringMatching(/^New snapshots hold this instead, and the older ones go in time: /), true],
    [expect.any(String), "New snapshots hold this instead. Those made so far stay as they are.", true],
    ["/srv/photos", stay, true],
  ]);
});

test("who approves a change to a plan reads what changes in it", async ({ page }) => {
  const config = await (async () => {
    await logIn(page);
    return (await page.request.get("/api/v1/config")).json();
  })();
  const plan = config.plans[0];
  const asked = { asked_by: "bob", asked_at: 1, status: "pending", mine: false, body_size: 9, body_sha256: "00", reason: "", decided_by: "", note: "" };
  await answerWith(page, "/api/v1/approvals", (answer) => {
    answer.enabled = true;
    answer.approvals = [
      { ...plan, retention: { ...plan.retention, keep_monthly: 3 }, tags: ["bob"] },
      { ...plan, excludes: 7, replicas: "none", hooks: null },
    ].map((body, i) => ({ id: `a${i}`, method: "PUT", path: `/api/v1/plans/${plan.id}`, body, ...asked }));
  });
  await page.goto("/#/approvals");
  const cards = page.locator(".approval-card");
  await expect(cards).toHaveCount(2);
  await expect(cards.nth(0).locator(".changes > li")).toHaveText([/^Retention7 daily · 4 weekly · 12 monthly7 daily · 4 weekly · 3 monthly/, "Tagsbob"]);
  // One that is not written as a plan is: what is sent, whole, as before.
  await expect(cards.nth(1).locator(".changes")).toHaveCount(0);
  await expect(cards.nth(1).getByText("What is sent")).toBeVisible();
  expect(await overflows(page)).toEqual([]);
});

test("in the colors of the system what is on, or chosen, still shows", async ({ page, browserName }) => {
  test.skip(browserName === "webkit", "it has no such colors");
  await page.emulateMedia({ forcedColors: "active" });
  await logIn(page);
  const back = (node) => node.evaluate((one) => getComputedStyle(one).backgroundColor);
  // The browser takes the backgrounds away: each of these was the same as what is beside it.
  await page.goto("/#/plans/new");
  const kinds = page.locator(".segmented").first().getByRole("radio");
  await expect(kinds.first()).toBeVisible();
  expect(await back(kinds.nth(0))).not.toBe(await back(kinds.nth(1)));
  await kinds.nth(1).click();
  await expect.poll(async () => (await back(kinds.nth(1))) !== (await back(kinds.nth(0)))).toBe(true);
  await page.goto("/#/settings/safeguards");
  const track = page.locator(".toggle .track").first();
  await expect(track).toBeVisible();
  const drawn = await track.evaluate((one) => [getComputedStyle(one).outlineStyle, getComputedStyle(one).backgroundColor !== getComputedStyle(one, "::after").backgroundColor]);
  expect(drawn).toEqual(["solid", true]);
  await page.goto("/#/dashboard");
  const square = page.locator(".heat i.ok").first();
  await expect(square).toBeVisible();
  expect(await back(square)).not.toBe(await back(page.locator(".heat i:not(.ok)").first()));
});

test("nothing goes out of its box on the narrowest phone", async ({ page }) => {
  await logIn(page);
  await page.setViewportSize({ width: 320, height: 640 });
  const plan = await page.evaluate(() => STATE.config.plans[0].id);
  for (const route of ["dashboard", `plans/${plan}`, "plans/new", "storages", "activity/calendar", "settings/access", "settings/backup", "settings/keys", "settings/safeguards", "settings/notifications"]) {
    await page.goto(`/#/${route}`);
    await expect(page.locator("#view > *").first()).toBeVisible();
    await expect.poll(() => overflows(page), route).toEqual([]);
  }
});

test("the retention says what restic would do to the snapshots there are", async ({ page }) => {
  // 40 daily snapshots; how many stay is what the engine itself answers for these policies
  // (restic 0.20.0, forget --dry-run): the oldest stays too while a count is not used up, and
  // a month is as long as it is.
  const newest = Date.UTC(2026, 11, 20, 12);
  // Beside those of an imported repository that the plan did not make: the retention leaves them, whatever it says.
  await page.route(/\/api\/v1\/repos\/[a-z0-9]{8}\/snapshots$/, (route) => {
    const plan = route.request().url().match(/repos\/([a-z0-9]{8})\//)[1];
    const at = (n, whose) => ({ id: `${whose || "f"}${n}`.padStart(64, "0"), plan: whose, time: new Date(newest - n * 86_400_000).toISOString() });
    return route.fulfill({ json: [...Array.from({ length: 40 }, (_, n) => at(n, plan)), ...[50, 51, 52].map((n) => at(n, null)), at(60, "zzzz9999")] });
  });
  await logIn(page);
  await openPlan(page);
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  const panel = page.locator("#panel");
  await openPart(panel, "Retention");
  const field = (name) => panel.locator(`[data-field="retention.${name}"] input`);
  const policies = [
    [{ keep_daily: 7, keep_weekly: 4, keep_monthly: 12 }, 12],
    [{ keep_monthly: 12 }, 3],
    [{ keep_weekly: 52 }, 7],
    [{ keep_daily: 14 }, 14],
    [{ keep_within: "1m" }, 30],
    [{ keep_within: "1m12h" }, 31],
  ];
  for (const [policy, kept] of policies) {
    for (const name of ["keep_last", "keep_hourly", "keep_daily", "keep_weekly", "keep_monthly", "keep_yearly"]) await field(name).fill(String(policy[name] || 0));
    await field("keep_within").fill(policy.keep_within || "");
    await expect(panel.locator(".actual"), JSON.stringify(policy)).toContainText(`${kept} of 40 stay, ${40 - Number(kept)} removed.`);
  }
});

test("the dots of a retention stay over its line, not on the words under it", async ({ page }) => {
  await logIn(page);
  await openPlan(page);
  await page.evaluate(() => editPlanPanel(STATE.config.plans[0], "retention"));
  const timeline = page.locator("#panel .timeline");
  await expect(timeline.locator("i").first()).toBeVisible();
  const { line, lowest, highest, top } = await timeline.evaluate((box) => {
    const places = [...box.querySelectorAll("i, b")].map((dot) => dot.getBoundingClientRect());
    const strip = box.querySelector(".timeline-strip").getBoundingClientRect();
    return { line: strip.bottom, top: strip.top, lowest: Math.max(...places.map((at) => at.bottom)), highest: Math.min(...places.map((at) => at.top)) };
  });
  expect(lowest).toBeLessThan(line);
  expect(highest).toBeGreaterThanOrEqual(top - 1);
});

/** The rows of the screen's last lines, inside box, with something else than its background. */
async function underTheButtons(page, box = "#panel") {
  const at = await page.locator(box).boundingBox();
  const { height } = page.viewportSize();
  const shot = await page.screenshot({ clip: { x: at.x + 2, y: height - 4, width: at.width - 4, height: 4 } });
  return page.evaluate(async (data) => {
    const image = new Image();
    image.src = `data:image/png;base64,${data}`;
    await image.decode();
    const canvas = Object.assign(document.createElement("canvas"), { width: image.width, height: image.height });
    const pen = canvas.getContext("2d");
    pen.drawImage(image, 0, 0);
    const { data: colors } = pen.getImageData(0, 0, canvas.width, canvas.height);
    const rows = [];
    for (let row = 0; row < canvas.height; row += 1) {
      for (let at = 1; at < canvas.width; at += 1) {
        const here = (row * canvas.width + at) * 4;
        if ([0, 1, 2].some((c) => Math.abs(colors[here + c] - colors[c]) > 24)) {
          rows.push(row);
          break;
        }
      }
    }
    return rows;
  }, shot.toString("base64"));
}

// A screen whose pixels are not those of the page rounds elsewhere.
for (const scale of [1, 1.5]) {
  test.describe(`on a screen of ${scale} pixels a point`, () => {
    test.use({ deviceScaleFactor: scale });

    test("nothing of a panel shows under its buttons, wherever it is scrolled", async ({ page }) => {
      await logIn(page);
      await page.goto("/#/storages");
      await page.locator("article.storage").first().getByRole("button", { name: "Edit" }).click();
      const body = page.locator("#panel-body");
      await expect(body.locator(".actions.sticky")).toBeVisible();
      // As long as it takes to scroll, with words on every line.
      await body.evaluate((node) => {
        const words = Object.assign(document.createElement("div"), { textContent: "words ".repeat(4000) });
        node.querySelector(".actions.sticky").parentElement.prepend(words);
      });
      // The panel has slid in.
      await expect.poll(() => page.locator("#panel").evaluate((node) => getComputedStyle(node).transform)).toBe("none");
      for (const top of [0, 7, 13, 24, 31, 101]) {
        await body.evaluate((node, y) => node.scrollTo(0, y), top);
        expect(await underTheButtons(page), `scrolled by ${top}`).toEqual([]);
      }
    });

    test("nothing of a new plan shows under its buttons, wherever the page is scrolled", async ({ page }) => {
      await logIn(page);
      await page.goto("/#/plans/new");
      await openPart(page.locator("#view"), "What");
      await page.locator(".plan-part .part-body").first().evaluate((node) => node.prepend(Object.assign(document.createElement("div"), { textContent: "words ".repeat(4000) })));
      for (const top of [0, 7, 13, 24, 31, 101]) {
        await page.evaluate((y) => window.scrollTo(0, y), top);
        expect(await underTheButtons(page, ".plan-part"), `scrolled by ${top}`).toEqual([]);
      }
    });
  });
}

test("a schedule is said in words only when they are true", async ({ page }) => {
  await logIn(page);
  const said = await page.evaluate((list) => list.map((cron) => describeSchedule(cron)), ["*/15 * * * *", "*/2 * * * *", "*/45 * * * *", "*/7 8-18 * * *", "0 */6 * * *", "0 */5 * * *"]);
  expect(said).toEqual(["Every 15 minutes", "Every 2 minutes", "Cron: */45 * * * *", "Cron: */7 8-18 * * *", "Every 6 hours, at minute 00", "Cron: 0 */5 * * *"]);
  // The next runs are those of the expression as it is now, whichever answer comes last.
  await page.route("**/api/v1/cron?*", async (route) => {
    const late = new URL(route.request().url()).searchParams.get("expr") === "0 1 * * *";
    if (late) await new Promise((resolve) => setTimeout(resolve, 800));
    return route.fulfill({ json: { runs: [late ? 1_700_000_000 : 1_800_000_000] } });
  });
  const runs = await page.evaluate(async () => {
    const list = document.createElement("ul");
    await Promise.all([nextRuns("0 1 * * *", list), nextRuns("0 2 * * *", list)]);
    return [...list.children].map((item) => item.textContent === when(1_800_000_000));
  });
  expect(runs).toEqual([true]);
});

/** The side panel that changes a storage, one the page has not read yet too. */
async function editStorage(page, id, name) {
  await page.goto("/#/storages");
  await page.reload();
  await page.locator(`article.storage[data-id="${id}"]`).getByRole("button", { name: "Edit" }).click();
  return page.getByRole("dialog", { name: `Edit ${name}` });
}

/** Save a storage through the API, use it, then take it away: these tests change nothing. */
async function withStorage(page, document, use) {
  const headers = { "X-Requested-With": "fetch" };
  const answer = await page.request.post("/api/v1/storages", { headers, data: document });
  expect(answer.status(), await answer.text()).toBe(201);
  const { id } = (await answer.json()).storage;
  try {
    await use(id, async () => (await (await page.request.get("/api/v1/config")).json()).storages.find((s) => s.id === id));
  } finally {
    expect.soft((await page.request.delete(`/api/v1/storages/${id}`, { headers })).ok(), `the storage ${id} is taken away`).toBe(true);
  }
}

test("a storage's saved password is asked again for another server, and can be removed", async ({ page }) => {
  await logIn(page);
  await expect(page.getByRole("heading", { name: "Dashboard" })).toBeVisible();
  const document = { name: "Rest", kind: "rest", location: "http://127.0.0.1:1/", secrets: { RESTIC_REST_USERNAME: "me", RESTIC_REST_PASSWORD: "a-rest-password" } };
  await withStorage(page, document, async (id, saved) => {
    const panel = await editStorage(page, id, "Rest");
    const field = (name) => panel.locator(`[data-field="secrets.RESTIC_REST_${name}"]`);
    await expect(field("PASSWORD").locator("input")).toHaveAttribute("placeholder", "Saved (empty keeps it)");
    // Another server: nothing is saved until each is typed again, or removed.
    await panel.getByLabel("Address", { exact: true }).fill("http://localhost:1/");
    const save = panel.getByRole("button", { name: "Save", exact: true });
    await save.click();
    for (const name of ["USERNAME", "PASSWORD"]) await expect(field(name).locator(".field-error")).toContainText("The server changed: type this again, or remove it.");
    expect((await saved()).location).toBe("http://127.0.0.1:1/");
    expect(await overflows(page)).toEqual([]);
    await field("USERNAME").locator("input").fill("you");
    // The button begins where its field does.
    const left = (node) => node.evaluate((at) => Math.round(at.getBoundingClientRect().left));
    expect(await left(field("PASSWORD").getByRole("button"))).toBe(await left(field("PASSWORD").locator("input")));
    // Removed, kept after all, removed: said in the field.
    const password = field("PASSWORD").locator("input");
    for (const [button, words] of [["Remove", "Removed when you save"], ["Keep", "Saved (empty keeps it)"], ["Remove", "Removed when you save"]]) {
      await field("PASSWORD").getByRole("button", { name: `${button} the one saved` }).click();
      await expect(password).toHaveAttribute("placeholder", words);
      await expect(password).toBeFocused();
      await expect(field("PASSWORD").locator(".field-error")).toBeEmpty();
    }
    await save.click();
    await expect(panel.getByText(/^Cannot connect: /)).toBeVisible();
    const now = await saved();
    expect([now.location, now.secret_set]).toEqual(["http://localhost:1/", ["RESTIC_REST_USERNAME"]]);
  });
});

test("a proxy with a login is shown to nobody, and stays when its storage is saved again", async ({ page }) => {
  await logIn(page);
  await expect(page.getByRole("heading", { name: "Dashboard" })).toBeVisible();
  const document = { name: "Sftp", kind: "rclone", rclone_type: "sftp", options: { host: "127.0.0.1", port: "1", user: "me", socks_proxy: "me:a-proxy-password@127.0.0.1:1" }, secrets: {} };
  await withStorage(page, document, async (id, saved) => {
    expect(await (await page.request.get("/api/v1/config")).text()).not.toContain("a-proxy-password");
    const panel = await editStorage(page, id, "Sftp");
    const proxy = panel.locator('[data-field="secrets.socks_proxy"] input');
    await expect(proxy).toHaveAttribute("placeholder", "Saved (empty keeps it)");
    await panel.getByLabel("user", { exact: true }).fill("you");
    await panel.getByRole("button", { name: "Save", exact: true }).click();
    await expect(panel.getByText(/^Cannot connect: /)).toBeVisible();
    const now = await saved();
    expect([now.options.user, now.options.socks_proxy, now.secret_set]).toEqual(["you", undefined, ["socks_proxy"]]);
  });
});

test("the saved password of the email, and a plan's health check, can be removed", async ({ page }) => {
  // The answers are made up and nothing is saved: what the page sends is looked at.
  await answerWith(page, "/api/v1/config", (config) => {
    Object.assign(config.settings, { ui_mode: "advanced", notify_format: "email", email_host: "mail.example.com", email_from: "q@example.com", email_to: ["me@example.com"], email_password_set: true });
    config.plans[0].healthcheck_set = true;
  });
  const sent = [];
  for (const address of ["**/api/v1/settings", "**/api/v1/plans/*"]) {
    await page.route(address, (route) => {
      if (route.request().method() !== "PUT") return route.continue();
      sent.push(route.request().postDataJSON());
      return route.fulfill({ status: 400, json: { error: "invalid_config", problems: [] } });
    });
  }
  await logIn(page);
  await page.goto("/#/settings/notifications");
  const settings = page.locator(".settings-body");
  const save = settings.getByRole("button", { name: "Save", exact: true });
  await save.click();
  await expect.poll(() => sent.length).toBe(1);
  await settings.getByRole("button", { name: "Remove the one saved" }).click();
  await save.click();
  await expect.poll(() => sent.length).toBe(2);
  expect(sent.map((body) => body.email_password)).toEqual([null, ""]);
  expect(await overflows(page)).toEqual([]);
  // Left unsaved, it is asked about.
  await leaveHalfWritten(page, "/#/plans");
  sent.length = 0;
  await openPlan(page);
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  const editor = page.getByRole("dialog", { name: "Edit Documents" });
  await openPart(editor, "Advanced");
  await editor.locator("summary", { hasText: "Outside monitoring" }).click();
  const health = editor.locator('[data-field="healthcheck_url"]');
  await health.getByRole("button", { name: "Remove the one saved" }).click();
  await expect(health.locator("input")).toHaveAttribute("placeholder", "Removed when you save");
  await editor.getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() => sent.length).toBe(1);
  expect(sent[0].healthcheck_url).toBe("");
});

test("a test notification that was not sent says why", async ({ page }) => {
  // The answer is made up, as the service gives it: nothing leaves for a server.
  const text = "ntfy.example.com: HTTP 403";
  await page.route("**/api/v1/notify/test", (route) =>
    route.fulfill({ status: 502, json: { error: "notify_failed", problems: [{ field: "", code: "notify_failed", params: { text } }] } }));
  await logIn(page);
  await page.goto("/#/settings/notifications");
  await page.locator(".settings-body").getByRole("button", { name: "Send a test" }).click();
  await expect(page.locator("#toasts")).toContainText(`The notification could not be sent. (${text})`);
  expect(await overflows(page)).toEqual([]);
});

test("whether a notification says why in full is a choice, and is saved with the others", async ({ page }) => {
  let now = true;
  const sent = [];
  await answerWith(page, "/api/v1/config", (config) => (config.settings.notify_details = now));
  await page.route("**/api/v1/settings", (route) => {
    if (route.request().method() !== "PUT") return route.continue();
    sent.push(route.request().postDataJSON());
    now = sent.at(-1).notify_details;
    return route.fulfill({ json: {} });
  });
  await logIn(page);
  await page.goto("/#/settings/notifications");
  const row = page.locator('[data-field="notify_details"]');
  const choice = row.getByRole("switch", { name: "Say why in full", exact: true });
  const save = page.locator(".settings-body").getByRole("button", { name: "Save", exact: true });
  await expect(choice).toBeChecked();
  await expect(row).toContainText("These names go to the service above");
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".settings-body")).toEqual([]);
  await row.locator(".toggle").click();
  await expect(choice).not.toBeChecked();
  await save.click();
  await expect.poll(() => sent.length).toBe(1);
  expect(sent[0]).toMatchObject({ notify_details: false, notify_on: "failure" });
  // Read again, it is as it was saved; and the settings of another part leave it so.
  await page.reload();
  await expect(choice).not.toBeChecked();
  expect(await page.evaluate(() => settingsBody({}).notify_details)).toBe(false);
});

test("what each retention is about to delete may go without a message, where deletions wait", async ({ page }) => {
  let now = true;
  let delay = 24;
  const sent = [];
  await answerWith(page, "/api/v1/config", (config) => (config.settings.notify_deletions = now));
  await answerWith(page, "/api/v1/status", (status) => (status.delete_delay = delay));
  await answerWith(page, "/api/v1/deletions", (answer) => Object.assign(answer, { delay, forced: false, deletions: [] }));
  await page.route("**/api/v1/settings", (route) => {
    if (route.request().method() !== "PUT") return route.continue();
    sent.push(route.request().postDataJSON());
    now = sent.at(-1).notify_deletions;
    return route.fulfill({ json: {} });
  });
  await logIn(page);
  const shown = page.locator(".settings-body");
  const less = "You are told only when a person deletes snapshots";
  await page.goto("/#/settings/safeguards");
  await expect(page.locator('[data-field="delete_delay"] option:checked')).toHaveText("1 day");
  await expect(shown).not.toContainText(less);
  await page.goto("/#/settings/notifications");
  const row = page.locator('[data-field="notify_deletions"]');
  const choice = row.getByRole("switch", { name: "Snapshots about to be deleted", exact: true });
  await expect(choice).toBeChecked();
  await expect(row).toContainText("Off, one still comes when a person deletes some");
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".settings-body")).toEqual([]);
  await row.locator(".toggle").click();
  await expect(choice).not.toBeChecked();
  await shown.getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() => sent.length).toBe(1);
  expect(sent[0]).toMatchObject({ notify_deletions: false, notify_details: true, notify_on: "failure" });
  // Read again, it is as it was saved; the settings of another part leave it so, and the safeguards say it.
  await page.reload();
  await expect(choice).not.toBeChecked();
  expect(await page.evaluate(() => settingsBody({}).notify_deletions)).toBe(false);
  await page.goto("/#/settings/safeguards");
  await expect(shown).toContainText(less);
  expect(await overflows(page)).toEqual([]);
  // The search leads to it, and with no delay, where nobody is told of anything, neither it nor the search has it.
  const found = () => page.evaluate(() => settingsIndex().some(([, key]) => key === "settings.notify_deletions"));
  expect(await found()).toBe(true);
  delay = 0;
  await page.goto("/#/settings/notifications");
  await page.reload();
  await expect(page.locator('[data-field="notify_details"]')).toBeVisible();
  await expect(row).toHaveCount(0);
  expect(await found()).toBe(false);
});

test("the name proposed for a folder of what is restored has no dash too many", async ({ page }) => {
  await logIn(page);
  // The plan's name is cut where a space was.
  for (const name of ["abcdefghijklmnopqrstuvw xyz", "Città & perché", "—", ""]) {
    expect(await page.evaluate((plan) => restoreFolderName(plan), name)).toMatch(/^restore-([a-z0-9]+-)*\d{8}-\d{4}$/);
  }
});

test("the keyboard stays where it was: on the choice just made, and on what opened a panel", async ({ page, browserName }) => {
  await page.route("**/api/v1/settings", (route) => (route.request().method() === "PUT" ? route.fulfill({ json: {} }) : route.continue()));
  await logIn(page);
  await openPlan(page);
  const edit = page.getByRole("button", { name: "Edit", exact: true }).first();
  const editor = page.getByRole("dialog", { name: "Edit Documents" });
  await edit.focus();
  await page.keyboard.press("Enter");
  await expect(editor).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(editor).toBeHidden();
  await expect(edit).toBeFocused();
  await page.keyboard.press("Enter");
  // A part opened from the list has the keyboard: the next key goes into it.
  const part = editor.getByRole("button", { name: /^When\b/ });
  await part.focus();
  await page.keyboard.press("Space");
  await expect(editor.locator(".plan-part")).toBeFocused();
  await expect(editor.getByRole("heading", { name: "When", level: 2 })).toBeVisible();
  // Each is drawn again when it is used: what a schedule is made of, a day of the week.
  const kind = (name) => editor.getByRole("radio", { name, exact: true }).first();
  const tuesday = editor.getByRole("button", { name: "Tue", exact: true }).first();
  for (const choice of [kind("Every month"), kind("Every week"), tuesday, kind("Every day")]) {
    await choice.focus();
    await page.keyboard.press("Space");
    await expect(choice).toBeFocused();
    expect(await choice.evaluate((node) => node.ariaChecked ?? node.ariaPressed)).toBe("true");
  }
  // The keys go on moving a list drawn again at each step (Safari opens its menu instead).
  const hour = editor.getByLabel("Hour", { exact: true }).first();
  if (browserName === "chromium") {
    await hour.focus();
    for (let turn = 0; turn < 3; turn += 1) await page.keyboard.press("ArrowDown");
    await expect(hour).toBeFocused();
    await expect(hour).toHaveValue("6");
  }
  // Used with a mouse or a finger, nothing is given the keyboard: a phone could open the list again.
  await kind("Every week").click();
  expect(await page.evaluate(() => document.activeElement === document.body)).toBe(true);
  // A choice inside a part that its own change draws again whole.
  await page.evaluate(() => closePanel());
  await page.getByRole("button", { name: "Browse", exact: true }).first().click();
  const snapshot = page.getByRole("dialog");
  for (const [depth, part] of path.join(root, "data", "docs").split("/").filter(Boolean).entries()) {
    await snapshot.locator("table.files").getByRole("button", { name: part, exact: true }).click();
    await expect(snapshot.locator(".path-crumbs button")).toHaveCount(depth + 2);
  }
  for (const name of ["Where they were", "Replace the older"]) {
    const choice = snapshot.getByRole("radio", { name, exact: true });
    await choice.focus();
    await page.keyboard.press("Space");
    await expect(choice).toBeFocused();
    await expect(choice).toHaveAttribute("aria-checked", "true");
  }
  await page.keyboard.press("Escape");
  // A choice saved at once: the page is read again, and this part of it from the API once more.
  await page.goto("/#/settings/safeguards");
  const wait = page.locator('[data-field="delete_delay"] select');
  await wait.focus();
  await page.keyboard.press("Shift");
  await wait.evaluate((node) => {
    node.dataset.before = "1";
    node.selectedIndex = 1;
    node.dispatchEvent(new Event("change"));
  });
  await expect(page.locator("[data-before]")).toHaveCount(0);
  await expect(wait).toBeFocused();
});

test("the keyboard goes back to the same choice only, and never takes the place of another", async ({ page }) => {
  await logIn(page);
  await page.keyboard.press("Shift");
  // Three lists drawn again, one of which had the keyboard: the place of the one that has it after (-1: none).
  const after = (held, names, meanwhile = "") => page.evaluate(async ([from, drawn, then]) => {
    const box = document.getElementById("view").appendChild(document.createElement("div"));
    const draw = (words) => clear(box).append(...words.map((name) => select([["1", "1"], ["2", "2"]], "1", { "aria-label": name })));
    draw(["Hour", "Hour", "Day"]);
    box.children[from].focus();
    clear(box);
    const now = Date.now;
    if (then === "late") Date.now = () => now() + 2001;
    if (then === "elsewhere") document.querySelector("#nav a, nav a").focus();
    // Read from the API first, for a frame.
    if (then) await new Promise(requestAnimationFrame);
    box.append(...drawn.map((name) => select([["1", "1"], ["2", "2"]], "1", { "aria-label": name })));
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    Date.now = now;
    const place = [...box.children].indexOf(document.activeElement);
    document.activeElement.blur();
    box.remove();
    return place;
  }, [held, names, meanwhile]);
  expect(await after(1, ["Hour", "Hour", "Day"])).toBe(1);
  expect(await after(2, ["Day", "Hour", "Hour"])).toBe(0);
  expect(await after(2, ["Hour", "Hour", "Month"])).toBe(-1);
  expect(await after(1, ["Hour", "Hour", "Day"], "read")).toBe(1);
  expect(await after(1, ["Hour", "Hour", "Day"], "late")).toBe(-1);
  expect(await after(1, ["Hour", "Hour", "Day"], "elsewhere")).toBe(-1);
  // Never a button that does something: the row under one removed has the same.
  expect(await page.evaluate(async () => {
    const box = document.getElementById("view").appendChild(document.createElement("div"));
    clear(box).append(button("Remove", () => {}));
    box.firstChild.focus();
    clear(box).append(button("Remove", () => {}));
    await new Promise((resolve) => requestAnimationFrame(resolve));
    return document.activeElement === document.body;
  })).toBe(true);
});

/** The sign-ins of the page answered here, as the core would: where one leads, and how it goes, which the
 * test changes. What was sent is in the lists. */
async function signInsAnswered(page) {
  const told = { begun: [], brought: [], ended: [], saved: [], now: { state: "waiting" }, comes: { state: "done" } };
  await page.route("**/api/v1/storages/sign-in", (route) => {
    told.begun.push(route.request().postDataJSON());
    const id = `one-${told.begun.length}`;
    return route.fulfill({ json: { id, address: `https://accounts.example.com/auth?state=${id}`, back: "http://127.0.0.1:53682/" } });
  });
  await page.route("**/api/v1/storages/sign-in/*", (route) => {
    const method = route.request().method();
    if (method === "GET") return route.fulfill({ json: told.now });
    if (method === "DELETE") {
      told.ended.push(route.request().url().split("/").pop());
      return route.fulfill({ json: {} });
    }
    const { address } = route.request().postDataJSON();
    told.brought.push(address);
    if (address.includes("code=")) return route.fulfill({ json: told.comes });
    const problem = { field: "", code: "sign_in_address", params: { back: "http://127.0.0.1:53682/" } };
    return route.fulfill({ status: 400, json: { error: "sign_in_address", problems: [problem] } });
  });
  // Nothing is saved: what would be is what counts.
  await page.route(/\/api\/v1\/storages(\/[a-z0-9]{8})?$/, (route) => {
    told.saved.push(route.request().postDataJSON());
    return route.fulfill({ status: 400, json: { error: "invalid_config", problems: [] } });
  });
  return told;
}

/** The file that Google gives for an access, as Playwright chooses one. */
const accessFile = (installed) => ({ name: "client_secret.json", mimeType: "application/json", buffer: Buffer.from(JSON.stringify(installed)) });

test("a person signs in to Google Drive with an access of their own, on the simple page too", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => (config.settings.ui_mode = "basic"));
  const told = await signInsAnswered(page);
  await logIn(page);
  await page.goto("/#/storages/new");
  await page.getByRole("button", { name: /Google Drive/ }).click();
  const part = page.locator(".sign-in");
  const wrong = part.locator(":scope > .error");
  // The recommended way is chosen, and each step leads to its page, beside this one.
  await expect(part.getByRole("radio", { name: /An access of your own/ })).toBeChecked();
  const google = part.getByRole("link", { name: "Open Google's page" });
  await expect(google).toHaveAttribute("href", "https://console.cloud.google.com/auth/overview/personal");
  await expect(google).toHaveAttribute("target", "_blank");
  await expect(google).toHaveAttribute("rel", "noopener noreferrer");
  // Nothing begins without an access, and nothing is saved without a sign-in.
  await part.getByRole("button", { name: "Sign in to Google Drive" }).click();
  await expect(wrong).toHaveText(/First make the access at Google/);
  await page.getByRole("button", { name: "Save and test" }).click();
  await expect(wrong).toHaveText("Sign in first.");
  expect([told.begun, told.saved]).toEqual([[], []]);
  // Another file is told as such; the right one gives the ID, the secret and the project.
  const chooser = part.locator('input[type="file"]');
  await chooser.setInputFiles(accessFile({ web: { client_id: "a", client_secret: "b" } }));
  await expect(part.getByRole("status")).toHaveText(/This is not the file/);
  await chooser.setInputFiles(accessFile({ installed: { client_id: "me.apps.googleusercontent.com", client_secret: "s3cret", project_id: "a-project & more" } }));
  await expect(part.getByRole("status")).toHaveText("Read: a-project & more");
  await expect(part.getByRole("link", { name: "Open the Google Drive API" })).toHaveAttribute("href", "https://console.cloud.google.com/apis/library/drive.googleapis.com?project=a-project%20%26%20more");
  await part.getByRole("button", { name: "Sign in to Google Drive" }).click();
  const leads = part.getByRole("link", { name: "Open Google Drive", exact: true });
  await expect(leads).toHaveAttribute("href", "https://accounts.example.com/auth?state=one-1");
  // It is the access of their own that Google names, and not rclone's; and it opens to the account that made it.
  await expect(part.getByText(/is called rclone/)).toHaveCount(0);
  await expect(part.getByText("Choose the Google account that the access is of, and approve.")).toBeVisible();
  expect(told.begun[0]).toMatchObject({ kind: "rclone", rclone_type: "drive", options: { client_id: "me.apps.googleusercontent.com", scope: "drive.file", use_trash: "false" }, secrets: { client_secret: "s3cret" } });
  expect(await overflows(page)).toEqual([]);
  // To back up what is in the Drive it is to be seen whole: another permission, so another sign-in.
  await part.getByText("Let it see the whole Drive").click();
  await expect(leads).toBeHidden();
  await part.getByRole("button", { name: "Sign in to Google Drive" }).click();
  await expect(leads).toBeVisible();
  expect(told.begun[1].options).toMatchObject({ client_id: "me.apps.googleusercontent.com", scope: "drive" });
  await part.getByText("Let it see the whole Drive").click();
  await part.getByRole("button", { name: "Sign in to Google Drive" }).click();
  await expect(leads).toHaveAttribute("href", "https://accounts.example.com/auth?state=one-3");
  expect(told.begun[2].options.scope).toBe("drive.file");
  // What is not the address says what it looks like, once, and the sign-in goes on.
  const address = part.getByRole("textbox", { name: "The address" });
  await address.fill("https://accounts.example.com/auth?state=one-1");
  await part.getByRole("button", { name: "Finish" }).click();
  await expect(wrong).toHaveText(/^This is not the address to bring back: it begins with http:\/\/127\.0\.0\.1:53682\/, and has "code=" in it\.[^(]*\(QR-3055\)$/);
  await address.fill("http://127.0.0.1:53682/?state=one-1&code=4%2Fabc");
  await part.getByRole("button", { name: "Finish" }).click();
  await expect(part.getByText("Signed in. Save the storage to use it.")).toBeVisible();
  await expect(wrong).toHaveText("");
  expect(told.brought[1]).toBe("http://127.0.0.1:53682/?state=one-1&code=4%2Fabc");
  // The storage is saved with the sign-in, not with a token: the page never has one.
  await page.getByRole("button", { name: "Save and test" }).click();
  await expect.poll(() => told.saved.length).toBe(1);
  expect(told.saved[0]).toMatchObject({ sign_in: "one-3", options: { scope: "drive.file" }, secrets: { client_secret: "s3cret" } });
  expect(told.saved[0].secrets).not.toHaveProperty("token");
  // With another access it is to be done again.
  await part.getByRole("radio", { name: /The access that rclone shares/ }).check();
  await expect(part.getByText("Signed in.")).toBeHidden();
  expect(told.ended).toContain("one-3");
  await part.getByRole("button", { name: "Sign in to Google Drive" }).click();
  await expect(leads).toBeVisible();
  expect(told.begun[3].options.scope).toBe("drive");
  expect(told.begun[3].options).not.toHaveProperty("client_id");
  expect(told.begun[3].secrets).not.toHaveProperty("client_secret");
});

test("a sign-in ends by itself in a browser on the same machine, or says why it did not", async ({ page }) => {
  const told = await signInsAnswered(page);
  await logIn(page);
  await page.goto("/#/storages/new");
  await page.getByRole("button", { name: /^Dropbox/ }).click();
  const part = page.locator(".sign-in");
  const wrong = part.locator(":scope > .error");
  // Nothing to prepare for the other services: only the sign-in.
  await expect(part.getByRole("radio")).toHaveCount(0);
  await part.getByRole("button", { name: "Sign in to Dropbox" }).click();
  await expect(part.getByRole("link", { name: "Open Dropbox" })).toBeVisible();
  await expect(part.getByText("The program that asks there is called rclone: it is what QuickRest reaches the clouds with.")).toBeVisible();
  told.now = { state: "failed", code: "sign_in_refused", params: { text: "access_denied" } };
  await expect(wrong).toHaveText(/The access was not approved/);
  told.now = { state: "waiting" };
  await part.getByRole("button", { name: "Sign in to Dropbox" }).click();
  await expect(wrong).toHaveText("");
  told.now = { state: "done" };
  await expect(part.getByText("Signed in. Save the storage to use it.")).toBeVisible();
  // Given up with its form: the one under way is left to end by itself, and is asked for no more.
  told.now = { state: "waiting" };
});

test("a storage that was signed in to keeps its sign-in, and can have another", async ({ page }) => {
  const drive = { id: "drive000", name: "My Drive", kind: "rclone", rclone_type: "drive", location: "", options: { client_id: "me", scope: "drive.file" }, secret_set: ["client_secret", "token"], max_concurrent: 2, rev: "r1" };
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "basic";
    config.storages.push({ ...config.storages[0], ...drive });
  });
  const told = await signInsAnswered(page);
  await logIn(page);
  await page.goto("/#/storages");
  await page.locator(".card", { hasText: "My Drive" }).getByRole("button", { name: "Edit" }).click();
  const part = page.locator(".sign-in");
  const wrong = part.locator(":scope > .error");
  await expect(part.getByText("Signed in", { exact: true })).toBeVisible();
  // The token is nobody's choice: the simple page has no reason to show the options that nobody touched.
  await expect(page.getByText(/^Advanced options/)).toHaveCount(0);
  // Saved as it is, the token and the secret stay, and so does the permission.
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() => told.saved.length).toBe(1);
  expect(told.saved[0]).toMatchObject({ options: { client_id: "me", scope: "drive.file" }, secrets: { client_secret: null, token: null } });
  expect(told.saved[0]).not.toHaveProperty("sign_in");
  // Again, with the secret that the core has.
  await part.getByRole("button", { name: "Sign in again" }).click();
  await expect(part.getByRole("textbox", { name: "The address" })).toBeVisible();
  expect(told.begun[0]).toMatchObject({ storage: "drive000", secrets: { client_secret: null } });
  // With another access the token there is of no use, and the whole Drive is asked for: the files made with the
  // one before would not be seen.
  await part.getByRole("button", { name: "Cancel" }).click();
  await part.getByRole("textbox", { name: "Client ID" }).fill("another");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(wrong).toHaveText("Sign in first.");
  await part.getByRole("button", { name: "Sign in to Google Drive" }).click();
  await expect.poll(() => told.begun.length).toBe(2);
  expect(told.begun[1].options).toMatchObject({ client_id: "another", scope: "drive" });
});

test("a storage on OneDrive asks for a folder of its own, or for the whole when somebody says so", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => (config.settings.ui_mode = "basic"));
  const told = await signInsAnswered(page);
  await logIn(page);
  await page.goto("/#/storages/new");
  await page.getByRole("button", { name: /^Microsoft OneDrive/ }).click();
  const part = page.locator(".sign-in");
  const wrong = part.locator(":scope > .error");
  const whole = part.getByRole("switch", { name: /Let it see the whole OneDrive/ });
  await expect(whole).not.toBeChecked();
  // Nothing to look for elsewhere, nor to write: the drive is found by itself.
  for (const field of ["token", "drive id", "drive type", "access scopes", "region", "tenant"]) await expect(page.getByLabel(field, { exact: true })).toHaveCount(0);
  await part.getByRole("button", { name: "Sign in to Microsoft OneDrive" }).click();
  const leads = part.getByRole("link", { name: "Open Microsoft OneDrive" });
  await expect(leads).toHaveAttribute("href", "https://accounts.example.com/auth?state=one-1");
  await expect(part.getByText("Sign in on the page of Microsoft OneDrive, and approve.")).toBeVisible();
  await expect(part.getByText(/is called rclone/)).toBeVisible();
  expect(told.begun[0]).toMatchObject({ kind: "rclone", rclone_type: "onedrive", options: { access_scopes: "Files.ReadWrite.AppFolder offline_access", hard_delete: "true" } });
  expect(await overflows(page)).toEqual([]);
  // The whole is another permission, and so another sign-in.
  await part.getByText("Let it see the whole OneDrive").click();
  await expect(leads).toBeHidden();
  expect(told.ended).toEqual(["one-1"]);
  await part.getByRole("button", { name: "Sign in to Microsoft OneDrive" }).click();
  await expect(leads).toHaveAttribute("href", "https://accounts.example.com/auth?state=one-2");
  expect(told.begun[1].options.access_scopes).toBe("Files.ReadWrite offline_access");
  // An account that has no such folder: what to do.
  await part.getByText("Let it see the whole OneDrive").click();
  await part.getByRole("button", { name: "Sign in to Microsoft OneDrive" }).click();
  told.now = { state: "failed", code: "onedrive_no_folder", params: { text: "graph.microsoft.com: HTTP 403 Access denied" } };
  await expect(wrong).toHaveText("This account gives a program no folder of its own. Let it see the whole OneDrive, and sign in again. (graph.microsoft.com: HTTP 403 Access denied) (QR-3063)");
  told.now = { state: "waiting" };
  await part.getByRole("button", { name: "Sign in to Microsoft OneDrive" }).click();
  told.now = { state: "done" };
  await expect(part.getByText("Signed in. Save the storage to use it.")).toBeVisible();
  await page.getByRole("button", { name: "Save and test" }).click();
  await expect.poll(() => told.saved.length).toBe(1);
  expect(told.saved[0]).toMatchObject({ sign_in: "one-4", options: { access_scopes: "Files.ReadWrite.AppFolder offline_access" } });
  expect(told.saved[0].secrets).toEqual({});
});

test("a storage on OneDrive stays where it is, and a drive written by hand is asked for as rclone does", async ({ page }) => {
  const place = { access_scopes: "Files.ReadWrite.AppFolder offline_access", drive_id: "d1", drive_type: "personal", hard_delete: "true", root_folder_id: "f1" };
  const mine = { id: "onedrv00", name: "My OneDrive", kind: "rclone", rclone_type: "onedrive", location: "", options: place, secret_set: ["token"], max_concurrent: 2, rev: "r1" };
  await answerWith(page, "/api/v1/config", (config) => {
    config.settings.ui_mode = "advanced";
    config.storages.push({ ...config.storages[0], ...mine }, { ...config.storages[0], ...mine, id: "onedrv01", name: "All of it", options: { drive_id: "d2", drive_type: "business" } });
  });
  const told = await signInsAnswered(page);
  await logIn(page);
  const edit = async (name) => {
    await page.goto("/#/storages");
    await page.locator(".card", { hasText: name }).getByRole("button", { name: "Edit" }).click();
  };
  await edit("My OneDrive");
  const part = page.locator(".sign-in");
  await expect(part.getByText("It sees only a folder of its own in your OneDrive, Apps/rclone, and nothing else.")).toBeVisible();
  await expect(part.getByRole("switch")).toHaveCount(0);
  // What the sign-in set is there for who looks for it, and is no reason to open the options.
  const more = page.locator("details.advanced", { has: page.getByLabel("drive id", { exact: true }) });
  await expect(more).not.toHaveAttribute("open", "");
  // What it asks for is chosen above, and is not a line to write here too.
  await expect(page.getByLabel("access scopes", { exact: true })).toHaveCount(0);
  await part.getByRole("button", { name: "Sign in again" }).click();
  await expect(part.getByRole("textbox", { name: "The address" })).toBeVisible();
  expect(told.begun[0]).toMatchObject({ storage: "onedrv00", options: place, secrets: { token: null } });
  await part.getByRole("button", { name: "Cancel" }).click();
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() => told.saved.length).toBe(1);
  expect(told.saved[0].options).toEqual(place);
  expect(told.saved[0].secrets).toEqual({ token: null });
  await page.locator("#panel-close").click();
  // Made by hand before there was a sign-in: it is not known to ask for less, and nothing is added to it.
  await edit("All of it");
  await expect(part.getByText("It sees every file that your account does.")).toBeVisible();
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() => told.saved.length).toBe(2);
  expect(told.saved[1].options).toEqual({ drive_id: "d2", drive_type: "business" });
  await page.locator("#panel-close").click();
  // The library of a SharePoint, by its ID.
  await page.goto("/#/storages/new");
  await page.getByRole("button", { name: /^Microsoft OneDrive/ }).click();
  await page.getByText(/^Advanced options/).click();
  await page.getByLabel("drive id", { exact: true }).fill("b!lib");
  await part.getByRole("button", { name: "Sign in to Microsoft OneDrive" }).click();
  await expect.poll(() => told.begun.length).toBe(2);
  expect(told.begun[1].options).toMatchObject({ drive_id: "b!lib" });
  expect(told.begun[1].options).not.toHaveProperty("access_scopes");
});

test("the state of a plan that shows once its page is scrolled stands beside the way back, and is not a line with it", async ({ page }) => {
  await logIn(page);
  await page.goto("/#/plans");
  await page.getByText("Documents", { exact: true }).first().click();
  const crumb = page.locator("#crumb");
  await expect(crumb.locator(".state")).toBeHidden();
  // Down, once there is a page to go down.
  await expect(async () => {
    await page.evaluate(() => window.scrollTo(0, document.body.scrollHeight));
    await expect(crumb.locator(".state")).toBeVisible({ timeout: 500 });
  }).toPass();
  // In a line of text a link has to be told by more than its color.
  expect(await crumb.evaluate((node) => [...node.children].map((child) => getComputedStyle(child).display))).toEqual(["block", "flex"]);
  expect(await overflows(page)).toEqual([]);
});

test("what a cloud cannot do without is on the simple page", async ({ page }) => {
  await answerWith(page, "/api/v1/config", (config) => (config.settings.ui_mode = "basic"));
  await logIn(page);
  for (const [name, fields] of [[/^Google Cloud Storage/, ["service account credentials"]], [/^Zoho/, ["token"]]]) {
    await page.goto("/#/storages/new");
    await page.getByRole("button", { name }).first().click();
    for (const field of fields) await expect(page.getByLabel(field, { exact: true })).toBeVisible();
    await page.goto("/#/storages");
  }
});

test("what is deleted on a new cloud storage is gone, and a bucket of Google's is written in as it is made today", async ({ page }) => {
  const sent = [];
  await answerWith(page, "/api/v1/config", (config) => (config.settings.ui_mode = "basic"));
  await page.route("**/api/v1/storages", (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    sent.push(route.request().postDataJSON().options);
    return route.fulfill({ status: 400, json: { error: "invalid_config", problems: [] } });
  });
  await logIn(page);
  // OneDrive is not saved before somebody signs in to it.
  for (const [name, choice, on, saved] of [[/^Microsoft OneDrive/, /^hard delete/, true, false], [/^Mega/, /^hard delete/, true, true], [/^Google Cloud Storage/, /^bucket policy only/, true, true], [/^PikPak/, /^use trash/, false, false]]) {
    await page.goto("/#/storages/new");
    const panel = page.getByRole("dialog", { name: "New storage" });
    await panel.getByRole("button", { name }).first().click();
    await expect(panel.getByRole("switch", { name: choice })).toBeChecked({ checked: on });
    if (saved) await panel.getByRole("button", { name: "Save and test" }).click();
    await page.goto("/#/storages");
  }
  expect(sent).toEqual([{ hard_delete: "true" }, { bucket_policy_only: "true" }]);
});

/** The files that are ready to download, as the core would tell them: list() gives them, with "Documents" for
 * their plan unless they say another repository. changed(method, route) answers what is asked beside. */
async function readyToDownload(page, list, changed = (method, route) => route.fallback()) {
  let plan = "";
  await page.route("**/api/v1/archives", async (route) => {
    if (!plan) plan = (await (await page.request.get("/api/v1/config")).json()).plans.find((one) => one.name === "Documents").id;
    return route.fulfill({ json: { archives: list().map((one) => ({ repo: plan, ...one })), hours: 24 } });
  });
  await page.route(/\/api\/v1\/repos\/[a-z0-9]{8}\/archives(\/[a-z0-9]+)?$/, (route) => changed(route.request().method(), route));
}

test("a folder is downloaded at once or prepared first, and what is ready says for how long", async ({ page }) => {
  let revision = 1;
  const now = Date.now() / 1000;
  const long = "a-folder-with-a-name-longer-than-the-screen-of-a-phone-and-then-some-more-of-it";
  const one = { id: "aaaaaaaaaaaa", snapshot: "abcd1234", path: `/srv/${long}`, archive: "tar", name: `${long}.tar`, size: 5 * 1024 ** 3, made: now - 3600, ends: now + 5 * 3600, by: "anna" };
  let ready = [one];
  const asked = [];
  let answer = { status: 409, json: { error: "state_changing", problems: [] } };
  await answerWith(page, "/api/v1/status", (status) => (status.archives = revision));
  await readyToDownload(page, () => ready, (method, route) => {
    asked.push([method, route.request().postDataJSON()]);
    if (method === "DELETE") ready = [];
    return route.fulfill(method === "DELETE" ? { json: {} } : answer);
  });
  await logIn(page);
  await page.goto("/#/plans");
  await page.getByText("Documents", { exact: true }).first().click();
  const card = page.locator(".card", { hasText: "Ready to download" });
  await expect(card.locator("li")).toHaveCount(1);
  await expect(card).toContainText("5 GiB");
  await expect(card).toContainText("by anna");
  await expect(card).toContainText("deleted in 5 hours");
  await expect(card.getByRole("link", { name: "Download" })).toHaveAttribute("href", /\/archives\/aaaaaaaaaaaa$/);
  expect(await overflows(page)).toEqual([]);

  // A file goes at once; a folder asks how, with what each way means.
  await page.getByRole("button", { name: "Browse", exact: true }).first().click();
  const dialog = page.getByRole("dialog");
  await dialog.locator("table.files").getByRole("button", { name: "Download" }).first().click();
  await expect(dialog.getByText("Prepared first")).toBeVisible();
  const atOnce = dialog.getByRole("link", { name: "Download now" });
  await expect(atOnce).toHaveAttribute("href", /\/download\?snapshot=[0-9a-f]+&path=[^&]+&archive=zip$/);
  await dialog.getByText("TAR", { exact: true }).click();
  await expect(atOnce).toHaveAttribute("href", /&archive=tar$/);
  expect(await overflows(page)).toEqual([]);
  // Refused, it says why and asks again.
  await dialog.getByRole("button", { name: "Prepare it" }).click();
  await expect(dialog.getByRole("alert")).not.toBeEmpty();
  answer = { status: 202, json: { id: 1, kind: "archive" } };
  await dialog.getByRole("button", { name: "Prepare it" }).click();
  await expect(dialog.locator("table.files")).toBeVisible();
  expect(asked[1]).toEqual(["POST", { snapshot: expect.stringMatching(/^[0-9a-f]+$/), path: expect.stringMatching(/^\//), archive: "tar" }]);
  await expect(page.locator("#toasts")).toContainText("is being prepared: you are told when it is ready.");
  await page.keyboard.press("Escape");

  // Another one is made: the card has it without the page being opened again.
  ready = [{ ...one, id: "aaaaaaaaaaab", name: "photos.zip", archive: "zip" }, one];
  revision = 2;
  await expect(card.locator("li")).toHaveCount(2);
  await card.getByRole("button", { name: "Delete now" }).first().click();
  await expect(card).toBeHidden();
  expect(asked.at(-1)[0]).toBe("DELETE");
});

test("who has a file prepared may have a notification once it is ready, where notifications go somewhere", async ({ page }) => {
  const settings = { notify_on: "failure", notify_format: "ntfy", notify_set: true, email_host: "", email_to: [] };
  await answerWith(page, "/api/v1/config", (config) => Object.assign(config.settings, settings));
  const asked = [];
  await page.route("**/api/v1/repos/abcdefgh/archives", (route) => {
    asked.push(route.request().postDataJSON());
    return route.fulfill({ status: 202, json: { id: 1, kind: "archive" } });
  });
  await logIn(page);
  const dialog = page.getByRole("dialog", { name: "Download films" });
  const choice = dialog.getByRole("switch", { name: /^Send a notification too/ });
  const open = async () => {
    await page.evaluate(() => refresh());
    await page.evaluate(() => downloadDialog("abcdefgh", "abcd1234", { path: "/srv/films", type: "dir" }, closeDialog));
    await expect(dialog.getByRole("button", { name: "Prepare it" })).toBeVisible();
  };
  await open();
  await expect(choice).not.toBeChecked();
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, "#dialog")).toEqual([]);
  await dialog.getByRole("button", { name: "Prepare it" }).click();
  await expect(dialog).toBeHidden();
  await open();
  await dialog.locator(".toggle").click();
  await expect(choice).toBeChecked();
  await dialog.getByRole("button", { name: "Prepare it" }).click();
  await expect(dialog).toBeHidden();
  expect(asked).toEqual([{ snapshot: "abcd1234", path: "/srv/films", archive: "zip" }, { snapshot: "abcd1234", path: "/srv/films", archive: "zip", notify: true }]);
  // Not where nobody would be told, nor where every operation is told anyway.
  for (const other of [{ notify_on: "never" }, { notify_on: "always" }, { notify_on: "failure", notify_set: false }, { notify_format: "email", notify_set: true }]) {
    Object.assign(settings, other);
    await open();
    await expect(choice).toHaveCount(0);
  }
  Object.assign(settings, { email_host: "mail.example.com", email_to: ["ann@example.com"] });
  await open();
  await expect(choice).toHaveCount(1);
});

test("a large file is asked about too, and at once has its size", async ({ page }) => {
  await logIn(page);
  await page.evaluate(() => downloadDialog("abcdefgh", "abcd1234", { path: "/srv/a film.mkv", type: "file", size: 5000000000 }, closeDialog));
  const dialog = page.getByRole("dialog", { name: "Download a film.mkv" });
  await expect(dialog).toContainText("4.7 GiB");
  await expect(dialog.getByRole("link", { name: "Download now" })).toHaveAttribute("href", "/api/v1/repos/abcdefgh/download?snapshot=abcd1234&path=%2Fsrv%2Fa%20film.mkv&size=5000000000");
  // How large a folder will be nobody knows, and that is said.
  await expect(dialog).toContainText("lasts as long as the storage takes to give it. Leave the browser open");
  await page.evaluate(() => downloadDialog("abcdefgh", "abcd1234", { path: "/srv/films", type: "dir" }, closeDialog));
  await expect(page.getByRole("dialog", { name: "Download films" })).toContainText("with no size to show");
  expect(await overflows(page)).toEqual([]);
});

test("what was prepared is found from the message, the dashboard and its operation, as long as it is there", async ({ page }) => {
  const now = Date.now() / 1000;
  const one = { id: "aaaaaaaaaaaa", snapshot: "abcd1234", path: "/srv/photos", archive: "zip", name: "photos.zip", size: 5 * 1024 ** 2, made: now, ends: now + 24 * 3600, by: "anna" };
  const op = (id, status) => ({ id, kind: "archive", plan: null, repo: "", status, queued: now, started: now, ended: status === "running" ? null : now, trigger: "manual", progress: {}, summary: { path: "/srv/photos", archive: "zip", snapshot_id: "abcd1234", ...(status === "success" ? { ready: one.id, size: one.size } : {}) }, log: [] });
  let running = true;
  let ready = [];
  const asked = [];
  await readyToDownload(page, () => ready, (method, route) => {
    // Only Firefox asks for a download where a test sees it.
    if (method === "GET") return route.fulfill({ headers: { "Content-Disposition": 'attachment; filename="photos.zip"' }, body: "a zip" });
    asked.push([method, route.request().postDataJSON()]);
    return route.fulfill({ status: 202, json: { id: 778, kind: "archive", status: "queued" } });
  });
  const repo = async () => (await (await page.request.get("/api/v1/config")).json()).plans.find((plan) => plan.name === "Documents").id;
  await answerWith(page, "/api/v1/status", (status) => {
    status.archives = ready.length;
    status.operations = running ? [{ ...op(777, "running"), repo: status.plans[0].id }] : [];
  });
  await page.route(/\/api\/v1\/operations(\/777|\?limit=\d+)$/, async (route) => {
    const ended = { ...op(777, "success"), repo: await repo() };
    return route.fulfill({ json: route.request().url().endsWith("/777") ? ended : running ? [] : [ended] });
  });
  await logIn(page);
  // While it is made: which one, and nothing to take yet.
  const under = page.locator(".op", { hasText: "File to download" });
  await expect(under).toContainText("/srv/photos");
  const card = page.locator(".card", { hasText: "Ready to download" });
  await expect(card).toBeHidden();
  // Ready: the message has it at hand, and so has the dashboard, for who comes back later.
  running = false;
  ready = [one];
  const toast = page.locator("#toasts .toast", { hasText: "photos is ready to download." });
  const [taken] = await Promise.all([page.waitForEvent("download"), toast.getByRole("button", { name: "Download" }).click()]);
  expect(taken.url()).toMatch(/\/archives\/aaaaaaaaaaaa$/);
  await expect(card).toContainText("photos.zip");
  await expect(card.getByRole("link", { name: "Documents" })).toHaveAttribute("href", /^#\/plans\/[a-z0-9]{8}$/);
  await expect(card.getByRole("link", { name: "Download" })).toHaveAttribute("href", /\/archives\/aaaaaaaaaaaa$/);
  expect(await overflows(page)).toEqual([]);
  // Its operation offers it too; once it is gone, that is said in its place.
  await page.evaluate(() => showOperation(777));
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("link", { name: "Download" })).toHaveAttribute("href", /\/archives\/aaaaaaaaaaaa$/);
  await expect(dialog.getByRole("button", { name: "Prepare it again" })).toHaveCount(0);
  await page.keyboard.press("Escape");
  ready = [];
  await expect(card).toBeHidden();
  await page.evaluate(() => showOperation(777));
  await expect(dialog).toContainText("This file is not there any more");
  await expect(dialog.getByRole("link", { name: "Download" })).toHaveCount(0);
  // The same one, of the same snapshot, is a click away.
  expect(await overflows(page)).toEqual([]);
  await dialog.getByRole("button", { name: "Prepare it again" }).click();
  await expect.poll(() => asked).toEqual([["POST", { snapshot: "abcd1234", path: "/srv/photos", archive: "zip" }]]);
});

test("how fast a running operation goes is said, beside the time that is left", async ({ page }) => {
  const MIB = 1024 ** 2;
  let progress = { phase: "backup", percent_done: 0.45, bytes_done: 1228.8 * MIB, total_bytes: 2764.8 * MIB, files_done: 123, total_files: 456, bytes_per_second: 85 * MIB, seconds_remaining: 18 };
  await answerWith(page, "/api/v1/status", (status) => {
    const { id } = status.plans[0];
    status.operations = [{ id: 779, kind: "backup", plan: id, repo: id, status: "running", queued: 1, started: 1, progress }];
  });
  await logIn(page);
  const row = page.locator(".op").first();
  await expect(row).toContainText("45% · 1.2 GiB / 2.7 GiB · File 123 of 456 · 85 MiB/s · 18s left");
  // On a narrow screen the line does not end between a number and its unit.
  expect(await row.locator("p").first().textContent()).toContain("· 85\u00a0MiB/s ·");
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".op")).toEqual([]);
  // It stands still: said too, and no time is made up.
  progress = { ...progress, bytes_per_second: 0, seconds_remaining: 0 };
  await expect(row).toContainText("File 123 of 456 · 0 B/s");
  await expect(row).not.toContainText("left");
  // Its disk was pulled out: what to do, and for how long it waits.
  progress = { phase: "replicas", disk_out: { storage: "USB disk", until: Math.floor(Date.now() / 1000) + 500 } };
  await expect(row.locator(".warn-text")).toHaveText(/^USB disk was unplugged\. Plug it in again before .*\d:\d\d.*, and this goes on from where it was\.$/);
  await expect(row.locator(".progress")).toHaveCount(0);
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".op .warn-text")).toEqual([]);
  // The server of a share went off.
  progress = { phase: "backup", share_out: { folder: "/mnt/a-nas-with-a-long-name/photos-of-every-summer", until: Math.floor(Date.now() / 1000) + 500 } };
  await expect(row.locator(".warn-text")).toHaveText(/^\/mnt\/a-nas-with-a-long-name\/photos-of-every-summer does not answer: the server of the share that it is on is off, perhaps\. This goes on from where it was if that is back before .*\d:\d\d.*\.$/);
  await expect(row.locator(".progress")).toHaveCount(0);
  expect(await overflows(page)).toEqual([]);
  // Too early to say, or an operation that has no bytes to count.
  progress = { phase: "verify", percent_done: 0.5, files_done: 5, total_files: 10 };
  await expect(row).toContainText("File 5 of 10");
  await expect(row).not.toContainText("/s");
  await expect(row.locator(".warn-text")).toHaveCount(0);
});

test("how far a copy, a check and a prune are is said, and of what the time that is left is", async ({ page }) => {
  const MIB = 1024 ** 2;
  let progress = { phase: "replicas", percent_done: 0.41, bytes_done: 1228.8 * MIB, estimate_bytes: 2969.6 * MIB, count: { what: "packs_copied", done: 75, total: 183 }, bytes_per_second: 12 * MIB, seconds_remaining: 140 };
  await answerWith(page, "/api/v1/status", (status) => {
    const { id } = status.plans[0];
    status.operations = [{ id: 779, kind: "backup", plan: id, repo: id, status: "running", queued: 1, started: 1, progress }];
  });
  await logIn(page);
  const row = page.locator(".op").first();
  const told = row.locator("p").first();
  // How large a copy is restic says, and the page how much of it is done, near enough: no packs beside that.
  await expect(told).toHaveText("41% · 1.2 GiB / 2.9 GiB ≈ · 12 MiB/s · 2m 20s left");
  // With other snapshots to come the time is that of this one.
  progress = { ...progress, seconds_remaining: undefined, step_seconds_remaining: 140 };
  await expect(told).toHaveText("41% · 1.2 GiB / 2.9 GiB ≈ · 12 MiB/s · 2m 20s left for this snapshot");
  // All of it read, and the last packs being written still: it is not at its end, and the bar sweeps.
  progress = { phase: "replicas", bytes_done: 2969.6 * MIB, estimate_bytes: 2969.6 * MIB, count: { what: "packs_copied", done: 183, total: 183 }, bytes_per_second: 12 * MIB };
  await expect(told).toHaveText("2.9 GiB / 2.9 GiB ≈ · 12 MiB/s");
  await expect(row.locator(".progress.unknown")).toHaveCount(1);
  progress = { phase: "prune", percent_done: 0.5, count: { what: "packs_repacked", done: 6, total: 12 }, step_seconds_remaining: 60 };
  await expect(told).toHaveText("50% · packs written again: 6 of 12 · 1m 0s left for this step");
  expect(await overflows(page)).toEqual([]);
  expect(await faintWords(page, ".op")).toEqual([]);
  progress = { percent_done: 0.03, count: { what: "packs", done: 1200, total: 40000 }, seconds_remaining: 9000 };
  await expect(told).toHaveText("3% · packs read: 1,200 of 40,000 · 2h 30m left");
  await expect(row.locator(".progress i")).toHaveAttribute("style", /width: 3%/);
  // What a newer restic counts has no words here: the share alone. And before it is known of how many, a bar that sweeps.
  progress = { percent_done: 0.5, count: { what: "things_done", done: 1, total: 2 } };
  await expect(told).toHaveText("50%");
  progress = { count: { what: "packs_copied", done: 0, total: null } };
  await expect(row.locator(".progress.unknown")).toHaveCount(1);
  await expect(row.locator("p")).toHaveCount(0);
});

test("a file that could not be prepared is told to who waits for it, with why", async ({ page }) => {
  const op = (status, more = {}) => ({ id: 777, kind: "archive", plan: null, repo: "", status, queued: 1, started: 1, ended: 2, trigger: "manual", progress: {}, summary: { path: "/srv/photos", archive: "zip", snapshot_id: "abcd1234" }, log: [], ...more });
  let running = op("queued", { progress: { phase: "waits_archive" } });
  await readyToDownload(page, () => []);
  await answerWith(page, "/api/v1/status", (status) => {
    status.operations = running ? [{ ...running, repo: status.plans[0].id }] : [];
  });
  await page.route(/\/api\/v1\/operations(\/777|\?limit=\d+)$/, async (route) => {
    const repo = (await (await page.request.get("/api/v1/config")).json()).plans.find((plan) => plan.name === "Documents").id;
    const ended = op("failed", { repo, error_code: "archive_no_room", error: "9 GiB are needed, and 1 GiB are free" });
    return route.fulfill({ json: route.request().url().endsWith("/777") ? ended : running ? [] : [ended] });
  });
  await logIn(page);
  const row = page.locator(".op", { hasText: "/srv/photos" });
  await expect(row).toContainText("Waiting for another file to be prepared");
  // How large a zip will be is not known: what goes in it is said.
  running = op("running", { progress: { phase: "archive", bytes_done: 1.5 * 1024 ** 3, from_bytes: 10 * 1024 ** 3 } });
  await expect(row).toContainText("1.5 GiB · from 10 GiB of files");
  await expect(row).toContainText("Writing the file");
  running = null;
  const told = page.locator("#toasts .toast", { hasText: "photos could not be prepared: There is not enough room" });
  await expect(told).toBeVisible();
  // Once there is room it is asked for again from its operation: nobody looks for it in the snapshot anew.
  await told.getByRole("button", { name: "Open" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("9 GiB are needed, and 1 GiB are free");
  await expect(dialog.getByRole("button", { name: "Prepare it again" })).toBeVisible();
});

test("who may only restore gives up a file that is being prepared, and stops a restore of their own", async ({ page }) => {
  const sent = [];
  const running = new Map([[777, ["archive", { summary: { path: "/srv/photos" } }]], [778, ["check", {}]], [779, ["restore", { yours: false }]], [780, ["restore", { yours: true, progress: { percent_done: 0.4 } }]]]);
  await answerWith(page, "/api/v1/auth", (auth) => (auth.roles = ["restorer"]));
  await answerWith(page, "/api/v1/status", (status) => {
    status.operations = [...running].map(([id, [kind, more]]) => ({ id, kind, plan: null, repo: status.plans[0].id, status: "running", queued: 1, started: 1, progress: {}, yours: false, ...more }));
  });
  await readyToDownload(page, () => [], (method, route) => {
    sent.push([method, route.request().url().split("/").pop()]);
    running.delete(777);
    return route.fulfill({ json: { stopped: 777 } });
  });
  await page.route("**/api/v1/operations/*/cancel", (route) => {
    sent.push([route.request().method(), route.request().url().split("/").at(-2)]);
    running.delete(780);
    return route.fulfill({ json: { ok: true } });
  });
  await logIn(page);
  // A check is not theirs to stop, nor the restore of somebody else.
  const rows = page.locator(".op");
  await expect(rows).toHaveCount(4);
  await expect(rows.getByRole("button", { name: "Cancel" })).toHaveCount(2);
  await rows.filter({ hasText: "/srv/photos" }).getByRole("button", { name: "Cancel" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Stop it" }).click();
  await expect(rows).toHaveCount(3);
  await rows.filter({ hasText: "40%" }).getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("dialog")).toContainText("The files it has written so far stay");
  await page.getByRole("dialog").getByRole("button", { name: "Stop it" }).click();
  await expect(rows).toHaveCount(2);
  await expect(rows.getByRole("button", { name: "Cancel" })).toHaveCount(0);
  expect(sent).toEqual([["DELETE", "777"], ["POST", "780"]]);
});

test("a link or a pipe in a backup is not offered for download, for it holds nothing", async ({ page }) => {
  await page.route(/\/api\/v1\/repos\/[a-z0-9]{8}\/ls\?/, (route) => {
    const entry = (name, type, size) => ({ name, type, path: `/srv/${name}`, size, mtime: "2026-01-01T10:00:00Z" });
    return route.fulfill({ json: { entries: [entry("a-folder", "dir", null), entry("a-file", "file", 5), entry("a-link", "symlink", null), entry("a-pipe", "fifo", null)], truncated: false } });
  });
  await logIn(page);
  await openPlan(page);
  await page.getByRole("button", { name: "Browse", exact: true }).first().click();
  const row = (name) => page.getByRole("dialog").getByRole("row", { name });
  await expect(row("a-folder").getByRole("button", { name: "Download" })).toBeVisible();
  await expect(row("a-file").getByRole("link", { name: "Download" })).toBeVisible();
  for (const name of ["a-link", "a-pipe"]) {
    await expect(row(name)).toBeVisible();
    await expect(row(name).getByText("Download")).toHaveCount(0);
  }
});

test("an older answer that comes last does not bring back what was deleted", async ({ page }) => {
  let revision = 1;
  const now = Date.now() / 1000;
  const made = (letter) => ({ id: letter.repeat(12), snapshot: "abcd1234", path: `/srv/${letter}`, archive: "zip", name: `${letter}.zip`, size: 1024, made: now, ends: now + 3600, by: "" });
  let ready = [made("a"), made("b"), made("c")];
  let late = null;
  await answerWith(page, "/api/v1/status", (status) => (status.archives = revision));
  await readyToDownload(page, () => ready, (method, route) => {
    ready = ready.slice(1);
    return route.fulfill({ json: {} });
  });
  // The list asked for after the first deletion comes once the second is over.
  await page.route("**/api/v1/archives", async (route) => {
    if (ready.length !== 2) return route.fallback();
    const plan = (await (await page.request.get("/api/v1/config")).json()).plans.find((one) => one.name === "Documents").id;
    const answer = { json: { archives: ready.map((one) => ({ ...one, repo: plan })), hours: 24 } };
    await new Promise((come) => (late = come));
    return route.fulfill(answer);
  });
  await logIn(page);
  await page.goto("/#/plans");
  await page.getByText("Documents", { exact: true }).first().click();
  const card = page.locator(".card", { hasText: "Ready to download" });
  await expect(card.locator("li")).toHaveCount(3);
  await card.getByRole("button", { name: "Delete now" }).nth(0).click();
  await expect.poll(() => late !== null).toBe(true);
  await card.getByRole("button", { name: "Delete now" }).nth(1).click();
  await expect(card.locator("li")).toHaveCount(1);
  const last = page.waitForResponse((answer) => answer.url().endsWith("/api/v1/archives"));
  late();
  await (await last).finished();
  await page.evaluate(() => new Promise((drawn) => requestAnimationFrame(() => requestAnimationFrame(drawn))));
  await expect(card.locator("li")).toHaveCount(1);
  await expect(card).toContainText("c.zip");
});

test("the name that is being written stays while another setting is saved", async ({ page }) => {
  const sent = [];
  let go = null;
  await page.route("**/api/v1/settings", async (route) => {
    sent.push(route.request().postDataJSON());
    if (sent.length === 1) await new Promise((answered) => (go = answered));
    return route.fulfill({ json: {} });
  });
  await logIn(page);
  await page.goto("/#/settings/general");
  const name = page.locator('[data-field="instance_name"] input');
  await page.locator('[data-field="archive_hours"]').getByRole("combobox").selectOption({ label: "1 hour" });
  await expect.poll(() => go !== null).toBe(true);
  await name.pressSequentially("Attic");
  go();
  await expect(page.locator("#toasts")).toContainText("Saved");
  await expect(name).toHaveValue("Attic");
  await expect(name).toBeFocused();
  await name.blur();
  await expect.poll(() => sent.length).toBe(2);
  expect(sent[1].instance_name).toBe("Attic");
  // The page drew itself again once that was saved, and does so for any other setting: nobody is writing now.
  await expect(name).toHaveValue("");
  await name.pressSequentially("B");
  await name.press("Backspace");
  await name.blur();
  await page.locator('[data-field="archive_hours"]').getByRole("combobox").selectOption({ label: "1 hour" });
  await expect.poll(() => sent.length).toBe(3);
  await expect(page.locator('[data-field="archive_hours"]').getByRole("combobox")).toHaveValue("24");
});

test("how long what is prepared stays is chosen in the settings", async ({ page }) => {
  const sent = [];
  await page.route("**/api/v1/settings", (route) => {
    sent.push(route.request().postDataJSON());
    return route.fulfill({ json: {} });
  });
  await logIn(page);
  await page.goto("/#/settings/general");
  const row = page.locator('[data-field="archive_hours"]');
  await expect(row.getByRole("combobox")).toHaveValue("24");
  await row.getByRole("combobox").selectOption({ label: "1 hour" });
  await expect.poll(() => sent.length).toBe(1);
  expect(sent[0].archive_hours).toBe(1);
  // The page is drawn again once that is saved.
  await expect(page.locator("#toasts")).toContainText("Saved");
  // Every other save of the settings keeps it.
  const name = page.locator('[data-field="instance_name"] input');
  await name.fill("Another name");
  await name.blur();
  await expect.poll(() => sent.length).toBe(2);
  expect(sent[1].archive_hours).toBe(24);
});
