# Headless `ask`: output, exit codes and permissions

Reference for what `trogonai-agent ask` writes to stdout, and how to decide
its permissions in advance, so a script, CI job or another program can run it
without a terminal. It is stated from `rsworkspace/crates/harness/trogonai-harness-cli/src/ask`.
To answer permission requests or steer a turn from a program, use
`trogonai-agent acp` instead (see [protocols.md](/reference/harness/protocols)): `ask` streams
observations, but it takes no commands.

## Exit codes

A script can branch on the process exit code before it reads any output. The
`exit_code` field of the JSON result always holds the same value.

| Code | Meaning | What to do |
| --- | --- | --- |
| 0 | The run finished | Nothing |
| 1 | It failed for a reason none of the other codes name | Read the result's `error` |
| 2 | The command line, or the rules it gave, could not be used | Fix the flags; the model was not called |
| 3 | No credential, or the credential was refused | Sign in, or check the key |
| 4 | The provider or the gateway refused or failed | Retry, or try another route |
| 5 | A recovery is paused | Resume with `--resume <id> --continue-recovery` |
| 6 | The turn ran out of steps, or its replies used its token budget | Read `final_verification` if present before deciding whether to retry |
| 7 | The run was held to a `--contract` and the contract was not met. The JSON result's `error` is `ContractUnmet` | Read the report after the answer; see [Task contracts](#task-contracts) |
| 124 | `--max-duration` passed before the run finished | Allow more time; the result's `error` is `TimedOut` |
| 130 / 143 | SIGINT / SIGTERM stopped the run | The process ends by that signal |

When several causes apply, the most specific one decides, in this order: 124,
then 3, 6, 7, 5, 4 and 1. A refused credential explains a provider refusal, and a
step cap explains a failed turn.

## Time limits

| Flag | Bounds |
| --- | --- |
| `--timeout SECS` | Each shell command whose call names no timeout of its own. A command that runs past it is stopped, and the model gets its result. The run goes on. |
| `--max-duration SECS` | The whole run. When it passes, the run is cancelled the same way an interrupt cancels it, and ends with 124. A JSON run still writes its result line, with `"error": "TimedOut"`. |

Both take whole seconds, at least 1. Both also accept the `--flag=SECS`
spelling. A value that is not a positive whole number is `InvalidAskArgs`.

## Step limits

Two settings cap how many model steps a turn may take. Both are whole numbers,
both may be stated in a workspace settings file, and for both `0` means no cap.

| Setting | Caps | Unset |
| --- | --- | --- |
| `max_agent_steps` | One turn of the run itself. A run that reaches it ends with exit code 6. `TROGONAI_AGENT_MAX_AGENT_STEPS` overrides it for one process. | 200 steps, for `ask` and the `pr` and `issue` workflows: nobody watches them, so they are never uncapped by default. An editor session (`trogonai-agent acp`) has no cap. |
| `max_subagent_steps` | One turn of a child session the `subagent` tool started. It has no environment override. | 100 steps |

A child session is held to the tighter of the two, so neither setting lifts the
other.

A child spends the last step its cap allows summarizing. That step offers the
model no tools and tells it to reply with what it accomplished, what remains,
and anything it found. The step counts toward the cap, not beyond it. The
child's turn then completes on that summary, which ends with a line saying the
child stopped at the step limit before finishing. If the model answers that
step with a tool call or with nothing, the child keeps the work it had done and
its turn ends as failed, the same as a child whose cap is reached without a
summary. A cap of one step has nothing to summarize, so that step keeps its
tools. A root turn never summarizes: it ends as failed when it reaches
`max_agent_steps`.

## Token budget

`max_turn_tokens` caps the tokens one turn's model replies may use. Each reply
the turn accepted adds the input and output tokens the provider reported for
it. Before each new step the turn checks the total, and once the total reaches
the budget the turn ends as failed with a notice naming the budget, with exit
code 6, the same as a step limit. The trace names this ending `token_limit`.
A reply already under way is not cut short, so a turn can overshoot the budget
by its last reply.

