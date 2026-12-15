# Build native Darwin qualification probes

Run from the Rust workspace directory on an Apple Silicon host with the macOS SDK installed:

```sh
native_probe_output="$(mktemp -d)"
xcrun --sdk macosx clang -arch arm64 -mmacosx-version-min=11.0 -O2 -Wall -Wextra -Werror \
  crates/sandbox/trogon-sandbox-darwin-runtime/tests/fixtures/terminal_window_size.c \
  -o "$native_probe_output/pty-window-size"
xcrun --sdk macosx clang -arch arm64 -mmacosx-version-min=11.0 -O2 -Wall -Wextra -Werror \
  crates/sandbox/trogon-sandbox-darwin-runtime/tests/fixtures/cold_boot_identity.c \
  -o "$native_probe_output/cold-boot-identity"
for native_probe in pty-window-size cold-boot-identity; do
  codesign --force --sign - "$native_probe_output/$native_probe"
  codesign --verify --strict "$native_probe_output/$native_probe"
  shasum -a 256 "$native_probe_output/$native_probe"
done
```

Record the source, compiler version, deployment target, signature verification and final executable hashes with the acceptance inputs before a guest run. Upload the executable through the lease file API with executable permissions and verify its byte readback.

`pty-window-size` reads `TIOCGWINSZ` from standard input. Run it attached to the public terminal after resize and compare the reported rows and columns with the requested dimensions. It refuses a non-terminal input and empty dimensions.

`cold-boot-identity` reads `kern.bootsessionuuid` through `sysctlbyname`. With a single `getentropy` argument it writes sixty-four OS random bytes to standard output for cold freshness comparisons on guests that lack `dd`. The cold runtime test takes its host path from `TROGON_DARWIN_BOOT_IDENTITY_PROBE`, uploads it into the parent before capture, and compares parent and restored-child identities and samples only in memory. On minimal Wasm Bash guests the same test uses shell builtins instead of `cat`, a busy loop stopped under explicit control instead of `sleep`, and the probe's `getentropy` mode instead of `/dev/urandom`. The qualification controller must pin the supplied executable. Keep boot identities, random samples and private credential bytes out of test output and retained evidence. Distinct samples do not establish entropy quality.

The ignored `operator_guest_cold_snapshot_retention` test uses its own `TROGON_DARWIN_RETENTION_MANIFEST`, with retention of exactly thirty seconds and a count-one snapshot quota. Keep this profile separate from live mount and Metal qualification.

## Build first-party Darwin Wasm probes

Use the first-party guest builder to link the preview listener and cold boot identity probe against the guest's libSystem. Set `GUEST_REPO` and `GUEST_LIB_DIR` as described in the [signed conformance fixture guide](../../../trogon-sandbox-darwin-worker/tests/fixtures/README.md). Run from the Rust workspace.

```sh
wasm_probe_dir="$(mktemp -d)"
(
  source "$GUEST_REPO/scripts/common.sh"
  sdk="$(xcrun --sdk macosx --show-sdk-path)"
  probe_src=crates/sandbox/trogon-sandbox-darwin-runtime/tests/fixtures
  build_guest_tool "$sdk" "$GUEST_LIB_DIR" "$probe_src/network_listener.c" \
    "$wasm_probe_dir/network-listener" -Wall -Wextra -Werror
  build_guest_tool "$sdk" "$GUEST_LIB_DIR" "$probe_src/cold_boot_identity.c" \
    "$wasm_probe_dir/cold-boot-identity" -Wall -Wextra -Werror
)
export TROGON_DARWIN_NETWORK_LISTENER="$wasm_probe_dir/network-listener"
export TROGON_DARWIN_BOOT_IDENTITY_PROBE="$wasm_probe_dir/cold-boot-identity"
shasum -a 256 "$GUEST_LIB_DIR/libSystem.B.dylib" "$TROGON_DARWIN_NETWORK_LISTENER" "$TROGON_DARWIN_BOOT_IDENTITY_PROBE"
```

Record these hashes with the selected managed guest. Run the signed preview and cold snapshot tests with their respective probes to verify guest upload, execution, and lease cleanup.

## Verify authenticated RAM clones

Set `TROGON_DARWIN_MANIFEST` to the managed Wasm manifest with a private `ram_template` and set `TROGON_DARWIN_BOOT_IDENTITY_PROBE` to the guest-linked executable built above. Run from the Rust workspace.

```sh
cargo test -p trogon-sandbox-darwin-runtime --test cold_fork operator_authenticated_ram_clones -- --ignored --exact
```

The test keeps both leases alive, checks independent mTLS credentials and random samples, verifies that sibling lease IDs are refused and checks file isolation. It stops one guest before reading from the survivor and checks that release removes the control records. The template shares kernel boot state, so this test makes no assertion about distinct cold boot UUIDs.
