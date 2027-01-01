// @ts-check
// The way a new install is used first, in the page alone: log in, choose the basic mode,
// add a local storage, write a plan, back it up now, find the snapshot and restore its file
// into a new folder; then the file restored is read on disk. Then the file is changed and
// put back where it was from the same snapshot, the changed one kept beside it.
const fs = require("node:fs");
const path = require("node:path");
const { test, expect } = require("@playwright/test");

const root = /** @type {string} */ (process.env.E2E_ROOT);

/** Log in with the test account. */
async function logIn(page) {
  await page.goto("/");
  await page.getByLabel("Username").fill("e2e");
  await page.getByLabel("Password", { exact: true }).fill("e2e-password-123");
  await page.getByRole("button", { name: "Log in" }).click();
}

test("a backup made in the page is restored from it", async ({ page }) => {
  await logIn(page);

  // The first time in: how much the page shows.
  await page.getByRole("button", { name: /^Basic/ }).click();
  await expect(page.getByRole("heading", { name: "Dashboard" })).toBeVisible();

  // A local folder as the storage.
  await page.goto("/#/storages/new");
  await page.getByRole("button", { name: /^Local folder/ }).click();
  await page.getByLabel("Folder").fill(path.join(root, "repos"));
  await page.getByRole("button", { name: "Save and test" }).click();
  const added = page.getByRole("dialog", { name: "New storage" });
  await expect(added.getByRole("button", { name: "New plan on it" })).toBeVisible();
  await expect(added.getByRole("status")).toContainText("Connected");
  await added.getByRole("button", { name: "Done" }).click();

  // A plan of the folder to back up: its name is proposed, and what a backup would take counted.
  await page.goto("/#/plans/new");
  const folders = page.getByLabel("What to back up");
  await folders.fill(path.join(root, "data", "docs"));
  await expect(page.getByLabel("Name")).toHaveValue("Docs");
  await expect(page.locator(".folder-count")).toContainText("A backup would take1 file, 31 B");
  await page.getByLabel("Name").fill("Documents");
  await page.getByRole("button", { name: "Next: Where" }).click();
  await expect(page.getByRole("heading", { name: "Where", level: 2 })).toBeVisible();
  await expect(page.getByLabel("Folder in the storage")).toHaveValue("Documents");

  // No global key yet: the list says so, and a plan saved without one comes back here. It is set
  // in the part itself, generated, without losing the plan written.
  const plan = page.getByRole("region", { name: "The plan" });
  await expect(plan.getByRole("button", { name: /^Where.*The encryption key is not set yet/s })).toBeVisible();
  await page.getByRole("button", { name: "Next: When" }).click();
  await expect(page.locator('[data-field="own_key"] .field-error')).toHaveText("No global encryption key is set. (QR-4044)");
  await page.getByRole("button", { name: "Set the key" }).click();
  const keyDialog = page.getByRole("dialog");
  await keyDialog.getByLabel("Current password").fill("e2e-password-123");
  await keyDialog.getByRole("button", { name: "Set the key" }).click();
  // The key made is shown once, read only, then the dialog is closed.
  const shown = page.locator("dialog[open]").filter({ has: page.locator("input.key-shown") });
  await expect(shown.locator("input.key-shown")).not.toBeEmpty();
  await shown.getByRole("button", { name: "Close" }).last().click();
  await expect(page.getByRole("button", { name: "Set the key" })).toHaveCount(0);
  await expect(plan.getByRole("button", { name: /^Where.*No copy elsewhere/s })).toBeVisible();

  for (const part of ["When", "Retention"]) {
    await page.getByRole("button", { name: `Next: ${part}` }).click();
    await expect(page.getByRole("heading", { name: part, level: 2 })).toBeVisible();
  }
  // The list says all of it; basic mode stops there.
  await expect(page.getByRole("button", { name: /^Next/ })).toHaveCount(0);
  for (const line of [/^What.*data\/docs.*1 file/s, /^Where.*Local folder \/ Documents/s, /^When.*Every day/s, /^Retention.*7 daily/s]) await expect(plan.getByRole("button", { name: line })).toBeVisible();
  await page.getByRole("button", { name: "Save and back up now" }).click();

  // The plan's page: the backup ends well and its snapshot is listed.
  await expect(page.getByRole("heading", { name: "Documents" })).toBeVisible();
  await expect(page.getByText(/Last good backup/)).toBeVisible({ timeout: 90_000 });
  const browse = page.getByRole("button", { name: "Browse", exact: true });
  await expect(browse).toHaveCount(1, { timeout: 30_000 });

  // The whole snapshot restored into a new folder under the restore root.
  await browse.click();
  const snapshot = page.getByRole("dialog");
  await expect(snapshot.getByRole("heading", { name: "Restore", level: 3 })).toBeVisible();
  await snapshot.getByRole("button", { name: "Restore", exact: true }).click();
  await expect(snapshot).toBeHidden();

  // On disk: the file as it was backed up.
  const restored = path.join(root, "restore");
  await expect
    .poll(() => restoredText(restored), { timeout: 60_000 })
    .toBe("hello from the end-to-end test\n");
});

