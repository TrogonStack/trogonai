# Replay a Wasm run offline

Use this procedure to reproduce a completed run, investigate a rejection, or
find where a pending run stopped. You need the exact module bytes used by
`WasmWorker::start`, a retained origin, and permission to read its JetStream
KV state. Both NATS and Connect-RPC workers use that store.

## Build the commands

From `projects/durable-nats`, build the engine CLI and the standalone Wasm
debugger. The server build uses `protoc`.

```sh
mise exec protoc@36.2 -- cargo build --locked --bin durable-nats
cargo build --manifest-path runtimes/wasm-worker/Cargo.toml --bin wasm-replay
```

To exercise the procedure against disposable brokers, run the live fixtures.
They start the engine, execute guests over each transport, capture the runs,
then drop the server fixture before replay. Docker must be running.

```sh
cargo test --manifest-path runtimes/wasm-worker/Cargo.toml \
  --test live_wasm_test --test live_child_runs_test -- --ignored --test-threads=1
```

## Capture a run

Use a trusted Unix machine and a private directory on encrypted storage.
Direct KV access can read the whole origin. Grant it only to operators allowed
to see all of that data. Check the [CLI authentication limitation](../broker-permissions.md#authentication-limitation)
before connecting. The command writes the selected run to a new file
with mode `0600` and refuses an existing path. Substitute your server, origin
and run ID.

```sh
work=$(mktemp -d)
target/debug/durable-nats wasm-capture \
  --nats-url nats://127.0.0.1:4222 --origin default --run order-1042 \
  --output "$work/run.json"
```

Capture reads the authoritative origin head, loads its chunks if needed,
and verifies the origin key and revision again after serialization. If the
revision changed, capture again during a quieter interval. No workflow
request, timer processing, or outbox drain runs in this command. Normal
[inspection](../inspect-a-run.md) can trigger those operations.

The version 1 JSON file holds the origin, revision, root promise including
input, pin and result, direct children in numeric journal order, and distinct
references for version decisions and wait targets. Batches and wait metadata
remain on the original values. Treat the file as confidential. The module
hash identifies the code only. The file itself is unsigned, so accept only
captures from a trusted source. Both commands refuse
[protected payloads](../payload-protection.md) by default.

## Replay a protected capture

Use this path only on an authorized Unix host. Verify the original guest
against your trusted release record before replay. The guest sees decrypted
inputs. The SDK authenticates individual payloads against their origin,
promise ID and field. The snapshot, order, module pin and runtime metadata
remain unsigned.

Add `--include-protected` to the capture command above. Capture copies
ciphertext and needs no decryption keys. Disconnect from the broker.
Provision the key file separately in a private directory with mode `0600`
on the file. Use a regular file, as symlinks and group or public access
are refused. Never put key material in arguments or logs.

The JSON key file has four fields.

| Field | Value |
|---|---|
| `version` | Integer `1` |
| `origin` | The exact origin supplied to both commands |
| `current` | Alias of the only writable key |
| `keys` | Object indexed by SDK key alias. Each entry has `encryptionKey`, `fingerprintKey` and a boolean `readOnly`. Encode each distinct 32-byte key as unpadded base64url. Include historical aliases as read-only entries. |

Set `KEY_FILE` to the private file path. Use the origin you independently
expect, even if the capture names a different one.

```sh
runtimes/wasm-worker/target/debug/wasm-replay "$work/run.json" original.wasm \
  --protected-key-file "$KEY_FILE" --origin default --json
```

A match returns `{"protected":true,"original":{"outcome":{"type":"match"}}}`.
The debugger keeps decrypted records in memory and omits positions, guest
text and performance details. Protected mode disallows patches. For
`protected_key_unavailable`, check the file permissions, schema and origin.
For `protected_capture_refused`, check the origin, historical keys and
capture provenance. Never remove protection headers to force a replay.

This path supports SDK-sealed parameters and resolved or rejected values,
with empty values for pending records. It refuses mixed cleartext,
unsealed lifecycle settlements and clear batch, wait or call headers.
It verifies keyed argument fingerprints before comparing calls. Only the
offline root may add `workflow:module`, `workflow:wasm-runtime` and
`workflow:wasm-journal` to SDK-approved tags. This does not enable protected
origin admission for live Wasm workers. The patch and runtime comparisons
below apply only to clear captures.

## Disconnect and compare

Disconnect from the broker. Copy the original module to `original.wasm`.
If the worker received WAT text, preserve that exact text including whitespace.
Run the debugger with the capture and original, then add a candidate module.

```sh
replay=runtimes/wasm-worker/target/debug/wasm-replay
"$replay" "$work/run.json" original.wasm
"$replay" "$work/run.json" original.wasm --patch candidate.wasm --json
```

The debugger verifies the SHA-256 pin and runs the original before trying
the patch. It uses the SDK replay context over an immutable local journal.
It has no broker, HTTP provider, WASI imports, or live worker registry.
`local_reads` counts lookups in the file, including the lookup that finds
the end of the journal. A write or subscription reaching the local adapter
is refused and fails the replay.

For a component patch, generate bindings for the `replay-patch` world in
[`worker.wit`](../../runtimes/wasm-worker/wit/worker.wit) and call
`durable:nats/diagnostics@1.0.0`'s `debug(text)`. Live execution and original
replay omit that interface.

For a core module, import `durable.debug` in the patch only. For example,
with exported linear memory and the bytes `ready` at offset 32, place the
import before the memory definition and the call inside `run`.

```wat
(import "durable" "debug" (func $debug (param i32 i32)))
;; Inside run
(call $debug (i32.const 32) (i32.const 5))
```

The patch can append up to 4096 UTF-8 bytes to its report. The core adapter ignores invalid addresses
or invalid UTF-8. Debug calls use guest fuel and claim no journal
positions. Treat the output as sensitive because a patch can print clear
workflow data. Use a trusted patch, keep output local, and avoid shared logs.

## Compare runtimes

For an engine upgrade, run the same capture and original guest through each
debugger build without a patch. Save the two JSON reports privately. Compare
the outcome, wait position, engine failure and fuel use before testing a
guest change.

- `recorded_runtime` describes the worker that created the root. It includes
  Wasmtime, the host interface, fuel per attempt, bytes per linear memory,
  batch entries and the request byte limit for HTTP bodies and child arguments.
  A replacement may have used different settings.
- `original.runtime` and `patch.runtime` describe the local engine, guest
  interface and limits used for replay. Both attempts use the declared
  limits. HTTP responses come from the journal, so replay needs no live
  response policy.
- `engine_changed` compares the declared Wasmtime version with the local
  build. A version change alone leaves the exit code unchanged. If a legacy
  capture has no runtime tag, this field and `recorded_runtime` are null.
  Replay uses local defaults and cannot verify the original budget.
- `fuel_used` is available when the guest returns successfully.
  `engine_failure` identifies fuel exhaustion, a memory limit, failed
  instantiation or a trap without printing the underlying rejection.

A match covers the supplied history only. Check the [release criteria](../release-gate.md#verify-opt-in-wasm-support)
before rolling out an engine change.

## Read the result

| JSON outcome | Interpretation |
|---|---|
| `match` | The guest consumed the journal and reproduced the stored result. |
| `reproduced_failure` | The guest reproduced the stored rejection. |
| `frontier` | The run is pending at the named child or wait target. |
| `diverged` | Compare `expected` and `observed` at the first differing position. Argument changes show digests. A suffix such as `#journal/1` names a zero-based batch entry. |
| `new_effect` | The patch asked for an unrecorded operation. Replay stopped before dispatch. |
| `result_mismatch` | The guest returned a different result. |
| `insufficient_history` | Required history is missing. This includes older unmarked waits, missing call metadata and clock reads lost when a guest trapped before flushing. |
| `digest_mismatch` | Retrieve the original bytes named by the recorded digest. |
| `corrupt` | Records are inconsistent. Obtain a fresh capture. |
| `limits_exceeded` | The declared budget exceeds local defaults of one billion fuel units, 64 MiB per memory, 256 entries per batch or 256 KiB per request. Replay refuses the run before executing either guest. |
| `debugger_error` | The module could not run or failed without reproducing the recorded error. Check the imports, limits and engine failure. |

`unused_values` counts remaining clock and random entries. A missing patch
report means no patch was requested or the original could not be reproduced.
Exit code 0 means the original reproduced and any requested patch reached
the same outcome. Code 1 indicates a difference or execution failure. Code 2
indicates invalid arguments, an unreadable file, or a refused capture.
With `--json`, input errors have an `error` field.

Delete the capture and any saved reports when the investigation ends or
the source run's retention period expires, whichever comes first. The
engine cannot remove exported copies when it deletes the original.

```sh
rm "$work/run.json"
rmdir "$work"
```
