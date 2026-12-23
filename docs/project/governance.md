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
| The container image `ghcr.io/anto294/quickrest` | Pushed under its version by the release workflow; once the maintainer has published the release, another workflow moves `X.Y` and `latest` to it. Each has only the token GitHub gives that run. |
| The documentation site | Deployed to GitHub Pages by a workflow, from `main`. |
| The package repository `packages.drsprojects.app` (apt, dnf, pacman) | Another repository of the maintainer's, [drsprojects](https://github.com/anto294/drsprojects), which collects the packages of the releases and signs its lists. Its page says how its key is kept. |

## Giving access to someone else

Nobody else has write access today. Should that change, it is the maintainer who gives it: to a person whose pull requests were merged before, after looking at what they contributed, and with the smallest role that does the job. The rules of [CONTRIBUTING.md](../../CONTRIBUTING.md) stay the same for whoever has write access, the maintainer included: a change reaches `main` through a pull request whose required checks pass. This page is updated in the same change, and access that is no longer needed is taken away.

## Secrets

- **What there is.** No long-lived secret. What a workflow does, it does with the token GitHub gives each run, which can only read unless a job asks for more, and each job names what it asks for. The build provenance of a release is signed without a key of the project's: Sigstore issues a short-lived certificate to that run. Until 0.3.7 there was one, the key of the APT repository QuickRest had of its own.
- **If one is needed.** It goes among the secrets of the repository's GitHub Actions, never in the repository, is named only by the workflow that uses it, and is written here in the same change. It is replaced before it expires, and at once on any sign that it, or the account that holds it, was exposed; the changelog says so when users have something to do. Secret scanning and push protection are on, so a push that carries a known kind of secret is refused. A workflow started by a pull request from a fork gets no secret.

## If the maintainer stops

There is one maintainer and no successor is named: if the maintainer stops, the releases stop. The license lets anyone go on from the public repository, which holds the sources, the build scripts and the pin of every dependency. A fork needs a package repository and a signing key of its own.

## Changing this page

This page changes by pull request, like the rest, and the maintainer decides.
