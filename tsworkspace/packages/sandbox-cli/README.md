# @trogonai/sandbox-cli

Command-line interface for trogon-sandbox-ws-gateway, built on `@trogonai/sandbox-ws-client`. Binaries: `sandbox` and `sbx` (identical, `sbx` is just a short alias).

## Install

From `tsworkspace/`, install the workspace and build the client and the CLI:

```sh
pnpm install
pnpm --filter @trogonai/sandbox-ws-client build
pnpm --filter @trogonai/sandbox-cli build
```

Then run it directly from `packages/sandbox-cli`:

```sh
node dist/main.js --help
```

Or link `sandbox`/`sbx` onto your `PATH` however your package manager supports (e.g. `pnpm link --global`).

## Getting started

```sh
sandbox login --gateway-http https://gateway.example.com --gateway-ws wss://gateway.example.com --api-key <key> --tenant my-tenant
sandbox create --image docker.io/library/alpine:latest
sandbox list
sandbox exec <lease-id> -- echo hello
sandbox stop <lease-id>
```

Config is stored per-profile at `$XDG_CONFIG_HOME/trogon-sandbox/config.json` (or `~/.config/trogon-sandbox/config.json`), file mode `600`. Use `--profile <name>` to manage multiple gateways/tenants side by side. Any of `--gateway-http`, `--gateway-ws`, `--api-key`, `--tenant` can be passed on any command to override the stored profile for that single invocation.

Set `"apiKeyFromEnvironment": true` in a profile to obtain its key from the `SANDBOX_API_KEY` environment variable. This is useful for a server that injects the key when it starts the CLI.

## Virtax leases

Choose the OCI image configured on your worker. A Virtax lease is ephemeral and starts with networking disabled. The following example assumes a worker configured for nginx:alpine with at least one CPU and 512 MiB of memory.

```sh
sandbox run --provider virtax --image docker.io/library/nginx:alpine --vcpus 1 --memory-mib 512 -- /bin/echo hello
```

Both `create` and `run` accept `--env KEY=value`, `--working-dir /absolute/path`, whole `--vcpus`, and `--memory-mib`. Set the image user with `create --user` or `run --lease-user`. On `run` and `exec`, `--user` selects the command user. Use foreground commands with buffered output.

For a tenant allowed native passthrough, add `--virtax-options <file>`. The file contains the inner `native.virtax` object, up to 512 KiB. For example, this starts the image with a custom command and tags the VM.

```json
{
  "command": ["/bin/sleep"],
  "args": ["240"],
  "stop_signal": "TERM",
  "when_it_ends": "stop",
  "tags": ["dev"]
}
```

The object also accepts machine `name`, `labels`, disk `disk_name`, `disk_labels`, `disk_tags`, growth limits `most_cpus` and `most_memory_mib`, and a worker-approved `profile`. Names here are Virtax metadata. Omit the broker's `--name` flag. A profile with network interfaces requires explicit `--network-policy allow-all`. The worker verifies the profile grant for your tenant.

To use `suspend`, opt into memory capture with `sandbox create --provider virtax --allow-suspend --image docker.io/library/nginx:alpine`. Captured memory may contain sensitive data. This option conflicts with `--no-snapshots`. Pause and resume work without capture permission.

Use `sandbox copy` for whole files. Use `sandbox fs workspace-op` for structured operations without guest utilities. With `LEASE_ID` set to the result of `create`, the following lists files, pauses and resumes the VM, hibernates it with memory preserved, wakes it and deletes the lease.

```sh
printf '%s\n' '{"op":"list","path":"."}' | sandbox fs workspace-op "$LEASE_ID"
sandbox pause "$LEASE_ID" --max-seconds 300
sandbox resume "$LEASE_ID"
sandbox suspend "$LEASE_ID" --level memory --max-seconds 600
sandbox wake "$LEASE_ID"
sandbox remove "$LEASE_ID"
```

Virtax accepts list, stat, read, checksum, remove, rename, mkdir with `parents: true`, and whole-file write with `offset: 0`, `truncate: true`, `create_parents: true` and base64 `data`. File operations use the configured VM user. Omit `--user` on copies.

## Command reference

Leases are the unit of identity: there is no separate sandbox name and no account, scope or project layer. A lease id plus a tenant and a bearer API key identify everything.

