# Compare real print-mode agents

Which messages does each binary send to the OpenAI Responses endpoint,
and what happens to the workspace, when the endpoint returns the same
scripted replies? Run one case per disposable home. Use the full inventory
even when a process exits early or a driver covers only one variant.

## Prepare the references

Use Python 3.12 or later, Docker and local Git clones containing the
[reference commits](../cases/inventory.json). From the repository root,
supply the clone paths as arguments.

```sh
live=experiments/harness-fidelity/live
python3 -B "$live/build.py" "$FREEHAND_CLONE" "$PI_CLONE"
```

The build reads Git archives at the pinned commits. It needs registry
access to install Python wheels and the locked Node dependencies with
lifecycle scripts disabled. Pi also requires generated JSON absent from
its source archive. The builder verifies the SHA-256 of the matching
package, extracts only the catalog JSON, and runs Pi's own consistency
check without networking. The base image tags and transitive wheel
versions can move. Keep the resulting image ID with the observations.

## Run both conditions

Build the style binaries from a clean revision on macOS. Pick a private
output directory outside the fixture tree. Never publish raw captures.
They include prompts, working directories, tool arguments, model outputs
and local session identifiers.

```sh
revision=$(git rev-parse HEAD)
(cd rsworkspace && mise exec -- cargo build --locked -p trogonai-harness-freehand -p trogonai-harness-pi --bins)
bins=$PWD/rsworkspace/target/debug
runs=$(mktemp -d)
python3 -B "$live/collect.py" reference "$runs/ref1"
python3 -B "$live/collect.py" candidate "$runs/native1" --bin-dir "$bins" --revision "$revision"
python3 -B "$live/collect.py" reference "$runs/ref2"
python3 -B "$live/collect.py" candidate "$runs/native2" --bin-dir "$bins" --revision "$revision"
python3 -B "$live/compare_runs.py" \
  --reference "$runs/ref1" --candidate "$runs/native1" \
  --reference "$runs/ref2" --candidate "$runs/native2" > "$runs/diagnostics.json"
```

For a shorter run, add the same repeated `--case` selections to each
collection. Use a new directory for every trial. The comparison rejects
mixed revisions, changed binary hashes, mismatched inputs and reused
directories. Inspect missing cases, failed processes and first differences
before interpreting any aggregate.

Both Pi processes use the provider alias `loopback` and receive
`PI_OFFLINE=1`. The native Responses model
uses the fixture’s `supports_images` value for `supports_vision`.
Both conditions use a disposable Git workspace, a fresh environment,
a synthetic key, a local model entry and a loopback recorder. The
FreeHand reference sets `FREEHAND_HOME` to the restored home so its
configuration, user guidance and skills share a directory. The comparator
rejects older captures that cannot prove that mapping. The
reference runs as an unprivileged user in a read-only Linux container
with only the loopback interface and a temporary writable filesystem.
Docker receives a fixed list of Python modules, one run record and
the digest-verified fixture over standard input. There is no host
directory mount. The driver verifies the restored tree again and
deletes the staging directory before starting the agent. This keeps
host caches, other fixtures, the run record and future replies out of
the agent's filesystem.
The candidate runs under a macOS sandbox that allows outbound connections
only to the recorder port. The isolation test checks the permitted
port and a second, denied loopback port. No model service is needed.
Only reviewed shell commands and file targets can be scripted. The
long-output probes use the standalone macOS Command Line Tools Python
interpreter. The driver sets the disposable login profile for FreeHand
so the system shim cannot add Xcode cache errors to the output.

The collector gives both processes the same `LOGNAME` and `USER` label,
`node`, because FreeHand includes the login name in its Bash declaration.
It checks the reference container's effective account and records the label
as `fixture_user` on both sides. The native process keeps its own OS
identity. Compare captures with matching labels.

### Verify request coverage

Both live drivers check each Responses request body in memory before
redaction or budget truncation. The [guard](../recorder/privacy.py)
checks decoded JSON for known credential patterns, private paths,
hidden instructions and benchmark metadata. It also checks the active
case ID and the synthetic key. It excludes HTTP headers. Encodings
and identifiers outside the checks can escape detection.

The recorder refuses a flagged request and subsequent retries. The
collector discards the affected capture. Inspect any `collection_error`
before using results. For accepted captures, each trial's `audit.checked`
must equal its request count and `audit.blocked` must be zero. The
comparator rejects captures without that evidence. Rerun both sides
when comparing against historical data collected without the guard.

## Compare follow-up tool outputs

