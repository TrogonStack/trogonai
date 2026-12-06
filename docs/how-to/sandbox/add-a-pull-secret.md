# Add a registry pull secret

This guide explains how to store a registry credential in the credential broker, reference it from a lease through `pull_secret`, and rotate or revoke it. Follow it when you configure private base image pulls.

## Why pull secrets exist

A lease can pull its base image from a private registry. Credentials must never appear in NATS wire messages or lease payloads. The lease carries only a `PullSecretId`, and the credential broker, `trogon-sandbox-credential-broker`, holds the credential and issues short-lived scoped tokens over NATS request and reply on the `sandbox.credentials.issue.>` subjects. Workers do not hold long-lived provider credentials.

## Prerequisites

- NATS admin access, which is the same trust level `trogon-sandbox-admin` needs for its other commands.
- Registry read credentials for the target, such as a robot account, an IAM role or a personal access token.
- A running `trogon-sandbox-credential-broker`. Its root key is the standard base64 encoding of 32 bytes, supplied as `SANDBOX_KMS_KEY`.

## Register a pull secret

The credential material is read from standard input, so it never appears in the command line or shell history. Set `SANDBOX_KMS_KEY` to the same root key the broker uses.

```sh
trogon-sandbox-admin credential set --tenant acme registry acme-ghcr-read < ghcr.robot.json
```

The arguments are the provider (`registry` for a pull secret), then the credential id. `--tenant` names the tenant that owns the credential. The record is stored encrypted in the broker's KV store, never in a lease payload. The other providers the command accepts are `s3`, `daytona`, `modal`, `azure`, `docker` and `ssh`.

List the stored ids for a provider:

```sh
trogon-sandbox-admin credential list registry
```

## Reference it from a lease

Pass the id on the registry image variant:

```json
{
  "spec": {
    "image": {
      "kind": "registry",
      "reference": {
        "registry": "ghcr.io",
        "repository": "acme/private-agent",
        "tag": "v1.2.0"
      },
      "pull_secret": "acme-ghcr-read"
    }
  }
}
```

In the TypeScript client the field is `pull_secret` on the `registry` image. See [Sandbox foundation](../../architecture/sandbox-foundation.md) for the client.

Pull secrets apply to base image pulls. Snapshot restores use the platform snapshot registry and its own credentials. See [Registry RBAC](../../architecture/sandbox/registry-rbac.md).

## Rotate credentials

```sh
trogon-sandbox-admin credential rotate --tenant acme registry acme-ghcr-read < ghcr.robot.json
```

Schedule rotation before the upstream registry token expires.

## Revoke a token

Revoke an issued token by its id:

```sh
trogon-sandbox-admin credential revoke-token --tenant acme registry <token-id>
```

Tokens a worker already holds can remain valid until their TTL expires unless you revoke them.

## Provision a per-tenant bucket and key

Volume buckets are provisioned outside the cluster. Copy the starter module at `devops/terraform/sandbox-per-tenant-bucket/` into your infrastructure repository:

```sh
cd devops/terraform/sandbox-per-tenant-bucket
terraform init
terraform apply \
  -var tenant_id=acme \
  -var region=us-east-1 \
  -var retention_days=90
```

The module outputs `bucket_name`, `bucket_arn`, `kms_key_arn`, `kms_key_alias`, `iam_role_arn` and `iam_policy_arn`. Key rotation is enabled on the key.

## Credential encryption

Each stored credential has its own random data key. The data key is wrapped under the root key (`SANDBOX_KMS_KEY`) with the tenant as associated data and stored with the record. The payload is encrypted with associated data covering the provider, tenant, credential id and record version. Swapping a record between tenants or credential ids, or editing its version or recorded tenant, makes it fail to decrypt.

`credential set` and `credential rotate` need `--tenant`. A credential is opened only for the tenant on the request subject, so a credential stored for one tenant is reported as not found to another.

## Related

- [Registry RBAC](../../architecture/sandbox/registry-rbac.md)
- [Alerts](../../reference/sandbox/alerts.md)
- [Build an agent image](./build-an-agent-image.md)
