// @ts-check
// A disk that dies, from the page and with the real engine: the copy of the plan takes the place of its
// repository, and fills the empty disk that is put where the old one was.
const fs = require("node:fs");
const path = require("node:path");
const { test, expect } = require("@playwright/test");

const root = /** @type {string} */ (process.env.E2E_ROOT);
// What a request that changes something carries.
const headers = { "X-Requested-With": "fetch" };

test("a storage is lost: its copy takes the place of the repository, and fills a new disk there", async ({ page }) => {
  await page.goto("/");
  await page.getByLabel("Username").fill("e2e");
  await page.getByLabel("Password", { exact: true }).fill("e2e-password-123");
  await page.getByRole("button", { name: "Log in" }).click();
  await expect(page.getByRole("heading", { name: "Dashboard" })).toBeVisible();
  const read = async (address) => (await page.request.get(`/api/v1/${address}`)).json();
  const post = async (address, data) => {
    const answer = await page.request.post(`/api/v1/${address}`, { headers, data });
    expect(answer.ok(), `${address}: ${await answer.text()}`).toBe(true);
    return answer.json();
  };
  const idle = () => expect.poll(async () => (await read("status")).operations.length, { timeout: 180_000 }).toBe(0);
  // When each backup in a repository was made: a copy of one has its time.
  const made = async (repo) => (await read(`repos/${repo}/snapshots`)).map((snap) => snap.time);
  const [one, two, gone] = ["one", "two", "gone"].map((name) => path.join(root, "repos", `lost-${name}`));
  const mine = [];
  try {
    for (const [name, folder] of [["Disk one", one], ["Disk two", two]]) {
      fs.mkdirSync(folder, { recursive: true });
      mine.push(["storages", (await post("storages", { name, kind: "local", location: folder })).storage.id]);
    }
    const [first, second] = mine.map(([, id]) => id);
    const document = { name: "Twice", storage: first, path: "twice", paths: [path.join(root, "data", "docs")], replicas: [{ storage: second, path: "twice" }] };
    const { plan } = await post("plans", document);
    mine.unshift(["plans", plan.id]);
    await idle();
    await post(`plans/${plan.id}/run`);
    await idle();
    expect(await made(plan.id)).toHaveLength(1);

    // The disk is dead, and an empty one is in its place.
    fs.renameSync(one, gone);
    fs.mkdirSync(one);
    await post(`repos/${plan.id}/test`);
    await page.goto(`/#/plans/${plan.id}`);
    await page.reload();
    await page.getByRole("button", { name: "Use the copy" }).click();
    const dialog = page.getByRole("dialog", { name: "Make this copy the main repository?" });
    await expect(dialog.getByText(/^It has one snapshot, of /)).toBeVisible();
    await dialog.getByRole("button", { name: "Make it the main repository" }).click();
    await expect(page.locator("#toasts")).toContainText("Twice now backs up to Disk two / twice.");
    await expect(page.locator(".fact", { hasText: "Where" }).getByRole("link", { name: "Disk two" })).toBeVisible();
    await expect(page.locator("tbody .row-actions")).toHaveCount(1);

    // The one of before is a copy now, to be made there: the next backup fills it.
    const missing = page.locator("#banners .banner", { hasText: "Copy: the repository is not where it should be" });
    await missing.getByRole("button", { name: "Create the repository" }).click();
    await page.getByRole("dialog").getByRole("button", { name: "Create the repository" }).click();
    await expect(page.locator("#toasts")).toContainText("Repository created.");
    await idle();
    await post(`plans/${plan.id}/run`);
    await idle();
    const [copy] = (await read("config")).plans.find((other) => other.id === plan.id).replicas;
    const main = await made(plan.id);
    expect(main).toHaveLength(2);
    expect(await made(copy.id)).toEqual(main);
  } finally {
    await idle();
    for (const [kind, id] of mine) await page.request.delete(`/api/v1/${kind}/${id}`, { headers });
    for (const folder of [one, two, gone]) fs.rmSync(folder, { recursive: true, force: true });
  }
});
