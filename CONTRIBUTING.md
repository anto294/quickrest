# Contributing

Thank you for helping. QuickRest runs as root and holds the keys of people's backups, so a change is judged first by what it does to their safety, then by what it adds.

## Before you start

- **A bug:** open an issue with the bug form (version, what you did, what happened, the log lines around it). Leave passwords, keys and addresses out.
- **A vulnerability:** never in a public issue: see [SECURITY.md](SECURITY.md).
- **A feature:** open an issue with the feature form first, so we agree on the way before you write the code. [The roadmap](docs/project/roadmap.md) says what is planned, and [the decisions](docs/internals/decisions.md) why things are the way they are.

Changes come as pull requests against `main`. By sending one you agree that it is published under the project's license, [GPL-3.0-or-later](LICENSE).

## What a change must meet

- **Security first.** When convenience and safety disagree, safety wins. A change must not weaken a protection listed in [SECURITY.md](SECURITY.md). The core, which runs as root, never trusts what reaches it from the gateway beyond the identity and roles the gateway writes; paths are checked against the roots the environment sets; no shell is ever started.
- **Both homes and companies.** A feature is not dropped to keep the page simple, and the page is not made harder to keep a feature: basic mode shows what a homelab needs, advanced mode everything.
- **Tests with the code.** New behavior comes with tests of it, and a fixed bug with a test that failed before the fix. The tests use a fake engine (`tests/fakes/`) and need no network. A change to the page's first steps is covered by the end-to-end test (`e2e/`).
- **Rust:** `cargo fmt --check` (max width 127) and `cargo clippy --all-targets -- -D warnings` (pedantic) clean. No new `unsafe`: the two blocks there are, between fork and exec, are the only ones.
- **The page:** plain JavaScript with no build step and no framework. DOM nodes only: no `innerHTML`, no inline script, handler or style (the Content Security Policy refuses them). Every text goes through `t()` and is added to `web/i18n/en.json`, kept sorted.
- **Style:** a banner comment above each section and a doc comment on every function and constant, saying what it is for. Plain words, short sentences.
- **Commits:** one logical change each, its message in English: a first line that says what changed, then why.
- **Docs in the same pull request:** `CHANGELOG.md` (under Unreleased) for anything a user would notice, `docs/` where the behavior is described (the guide, and the reference: environment variables, API routes, limits), `docs/internals/decisions.md` for a choice others would question, `SECURITY.md` when a protection changes.
- **Dependencies:** few, from crates.io, with a license `deny.toml` allows. A new one needs a reason in the pull request. GitHub Actions are pinned to a full commit.

## Build and test

You need Rust 1.89 or newer; Go, `curl` and `bash` for the engine; Node for the end-to-end
test.

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The tests use a fake engine (`tests/fakes/`), so they need no Go. The engine (restic with
rclone built in) is built from pinned sources with `engine/build.sh`; to run one test against
it too:

```bash
engine/build.sh
QUICKREST_TEST_ENGINE=$PWD/target/engine/quickrest-engine cargo test real_engine
```

The page is tested end to end in Chrome (`e2e/`, [Playwright](https://playwright.dev)): a
QuickRest of its own with the real engine, on port 28520, where a newcomer's first steps are
taken in basic mode (a local storage, a plan, a backup) and the file restored is read on disk:

```bash
cargo build && engine/build.sh
cd e2e && npm ci --ignore-scripts && npx playwright install --only-shell chromium
npx playwright test
```

With a Keycloak running the realm of `e2e/keycloak/realm.json` (CI starts one),
`E2E_KEYCLOAK=http://localhost:8080 npx playwright test` also signs in through it: an admin, a
viewer whom the core refuses a change, and someone no rule names, who is refused. Without it
those tests are skipped.

The fuzz targets of the parsers of untrusted text are in `fuzz/` (`cargo +nightly fuzz run
<target>`). CI runs all of this, and more (CodeQL, cargo-deny, the packages, the
documentation site), on every pull request.

## Documentation

The documentation is Markdown in the repository: `README.md`, `docs/` by category
(`getting-started`, `guide`, `admin`, `reference`, `internals`, `project`), `SECURITY.md`,
this file and `CHANGELOG.md`. `docs/site.json` lists the pages of the site and their sections:
a new page goes there too. `packaging/docs-site.py OUT` writes the site, one copy per release
tag plus `dev/` for the working tree. It renders through GitHub's Markdown API: set `GH_TOKEN`
to avoid its anonymous rate limit, and `DOCS_SITE_CACHE` to a folder to keep what it got
between runs.

The README's screenshots are in `img/screenshots/`: 1600 pixels wide (the phone one 390), in
the dark theme, of a demonstration install with made-up names and data, never of a real one, and reduced to a
palette (`pngquant`) so that each stays well under 100 KB. The site copies the pictures a page
shows; a new one needs nothing but its line in the page.

Write for the reader of that page: say what to do and what happens, name the page's buttons as
the page writes them, and give defaults and limits as the code has them.

## Review

Every pull request is reviewed before it is merged, and CI must pass. Who reviews and decides is in [the governance page](docs/project/governance.md). Expect questions about what a change does when something goes wrong: a storage that is gone, a disk that is full, a request from someone without the role.
