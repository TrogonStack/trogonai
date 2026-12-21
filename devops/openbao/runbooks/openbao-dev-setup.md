# Runbook: OpenBao Dev Setup

Bring up an OpenBao a developer or CI job can write credentials to.

**Customer-visible impact:** none. This is local only.

## Start it

```bash
cd devops/docker/compose
docker compose up -d openbao-bootstrap
```

The compose service runs a single-node `openbao/openbao:2.6.2` backed by the
compose `postgres` service and auto-unsealed from a checked-in static seal
key. The `openbao-bootstrap` service initializes it, installs a fixed root
token (`OPENBAO_DEV_ROOT_TOKEN`, default `local-dev-root-token`), and mounts
the transit key and the KV v2 `secret/` store. State survives a restart and
disappears with `docker compose down -v`; see
`devops/docker/compose/services/openbao/README.md` for the details.

The gateway service in the same compose file already points at it through
`OPENBAO_ADDR=http://openbao:8200` with `OPENBAO_ALLOW_PLAINTEXT=true`. From the host, OrbStack resolves
`http://openbao.trogonai.orb.local:8200`.

## Verify it

```bash
docker compose exec openbao bao status -address=http://127.0.0.1:8200
```

`Sealed false` and `Storage Type postgresql` confirm the server is initialized
and auto-unsealed.

Round-trip a value through the same mount the platform uses. The `openbao`
service does not carry the address or token, so pass both:

```bash
docker compose exec -e BAO_ADDR=http://127.0.0.1:8200 -e BAO_TOKEN=local-dev-root-token openbao \
  bao kv put -mount=secret trogonai/manual/roundtrip value=hello
docker compose exec -e BAO_ADDR=http://127.0.0.1:8200 -e BAO_TOKEN=local-dev-root-token openbao \
  bao kv get -format=json -mount=secret trogonai/manual/roundtrip
```

## Apply the policies

Bootstrap hands you a root token, so nothing enforces the role split by
default. To test against the real policies:

```bash
cd devops/openbao/policies
./verify.sh
```

`verify.sh` is self-contained: it starts its own dev server on port 18201,
applies all five policies, mints one token per role, and runs the full
assertion matrix against real percent-encoded credential paths. It does not
touch the compose stack. Use it after any policy edit; a policy that parses
and uploads cleanly can still deny every real request, which is exactly the
failure it was written to catch.

To apply the policies to the compose instance instead:

```bash
cd devops/openbao/policies
for policy in *.hcl; do
  name="${policy%.hcl}"
  docker compose -f ../../docker/compose/compose.yaml exec -T \
    -e BAO_ADDR=http://127.0.0.1:8200 -e BAO_TOKEN=local-dev-root-token openbao \
    bao policy write "${name//-/_}" - < "$policy"
done
```

## Point the gateway at it

The compose stack does this already. For a gateway running outside compose:

```bash
export OPENBAO_ADDR=http://openbao.trogonai.orb.local:8200
export OPENBAO_TOKEN=local-dev-root-token
export OPENBAO_ALLOW_PLAINTEXT=true
```

The local server speaks plain HTTP, and the gateway refuses an `http://`
address unless `OPENBAO_ALLOW_PLAINTEXT=true` is set.

## Integration tests

The testcontainer-backed tests start their own OpenBao and need no running
stack:

```bash
mise exec -- cargo test -p trogon-gateway openbao_testcontainer_roundtrips_precise_value
```

The tests that talk to an already-running server are `#[ignore]` by
default:

```bash
OPENBAO_ADDR=http://openbao.trogonai.orb.local:8200 OPENBAO_TOKEN=local-dev-root-token \
  mise exec -- cargo test -p trogon-gateway openbao_dev_server_roundtrips_precise_value -- --ignored --nocapture
```

## When it will not start

- **Port 8200 already bound.** Another OpenBao is running. Find it with
  `docker ps`, and stop it with `docker stop`, not `kill -9`; the container
  is OrbStack-managed.
- **Gateway healthcheck failing but OpenBao healthy.** The gateway waits on
  the OpenBao healthcheck, so this is the gateway's own problem. Check
  `docker compose logs trogonai-gateway`.
- **Reads return 403 with a non-root token.** Almost certainly the policy
  path shape, not the token. See [../policies/README.md](../policies/README.md).
