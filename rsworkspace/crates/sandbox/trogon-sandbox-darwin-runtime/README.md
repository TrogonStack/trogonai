# Native Darwin runtime

Runtime and image-manifest support for ARM64 Darwin guests on Apple Silicon through Virtualization.framework. The runtime verifies pinned inputs, authenticates guest control, owns private lease state and manages eligible cold disk snapshots.

The `trogon-sandbox-darwin-image` executable creates a manifest from operator-approved host, kernel, initrd and disk inputs. Optional features include structured files, HTTP previews, tenant-granted workspace shares, Metal and cold snapshot quotas/retention.

Cold restore starts a new boot with fresh credentials and processes. Memory restore and strict cumulative per-VM CPU-time enforcement are unavailable. Snapshots exclude Metal and live workspace mounts.

See the [native macOS operator guide](../../../../docs/how-to/sandbox/run-a-darwin-worker.md) and [capability and acceptance reference](../../../../docs/reference/sandbox/native-darwin-macos.md). Historical local real-guest acceptance does not qualify a different image, current integration branch or final release archive.
