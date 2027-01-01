# Component evidence

See [capability coverage](wasm-capability-coverage.md) for launch profiles and
[policy controls](wasm-policy-audit.md) for the decisions a component can change.

What each check of the WebAssembly host and guests actually proves, and what
it does not. A green line in a `test result:` summary is not one kind of
thing; this page says which kind each line is, so nobody reads a linking
check as a session that ran.

## Kinds of evidence

| Kind | Proves | Does not prove |
| --- | --- | --- |
| WIT validation | The declarations in `wit/` resolve, and the worlds import only what the source import guard allows. | That any host or guest implements them. |
| Artifact build | A guest compiles to a valid component against the current `wit/`, imports no `wasi:filesystem`, and its bytes and origin are on record. | That the guest does the right thing when run. |
| Linking | A host linker satisfies every import of a built guest and the guest instantiates. | That any export was called. |
| Direct host-backend test | A host backend behaves as the WIT contract says, called from Rust with no guest in the loop. | That a guest reaches it, or reads its answer the same way. |
| Guest-driven test | A built guest, instantiated through the production loader, calls the host and the host calls it back; assertions are on what crossed the boundary. | Unscripted users, external services, or untested host platforms. |
| Owned-process kill test | An actual worker process is killed and reaped, and a fresh backend and guest exercise the stated recovery boundary. | Power-loss durability or recovery from arbitrary crash points. |
| Live external-service check | A real provider, MCP server, or network was reached. | Nothing here is automated; see below. |

## The gates and their kinds

Run from `rsworkspace/` with the repository toolchain (the `harness:` mise tasks work from anywhere in the repository).

