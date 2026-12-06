# Fix a seed that no longer decodes

A seed is raw bytes decoded by the target's `Input` type, so changing that
type can break existing seeds. For background, see
[Why a seed can go stale](/architecture/harness/fuzzing#why-a-seed-can-go-stale).

## Recognize the failure

`seeds_pass_every_property` fails with:

```text
rsworkspace/fuzz/trogonai-harness-fuzz/seeds/<target>/<file> no longer decodes (<error>); regenerate it from a fresh crash or delete it
```

## Decide what the seed was for

- **A starting input**, such as the numbered seeds added with the target.
  Delete it. If the target is left with no seeds, add new ones as described in
  [Add a fuzz target](/how-to/harness/add-a-fuzz-target#add-starting-seeds).
- **A promoted crash**, named after a bug. Its bytes no longer describe the
  same input, so the regression it guarded is now unguarded. Write an example
  test in `rsworkspace/fuzz/trogonai-harness-fuzz/src/<target>.rs` that builds the failing case directly, or
  fuzz the target until it finds an equivalent input and promote that. Then
  delete the stale file.

## Check the seeds that still decode

A change to `Input` can also make an old seed decode into a different value.
The replay passes, but the seed no longer exercises what it was added for.
For each promoted crash of the changed target, confirm the new decoding still
reaches the case it was named after, and replace it as above when it does not.
