# For AI assistants

QuickRest runs as root and holds the keys of people's backups. It is released and in use. Whoever works on it with an AI assistant answers for what the assistant wrote, and the assistant follows the same rules as a person.

Read [CONTRIBUTING.md](CONTRIBUTING.md) before the first change: it holds the rules, and this page does not replace it. [SECURITY.md](SECURITY.md) lists the protections that no change may weaken, and [the decisions](docs/internals/decisions.md) say why things are the way they are.

## Before you say a change is done

- Every change is validated, a one-line change too: the check fails on the old code, passes on the new one, and stays in the repository as a test.
- Run the whole suites: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and Playwright in `e2e/`. `web/` is embedded in the binary: build again before a test of the page, and make sure that the binary is the new one.
- Report what you ran and what came out of it. A test that failed, a step that was skipped and a thing that was not checked are said as such.

## Ask the person first

- Before a push, a pull request, a merge, a tag, a release, or a change to the repository's settings. A yes to one of them is not a yes to the next.
- Before touching an install that keeps real backups. Tests run on a machine meant for them.
- Before installing anything on the person's own computer.

## Never

- Type, print or store someone's real password, key or token.
- Put anything private of a real install in the repository, a pull request or a request to an outside service.
- Write a `Signed-off-by`, or any other statement in a person's name, unless that person asks for it.
- Promise something on behalf of the project or of its maintainer.