Add `--tool-outputs` to each collection and to the comparison command
to run the 18 FreeHand and 15 Pi scripts that request tools and retain
the next request's input. Selection uses the scripts before execution.
The budget probe retains a digest only. Missing runs still count in
`output_cases`. Use a fresh home for every run and alternate which side
goes first between pairs.

`same_output_items` compares the complete ordered arrays of
`function_call_output` items for every request, including repeated history,
IDs, images, errors, paths and elapsed time. A case counts once, only if
every pair matches. Check completion separately.

`verified_output_items` answers a narrower question. Do all the items
agree after checking these run-dependent values against independent
evidence? Both scripts must finish on every repeat. Each scripted call
must have a result, with consistent repeats. The comparison preserves
item order and metadata. Only Bash results linked to previously issued
calls qualify for the following checks.

- In the two session probes, the printed directory or file must belong
  to the session found in the restored home. The collector verifies the
  session identity and working directory from disk before cleanup. Pi
  must print the corresponding ID and all six fixed environment values.
  These eight lines may appear in a different order.
- In the two recovery probes, exactly one absolute path must identify a
  captured file with the expected complete bytes. The marker and the
  text on either side still have to match.
- FreeHand's final exit footer may differ by one displayed tenth of a
  second. Each duration must fit the interval between the recorder's
  reply and the next request, allowing half a tenth for rounding. The
  one-second sleep must report at least one second. This interval also
  includes transport and agent work, so it cannot establish equal speed.
  Exit codes, timeout messages and argument errors stay exact.

`output_diagnostics` reports the categories that differed in a verified
pair. A missing session record or digest fails the corresponding check.
These checks never change the exact counts, request bodies or trace
files. Neither count establishes that every tool behavior matches.

## Run with paired host inputs

Compare the POST path and complete parsed request body throughout each
script. Supply matching host inputs before either agent starts. This
covers tool results, summary requests, recovery and both continuations. Keep the normal run above for measuring
what an installed command produces with its own defaults.

On macOS arm64 install Homebrew Bash 5 in the standard prefix. The
candidate sandbox grants read access to the resolved executable and
the four library files listed in `candidate.py`. The Linux reference
image already contains Bash 5. Use the same reference pins, image,
fixture and provider setup as for stock runs.

From the repository root, use a separate private directory for the
examples and captures. Run the following in Bash.

```bash
set -e
umask 077
live=experiments/harness-fidelity/live
runs=$(mktemp -d)
revision=$(git rev-parse HEAD)
mise exec -- python3 -B "$live/build_controlled.py" "$runs/bins"
args=()
for i in 1 2 3 4; do
  pair=$(mise exec -- python3 -c 'import secrets; print(secrets.token_hex(16))')
  sides=(reference candidate)
  if (( i % 2 == 0 )); then sides=(candidate reference); fi
  for side in "${sides[@]}"; do
    mise exec -- python3 -B "$live/collect.py" "$side" "$runs/$side-$i" \
      --pair "$pair" --bin-dir "$runs/bins" --revision "$revision"
  done
  args+=(--reference "$runs/reference-$i" --candidate "$runs/candidate-$i")
done
mise exec -- python3 -B "$live/compare_runs.py" "${args[@]}" > "$runs/report.json"
```

For just the tool output cases, add `--tool-outputs` to the
`collect.py` and `compare_runs.py` commands. Keep the full set for
request coverage.

The collector derives new inputs from the pair label and case ID
before either process runs. The same absolute directory name refers
to separate filesystems, one inside container memory and one in the
native sandbox. Both must start empty. The reference receives only
its own fixture, the label and the runner modules. Neither agent
receives the other agent's output.

- The examples use the regular entry points with a host entropy source
  that supplies the first nine-byte draw for the session name. Other
  draws use the original source. Each session must have the expected
  identity and working directory on disk. The private store still
  creates files exclusively. A preferred recovery name that already
  exists falls back to normal allocation.
- FreeHand's test bootstrap supplies its session directory, naming
  inputs and output directory. The original allocator still determines
  the output basename. Both FreeHand implementations measure each
  command in completed whole seconds before the usual footer formatter
  runs. The clock can advance during a command. The timeout and
  cancellation mechanisms still use real time.
- Pi starts with an empty session log containing only a fixture header
  via `--session`. The collector requires a user message written by Pi.
  The output allocator gets a single filename entropy draw and a private
  temporary directory. Both shells execute through a Bash 5 link at the
  same path. The command, environment export order and output are left
  to Bash and the system utilities.

### What the request controls change

