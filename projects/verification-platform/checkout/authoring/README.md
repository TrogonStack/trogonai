# Interview a domain owner and inspect a proposed Event Model

Run these commands from `projects/verification-platform/checkout`. Keep
interview files outside the checkout and restrict them to the participants.
Use synthetic examples. The local journal and snapshots contain the request,
policy questions, notes, answers and supporting reasons.

## Connect an MCP client

Build the [pinned Atlas inspector](../../docs/how-to/inspect-native-atlas.md)
and set `INSPECTOR` to the absolute path of the resulting `trogon-atlas-inspect`.
Set `SESSION` to a new directory under a private, operator-controlled parent.
Configure the client to start the following command using MCP over stdio.

```sh
mise exec -- python3 -B -m authoring.mcp --session "$SESSION" --inspector "$INSPECTOR"
```

Use a voice or text client that can call local MCP tools. For example,
ask it to describe checkout payment for one order, show what happens if
the provider never replies, and flag whether a delayed approval may be
accepted. The client provides transcription and language interpretation.

1. Have the client call `checkout_example` for the payment example, or
   propose its own structured profile after asking about the workflow.
   Keep assumptions and unresolved questions separate.
1. Call `propose` with the profile. Each session holds one proposal. Use a
   new directory for a changed proposal so previous evidence stays intact.
1. Use `questions` to ask the responsible person what the system must do.
   `inspect` lists the model and Given/When/Then cases. Use `flag` with the
   scenario ID, question and `domain` or `administrator` role for new risks.
1. Use `export` and open `index.html` under the returned directory within
   `SESSION`. The export contains the native Atlas manifest, decoded entities,
   scenarios and local review status. The visual is a local preview.
   The inspector checks native decoding and exact scenario associations.
   No model is applied to a server and no Atlas approval is issued.

Paths, the executable and trusted public keys are operator choices.
The model cannot select a file path, sign a decision or authorize release
through these tools. The server creates `interview.db` in a mode 0700
directory. Reuse the same directory to resume. After signing decisions,
start it with `--trust "$TRUST"` too.

## Work from a terminal

```sh
umask 077
mkdir -m 700 "$SESSION"
journal="$SESSION/interview.db"
mise exec -- python3 -B -m authoring.interview --journal "$journal" \
  start 'Describe a checkout payment workflow for an order.' --ask
mise exec -- python3 -B -m authoring.interview --journal "$journal" \
  flag pending-timeout 'May an operator issue another request?' --role administrator
mise exec -- python3 -B -m authoring.interview --journal "$journal" queue
mise exec -- python3 -B -m authoring.interview --journal "$journal" \
  export "$SESSION/preview" --inspector "$INSPECTOR"
```

Press Enter to preserve “we don't know”. Replies during the interview are
provisional notes. Only the example request can select the default profile.
For other descriptions, use an explicit `--profile` before `start` or supply
the proposed profile through MCP.

Use [checkout.json](checkout.json) as a schema example. States and commands
use PascalCase. List the initial state and human entry command first. Each
transition lists the prior state, command, emitted event and resulting state.
Missing combinations refuse without appending an event. Each question names
a stable slug, role, affected commands and exact question. The generator
finds a shortest valid history for each reachable state. It rejects ambiguous
replay, conflicting outcomes and unreachable states. This finite profile
assumes one stream key and at most one emitted event per command.
The checkout automation and Rust proofs apply only to their declared domain.
A new domain requires its own bindings.

## Record an independent policy review

The operator supplies a trusted directory with Ed25519 public keys
`domain.pem`, `administrator.pem` and `reviewer.pem`. Protect it independently
of the interview journal. The deployment must map the keys to accountable
people, protect the journal against replacement or rollback, and supply
a reliable clock. A different key establishes signer separation under this
mapping. One person controlling both keys would defeat that assumption.

Set `DECISION` to an open question ID and `UNTIL` to an exclusive Unix
expiry in seconds. Have the responsible owner inspect the queue, including
its profile digest, scenario scope and previous journal head. Generate
the exact bytes for the owner to sign with a detached Ed25519 signature.

```sh
mise exec -- python3 -B -m authoring.interview --journal "$journal" --trust "$TRUST" \
  answer "$DECISION" --answer "$ANSWER" --rationale "$WHY" --until "$UNTIL" \
  > "$SESSION/answer.json"
```

Repeat the same command with `--signature "$SESSION/answer.sig"` and without
redirection to append the signed answer. A separate reviewer must inspect
the new queue and sign the approval statement.

```sh
mise exec -- python3 -B -m authoring.interview --journal "$journal" --trust "$TRUST" \
  approve "$DECISION" > "$SESSION/approval.json"
```

Repeat with `--signature "$SESSION/approval.sig"` and without redirection.
The journal verifies signatures again when read. A competing update changes
the signing bytes. An expired answer needs a new decision. Rerun verification
after each change. The review records what the owner decided. It cannot
establish that a proposed transition implements that decision.

## Scope an explicit missing-proof exception

Only a missing proof can receive a scoped opt-out. The operator must supply
`--findings` before the subcommand on proposal, approval and later reads.
This JSON document must contain the queue's `profile` digest, an independently
validated current `receipt` SHA-256 and a complete `scenarios` map of IDs to
`missing-proof`, `violation`, `unknown`, `evidenced` or `verified`.
The operator owns the provenance and currency of these findings. This tool
checks their structure, scope and digest.

An administrator signs `opt-out SCENARIO --rationale REASON --until UNIX`
in place of an answer. The reviewer signs `approve opt-out-SCENARIO`.
The result remains `opted-out (unproved)`. A violation or changed receipt
blocks continued reliance. Open policy questions remain independent. No
exception supplies a proof, a permission to operate or a release decision.

## Reproduce the checks

```sh
VERIFY_NATIVE_ATLAS_INSPECTOR="$INSPECTOR" mise exec -- python3 -B -m unittest \
  authoring.test_authoring authoring.test_mcp
```

The native tests require the binary. The other tests exercise generation,
interview persistence, independent signatures, expiry and the stdio tools.
