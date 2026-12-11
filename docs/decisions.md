# Decisions

Why things are the way they are. Newest last.

## Rust, one static binary

A backup tool runs as root on many kinds of hosts. Rust gives memory safety without a runtime, a single static binary that is easy to package (Alpine image, tarball with systemd), and an async server (tokio, hyper, axum) that never blocks on restic's output.

## Privilege separation

Backing up and restoring a whole system needs root; serving a web page does not. The core runs as root without a port; the gateway, which everything from the network reaches first, runs unprivileged. A flaw before the login stays in a process that cannot read the secrets or start restic.

## The environment sets the roots

A gateway taken over can send any configuration, so the folders the core may read and write (`BACKUP_ROOTS`, `RESTORE_ROOTS`, `REPO_ROOTS`) come from the environment of the core, never from the API.

## rclone remotes from the web UI, with a restricted set of options

rclone is configured from the same page as the repositories. Types and options that would run a program or touch a file of the host (`local`, `alias`, `union`, `*_command`, `key_file`, sftp's `ssh`, …) are refused: as root they would give whoever controls the configuration any file or program.

## Tested marks

A repository or remote shows a green dot only after a test that passed with its current settings; a change clears the mark. What was never checked must look different from what works.

## One global encryption key, overridable per repository

Most users want one key to remember. A repository can still have its own, and keys can be rotated with restic's key commands.

## TLS: rustls with aws-lc-rs

rustls with the aws-lc-rs provider gives post-quantum key exchange; rcgen uses the same provider for the self-signed certificate, so `ring` is not built.

## Clippy pedantic, `doc_markdown` allowed

Pedantic lints are on; `doc_markdown` is allowed because the docs name environment variables and file names in plain text all the time.

## English only, for now

Translations exist but are set aside until the texts settle: every text change would otherwise have to be made in every language. The page and the notifications keep their language machinery, and a test checks that every shipped language has exactly the keys of English.

## Ready for a multi-node dashboard

A future dashboard will drive many quickrest nodes. To keep that possible without a rewrite:

- **API first.** The page does nothing the JSON API does not offer; there is no state that lives only in the page.
- **Stable, versioned API.** The API will move under a version prefix (`/api/v1/…`) before the first release, and changes inside a version will be additive only.
- **Node identity.** Each installation will get a stable id and a name, reported by the status endpoint.
- **Machine access.** A dashboard will not use browser sessions: it will get its own revocable tokens (or client certificates), still behind the network and host filters and still through the gateway, never to the core directly.

None of this machine access is implemented yet.