In `paired-host-inputs-v2`, the native examples pass host facts and
grants to `open_with_host`. The project and home come from the restored
tree. The trust choice comes from the run record. Pi receives the
reference package location for its documentation links. FreeHand sees
Linux 6.12.0, aarch64 and 2026-12-13 on both sides. Its status clock
reports zero elapsed session time. Its command timer is separate.

The candidate derives its cache partition normally. The fixture derives
the same 16 bytes independently from the first half of SHA-256 over
`responses-cache-v1`, a zero byte and the fixture session ID in UTF-8.
It supplies those bytes to FreeHand's agent UUID source. For Pi, a
test-only Node loader replaces the single SDK constructor binding
`sessionId: sessionManager.getSessionId()` with the hyphenated routing
ID and refuses an unexpected source layout. The session manager still
owns the log and shell identity. This changes a reference input and
does not test how the original SDK chooses that ID. No control reads
the other process's trace or modifies an emitted request.

Require `same_requests` for every case, `both_completed` and zero
unpaired requests. Verify the per-request totals with
`request_diagnostics.exact_requests`. The comparison rejects mixed
control versions, stock/controlled pairs, mismatched or reused labels,
redaction markers in v2 requests and missing budget digests. Historical
v1 captures can be compared with each other. Keep `same_output_items`
and the independent session and recovery checks separate. These runs
do not measure header equality, fractional timing, random ID generation
or the default file layouts.

## Compare descriptions from local source trees

The stock binaries include the pinned descriptions. The standard runs
above measure them directly. To cross-check the source extraction or
reproduce an earlier experiment, build separate local examples from the
same revision. Use the pinned source trees and the fixture account name.
The generator checks source digests before reading literal descriptions.
It never imports the reference agents or reads recorded requests.

```sh
mise exec -- python3 -B "$live/build_worded.py" \
  --freehand "$FREEHAND_CLONE" --pi "$PI_CLONE" --user node \
  --output "$runs/worded-bins"
python3 -B "$live/collect.py" candidate "$runs/worded1" \
  --bin-dir "$runs/worded-bins" --revision "$revision"
python3 -B "$live/collect.py" candidate "$runs/worded2" \
  --bin-dir "$runs/worded-bins" --revision "$revision"
python3 -B "$live/compare_runs.py" \
  --reference "$runs/ref1" --candidate "$runs/worded1" \
  --reference "$runs/ref2" --candidate "$runs/worded2" > "$runs/worded.json"
```

Choose a fresh private output directory. Cargo discovers the example
wrappers through temporary links in the style crates. The builder removes
the links after the build. Keep the generated source and binaries private
and use them only with the isolated recorder. The reference account and
description text can describe a different host or capability. Runtime
limits and permissions still come from the native tools. Report these
runs separately from stock, with the binary digests in each report.

## Native model settings

Candidate captures record `model_output_limit` separately from each
request's effective `max_output_tokens`. The synthetic catalog allows
up to 64,000 tokens. For a smaller context window the ceiling is the
larger of 16,384 and the window minus 16,384. The driver rejects windows
of 16,384 or less. A 32,000-token fixture can therefore request the full
16,384-token summary. FreeHand can leave a catalog-default reply
size to the Responses provider when input consumes the remaining space.
Compare the actual request fields.

## Read the evidence

- `styles` and `families` count each case once across all repeats.
  `critical_completed` counts critical scripts completed on both sides
  in every trial. The same script can finish with different file contents
  or different messages to the model. See the [paired results](results.md).
- `paired` requires a recorded exchange on each side in every trial.
  `both_completed` also requires the expected reply count and HTTP
  statuses, successful process exits and any requested continuation.
  The 1,000-call budget case counts reaching all scripted replies
  separately from its exit status. Inspect the final answer and stop.
- Each `same_*` count requires agreement in every paired trial. Compare
  request counts, initial declarations and order, reasoning effort,
  follow-up output items, answer, exit status and workspace content
  independently. The workspace comparison excludes Git internals,
  empty directories, metadata and home-directory state.
- `first_difference` names the first unequal request field. The full
  sequence uses parsed JSON with no rewrites of prompts, paths, time,
  session IDs, tool order or defaults. In the budget case the recorder
  audits the full input, hashes the request and retains its non-input fields and input
  count to bound storage. The digest cannot localize an input mismatch.
- `same_declarations` checks the first request. `same_declaration_sequence`
  requires equal request counts and identical ordered tool lists on
  every request in every paired trial. An omitted list differs from an
  empty list. Inspect `both_completed` separately for truncated scripts.