| Gate | Kind |
| --- | --- |
| `mise run harness:wit-check` | WIT validation |
| `mise run github:workflows:ci-cargo:hosted-acp-tests` | After building the components, run the hosted ACP v1, v2, history and parallel-read scenarios against a scripted proxy through the native launcher and the guest. Exercise launch refusal and lifecycle hooks on both paths. Verify that a hook cannot rewrite a tool call and that a continuation needs another model approval. These checks do not measure provider cache hits. |
| `cargo test -p trogonai-harness-wasmtime-host --test hosted_acp` | Exercise the built hosted guest with a recording transport. Check credential custody, tool callbacks, transport failures and refusal of a guest that requests network access. The built guest selects exchanges, uses fixed summaries and either vetoes a retry or retries once with less history and fresh approval. Direct policy tests reject imports and excess budgets and check excerpt opt-in with `plan_fit`. |
| `cargo test -p trogonai-harness-acp --lib hosted_context_policy_enforces_summary_bounds_and_rejects_invalid_plans` | Check summary limits and reject invalid exchange plans before the provider receives a request. |
| `cargo test -p trogonai-harness-wasmtime-host --test headless_mode` | Check native flag admission, errors for unavailable components and an offline model turn with both a script sandbox and language component loaded. The turn alone does not prove a language server ran. |
| `cargo test -p trogonai-harness-wasmtime-host --test skills_embed` | Check the opt-in skills grant, UTF-8 paging, permission denial and revocation through the host adapter and the built guest. |
| `cargo test -p trogonai-harness-wasmtime-host --test guest_services_component` | Drive the terminal guest against a scripted MCP broker. Check paging, repeated cursors, refusal and an unavailable server. |
| `mise run harness:components` | Artifact build; writes `rsworkspace/target/components/provenance.json` |
| `cargo test -p trogonai-harness-wasmtime-host --lib` | Direct host-backend tests and store isolation/interruption against hand-assembled modules; the `workspace_files::trap_tests`, `workspace_files::read_cancellation_tests` and `workspace_files::search_cancellation_tests` modules additionally drive actual built guests through production tool-role loading |
| `cargo test -p trogonai-harness-wasmtime-host --test store_contract` | Direct host-backend: the `session-store` contract, both backends |
| `cargo test -p trogonai-harness-wasmtime-host --test config_contract` | Direct host-backend: the `config-store` contract, both backends, and a real settings document |
| `cargo test -p trogonai-harness-wasmtime-host --test link` | Linking |
| `cargo test -p trogonai-harness-wasmtime-host --test import_guard` | Resolved-import guard: every built artifact, and hand-assembled components that reach `wasi:filesystem` through a dependency's `use` or a nested composition |
| `cargo test -p trogonai-harness-wasmtime-host --test failure_modes` | Guest-driven failure modes: a session store down at open refuses cleanly; persistence that fails after open settles the turn once as `Rejected`/`Failed` naming the store; a later request also settles, with no additional provider request while its durable reservation is refused; a subscriber that never reads does not hold the turn or the journal; an oversized request-id or prompt is rejected with no model request; a provider connection cut mid-body is continued once and the turn completes with the pre-cut text kept |
| `cargo test -p trogonai-harness-wasmtime-host --test lifecycle` | Guest-driven: lifecycle order, duplicate calls, launch validation, interrupting a parked `run` |
| `cargo test -p trogonai-harness-wasmtime-host --test epoch_interrupt` | Guest-driven runner: a hand-assembled component forces an epoch interruption; the original run error, typed cleanup disposition and host clock release are checked |
| `cargo test -p trogonai-harness-wasmtime-host --test embedding_surface` | Direct host methods prove independent store slots and default-deny policy; a built core lifecycle additionally proves shutdown releases its store handle |
| `cargo test -p trogonai-harness-wasmtime-host --test native_composition` | Core/terminal instantiation with native backend adapters; assertions invoke host storage and tool methods directly. This does not prove guest exports performed those operations or that physical storage survives a process restart |
| `cargo test -p trogonai-harness-wasmtime-host --test acp_component` | Guest-driven: the built `core` guest over ACP stdio against the production host services: a provider prompt completes with usage and an honest `<skill_discovery_warning>` for roots the guest cannot read; a mid-stream provider failure is typed; a pending stream is cancelled; a store lists and removes without guest secret bytes; and project instructions match native byte for byte, including a host `write_file` that is deferred with `ContextChanged`, reissued after the nested `AGENTS.md` reaches the model, approved once over `session/request_permission`, and lands on disk. Native-backed child fixtures cover child completion before parent continuation, a partial client frame, and sensitive-call Allow, Always, Deny and cancel outcomes. Native mutation fixtures check exact retained-preview commit, Allow Always followed by another write without another question, rejection, cancellation while awaiting approval, and refusal after the target is replaced during approval; approval cases observe unchanged bytes before answering |
| `cargo test -p trogonai-harness-wasmtime-host --test typed_embedding` and `typed_embedding_permissions` | Guest-driven: the typed `embed` world, turns, retries, permissions (including a grant that arrives after its turn was cancelled: refused, nothing runs; and a `Store` dropped mid-turn releasing the parked provider body), and host tool descriptors through a complete turn: the first model request carries the host's exact name, description, and input schema, and the follow-up request feeds the host's result back. Native-backed child fixtures cover completion/replay, ordinary create/configure/message/resume, and sensitive-call Allow, Always, Deny and cancel outcomes. Native mutation fixtures check exact retained-preview commit, Allow Always followed by another write without another question, rejection, cancellation while awaiting approval, and refusal after the target is replaced during approval; approval cases observe unchanged bytes before answering |
| `cargo test -p trogonai-harness-wasmtime-host --test terminal_tools_acceptance` | Guest-driven file-tool journeys, served by the read, write and edit tool components: read/write/edit approval, retained previews and exact content, approved missing parents, denial, question selection/decline, cancellation and stale-preimage refusal. These fixtures do not establish every registered tool-role configuration or terminal child completion |
| `cargo test -p trogonai-harness-wasmtime-host --test guest_journal` | Direct journal contracts and built typed-guest queue acceptance: host grants, native disk reopen, ordered identities, stable retry receipts, explicit drain, consumed-input refusal, stale-writer fencing and fail-closed publication errors |
| `cargo test -p trogonai-harness-wasmtime-host --test guest_queue_crash_acceptance` | Owned-process kill: SIGKILL after idle queue admissions have durable receipts; fresh host scope, epoch and journal grant recover the ordered queue without implicit provider work, drain each identity once, and refuse replay after another reopen |
| `cargo test -p trogonai-harness-wasmtime-host --test wasm_restart_acceptance` | Guest-driven disk restart and owned-process kill: duplicate approvals/prompts do not repeat a mutation; cancellation and lost commit acknowledgements preserve their stated effects and receipts; a worker killed with an interrupted prompt or after publication reopens without implicit provider work or effect replay |
| `cargo test -p trogonai-harness-wasmtime-host --test explicit_recovery_acceptance` | Built core explicitly continues a plain Wasm checkpoint, preserving the original user, captured authority and remaining attempt budget; uncertain tool evidence cannot authorize another effect, and stored-credential/history-only checkpoints are refused |
| `cargo test -p trogonai-harness-wasmtime-host --test recovery_image_checkpoint` | Native checkpoint-only image envelopes and an accepted image prompt held in a built guest retain exact image identity, bytes and digest across reopen, without implicitly restarting provider work |
| `cargo test -p trogonai-harness-wasmtime-host --test wasm_content_acceptance` | Built core/embed rich tool content, image bytes, JSON, reasoning, error events, exact usage, event replay and history, with synthetic credential-exclusion assertions for the exercised sinks |
| `cargo test -p trogonai-harness-wasmtime-host --test wasm_resource_acceptance` | Built-guest resource reuse, cancellation/drop cleanup, traps and table ceilings; these bounded fixtures do not establish production performance budgets |
| `cargo test -p trogonai-harness-wasmtime-host --test workspace_read_tool` | Guest-driven against the built `workspace-read-tool`: it describes `read_file`, reads an admitted file (reassembled across host read windows) with a hash of the whole content, refuses an escaped path, a foreign tool name, a file over the read or invocation result limit (never truncated), and a pre-cancelled invocation (`Cancelled`); the guest's file handles are released after success and after refusal; a requested interruption fails the call and a fresh store still works; a memory budget the guest cannot grow within traps it; `wat` fixtures cover a `wasi:filesystem` import refused at load, an unlinked import failing to instantiate, and a guest trapping at instantiation. Store-level epoch interruption, budget limits, and cooperative yielding are covered by `cargo test -p trogonai-harness-wasmtime-host --lib tool_role`. Actual in-call trap and held-I/O cancellation fixtures are described below |
| `cargo test -p trogonai-harness-wasmtime-host --test list_files_tool` | Guest-driven against the built `list_files` role: it describes a read-only listing with an optional-path permission target; an omitted path lists the root, entries carry `/` and `@`, ignored directories are hidden, a subdirectory is headed with its workspace path, an empty directory says so, a hundred and one visible entries show the first hundred, more than two hundred raw entries carry the scan notice; a missing directory, a blank path, and a file are answered in the native words; a path out of the root is denied; arguments that are not an object are an invalid request |
| `cargo test -p trogonai-harness-wasmtime-host --test tool_component` | Guest-driven against the built `trogonai-embed` and `workspace-read-tool`: a model call to the role tool asks for permission like any approved tool, and once approved the file content reaches the follow-up provider request; a rejected permission keeps the content from the model. Direct calls keep success, denied (escaped path), invalid arguments, and cancelled distinct, and ignore workspace ids the guest names. Revoking the tool-call capability cancels an in-flight role call. Startup is refused for a name collision with a native tool, no admitted workspace, a duplicate tool name, a component that is not a tool role, bytes that are not a component, and a missing file. Flag parsing is covered by `cargo test -p trogonai-harness-wasmtime-host --bin trogonai-harness-wasmtime-host`. The held-read fixtures below separately exercise actual guest cancellation; they do not run a model-driven approval turn |
| `cargo test -p trogonai-harness-wasmtime-host --test search_tool` | Guest-driven against the built `grep_files` and `glob_files` roles: each describes its contract (read-only, standard approval, optional-path permission target); grep finds literal, case-folded, regular-expression, and include-filtered lines; glob lists paths, scopes to a path, and skips ignored directories; a path that escapes the root, an absolute path, and a directory symlink out are denied, and a file or directory symlink out is never searched or listed; a page cut by `head_limit`, the host page ceiling, or the invocation result limit says it is truncated and carries a cursor, and only the last page is complete; `mode` renders matches, unique files, or line and file counts in the `[grep]` text; `offset` pages and reports a window past the end; `context_lines` brackets a match with numbered neighbours, shows a line that overlapping windows share once (a match line as a match), is capped, and is ignored outside `matches`; a cursor from another pattern, filter, case setting, mode, or context size, a cursor combined with `offset`, a cursor in `count` mode, and forged cursors, are invalid arguments; invalid `mode`, `offset`, and `context_lines` values are refused; malformed arguments, a foreign tool name, and an invalid regular expression are refused; a pre-cancelled invocation is `Cancelled`; no handle stays open; a requested interruption fails the call and a fresh store still works; a budget below the guest's memory refuses to instantiate. Backend ceilings, cursor binding (including mode, context, and offset), output modes, context reads, unsupported query kinds, symlink and root escape, and cancellation are covered by `cargo test -p trogonai-harness-wasmtime-host --lib workspace_search`. The held-candidate fixture below separately exercises cancellation during an actual built grep call |
| `cargo test -p trogonai-harness-wasmtime-host --test search_tool_component` | Guest-driven against the built `trogonai-embed` and search components. The optional `candidate_files` role lists paths, pages within an admitted root and rejects a missing grant, an escaped root, an invalid filter cursor and oversized requests. A model grep asks for permission like any approved tool, and once approved the match reaches the follow-up provider request marked complete; a rejected permission keeps it from the model. Direct calls keep success, denial, invalid arguments, and cancelled distinct, and ignore workspace ids the guest names. A role call shapes output with `mode`, `offset`, and `context_lines`, and refuses a cursor replayed with a different context size. Revoking the tool-call capability cancels an in-flight call. Native startup serves both tools beside the file tool components. Startup is refused for no admitted workspace, a duplicate tool name, a component that matches no supported world, and a component that imports both workspace worlds |
| `cargo test -p trogonai-harness-wasmtime-host --test process_tool` | Guest-driven against the built `workspace_execute` role: it describes the native contract; stdout, stderr, and exit code reach the caller; a nonzero exit and a terminating signal are reported; output past the host cap is cut and says so with the byte counts; the result budget bounds what is returned; a timeout, the host wall-time cap, cancellation, and an interruption each kill the child and its background child (verified gone with `kill -0`) and release the process permit; a pre-cancelled call never spawns; a budget below the guest's memory refuses to instantiate; the child sees only allowlisted host variables and starts in the admitted root; a command the host does not authorize, or a state with no grant, never spawns; malformed arguments and a foreign tool name are refused; a command that reads stdin sees it closed, approved input the guest never writes is not delivered, and an `input` argument is ignored and never delivered. Host unit tests cover `write-input`: only the exact approved bytes are accepted, once, before launch; other bytes, a repeat, and a write after launch are refused; input past the cap never spawns |
| `cargo test -p trogonai-harness-wasmtime-host --test pty_tool` | Guest-driven against the built `terminal_run` role: output and exit code reach the caller with terminal line endings normalized; a nonzero exit and a terminating signal are reported; a command that prints forever is killed at the host output cap and its process group is gone; the result budget bounds what is returned; a timeout, the host wall-time cap, cancellation, and an interruption each kill the child and its background child (verified gone with `kill -0`); a pre-cancelled call never spawns; the child sees only allowlisted host variables plus `TERM` and starts in the admitted root; approved input reaches the command and an input the host did not approve is denied; a command the host does not authorize, or a state with no grant, never spawns; a zero session ceiling refuses to spawn; malformed arguments and a foreign tool name are refused |
| `cargo test -p trogonai-harness-wasmtime-host --test pty_tool_component` | Native startup and call path for the pty role: startup is refused for no admitted workspace, no `--admit-pty`, and a duplicate tool name; native startup serves `terminal_run` when admitted; a role call runs the approved command and refuses malformed input; revoking the tool-call capability cancels an in-flight call. There is no model-driven embed turn for this role |
| `cargo test -p trogonai-harness-wasmtime-host --test desktop_tool` | Guest-driven against the built `open_file` role with a recording opener that never opens a window: an approved workspace, external, or `~/` path opens as an absolute path; `http` and `https` URLs pass unchanged; `file:`, `javascript:`, `data:`, custom, and malformed URLs are refused before any launch; a missing path, an unauthorized target, a missing grant, an unsupported or failed launcher, and a pre-cancelled call each map to their error with no stray launch; one launch per call |
| `cargo test -p trogonai-harness-wasmtime-host --test desktop_tool_component` | Native startup and call path for the desktop role: startup is refused for no admitted workspace, no `--admit-desktop` (even with other admissions), and a duplicate tool name; native startup serves `open_file` when admitted; a role call opens only the approved target and refuses `file:` and malformed input; revoking the tool-call capability cancels an in-flight call. There is no model-driven embed turn for this role |
| `cargo test -p trogonai-harness-wasmtime-host --test process_tool_component` | Guest-driven against the built `trogonai-embed` and the process role: a model command asks for permission, and once approved it runs and its output reaches the follow-up provider request; a rejected permission never spawns it. Revoking the tool-call capability cancels an in-flight call. Startup is refused for no admitted workspace, no `--admit-process`, a collision with `--allow-workspace-execute`, and a duplicate tool name; native startup serves the tool when admitted |
| `cargo test -p trogonai-harness-wasmtime-host --test http_tool` | Guest-driven against the built `web_fetch` role and a loopback server, never the internet: it describes itself as a read-only URL tool; a granted page arrives marked untrusted; an error status is an error result; a redirect is reported and not followed; binary content is counted not returned; no grant, an unnamed host, https-only grants, and a grant to every host all refuse plain http without a request reaching the server; literal private, loopback, link-local, and `localhost` URLs are refused under a grant to every host; through an injected resolver, a name resolves once and the connection reaches that answer with the original `Host` header even if a later lookup would differ, and a name with any non-public answer is refused before a connection; a body past the host byte ceiling is cut off and one within it arrives whole; a server that never answers ends at the wall time; cancelling ends a request in flight; malformed or extra arguments are refused before any request; startup is refused without `--admit-network` or without a grant to admit, and native roles keep the HTTPS-only rule |
| `cargo test -p trogonai-harness-wasmtime-host --test mutation_tool` | Guest-driven against the built `write_file` and `edit_file` roles: each describes its contract (irreversible, standard approval, create-parent or existing-parent permission target); a write creates a file and its missing parents, overwrites an existing one, and an edit replaces exactly one match; a missing, ambiguous, or unchanged edit is refused; an escaping path and a symlink out are denied; a file changed on disk between stage and commit is a conflict and is not overwritten; an unauthorized or default-denied commit leaves the disk unchanged; the preview binds to the staged content; malformed arguments and a foreign tool name are refused; a pre-cancelled invocation is `Cancelled`; no handle or staged change stays open; a requested interruption fails the call; a budget below the guest's memory refuses to instantiate; the host staging ceiling refuses oversized content |
| `cargo test -p trogonai-harness-wasmtime-host --test mutation_tool_component` | Guest-driven against the built `trogonai-embed` and the mutation roles: direct calls keep success, denial, invalid arguments, and cancelled distinct, and ignore workspace ids the guest names; the host authorizes only the path the approved call named, so a guest cannot widen it. Revoking the tool-call capability cancels an in-flight call. Native startup serves edit beside the native read tool. Startup is refused for no admitted workspace, a duplicate tool name (including one the file tool components already provide), a lone `workspace-mutate` import, and a component that mixes workspace worlds. Model-driven cases distinguish safe Auto workspace creation from Ask-mode approval and rejection; rejection leaves the disk unchanged and returns a typed denial. Restart-specific approval and retry coverage is in `wasm_restart_acceptance`. The built `create_folder` role creates a directory and its missing parents and reports `created ...`, answers an existing directory with `directory already exists: ...` and changes nothing, refuses a file in the way, denies a path outside the workspace, leaves the disk unchanged when cancelled, and runs on a direct host call once the core approved it, because a new folder has no content to stage. The built `delete_file` role removes a file or an empty directory and reports `deleted ...`, refuses a directory that is not empty and a missing path, denies a path outside the workspace and the workspace root, leaves the file when cancelled, and runs on a direct host call once the core approved it. The built `rename_file` and `copy_file` roles move a file into missing parents and copy one while leaving the source, each replacing what the destination held; a missing rename source and a directory copy source are refused; a path outside the workspace on either side of a rename is denied with nothing moved; a cancelled call changes nothing; and both run on a direct host call once the core approved them |
| `cargo test -p trogonai-harness-tool-roles staged_mutation` (from a [trogonai](https://github.com/TrogonStack/trogonai) checkout at the pinned revision, where the crate lives) | Against the built `write_file` and `edit_file` roles through the shared staging service both hosts use: staging writes nothing; an approved write and edit land once; a denial, a change between stage and commit, and a second commit leave the disk as it was; a missing parent chain is created once; an external target and an unstaged direct call are refused; the retention bound and exact-key decode hold |
| `cargo test -p trogonai-harness-cli --test native_tool_components` | Process-level: the real `trogonai-agent ask` with `TROGONAI_AGENT_TOOL_COMPONENTS` offers the components' `read_file`, `list_files`, `write_file`, and `edit_file`; an allowed write lands with its missing parent and reports `wrote out/new.txt (6 bytes)`; an allowed edit replaces its one match; an absent `old_string` is refused in the native words; an unchanged write answers `No changes to ...`; a denied write and a `../` escape leave the disk unchanged. It uses the scripted provider and full-access or deny rules, not a person answering a prompt. `create_folder` is offered from its component and served by it: an allowed call reports `created out/new` and the directory exists, an existing directory and a file in the way are answered in the native words, a denied call and a `../` escape leave the disk unchanged. `delete_file` is offered from its component and served by it: an allowed call reports `deleted old.txt` and the file is gone, a directory that is not empty is refused in the native words, a missing path is refused by the core before any component runs, and a denied call and a `../` escape leave the files in place. `rename_file` and `copy_file` are offered from their components and served by them with the native success lines; a missing rename source is refused in the native words; a call denied by its own rule and a `../` destination change nothing |
| `cargo test -p trogonai-harness-wasmtime-host --test language_services_component -- --ignored` (after `mise run harness:component-lsp`) | The Cargo component job installs `rust-analyzer` and runs this suite with `mise run github:workflows:ci-cargo:language-services`. The built language component drives the server in a disposable Rust project. It checks definition, references and hover. Scripted Python servers check diagnostics, reuse, command restrictions, shutdown and unresponsive servers. Run `cargo test -p trogonai-harness-host-native --lib language_services` for host process policy and confined reads. |
| `cargo test -p trogonai-harness-wasmtime-host --test hook_component -- --ignored` (after `mise run harness:component-herdr-hook harness:component-http-tool`) | Guest-driven against the built `trogonai-herdr-hook.wasm` through the CLI's native hook host and a recording socket: a whole session reaches the granted pane in order (claim, rename, resumable session, working, blocked, idle, release), every line at the granted path with the reply budget; a Herdr that is not listening and a missing grant never fail a hook; events from two threads run one at a time with no request id reused; a component that imports more than the hook world never runs. `release_binary_pty`'s `native_herdr_hook_component_reports_the_session_to_its_pane` drives the real `trogonai-tui` against a fake Herdr socket once the component is built; built with `TROGONAI_AGENT_EMBED_HERDR_HOOK=rsworkspace/target/components/trogonai-herdr-hook.wasm`, `native_built_in_herdr_hook_reports_with_only_the_pane_named` checks a binary carrying the hook reports with only the Herdr pane named |
| `cargo test -p trogonai-harness-wasmtime-host --test role_registration` | The generic loader admits matching tool, provider, hook and MCP server packages before file access. It rejects incompatible packages, versions and the separate language-server role. Registration alone does not run a component. |

## Runner interruption

A runtime failure can leave a component unable to enter guest code again. Core
and terminal runners preserve the original run error with typed
`GuestShutdownUnavailable` context and release their owned host store. Guest
cleanup and remote cancellation remain unconfirmed in this outcome. Inspect
the full error chain or typed context to distinguish it from an ordinary
shutdown result.

Typed guest lifecycle errors and interruption while waiting on a host future
retain their existing shutdown attempt.

## Built guest lifecycle fixtures

The host library includes built-guest fixtures alongside its direct backend
tests. After building components, run:

```bash
cargo test -p trogonai-harness-wasmtime-host --lib workspace_files::
```

- `trap_tests::built_in_call_trap_releases_files_and_allows_same_engine_recovery`
  loads a dedicated test component that opens and reads an admitted file, then
  executes a Wasm `unreachable` instruction inside `call`. It asserts the typed
  trap, file cleanup before the error is released, preserved unrelated
  resources, unchanged workspace contents, and a normal admitted production
  read on the same engine. The test fixture is separate from shipped tools.
- `read_cancellation_tests::built_read_cancels_a_pending_open_without_blocking_its_executor`
  and `built_read_cancels_a_pending_data_read_and_releases_its_handle` hold an
  actual read guest inside a host future. Cancellation returns before that
  future is released, drops its resources, and leaves fresh work usable.
  `built_read_does_not_publish_content_after_a_cancelled_blocking_read_returns`
  releases a blocking backend before completion and asserts that late content
  is not published. It does not establish preemption of a native blocking
  operation.
- `search_cancellation_tests::built_grep_cancels_a_discovered_candidate_open_and_joins_its_scan_before_returning`
  lets the actual grep guest read a matching file, then holds acquisition of
  another discovered candidate. Cancellation joins the scan, releases the
  blocking worker slot, and permits fresh work before the held acquisition is
  released. No later candidate is acquired. This controlled backend does not
  prove interruption of every filesystem syscall or kernel stall.

## Native image persistence coverage

`acp_component::built_core_image_turn_reopens_native_disk` drives ACP image
prompt and session load through built core guests on native OS storage.
`built_embed_image_turn_reopens_native_disk_through_core` submits an inline PNG
through the generated typed embedding API, then loads it through a fresh core
guest. Both require the original backend and provider to be destroyed and check
restored provider bytes, media type, digest and conversation history.

`terminal_mcp_component::built_terminal_restores_captured_images_after_reopening_native_disk`
captures PNG files through `/image`, deletes the source files before submission,
and verifies bytes and history through a fresh backend and terminal guest. It
also checks explicit image removal and stale revision rejection. These are
handle-reopen proofs of image retention. Typed `agent.reopen` now loads an exact
host-authorized session and journal, with its separate queue coverage in
`guest_journal`; the image-turn fixtures above still restore typed-saved turns
through ACP core. Image retention tests alone do not establish process-kill or
power-loss recovery.

## Recovery coverage and limits

`guest_queue_crash_acceptance` kills an actual parent-owned worker with SIGKILL
after it has durably admitted an idle queue and checked duplicate receipts.
Fresh host backends, scope, epoch, journal grant and typed guest must recover the
original pending identities in order without contacting the provider. Explicit
drains run each once; consumed identities remain consumed after another reopen.

`wasm_restart_acceptance` separately kills workers while a provider body is
pending and after a file effect has published. Fresh core guests preserve the
accepted prompt or existing effect without implicitly calling the provider or
replaying a write. Other cases cover cancellation before approval, cancellation
during staging, duplicate approvals and lost commit acknowledgements.
`explicit_recovery_acceptance` drives explicit continuation through a fresh core
guest while retaining the checkpoint's original user, captured authority and
attempt budget, and keeps uncertain tools from repeating an effect.

These fixtures establish their stated process and storage boundaries. They do
not establish power-loss durability, every possible crash point, or behavior on
hosts and storage implementations that were not exercised.

## Terminal conversation coverage

`terminal_component_pty` runs the built terminal through the native host over a
real PTY and checks normal exit, invalid startup, and restoration after host
interruption. The provider selection scenario types a prompt and checks
that the offline provider's reply reaches the terminal. The streaming
command scenario checks that split output is
redacted while the command is alive and that cancellation stops the command
without closing the terminal.
`terminal_history_component` checks streamed text, draft cursor,
wrapping, resize, cancellation, conversation retention, fresh-guest resume,
and persistence-error reporting. `terminal_mcp_component` covers the host MCP
command surface, a model turn that selects and calls a host MCP tool (the call
reaches the broker only after the person approves it, and not at all when they
deny it), a code-mode program whose call the person approves or denies (the
denied call never reaches the broker and the program is told it was refused),
text-provider prompts and captured images;
`terminal_usage_component` checks responsive input during a pending host call.

`terminal_tools_acceptance` exercises the shared agent driver through a built
terminal guest whose file tools are the read, write and edit tool components. It verifies advertised tool dispatch,
read/write/edit approval, retained mutation previews, exact publication, denial,
question selection and decline, cancellation, and stale-preview refusal.

`terminal_mcp_component::turns_tests` runs the built terminal with a native
session store and a scripted provider. One test starts a child and checks that
the parent receives exactly one successful result before it answers. For a
sensitive read, the embedding client records the decision with
`ApplicationClient::answer_approval` before it sends the key to the guest.
Approval runs the read once. A denial or a key without a host answer runs
nothing. Cancellation releases the child and invalidates the pending offer.
The next child needs its own approval.

A separate test runs `lsp.hover` with a line and column through djs and the LSP component.
A Python language server fixture returns the symbol at that position. The test
checks that the provider receives the symbol and that no MCP tool is offered.

`acp_component` and `typed_embedding` separately exercise native-backed child
completion, parent continuation and sensitive-child Allow, Always, Deny and cancel
outcomes. The typed surface also covers ordinary child
create/configure/message/resume and completion replay.

Live external-service checks are not automated. Provider streaming is covered
offline by recorded HTTP fixtures (see the [HTTP recording
format](/reference/harness/http-recordings)); a recording replayed is evidence about the
adapter, not about the service today.

## Artifact provenance

`mise run harness:components` ends by running `mise run harness:component-provenance`, which
writes `rsworkspace/target/components/provenance.json`:

```json
{
  "built_at": "<UTC timestamp>",
  "commit": "<git HEAD>",
  "dirty": false,
  "rustc": "rustc 1.99.0 (...)",
  "wasm_tools": "wasm-tools 1.261.0",
  "target": "wasm32-unknown-unknown",
  "profile": "release",
  "wit_sha256": "<digest of every file under wit/>",
  "artifacts": {
    "trogonai-core.wasm": "<sha256>",
    "trogonai-term.wasm": "<sha256>",
    "trogonai-embed.wasm": "<sha256>"
  }
}
```

With `TROGONAI_COMPONENT_CACHE` set, the artifacts may be restored from an
earlier build of the same inputs. The record is then written again for this
checkout, so `commit`, `dirty` and the source digests describe it, while
`built_at` keeps the time of that build and `built_from_commit` names its
commit. Checkout metadata under `.git` is not a cache input, so a build script
watching `HEAD` does not block storing an entry that spans commits. The
Cargo-only CI job restores them from the last main run that built the same
inputs.

Guest-driven integration tests load artifacts through `required_component` in
`rsworkspace/crates/harness/trogonai-harness-wasmtime-host/tests/support/mod.rs`, which refuses to run
when:

- there is no record beside the artifact;
- the artifact's bytes are not the ones recorded, so something replaced it;
- the `wit/` tree has changed since the build, so the test binary's bindings
  and the guest's were generated from different contracts.

Library lifecycle fixtures include the same support module; the trap fixture
uses its `required_test_component` loader and has its own provenance record
under `rsworkspace/target/components/test-fixtures/`.
Test fixtures are excluded from the product artifact allowlist.

Each refusal names `mise run harness:components` as the fix. The last one may be
downgraded to a printed `STALE:` warning with `TROGONAI_AGENT_ALLOW_STALE_COMPONENTS=1`
for local iteration; the first two cannot be. Under `--nocapture` each
accepted artifact prints an `EVIDENCE:` line with its build time, commit,
whether the tree was dirty, and the toolchain.

## Skipped is not passed

`TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1` at build time marks every artifact-dependent
test `#[ignore]`, so a skip lands in libtest's ignored column rather than
counting as a pass. A run with that variable set proves nothing about the
guests, whatever its pass count, and must not be quoted as if it did. The
presence of a source-accounting report does not establish that any component
runs.
