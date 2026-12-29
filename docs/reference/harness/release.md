# Rust release surface

This contract defines what a command-line application release is allowed to claim.

## Platforms

Self-upgrade slugs in `trogonai_harness_upgrade::cdn::PLATFORM`:

| OS    | Arch    | Slug            |
| ----- | ------- | --------------- |
| macOS | x86_64  | `macos-x86_64`  |
| macOS | aarch64 | `macos-aarch64` |
| Linux | x86_64  | `linux-x86_64`  |
| Linux | aarch64 | `linux-aarch64` |

Other hosts may build and run. They do not self-upgrade; `PLATFORM` is
`None` and installation is refused before fetching an archive.

Release distribution belongs to `https://github.com/TrogonStack/trogonai`.
Metadata comes only from `https://api.github.com/repos/TrogonStack/trogonai`.
A stable release is tagged `trogonai-agent@v<major>.<minor>.<patch>`, and no
other tag names one. Stable discovery lists those tags through
`/git/matching-refs/tags/trogonai-agent@v`, takes the highest version, and
reads `/releases/tags/trogonai-agent@v<version>` to confirm it is a published
release that is neither a draft nor a prerelease. Installation resolves the same
`/releases/tags/<tag>` before accepting its uploaded assets. Discovery never
reads `/releases/latest`, because the repository publishes other components
whose releases can be the newest one.
The only override is
`TROGONAI_AGENT_E2E_UPGRADE_BASE_URL` pointing at `http://127.0.0.1:<port>` with no
path, query, userinfo, or HTTPS.

Evidence, in `src/cdn.rs` of the `trogonai-harness-upgrade` crate in `https://github.com/TrogonStack/trogonai`:
`every_platform_trogonai_publishes_for_resolves_to_its_documented_slug`,
`a_host_trogonai_publishes_no_build_for_has_no_slug`,
`the_running_build_carries_the_slug_its_host_maps_to`,
`a_host_without_a_slug_still_resolves_the_published_origin`, and for the
override rules `nothing_set_means_the_published_builds`,
`a_local_release_server_on_an_explicit_port_is_honoured`,
`an_override_that_could_be_somebody_else_is_ignored`. The refusal to fetch
anything on an unpublished host is
`an_install_on_a_host_trogonai_publishes_no_build_for_is_refused_before_anything_is_fetched`
in `install.rs`.

## Capability limits

What a release is willing to spend on one thing, and where a person can
change it.

| Limit | Value | Configurable |
| --- | --- | --- |
| Tool result kept per call | 64 KiB | Yes, down to a floor of 1 KiB |
| Time an MCP server has to start | 30 s | Yes, per server |
| Time one MCP request has to finish | 1 min | Yes, per server |
| Time a person has to answer an MCP question | 30 min | Yes, per server |
| Restarts of a crashed MCP server | 1 | Yes, per server |
| Instructions an ACP client may send | 64 KiB | No |

Below the tool-result floor the truncation notice crowds out the excerpt it
introduces, so a smaller setting is refused rather than honored.

These are the limits a release states. The protocol surface itself, meaning the
capabilities trogonai advertises and accepts on each wire, is in
[protocols.md](/reference/harness/protocols).

Hard boundaries, which no setting moves:

- A host outside the platform table does not self-upgrade.
- A guest component cannot reach the filesystem. The guard runs on the WIT
  sources and again on the built artifacts.
- An embedding is granted nothing until it grants it.

## Artifacts

