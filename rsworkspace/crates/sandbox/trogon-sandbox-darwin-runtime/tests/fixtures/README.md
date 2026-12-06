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

`cold-boot-identity` reads `kern.bootsessionuuid` through `sysctlbyname`. The cold runtime test takes its host path from `TROGON_DARWIN_BOOT_IDENTITY_PROBE`, uploads it into the parent before capture, and compares parent and restored-child identities only in memory. The qualification controller must pin the supplied executable. Keep boot identities, random samples and private credential bytes out of test output and retained evidence. Distinct samples do not establish entropy quality.

The ignored `operator_guest_cold_snapshot_retention` test uses its own `TROGON_DARWIN_RETENTION_MANIFEST`, with retention at most thirty seconds and a count-one snapshot quota. Keep this profile separate from live mount and Metal qualification.
