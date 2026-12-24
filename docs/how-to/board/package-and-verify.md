# Package and verify Board

Create a local deployment archive containing the native gateway, the private
TypeScript hosting package and its installed production dependencies. The
included acceptance profile exercises the actual TypeScript mount and SDK
worker with simulated services. It makes no network requests and does not
start the native gateway.

To run the source-tree mock profile before building a native archive:

```sh
mise run board:acceptance
```

The task selects source mode, builds the hosting package, then reads the
current Git commit and dirty flag. It uses Git even if a nearby
`provenance.json` exists. To retain its validated JSON report
from the repository root:

```sh
mkdir -p .trogonai
mise run board:acceptance -- --report "$PWD/.trogonai/board-acceptance.json"
```

This source metadata is descriptive, not an
attestation of a clean release build.

After installing workspace dependencies, run the acceptance package's test
suite from the repository root:

```sh
mise exec -- pnpm --dir tsworkspace \
  --config.verify-deps-before-run=false \
  --config.offline=true --config.frozen-lockfile=true \
  exec turbo run test \
  --filter=@trogonai/board-acceptance --cache=local:rw
```

Turbo builds `@trogonai/board-hosting` before running these tests. Running
the package's `test` script directly requires that hosting build to exist.

## Prepare native artifacts

Use the repository's managed Rust toolchain to build `board-server`, `board`
and `board-mcp` from the same source revision. Follow the repository's Rust
build configuration rather than overriding its target directory. Record the
build command and revision alongside the resulting artifacts.

From the repository root, create a release build with the existing path
remapping helper. This keeps machine-specific source and toolchain paths
out of distributable artifacts:

```sh
mkdir -p .trogonai
mise exec -- bash -euo pipefail <<'SH'
source .config/mise/lib/release-build-paths.sh
configure_release_build_paths "$PWD"
cargo build --manifest-path rsworkspace/Cargo.toml --locked --release \
  --package board-server --package board-client --package board-mcp \
  --bin board-server --bin board --bin board-mcp \
  --message-format=json-render-diagnostics > .trogonai/board-release.jsonl
SH
```

Read the executable paths from Cargo's `compiler-artifact` records in the
JSON output. Managed build storage may place them outside the checkout;
use those actual paths in the local packaging configuration. Keep the
build receipt with the archive. A debug build is not a release artifact.

The packager requires `board-server`. Include the CLI and MCP binary when
available. It checks executable headers and architecture against the
configured target, accepting ELF executables and PIE binaries or Mach-O
executables. Relocatable objects and shared libraries are rejected.
Packaging currently supports the current macOS or Linux
host on ARM64 or x86-64; it does not certify cross-platform dependencies.
Build the Node package on the deployment target's platform.

Install workspace dependencies with the checked-in lockfile before packaging:

```sh
mise exec -- pnpm --dir tsworkspace install --frozen-lockfile
```

Use Node 22.18 or later. Packaging captures tracked and untracked source
files, excluding ignored generated files and dependency directories, into
a private working directory. It installs the hosting workspace dependency
closure there with pnpm's filtered, offline, frozen-lockfile mode and
installation scripts disabled. Compilation, deployment and bundled
repository documents and configuration all use that capture.

The local pnpm cache must contain the required dependencies. A missing or
inconsistent closure stops packaging with `dependency_install_failed`;
packaging does not fall back to downloads. Populate the cache with the
locked installation above, then retry. Packaging does not publish to a
registry or modify the checkout's installed dependencies.

## Create the archive

Create a local configuration file in an ignored working directory, such as
`.trogonai/board-package.json`. Paths are relative to that file. Replace the
binary paths with the artifacts produced by your managed build:

```json
{
  "schemaVersion": 1,
  "target": "aarch64-apple-darwin",
  "binaries": {
    "server": "artifacts/board-server",
    "cli": "artifacts/board",
    "mcp": "artifacts/board-mcp"
  },
  "outputDirectory": "board-bundle"
}
```

For Linux, use `aarch64-unknown-linux-gnu` or
`x86_64-unknown-linux-gnu`. For an Intel Mac, use `x86_64-apple-darwin`.
Omit `target` to use the current host's platform and architecture.
The output directory must not already exist and must remain below the
configuration directory. Unknown configuration fields are rejected. Keep
tokens, credentials, private endpoints and environment values out of this
file and the archive.

Run from the repository root:

```sh
mise run board:package -- --config "$PWD/.trogonai/board-package.json"
```

The command emits the archive filename and its SHA-256 as validated JSON.
Its sibling `.sha256` file covers the archive. The extracted `board/`
directory contains:

- `bin/board-server` and any supplied CLI or MCP binary.
- `hosting/`, with the built private package and its dependency closure.
- `acceptance.json`, the network-free mock result.
- `provenance.json`, with source identity, dirty-source fingerprint and
  artifact checksums.
- `SHA256SUMS`, covering regular bundle files, including runner and built
  JavaScript. pnpm dependency symlinks must stay inside the bundle.
- `config.schema.json` and `gateway.env.example`.
- `config/permissions.zed` and `config/caller-acl.json`, copied from the
  native gateway source for tenant provisioning.

