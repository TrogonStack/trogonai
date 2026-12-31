# Local verification records, version 1

[Record contract](contracts.md) · [Parser](../../verification_records.py) · [Executable example](../../test_verification_records.py)

The parser checks record structure and links within one authorized project. It grants no execution, reuse or publication authority. Artifact readback, method-specific verdicts, trusted principals and policy checks belong to the [admission process](contracts.md#resolve-and-invalidate).

From the repository root, validate a UTF-8 file of up to 2 MiB.

```sh
mise exec -- python3 projects/verification-platform/verification_records.py --project example records.json
```

Success prints each record's SHA-256 in input order. Invalid records fail with a field path such as `$[2].limits.states`. The Python entry point `parse(data, project="example")` returns the canonical bytes of the array and a tuple of record identities.

## Encoding

The file is a nonempty JSON array. Every element has integer `schema` equal to `1`, a `project` matching the caller's authorized project slug, a `kind` from the table and a nonempty `scope`. All fields are required. Duplicate keys, extra fields, repeated records, conflicting claim revisions and reused attempt IDs fail validation.

References are 64 lowercase hexadecimal digits identifying the SHA-256 of a single record's canonical encoding. Use `digest(encode(record))` from [repository_project.py](../../repository_project.py). It sorts object keys, escapes non-ASCII characters and removes whitespace between tokens. All arrays preserve order. Reordering the outer array changes the order of returned identities while leaving each record digest intact. Every record reference must resolve to the expected kind in the same array. Forward references are valid.

Text is printable, trimmed and nonempty, up to 4096 UTF-8 bytes. Lists inside a record contain distinct values. Counts, revisions, budgets and timestamps are positive unsigned 64-bit integers. Digest fields use lowercase SHA-256 hex. File maps associate repository-relative paths with digests of actual bytes. Use portable names and reviewed diagnostics. Keep credentials, local paths and unrelated host data out of the input.

## Fields by kind

| Kind | Fields beyond the common fields |
| --- | --- |
| `claim` | `name`, `revision`, `predicate`, `domain`, `owner`, text lists `assumptions`, `exclusions` and nonempty `required_evidence` |
| `binding` | Claim references `consumer` and `provider`, text map `substitutions`, assumption map `premises`, text `correspondence` and text list `uncovered` |
| `input` | Claim reference `claim`, 40-character lowercase Git SHA `producer_revision`, file maps `sources` (nonempty), `generated` and `models`, text lists `features` and `unknown_inputs`, integer map `limits`, digests `toolchain`, `checker`, `configuration`, `environment` and `policy` |
| `attempt` | `request`, `id`, `issuer`, `tool`, input reference `input`, `budget_ms`, `started_unix_ms`, `status`, digest list `artifacts` and previous attempt reference or null `retry_of` |
| `observation` | Attempt reference `attempt`, `item`, `method`, `outcome`, `diagnostic` and digest `artifact` from that attempt |
| `receipt` | Input reference `manifest`, completed attempt reference `attempt`, observation maps `inventory` (nonempty) and `observed_controls`, text map `expected_controls`, `verifier` and `provenance` |

## Relationships

A binding takes its consumer's scope. Each provider assumption must map to an observation for that consumer or to `null` for an unresolved premise. Circular justifications fail. A change to the predicate or its revision changes the referenced claim digest.

Each request fixes its input digest. Attempt and receipt scopes match the input scope. A retry links a new attempt ID to an unsuccessful attempt for the same request. Execution status is one of `completed`, `failed`, `interrupted`, `unavailable`, `timed-out`, `malformed` or `skipped`. Unknown inputs preclude reuse even when the records parse.

Observations retain their individual method scopes in a mixed suite. Receipt maps use the observed item names and account for every observation of that attempt exactly once. Observed controls must have an expected entry. Missing controls and unexpected outcomes remain available for the verifier to diagnose. A structurally valid receipt can describe a failed control.
