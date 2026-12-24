---
title: Release notes
description: TrogonAI release notes for each component version, with launch stages, breaking changes, deprecations and links to the source changes.
outline: [2, 3]
---

# Release notes

Find out what changed in each component and how to upgrade.

<ReleaseIndex />

## Reading a release note

Each note covers one version of one component, named by its tag, such as
`trogonai-agent@v0.1.0`. It opens with highlights, then groups the rest of the
changes by product area. Every change links to the pull requests behind it
under **More details**.

Labels at the start of a change tell you what it asks of you:

- **Private Preview**, **Public Preview** and **General Availability** say
  whether you can depend on a new product or feature in production. See
  [launch stages](/releases/launch-stages).
- **Breaking** marks a change you must act on when you upgrade. It lists what
  changes and how to migrate.
- **Deprecated** marks a feature that still works but is going to be removed.
  It names what is affected, the shutdown date when it is known, and the
  migration path when one exists.
- **Maintenance tier** announces that a client, adapter or integration gets
  less support than before, with the affected versions, the effective date and
  any migration path.

A launch stage does not decide when you receive a change. Your
[release channel](/releases/channels) does.

## Changelog

Each GitHub release carries the changelog generated for its tag, grouped into
features and bug fixes, and release-please keeps a `CHANGELOG.md` beside each
component. The notes on this site describe the same versions for the people who
run them. Changes merged to `main` that no release covers yet are listed under
[Unreleased](/releases/unreleased).

- [GitHub releases](https://github.com/TrogonStack/trogonai/releases)
- [TrogonAI Agent releases](https://github.com/TrogonStack/trogonai/releases?q=trogonai-agent&expanded=true)
- [ACP NATS stdio releases](https://github.com/TrogonStack/trogonai/releases?q=acp-nats-stdio&expanded=true)
- [Unreleased changes](/releases/unreleased)
