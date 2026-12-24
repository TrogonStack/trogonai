# Enroute

A Git server that asks the trogon gateway about every push and reports every accepted one. The
gateway records each ref change in the `ENROUTE_LOCAL` JetStream stream before Enroute accepts the
push, so a push never lands without its event.

## Start

```sh
docker compose up -d enroute
```

This starts NATS, OpenBao, the gateway and Enroute. Git is on `127.0.0.1:8081` and the gRPC API on
`127.0.0.1:50051`. Set `ENROUTE_GIT_PORT` and `ENROUTE_API_PORT` in `.env` when those are taken.

Enroute has no authorization hook here, so anyone who can reach those ports can read and push.
They are published on loopback only.

## Push and watch the events

A push to a repository that does not exist yet creates it.

```sh
git push http://127.0.0.1:8081/demo.git main
git push http://127.0.0.1:8081/demo.git --delete topic
```

Follow the events with the NATS tooling:

```sh
docker compose --profile tools run --rm nats-box nats sub 'enroute-local.>'
docker compose --profile tools run --rm nats-box nats stream get ENROUTE_LOCAL 1
```

Each ref in a push produces one `enroute-local.ref.proposed` event (`pre_receive`, before the push
is accepted) and, once it is accepted, one `enroute-local.ref.updated` event (`post_receive`). The
payload carries `repo`, `refname`, `change` (`created`, `updated` or `deleted`), `old_object_id`,
`new_object_id` and `force`.

If the gateway cannot record the event, for example because NATS is down, the push is rejected and
the ref does not move.

## How it is wired

- `enroute.toml` configures one node on a `file://` bucket in the `enroute_data` volume, with only
  the `pre_receive` and `post_receive` hooks enabled.
- Enroute signs every hook request. `enroute-bootstrap` issues the Ed25519 signing key into
  `dev_secrets` on first start and keeps it afterwards. The private key is mounted only into
  Enroute, and the gateway gets the public half through `ENROUTE_LOCAL_PUBLIC_KEY`.
- The URL Enroute calls and the `endpoint_url` in `services/trogonai-gateway/gateway.toml` are the
  same value, because the signature covers it.
- Enroute runs as uid 1000. `enroute-bootstrap` hands that user the data volume, which the image
  creates owned by root.
