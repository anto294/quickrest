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

  // A plan of the folder to back up, saved and run at once.
  await page.goto("/#/plans/new");
  await page.getByLabel("Name").fill("Documents");
  await page.getByLabel("What to back up").fill(path.join(root, "data", "docs"));
  await page.getByRole("button", { name: "Next" }).click();
  await expect(page.getByRole("heading", { name: "Where", level: 2 })).toBeVisible();

  // No global key yet: set in the step itself, generated, without losing the plan written.
  await page.getByRole("button", { name: "Set the key" }).click();
  const keyDialog = page.getByRole("dialog");
  await keyDialog.getByLabel("Current password").fill("e2e-password-123");
  await keyDialog.getByRole("button", { name: "Set the key" }).click();
  // The key made is shown once, read only, then the dialog is closed.
  const shown = page.locator("dialog[open]").filter({ has: page.locator("input.key-shown") });
  await expect(shown.locator("input.key-shown")).not.toBeEmpty();
  await shown.getByRole("button", { name: "Close" }).last().click();
  await expect(page.getByRole("button", { name: "Set the key" })).toHaveCount(0);

  for (const step of ["When", "Retention", "Summary"]) {
    await page.getByRole("button", { name: "Next" }).click();
    await expect(page.getByRole("heading", { name: step, level: 2 })).toBeVisible();
  }
  await expect(page.getByText(/back up .*docs to Local folder/)).toBeVisible();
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
