# Contributing

Thank you for helping. QuickRest runs as root and holds the keys of people's backups, so a change is judged first by what it does to their safety, then by what it adds.

## Before you start

- **A bug:** open an issue with the bug form (version, what you did, what happened, the log lines around it). Leave passwords, keys and addresses out.
- **A vulnerability:** never in a public issue: see [SECURITY.md](SECURITY.md).
- **A feature:** open an issue with the feature form first, so we agree on the way before you write the code. [The roadmap](docs/project/roadmap.md) says what is planned, and [the decisions](docs/internals/decisions.md) why things are the way they are.

Changes come as pull requests against `main`. By sending one you agree that it is published under the project's license, [GPL-3.0-or-later](LICENSE).

## Every change is validated

QuickRest is released and in use, so this holds for every change, however small (a line of CSS, a text, a dependency), and for everyone: the maintainer, a contributor, and whoever works with an AI assistant, who answers for what it wrote.

1. **Show the problem first.** A check fails before the change and passes after it. Try it on the old code: a test that never failed proves nothing.
2. **Leave the check behind.** It goes into the repository as a test, so that CI runs it on every later change. When something cannot be tested that way, the pull request says why and how it was looked at.
3. **Run everything**, not only the tests that look related: formatting, lint, `cargo test`, and the whole end-to-end suite.
4. **Look at the page where people use it**: a phone and a desktop, the light and the dark theme, Chrome and WebKit (the engine of Safari). `e2e/tests/page.spec.js` does part of it.
5. **Say what was not checked.** The pull request names it in plain words.

Tests run on a machine or a virtual machine meant for them, never on an install that keeps real backups.

CI repeats all it can on every pull request, and nothing is merged into `main` while a required check fails. That holds for the maintainer too.

## What a change must meet

- **Security first.** When convenience and safety disagree, safety wins. A change must not weaken a protection listed in [SECURITY.md](SECURITY.md). The core, which runs as root, never trusts what reaches it from the gateway beyond the identity and roles the gateway writes; paths are checked against the roots the environment sets; no shell is ever started.
- **Both homes and companies.** A feature is not dropped to keep the page simple, and the page is not made harder to keep a feature: basic mode shows what a homelab needs, advanced mode everything.
- **Tests with the code.** New behavior comes with tests of it, and a fixed bug with a test that failed before the fix. The tests use a fake engine (`tests/fakes/`) and need no network. A change to the page is covered by the end-to-end tests (`e2e/`).
- **Rust:** `cargo fmt --check` (max width 127) and `cargo clippy --all-targets -- -D warnings` (pedantic) clean. No new `unsafe`: the two blocks there are, between fork and exec, are the only ones.
- **The page:** plain JavaScript with no build step and no framework. DOM nodes only: no `innerHTML`, no inline script, handler or style (the Content Security Policy refuses them). Every text goes through `t()` and is added to `web/i18n/en.json`, kept sorted.
- **Style:** a banner comment above each section and a doc comment on every function and constant, saying what it is for. Plain words, short sentences.
- **Commits:** one logical change each, its message in English: a first line that says what changed, then why.
- **A new error gets its code:** a line in `web/errors.js`, with the next number of its part, and its words in `web/i18n/en.json` (`error.NAME`; `explain.NAME` where they do not say what to do). `QUICKREST_WRITE_DOCS=1 cargo test --lib errors::` then writes `docs/reference/errors.md`. A number that was released is never changed, nor given to another error.
- **Docs in the same pull request:** `CHANGELOG.md` (under Unreleased) for anything a user would notice, `docs/` where the behavior is described (the guide, and the reference: environment variables, API routes, limits), `docs/internals/decisions.md` for a choice others would question, `SECURITY.md` when a protection changes.
- **True words.** What a text says about QuickRest is true today. It says how the project is run or what it aims at; it promises nothing, neither support nor dates, and it compares QuickRest with no other product.
- **The name:** QuickRest in sentences; `quickrest` for the command, paths, the package, addresses and code.
- **Nothing private:** no names, addresses, host names, certificates, keys or logs of a real install, in the code, the tests, the screenshots or the pull request.
- **Dependencies:** few, from crates.io, with a license `deny.toml` allows and its text (`packaging/licenses.py` fails without one). A new one needs a reason in the pull request. GitHub Actions are pinned to a full commit.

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