- CLI: `mise run harness:release` → `rsworkspace/target/release/trogonai-agent` (headless) and
  `rsworkspace/target/release/trogonai-tui` (every command plus the interactive terminal). It builds
  `trogonai-herdr-hook.wasm` first (`harness:component-herdr-hook`, which checks the
  component's imports), then `cargo build --release -p trogonai-harness-cli
  --bin trogonai-agent -p trogonai-harness-tui-app --bin trogonai-tui` with
  `TROGONAI_AGENT_EMBED_HERDR_HOOK` naming it, so both binaries carry the Herdr hook
  and nothing ships beside them. A plain
  `cargo build` leaves it out. A release binary starts the hook only when
  `HERDR_SOCKET_PATH` and `HERDR_PANE_ID` name a pane, and
  `TROGONAI_AGENT_HOOK_COMPONENT` still overrides it.
  It also builds the ten file-tool components (`harness:component-workspace-read-tool`,
  `harness:component-search-tool`, `harness:component-mutation-tool`) and names their
  directory in `TROGONAI_AGENT_EMBED_TOOL_COMPONENTS`, so both binaries serve
  their file tools from wasm by default; the build fails if any is missing.
  `TROGONAI_AGENT_TOOL_COMPONENTS` still overrides them with a directory (see
  [`component-delivery`](/reference/harness/component-delivery)). Any other build carries them too once
  `mise run harness:components` has built them into `rsworkspace/target/components`; one built
  before that has no file tools, since there are no native ones.
  The release also sets `TROGONAI_AGENT_EMBED_HOSTED_ACP` to the hosted
  guest and embeds its fuel-metered native code. Select it at runtime with
  `TROGONAI_HOSTED_COMPONENT=embedded` as described in
  [Hosted ACP in a component](/reference/harness/hosted-wasm).
- Components: `trogonai-core.wasm` / `trogonai-term.wasm` via the `harness:component-*` mise tasks. Guests must not import `wasi:filesystem`.
- Signing: platform-native (Apple notarization / Linux distribution
  signature). It needs signing identities and a real machine, so it is not
  reproduced or checked here; it is a live check, and the result is
  recorded in [the release checklist](/how-to/harness/validate-release#signing-and-installation).

Reproducibility here means the named tasks produce the named artifacts for
the named platforms and nothing else; byte-identical rebuilds are not
claimed.

## Upgrade and rollback

`trogonai-harness-upgrade` accepts uploaded GitHub Release assets named `trogonai-{platform}.tar.gz` plus
`trogonai-{platform}.tar.gz.sha256`, verifies, unpacks, then either replaces the
running binary or installs atomically beside it. Before replacement, the
extracted executable must answer `--version` successfully with the requested
version. Its probe has a bounded deadline and propagates cancellation.

Asset URLs must exactly match the owned repository's
`/releases/download/<validated-tag>/<asset-name>` path, spelled the way GitHub
reports it, with the `@` of a stable tag percent-encoded as `%40`. Draft releases,
unexpected channel flags, duplicate assets, absent assets, malformed tags,
foreign URLs, and non-success responses are refused. There is no fallback
release service and no automatic use of GitHub CLI credentials. API metadata
redirects are not followed.

Rollback resolves the requested earlier `trogonai-agent@v<version>` tag
through the same checks.

The loopback-only E2E override retains a local fixture protocol: `latest.txt`
holding a version, `dev.json`, and `<artifact>/trogonai-{platform}.tar.gz` with
its checksum, where `<artifact>` is `trogonai-agent@v<version>` for a stable
build and `dev/<commit>` for a dev build. It never changes the production
repository.

## Publishing

Release Please cuts trogonai-agent versions from changes under
`rsworkspace/crates/harness`, bumping `trogonai-harness-cli` and
`trogonai-harness-tui-app` together, and tags them
`trogonai-agent@v<major>.<minor>.<patch>`. The tag starts the
`cd / release artifacts` workflow.

- The tag must match the stable format and the `trogonai-harness-cli` version.
- Each native runner builds `trogonai-agent` with `mise run harness:release`.
  The workflow checks `--version` against the release version and packages
  the executable as `trogonai` at the root of `trogonai-{platform}.tar.gz`.
  It writes a `sha256sum` line to `trogonai-{platform}.tar.gz.sha256`.
- On each Linux runner, the workflow verifies the archive checksum, unpacks
  the executable and checks its version. Before attestation, the packaged agent
  must complete a [hosted ACP](hosted-acp.md) turn with a loopback Responses
  provider, use one permission for one terminal tool call and exit cleanly.
- The workflow attests the build provenance of both files, uploads them
  and checks the release through the API the upgrader uses.

Each component publishes independently. Agent upgrades use the component tag
regardless of which release GitHub marks as latest.

On Linux x86_64, set `VERSION` to the release version and run the archive check locally.

```sh
export TARGET=x86_64-unknown-linux-gnu PLATFORM=linux-x86_64 OUT_DIR="$PWD/dist"
mise run harness:release
mise run github:workflows:release-artifacts:package-agent-archive
mise run github:workflows:release-artifacts:verify-agent-archive
```

Dev builds are available only through the local test override. The published
origin rejects Dev discovery and installation before making any requests.

An inaccessible private repository or a repository with no suitable release
fails safely and leaves the installed binary alone. Private distribution
requires a separately approved authentication mechanism; this resolver does
not silently consume ambient GitHub credentials. Naming this release contract
does not assert that artifacts have been published or signing has been verified.

Covered by crate tests in the `trogonai-harness-upgrade` crate in `https://github.com/TrogonStack/trogonai`:

- Checksummed install, in `download.rs`:
  `an_archive_matching_what_was_published_verifies`,
  `an_archive_that_is_not_what_was_published_is_a_mismatch_not_a_fetch_failure`,
  `a_checksum_the_host_will_not_serve_is_told_apart_from_one_that_does_not_match`,
  `a_truncated_digest_never_reaches_the_file_it_would_have_been_compared_against`.
- Atomic replace, in `download.rs` and `install.rs`:
  `replacing_a_binary_moves_the_replacement_over_the_target`,
  `a_replacement_that_cannot_be_renamed_is_copied_with_the_bits_that_run_it`,
  `an_atomic_install_never_leaves_the_staging_name_behind`,
  `an_install_puts_the_unpacked_binary_where_the_running_one_was`,
  `an_atomic_install_leaves_nothing_beside_the_binary_it_replaced`.
- Recovering the previous build, in `install.rs`:
  `installing_the_build_that_was_replaced_puts_it_back`. No backup copy is
  kept; the earlier build is recovered by installing it again.
- A failed or cancelled install leaving the running binary alone, in
  `install.rs`: `an_install_somebody_stopped_leaves_the_running_binary_alone`,
  `an_install_that_could_not_unpack_the_archive_leaves_the_running_binary_alone`,
  `a_host_that_will_not_say_where_trogonai_is_stops_after_unpacking_and_before_replacing`.
- Neither path touching sessions or settings under the profile root, in
  `install.rs`:
  `neither_way_of_installing_touches_the_sessions_and_settings_under_the_profile`,
  `an_install_somebody_stopped_leaves_the_sessions_and_settings_alone`.

End-to-end `trogonai-agent upgrade` against a real published artifact, and preservation
of a real `~/.trogonai-agent`, are [live checks](/how-to/harness/validate-release#upgrade-and-rollback).

## Embedding

`trogonai-harness-wasmtime-host` is default-deny. Each store (`session`, `oauth`,
`config`, `prompt-history`, `result`) is an independent slot:
`native` / `memory` / `none`. `--native` selects the native backend for
every slot; the result slot has no native file backing and stays
in-memory. A single `--session-store memory` does not change the others.
Optional capabilities (clipboard, URL open, workspace execute) stay
denied until explicitly enabled.

Evidence, in `rsworkspace/crates/harness/trogonai-harness-wasmtime-host`:

- Default-deny, in `tests/embedding_surface.rs`:
  `an_embedding_that_granted_nothing_refuses_every_store`,
  `an_embedding_that_granted_nothing_refuses_every_optional_capability`;
  and in `src/native_bootstrap.rs`,
  `dangerous_capabilities_stay_absent_by_default`.
- Independent slots, in `tests/embedding_surface.rs`:
  `each_of_the_five_slots_is_the_only_one_its_choice_changes`,
  `one_unavailable_slot_leaves_the_other_four_working`; and in `src/main.rs`,
  `every_store_slot_accepts_native_memory_and_none`,
  `a_store_slot_refuses_a_backend_that_is_not_one_of_the_three`,
  `native_mode_selects_the_native_backend_for_every_store_slot`,
  `the_session_store_is_selected_without_changing_other_options`,
  `each_store_slot_is_selected_independently`.
- Component lifecycle, in `tests/lifecycle.rs` and `tests/link.rs`:
  `core_component_initializes_and_shuts_down`,
  `terminal_component_links_and_reports_lifecycle`,
  `the_built_core_guest_runs_its_full_lifecycle`,
  `the_built_terminal_guest_links`; and that shutting down releases the
  store, in `tests/embedding_surface.rs`,
  `a_core_component_that_shut_down_leaves_no_handle_on_the_store_it_was_given`.

The tests that need a built component fail, naming `mise run harness:components`,
when the artifact is missing. Built with
`TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1`, they report as ignored instead.

WIT worlds remain contracts only. Presence of a `.wit` file is not
runtime integration.
