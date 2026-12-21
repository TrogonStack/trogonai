# Operate a Virtax cluster

Use `trogon-sandbox-virtax-control` from an operator workstation. It connects
directly to Virtax with your identity. It bypasses broker admission, quotas
and lease cleanup. Use the [sandbox worker](./virtax-worker.md) for tenant
workloads. Avoid modifying resources held by active leases.

## Find a method

Build from the repository root. Listing and describing methods work offline.

```sh
cargo build --locked --manifest-path rsworkspace/Cargo.toml -p trogon-sandbox-virtax-control
ctl=rsworkspace/target/debug/trogon-sandbox-virtax-control
"$ctl" list
"$ctl" describe Machine.Create
"$ctl" describe Inside.Exec
```

The inventory comes from the Virtax 0.1.12 control descriptors. It covers
all 151 RPCs in 21 services. Each description includes message definitions,
nested fields, enums, maps, oneof groups and request and response streaming
modes. Use the version that matches your cluster.

## Call the API

Set `VIRTAX_API` to an HTTPS DNS origin, for example `https://api.example.com`.
Inject `VIRTAX_API_KEY` from your secret manager. For a disposable control node
on the same host, the literal `127.0.0.1` selects plaintext loopback port 7400.
Use a dedicated development key there. Use `--anonymous` only for methods
that accept unauthenticated requests.

```sh
printf '{}' | "$ctl" call Cluster.Version
printf '{}' | "$ctl" call Machine.List
printf '%s\n' '{"matching":{"tags":["build"]}}' | "$ctl" call Disk.List
```

Supply one protobuf JSON document on stdin for unary and server-streaming
calls. For client and bidirectional streams, send one JSON document per
line and close stdin when finished. Each input document can be up to 8 MiB.
Encode bytes in base64 and use decimal strings for 64-bit integers. Each
reply is a single JSON line. Protect stdout when a response contains
credentials or guest data. Unknown fields, malformed messages and trailing
documents on unary input fail validation.

For example, send a command and close its input on a disposable guest.
Replace the machine ID with one you operate.

```sh
"$ctl" call Inside.Exec <<'JSON'
{"start":{"machine":"mch_1","exec":{"command":["uname","-s"]}}}
{"typed":{"end":true}}
JSON
```

The deadline covers stdin, connection and all replies. It defaults to
60 seconds. Set `--timeout-seconds` from 1 to 86400 for longer streams.
After a timeout or transport failure, check resource state before repeating
a mutation. The client does not retry it.

Rust callers can use `Control::connect`, `method`, `parse` and `Control::call`.
For HTTPS, `Control::services()` also provides the generated typed clients.

## Use native CLI and installer configuration

Install the matching `vx` and `virtax-install` on your PATH or set
`TROGON_SANDBOX_VIRTAX_VX_PATH` and `VIRTAX_INSTALL_PATH`. Pass native flags
after `--`. The operator tool preserves arguments, stdin, terminal behavior,
environment and exit status.

```sh
"$ctl" vx -- machine create --help
"$ctl" vx -- machine fs --help
"$ctl" install -- init cluster.toml
```

Edit the generated TOML with your release, cluster, identity, address ranges,
control nodes, worker storage and ingress configuration. The native installer
reads the original file, including provider-specific options. Keep the
installer state directory outside source control. Even a dry run initializes
local state and can create credentials.

```sh
"$ctl" install -- up cluster.toml --dry-run
```

After reviewing the rendered configuration, operators authorized to change
the cluster can run the same command without `--dry-run`. This contacts the
configured hosts over SSH and may drain or remove workers.