The setting is a whole number, may be stated in a workspace settings file, and
`0` means no cap. Unset, a turn has no token budget.
`TROGONAI_AGENT_MAX_TURN_TOKENS` overrides it for one process. A child session
gets the same budget and counts only its own replies against it.

## Session token ceiling

`max_session_tokens` caps the tokens one session may spend across all its
turns: the input and output tokens of every reply its turns accepted, cached
input included, plus what tools spent on their own model calls. It works like
the turn budget: it is checked before each new step, a turn that finds it
reached ends as failed with exit code 6 and the trace ending `token_limit`, and
a session can overshoot it by its last reply. The notice says it was the session
ceiling and gives what the session spent and the ceiling.

The setting is a whole number, may be stated in a workspace settings file, and
`0` or unset means no ceiling. `TROGONAI_AGENT_MAX_SESSION_TOKENS` overrides it
for one process. A resumed session starts from the reply usage it already
saved; tool spend from earlier processes is not saved.

Each reply a child session accepts counts against its parent's ceiling too. A
child stops before its next model call once its parent reaches the ceiling, and
its turn ends with `token_limit`. The parent then ends at its next step with a
notice saying the ceiling was reached inside a child session.

## Tools offered

Every tool the model is offered is sent with every model call, so `ask` leaves out
the tools an unattended run has little use for:

| Tool | Why it is left out |
| --- | --- |
| `ask_user_question` | No person is there to answer. |
| `open_file` | No desktop is there to open it on. |
| `subagent` | Delegation, rarely needed for one task. |
| `web_search`, `web_fetch` | Web work. `shell` can still run `curl`. |
| `semantic_search`, `memory`, `install_skill` | Rarely used by a single task. |

On coding suites this cut the prompt tokens a run sent by about a quarter, with
no change in how often the code passed its tests. The system prompt names the
tools that were left out and says to use `shell` instead, so the model does not
call one by a guessed name.

`--tools` changes the set:

| Value | Offers |
| --- | --- |
| `all` | Every registered tool, as the interactive shell does. |
| `only:name,...` | Exactly the named tools. The run fails before the first model request if any are unavailable. |
| `+name,-name` | The default set, with each `+name` added back and each `-name` taken out. |

For example, `--tools +web_fetch,+subagent` adds two tools back, and
`--tools -shell` takes `shell` away. If an adjustment names an unknown tool,
the run reports it on stderr and continues.

Use `--tools only:read_file,write_file` to require exactly those two tools.
This form disables MCP startup and home directory expansion in file tool
paths. Permission rules still apply. Restrict paths separately with
`--deny` and `--allow`. Other forms, empty lists and duplicate names in
an exact list produce `InvalidAskArgs`.
The interactive shell, `acp` and the WebAssembly surfaces are unchanged.

## Child session limits

