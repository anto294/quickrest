// @ts-check
// The end-to-end tests: a quickrest of its own (serve.sh) with the real engine, driven in
// Chrome, and its page also in WebKit, the engine of Safari. QUICKREST_BIN and ENGINE_BIN
// name the binaries (by default those of a debug build); on CI the Chrome of the runner is
// used, elsewhere Playwright's own Chromium.
const path = require("node:path");
const { defineConfig } = require("@playwright/test");

const port = Number(process.env.E2E_PORT || 28520);
const repo = path.resolve(__dirname, "..");
process.env.E2E_ROOT = process.env.E2E_ROOT || path.join(__dirname, "run");

// With a Keycloak running the realm of keycloak/realm.json (E2E_KEYCLOAK, its address), single
// sign-on is set by the environment: the provider's admins group is admin, viewers viewer.
const keycloak = process.env.E2E_KEYCLOAK || "";
const sso = keycloak
  ? {
      OIDC_ISSUER: `${keycloak}/realms/quickrest`,
      OIDC_NAME: "Keycloak",
      OIDC_CLIENT_ID: "quickrest",
      OIDC_CLIENT_SECRET: "quickrest-e2e-client-secret",
      OIDC_REDIRECT_URL: `http://localhost:${port}/login/oidc/callback`,
      OIDC_ROLES: "group:admins=admin; group:viewers=viewer",
    }
  : {};

// Chrome: the runner's own on CI, elsewhere Playwright's Chromium.
const chrome = { browserName: "chromium", channel: process.env.CI ? "chrome" : undefined };
// The first steps on a new install.
const FLOW = "backup-and-restore.spec.js";
// How long a test may take that works with the real engine, in ms: a minute as a rule, and several times as much on a
// machine whose disk is busy, since every step of restic waits for it. One that is cut leaves its plans to the others.
const REAL = 360_000;
// The sizes the page is looked at in, each in one of the two themes.
const phone = { viewport: { width: 390, height: 844 }, hasTouch: true };
const desktop = { viewport: { width: 1440, height: 900 } };

module.exports = defineConfig({
  testDir: "tests",
  timeout: 120_000,
  expect: { timeout: 15_000 },
  // One after the other, on one install.
  workers: 1,
  // CI deals the tests out among several installs (--shard). For this they are taken one by one: else a file goes
  // whole to one of them, and page.spec.js has nearly all of them.
  fullyParallel: true,
  retries: 0,
  reporter: process.env.CI ? [["list"], ["html", { open: "never" }]] : "list",
  use: {
    baseURL: `http://localhost:${port}`,
    trace: "retain-on-failure",
  },
  // "flow" uses a new install as a person does. All the others find what it left, and nothing more: page.spec.js
  // looks at the page, "beside it" is every other file.
  projects: [
    { name: "flow", testMatch: FLOW, use: chrome, timeout: REAL },
    { name: "beside it", testIgnore: [FLOW, "page.spec.js"], use: chrome, dependencies: ["flow"], timeout: REAL },
    ...[
      { name: "phone, Chrome", use: { ...chrome, ...phone, colorScheme: "light" } },
      { name: "phone, WebKit", use: { browserName: "webkit", ...phone, colorScheme: "dark" } },
      { name: "desktop, Chrome", use: { ...chrome, ...desktop, colorScheme: "dark" } },
      { name: "desktop, WebKit", use: { browserName: "webkit", ...desktop, colorScheme: "light" } },
    ].map((project) => ({ ...project, testMatch: "page.spec.js", dependencies: ["flow"] })),
  ],
  webServer: {
    command: path.join(__dirname, "serve.sh"),
    url: `http://localhost:${port}/healthz`,
    timeout: 60_000,
    reuseExistingServer: false,
    env: {
      E2E_PORT: String(port),
      E2E_ROOT: process.env.E2E_ROOT,
      QUICKREST_BIN: process.env.QUICKREST_BIN || path.join(repo, "target/debug/quickrest"),
      ENGINE_BIN: process.env.ENGINE_BIN || path.join(repo, "target/engine/quickrest-engine"),
      ...sso,
    },
  },
});
