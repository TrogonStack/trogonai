# Native Darwin on macOS: capabilities and acceptance

This reference covers ARM64 Darwin guests running through Virtualization.framework on Apple Silicon. Use the [operator guide](../../how-to/sandbox/run-a-darwin-worker.md) for configuration.

## Evidence boundary

Historical local acceptance used real Darwin guests and operator-approved assets. Those results establish the workflows listed below for the tested inputs. They do not establish real-guest acceptance of the current integration branch, a released archive, a different guest image or a production deployment. Current branch source and fixture checks are recorded below. Fresh real-guest acceptance of the integrated binaries and final installed-release qualification remain pending.

## Current branch validation

| Check | Result and boundary |
|---|---|
| Native runtime, VM-host and worker Cargo suites | Passed, including the signed worker regression; operator-supplied guest cases remained ignored |
| Native all-target Clippy and Rust formatting | Passed with warnings denied |
| Shared Rust suites | Passed with one test thread; the original parallel PTY allocation failures remain open, so serial success does not establish parallel fixture reliability |
| TypeScript SDK tests and build | Passed |
| CLI tests and type checks | Passed |
| Native Bazel configuration and VM-host smoke tests | Passed without booting a guest |
| Release shell checks and signing/archive fixture | Passed using fixture binaries; actual released native binaries remain unqualified |

These checks establish source, type and fixture behavior. They do not replace real-guest validation of the final image or installed release.

## Implemented with real-guest acceptance

| Capability | Observed acceptance | Limit |
|---|---|---|
| Native execution | Darwin/ARM64 boot, separate stdout/stderr, exits 7 and 125, command timeout and release | Exact image and installed guest agent require qualification |
| Signed public workflow | SDK and CLI creation, commands, binary files, terminal input and cleanup | Does not cover every advertised operation on a final image |
| Signal results | SIGTERM 143 and SIGKILL 137 | No advertised strong command-cancellation guarantee |
| Metal compute | A 64 by 64 matrix calculation matched the expected result | Requires eligible hardware and compatible guest compute support |
| Live workspace | Read-only refusal, writable binary data, ownership and immediate host atomic replacements | Tenant grants required; incompatible with cold capture |
| Restart and settlement | Old VM retirement, old-lease refusal, usage settlement and a fresh mounted lease | Requires retained state and enrolled terminal receipt trust; fresh integrated real-guest validation remains pending |
| Cold disk capture and fork | A direct real-guest runtime fixture restored a captured file marker, preserved independent parent/child writes, and passed busy-command refusal, capture retry, tenant/quota, deletion and replacement-generation controls | Disk-only proof on one Mac; public SDK fork and explicit credential/entropy verification were not covered |
| Host compatibility fence | Original-host restore worked; a different entitled host binary was refused, then original-host restore worked again | Same physical Mac; physical second-host portability remains unverified |
| HTTP preview | Local signed stack served real guest HTTP with authorization and anonymous denial | Production permissions and authorization remain unverified |

Observed process and private-state cleanup applies to the tested workflows. It does not establish exhaustive custody of every possible rapidly detached descendant.

## Implemented with remaining qualification

| Capability | Implementation | Remaining acceptance |
|---|---|---|
| Guest/image placement | Typed Darwin/ARM64 native placement and digest-pinned manifest preflight | Final image and incompatible image refusal through the integrated public workflow |
| Structured files and PTY | Conditional filesystem API, terminal open/input/resize/close | Every advertised file operation and terminal resize on final guest through public interfaces |
| Cold disk snapshots | Capture/restore, tenant custody, quotas, retention and host/input compatibility | Repeat the proved disk behaviors on the final image; explicitly verify fresh identity/entropy, retention expiry and device refusals |
| Deny-all networking | Mandatory isolated control path and deny-only tenant egress | Exact final configuration's guest, host and peer reachability checks |
| Operator delivery | Native worker, VM host and image-tool packaging with macOS entitlement signing | Published download, checksums, extracted installed binaries, signature/entitlement, doctor and real guest workflow |

## Unsupported or deliberately unavailable

| Feature | Behavior |
|---|---|
| Strict cumulative per-VM CPU time | Refused; a supported owned-VM accounting source is unavailable through the current Virtualization.framework implementation |
| Memory snapshots and execution resume | Unavailable; a cold disk restore starts fresh processes |
| Warm pool, product pause/resume and in-place rollback | Not advertised |
| Snapshot with Metal or a live workspace | Refused |
| Tenant egress allowlists, TLS interception and live network-policy updates | Not advertised; tenant egress is deny-only |
| Strong command cancellation, launch cancellation, tenant-requested in-place command restart and graceful stop | Not advertised; worker process restart/recovery is a separate lifecycle path |
| Named processes/readiness, sandbox users and privileged execution | Not advertised |
| Persistent runtime, sandbox groups and browser automation | Not advertised |
| File search/archive/watch, directory transfer and change tracking | Not advertised |
| Secret bindings/substitution, masked files, filesystem policy and output redaction | Not advertised |
| Expose-after-create and evidence streaming | Not advertised |
| Native volume modes | Not advertised; operator-granted live workspace shares are a separate facility |

The worker heartbeat is authoritative for optional files, previews, snapshots and device availability. An implementation existing in source does not enable an unsupported capability.

## Remaining qualification

Before claiming native macOS delivery complete, qualify the integrated branch and exact final guest image, installed host bytes, worker and client together. Preserve failures and distinguish source checks from real guest acceptance.

- Exercise signed SDK/CLI commands, streams, exits, binary files, the complete advertised file matrix and PTY open/input/resize/close.
- Check timeout, lease expiry, disconnect, restart recovery, release, exact owned-state cleanup and public usage settlement.
- Check cold disk capture/fork custody, independence, fresh identity/entropy, compatibility refusal, quotas, retry and deletion; verify Metal/live-mount capture refusal.
- Check deny-all guest/host/peer reachability, preview authorization/expiry/release, mount replacements and Metal computation for the enabled configuration.
- Verify the downloaded archive and extracted checksums, installed signature/entitlement, doctor, operator logs and upgrade workflow.

Physical second-Mac snapshot compatibility is a separate hardware acceptance item. A changed signed executable on one Mac tests a compatibility fence, not migration between physical hosts. Deployed gateway/broker/worker NATS permissions and authorization relations are a separate deployment acceptance item. Neither is established by local stack success.
