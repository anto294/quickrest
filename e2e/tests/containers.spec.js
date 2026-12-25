// @ts-check
// The containers of the machine, from the page to the repository, with a stand-in for Docker
// (docker.js): a project is chosen whole and backed up, the dump of its database gets a plan of its
// own, and what a container keeps since is told by the next backup and by the page.
const fs = require("node:fs");
const path = require("node:path");
const { test, expect } = require("@playwright/test");

const root = /** @type {string} */ (process.env.E2E_ROOT);

/** The ID of a container, that ends with a letter. */
const id = (last) => `${"0123456789abcdef".repeat(4).slice(0, 63)}${last}`;

/** A container as Docker tells it: its mounts are [volume, folder, where it has it]. */
function container(last, name, image, mounts) {
  return {
    Id: id(last), Names: [`/${name}`], Image: image, State: "running", Labels: { "com.docker.compose.project": "shop" },
    Mounts: mounts.map(([volume, folder, inside]) => ({ Type: volume ? "volume" : "bind", ...(volume ? { Name: volume } : {}), Source: folder, Destination: inside, RW: true })),
  };
}

/** Say to the stand-in which containers there are. */
function there(...list) {
  const whole = { [id("b")]: { Config: { Env: ["POSTGRES_USER=shop", "POSTGRES_PASSWORD=never-shown"] } } };
  fs.writeFileSync(path.join(root, "docker.json"), JSON.stringify({ list, whole }));
}

/** A folder to back up with a file in it. */
function folder(name) {
  const at = path.join(root, "data", name);
  fs.mkdirSync(at, { recursive: true });
  fs.writeFileSync(path.join(at, "file.txt"), `${name}\n`);
  return at;
}

test("the containers of a project are backed up, and what they keep since is told", async ({ page }) => {
  const [html, config, photos] = ["html", "config", "photos"].map(folder);
  const files = path.join(root, "data", "db");
  const db = container("b", "shop-db-1", "postgres:17", [["shop_db", files, "/var/lib/postgresql/data"]]);
  const app = [["shop_html", html, "/html"], ["", config, "/etc/shop"], ["", "/etc/localtime", "/etc/localtime"]];
  there(container("a", "shop-app-1", "nginx:alpine", app), db);

  await page.goto("/");
  await page.getByLabel("Username").fill("e2e");
  await page.getByLabel("Password", { exact: true }).fill("e2e-password-123");
  await page.getByRole("button", { name: "Log in" }).click();
  await expect(page.getByRole("heading", { name: "Dashboard" })).toBeVisible();

  // The project whole: its folders are taken, those of the database are not.
  await page.goto("/#/plans/new");
  await page.getByRole("radio", { name: "Containers", exact: true }).click();
  await page.getByRole("checkbox", { name: /^shop\b.*2 containers/ }).check();
  await expect(page.getByLabel("What to back up")).toHaveValue(`${html}\n${config}`);
  await expect(page.getByLabel("Name", { exact: true })).toHaveValue("Shop");
  await expect(page.locator(".folder-count")).toContainText("A backup would take2 files");
  await page.getByRole("button", { name: "Save and back up now" }).click();

  // Backed up, with a warning: nobody makes the dump. Its plan starts from this one.
  await expect(page.getByRole("heading", { name: "Shop", level: 1 })).toBeVisible();
  await expect(page.getByText(/Last good backup/)).toBeVisible({ timeout: 90_000 });
  const left = page.locator(".uncovered-line");
  await expect(left).toHaveText(["shop-db-1 runs a database (PostgreSQL), and no plan makes its dump.Plan its dump"]);
  await page.getByRole("tab", { name: "Runs" }).click();
  await expect(page.getByText("Backed up, but its containers keep something that no plan backs up, or are gone: the log says what.").first()).toBeVisible();
  await left.getByRole("button", { name: "Plan its dump" }).click();
  await expect(page.getByLabel("Name", { exact: true })).toHaveValue("Shop-db-1");
  await expect(page.getByRole("button", { name: /^What.*PostgreSQL every database in shop-db-1/s })).toBeVisible();
  await page.getByRole("button", { name: "Save and back up now" }).click();
  await expect(page.getByRole("heading", { name: "Shop-db-1", level: 1 })).toBeVisible();
  await expect(page.getByText(/Last good backup/)).toBeVisible({ timeout: 90_000 });
  await expect(page.locator(".plan-head .state").first()).toHaveText("On time");

  // Something more in a container: the next backup of the first plan says it, and so does its page.
  there(container("a", "shop-app-1", "nginx:alpine", [...app, ["", photos, "/photos"]]), db);
  await page.goto("/#/plans");
  await page.getByText("Shop", { exact: true }).first().click();
  await expect(left).toHaveText([`shop-app-1 keeps data in ${photos}, and no plan backs it up.`]);
  await page.locator(".fact", { has: page.getByText("What", { exact: true }) }).getByRole("button", { name: "Change" }).click();
  const panel = page.locator("#panel");
  await expect(panel.getByRole("radio", { name: "Containers", exact: true })).toHaveAttribute("aria-checked", "true");
  await panel.getByRole("button", { name: "Back it up too" }).click();
  await expect(panel.getByLabel("What to back up")).toHaveValue(`${html}\n${config}\n${photos}`);
  await panel.getByRole("button", { name: "Save", exact: true }).first().click();
  await expect(panel).toBeHidden();
  await expect(left).toHaveCount(0);

  // What the plans say, and what is in the repository of the dump.
  const { plans } = await (await page.request.get("/api/v1/config")).json();
  const shop = plans.find((plan) => plan.name === "Shop");
  expect(shop).toMatchObject({ containers: ["docker:shop/*"], paths: [html, config, photos] });
  const dump = plans.find((plan) => plan.name === "Shop-db-1");
  expect(dump.database).toMatchObject({ kind: "postgresql", runtime: "docker", container: "shop-db-1", user: "shop", os_user: "" });
  const { snapshots } = await (await page.request.get(`/api/v1/repos/${dump.id}/snapshots?meta=1`)).json();
  const file = "postgresql-shop-db-1-all-databases.sql";
  expect(snapshots.map((snapshot) => snapshot.paths)).toEqual([[`/${file}`]]);
  const text = await page.request.get(`/api/v1/repos/${dump.id}/download?snapshot=latest&path=/${file}`);
  expect(await text.text()).toBe("CREATE ROLE shop;\n");

  // The tests that come after find what the first ones left.
  for (const plan of [shop, dump]) await page.request.delete(`/api/v1/plans/${plan.id}`, { headers: { "X-Requested-With": "fetch" } });
  there();
});
