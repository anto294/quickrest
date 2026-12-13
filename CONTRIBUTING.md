# Contributing

Thank you for helping. quickrest runs as root and holds the keys of people's backups, so a change is judged first by what it does to their safety, then by what it adds.

## Before you start

- **A bug:** open an issue with the bug form (version, what you did, what happened, the log lines around it). Leave passwords, keys and addresses out.
- **A vulnerability:** never in a public issue: see [SECURITY.md](SECURITY.md).
- **A feature:** open an issue with the feature form first, so we agree on the way before you write the code. [docs/roadmap.md](docs/roadmap.md) says what is planned, and [docs/decisions.md](docs/decisions.md) why things are the way they are.

Changes come as pull requests against `main`. By sending one you agree that it is published under the project's license, [GPL-3.0-or-later](LICENSE).

## What a change must meet

- **Security first.** When convenience and safety disagree, safety wins. A change must not weaken a protection listed in [SECURITY.md](SECURITY.md). The core, which runs as root, never trusts what reaches it from the gateway beyond the identity and roles the gateway writes; paths are checked against the roots the environment sets; no shell is ever started.
- **Both homes and companies.** A feature is not dropped to keep the page simple, and the page is not made harder to keep a feature: basic mode shows what a homelab needs, advanced mode everything.
- **Tests with the code.** New behavior comes with tests of it, and a fixed bug with a test that failed before the fix. The tests use a fake engine (`tests/fakes/`) and need no network. A change to the page's first steps is covered by the end-to-end test (`e2e/`).
- **Rust:** `cargo fmt --check` (max width 127) and `cargo clippy --all-targets -- -D warnings` (pedantic) clean. No new `unsafe`: the two blocks there are, between fork and exec, are the only ones.
- **The page:** plain JavaScript with no build step and no framework. DOM nodes only: no `innerHTML`, no inline script, handler or style (the Content Security Policy refuses them). Every text goes through `t()` and is added to `web/i18n/en.json`, kept sorted.
- **Style:** a banner comment above each section and a doc comment on every function and constant, saying what it is for. Plain words, short sentences.
- **Commits:** one logical change each, its message in English: a first line that says what changed, then why.
- **Docs in the same pull request:** `CHANGELOG.md` (under Unreleased) for anything a user would notice, `docs/` where the behavior is described, `docs/decisions.md` for a choice others would question, `SECURITY.md` when a protection changes.
- **Dependencies:** few, from crates.io, with a license `deny.toml` allows. A new one needs a reason in the pull request. GitHub Actions are pinned to a full commit.

## Build and test

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The engine (restic with rclone built in) is built from pinned sources with `engine/build.sh` (it needs Go). The end-to-end test, the fuzz targets (`fuzz/`) and the other checks are described in the [README](README.md#development); CI runs them all on every pull request.

## Review

Every pull request is reviewed before it is merged, and CI must pass. Expect questions about what a change does when something goes wrong: a storage that is gone, a disk that is full, a request from someone without the role.
