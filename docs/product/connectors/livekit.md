---
title: LiveKit
connector:
  name: LiveKit
  summary: React to rooms, participants, tracks and egress
  category: Communication
  icon: livekit
  capabilities:
    events: public_preview
---

<ConnectorHeader />

The gateway publishes LiveKit webhooks to NATS JetStream by event name.
LiveKit sends `room_started` when the first participant joins an empty room
and `egress_ended` when a recording or stream ends.

## Configure the gateway

Add a named integration to `gateway.toml`. This example names it `primary`.

```toml
[sources.livekit.integrations.primary.webhook]
api_key = { env = "LIVEKIT_PRIMARY_API_KEY" }
api_secret = { env = "LIVEKIT_PRIMARY_API_SECRET" }
```

Set those variables in the gateway environment to the LiveKit signing API key
and its corresponding secret. Start the gateway with the updated configuration.

## Register the webhook in LiveKit

Use `https://<gateway-host>/sources/livekit/primary/webhook` as the destination.
Replace `<gateway-host>` with the HTTPS host that LiveKit can reach. If you
named the integration differently, replace `primary` with that name.

- **LiveKit Cloud**. Open **Settings → Webhooks → Create new webhook**. Enter
  a name and the destination URL, select the same key under **Signing API key**,
  and select **Create**.
- **Self-hosted LiveKit**. In the LiveKit server configuration, add the
  destination URL to `webhook.urls` and set `webhook.api_key` to the same
  signing key. [LiveKit webhook configuration](https://docs.livekit.io/intro/basics/rooms-participants-tracks/webhooks-events/#configuration)

## Verify a delivery

With the NATS CLI connected to the gateway's NATS server, start a subscriber
before triggering the event.

```sh
nats sub livekit-primary.room_started
```

In LiveKit Cloud, select **Actions → Send a test event** on the webhook and
choose `room_started`. On a self-hosted server, join an empty room as its first
participant. The subscriber should receive the event on
`livekit-primary.room_started`. If you set a custom `subject_prefix`, use it
in place of `livekit-primary`.

The gateway checks the signed JWT in `Authorization` and its SHA-256 hash of
the raw request body. A `401` means verification failed before publication.
If a verified body has invalid JSON or an unusable event name, inspect
`livekit-primary.unroutable` and its `X-LiveKit-Reject-Reason` header.
For routed events, JetStream uses the LiveKit event ID to suppress retries
within the stream's duplicate window.