Four of those hold the ways of restoring over files against what [the guide](docs/guide/restore.md#files-already-there)
promises of each, with folders made up at random (`src/engine/tests/roundtrip.rs`). After a change of a restore ask for
many of them, and for other ones than the last time. Run by root they have owners too:

```bash
QUICKREST_TEST_ROUNDS=50 QUICKREST_TEST_SEED=1000 \
  QUICKREST_TEST_ENGINE=$PWD/target/engine/quickrest-engine cargo test real_engine_keeps_its_word
```

What stops and starts containers is tried on a real Docker or Podman too, by its socket, with an
image made of the shell of your machine:

```bash
tests/shell-image.sh docker quickrest-test
QUICKREST_TEST_DOCKER=/var/run/docker.sock QUICKREST_TEST_IMAGE=quickrest-test cargo test real_daemon
```

A restore onto a disk that does not tell capital letters from small ones is tried on a real one too, by
a folder on a disk with FAT that you may write in:

```bash
QUICKREST_TEST_FAT=/mnt/stick cargo test real_fat
```

One onto a disk that takes what it is given and loses it, as a share that is full, is tried on one made so: a disk of
200 MB in a file that has room for 20.

```bash
mkdir small loses && sudo mount -t tmpfs -o size=20M tmpfs small
sudo truncate -s 200M small/disk.img && sudo mkfs.ext4 -q -O ^has_journal small/disk.img
sudo mount -o loop small/disk.img loses && sudo chown "$(id -u)" loses
QUICKREST_TEST_LOSES=$PWD/loses cargo test real_loser
```

The tests run beside each other in one process. A program that a test writes and runs, a hook for
example, is written with `crate::procs::tests::program`: with `std::fs::write` it fails now and
then with "Text file busy".

The page is tested end to end in Chrome (`e2e/`, [Playwright](https://playwright.dev)): a
QuickRest of its own with the real engine, on port 28520, where a newcomer's first steps are
taken in basic mode (a local storage, a plan, a backup) and the file restored is read on disk:

```bash
cargo build && engine/build.sh
cd e2e && npm ci --ignore-scripts && npx playwright install --with-deps --only-shell chromium webkit
npx playwright test
```

Then `e2e/tests/page.spec.js` looks at the page the first steps left, on a phone and on a
desktop, in Chrome and in WebKit: no page runs out of the screen, a notice keeps its words in
its box, and what beats keeps its beat. One after the other they take the better part of an hour.
CI deals them out among eight machines ([why](docs/internals/decisions.md#the-tests-of-the-page-in-parts-on-github-and-one-check-for-them-all));
`npx playwright test --shard=1/8` is the first of its parts. So a test may ask for what the first
steps left, and never for what another test did.

The PNG icons of the page, for a browser or a phone that installs it as an app, are drawn from
`web/logo.svg` by `e2e/icons.js`: run `node icons.js` in `e2e/` when the logo changes. The
page's tests check their sizes, and that what Android or an iPhone cuts off them is only
background.

With a Keycloak running the realm of `e2e/keycloak/realm.json` (CI starts one),
`E2E_KEYCLOAK=http://localhost:8080 npx playwright test` also signs in through it: an admin, a
viewer whom the core refuses a change, and someone no rule names, who is refused. Without it
those tests are skipped. With it, single sign-on is set by the environment for the whole run, as
on CI, and nobody changes it from the page: a test of the page that needs its settings answers
in the server's place.

The fuzz targets of the parsers of untrusted text are in `fuzz/` (`cargo +nightly fuzz run
<target>`). CI runs all of this, and more (CodeQL, cargo-deny, the packages, the
documentation site), on every pull request.

## Documentation

The documentation is Markdown in the repository: `README.md`, `docs/` by category
(`getting-started`, `guide`, `admin`, `reference`, `internals`, `project`), `SECURITY.md`,
this file and `CHANGELOG.md`. `docs/site.json` lists the pages of the site and their sections:
a new page goes there too (`packaging/test-docs-site.py` finds one that does not). `packaging/docs-site.py OUT` writes the site, one copy per release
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

Every pull request is reviewed before it is merged, and CI must pass. What [every change](#every-change-is-validated) needs is asked of a one-line change too. Who reviews and decides is in [the governance page](docs/project/governance.md). Expect questions about what a change does when something goes wrong: a storage that is gone, a disk that is full, a request from someone without the role.
