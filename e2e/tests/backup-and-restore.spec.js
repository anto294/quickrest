// @ts-check
// The way a new install is used first, in the page alone: log in, choose the basic mode,
// add a local storage, write a plan, back it up now, find the snapshot and restore its file
// into a new folder; then the file restored is read on disk.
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

/** The text of the first note.txt restored under folder, or "" while there is none. */
function restoredText(folder) {
  const found = fs
    .readdirSync(folder, { recursive: true })
    .map(String)
    .find((name) => path.basename(name) === "note.txt");
  return found ? fs.readFileSync(path.join(folder, found), "utf8") : "";
}