The source commit and tree identify the initial pinned Git revision.
`source.dirty` compares captured inputs with that tree.
`source.changesSha256` hashes a canonical manifest of captured changes,
including paths, content hashes, regular-file permission bits and deletions.
Symlink target text is captured, with Git mode `120000` and normalized
permissions `0777`; platform-specific symlink permission bits are not
preserved or treated as source changes. Links outside the source capture
are rejected.

The build uses the captured inputs even if the checkout changes afterward.
Capture does not promise an atomic observation of concurrent checkout edits.
Finish editing before packaging when you need a clean release.

The native binary's checksum identifies the supplied artifact; packaging
cannot establish its source revision from that checksum. The provenance
therefore records native binary source linkage as unverified.

An optional `ciObservation` object can record an operator's observation:

```json
{
  "url": "https://github.com/TrogonStack/trogonai/actions/runs/123456789",
  "commit": "0000000000000000000000000000000000000000",
  "status": "pending",
  "observedAt": "2026-12-03T12:00:00Z"
}
```

Use the actual run URL, full source commit and observation time. The
packager preserves this as operator-supplied information. It does not
query GitHub or certify current CI status.

## Diagnose a packaging failure

Failures return a nonzero status and a validated JSON diagnostic on stderr.
Use its `stage` and `code` to identify the failed operation. Messages omit
raw child-process output, local paths and exception details. For example:

```json
{
  "status": "failed",
  "stage": "dependencies",
  "code": "dependency_install_failed",
  "message": "Offline dependency closure is unavailable or inconsistent"
}
```

The final output is reserved only after mock acceptance, archive assembly
and checksum writing succeed. Acceptance and archive failures leave it
available for a retry with the same configuration. An existing final output
is always rejected and preserved.

Valid failed acceptance reports are retained in
`.board-package-failed-*/acceptance.json` beside the requested output
directory. Inspect that report separately; it is not a completed bundle.

## Verify the extracted artifact

Move the archive and its `.sha256` file outside the source checkout.
On Linux, use `sha256sum -c`; on macOS, use `shasum -a 256 -c`:

```sh
shasum -a 256 -c board-acceptance-aarch64-apple-darwin.tar.gz.sha256
tar -xzf board-acceptance-aarch64-apple-darwin.tar.gz
cd board
shasum -a 256 -c SHA256SUMS
cd hosting
node scripts/run-acceptance.ts --bundle --report ../acceptance-rerun.json
```

Explicit bundle mode requires the adjacent `provenance.json` and reads its
source commit and dirty flag. Those fields are caller-supplied source
metadata; the report separately
hashes the runner and built package bytes it actually executes. Compare
both reports and retain the archive checksum with the result.

A passing mock result demonstrates the packaged mount and worker's tested
behavior. Its simulated gateway, NATS/JetStream, SpiceDB, identity provider
and Slack are not runtime evidence for those services. Native gateway
startup, tenant provisioning, persistent restart recovery and live provider
delivery remain separate checks.

## Deploy the native service and application mount

Extract onto the same supported platform. Populate the service environment
through your supervisor or credential manager, using `gateway.env.example`
as a list of required variables. Provision JetStream, SpiceDB relationships
and identity-provider trust using [Run Board for a tenant](./run-for-a-tenant.md).
Use the bundled `config/permissions.zed` schema and `config/caller-acl.json`
template so provisioning matches this archive's gateway source.
Run `bin/board-server` under that supervisor and terminate TLS at ingress.
For a foreground verification from the extracted `board/` directory, load
the environment through your credential manager, then run:

```sh
./bin/board-server
```

Keep that process under the deployment supervisor for regular use. The
gateway starts its native background workers; application-owned SDK
callbacks still require the separate Node worker described below.
Mounts and volumes for NATS credentials and durable service storage belong
to the deployment configuration; they are not embedded in the archive.

The copied `hosting/` acceptance package and its Board dependency stay
private. Place the application under `hosting/`, where it can import
`@trogonai/board-hosting` from the bundled dependency closure. An application
elsewhere can import the extracted
`hosting/node_modules/@trogonai/board-hosting/dist/index.js` entry point.
It must supply its
own verified authentication, principal-scoped gateway credentials, current
grant policy and supervised worker loop, as described in
[Mount the native backend in TypeScript](./protocol-compatibility.md#mount-the-native-backend-in-typescript).
The acceptance runner is a test profile, not a production authentication
implementation.

Use that guide's `runBoardWorker(signal)` loop in your application and add
a shutdown-aware entry point, for example `app/worker-main.ts`:

```ts
import { runBoardWorker } from './board-worker.ts';

const controller = new AbortController();
process.once('SIGTERM', () => controller.abort());
process.once('SIGINT', () => controller.abort());

try {
  await runBoardWorker(controller.signal);
} catch (error) {
  if (!controller.signal.aborted) throw error;
}
```

Configure the supervisor's worker command as `node app/worker-main.ts`,
with the application working directory and its workload credential
references. Restart on unexpected failure. Run the application's HTTP
mount alongside this worker; both use the same registered workload and
native gateway, while end-user requests retain their own principal.

Before calling the deployment verified, retain a separate report for
authenticated native reads and writes, SDK worker delivery, Slack delivery
in each direction, file bytes, retry and restart recovery, and revocation.
Record whether each dependency was live or simulated. Never promote the
mock acceptance result into a live-service claim.
