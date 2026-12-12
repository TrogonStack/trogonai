---
outline: [2, 3]
---

# Write a release note

A release note explains one component version to the people who run it: what
changed, how it affects their work, and what they need to do. The GitHub
release that release-please creates lists the commits. The note turns them into
changes a reader can act on, and links each one back to its pull requests.

## Before you start

- The release exists. release-please merged its release pull request and cut
  the tag `<component>@v<version>`, and the GitHub release has the same name as
  the tag.
- The component is listed in
  [`releaseComponents.ts`](https://github.com/TrogonStack/trogonai/blob/main/docs/.vitepress/theme/releaseComponents.ts) with the
  same id as its `component` in
  [`release-please-config.json`](../../.github/release-please-config.json).
- You have the changes the version ships: the changelog on its GitHub release,
  and the entries in [Unreleased](/releases/unreleased) that it covers.

## Draft the note

Fetch the release tag, then draft the note from the commits the version ships:

```sh
git fetch --tags
mise run releases:draft-note trogonai-agent 0.2.0
```

The task writes `docs/releases/<component>/v<version>/index.md`. The note is a
directory index so its URL ends in a slash. A static host can read the dots in
`v0.2.0` as a file extension and skip the clean URL lookup.

The draft covers the commits after the previous `<component>@v<version>` tag
that touch the component's directory in `release-please-config.json`. For
each feature, fix or performance change, it adds a bullet to the section its
scope names, with a **More details** toggle that links the pull request and
thanks its authors. It also fills in the release scale and a Contributors
section. Breaking changes get a heading and placeholders for what changes and
how to migrate.

The draft leaves `summary` empty, so the docs build fails until you write it.
Add `--print` to see the draft without writing it, and `--from` or `--to` to
change the range. Without the release tag, the draft runs to `HEAD`.

The finished note follows this template. Keep the sections that have changes,
and delete the rest:

````md
---
release:
  component: trogonai-agent
  version: 0.2.0
  date: 2026-12-09
  summary: One sentence describing the main changes.
---

# TrogonAI Agent v0.2.0

<ReleaseHeader />

TrogonAI Agent 0.2.0 is a feature release focused on ... One paragraph that
says what kind of release this is and which areas it touches.

**Release scale:** 42 pull requests, 3 direct commits and 7 contributors.

## Highlights

### Feature name

**Public Preview.** What the reader can do now that they could not before, in
one paragraph.

<details class="release-source-toggle">
<summary>More details</summary>

How to get access, the known limitations, and how to send feedback.

<https://github.com/TrogonStack/trogonai/pull/1234>

</details>

## Breaking changes

### What changed, as a sentence

**Breaking, API.** What behaves differently after the upgrade, and why.

What changes:

- One observable difference per bullet.

Migration:

- One step per bullet, in the order to run them.

<details class="release-source-toggle">
<summary>More details</summary>

<https://github.com/TrogonStack/trogonai/pull/1234>

</details>

## Deprecations

- **Deprecated.** What is affected, the shutdown date when it is known, and the
  migration path when one exists.

## Maintenance tiers

- **Maintenance tier.** The client, adapter or integration, its new tier, the
  affected versions, the effective date and any migration path.

## Harness

- Fixes what went wrong, for whom and when. Now what happens instead.

  <details class="release-source-toggle">
  <summary>More details</summary>

  <https://github.com/TrogonStack/trogonai/pull/1234>

  Thanks [@octocat](https://github.com/octocat).

  </details>

## Security and Privacy

## Other improvements

## Other bug fixes

## Contributors

Thanks to everyone who worked on this release: [@octocat](https://github.com/octocat).
````

The frontmatter is checked when the docs build:

- `component` and `version` must match the path and the tag. `version` has no
  leading `v` and no build metadata.
- `date` is the day the GitHub release was published, in `YYYY-MM-DD` form.
- `summary` is one sentence. It appears in the release list and as the page
  description.
- `aka` is optional. It displays a nickname beside the version in the release list.

Any other key under `release` fails the build. The page title, the release
list, and the sidebar entry all come from this frontmatter, so do not add a
`title` or a `description`.

## Write the changes

Write for someone deciding whether to upgrade and what to do after. Describe
what they see, not how the code changed.

- Lead each bullet with its effect: "Fixes ...", "Adds ...", "Stops ...". For a
  fix, say what went wrong and for whom, then what happens now.
- Name commands, settings, subjects and API fields exactly as a reader types
  them, in code font.
- Put each change in the section of the product area it affects, named as on
  its [product page](/product/): Agents, Harness, Sessions, Sandbox, Board,
  Scheduler, Channels, Connectors, Credential Broker, Keys & Secrets,
  Protocols. Use Security and Privacy for changes that close a security or
  privacy gap, Other improvements for the rest of what is new, and Other bug
  fixes for the rest of what is fixed.
- Keep Highlights for the changes a reader would upgrade for, each under its
  own heading.
- Close every change with a **More details** toggle that holds the full URL of
  each pull request behind it, and any detail that helps only some readers.
  Leave a blank line after `<summary>` and before `</details>` so the content
  renders as Markdown, and indent the toggle under its bullet.

### Credit contributors

The draft thanks the authors of each commit by their GitHub handle, including
co-authors from `Co-authored-by` trailers. It leaves out emails that no GitHub
account claims, bot accounts, and accounts that commit for a tool rather than
a person. When you merge changes into one bullet, merge their thanks too.
Keep the Contributors section as drafted, because the release scale counts
the same people.

## Label launches and support changes

These rules follow the straw-hat-team ADRs on
[launch stages](https://github.com/straw-hat-team/adr/blob/main/src/adrs/1121224116/README.md),
[maintenance tiers](https://github.com/straw-hat-team/adr/blob/main/src/adrs/7568965702/README.md),
[release tags](https://github.com/straw-hat-team/adr/blob/main/src/adrs/6193134117/README.md)
and
[artifact tags](https://github.com/straw-hat-team/adr/blob/main/src/adrs/6497710059/README.md).

| Label | Use it when | The note must say |
| --- | --- | --- |
| **Private Preview** | Taking part needs an invitation or approval. | The product or feature, how to get access, and its known limitations. |
| **Public Preview** | Any eligible customer can try it directly. | The product or feature, how to get access, and its known limitations. |
| **General Availability** | All eligible customers can use it, supported in production. | The product or feature, and where its support terms and any SLA are published. |
| **Deprecated** | A feature customers still use is going to be removed. | What is affected, the shutdown date when known, and the migration path when one exists. |
| **Breaking** | Upgrading changes documented behavior. | What changes and how to migrate. |
| **Maintenance tier** | A client, adapter or integration gets less support than before. | The affected versions, the effective date and any migration path. |

- Label every launch. A GA product can contain Preview features, so label the
  feature, not only the product.
- Planned and In progress are roadmap labels. A release ships what exists, so
  a note never uses them.
- Do not use Alpha, Beta or Available. A public beta offered for evaluation is
  a Public Preview, and a feature counts as GA only when it meets the GA rules
  in [launch stages](/releases/launch-stages).
- Write notes for versioned releases. See [release channels](/releases/channels)
  for how updates reach users and how canary images track `main`.
- Refer to a version only by its tag. A published tag never moves, so a fix
  ships as a new version with its own note.

## Before you publish

- The note names the exact tag, and the GitHub release it links to exists.
- The drafting comment is gone, and every change still thanks its authors.
- Every breaking change has migration steps, including rollback when the
  upgrade cannot be reversed.
- Every launch, deprecation and tier change carries its label and what that
  label requires.
- Changes that were verified only in some deployment targets or runtimes say
  which.
- The entries the version ships are removed from
  [Unreleased](/releases/unreleased).
- `mise run build:docs` passes. It fails when the frontmatter does not
  match the schema or the path.

The [release notes index](/releases/) groups notes by publication month,
newest first. Older notes move under Earlier releases. In the sidebar, each
component has a collapsible list of versions in descending semantic version
order. A backport appears alongside other versions of the same release line.