| Command                                                     | Notes                                                                                                                                                                             |
| ----------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `sandbox login`                                             | No prompts, no OAuth; writes a named profile with gateway URLs + bearer API key + tenant.                                                                                         |
| `sandbox logout`                                            | Removes one profile from the config file.                                                                                                                                         |
| `sandbox status`                                            | Checks gateway connectivity and reports provider worker heartbeats without listing or changing sandbox resources.                                                                 |
| `sandbox describe`                                          | Reports what the connected workers of each provider offer, without creating resources.                                                                                            |
| `sandbox list` / `ls`                                       | Table of live leases via `listLeases()`.                                                                                                                                          |
| `sandbox create`                                            | Creates a lease from an OCI image ref; no persistent "sandbox name" identity beyond the lease id (an optional `--name` tag is supported by the wire protocol and passed through). |
| `sandbox fork <lease-id>`                                   | Forks an existing lease into a new one.                                                                                                                                           |
| `sandbox run`                                               | Create a lease and run a command. Attempts to delete Virtax leases or stop other leases even on failure.                                                                          |
| `sandbox pause <lease-id>` / `resume <lease-id>`            | Freeze a lease in place or resume it. Set `--max-seconds` on pause to limit retention.                                                                                            |
| `sandbox suspend <lease-id>` / `wake <lease-id>`            | Suspend or wake a lease. Suspend accepts `--level auto`, `memory` or `disk` and `--max-seconds`.                                                                                  |
| `sandbox exec <lease-id> -- <cmd>`                          | Runs a command in an existing lease; `--detached` mirrors backgrounding.                                                                                                          |
| `sandbox connect <lease-id>`                                | Delegates entirely to the local `ssh` binary against trogon-sandbox-ssh-gateway; see Limitations.                                                                                 |
| `sandbox copy <src> <dst>` / `cp`                           | Docker-style `<lease-id>:/path` remote syntax, one direction at a time.                                                                                                           |
| `sandbox stop <lease-id>`                                   | Stops a lease (worker released, lease record kept).                                                                                                                               |
| `sandbox remove <lease-id>` / `rm`                          | Deletes a lease entirely.                                                                                                                                                         |
| `sandbox config get\|set <key>`                             | Operates on the active profile's `tenant`, `gatewayHttp`, `gatewayWs`, `sshGateway`.                                                                                              |
| `sandbox kill <lease-id> <exec-id>`                         | Sends a Unix signal to a running command.                                                                                                                                         |
| `sandbox logs <lease-id> <exec-id>`                         | Post-hoc by default; `--follow` live-tails the evidence stream, see Limitations.                                                                                                  |
| `sandbox domain <lease-id> <port>`                          | Resolves a reachable `host:port` endpoint for a port exposed by a lease.                                                                                                          |
| `sandbox get <name>`                                        | Looks up a lease by its tenant-scoped `--name`.                                                                                                                                   |
| `sandbox drives list\|create\|delete`                       | `create` best-effort falls back to a lookup-by-name if the create call fails; see Limitations.                                                                                    |
| `sandbox snapshots list\|get\|tree`                         | `tree` ancestry may be flat; see Limitations.                                                                                                                                     |
| `sandbox tags list\|set\|delete\|history`                   | Lists, sets, deletes, and audits named snapshot tags exposed by this backend.                                                                                                     |
| `sandbox sessions list`                                     | Straight alias over `listLeases()`; see Limitations.                                                                                                                              |
| `sandbox user create` / `sandbox group create\|add\|remove` | Per-sandbox Linux user/group management specific to this backend.                                                                                                                 |
| `sandbox fs stat\|ls\|exists\|rm\|mkdir\|cp\|mv\|chmod`     | `run_command` sugar shelling out to coreutils, mirroring the SDK's `FileSystem` class; not a dedicated wire verb.                                                                 |

Not offered, with reasons:

- No account, project or scope flags: there is no hierarchy above a tenant, so `--tenant` plus `--api-key` cover the same ground.
- No atomic get-or-create for drives: the wire protocol has no such call; see Limitations for what `sandbox drives create` does instead.

## Check the gateway and worker presence

```sh
sandbox --profile default --json status
```

The versioned JSON receipt contains `version`, `connection`, and provider entries with
`kind` and `live_workers`. A connected gateway with no worker heartbeats still returns
success. Worker counts report presence from recent heartbeats, not available capacity
or proof that provisioning succeeds. Configuration, connection, and unsupported-protocol
failures return a safe receipt and a nonzero exit code without raw server diagnostics.

## Describe what is available

```sh
sandbox --profile default --json describe
```

`describe` lists every provider with at least one live worker, so a client can present
the choices without a built-in provider list.

```json
{
  "version": 1,
  "connection": "connected",
  "offerings": [
    {
      "provider": "local_docker",
      "live_workers": 1,
      "display_name": "Local Docker",
      "isolation_tier": "container",
      "image": { "kinds": ["container"], "default": "alpine:3.20" },
      "network": { "deny_all": true, "enforcement": "best_effort" },
      "limits": { "max_lifetime_seconds": null },
      "actions": {
        "shell": true,
        "files": true,
        "terminal": true,
        "pause": true,
        "snapshot": false,
        "expose_ports": true
      },
      "create_spec": {
        "image": { "kind": "registry", "reference": { "registry": "", "repository": "alpine", "tag": "3.20" } },
        "cpu_seconds": 3600,
        "memory_mib": 512,
        "boot_mode": "bare"
      }
    }
  ]
}
```

