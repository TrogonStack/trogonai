# Run the frozen schema 6 import harness

Use this when you need to prove that a frozen schema 6 session reader still refuses real schema 7 import directories, and that refusal does not change the protected source tree.

The current reader admits metadata schema 7 (`CANONICAL_CHECKPOINT_METADATA_SCHEMA_VERSION`). `retained_import_artifacts.rs` asserts `decode_session_metadata` returns `UnsupportedSchema` before it checks admission. That assertion is true only while the linked `trogonai-harness-session` is the frozen schema 6 reader. Cargo in the current checkout must not compile this file: it is not under `tests/`, and it is not a `[[test]]` target. The current package keeps its own future-schema coverage, including `metadata_versions_four_through_seven_decode_and_six_stops_before_seven`.

The harness source is git blob `b4f2a7eaa718c795171f9e436566869166dacd6e`. Copy it byte for byte. Do not format it, skip it, gate it, or edit its assertions.

## Prepare the frozen reader

Check out the frozen schema 6 reader whose production decode still rejects metadata schema 7. Place this file, unchanged, at `crates/core/session/trogonai_harness_session/tests/retained_import_artifacts.rs` in that checkout so Cargo builds it as the integration test `retained_import_artifacts`. Leave that checkout's production sources alone.

## Capture writer artifacts

Generate the directories with the current writer. Do not hand-write fixture source and treat it as a capture. Each state directory contains one session directory whose name is the harness session id. `session.json` in that directory must be schema 7.

`frozen_schema6_refuses_actual_new_import_artifacts_without_protected_mutation` reads `after_requirement`, `after_record4_rename`, and `failed_backup_cleanup`. `after_requirement` must include `events.v4.tmp`. The other two must include `events.jsonl`. At least one JSON line in that record must have `schema_version` 4.

`frozen_schema6_refuses_corrected_failed_rollback_artifacts_without_protected_mutation` reads `rollback_remove_failure`, `rollback_restore_failure`, `rollback_both_failures`, and `rollback_restored_sync_failure`. Each session directory must include `conversation-import.v7.json`.

`frozen_schema6_refuses_actual_late_control29_artifacts_without_mutation` reads `late_recovery_rename_noimage`, `late_recovery_sync_noimage`, `late_recovery_rename_image`, `late_recovery_sync_image`, `late_permission_rename_image`, `late_permission_sync_image`, `late_phase_notwritten_noimage`, `late_phase_notwritten_image`, `committed_visible_noimage`, and `committed_visible_image`.

`frozen_schema6_refuses_control_restore_failure29_artifact_without_mutation` reads `rollback_late_control_restore`, which must also include `conversation-import.v7.json`.

Each test calls `refuse_actual_artifacts` once. That function reads every state from the single `TROGONAI_AGENT_IMPORT_ARTIFACT_ROOT` for the process. The state names differ, so each test needs its own root: the directory whose immediate children are that test's state names. A missing root, a schema the linked reader accepts, or a missing record fails the setup assertion. That is not a product failure and must not be turned into a skip.

`TROGONAI_AGENT_TEST_SCRATCH_ROOT` is optional. When it is unset, each operation copies the session into the process temporary directory.

## Invoke one test

From the frozen reader checkout, with the matching root:

```sh
TROGONAI_AGENT_IMPORT_ARTIFACT_ROOT="<state-parent>" \
  mise exec -- cargo test -p trogonai-harness-session --test retained_import_artifacts -- --exact <test_name> --nocapture
```

Repeat for each test name above, changing the root each time. The harness prints `READER_ACCEPTED100` for every state and operation, and `PERMISSION_WITNESS100` for each recovery copy. Recovery copy may change only the session-root timestamp recorded by the native private-directory permission call. Every other protected byte and stat must match the pre-operation snapshot, and the reader must refuse the session.
