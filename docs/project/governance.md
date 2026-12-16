# Governance

> QuickRest is free software under [GPL-3.0-or-later](../../LICENSE), offered as it is and without warranty. This page says how the project is run today. Nothing in it is a promise of support, of an answer by a date or of future work.

## Who decides

QuickRest has one maintainer, [@anto294](https://github.com/anto294), who owns the repository. The maintainer decides what is merged, what is released and when, and what the project is for. There is no committee, no vote and no company behind it.

A change is proposed in public, in an issue or a pull request, as [CONTRIBUTING.md](../../CONTRIBUTING.md) says. What is planned is in the [roadmap](roadmap.md), and why a choice was made is in the [decisions](../internals/decisions.md).

## Roles

| Role | Who | What they do |
| --- | --- | --- |
| Maintainer | [@anto294](https://github.com/anto294) | Reviews and merges pull requests, publishes releases, reads the vulnerability reports, holds the repository's settings and secrets. |
| Contributor | Anyone who opens an issue or sends a pull request | Proposes a change, as [CONTRIBUTING.md](../../CONTRIBUTING.md) says. Has no write access. |

A vulnerability is reported in private, to the maintainer only, as [SECURITY.md](../../SECURITY.md) says.

## Who has access to what

Only the maintainer has access to what follows. Nobody else can write to the repository, and it has no deploy key and no webhook.

| What | How it is reached |
| --- | --- |
| The repository on GitHub, its settings and its branch protection | The maintainer's GitHub account, the only one with a role on it. |
| The releases | A tag pushed by the maintainer starts the release workflow, which builds the files and opens a draft; the maintainer publishes it. |
| The container image `ghcr.io/anto294/quickrest` | Pushed by the release workflow, with the token GitHub gives that run. |
| The APT repository and the documentation site | Deployed to GitHub Pages by a workflow, from `main`. |
| The key that signs the APT repository | A secret of the repository's workflows (see below). |

## Giving access to someone else

Nobody else has write access today. Should that change, it is the maintainer who gives it: to a person whose pull requests were merged before, after looking at what they contributed, and with the smallest role that does the job. The rules of [CONTRIBUTING.md](../../CONTRIBUTING.md) stay the same for whoever has write access, the maintainer included: a change reaches `main` through a pull request whose required checks pass. This page is updated in the same change, and access that is no longer needed is taken away.

## Secrets

- **What there is.** One long-lived secret: the private key that signs the APT repository. Everything else a workflow does, it does with the token GitHub gives each run, which can only read unless a job asks for more, and each job names what it asks for. The build provenance of a release is signed without a key of the project's: Sigstore issues a short-lived certificate to that run.
- **Where it is kept.** Among the secrets of the repository's GitHub Actions, never in the repository. Secret scanning and push protection are on, so a push that carries a known kind of secret is refused.
- **Who reads it.** Only the workflow that publishes the APT repository names it. A workflow started by a pull request from a fork gets no secret.
- **When it is replaced.** The APT key expires on 2031-12-10 and is replaced before then. It is replaced at once on any sign that it, or the account that holds it, was exposed. The changelog then says how to trust the new key.

## If the maintainer stops

There is one maintainer and no successor is named: if the maintainer stops, the releases stop. The license lets anyone go on from the public repository, which holds the sources, the build scripts and the pin of every dependency. A fork needs a package repository and a signing key of its own.

## Changing this page

This page changes by pull request, like the rest, and the maintainer decides.
