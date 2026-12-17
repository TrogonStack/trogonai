---
title: Enroute
connector:
  name: Enroute
  summary: React to Git pushes and record them before they land
  category: Developer tools
  icon: git
  capabilities:
    events: public_preview
---

<ConnectorHeader />

The gateway publishes the ref changes of every Git push to NATS JetStream.
Enroute calls the gateway before it accepts a push (`pre_receive`) and after it
has (`post_receive`). The gateway records one event per ref and always allows
the push, unless it cannot record it.

## Configure the gateway

Add a named integration to `gateway.toml`. This example names it `primary`.

```toml
[sources.enroute.integrations.primary.webhook]
endpoint_url = "https://<gateway-host>/sources/enroute/primary/webhook"
public_keys = [{ env = "ENROUTE_PRIMARY_PUBLIC_KEY" }]
```

`endpoint_url` must equal Enroute's `hooks.endpoint_url` exactly, because its
host and path are part of what Enroute signs. Set the variable to Enroute's hook
public key as a PEM `PUBLIC KEY`. During a key rotation, list the old and the new
key. Start the gateway with the updated configuration.

## Configure Enroute

Set `hooks.endpoint_url` to the same URL and enable only the two calls the
gateway supports.

```toml
[hooks]
endpoint_url = "https://<gateway-host>/sources/enroute/primary/webhook"
enabled = ["pre_receive", "post_receive"]
```

Do not enable `authorize` or `visible_refs`. The gateway answers them with `501`,
which fails the Git request.

## Verify a delivery

With the NATS CLI connected to the gateway's NATS server, start a subscriber
before you push.

```sh
nats sub 'enroute-primary.>'
```

Push to a repository. The subscriber receives one message per ref on
`enroute-primary.ref.proposed` before the push is accepted, and one on
`enroute-primary.ref.updated` after it. If you set a custom `subject_prefix`,
use it in place of `enroute-primary`.

Each message is JSON with the repository, actor, ref name, the change
(`created`, `updated` or `deleted`), the old and new object ids, and the push
options. A `401` means the signature check failed before anything was read. If
the push is refused, the gateway could not publish: check that JetStream is
reachable. Replays of the same signed delivery are deduplicated by JetStream.
Distinct deliveries of the same change are stored again, so consumers must be
idempotent on (`repo`, `refname`, `new_object_id`).