- `request_diagnostics` gives the first one-based request number where
  each body field, envelope field or declaration path differs.
  `exact_requests` counts identical request payloads in the aligned
  prefix of `paired_requests`. Check both unpaired tail counts too.
  This count includes the cache key, envelope and any budget digest.
  A single difference still fails `same_requests` for that trial. Tool array
  indices start at zero. Unpaired tails are counted separately.
  `request_variation` compares each repeat to the first run on that same
  side. A changing reference value still counts in the raw comparison.
- `tool_fields_changed` compares the initial declarations for `bash`,
  `read`, `edit` and `write` by name. A list names the unequal fields
  or reports a missing, extra or duplicate declaration. An empty list
  means the named declarations agree. The full comparison still checks
  order and every tool, including names outside this set.
- `facts` records individual observations, such as whether a rejected
  overlapping edit left the original bytes intact or an image was in
  the next request. For transcript recovery, check the user message
  separately from the refusal notice. The editing command contains
  both versions of the task even if restoration failed. Inspect both
  sides. These checks cover selected
  behavior and cannot establish that the full scenario matched.
- For the two shell environment probes, `session_path_under_home` checks
  the printed path against that run's disposable home. Pi also checks
  the session ID in the path and the six fixed environment settings.
  FreeHand checks the exit footer. These facts inspect text only.
  Paths, IDs, environment order and elapsed times still count in the
  exact tool output comparison.
- For the Bash timeout probes, check `partial_output`, `timeout_reported`
  and `tool_error_prefix` separately. A result can retain the exact
  pre-timeout text and still differ from the reference on the wire.
  For the long-output probes, `recovery_path_kind` distinguishes an
  absolute location from a workspace-relative one. For a relative
  path, `recovery_file_matches` checks that exact snapshot entry against
  the SHA-256 of the expected file, including the last newline. FreeHand
  saves a `$ <command>` line first. Pi saves only the command output.
  For absolute paths the recorder independently hashes regular,
  single-link files in known locations. It checks the native session's
  `.bash-output` directory, FreeHand's `sessions/*/log/outputs` directory
  or Pi's `pi-bash-*.log` files in the fixture's temporary directory.
  The comparator looks up the exact advertised path in that snapshot.
  It never opens a path supplied by a tool. An absent marker or missing
  snapshot leaves this fact unknown. The workspace comparison still
  counts every file in the workspace.
- For `fh.opening.user-and-project` and `pi.prompt.guidance`, the
  `*_in_expected_message` facts check the restored guidance text in
  the first user and first developer message respectively. For
  `fh.opening.untrusted`, also check `project_guidance_excluded`.
  It requires a nonempty first user message and checks that neither
  project fixture appears in the initial instructions or input messages.
  A matching `trust_input` records the requested setting only.
- For `fh.history.status-line`, inspect `status_in_tool_output`,
  `separate_status_after_result` and `developer_status_after_result`
  together. A separate user-role message passes the placement check
  and fails the developer-role check. The status marker alone does
  not verify cumulative accounting or how the next turn replays it.
- `repeat` compares each condition with itself. Compare these flags
  with differences across implementations. Timing covers the CLI
  processes, including a second launch when applicable. Container
  startup, fixture setup and provider initialization are excluded.
- The reference continuation runs `-c -p` in the original home and
  working directory. For the candidate the first process requests
  `--print-session-id`. The second uses `--resume ID` with the same
  sandbox and home. Missing or ambiguous IDs leave a missing exchange.
  Check the process boundary, the previous answer and the new prompt
  separately from guidance placement. Older reference captures infer
  the boundary from the final exchange.
- Long turns use repeated fixture text and scripted token usage to
  trigger compaction. Check `summary_expected_parts`, `follow_up_has_summary`,
  `follow_up_expected_parts` and `retained_call_result_pairs` together.
  These check the summary source, handoff and ordered call IDs. A file
  mutation test is required to verify execution counts. Usage is synthetic.
  Parallel calls in one response
  demonstrate ordering in the follow-up, without proving concurrency.
  A successful answer alone cannot establish that a tool succeeded.

In stock runs the Linux and macOS environments, shell utilities, clock, generated
paths, and host trust integration differ. The reference receives the
fixture trust choice. The stock candidate uses its existing workspace grants.
The scripts probe each case but leave some boundary values, repeated
failures and persisted state unverified. The report therefore leaves
`strict_score` unset. Use the [strict comparator](../comparator/README.md)
only with complete, independently reviewed evidence.
