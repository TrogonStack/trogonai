# Container Images

Images follow the
[OCI artifact paths and tags ADR](https://github.com/straw-hat-team/adr/blob/main/src/adrs/6497710059/README.md).

The publisher builds Linux AMD64 and ARM64 images. Each published service has
an `image.json` alongside its Dockerfile under `devops/docker/images/<service>/`.
Its repository is `ghcr.io/trogonstack/images/trogonai/<service>`.
[Image descriptors and Dockerfiles](https://github.com/TrogonStack/trogonai/tree/main/devops/docker/images)

The publishing workflow generates both job matrices from the descriptors in
the workflow revision. The build jobs use the selected artifact commit.
[Container artifacts workflow](https://github.com/TrogonStack/trogonai/blob/main/.github/workflows/container-artifacts.yml)

| Tag | Points at |
|---|---|
| `canary` | The newest build of `main` |
| `<commit>` | The first build of that full commit SHA, never moved |

Every deployment references an image by tag and digest, `<repository>:<tag>@sha256:<digest>`.
Each image is a multi-platform index, and its SBOM and provenance attestations stay attached to that digest in the same repository.
The image workflow does not publish `latest`.

## Image descriptors

| Field | Value |
|---|---|
| `kind` | `rust` builds native binaries and packages them with the Dockerfile's `prebuilt` target. `tooling` builds from the Dockerfile and runs the service's tooling check. |
| `binaries` | Optional for Rust images. List Cargo selectors as `package:binary`. Defaults to `<service>:<service>`. |
| `tools` | Optional for Rust images. Defaults to `["rust"]`. Use `["rust", "buf"]` when the build also needs Buf. |

Run `mise run --skip-tools github:workflows:container-artifacts:image-matrices`
from the repository root to inspect the generated matrices.

## Artifact paths

Canary artifacts come from `main` on a schedule and on manual dispatch. Pull request preview artifacts come from the head SHA of an open, same-repository pull request with the `preview` label. The preview workflow handles `labeled`, `synchronize`, and `reopened` pull request events and publishes only when that label is present. For each pull request and head, GitHub allows one running publication and one pending publication. A newer request replaces the pending publication. [GitHub Actions concurrency](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/control-workflow-concurrency)

The publisher reuses existing tags and stops on lookup errors. GHCR permits tag updates by package writers.

| Path | Trigger | Source | Image tags | Chart version |
|---|---|---|---|---|
| Canary | Schedule, manual dispatch | Current `main` commit | `canary`, `<main-sha>` | `0.0.0-sha-<main-sha>` |
| Pull request preview | `preview` label on `labeled`, `synchronize`, or `reopened` | Pull request head SHA | `pr-<number>-<head-sha>` | `0.0.0-pr-<number>-<head-sha>` |

Preview artifacts never use the `canary` image tag or a `0.0.0-sha-<main-sha>` chart version. Only the canary workflow sets the `canary/published` commit status, after its charts publish successfully.

## Charts

The canary workflow publishes each chart under `devops/helm/charts/` to `oci://ghcr.io/trogonstack/charts/trogonai` for the `main` commit it builds, on a schedule and on manual dispatch. Helm appends the chart name.

| Chart | Reference |
|---|---|
| Umbrella | `oci://ghcr.io/trogonstack/charts/trogonai/trogon-sandbox` |
| Each other chart | `oci://ghcr.io/trogonstack/charts/trogonai/<chart>` |

| Tag | Points at |
|---|---|
| `0.0.0-sha-<commit>` | The charts of that full commit SHA, never moved |
| `0.0.0-pr-<number>-<commit>` | The preview charts of that pull request and full commit SHA, never moved |

Charts get no moving tags. The chart of a commit defaults to the images of that same commit, pinned by digest, and carries the `org.opencontainers.image.source` and `org.opencontainers.image.revision` annotations.

## Mirrors

The sandbox charts pull third-party images from `ghcr.io/trogonstack/mirrors/<upstream>/<path>`, with the upstream path and tag unchanged and pinned by digest.
`devops/oras/mirrors.txt` lists the pinned set, and the `mirror-container-images` workflow copies it with `oras copy -r`, so signatures and attestations move with each image.

| Mirror | Upstream |
|---|---|
| `ghcr.io/trogonstack/mirrors/docker-hub/authzed/spicedb` | `docker.io/authzed/spicedb` |
| `ghcr.io/trogonstack/mirrors/docker-hub/library/busybox` | `docker.io/library/busybox` |
| `ghcr.io/trogonstack/mirrors/docker-hub/library/nats` | `docker.io/library/nats` |
| `ghcr.io/trogonstack/mirrors/ghcr/oras-project/oras` | `ghcr.io/oras-project/oras` |
| `ghcr.io/trogonstack/mirrors/ghcr/project-zot/zot` | `ghcr.io/project-zot/zot` |

## Migration

| Image | Replaced by |
|---|---|
| `ghcr.io/trogonstack/trogonai/trogon-gateway` | `ghcr.io/trogonstack/images/trogonai/trogonai-gateway` |
| `ghcr.io/trogonstack/images/trogonai/trogon-gateway` | `ghcr.io/trogonstack/images/trogonai/trogonai-gateway` |

When upgrading Gateway, select a published tag and digest from the
`trogonai-gateway` package. The Compose service and the default
OpenTelemetry service name both use `trogonai-gateway`.