test("a file changed since its backup is put back where it was", async ({ page }) => {
  const docs = path.join(root, "data", "docs");
  fs.writeFileSync(path.join(docs, "note.txt"), "changed after the backup\n");
  await logIn(page);
  await expect(page.getByRole("heading", { name: "Dashboard" })).toBeVisible();
  await page.goto("/#/plans");
  await page.getByText("Documents", { exact: true }).first().click();
  await page.getByRole("button", { name: "Browse", exact: true }).click();

  // Down to the folder of the file, then "Put back" on its row. Each folder is waited for
  // in the path shown: two folders of the same name may follow each other.
  const snapshot = page.getByRole("dialog");
  const parts = docs.split("/").filter(Boolean);
  for (const [depth, part] of parts.entries()) {
    await snapshot.locator("table.files").getByRole("button", { name: part, exact: true }).click();
    await expect(snapshot.locator(".path-crumbs button")).toHaveCount(depth + 2);
  }
  await snapshot.getByRole("row", { name: /note\.txt/ }).getByRole("button", { name: "Put back" }).click();
  await expect(page.getByRole("heading", { name: "Put back note.txt" })).toBeVisible();

  // Nothing is written before the preview: it names the one file to replace.
  await expect(snapshot.getByRole("button", { name: "Restore", exact: true })).toHaveCount(0);
  await snapshot.getByRole("button", { name: "Preview", exact: true }).click();
  await expect(snapshot.locator(".restore-preview")).toContainText(path.join(docs, "note.txt"));
  await expect(snapshot.locator(".restore-preview .diff-tile").nth(1)).toContainText("~1");

  // Over files: the password again.
  await snapshot.getByLabel("Current password").fill("e2e-password-123");
  await snapshot.getByRole("button", { name: "Restore", exact: true }).click();
  await expect(snapshot).toBeHidden();

  // On disk: the file as it was backed up, and the changed one beside it.
  await expect
    .poll(() => textOf(path.join(docs, "note.txt")), { timeout: 60_000 })
    .toBe("hello from the end-to-end test\n");
  const kept = fs.readdirSync(docs).filter((name) => name.startsWith("note.txt.before-restore-"));
  expect(kept).toHaveLength(1);
  expect(fs.readFileSync(path.join(docs, kept[0]), "utf8")).toBe("changed after the backup\n");
});

test("a folder prepared in the background is downloaded, goes on from where it broke off, and is deleted", async ({ page }) => {
  await logIn(page);
  await expect(page.getByRole("heading", { name: "Dashboard" })).toBeVisible();
  await page.goto("/#/plans");
  await page.getByText("Documents", { exact: true }).first().click();
  const ready = page.locator(".card", { hasText: "Ready to download" });
  await expect(ready).toBeHidden();
  // The folder at the top of the snapshot, whole.
  await page.getByRole("button", { name: "Browse", exact: true }).first().click();
  const dialog = page.getByRole("dialog");
  const top = path.join(root, "data").split("/").filter(Boolean)[0];
  await dialog.getByRole("row", { name: top }).getByRole("button", { name: "Download" }).click();
  await expect(dialog.getByRole("heading", { name: `Download ${top}` })).toBeVisible();
  await dialog.getByRole("button", { name: "Prepare it" }).click();
  // Back to the folders, and told when it is there.
  await expect(dialog.locator("table.files")).toBeVisible();
  await expect(page.locator("#toasts")).toContainText(`${top} is ready to download.`, { timeout: 60_000 });
  await page.keyboard.press("Escape");
  await expect(ready).toBeVisible();
  await expect(ready).toContainText(`${top}.zip`);
  await expect(ready).toContainText("deleted in 24 hours");
  const [download] = await Promise.all([page.waitForEvent("download"), ready.getByRole("link", { name: "Download" }).click()]);
  expect(download.suggestedFilename()).toBe(`${top}.zip`);
  const whole = fs.readFileSync(await download.path());
  // A zip, with the file and what was in it when it was backed up: its name is not compressed.
  expect(whole.subarray(0, 2).toString()).toBe("PK");
  expect(whole.includes("docs/note.txt")).toBe(true);
  // The rest of it alone, as a browser asks for it when the connection broke, through the gateway too.
  const address = await ready.getByRole("link", { name: "Download" }).getAttribute("href");
  const rest = await page.request.get(address, { headers: { Range: `bytes=${whole.length - 100}-` } });
  expect([rest.status(), rest.headers()["content-range"]]).toEqual([206, `bytes ${whole.length - 100}-${whole.length - 1}/${whole.length}`]);
  expect((await rest.body()).equals(whole.subarray(whole.length - 100))).toBe(true);
  // On the dashboard too, for who comes back later. Asked for again, it is not made again.
  await page.goto("/#/");
  await expect(ready).toContainText(`${top}.zip`);
  const [repo, id] = [address.split("/")[4], address.split("/").pop()];
  const { path: at, snapshot } = (await (await page.request.get("/api/v1/archives")).json()).archives[0];
  const again = await page.request.post(`/api/v1/repos/${repo}/archives`, { headers: { "X-Requested-With": "fetch" }, data: { snapshot, path: at, archive: "zip" } });
  const { id: number } = await again.json();
  const ended = async () => (await (await page.request.get(`/api/v1/operations/${number}`)).json());
  await expect.poll(async () => (await ended()).status, { timeout: 60_000 }).toBe("success");
  expect((await ended()).summary.ready).toBe(id);
  // On the disk it is root's alone (here, of who runs the test).
  const folder = path.join(root, "config", "downloads");
  const file = fs.readdirSync(folder).find((name) => name.endsWith(".data"));
  expect([fs.statSync(folder).mode & 0o777, fs.statSync(path.join(folder, file)).mode & 0o777]).toEqual([0o700, 0o600]);
  await ready.getByRole("button", { name: "Delete now" }).click();
  await expect(ready).toBeHidden();
  expect(fs.readdirSync(folder).filter((name) => !name.startsWith("."))).toEqual([]);
  expect((await page.request.get(address)).status()).toBe(404);
});

