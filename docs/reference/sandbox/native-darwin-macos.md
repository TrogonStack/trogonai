---
pageClass: sandbox-darwin-reference wide-page
aside: false
---

<script setup>
import SandboxDarwinShowcase from '../../.vitepress/theme/SandboxDarwinShowcase.vue'
</script>

# Native Darwin on macOS: capabilities and acceptance

This reference covers ARM64 Darwin guests running through Virtualization.framework on Apple Silicon. Use the [operator guide](../../how-to/sandbox/run-a-darwin-worker.md) for configuration.

## Explore the guest workflow

Step through a native CLI run and see how a configured Apple Silicon worker
isolates guests, shares files, forks disks, and grants preview access.

<SandboxDarwinShowcase />

## Evidence boundary

Local qualification on 2026-12-01 used host executables extracted from the candidate archive and a guest image updated with the matching guest agent. The requested direct runtime and public broker/SDK workflows below passed for those exact inputs. These results cover the advertised native capabilities exercised by these cases.

These local results do not qualify a different image, a published download, a physical second Mac or a production deployment.

## Current installed-candidate runtime validation

| Direct runtime case | Observed result |
|---|---|
| Guest round trip | Darwin/ARM64 boot, separate stdout/stderr, exits 7 and 125, binary file round trip, command timeout and release cleanup passed |
| Deny-all networking | Guest isolation from host and native peer listeners passed |
| Application preview | Guest loopback HTTP preview and undeclared-port refusal passed through the runtime control interface |
| Metal compute | The known-answer matrix computation passed on eligible hardware |
| Cold disk capture and fork | Captured bytes, parent/child independence, distinct kernel boots, entropy samples and per-lease mTLS credentials passed, together with busy-command refusal, tenant/quota, deletion and replacement-generation controls |
| Cold snapshot retention | Expiry refused new restores, reclaimed capture quota and preserved an already-running child's bytes |

Each case completed with owned host processes absent, guest temporary state empty and pinned inputs unchanged. Public broker/SDK results are listed separately below.

## Current public workflow validation

| Public workflow | Result |
|---|---|
| Signed SDK and CLI | Passed commands, separate streams, exits including SIGTERM 143/SIGKILL 137, binary files, advertised file operations, symlink/readlink behavior, concurrent PTYs, observed resize, close completion and released inventory |
| Live workspace grants | Passed read-only write/escalation refusal, writable binary data, ownership, live host atomic replacements and outside-prefix refusal |
| Cold capture, restore, fork and deletion | Passed native capture, restore/fork independence, fork idempotence, reference deletion/refusal, surviving children and quota reclamation |
| Preview authorization, expiry and release | Passed exact guest HTTP bytes, endpoint/port/path controls, expiry and release; accepted by the evidence review described below |
| Disconnect and expiry settlement | Passed automatic cleanup after disconnect/expiry and active/live usage settlement from zero to one and back to zero, before manual cleanup |
| Worker restart and settlement | Passed old-lease refusal, automatic quota/usage settlement, a fresh mounted lease preserving bytes and final disposal |
| Snapshot device guards | Passed CPU-only capture/delete controls and capture refusal while Metal and live-mounted files remained usable |

Completed public runs also passed exact NATS role denials and broker authorization controls, with owned cleanup and pinned inputs verified. Deployment permissions and TLS require separate acceptance.

Preview acceptance was reviewed from the completed probe, its inner receipt and cleanup records. Its original outer receipt remains failed because the controller expected unrelated SDK markers; a separate offline review accepted the preview evidence.

Metal capture reports `unsupported`. Live-mounted capture currently returns `lease_denied` / `checkpoint_running_failed` with `outcomeUnknown: false`.

## Current branch validation

| Check | Result and boundary |
|---|---|
| Native runtime, VM-host and worker Cargo suites | Passed; the direct real-guest cases above ran separately against final installed inputs |
| Native all-target Clippy, affected-package Dylint and Rust formatting | Passed with warnings denied |
| Shared Rust suites | Serial suites and the current default-parallel terminal suite (22 tests) passed; the historical `UnknownErrno` PTY allocation failures remain unexplained |
| TypeScript SDK tests and build | Passed |
| CLI tests and type checks | Passed |
| Native Bazel configuration and VM-host smoke tests | Passed without booting a guest |
| Local candidate packaging | Archive/extracted checksums, signatures, VM-host entitlement and doctor checks passed; published download and upgrade qualification remain pending |
| Local NATS role and broker authorization fixture | Exact role controls and authenticated, anonymous-denial and ungranted-tenant checks passed without a guest; deployed permissions and TLS remain unqualified |

These source and fixture checks complement the real-guest cases above. Deployment acceptance requires its own checks.

## Host compatibility boundary

An earlier same-Mac check restored on the original host, refused a different entitled host executable, then restored on the original host again. This proves a compatibility fence for those inputs. Physical second-Mac snapshot portability remains unverified.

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

Direct file reads and writes require regular-file paths and refuse user-created symlink traversal, including symlinked parent directories. Symlink and readlink operations work with link metadata when those operations are advertised.

The worker heartbeat is authoritative for optional files, previews, snapshots and device availability. An implementation existing in source does not enable an unsupported capability.

## Remaining qualification

The requested local qualification is complete for the tested candidate. Separate acceptance remains for:

- Published downloads and upgrades, including downloaded/extracted checksums and installed signatures/entitlements.
- Deployed gateway/broker/worker NATS permissions, authorization relations and TLS.
- Snapshot portability to a physical second Mac.

A different image, host executable or device/mount configuration needs its own qualified inputs. Trusted services used shared request/reply inboxes; per-service inbox isolation was not established.

<style scoped>
:global(.sandbox-darwin-reference .vp-doc table) {
  overflow-wrap: anywhere;
}
</style>