`ask` offers the `subagent` tool only when `--tools` adds it back (see
[Tools offered](#tools-offered)).

`max_running_subagents` caps how many child sessions the `subagent` tool may
have running a turn at once, counted across the whole run. It is a whole
number, `0` means no cap, and it defaults to 8, which is also how many calls
of one batch run at once, so a full batch of `request.run` calls is never
refused by it. A call that would start one more child turn than the cap allows
is refused with `too_many_running_children` and not retried; the model is told
to wait for a running child, or cancel one, and then start it. A message to a
child that is already running starts no new turn and is not counted.

A run also keeps at most 256 one-off children, and finished ones still count,
because their operations must stay replayable. A run that reaches that limit
is refused with `child_limit_reached` and told to send further work to a
persistent child, or do it directly.

A child started with `access: "read_only"` is offered only those of the
parent's tools that a read-only (plan) mode allows, the same set plan mode
offers: no edits, no shell, and no MCP tools, whose effect only their server
can vouch for. A host that names no read-only tools offers such a child none. A read-only child stays read-only for its life,
including later messages and restarts, and so is any child placed under it.

### Worktree isolation

A child started with `isolation: "worktree"` (on `request.run` or
`command.create`) works in a git worktree of its own instead of the parent's
checkout. The field is offered only where the host can run git and the
`subagent_worktrees` setting is on, which it is by default; set it to `false`
to stop offering it. A call that names it where it is not offered is refused
with `isolation_unavailable`.

Isolation is strict. When no worktree can be made, because the host cannot run
programs, there is no agent home, the parent's directory is not in a git
repository, the repository has no commit, or git refuses, the call is refused
with `isolation_unavailable` before any child is saved. The refusal's reason
names the cause and what to do instead. The child is never started in the
parent's checkout.

| What | Where |
| --- | --- |
| Worktree | `<agent home>/worktrees/<repository>-<hash>/<child id>`, outside the repository |
| Branch | `trogonai/agent-<child id>` |
| Start | The parent's current `HEAD`. Uncommitted changes in the parent are not copied; the child is told which paths they are on its first turn. |

Every tool the child runs, including file paths, the path scope and the
working directory of a command, is rooted at its worktree, and stays there
when the child is resumed. Nothing is merged back for the child: its changes
stay on its branch for the parent to review.

A worktree is cleaned up when its child is finished: a one-off child when its
run ends, a persistent child when it is closed. If the child changed nothing,
committed or not, its worktree and branch are removed; otherwise both are kept.
A closed child that is reopened gets its removed worktree back at the same
path. A cleanup that fails is reported and leaves the worktree where it is; it
does not fail the parent's turn.

The parent is told what became of the worktree under `worktree`, in the result
of `request.run` and in the receipt of a `command` about the child:

```json
"worktree": {
  "branch": "trogonai/agent-…",
  "base_commit": "<full commit id>",
  "path": "/home/…/worktrees/…",
  "changed_files": ["src/lib.rs"],
  "removed": false
}
```

`path` is `null` once the worktree is removed. `changed_files` names at most
100 paths, with `"changed_files_truncated": true` when there were more, and
`"cleanup_error"` appears when the changes could not be read or the worktree
removed. An inspection of the child's status or configuration shows `branch`,
`base_commit`, `path` and `removed`. A child that shares the parent's checkout
has no `worktree` field anywhere.

Where the step caps are read from depends on how the surface starts.

| Surface | Root turn | Child session turn |
| --- | --- | --- |
| `trogonai-agent ask` and the interactive shell | The person's settings and the workspace file | The same two files |
| `trogonai-agent acp` | The person's settings and the workspace file. Only the workspace file when the host gave the agent no home. | The same |
| The terminal component | Not capped. The host's launch document carries no step limit, and the component reads no settings for one. | The workspace file only. A child's own runtime starts embedded, which reads the workspace's settings and nothing else, so a cap kept in a person's own settings does not reach it. |

## Task contracts

`--contract PATH` holds the run to a task contract: a goal, the acceptance
checks that decide whether it was reached, and the files those checks depend
on. When the model says it is done, the harness runs the checks itself instead
of taking the model's word for it.

```json
{
  "id": "fix-parser",
  "goal": "The nested-expression parser handles every case in tests/parser.rs.",
  "checks": [
    { "id": "tests", "run": ["cargo", "test", "-p", "parser"], "timeout_secs": 600 },
    { "id": "lint", "run": ["cargo", "clippy", "-p", "parser", "--", "-D", "warnings"] }
  ],
  "protect": ["tests/**"],
  "max_attempts": 3
}
```

| Key | Means |
| --- | --- |
| `goal` | What the run is for, restated to the model on every step. At most 4 KiB. |
| `checks` | 1 to 32 checks, run in order from the workspace root. `run` is an argument vector, never a shell string. `timeout_secs` is 1 to 3600 and defaults to 600. |
| `protect` | Workspace-relative globs. `*` and `?` match within one path segment and `**` matches any depth. The files they match must not be created, changed or deleted. |
| `max_attempts` | How many times the model may claim completion, 1 to 20. Defaults to 3. |
| `verify_on_step_limit` | Optional boolean in the file supplied to `ask --contract`. Defaults to `false`. Set to `true` to run the checks once more on a JSON run that exits 6. |
| `id` | Optional. Without it the contract is named after a digest of the file. |

With this option, the final result from `--json` or `--output-format stream-json`
can contain `"exit_code": 6, "final_verification": "passed"`. The turn reached
its step limit and the current workspace passed a fresh evaluation against the
protected-file baseline. A changed protected file or a check that exits nonzero
gives `failed`. When the checker cannot establish a verdict (for example, the
only check times out or cannot start), the value is `could_not_verify`.

Supply the opted-in file on each invocation, including a resume. The extra
evaluation can run commands with side effects. It uses the caller's launch
terms and reports `could_not_verify` if the active terms changed. It spends
zero completion claims and makes zero model calls. The run deadline also
covers this evaluation. Other exit codes and runs without the option omit
the field.

What happens when the model finishes:

- **Every check passes:** the run ends normally with exit code 0.
- **A check fails while attempts and steps remain:** the turn goes on. The
  model is shown each check's exit code and the end of its output.
- **A check still fails when attempts or steps run out:** the run ends with
  exit code 7, and the report follows the model's last answer. A JSON run's
  result has `"error": "ContractUnmet"`.
- **A protected file changed:** the run ends at once with exit code 7. No check
  runs, because checks whose inputs were rewritten would only report what the
  rewrite says.

Checks are judged by the `contract-checker` WebAssembly component, never by the
agent. The host lets the component start only the contract's own commands,
inside the workspace root. A release binary carries the component.
`TROGONAI_AGENT_CONTRACT_CHECKER_COMPONENT` names another build of it, for
example one from `mise run harness:component-contract-checker` or a team's own checker.
A run with `--contract` and no checker stops with exit code 2.

For a runnable example that checks both a tool's data and the agent's final
file, see the [invoice reconciliation contract](https://github.com/TrogonStack/trogonai/blob/main/experiments/harness-benchmarks/invoice-pilot/read-verdict.md).
The [Rust repair example](https://github.com/TrogonStack/trogonai/blob/main/experiments/harness-benchmarks/calendar-repair/README.md#use-the-contract)
generates a contract that reports a failing test case and checks the submitted function.

A check starts with a fixed environment: `PATH`, `HOME`, `USER`, `LOGNAME`,
`LANG`, `LC_ALL`, `LC_CTYPE`, `TMPDIR`, `TERM` and `SHELL`, as far as they are
set. A toolchain found through a variable of its own, such as `RUSTUP_HOME`,
`CARGO_HOME`, `JAVA_HOME` or `VIRTUAL_ENV`, needs that variable named in
`TROGONAI_AGENT_CONTRACT_PASS_ENV`, a comma-separated list. Each named variable
that is set reaches every check with its current value.

The list belongs to whoever launches the agent. Neither a contract nor the
workspace can widen it, because the model can write a contract and every check's
output is shown to it. For the same reason, a name containing `KEY`, `SECRET`,
`TOKEN`, `PASSWORD`, `CREDENTIAL` or `AUTH` is refused at launch, as is anything
that is not a variable name.

A check's report shows the end of its standard output, then the end of its
standard error, because most test runners print why they failed on stderr. The
two are not interleaved.

A contract belongs to the session, not just one turn. The session records the
contract and the baseline before the first turn, and the claims spent after
every turn:

- **Resuming without `--contract`:** the run stays held to the recorded contract.
- **Resuming with the same `--contract`:** the recorded contract is restored.
  Its baseline is not taken again, so a protected file changed while the
  session was closed ends the next claim as tampered.
- **Claims carry over:** a session that has spent all its claims ends at the
  first claim of any later turn.
- **A `--contract` with a new `id`** replaces the recorded contract, with a
  fresh baseline and a full budget.
- **A `--contract` that reuses the recorded `id` and only tightens it**, by
  appending checks, protecting more paths or lowering `max_attempts`, is
  applied on top of the recorded contract. Only the newly protected files are
  measured; every earlier digest and spent claim stays.
- **A `--contract` that reuses the recorded `id` any other way** is refused
  with `ContractConflict` (exit 2), so a session cannot quietly loosen or
  reset what it is held to.

Claims are recorded at the end of each turn. A crash in the middle of a turn
can forget that turn's claims, never an earlier turn's.

A run that cannot be held to its contract stops before the model is called.
A JSON run still writes its one result line, with `error` naming the reason:

| `error` | Exit code | Cause |
| --- | --- | --- |
| `ContractFileReadFailed` | 2 | The file is missing, unreadable, or over 256 KiB |
| `InvalidContractFile` | 2 | The file is not a contract; stderr says which rule it breaks |
| `ContractCheckerUnavailable` | 2 | No contract-checker component was selected or embedded |
| `ContractConflict` | 2 | `--contract` reuses the id of the session's contract with terms that do not only tighten it |
| `ContractBaselineFailed` | 1 | A protected file could not be read to record its starting state |

### Contracts the model proposes

When a contract checker is available, the model is offered a `task_contract`
tool. It is never offered to a child session.

| Action | Effect |
| --- | --- |
| `view` | Shows the contract in force and the claims spent. |
| `propose` | Drafts a contract from `goal`, `checks`, `protect`, `max_attempts` and an optional `id`. The draft holds the run only once it is approved, and then takes effect from the next step. |
| `add_check` | Appends a check to the active contract, at once and without approval. |
| `protect` | Protects more paths in the active contract, at once and without approval. Only the new paths are measured. |

The model may write its own definition of done but may never approve it. A
proposal is approved by the first of these that can answer:

1. **A person at the terminal**, when `ask` may prompt. Anything but `y` is a
   refusal, and a refusal is final.
2. **The `contract-approver` WebAssembly component**, a pure policy that sees
   only the draft. A release binary carries the reference policy: every
   check runs `cargo`, `npm`, `pnpm`, `yarn`, `pytest`, `go`, `make`, `mvn`,
   `gradle` or `dotnet`; at least one path is protected; and `max_attempts`
   is at most 5. `TROGONAI_AGENT_CONTRACT_APPROVER_COMPONENT` names another
   policy. A policy that traps, runs out of time or does not link counts as a
   refusal.
3. **Nobody:** the draft is not adopted, and the model is told that nobody
   can approve a contract in this run.

A proposal replaces an active contract, so it always needs approval. Anything
that would loosen an active contract is refused as a result the model can
correct, and the run continues held to what it had. An adopted or tightened
contract is recorded in the session like one given with `--contract`.

Outside full access, every protected glob is also denied to the model's tools
for the run, after every `--allow`. Full access enforces no deny rules, so
there the digests alone catch a change. Shell commands can write files that
path rules never see, and the digests catch those too.

## Permissions for one run

With no person to ask, a call that needs approval is denied. The model gets a
`permission_required` result and the turn goes on. To decide calls in advance,
give rules for this run on the command line:

| Flag | Adds |
| --- | --- |
| `--allow PERMISSION[:PATTERN]` | An `allow` rule |
| `--deny PERMISSION[:PATTERN]` | A `deny` rule |
| `--permissions-file PATH` | Every rule in a JSON file |

- **Rule syntax.** `PERMISSION` is a category or a tool name, exactly as in a
  settings `permission` key: `bash`, `edit`, `read`, `write_file`. `PATTERN` is
  the target to match, such as a command, a path glob or a domain. Leaving it
  out covers every target. The value splits at the first `:`, so
  `bash:git push*` and `edit:src/**` both work. Each flag also accepts the
  `--allow=RULE` spelling.
- **File format.** A `--permissions-file` holds a settings `permission` value,
  for example `{"bash": {"git *": "allow"}, "edit": "deny"}`. It goes through
  the same parser as settings, and it must be 1 MiB or smaller.
- **Order.** The rules apply after the ones in settings, in command-line order,
  and the last matching rule decides a call. A flag therefore overrides
  settings for the calls it matches. These rules last for the run only and are
  never saved.
- **Refused combinations.** Each of these stops the run with exit code 2
  before the model is called:
  - Settings rules that could not be read fall back to refusing every call. In
    that state, only `--deny` rules are accepted; an `--allow` stops the run
    with `PermissionRulesUnreadable`.
  - Full access (`--yolo`, `--full-access`, or a saved full-access mode)
    applies no rules at all. A `--deny` there would never be enforced, so the
    run stops with `DenyRuleIgnoredInFullAccess` instead of dropping it.
- **Bad input.** A malformed rule is `InvalidAskArgs`. A missing, unreadable or
  oversized file is `PermissionsFileReadFailed`. A file that isn't a
  `permission` value is `InvalidPermissionsFile`.

## Choosing a format

| Flag | Stdout |
| --- | --- |
| *(none)*, stdout piped | Assistant text as it arrives; notices and tool progress go to stderr |
| *(none)*, stdout a terminal | Assistant text plus tool start and finish lines |
| `--output-format text` | The same as giving no flag |
| `--json` or `--output-format json` | One result object, written when the run ends |
| `--output-format stream-json` | One observation envelope per line while the run goes, then the result object as the last line |

`--output-format` also accepts `--output-format=<value>`. Naming two different
formats, for example `--json` with `--output-format stream-json`, is refused
as `InvalidAskArgs`. `--json` with `--output-format json` is accepted.

## The result object

`--json` writes one object followed by a newline. These keys are always
present:

- `output`, `final_output`, `exit_code`
- `model`, `resolved_provider`, `session_id`
- `steps`, `tool_calls`, `usage`, `loaded_files`

`error`, `auth_failure` and `recovery` appear only when they apply. A run that
fails before it starts, such as a bad flag, still writes this object, with
`error` naming the failure.

`model_calls` counts the times the run asked a model, once the run has started:

```json
"model_calls": {"total": 3, "requests": 4, "by_purpose": {"agent": 3}}
```

- `total` counts each call once, however many requests its retries took. It
  includes calls a subagent made for the run, and side calls such as compaction
  or a session title.
- `requests` counts what was sent on the wire, retries included.
- `by_purpose` splits `total` by what each call was for (`agent`, `compaction`,
  `vision`, `title`, `permission_review`, `web_search`, `auxiliary`). It names only
  the purposes the run used.

`loaded_files` names the instruction and skill files the run read, each with a
digest of its content. Two runs of the same build can then be compared to find
the file that changed between them:

```json
"loaded_files": [
  {"kind": "instruction", "path": "/work/repo/AGENTS.md", "delivered_sha256": "4a46…", "sha256_at_end": "9b0e…"},
  {"kind": "skill", "skill": "review", "path": "/work/repo/.agents/skills/review/SKILL.md", "sha256": "17cc…"}
]
```

- Instructions come first. Skill files follow in the order they were first
  read.
- A skill entry's `sha256` covers every byte of the file, so it matches what
  `sha256sum` prints for it. An edit past the size limit still changes it.
- An instruction entry's `delivered_sha256` covers the section the model was
  shown, after the size limit. That is why it has a different key.
- An instruction entry's `sha256_at_end` covers every byte of the file as it
  was when the run ended, so `sha256sum` can check it. If the run edited the
  file, it is the edited file's digest, while `delivered_sha256` still names
  what the model was shown. An entry whose file could not be read then has no
  `sha256_at_end`.
- A file read more than once with the same content is listed once. A file that
  changed between reads is listed at each version.
- The opening instructions come first. Instructions for a directory that a
  later tool call reaches follow, in the order they were delivered. A reminder
  of rules already shown is not listed again.
- A resumed session lists only what this run was given, not what earlier
  runs were given.
- A file over the 64 MiB safety ceiling has no digest and is not listed.

`steps` is not a model-call count: it counts the tools the run executed. A
response that asks for three tools is one model call and three steps.

Under `stream-json`, the object is the same but its first key is
`"type": "result"`. That key tells a reader the stream has ended.

## Observation envelopes

Every line before the result is one `EventEnvelope`, as defined in
`trogonai-harness-output/src/session_event.rs` in the [trogonai](https://github.com/TrogonStack/trogonai) monorepo. ACP
embedding and the WASM `embed` world use the same type.

```json
{"protocol_version":1,"seq":1,"session_id":"…","turn_id":1,"event":{"type":"text_chunk","origin":"assistant","text":"Hello"}}
```

- `protocol_version` is the envelope schema version, currently `1`.
- `seq` starts at `1` and increases by one on every line.
- `session_id` is the same on every line of a run. It is taken from the first
  event, so it stays the same even if the session is discarded later in the
  run.
- `event.type` is one of the following. The projection is the agent crate's
  `session_events::{project_text, project_lifecycle}`.
  - `text_chunk`: source text before any rendering, with `origin` set to
    `assistant` or `operational`. A rendered copy is never streamed a second
    time.
  - `tool_started`: `call_id`, `tool_name` and `arguments_json` (which may be
    null).
  - `tool_output`: progress text from a running tool.
  - `tool_finished`: `call_id`, `outcome` and `result`.
  - `turn_finished`: `outcome`.

A run that has no session id yet writes no envelopes. Every native run gets an
id before its first turn: `--no-save` generates a throwaway one, and saved runs
open their session first. `stream-json` follows the same permission rules as
`--json`.

## The same run over WebAssembly

`trogonai-harness-wasmtime-host headless trogonai-embed.wasm [flags] -- <prompt>`
runs one prompt through the `embed` component and reports it with the same
contract. The guest runs the turn; the host opens a session, sends the prompt
(after `--`, or on stdin), and writes what the guest streams. It is stated
from `rsworkspace/crates/harness/trogonai-harness-wasmtime-host/src/headless.rs`.

- **Formats:** `--output-format text|json|stream-json`, and `--json`. The
  envelopes are the ones above, read back from the guest's typed
  `session-event`s, and the run ends with the same result object. `model` is
  the configuration's `defaultModel` and `resolved_provider` is `host`. A
  failed run adds `error_message`, the guest's own words.
- **Permissions:** `--allow`, `--deny` and `--permissions-file` take the same
  syntax as `ask` and are applied in the order given. They travel to the guest
  as the session configuration's `permissionRules`, so its own gate matches
  them against each call's resolved target. Any request the guest still makes
  is answered `reject-once`, the same as `ask` without a terminal.
  - **Patterns.** A path pattern is a glob relative to the workspace root, such
    as `edit:src/**`; an absolute path inside the workspace matches nothing. A
    write is judged by everything reaching its path touches, so an `allow`
    has to cover the directory (`edit:docs/**`), while a `deny` on any part
    refuses the call.
  - **Mode.** With `--native`, the run enforces the permission mode the
    profile saved: the host passes it to the guest as the configuration's
    `permissionMode`. A `permissionMode` already in `--configuration` wins.
    Without `--native` and without that key, the guest starts in its default
    mode, `auto`, which runs writes inside the workspace unasked.
  - **Refused combinations.** The guest refuses the same combinations `ask`
    does, before the model is called: the run exits 2 and its `error_message`
    names `DenyRuleIgnoredInFullAccess` or `PermissionRulesUnreadable`.
  - **Settings rules.** The guest does not read the profile's saved
    permission rules yet, so only the run's own rules apply. Repeat a saved
    `deny` with `--deny` or `--permissions-file`.
- **Limits:** `--max-duration SECS` cancels the turn when it elapses. SIGINT
  and SIGTERM cancel it the same way.
- **Provider:** a run needs a model provider, from either source:
  - `--provider-component <component.wasm>` serves turns from a
    `stream-provider` component. That component is granted only the
    `defaultModel` from `--configuration`, and a run without one exits 2.
    Without `--native`, the whole run stays in WebAssembly and needs no
    credential:

    ```bash
    trogonai-harness-wasmtime-host headless trogonai-embed.wasm \
      --provider-component trogonai-reference-provider.wasm \
      --configuration '{"defaultModel":"reference/offline"}' --json -- hi
    ```

  - `--native` signs the host's own provider in through the native credential
    store.
- **Host:** capability and store flags are the runner's own (`--native`,
  `--allow-workspace-files`, `--tool-component` and the rest). Every run opens
  a new session: `--session` is refused with exit 2, because reopening a
  stored session needs a durable journal this runner does not yet grant.

The exit codes are a subset of `ask`'s, because the `embed` world cannot yet
tell an auth, provider or step-limit failure from any other:

| Code | Meaning |
| --- | --- |
| 0 | The turn completed. |
| 1 | The turn failed, the guest reported an error, or the run could not start. |
| 2 | A flag, the prompt or the run's permission rules could not be used. Nothing ran. |
| 5 | The turn paused with work a later run can resume. |
| 124 | `--max-duration` elapsed. |
| 130 / 143 | SIGINT / SIGTERM. |
