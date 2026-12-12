# Release the Python SDK

This runbook verifies the `durable-nats-sdk` wheel and source distribution
before any registry publication step exists. The initial runtime matrix is
CPython 3.11, 3.12, and 3.13. CPython 3.12 builds the artifacts. Other Python
versions and implementations remain unqualified until they have receipts.

## What the verifier proves

The verifier builds the wheel and sdist in one `uv build` invocation from one
source-tree digest. It then:

- installs the wheel into an empty consumer environment on each supported
  runtime and runs that runtime's local replay check;
- installs the sdist into a separate empty consumer environment;
- compares installed package files with the wheel and sdist bytes;
- checks the distribution name, version, Python requirement, and wire API
  version;
- runs the installed wheel through a real worker and engine over NATS and
  Connect, then reads the settled promise with the engine CLI; and
- records artifact SHA-256 checksums, source identity, toolchain, runtime
  results, skip counts, and the engine executable digest.

The consumer runs with `python -I`. Its package path must be inside the
consumer virtual environment, so a checkout or an editable install cannot
satisfy the import check.

## Prepare an untagged rehearsal

Use a disposable receipt directory. The default is a new directory under
`target/python-distribution/`. Each build attempt receives its own receipt.

Build the engine from the same source before qualifying the Python artifact.
Use the managed Rust build path for this checkout. The broker binary must be on
`PATH`, or pass its path explicitly.

```sh
cd sdks/python
uv run --no-project --python 3.12 python packaging/verify_distribution.py \
  --engine-binary ../../target/debug/durable-nats
```

The default command verifies CPython 3.11, 3.12, and 3.13. Use repeated
`--python` arguments to narrow a development rehearsal. A narrow rehearsal does
not qualify the omitted runtimes.

When the engine or broker is unavailable, an untagged rehearsal may use
`--skip-engine`. The receipt then contains an open `SKIP` result. Do not treat
that receipt as engine qualification.

## Verify the receipt and checksums

Open `receipt.md` in the attempt directory. Its heading must say `Untagged
rehearsal, not a release`. Confirm that:

- `mode` is `untagged-rehearsal`;
- the source commit and tree digest identify the attempted source;
- both artifact checksums are present;
- every claimed runtime has an installed-byte check and a local replay result;
- the Python and engine wire API versions match; and
- the skipped count is zero, or every skip is explicitly accepted as remaining
  qualification work.

Verify the artifact bytes from the attempt directory:

```sh
shasum -a 256 -c SHA256SUMS
```

If a verifier-only failure occurs after the build, fix the verifier and resume
the same attempt without rebuilding. Resume checks the recorded checksums. A
failed resume writes its diagnostics under the attempt directory and preserves
the original receipt and checksums for a retry.

```sh
uv run --no-project --python 3.12 python packaging/verify_distribution.py \
  --reuse-artifacts \
  --output-dir ../../target/python-distribution/<attempt> \
  --engine-binary ../../target/debug/durable-nats
```

The engine section binds the wheel digest to the engine executable digest and
the NATS server version. The CLI read confirms that the engine can read the
promise written by the installed wheel.

## Prepare a tagged release candidate

A tagged release candidate requires a clean checkout, an exact tag at `HEAD`,
and the project version in the tag. The tag format is
`durable-nats-sdk-v<version>`. The verifier rejects a dirty tree, a missing tag,
a tag on another commit, a reduced runtime matrix and skipped engine qualification.
A tagged resume also checks that the original source commit and tree digest
match the clean checkout currently under test.

After committing the release source and creating the tag on that commit, run:

```sh
cd sdks/python
uv run --no-project --python 3.12 python packaging/verify_distribution.py \
  --release-tag durable-nats-sdk-v0.1.0 \
  --engine-binary ../../target/debug/durable-nats
```

The heading must say `Tagged release verification`, and `release_tag` must be
the exact tag. A successful command still performs no publication.

## Publication boundary

This slice does not upload, sign, attest, or publish either artifact. It does
not configure registry credentials. Those steps require a separate reviewed
release procedure with protected credentials, an explicit artifact approval,
and a check that the registry received the exact checksums in `SHA256SUMS`.

Hosted CI runs the untagged rehearsal with engine qualification marked skipped.
A tagged release candidate therefore needs its own engine-qualified receipt;
the CI receipt alone cannot satisfy that boundary.
