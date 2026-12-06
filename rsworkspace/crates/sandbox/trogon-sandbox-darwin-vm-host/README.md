# Native Darwin VM host

The `trogon-sandbox-darwin-vm-host` executable runs ARM64 Darwin guests on Apple Silicon using Virtualization.framework. It owns the VM, private writable disk, credential device and isolated control network. Optional devices provide Metal compute and tenant-authorized VirtIO-FS workspace sharing.

Sign the installed host with `virtualization.entitlements` after its final binary transformation, then pin those bytes in the image manifest. `--doctor` reports host availability and device support; it does not prove that a guest image boots. Cold disk capture does not save VM memory.

See the [native macOS operator guide](../../../../docs/how-to/sandbox/run-a-darwin-worker.md) for signing and deployment, and the [capability and acceptance reference](../../../../docs/reference/sandbox/native-darwin-macos.md) for retained limits and final-artifact qualification.
