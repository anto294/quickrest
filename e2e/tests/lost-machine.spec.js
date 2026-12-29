// @ts-check
// A machine that is lost, from the page and with the real engine: a new install beside the first one, with
// nothing on it but the file of the recovery kit, has every plan again and reads its backups.
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const net = require("node:net");
const path = require("node:path");
const { test, expect } = require("@playwright/test");

const root = /** @type {string} */ (process.env.E2E_ROOT);
// What a request that changes something carries.
const headers = { "X-Requested-With": "fetch" };

/** Log in with the test account. */
async function logIn(page) {
  await page.goto("/");
  await page.getByLabel("Username").fill("e2e");
  await page.getByLabel("Password", { exact: true }).fill("e2e-password-123");
  await page.getByRole("button", { name: "Log in" }).click();
}

/** A port that nobody listens on now. */
function freePort() {
  return new Promise((found) => {
    const server = net.createServer().listen(0, "127.0.0.1", () => {
      const { port } = /** @type {net.AddressInfo} */ (server.address());
      server.close(() => found(port));
    });
  });
}

test("a machine is lost: a new install has its plans again with the file of the kit alone", async ({ browser, page }) => {
  const read = async (address, on = page) => (await on.request.get(`/api/v1/${address}`)).json();
  const post = async (address, data) => {
    const answer = await page.request.post(`/api/v1/${address}`, { headers, data });
    expect(answer.ok(), `${address}: ${await answer.text()}`).toBe(true);
    return answer.json();
  };
  const idle = () => expect.poll(async () => (await read("status")).operations.length, { timeout: 180_000 }).toBe(0);
  const folder = path.join(root, "repos", "lost-machine");
  const [another, kitFile] = [path.join(root, "new-machine"), path.join(root, "kit.json")];
  const mine = [];
  let server = null;
  await logIn(page);
  await expect(page.getByRole("heading", { name: "Dashboard" })).toBeVisible();
  try {
    fs.mkdirSync(folder, { recursive: true });
    const { storage } = await post("storages", { name: "Shelf", kind: "local", location: folder });
    mine.push(["storages", storage.id]);
    const { plan } = await post("plans", { name: "Kept", storage: storage.id, path: "kept", paths: [path.join(root, "data", "docs")] });
    mine.unshift(["plans", plan.id]);
    await idle();
    await post(`plans/${plan.id}/run`);
    await idle();
    const [snapshot] = await read(`repos/${plan.id}/snapshots`);

    // The kit, as somebody puts it away.
    await page.goto("/#/settings/keys");
    await page.getByRole("button", { name: "Show the recovery kit" }).click();
    await page.getByLabel("Current password").fill("e2e-password-123");
    await page.getByRole("dialog").getByRole("button", { name: "Show the recovery kit" }).click();
    const download = page.waitForEvent("download");
    await page.getByRole("link", { name: "Download" }).click();
    await (await download).saveAs(kitFile);

    const port = await freePort();
    server = spawn(path.join(__dirname, "..", "serve.sh"), [], {
      detached: true,
      stdio: "ignore",
      env: { ...process.env, E2E_ROOT: another, E2E_PORT: String(port), E2E_REPOS: path.join(root, "repos"), QUICKREST_BIN: process.env.QUICKREST_BIN || path.join(__dirname, "../../target/debug/quickrest"), ENGINE_BIN: process.env.ENGINE_BIN || path.join(__dirname, "../../target/engine/quickrest-engine") },
    });
    // In a browser of its own: the cookies of a host are of all its ports.
    const there = await (await browser.newContext({ baseURL: `http://localhost:${port}` })).newPage();
    await expect.poll(() => there.request.get("/healthz").then((answer) => answer.ok(), () => false), { timeout: 60_000 }).toBe(true);
    await logIn(there);
    await there.getByRole("button", { name: /^Basic/ }).click();
    await there.locator(".welcome").getByRole("link", { name: "Bring a configuration back" }).click();
    const group = there.locator(".setting-group", { hasText: "Bring a configuration back" });
    await group.getByText("Keep the schedules paused").click();
    await group.locator('input[type="file"]').setInputFiles(kitFile);
    const dialog = there.getByRole("dialog", { name: "Bring a configuration back" });
    await expect(dialog.getByText(/^Recovery kit of .*Shelf/)).toBeVisible();
    await dialog.getByLabel("Current password").fill("e2e-password-123");
    await dialog.getByRole("button", { name: "Bring it back" }).click();
    // Saved last after the backup of just now, in its repository.
    await expect(there.locator("#toasts")).toContainText(/Configuration brought back: .* in Shelf \(kept\)\./, { timeout: 90_000 });
    await expect(there.locator("#toasts")).not.toContainText("could not be looked into");
    await there.getByRole("link", { name: "Kept" }).first().click();
    await expect(there.getByRole("heading", { name: "Kept" })).toBeVisible();

    // The same plans, the same storages, all of them paused; and the backup opens there.
    const [before, after] = [await read("config"), await read("config", there)];
    for (const kind of ["plans", "storages"]) expect(after[kind].map((one) => one.id)).toEqual(before[kind].map((one) => one.id));
    expect(after.plans.every((one) => !one.enabled)).toBe(true);
    expect((await read(`repos/${plan.id}/snapshots`, there)).map((one) => one.id)).toEqual([snapshot.id]);
    const listed = await read(`repos/${plan.id}/ls?snapshot=latest&path=${encodeURIComponent(path.join(root, "data", "docs"))}`, there);
    expect(listed.entries.map((one) => one.name)).toContain("note.txt");
    // It is the kit of this one too.
    expect((await read("status", there)).recovery_kit.state).toBe("saved");
  } finally {
    // With what it started: they are a group of their own.
    if (server) process.kill(-server.pid);
    await idle();
    for (const [kind, id] of mine) await page.request.delete(`/api/v1/${kind}/${id}`, { headers });
    for (const gone of [folder, another, kitFile]) fs.rmSync(gone, { recursive: true, force: true });
  }
});
