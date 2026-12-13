// @ts-check
// Single sign-on against a real provider: Keycloak with the realm of e2e/keycloak/realm.json
// (E2E_KEYCLOAK is its address; without it these tests are skipped). A person's groups give
// their roles by OIDC_ROLES: an admin, a viewer, and someone no rule names, who is refused.
const { test, expect } = require("@playwright/test");

test.skip(!process.env.E2E_KEYCLOAK, "no Keycloak to sign in with (E2E_KEYCLOAK)");

/** Sign in through Keycloak as username, from QuickRest's login page. */
async function signIn(page, username, password) {
  await page.goto("/");
  await page.getByRole("link", { name: "Sign in with Keycloak" }).click();
  // Keycloak's own page.
  await page.locator("#username").fill(username);
  await page.locator("#password").fill(password);
  await page.locator("#kc-login").click();
  // Back on QuickRest's own page, wherever it lands.
  await page.waitForURL(/^http:\/\/localhost:28520\//);
}

/** Who QuickRest says is signed in: the answer of /api/v1/auth, with the browser's cookies. */
async function signedIn(page) {
  return (await page.request.get("/api/v1/auth")).json();
}

test("an admin of the provider's admins group gets the admin role", async ({ page }) => {
  await signIn(page, "anna", "anna-e2e-password");
  await expect.poll(async () => (await signedIn(page)).username).toBe("anna");
  const who = await signedIn(page);
  expect(who.kind).toBe("sso");
  expect(who.roles).toEqual(["admin"]);
});

test("a member of the viewers group can only look", async ({ page }) => {
  await signIn(page, "bruno", "bruno-e2e-password");
  await expect.poll(async () => (await signedIn(page)).username).toBe("bruno");
  expect((await signedIn(page)).roles).toEqual(["viewer"]);
  // A change is refused by the core, whatever the page shows.
  const answer = await page.request.post("/api/v1/storages", {
    headers: { "X-Requested-With": "fetch" },
    data: { name: "x", kind: "local", location: "/tmp" },
  });
  expect(answer.status()).toBe(403);
});

test("someone no rule names signs in at the provider but is refused here", async ({ page }) => {
  await signIn(page, "eve", "eve-e2e-password");
  await expect(page.getByText("You signed in, but no rule gives you a role here: ask an admin.")).toBeVisible();
  expect((await signedIn(page)).username).toBe("");
});
