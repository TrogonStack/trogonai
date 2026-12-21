---
name: sandbox-provider-integration
description: Use when adding, extending, upgrading or reviewing a sandbox backend, its worker or its provider-specific SDK and CLI options. Inventory upstream operations and configuration, verify safe routing, and exercise the real backend before claiming coverage.
---

# Integrate a sandbox provider

## Establish the contract

Pin the provider release and collect its actual RPC or OpenAPI definitions,
CLI subcommand help and installer or server configuration. Inspect the SDK
and wire schema for differences, including streaming methods. A quickstart
usually covers only create, run and delete.

Build a coverage table grouped by service. Record each upstream operation
and configuration key, where callers set it, defaults and bounds, who may
use it, and the test that exercises it. Include environment variables,
credentials, nested options, mutually exclusive forms and values set by
the worker. Classify omissions with a concrete reason. Compare the inventory
to the previous pinned release on upgrades.

Prefer an executable inventory check that compares names, input and output
schemas and streaming modes with upstream descriptors. Exercise the request
encoder and response decoder. Counting methods alone misses substitutions.
See the Virtax control crate's `src/tests.rs` for a transport-level example.

## Trace each path

- Trace a nondefault value from SDK, CLI and MCP through the WebSocket
  gateway, contract serialization, broker admission, placement, signed
  dispatch and worker validation to an observed backend effect. Check the
  emitted SDK package and generated help. Verify discovery and defaults
  never send an implicit lease to an opt-in provider.
- Cover image, CPU, memory, storage, workspace, user, environment, cwd,
  entrypoint, networking, ingress, secret references, placement, native
  options, tags, TTL and retention. Test omitted, explicitly false, invalid,
  conflicting and over-limit values. Refuse unknown fields before allocation.
- Check foreground and detached execution, stdin, PTY, streaming, output
  limits and redaction, cancellation, file and directory operations,
  pause, resume, suspend, wake, snapshot, restore, migration and cleanup.
  Advertise a capability only when the sandbox contract's semantics hold.
  Check conformance and broker inference against the actual heartbeat.
- Keep operator credentials and cluster administration outside the tenant
  protocol. Bind external resources to tenant grants. Fence every operation
  by tenant, worker, lease, attempt and epoch. Test wrong and stale identities,
  argument boundaries, host paths and cross-tenant resource references.
- Verify retries, duplicate delivery, timeout, lost create reply, partial
  creation, restart recovery and cleanup failure. Track each allocated ID
  durably. Confirm dependent resources disappear in order and capacity
  returns only after confirmed cleanup.

## Prove and publish the scope

Run focused worker, broker, gateway, MCP and client tests. Regenerate the
sandbox capability matrix. Check workspace and Bazel lockfiles, packaging,
container and deployment paths, operator configuration, docs and CI filters.
Run the repository checks for the affected stacks.

Use a disposable real backend where possible. Drive the public client
through the gateway and broker, exercise nondefault settings, verify
guest state and an intentional failure, then release and independently
check backend lists, exact IDs, receipts and usage. Stop temporary services.
Keep credentials out of logs and fixtures.

Report tenant operations, operator operations and unsupported semantics
separately. Distinguish schema checks, simulated transports, real local
execution and deployed ingress verification. Record the tested release,
configuration, cleanup evidence and remaining gaps. A CLI parser check
cannot establish a successful backend call.
