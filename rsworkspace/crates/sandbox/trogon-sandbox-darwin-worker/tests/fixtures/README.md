# Build the signed Darwin Wasm conformance utility

Run from the Rust workspace on an Apple Silicon host with the macOS SDK and the first-party Darwin guest builder. Set `GUEST_REPO` to that builder checkout and `GUEST_LIB_DIR` to the `usr/lib` directory from the root filesystem used to pack the selected managed guest. The library directory must contain that guest's `libSystem.B.dylib` and its `libSystem.dylib` link.

```sh
conformance_utils_dir="$(mktemp -d)"
export TROGON_SANDBOX_TEST_DARWIN_CONFORMANCE_UTILS="$conformance_utils_dir/conformance-utils"
(
  source "$GUEST_REPO/scripts/common.sh"
  sdk="$(xcrun --sdk macosx --show-sdk-path)"
  build_guest_tool "$sdk" "$GUEST_LIB_DIR" \
    crates/sandbox/trogon-sandbox-darwin-worker/tests/fixtures/conformance_utils.c \
    "$TROGON_SANDBOX_TEST_DARWIN_CONFORMANCE_UTILS" -Wall -Wextra -Werror
)
otool -L "$TROGON_SANDBOX_TEST_DARWIN_CONFORMANCE_UTILS"
nm -u "$TROGON_SANDBOX_TEST_DARWIN_CONFORMANCE_UTILS"
shasum -a 256 "$GUEST_LIB_DIR/libSystem.B.dylib" "$TROGON_SANDBOX_TEST_DARWIN_CONFORMANCE_UTILS"
```

Record the source, compiler version, deployment target, imported symbols and executable hash with the acceptance inputs. The first-party guest requires the guest builder's Mach-O layout. The signed Darwin Wasm harness validates the executable before starting services, uploads it with mode 0755 after each conformance grant, and verifies byte readback. Native Darwin conformance keeps the default `echo`, `false`, `pwd`, `printenv`, `cat` and `sleep` commands.

`conformance-utils` copies exact bytes through `cat` and waits with `nanosleep`. Run the signed suite on the pinned guest to verify executable upload, environment and directory handling, exact bytes, closed stdin, timeout, signals and cleanup.
