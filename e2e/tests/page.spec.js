// @ts-check
// The page itself, on a phone and on a desktop, in Chromium and in WebKit, the engine of
// Safari (the projects of playwright.config.js): nothing runs out of its box, and what beats
// goes on beating when its row is drawn again. They come after the tests of "flow", whose
// plan and snapshot they look at, and change nothing.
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

test("no page runs out of the screen", async ({ page }) => {
  await logIn(page);
  for (const [turn, name] of PAGES.entries()) {
    // A new address, not only a new fragment: the page is loaded, and what it reads has come.
    await page.goto(`/?page=${turn}#/${name}`, { waitUntil: "networkidle" });
    await expect(page.locator("#view > *").first()).toBeVisible();
    await expect(page.locator("#view .skeleton")).toHaveCount(0);
    expect(await overflows(page), `#/${name}`).toEqual([]);
  }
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

test("a notice keeps a long setting inside its box", async ({ page }) => {
  // A server where a restore over files is closed, but for a folder with a long name.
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
  await expect(snapshot.locator(".banner")).toContainText(`RESTORE_INPLACE_ROOTS=${LONG_ROOT}`);
  expect(await overflows(page)).toEqual([]);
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
    const json = (await response.json()).map((op) => ({ ...op, status: "failed", error_code: "repo_missing" }));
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
  const storage = editor.getByLabel("Storage", { exact: true }).first();
  await storage.selectOption(await storage.locator("option", { hasText: "Local folder" }).getAttribute("value"));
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
  await editor.getByRole("tab", { name: "Where" }).click();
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