A lease request can name a provider but not a worker, so each value holds for every live
worker of that provider. [Sandbox offerings](../../../docs/reference/sandbox/sandbox-offerings.md)
defines each field and action.

A missing action means `false`. Consumers ignore unknown fields, actions and enum values,
and reject only a different `version`. A connected gateway exits zero. Any other
`connection` value (`configuration-error`, `unreachable` or `unsupported`, which includes
a gateway too old to report offerings) exits nonzero with empty `offerings`. A gateway
that has just started knows only the workers whose heartbeats it has received.

## Limitations

- **`sandbox exec <lease-id> --stdio -- <cmd> [args...]`** sends local stdin and EOF to an existing lease and writes raw guest stdout and stderr to their corresponding local streams. It requires a worker that supports interactive stdin and streamed command output, plus a broker with retained command logs. `--timeout` sets the guest command deadline in seconds and defaults to `3600` for this mode. The wrapper returns the guest exit status on completion and confirms command cleanup when interrupted. It leaves the lease active.
- **`sandbox exec <lease-id> --stdio --exit-receipt <file> -- <cmd> [args...]`** also creates a local JSON file containing `exit_code` after the guest exits and both streams finish. The destination must be new. Transport failures and interrupts do not produce a receipt.
- **`sandbox fs workspace-op <lease-id>`** reads a structured list, stat, read, write, checksum, mkdir, rename, remove, or search operation from stdin and prints a JSON reply. Paths are relative to the lease's workspace. A read returns up to 256 KiB and a write accepts up to 512 KiB.
- **Logs are post-hoc by default; `--follow` requires the execution to have been started with `--stream`.** Without `--follow`, `sandbox logs` and non-detached `sandbox exec` poll `pollCommand`/`runCommand` until the command finishes, then print the two buffered stdout/stderr chunks captured at completion (this mirrors `CommandFinished.logs()`/`Command.logs()` in `@trogonai/sandbox-ws-client`, which document the same limitation). `sandbox logs --follow` reads the lease's evidence stream directly and filters it for the given execution id's chunks, but chunks only ever land on that stream if the execution was started with `sandbox exec --stream` (wire `stream_output: true`); for a non-streamed execution, `--follow` silently shows nothing until the post-hoc completion output prints, which is expected, not an error. There is no wire call to retroactively ask whether a given execution id was started with streaming, so `--follow` cannot detect this in advance.
- **`sandbox connect` delegates to the local `ssh` binary.** There is no TTY support in the WS protocol itself. This command builds `ssh -p <port> <lease-id>@gw@<host>` (per trogon-sandbox-ssh-gateway's `parse_lease_user` convention: everything before the first `@` in the SSH username is the lease id) and execs it with inherited stdio if `ssh` is resolvable on `PATH`, or prints the command for you to run manually otherwise. There is no SSO or passwordless flow: the bearer API key must be typed or pasted as the SSH password when prompted. The gateway host has no compiled-in default (`GatewayConfig`'s bind address is operator-configured), so `--ssh-gateway <host[:port]>` or the `sshGateway` config key is required.
- **`sandbox drives create` has no guaranteed get-or-create semantics.** `@trogonai/sandbox-ws-client`'s `wire.ts` (`CreateDriveResponse`) and `errors.ts` (`SandboxWsError` and its subclasses `LeaseDeniedError`/`TenantMismatchError`/`TimeoutError`/`TransportError`) have no dedicated "drive already exists" error code or response variant. On any failure from `createDrive`, this command falls back to `listDrives()` and looks for a drive with the requested name; if found, it reports success instead of the original error. This is a heuristic, not a guarantee: a transient failure that isn't actually an "already exists" case will also match this fallback path if a same-named drive happens to already exist for an unrelated reason.
- **`sandbox snapshots tree` ancestry may be flat.** The wire response (`SnapshotTreeResponse.nodes`) supports multi-node ancestry, but until the backend/builder side actually constructs parent chains, a given digest may only ever resolve to a single node with no `parent`.
- **`sandbox sessions list` is a straight alias, not a distinct concept.** This backend has no sessions abstraction separate from leases; `sessions list` just calls the same `listLeases()` as `sandbox list`, for callers expecting a `sessions` verb.
- Except for `workspace-op`, `sandbox fs` subcommands run utilities such as `ls` and `mkdir` inside the guest. The image must provide them.
- Port exposure with `--port` requires a provider that supports it. Virtax leases cannot publish ports.
- **There are no project or scope flags.** Leases plus `--tenant` and `--api-key` (a bearer key) are the full identity model; there is no separate project or team layer to select between.
