# Release channels

Your channel determines when you receive updates. Check the [launch stage](/releases/launch-stages)
to see whether a feature has production support.

## Releases

Each component releases on its own version. A release is tagged
`<component>@v<version>`, such as `acp-nats-stdio@v0.1.0`, and its GitHub
release has the same name. The release note on this site uses that tag too, so
one name finds a release everywhere. A published tag never moves.

| Component | Tag |
| --- | --- |
| TrogonAI Agent | `trogonai-agent@v<version>` |
| ACP NATS stdio | `acp-nats-stdio@v<version>` |

## Agent updates

Stable is the default for TrogonAI Agent. The updater looks for the highest
`trogonai-agent@v<version>` tag and checks that its GitHub release is published
and stable. A newer release of another component has no effect on agent updates.

The agent's Dev setting is for local upgrade tests. There is no published
agent canary feed.

## Canary images

For services that publish container images, `canary` tracks builds from `main`.
Pull `ghcr.io/trogonstack/images/trogonai/<service>:canary` to try the newest
published build. Use the full commit SHA as the image tag to run that same
build again.

Canary builds carry no support commitment. The release notes cover versioned
releases. See [Unreleased](/releases/unreleased) for changes on `main`.