test("the key of a repository is changed, and the plan goes on with it", async ({ page }) => {
  await logIn(page);
  await expect(page.getByRole("heading", { name: "Dashboard" })).toBeVisible();
  await page.goto("/#/plans");
  await page.getByText("Documents", { exact: true }).first().click();
  await page.getByRole("tab", { name: "Repositories" }).click();
  const dialog = page.getByRole("dialog", { name: "Key of Documents" });
  const open = async () => {
    await page.locator(".repo-actions").getByRole("button", { name: "More" }).click();
    await page.getByRole("menuitem", { name: "Change the key" }).click();
    await expect(dialog).toBeVisible();
    await dialog.getByLabel("Current password").fill("e2e-password-123");
  };
  const change = () => dialog.getByRole("button", { name: "Change the key" }).click();

  // The answers that a small local repository does not give: a repository in use, a change
  // that goes on longer than its answer, an old key that stays.
  const address = /\/api\/v1\/repos\/[a-z0-9]{8}\/key$/;
  /** @type {{status: number, json: any}} */
  let answer = { status: 200, json: { repos: [{ repo: "x", ok: false, code: "repo_not_free" }], generated: true } };
  await page.route(address, (route) => route.fulfill(answer));
  await open();
  await change();
  await expect(dialog.getByRole("alert")).toContainText("Another operation is using the repository");
  answer = { status: 202, json: { running: true } };
  await change();
  await expect(dialog).toBeHidden();
  await expect(page.locator("#toasts")).toContainText("it goes on, and Activity shows when it ends");
  answer = { status: 200, json: { repos: [{ repo: "x", ok: true, code: "key_old_kept" }], generated: false } };
  await open();
  await change();
  await expect(dialog).toBeHidden();
  await expect(page.locator("#toasts")).toContainText("the old one could not be removed");
  await page.unroute(address);

  // A key of its own, generated: shown once, and the same when asked again. Changed for real, a key takes a
  // busy machine its time: each opening of the repository is made slow on purpose.
  const slowly = { timeout: 60_000 };
  await open();
  await dialog.getByText("Use the global key", { exact: true }).click();
  await change();
  const shown = page.locator("dialog[open] input.key-shown");
  await expect(shown).toHaveValue(/^[\w-]{32}$/, slowly);
  const key = await shown.inputValue();
  await page.getByRole("dialog").getByRole("button", { name: "Close" }).last().click();
  await open();
  await dialog.getByRole("button", { name: "Show the key" }).click();
  await expect(shown).toHaveValue(key);
  await page.getByRole("dialog").getByRole("button", { name: "Close" }).last().click();

  // The next backup opens the repository with it.
  const last = async () => (await (await page.request.get("/api/v1/operations?limit=1")).json())[0];
  const before = (await last()).id;
  await page.getByRole("button", { name: "Run it" }).click();
  await expect
    .poll(async () => {
      const op = await last();
      return op.id > before ? `${op.kind} ${op.status}` : "";
    }, { timeout: 60_000 })
    .toBe("backup success");

  // And back to the global key, as the other tests expect it.
  await expect(page.locator(".repo-row").getByText("Key of its own")).toBeVisible();
  await open();
  await dialog.getByText("Use the global key", { exact: true }).click();
  await change();
  await expect(dialog).toBeHidden(slowly);
  await expect(page.locator(".repo-row").getByText("Key of its own")).toHaveCount(0);
});

/** The text of a file, or "" while it is not there (set aside, the one of the backup not written yet). */
function textOf(file) {
  try {
    return fs.readFileSync(file, "utf8");
  } catch {
    return "";
  }
}

/** The text of the first note.txt restored under folder, or "" while there is none. */
function restoredText(folder) {
  const found = fs
    .readdirSync(folder, { recursive: true })
    .map(String)
    .find((name) => path.basename(name) === "note.txt");
  return found ? fs.readFileSync(path.join(folder, found), "utf8") : "";
}
