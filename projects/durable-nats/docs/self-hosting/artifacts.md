# Pin a source build

Use a clean repository checkout and record the full commit. The server
[Dockerfile](../../Dockerfile) pins its base images by digest and builds with
the committed Cargo lockfile. The SDK packer reads the selected Git tree,
installs the frozen dependency graph, compiles into a fresh directory and
checks npm's SHA-512 integrity against the resulting tarball.

## Build locally

From the repository root, choose an output directory outside the checkout.
Use the repository's Node and pnpm versions. Keep the SDK receipt and Docker
metadata with the run manifest.

```sh
set -eu
revision=$(git rev-parse HEAD)
test -z "$(git status --porcelain)"
output=$(mktemp -d)
project=projects/durable-nats
packer="$PWD/$project/scripts/pack-sdk.sh"
mise exec -- bash -c 'cd "$1" && "$2" "$3"' pack "$output" "$packer" "$revision"
docker buildx build --load --metadata-file "$output/server.json" \
  --label "org.opencontainers.image.revision=$revision" \
  --file "$project/Dockerfile" --tag "durable-nats:$revision" .
docker run --rm "durable-nats:$revision" connect-serve --help
printf '%s\n' "$output"
```

Use the tarball as a local file dependency and commit the consuming app's
lockfile. Keep the path fixed. Check that its integrity matches the adjacent
`.tgz.json` receipt. Rebuild twice on the same toolchain and compare the
bytes before reusing a previous lockfile.

Build for the deployment architecture. Record the platform, source commit,
SDK integrity, Node and pnpm versions, broker image digest and server image
digest. Deploy the retained image by registry digest once it is published.
A local image ID identifies a configuration and cannot replace a registry
manifest digest. The OS package repositories can change, so retain the
actual built image for reruns. Neither command publishes a release.
