# Harness fidelity recorder

Loopback-only OpenAI Responses fake for fidelity traces. FreeHand headless and
Pi both speak this protocol. This directory does not run those agents.

## Protocol

- Bind: `127.0.0.1` only.
- Paths: `POST /v1/responses` and `POST /responses`. An optional model entry enables
  `GET /v1/models` without consuming a reply.
- Auth: synthetic bearer credentials only. Headers are never written to the log.
- `stream: false` or omitted: one JSON Responses object.
- `stream: true`: SSE events ending in `response.completed`, `response.incomplete` or `response.failed`.
- The live driver can send several function calls in one response,
  attach assistant text before a call, supply token usage, return an empty
  reply, simulate a cutoff or force an HTTP error before streaming begins.
- No upstream model calls.

## Event contract

Each JSONL line is one object:

```json
{"case_id":"tool-follow-up","seq":0,"kind":"request","payload":{"path":"/v1/responses","body":{}}}
{"case_id":"tool-follow-up","seq":1,"kind":"response","payload":{"status":200,"stream":false,"body":{}}}
```

- `seq` is zero-based and increases by one per recorded object.
- `kind` is `request` or `response`.
- `payload` is JSON. Request payloads carry the path and the request body.
  Response payloads carry HTTP `status`, whether the reply was streamed, and
  the assembled body. Streamed replies also include the SSE `events` list.
- Standalone synthetic clients redact fields such as `api_key` in the trace.
  The [live collector](../live/README.md#verify-request-coverage) enables
  `audit=True` to check the complete JSON body before redaction. A blocked
  request receives HTTP 400 and produces no trace event. Retries stay
  blocked until reset. `audit_counts()` returns counts without matches.

A separate comparator can read the JSONL without this provider.

## Scripts

- `scripts/tool_follow_up.json`: tool call, then a terminal message.
- `scripts/provider_error.json`: one provider error.

## Restore a case

Pass the case's `run.json` to `prepare_fixture(destination, script_path=record)`.
Use an empty destination outside the source fixture for each trial. The
runner copies the home and workspace into `tree/`, checks the digest of the
copied bytes and maps the recorded working directory into that copy. It
refuses links, unexpected entries, missing directories and paths outside
the workspace. Discard the destination if restoration fails. Settings and
logs stay outside the restored tree.

`run_synthetic_case` performs the same restoration before opening the
loopback listener. The returned fixture metadata includes the declared
trust state. Only a real agent driver can apply trust and verify its effect
on guidance discovery. The synthetic client does not execute tools.

## Tests

```bash
python3 -B -m unittest discover
```

The suite uses a disposable fixture home. It does not read the process home
except to refuse it as a fixture root.

`run_synthetic_case` replays a committed script with a synthetic HTTP client
inside that fixture. It does not start FreeHand, Pi, or a TrogonAI binary.
