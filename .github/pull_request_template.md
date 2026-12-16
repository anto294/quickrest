## What and why

## How it was validated

<!-- What failed before this change and passes now, and where you ran it. -->

## What was not checked

<!-- In plain words. "Nothing" is an answer too. -->

## Checks

These hold for a small change too ([why](https://github.com/anto294/quickrest/blob/main/CONTRIBUTING.md#every-change-is-validated)).

- [ ] A test in this pull request fails without the change, or the text above says why there is none
- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` and the end-to-end suite pass
- [ ] A change of the page was looked at on a phone and a desktop, in both themes, in Chrome and WebKit
- [ ] One logical change per commit, messages in English
- [ ] Docs updated (`CHANGELOG.md`, `docs/`) where the behavior changed
- [ ] Nothing weakens a protection listed in `SECURITY.md`
- [ ] Nothing private is in it: no names, addresses, certificates, keys or logs of a real install
