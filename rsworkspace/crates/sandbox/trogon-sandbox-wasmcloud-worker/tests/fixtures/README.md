# Test fixtures

The Wasm guests these tests use are built from source (`trogon-sandbox-wasmcloud-guest-*`) by
`mise run sandbox:wasmcloud-runner` into `rsworkspace/target/components/sandbox-wasmcloud`, next to
the runner and stdio components they are composed with. No compiled component is checked in.

## `washlet_*.json`

Wire payloads from a wash host, with host identity replaced by placeholders (`00000000-0000-4000-8000-000000000001`,
`example-host`). Keep any new capture generic in the same way.
