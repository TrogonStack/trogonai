# Supported session and settings formats

Reference for the files trogonai reads and writes for sessions and settings: what
identifies each format, which versions are supported, what happens to a file an
older or newer trogonai wrote, and which fields a resume depends on.

Everything here is stated from the Rust implementation in
`trogonai-harness-session` and
`trogonai-harness-config`, both in the [trogonai](https://github.com/TrogonStack/trogonai) monorepo at the revision pinned in `rsworkspace/Cargo.toml`. Where a format carries no version
number, that is said rather than a number invented for it.

## Session storage

A session lives in one directory under the profile's sessions directory, named
after the session identifier (`trogonai-harness-session/src/layout.rs`). The supported layouts
are listed below. Only the conversation format is written.

| Generation | Identified by | Written today | Read today |
| --- | --- | --- | --- |
| Legacy snapshot | `session.json` with `schema_version` 1 or 2 and a `history` array | No | Import only |
| Event log v3 | `events.jsonl` of frames with `schema_version` 1 and `log_generation`, plus `authority.json` | No | Import only |
| Conversation | `session.json` with metadata schema 4, 5, 6 or 7, plus `events.jsonl` of conversation records | Yes | Yes |

Both older generations are converted to the conversation format on the way in.
The conversion is described under [Migration](#migration).

### Legacy snapshot

The whole session is one JSON object in `session.json`
(`layout::SESSION_JSON_FILE`).

Written by `trogonai-harness-session/src/session_json.rs`, read by
`trogonai-harness-session/src/stored_session.rs`.

**Versions.** `schema_version` 1 and 2, as `stored_session::SchemaVersion::{V1,
V2}`, reported as the storage format strings `legacy_snapshot_v1` and
`legacy_snapshot_v2`. Any other number is
`SessionFormatError::UnsupportedSchema { version }`. The writer in
`session_json.rs` emits `SESSION_SCHEMA_VERSION = 1`; it exists so a session
read out of the v1 shape can be written back in it, not because trogonai still keeps
sessions this way.

**Key order.** `session_json.rs` states that "the field order here is the file
format, not a formatting preference". The order written is `schema_version`,
`id`, `created_at_ms`, `updated_at_ms`, `workspace_root`,
`conversation_language`, then `total_input_tokens` and `total_output_tokens`
when either is non-zero, then `total_web_search_requests` when non-zero, then
`history_len` and `history`. A session with no workspace root writes an empty
string rather than omitting the key.

**Load-bearing for resume.** `id`, `created_at_ms`, `updated_at_ms`,
`conversation_language`, `history`, and `history_len`. `parse_stored_session`
refuses a file whose `history_len` does not equal `history.len()`, so the count
is part of the record and not a hint. `workspace_root` is load-bearing for
*where* the session resumes: an absent or unparsable root leaves
`StoredSession::workspace_root` as `None`, and the migration then continues the
session in the workspace it was opened from
(`migration::migrated_workspace_root`). Work identifiers are deliberately not
written, and image paths are stored as session-relative locators rather than
absolute paths.

**History kinds.** `compacted_summary`, `assistant`, `background_command` (read
as a legacy spelling), and `interrupted`. An unknown kind is refused.

**Unknown keys.** Ignored. `parse_stored_session` looks up only the keys it
knows, so a top-level key trogonai does not understand does not stop the load. A
rewrite through `session_json.rs` does not carry that key forward: the writer
emits the field list above and nothing else.

**A newer file.** A `schema_version` above 2 is refused outright with
`UnsupportedSchema`, not read on a best-effort basis.
`stored_session::parse_workspace_root` is the one reader that deliberately skips
the version check, because the listing needs to know which project a session
belongs to even when it cannot load it.

### Event log v3

An append-only log of JSONL frames in `events.jsonl`, with the committed prefix
named by a watermark file beside it.

Written and read by `trogonai-harness-session/src/event_log.rs`, with the files beside the log
in `trogonai-harness-session/src/log_markers.rs` and `trogonai-harness-session/src/projection.rs`, and
replay in `trogonai-harness-session/src/replay.rs`.

**Files.** All names are constants in `log_markers.rs`.

| File | Holds |
| --- | --- |
| `events.jsonl` | The frames |
| `commit.<log_generation>.json` | The watermark: how far the log is committed |
| `session.json` | The manifest, a derived projection |
| `checkpoint.json` | Whole state as of a position in the log |
| `authority.json` | Which run owns the directory |
| `authority.pending.json` | An authority change in flight |
| `commit.pending.json` | A publication in flight |
| `session.lock`, `commit.lock` | Locks |
| `events.compact.<log_generation>.tmp` | A compaction under way |

**Versions.** Frames carry `schema_version` 1 (`event_log.rs`). The manifest
carries `schema_version` 3 and `storage_format` `event_log_v1`
(`projection.rs`). The checkpoint, the watermark, and the authority marker each
carry `schema_version` 1. These are four separate numbers on four separate
records; there is no single version for the generation as a whole. The
generation is identified by the combination of frames that decode under frame
schema 1 and a manifest whose `storage_format` is `event_log_v1`.

**Frame shape.** `encode_frame` writes the keys in a fixed order:
`schema_version`, `log_generation`, `seq`, `event_id`, `timestamp_ms`, `kind`,
`payload`, followed by a newline. `log_generation` and `event_id` are
lowercase-hex identifiers. `seq` is gapless within one `log_generation`; a gap
is `EventLogError::NonContiguousSequence` and a change of generation mid-log is
`EventLogError::GenerationChanged`. A frame may not exceed
`EVENT_FRAME_MAX_BYTES` (8 MiB).

**Event kinds.** `session_started`, `preferences_changed`, `workspace_rebound`,
`history_turn_committed`, `usage_checkpointed`, `reply_usage`, `task_contract`,
`recovery_checkpoint_set`, `recovery_checkpoint_cleared`, `state_replacement_started`,
`state_replacement_chunk`, `state_replacement_committed`. A replacement carries
a reason drawn from `compaction`, `migration`, `recovery`, `log_compaction`.

**Unknown keys and unknown kinds are refused, not skipped.** `decode_frame`
checks the root object against an exact key list, so an extra top-level key is
`EventLogError::InvalidFrame`. `Kind::parse` returns `None` for a label it does
not know, which is also `InvalidFrame`. A `schema_version` outside 1 to 6 is
`EventLogError::UnsupportedSchema`. The one payload with optional keys is
`session_started`, which requires `id`, `created_at_ms`,
`origin_workspace_root`, `workspace_root`, `conversation_language`, and
`preferences`, and permits `usage` and `subagent_child`. This is deliberate:
this format refuses rather than repairs, so a frame written by something trogonai does
not recognise stops the read instead of being silently dropped from history.

**A session's provider.** A session started by ACP, by `ask` or in the terminal
UI records the provider it starts on, and an ACP provider switch records the
new one. A terminal UI session also records the model it starts on, where it
used to record the built-in default model whatever it ran on. A subagent's
session, a session carried over from an older format, and one whose host
supplies the model stream itself record no provider. The record is a
`provider` key: on a `preferences_changed` frame, inside every `preferences`
object, and in conversation metadata, where `provider_recorded: true` marks the
`provider` key as a choice. Metadata written before this always names the
gateway, whatever the session ran on. A built-in route is written as its name;
a configured provider as `{"name", "binding"}`.

A `preferences_changed` frame that names a provider is written at
`schema_version` 5. A reader older than this refuses unknown payload keys as a
corrupt log, so the schema makes it refuse cleanly instead, and only sessions
that changed provider carry one. A `preferences` object has long been allowed
a `provider` key, so a session that only started on a provider keeps its
schema and stays readable by older readers, which ignore the key.

A session kept by a Wasm session store records a provider switch too, and is
restored by the same rule when it is loaded or claimed.

**A turn's agent definition.** A finished or stopped turn names the digest of
the agent definition it ran under: a `definition` key holding the lowercase hex
SHA-256 that telemetry reports as `gen_ai.agent.version`. It is written only
when the turn ran under a definition the host served, and is absent when a hook
replaced the instructions that definition supplied. The key sits on the stored
turn (`durable_turn.rs`) and on the conversation `turn_completed` and
`interrupted` records, so it survives a resume that converts the log. A
`history_turn_committed` frame whose turn names one is written at
`schema_version` 6, and the session's metadata at schema 10, which also carries
the tool-memory requirement; a reader older than this refuses either cleanly
instead of calling the turn corrupt. A turn left open by a crash is closed
without a digest, because the record that would have named it was never written.

A terminal UI session also writes down a model, effort or fast-mode choice
made with `/model` or `/effort`, at the next turn that runs under it, so the
record is what its turns ran under.

A session loaded over ACP, resumed with `ask --resume`, or resumed in the
terminal UI goes back to the recorded provider. The terminal UI also restores
the recorded model, on the provider it was recorded beside and unless a model
was named for the run; it leaves the route alone while a turn is running or
prompts are queued. It stays on the provider
the process started with when a provider was named for the run
(`TROGONAI_AGENT_PROVIDER` or a command-line choice), when the recorded
provider is no longer declared with the same binding, or when no credential
for it is found. A session with no recorded provider runs on whatever provider
the process starts with, as before. Changing the saved provider in settings
therefore affects new sessions, not ones already started.

**Torn trailing frame.** A log whose last line has no newline is a frame that
was being written when the process stopped. Recovery is by the watermark, not by
guessing at the bytes: `commit.<log_generation>.json` names `through_seq`,
`through_event_id`, and `through_event_log_bytes`, and
`replay::replay_committed_prefix` reads only up to that byte count and ignores
everything after it. Committed turns therefore survive a torn write, and the
partial frame is discarded. `replay::replay_exact_position` is the strict
variant that requires the log to end exactly at the position, and is used where
a disagreement must be an error rather than a recovery. Inside a state
replacement, a truncated frame surfaces as `Reduction { truncate_from: Some(..)
}` rather than an error, naming the byte offset the replacement run began at.

**Load-bearing for resume.** The `session_started` frame at `seq` 1, every
`history_turn_committed` frame, and the watermark. The manifest is a derived
projection and may lag a commit or be absent; `migration::load_schema_v3_read_only`
reads the watermark rather than the manifest for exactly that reason. The
checkpoint is an optimisation: `checkpoint.json` holds the whole state at a
position, and `projection.rs` refuses it if it is stale, if its SHA-256 does not
match, or if its boundary is not a frame boundary
(`ProjectionError::{StaleCheckpoint, CheckpointHashMismatch,
InvalidCheckpointBoundary}`), in which case replay falls back to the log.

**Stat fingerprint.** The manifest carries `event_log_stat_fingerprint`, a
SHA-256 over a domain tag plus the event file's kind, device, inode, mode, link
count, size, and timestamps. `projection::event_file_stat_fingerprint` refuses
to compute one unless the file is a regular file with exactly one link and the
expected size, so a manifest cannot be validated against a log that was replaced
underneath it.

### Conversation format (the one written today)

A metadata record in `session.json` beside a log of conversation frames in
`events.jsonl`, with sidecars for permissions, usage, and an interrupted turn.

Written and read by `trogonai-harness-session/src/conversation_storage.rs`,
`conversation_writer.rs`, `conversation_event.rs`, `conversation_frame.rs`,
`conversation_replay.rs`, `conversation_recovery.rs`,
`canonical_checkpoint.rs`, and `session_metadata.rs`.

**Files.**

| File | Holds |
| --- | --- |
| `session.json` | Metadata, schema 4, 5, 6 or 7 according to its reader requirement |
| `events.jsonl` | Ordinary conversation frames, schema 2; accounting frames, schema 3; canonical checkpoint records, schema 4 |
| `permissions.json` | What the person agreed to for the session |
| `recovery.json` | The interrupted turn or an explicit clear, bound to a conversation sequence and publication identity where present |
| `component-publication-instance.json` | Durable nonzero publication-instance counter |
| `usage-v2.json` | Token and request accounting |
| `display.json` | Title and other listing metadata |
| `events.v4.tmp` | The rewritten log during an import or an archive rewrite |
| `events.v3.backup` | An interrupted import from an older writer; current imports use the protocol files under [Migration](#migration) |

**Versions.** Metadata schemas 4, 5 and 6 remain readable. Schema 5 protects
extended execution values, schema 6 protects compatibility totals, and schema 7
(`CANONICAL_CHECKPOINT_METADATA_SCHEMA_VERSION`) protects canonical checkpoint
records. Creation from durable state and complete archive replacement use the
schema-7 requirement, including an archive with no history or pending recovery.
An existing requirement is retained on later metadata rewrites.

Ordinary conversation frames use schema 2 (`CONVERSATION_SCHEMA_VERSION`), and
frames carrying compatibility totals use schema 3
(`ACCOUNTING_CONVERSATION_SCHEMA_VERSION`). Canonical checkpoint chunks and
descriptors use schema 4. Readers accept record schemas 1, 2, 3 and 4; the
metadata decoder accepts metadata schemas 4, 5, 6 and 7. Metadata and record
versions are separate reader requirements.

**Conversation frame schema 1.** Schema 1 remains a read-only compatibility
floor. Ordinary frames are written at schema 2 and accounting frames at schema 3.

The only behavior schema 1 changes: an assistant frame with empty text, or one
carrying a `provider_replay` (a real object, not an explicit `null`, which
reads the same as absent), is `InvalidFrame`
(`validate_assistant`/`parse_assistant`). Schema 2 assistant frames allow both.

**Metadata keys.** `schema_version`, `id`, `origin_workspace_root`,
`workspace_root`, `created_at_ms`, `updated_at_ms`, `conversation_language`,
`provider`, `model`, `effort`, `fast_mode`, then `title`, `title_origin`, and
`subagent_child` when present.

`title_origin` distinguishes a history-derived title (`derived`), a generated
title (`generated`), and an explicit user choice (`user`). It is optional for
legacy metadata and requires a present title. A nonblank legacy title without
an origin is preserved rather than treated as an automatic placeholder.
Explicit user titles remain protected even when their text is `Untitled session`.
Older Rust readers accept the additional field, but their metadata rewrites can
discard it; the title then receives the same conservative legacy treatment.

A generated title is asked of the provider the session runs on, with that
provider's own credential, from the opening of the first prompt. In `ask` and
the terminal UI, the hosted gateway, Codex and Grok each use their own fast
title model and a configured provider is asked with the session's model; over
ACP every session is titled with its own model. The `session_titles` setting
set to `false` asks for none.

**Unknown keys in the metadata.** `parse_session_metadata` reads by key lookup,
so an unknown top-level key does not stop the parse. `validate_session_metadata`
then refuses metadata schemas outside 4, 5, 6 and 7 with
`SessionMetadataError::UnsupportedSchema`, refuses a non-absolute workspace root,
refuses `updated_at_ms` earlier than `created_at_ms`, and refuses a title longer
than `MAX_SESSION_TITLE_BYTES` (240). A rewrite re-emits the key list above; an
unknown key is not carried forward.

**Manifest admission.** Storage-format selection distinguishes an absent manifest
from an unreadable, malformed or unsupported one. It validates the schema
selector before considering older authority files. Invalid UTF-8, duplicate
keys, an ambiguous selector and read failures are errors, not permission to
resume through a surviving v3 authority. A supported older manifest may continue
to its legacy parser; a future reader requirement is refused. Current
conversation metadata remains limited to 65,536 bytes (64 KiB). The larger
legacy source-length policy under [Migration](#migration) does not enlarge that
metadata limit.

**Compatibility totals.** Metadata schema 6
(`COMPATIBILITY_TOTALS_METADATA_SCHEMA_VERSION`) protects compatibility counters
from older recovery readers. It is published before any totals-bearing frame
and is retained on later metadata rewrites. Metadata schemas 4 and 5 remain
readable, and an existing schema-7 requirement is preserved. A failed metadata
upgrade publishes no new conversation frame.

A schema 3 frame may carry
`compatibility_usage_totals: {"input_tokens": N, "output_tokens": N}` alongside
`event`. Both counts are required unsigned integers; null and unknown keys in
this value are refused. The value is valid only on `turn_completed`,
`interrupted`, `context_checkpoint`, or `component_publication` frames. Frame
schema 3 makes these frames unsupported by older decoders. Metadata schema 6,
published first, prevents older recovery readers from treating such a frame as a
damaged tail and silently discarding it.
Existing schema 1 and 2 records remain readable. Counts already lost by an old
writer cannot be recovered from history text.

A receipt-free history commit replaces these cumulative counters. The snapshot
shares its terminal frame, so a torn frame cannot publish the history without
its totals. A unique later `reply_usage` receipt adds its reported input/output
counts with the existing saturating arithmetic. Once any receipt exists, later
history-commit totals do not override the accumulated counters. Identical
receipts do nothing; conflicting payloads remain errors. A producer switching
from aggregate counters to receipts must submit only later replies, because an
aggregate has no reply identities with which to deduplicate overlapping work.

An archive rewrite retains the exact provider receipts and, when those receipts
alone cannot reproduce the accepted counters, appends a schema 3
`component_publication` frame containing the cumulative snapshot. That snapshot
includes all preceding receipts. Subsequent unique receipts add to it; repeated
receipts remain suppressed. Snapshots below a retained receipt total are refused
before publication. No baseline is reconstructed by subtracting saturated
counters, and no maximum is used to reconcile conflicting values.

Compatibility counters are separate from `ReplyUsage`: they create no receipt
ID, cache/reasoning count, or provider billing evidence. Provider null remains
unknown and provider zero remains a reported zero, independently of the session
counters. A real producer persists its actual reply receipt before publishing
the history turn.

**Frame shape.** `{"schema_version":2,"seq":N,"timestamp_ms":N,"event":{...}}`
followed by a newline. `decode_conversation_frame` requires the trailing
newline, requires `seq` to be non-zero, requires `timestamp_ms` to be
non-negative, and caps the line at `EVENT_FRAME_MAX_BYTES`.

**Event kinds.** The `event` object must hold exactly one key
(`parse_event_kind` refuses any other count) drawn from `user`, `assistant`,
`steering`, `tool_call`, `tool_result`, `turn_completed`, `interrupted`,
`context_checkpoint`, `reply_usage`, `task_contract`, `context_state`, and
`component_publication`. Anything else is `ConversationFrameError::InvalidFrame`.

**Task contract.** A `task_contract` event is a full snapshot of the contract a
session is held to, in both the event log and the conversation format:

```json
{"contract": {"id": "fix", "goal": "…", "checks": [{"id": "tests", "run": ["cargo", "test"], "timeout_secs": 600}],
              "protect": ["tests/**"], "max_attempts": 3},
 "baseline": [{"path": "tests/parser.rs", "sha256": "<64 lowercase hex>"}],
 "claims_used": 1}
```

`contract` is the document `TaskContract::from_json` reads, with every key
written. `baseline` is in path order; any other order is refused. Exactly these
three keys are allowed. Like `reply_usage`, the event appears only between
turns and needs schema 2 or later in either format.

A later snapshot of the same contract id may only raise `claims_used`. One that
changes the contract's terms, changes its baseline, or lowers `claims_used` is
refused, and a log holding one does not replay. A snapshot with a different id
replaces the contract the session was held to. Every state replacement
(compaction, archive rewrite, journal replacement) must keep the contract with
the same terms, the same baseline and at least as many claims, and an archive
rewrite re-emits the snapshot. The durable state record carries it as an
optional trailing `task_contract` key after `reply_usage`, omitted when the
session has no contract.

**Unknown keys.** Ordinary frame envelopes ignore unknown top-level keys. The
recognized `compatibility_usage_totals` key is validated strictly when present.
An unknown key inside `event` is refused: the object must hold exactly one key
and that key must name a known event.

Canonical schema-4 envelopes, records and predecessor witnesses refuse unknown
fields. Canonical records and their reconstructed checkpoint JSON also refuse
duplicate keys, including escaped spellings of the same key. A duplicated
top-level `schema_version` is refused even on an ordinary frame. Wire JSON is
limited to 127 nested arrays or objects, counting the root; strings and numeric
values do not add containers. Excessive nesting is an invalid frame, including
when it appears in a trailing partial write.

**Canonical checkpoint records.** Complete archive replacement places a
contiguous recovery group after the retained receipts, history and any
accounting snapshot, outside an open turn. A group consists of checkpoint
chunks followed by a descriptor, or just an absence descriptor. Chunks do not
add conversation history and do not independently establish a recovery boundary.

Each record has `schema_version: 4`, the ordinary `seq` and `timestamp_ms`
header, `event: {"component_publication": {}}`, and a `canonical_checkpoint`
object whose `kind` is `chunk` or `descriptor`.

| Record | Required fields inside `canonical_checkpoint` |
| --- | --- |
| `chunk` | `instance`, zero-based `index`, `total_bytes`, `checksum`, base64 `data` |
| `descriptor` | `instance`, `first_seq`, `chunks`, `total_bytes`, `checksum`, `presence`; optional `predecessor` |

`instance` is a nonzero unsigned 64-bit publication identity shared by the group.
`checksum` is SHA-256, serialized as a JSON array of 32 byte values: a chunk
hashes its decoded bytes, and a descriptor hashes the concatenated checkpoint
bytes. The descriptor sequence must be `first_seq + chunks`. Every chunk must
have the expected index, sequence, instance, total and decoded length. The
assembled bytes must match the descriptor checksum and decode as a typed recovery
checkpoint. Only one canonical group is accepted in an archive.

A `present` descriptor requires nonempty checkpoint bytes. An `absent` descriptor
has zero chunks and bytes, the SHA-256 of empty bytes, and `first_seq` equal to
its own sequence. Absence is an explicit publication, including for an empty
history; it is not a missing or failed checkpoint encoding. A descriptor may
also carry the existing top-level `component_publication` controls and images,
with the same instance. Chunks cannot carry that field. Canonical records
cannot carry `compatibility_usage_totals`; accounting uses its own preceding
record.

**Checkpoint limits.** The checkpoint JSON, after managed output spilling, is
limited to 67,108,864 bytes (64 MiB). Each decoded chunk holds at most 1,048,576
bytes (1 MiB), so at most 64 chunks are needed. A full chunk encodes to 1,398,104
base64 bytes. Every physical JSONL record, including its envelope and newline,
still fits the independent 8,388,608-byte (8 MiB) frame ceiling. Encoded and
decoded lengths, chunk arithmetic and cumulative length are checked before
accepting a group. These are format limits, not a peak-memory guarantee.

For complete archive replacement, an oversized projected checkpoint returns
`SessionMetadataError::TooLarge` before the archive rename for both continuable
and `HistoryOnly` recovery. It is never replaced by an absence descriptor to make
the archive fit. A reader-requirement upgrade can already have been published
before this refusal. Ordinary sidecar checkpoint writes retain their separate
policy: an oversized continuable checkpoint keeps the previous durable sidecar,
while `HistoryOnly` returns `TooLarge`.

**Publication identity and recovery selection.** Before replacement publishes
schema-4 records into `events.jsonl`, it durably raises the metadata requirement
to 7. Readers that only understand metadata 4, 5 and 6 cannot decode that
requirement. Lowering the metadata version does not make the records compatible.
The archive rename publishes the descriptor and checkpoint together; it does
not make every metadata, permission and other sidecar update atomic with them.

`component-publication-instance.json` contains a JSON nonzero unsigned 64-bit
integer. A replacement reserves the next checked instance durably before the
archive rename, and a reservation consumed by a failed publication is not
reused. A counter ahead of the published archive is legal. The next reservation
refuses a missing counter beside numeric publication evidence, a stale or
malformed counter, overflow, or contradictory control identity instead of
resetting or repairing the counter. Aggregate reads and session-writer
admission require a counter at least as large as the validated numeric
publication evidence. A legacy archive without numeric evidence may start with
no counter. Chunks share one reservation rather than reserving separately.

Generation-bound controls use `component_generation: "instance-N"`.
`recovery.json` also carries `conversation_seq` and a typed `checkpoint`, with
`null` meaning an explicit clear. A valid recovery sidecar for the current
instance and exact retained conversation sequence takes precedence over the
canonical checkpoint, including a null clear. A current-instance sidecar bound
ahead of the retained sequence, or a control identity newer than the archive,
is refused. A current sidecar bound below the retained sequence is stale and
supplies no pending checkpoint.

If the sidecar is missing or belongs to a displaced older publication, the
descriptor supplies its exact present or absent value only at the descriptor's
sequence and byte boundary. Any later retained durable record expires that
fallback, including a reply-usage receipt. A newly written current-sequence
sidecar can still supply recovery. Failed best-effort sidecar cleanup therefore
does not resurrect the descriptor's older pending work after progress.

A descriptor can retain a `predecessor` witness for accepted legacy hash-based
controls. It names the old generation and exact content digests for any of the
manifest, permission and recovery controls that need preservation. Legacy
`component_generation` hashes use lowercase SHA-256 hex strings; the witness
generation and content digests use 32-byte JSON arrays. An omitted or null
witness is absent; a present witness must contain at least one control digest.
A hash-based control matches only its witnessed generation and exact original
bytes. An unrelated hash or conflicting control is refused rather than treated
as an older numeric instance. Checkpoint selection does not grant permission to
replay effects; current authorization still applies.

**Incomplete canonical groups.** Aggregate and writable reads refuse an
incomplete or contradictory group. A recognizable canonical tail, including
escaped field names, cannot be discarded as an ordinary damaged append; a
duplicate schema discriminator cannot hide it. A complete canonical group
followed by an ordinary torn append remains eligible for the existing prefix
recovery rules. Recovery-copy can salvage a safe prefix before an incomplete
group when such a boundary exists, and the recovered copy has pending recovery
cleared. Arbitrary deletion of a whole group or replacement by a coherent older
prefix is not detected by these local group checks.

**Torn trailing frame.** `conversation_recovery::scan_conversation_recovery`
walks frames from the start and records a boundary, advancing it only when a
turn is closed, or at a context checkpoint whose coverage has no pending tool
calls. The scan stops at a truncated frame, an oversized frame, a frame that
will not decode, a transition the state view refuses, or a checkpoint that still
has calls in flight. The recorded boundary is the last point the log is known to
be a complete conversation. `find_conversation_recovery_boundary` returns it,
and `copy_conversation_recovery_prefix` writes that prefix into a new log,
appending a synthetic `interrupted` frame when the boundary left a turn open. A
scan whose boundary is zero bytes and which did not reach the end of the file is
`ConversationRecoveryError::BoundaryInvalid`; there is nothing to resume.

The difference from v3 is worth stating plainly: v3 recovers to a *byte offset a
writer committed to*, and the conversation format recovers to a *turn boundary a
reader can prove*. There is no watermark file in the conversation format.

**Load-bearing for resume.** In `session.json`: `schema_version`, `id` (which
must equal the session being opened, or the load is
`ConversationStorageError::InvalidMetadata`), `workspace_root`,
`origin_workspace_root`, `created_at_ms`, `updated_at_ms`,
`conversation_language`, `model`, `effort`, and `fast_mode`. In `events.jsonl`:
every frame up to the replay boundary. In `recovery.json`: the
`conversation_seq` the checkpoint is bound to. Without a canonical group, a
`recovery.json` bound below the log's current sequence is treated as stale, and
one bound above it is `InvalidMetadata`. With a canonical group, the publication
identity and boundary rules above also apply.

## Migration

### Legacy snapshot to conversation format

`stored_session::parse_stored_session` reads a schema-1 or schema-2 snapshot,
and `migration::legacy_to_durable_state` turns it into durable state. The writable
path in `writable/migrate.rs` retains the exact parsed source bytes, opened file
and observed file identity across migration settings and image callbacks. The
importer rechecks that admitted source before publishing its reader fence and
before capturing the original metadata. A changed source, replaced identity or
unavailable native identity is refused rather than publishing one snapshot while
retaining a different original.

**Source lengths.** `SourceLength::OpenedOnItsOwn` applies the automatic legacy
limit of 268,435,456 bytes (256 MiB). `AskedForByName` selects the explicit legacy
read path instead of that automatic limit. Both retain the format's parsing and
platform size checks. This policy is reapplied when recovering an original
metadata preimage; a recorded byte length is a witness, not a persisted grant to
read a larger source. A valid legacy snapshot can exceed the 64 KiB conversation
metadata limit without being embedded in an import intent. Capturing or restoring
its external preimage uses read windows of at most 64 KiB; this does not bound
all allocations made by source parsing or state conversion.

**Import files.** `conversation_import.rs`, `conversation_import_wire.rs` and
`conversation_import_original.rs` define the current protocol.

| File | Holds |
| --- | --- |
| `authority.pending.json` | Initializing reader fence, distinct from an ordinary authority transition |
| `conversation-import.v7.json` | Versioned import phase and exact archive/control witnesses |
| `events.v4.tmp` | The staged conversation archive |
| `events.import-v7.backup` | The witnessed previous archive during publication or rollback |
| `metadata.import-v7.preimage` | Original manifest bytes when the manifest was present |
| `permissions.import-v7.preimage` | Original permissions when present |
| `recovery.import-v7.preimage` | Original recovery control when present |
| `control.import-v7.write` | Exclusively reserved resource for original capture or restoration |

New intents use protocol `canonical_checkpoint_import_controls_resources_v4`.
The intent is bounded by 397,312 bytes. It contains the session identity,
`phase`, `old_archive`, `new_archive`, `staging_ownership`, `metadata`,
`permissions`, `recovery`, `resource`, and `original_metadata`. A file image is
`Absent` or a `Present` witness containing byte length and SHA-256 checksum.
Control witnesses distinguish original, staging and live images. Staging
ownership is `Unclaimed` or `Reserved`; phases are `capturing`, `preparing`,
`rollback`, `restored` and `committed`.

V4 `original_metadata` is a tagged `absent` value or an `external` value with a
witness for `metadata.import-v7.preimage`. An empty present file and an absent
file remain distinct. Original manifest bytes are not placed in the V4 intent.
Previously written `canonical_checkpoint_import_controls_resources_v3` intents
remain readable with their inline `previous_metadata`; they cannot name the
V4 metadata-preimage resource. Intent decoding and recovery reject duplicate
keys, unknown fields, unsupported protocols and inconsistent phase/resource
witnesses.

**Import refusal fence.** Before writing a V4 `capturing` intent, the importer
durably replaces `authority.pending.json` with schema 2,
`storage_format: "conversation_import_v7_first_effect_v1"`, phase
`initializing`. Its fixed fields witness the session, original archive,
metadata, permissions, recovery, ordinary authority and publication counter.
The fence fits the existing 32 KiB authority-intent limit. It contains no
original file bodies, arbitrary resource paths or source-length permissions.
Older readers that cannot decode this authority format refuse the directory
before treating the original schema-3 files as an ordinary migration target.

If interruption leaves only this fence, a current writer can reconstruct V4
`capturing` only under the real writer lock. It requires matching originals and
counter, supported metadata admitted under the current caller's source-length
policy, and no later import resources, staging files or conflicting publication
intents. It verifies the newly admitted source identity before writing the
reconstructed intent, then uses ordinary rollback. An unmatched or malformed
fence is `MigrationIncomplete`, not a marker that may simply be deleted.

**Publication.** The importer prepares durable state by migrating older
permissions, archiving legacy recovery that lacks verifiable route authority,
discarding empty-path file evidence and projecting image locators. It captures
original controls before reserving staged archive ownership. It then
externalizes saved tool results, reserves a publication instance, writes the
new archive to `events.v4.tmp`, and records staging control images. The
archive contains the canonical checkpoint or explicit absence descriptor
described above.

Before renaming the old archive, it records the new archive witness, enters
`rollback`, and durably publishes schema-7 metadata. It then moves any old log
to `events.import-v7.backup`, installs and syncs the staged archive, and publishes
the witnessed live permission, recovery and metadata controls. Only after those
images validate does it record `committed` and clean up the old archive,
authority and owned resources. The metadata requirement therefore precedes the
schema-4 archive records.

**Interruption and rollback.** Recovery rereads the durable phase rather than
trusting the last operation's return value. For `capturing`, `preparing` or
`rollback`, it accepts only witnessed original/staging/live images and owned
resources. It restores the previous archive and permission/recovery controls
and syncs them before restoring the original metadata reader requirement.
Original resource capture and restoration use the exclusively reserved fixed
resource; unrelated preexisting or changed resources are refused. Forward
staging/live replacements use the normal replace operation, not that original
resource reservation.

After recording `restored`, the new-fence path validates the original state,
removes owned resources durably, and refreshes the initializing fence with the
current valid counter. It removes and syncs the intent while still fenced, then
removes and syncs the fence. A consumed publication-instance gap is retained.
For `committed`, recovery validates the schema-7 metadata, new archive and final
controls before completing cleanup. Unknown or contradictory evidence remains
`MigrationIncomplete`; recovery does not infer ownership from a filename alone.

Older minimal V3 fences retain their existing compatibility path. The new fence
prevents newly created unfenced captures; it does not authorize reconciling an
older writer's schema-6 publication with an abandoned unfenced V3 intent.
Current schema-7 metadata also cannot adopt unwitnessed old
`events.v3.backup`/`session.v3.backup` import artifacts. Supported metadata 4, 5
and 6 retain the older interrupted-import recovery path after normal admission.

**Retention.** Successful cleanup removes the protocol's original preimages and
archive backup after validating the selected terminal state. The outer legacy
cleanup also attempts to remove `session.legacy.json`, old authority and
publication markers, checkpoint, commit lock, display/resume cache and the
source generation's watermark. That outer cleanup is best effort. These files
are recovery inputs while the import is unfinished, not a permanent retained
snapshot contract. Do not remove them manually to turn an incomplete import
into a settled one.

### Legacy snapshot to event log v3

`trogonai-harness-session/src/migration.rs` holds the earlier migration, from a snapshot to a
v3 event log. It is no longer the path a session takes on open, because v3 is
itself import-only, but it is the code that defines the retained-snapshot
contract and it is still reachable.

`build_migration_canonical` works out everything the migration writes before any
of it is written: the log (a `session_started` frame at `seq` 1 followed by a
state replacement with reason `migration`), the watermark, the checkpoint, the
authority marker, and the in-flight intent record. They are built together
because a run that stopped between two of them is read back by comparing them.

The snapshot is kept beside the log as `session.legacy.json`, and
`migration::migrated_source_bytes` and `migrated_source_schema_version` answer
questions about it afterwards.

**Interruption.** `validate_migration_target` re-reads the authority marker, the
manifest, the event file's stat fingerprint, the watermark, the log, and the
checkpoint, and requires all of them to agree. Any disagreement is
`AuthorityError::MigrationIndeterminate`: a migration that may or may not have
completed is not resolved by guessing.

**Idempotence.** `replay_migration_events` truncates the log to
`through_event_log_bytes`, reduces it, and requires the result to match the
recorded sequence, event identifier, and byte count exactly, with no truncation.
A directory that already holds a completed migration validates rather than
migrating again.

### Event log v3 to conversation format

`conversation_storage::migrate_schema_v3_locked` takes a `SchemaV3Import` and
hands it to `import_legacy_snapshot_state` with a source schema version of 3 and
the source generation. It uses the witnessed import protocol described above;
the generation's watermark is included in the later legacy cleanup.

`migration::load_schema_v3_read_only` produces the import: it reads
`events.jsonl`, takes the generation from the first frame, reads
`commit.<generation>.json`, and replays the committed prefix. It does not write
anything. The committed watermark prefix owns the imported state; the saved
schema-3 manifest is a projection that may lag it. The type's own documentation
is explicit that "none of its watermark, checkpoint, or replacement writers run
on this path".

## Settings

### The format is unversioned

There is no `schema_version` in a settings file and nothing in
`trogonai-harness-config/src/settings_parse.rs` reads one. What identifies a settings file is
its **location** and its **layer**, not a number inside it.

| File | Layer | Where |
| --- | --- | --- |
| `settings.json` | Profile | The profile directory, `~/.trogonai-agent/settings.json` by default (`paths::user_settings_path`) |
| `.trogonai-agent.json` | Project | The workspace root (`paths::WORKSPACE_SETTINGS_FILE`) |

`SettingsReader::new(layer)` is constructed with the layer, and the layer
decides what the reader will accept: a project-layer file skips
`read_profile_only` entirely, so the 28 keys in `layers::PROFILE_ONLY_KEYS` are
not read from a project file at all.

Because the format is unversioned, there is no such thing as a settings file
from a newer trogonai that this trogonai refuses on version grounds. A file is either JSON
this reader understands or it is not.

### Configured providers

The profile file's `providers` object names model providers beside the
built-in routes. It is read from the profile layer only. Each key is a
provider id: a letter, then letters, digits, `_` or `-`, at most 64 bytes, and
not the name of a built-in route. An unknown key anywhere in a provider is
refused, including a key that belongs to another protocol.

| Key | Applies to | Value |
| --- | --- | --- |
| `protocol` | all, required | `openai-chat-completions`, `anthropic-messages` or `openai-responses` |
| `base_url` | all, required | The API prefix. HTTPS, or HTTP to a loopback host. One trailing slash is dropped. |
| `auth` | all, required | `{"type": "none"}`, `{"type": "bearer", "env": NAME}`, or, for `anthropic-messages` only, `{"type": "x-api-key", "env": NAME}` |
| `reviewer_model` | all | The model the automatic permission reviewer uses on this provider |
| `model_metadata` | all | Per-model limits and capabilities, keyed by model id |
| `min_request_interval_ms` | all | The shortest gap between two requests to this provider, in whole milliseconds, from 1 to 600000. See [request pacing](#request-pacing). |
| `session_header` | all | A lowercase header name, such as `x-opencode-session`, that each turn sends the conversation's session id in. It cannot name a header the agent already sends: `authorization`, `x-api-key`, `content-type`, `content-length`, `accept`, `user-agent`, `host`, or any `anthropic-*`. See [the protocol reference](/reference/harness/protocols#model-providers-trogonai-is-the-client). |
| `unknown_outcome` | all | `retry` (default) or `stop`: whether a request the provider may already have served is sent again. See [unknown outcomes](#unknown-outcomes). |
| `tool_choice_mode` | `openai-chat-completions` | `omit` (default) or `send` |
| `reasoning_effort` | `openai-chat-completions` | A provider's effort word, such as `none`, `low` or `high`, sent as `reasoning_effort` on every request. Letters, digits, `-`, `_` and `.`, at most 64 bytes. Unset sends none. Some OpenAI models take function tools on this endpoint only at `none`. |
| `system_messages` | `openai-chat-completions` | `separate` (default) sends each instruction as its own system message. `single` joins them, in order and separated by a blank line, into one leading system message, for servers whose chat template refuses a system message anywhere but first. See [system messages](/reference/harness/protocols#system-messages). |
| `list_models` | `openai-chat-completions`, `openai-responses` | `true` to ask the provider what it serves at `GET {base_url}/models`. Default `false`, because many OpenAI-compatible servers have no useful listing. See [model lists](/reference/harness/protocols#model-lists). |
| `plan_usage` | `openai-chat-completions` | `"opencode"` to read the provider's plan limits for `/usage` and `trogonai-agent usage`, from `.../v1/usage` beside a base URL ending in `/openai/v1`, or `{base_url}/usage` otherwise. The built-in `opencode-go` sets it. |
| `fallback_models` | `openai-chat-completions` | One to eight distinct model ids, in the order to try them. See [fallback models](#fallback-models). |
| `anthropic_version` | `anthropic-messages` | A `YYYY-MM-DD` API version. Default `2026-10-21`. |
| `thinking_binding` | `anthropic-messages` | `drop` (default) or `off`. See [saved thinking](/reference/harness/protocols#saved-thinking). |
| `cache_ttl` | `anthropic-messages` | `5m` (default) or `1h`: how long a prompt cache entry lives after the last request that read or wrote it. Writes cost twice the input price on `1h` and 1.25 times on `5m`, so `1h` pays off when your requests are often more than five minutes apart. |

A `model_metadata` row may hold `context_window`, `max_output_tokens` and
`supports_tool_use`.

- On an `openai-chat-completions` provider it may also hold
  `supports_vision`.
- On an `anthropic-messages` provider it may also hold `supports_vision`,
  `reasoning_efforts`, a list of at most 16 distinct effort names, and
  `thinking`, which is `adaptive` (default) or `omitted`.
- On an `openai-responses` provider it may also hold `reasoning_efforts` and
  `supports_vision`. Each effort name is sent as `reasoning.effort` exactly
  as written, so list the levels the model accepts. Set `supports_vision`
  to `true` only for models that accept image inputs. The harness sends
  verified prompt images and attached tool images as `input_image` parts.
  Models without this setting default to text input.

#### Request pacing

A provider that allows a fixed number of requests a minute refuses the one
after that. Every configured provider is paced by what it says about this, and
nothing needs to be declared:

- A provider that never answers 429 is never paced.
- After a 429 response, each later request waits, if needed, until an
  interval after the previous one. A 429 doubles the interval, up to 30
  seconds, and never leaves it below 2 seconds. A 429 that arrives after the
  interval has relaxed below 2 seconds therefore sets it back to 2: the
  smaller gap has just been refused.
- When the 429 names its own wait, through `Retry-After` or
  `X-RateLimit-Reset`, the interval never grows past that wait, and the next
  request is not sent before it, up to the same 30 seconds.
- Each response that opens counts as accepted and shrinks the interval by a
  tenth. Below a quarter of a second, pacing stops again.
- A 429 that asks for a wait of more than five minutes is a quota window, and
  pausing the turn handles it. It does not change the interval.
- A rate limit reported inside a stream that had already opened does not grow
  the interval. The opening itself already counted as accepted. Such a limit
  comes from the model host behind a router, not from how fast this process
  sends.

`min_request_interval_ms` sets a floor: requests are always at least that far
apart, however small the learned interval is. For a limit of 20 requests a
minute, `3000` keeps a run under it from the first request rather than after
the first refusal.

The schedule covers every request one process sends to the provider: the
turn, the permission reviewer and subagents. Requests made at the same time
are sent one interval apart. Separate processes do not share a schedule, so
two runs against one provider each keep their own pace. A wait can be
cancelled like the request it belongs to. The caller's timeout bounds the
wait, and the request itself then gets the full timeout again. Listing the
provider's models is not paced.

#### Unknown outcomes

A request can fail without saying whether the provider served it: the
connection drops, the stream stalls or ends early, or the provider answers with
a server error. Sending it again may be billed twice.

- `retry` recovers the turn, which may send the request again.
- `stop` ends the turn and reports that the provider may already have processed
  the request. Use it for a provider that meters or budgets every request, such
  as a model gateway, so a lost answer is never paid for twice.

Under `stop`, a request that provably never left is still sent again, and so is
one refused with a rate limit before the answer started. A 4xx refusal other than
408 or 499 ends the turn as a refused request. Continuing the turn yourself sends
a new request. The setting covers the
turn, the permission reviewer, session titles and subagents on the provider.

#### Fallback models

Some routers in front of many models, such as OpenRouter, accept a list of
models to try in order. If one fails, for example because it is rate limited
or unavailable, the router answers with the next. When `fallback_models` is set, every
request on the provider carries `"models"`: the selected model first, then each
fallback in the order given. The selected model is not listed twice. `model`
is still sent.

The router decides which model answers, so a reply may come from a fallback.
The permission reviewer and subagents on the provider send the same list.
Endpoints that do not accept `models` may ignore it or refuse the request, so
set it only for one that does.

```json
"providers": {
  "openrouter": {
    "protocol": "openai-chat-completions",
    "base_url": "https://openrouter.ai/api/v1",
    "auth": { "type": "bearer", "env": "OPENROUTER_API_KEY" },
    "fallback_models": ["qwen/qwen3-coder:free", "openrouter/free"]
  }
}
```

```json
{
  "provider": "claude",
  "models": { "claude": "claude-opus-5-5" },
  "providers": {
    "claude": {
      "protocol": "anthropic-messages",
      "base_url": "https://api.anthropic.com/v1",
      "auth": { "type": "x-api-key", "env": "ANTHROPIC_API_KEY" },
      "model_metadata": {
        "claude-opus-5-5": {
          "context_window": 1000000,
          "max_output_tokens": 128000,
          "supports_tool_use": true,
          "supports_vision": true,
          "reasoning_efforts": ["low", "medium", "high", "xhigh", "max"]
        }
      }
    }
  }
}
```

```json
{
  "provider": "openai",
  "models": { "openai": "gpt-6.2" },
  "providers": {
    "openai": {
      "protocol": "openai-responses",
      "base_url": "https://api.openai.com/v1",
      "auth": { "type": "bearer", "env": "OPENAI_API_KEY" },
      "list_models": true,
      "model_metadata": {
        "gpt-6.2": {
          "context_window": 400000,
          "max_output_tokens": 128000,
          "supports_tool_use": true,
          "reasoning_efforts": ["low", "medium", "high", "xhigh"]
        }
      }
    }
  }
}
```

Four providers exist without being declared:

- `anthropic` is an `anthropic-messages` provider at
  `https://api.anthropic.com/v1`. It reads its key from `ANTHROPIC_API_KEY`,
  describes the current Claude models, and uses `claude-opus-5-5` until the
  profile saves a model for it.
- `openrouter` is an `openai-chat-completions` provider at
  `https://openrouter.ai/api/v1`. It reads its key from `OPENROUTER_API_KEY`
  and uses `openrouter/free` until the profile saves a model for it. That
  router answers each request with a free model that supports tool calls, so
  its description is deliberately small: a 32768-token context and 8192
  output tokens, with no vision. It declares no fallback models and no
  request interval.
- `opencode` and `opencode-go` are `openai-chat-completions` providers for
  OpenCode's pay-as-you-go and Go plans, at
  `https://opencode.ai/inference/openai/v1` and
  `https://opencode.ai/inference/go/openai/v1`. Both read their key from
  `OPENCODE_API_KEY`, set `list_models`, and send `x-opencode-session`. Neither
  names a default model: OpenCode's free models answer only OpenCode's own
  client, and a paid default would bill someone who never chose it. Name one
  with `trogonai-agent provider opencode-go <model>`.

Declaring any of these ids replaces that built-in entirely, which is how a route is
pointed at a proxy. A built-in provider is never written to a settings file.

A key saved with `trogonai-agent setup <provider>` is stored under the name
`api-key-<provider>`: a file of that name in the profile directory, readable
only by its owner, or on macOS a keychain item under the service
`TROGONAI_PROVIDER_API_KEY_<provider>`. The AI Gateway key keeps its own name,
`api-key`.

A saved session records the provider it ran on as the provider id and a
binding: a hash of the id, the protocol, the base URL, the auth type and the
environment variable name. Changing any of those makes it a different
provider, and a session saved under the old binding no longer resumes on it.
The API version, the thinking-binding mode, the tool-choice mode, the
fallback models, `list_models`, the request interval, the reviewer model and
the model metadata are not part of the binding. Moving a provider from
`openai-chat-completions` to `openai-responses` changes its protocol, so
sessions saved under the old one do not resume on it. The binding of an
`openai-chat-completions` provider is computed exactly as it was before the
second protocol existed.

An assistant turn's saved provider state is written in its protocol's own
grammar. An `anthropic-messages` document is the only one with a top-level
`anthropic_messages` key, and an `openai-responses` document is the only one
that is a top-level array of Responses output items, so a document is never
read under another protocol's grammar.

### Layer order

`layers::ConfigSource`, "ordered from weakest to strongest, which is the order
the merge applies them in":

1. `CompiledDefault` (`compiled_default`)
2. `UserGlobal` (`user_global`)
3. `Project` (`project`)
4. `UserWorkspace` (`user_workspace`)
5. `ProcessOverride` (`process_override`)

A later layer overrides an earlier one per setting, and
`layers::SourcedSetting` records which layer each merged setting came from, so a
configuration can say not just what a limit is but who decided it.

`permission_rules` is the exception to per-setting merging: a file's rule set
replaces rather than extends.

### Unknown keys

**On read, ignored.** `SettingsReader` looks up only the keys it knows. A key trogonai
does not understand contributes nothing and stops nothing.

**On rewrite, preserved.** `settings_document.rs` edits the document that is
there rather than writing the one trogonai would have produced: "keys keep their
order, keys nobody touched keep their values, and a key that already says what
the change asks for is left alone". `render_document` re-serialises the parsed
document, which is an order-preserving map, and appends a newline. So a key trogonai
did not understand survives a change to a key it did.

### What a file is refused for

`SettingsParseError`: `NotJson`, `NotAnObject`, `WrongType { key, expected }`,
`UnknownValue { key, expected }`, `Model`, `RetiredSkillMatchFuzzy`,
`ContextLimits`, `ConfiguredProvider`, `TooManyModelPreferences`.

A file is applied whole or not at all: one bad value does not leave the other
settings in that file applied.

`skill_match_fuzzy` is the one key whose mere presence is a hard error, whatever
its value.

### The older shape

The retired shape is per-workspace preferences nested under a top-level
`workspaces` object. `layers::has_legacy_workspace_preferences` detects one, and
`layers::LEGACY_WORKSPACE_KEYS` names the seven leaf keys that count (`model`,
`effort`, `fast_mode`, `fast_mode_model_bound`, `slash_menu_categories`,
`collapse_tool_calls`, `startup_scrollback`), along with `prompt_history.enabled`
and `statusLine.context` / `statusLine.session`. An empty workspace entry left
behind by an earlier trogonai does not count, because no preference is being missed.

A file in this shape loads, and its per-workspace preferences are still applied.
`loader::SettingsLoader::merged` reads the profile document at the `Profile`
layer and then calls `detailed::merge_workspace_overrides`, which reads the
block under `workspaces.<workspace root>` at the `ProfileWorkspace` layer and
merges it as `ConfigSource::UserWorkspace`, the second-strongest layer. The one
key dropped on that path is `update_channel`, which
`merge_workspace_overrides` clears before merging: which builds trogonai-agent upgrades to
is not a per-workspace decision.

So "retired" here means retired for writing, not ignored on read. A file in the
older shape keeps working; what changes is that the next preference change moves
those values to the top level. See [Settings migration](#settings-migration).

`layers::ignored_project_profile_settings` does the same job for the other
direction, reporting a profile-only key found in a project file as a
`ConfigDiagnostic` rather than dropping it silently.

### Settings migration

trogonai-harness-config does have a migration path, in `settings_document.rs`. It is not a
version bump; it moves preferences out of the retired `workspaces` nesting to
the top level.

`UserPreferenceField` names the twelve preferences that move: `Model`,
`PermissionMode`, `Effort`, `FastMode`, `SlashMenuCategories`,
`CollapseToolCalls`, `UpdateChannel`, `StartupScrollback`,
`PromptHistoryEnabled`, `StatuslineContext`, `StatuslineSession`,
`SessionTitles`.

The migration is driven by a change, not by a load. `apply_user_patch` retires
only the per-workspace copies of the preferences the change is about: "a run
that sets the model has no business deciding what a workspace says about
anything else". What it did is reported in `PatchApplication`:
`legacy_fields_removed` counts the retired keys, `legacy_workspaces_changed`
counts the sections touched, and `migration_fields` is the set of fields moved.

Before a field is moved, its old value is copied to a file of its own, named by
`UserPreferenceField::snapshot_name`, one per field
(`settings.json.preference-migration.model.json` and so on), "so a migration
that goes wrong for one preference leaves the others recoverable".

A `workspaces` container left holding nothing is dropped so configuration does
not accumulate empty legacy entries.

### Backups and corrupt copies

`settings_backups.rs`. A copy is named `settings.json.backup.<sequence>.<nonce>`
or `settings.json.corrupt.<sequence>.<nonce>`, with a 16-digit sequence and a
16-byte nonce. Five backups and three corrupt copies are kept; the rest are
pruned. A copy carries a 32-byte fingerprint, and `ABSENT_PRIMARY` stands in as
the fingerprint of a settings file that was not there.

### Writing

`settings_store.rs`. The primary is `settings.json`; the lock is
`settings.lock` with a 2000 ms deadline; a commit is a compare-and-set against
what the file held when it was read, retried up to three times.

`PrimaryLoad` is the four-way answer a load gives: `Absent`, `Valid(bytes)`,
`Invalid`, `Oversized`. `Invalid` is not an error, which is what lets the store
save a copy of an unreadable file before writing over it.

## Fixtures

Real files for each of the formats above are checked in and loaded by the
compatibility tests:

- `trogonai-harness-session/tests/fixtures/` in trogonai
- `trogonai-harness-config/tests/fixtures/` in trogonai
