# Inspect raw native Atlas manifests

Use `trogon-atlas-inspect` to load existing Atlas manifest files through the
native Atlas client and inspect their typed entities. Its standalone Cargo
workspace pins the owner implementation at
`1b65d3f694d4d68b4152a72921da60752d1e6aed` and keeps the inspector's
dependencies independent of the runtime workspace.

This command reads raw manifests. Its result is explicitly `unattested`;
it establishes no approval or implementation proof.

## Run the inspector

From the TrogonAI root, replace the example names with existing Atlas
manifest files in the order you want to inspect:

```sh
mise exec -- cargo run --locked \
  --manifest-path projects/verification-platform/native-atlas-inspector/Cargo.toml \
  --bin trogon-atlas-inspect -- model.yaml decisions.yaml model.yaml
```

The repeated `model.yaml` is intentional. Files remain in argument order,
including repeats, and native entities remain in their file's document
order. The command accepts explicit regular files, rather than directory
discovery or standard input.

Inspect the binary's usage with:

```sh
mise exec -- cargo run --locked \
  --manifest-path projects/verification-platform/native-atlas-inspector/Cargo.toml \
  --bin trogon-atlas-inspect -- --help
```

Build and check the tool through its standalone Cargo workspace. It uses
the managed Cargo build output and starts no Atlas writer, broker, review
service or proof producer.

Run the standalone formatting, lint and real-binary contract checks with:

```sh
mise run --skip-tools check:native-atlas-inspection
```

## Read the result

The versioned JSON envelope identifies the input as `raw-native-manifests`
and records the pinned owner revision. Its `sources` array contains a
one-based argument ordinal, the SHA-256 of the raw file bytes and the
native entities decoded from that file. Source records contain no host
file paths.

Use the source ordinal with your original command to locate an input.
Matching hashes identify matching bytes; they establish no authenticity or
semantic equivalence. Review native entity kinds, IDs and values in the
owner's representation. The entity oneof key, such as `decision` or
`commandSlice`, identifies its kind; its native `id` remains inside that
entity. A native Decision status is retained as domain data. It does not
become a verification approval.

The parser uses its built-in type descriptors. Unsupported `Any` metadata
is rejected rather than removed from the entity. This inspector has no
custom descriptor-file option.

## Handle a refusal

The command accepts 1 to 32 files. Each path is limited to 4096 bytes,
each file to 1 MiB and the combined accepted input to 4 MiB, counting
repeated files. The complete JSON response is serialized in memory and
refused if it exceeds 32 MiB. These are input and final output limits;
they establish no processing-time or peak-memory bound. Files must be
regular; an input naming a symbolic link is rejected.

An invalid later file prevents a JSON result for the earlier files as
well. The inspector validates and assembles the complete response before
writing it. Input diagnostics use fixed categories such as
`input-file`, `input-size` or `unsupported-or-invalid-native-manifest`;
they do not echo raw input or host paths.

Correct the input or use an owning descriptor-aware tool for unsupported
metadata, then rerun the explicit file list. Do not treat a missing result
as a successful empty inspection.

## Keep the assurance boundary

The output records `authenticity: unattested`, `approval: none`,
`source_correspondence: unproved` and
`mathematical_verification: false`. Loading native types does not run
Atlas model analysis, validate a signature, establish a SnapshotEntry
mapping, associate a requirement with a scenario or prove Rust behavior.

[Authenticated supported origin inspection](inspect-atlas-origin.md)
remains a separate capability. A future association must verify the
owning signed export and preserve the exact native Decision, containing
slice and ordered typed scenario before it can describe their relationship.
