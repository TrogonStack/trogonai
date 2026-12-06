# Validate a release

Use the [release contract](/reference/harness/release) to identify the supported
platforms, artifact names, release origin, and installation behavior. Local
fixture tests establish those contracts; complete the live checks below before
claiming distribution acceptance.

## Signing and installation

- [ ] Verify platform-native signing on the actual release artifacts: Apple
  notarization on macOS and the chosen distribution signature on Linux.
- [ ] Install the signed artifacts on a clean machine for each supported
  platform being released and verify that the installed executable starts.

Inspecting a binary on the build host is a starting check. It does not establish
notarization or installation on a clean machine.

## Upgrade and rollback

These checks require compatible Rust release artifacts to be published.

- [ ] Verify that the configured release origin serves the intended build.
- [ ] Exercise upgrade and rollback with real artifacts in an isolated
  installation.
- [ ] Exercise a failed or cancelled install and verify that the previous
  executable remains usable.
- [ ] Confirm that sessions and settings survive successful, failed, and
  cancelled installation attempts.

Run `trogonai-agent upgrade` against the isolated installation. Keep its profile separate
from an existing personal installation.

## Record acceptance

For each completed check, retain the artifact version and digest, platform,
reproducible procedure, expected result, actual result, and limitations with the
release evidence. Leave checks pending when credentials, a platform, or published
artifacts are unavailable.

External host acceptance is separate: see the
[non-Rust embedding prerequisite](/reference/harness/embedding#host-and-dependency-stability).
