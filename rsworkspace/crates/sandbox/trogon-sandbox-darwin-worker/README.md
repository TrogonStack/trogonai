# Native Darwin worker

The `trogon-sandbox-darwin-worker` executable connects the broker to native ARM64 Darwin guests on Apple Silicon. It requires verified signed dispatches, advertises the configured image's capabilities, and uses a persistent private state directory for lease ownership and recovery.

Guest control uses lease-specific mutual TLS. File operations, previews and cold disk snapshots are conditional on the image manifest. Enrolled worker terminal receipt keys support broker reconciliation after autonomous teardown. Tenant egress is deny-only; strict cumulative per-VM CPU-time enforcement is unavailable.

See the [native macOS operator guide](../../../../docs/how-to/sandbox/run-a-darwin-worker.md) for manifest, trust, NATS and lifecycle setup, and the [capability and acceptance reference](../../../../docs/reference/sandbox/native-darwin-macos.md) for historical real-guest results and remaining integrated-image/release validation.
