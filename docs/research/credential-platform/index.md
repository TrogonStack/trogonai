# Credential platform research corpus

This corpus records research behind credential vaults, platform API keys,
the secret store boundary, and provider credential custody. The original
credential platform notes were frozen when
[ADR#0074: Credential Platform Extraction Boundary](../../adr/0074-credential-platform-extraction-boundary.md)
and the API key records
[ADR#0075](../../adr/0075-api-key-format-and-verifier-construction.md) through
[ADR#0078](../../adr/0078-api-key-rotation-grace-and-audit-set.md) were
accepted. Where a conclusion here differs from an accepted record in the
[ADR index](../../adr/index.md), the ADR is authoritative.

## Notes

- [API Key Design](./api-key-design.md), the design of the platform's API
  keys: key format, verifier construction, the create and verification flows,
  permissions, rate limits, rerolling, and how keys interact with credential
  vaults.
- [Credential Platform Spec](./credential-platform-spec.md), the contracts and
  boundaries for the credential vault and API key platform: endpoints,
  lifecycle sagas, the authorization matrix, OpenBao operations, runtime
  projection, and UI acceptance.
- [Secret Store Context](./secret-store.md), the implementation context for a
  self-serve secret store: comparison systems, the store interface, adapters,
  encryption, caching, rotation, and runtime resolution.
- [Vercel Connect: Credential Sprawl Research and TrogonAI Adoption Notes](./vercel-connect.md),
  a study of Vercel's credential access broker and what the platform should
  adopt, adapt, and avoid.
- [AWS IAM Credential Broker product and API research](./aws-iam-credential-broker.md),
  the published management and runtime APIs, IAM permissions, consent,
  credential custody and preview qualification.
- [AWS IAM Credential Broker adoption for TrogonAI Connectors](./aws-iam-credential-broker-gaps.md),
  the gaps in current Connector contracts, adoption candidates and release
  evidence for outbound actions, machine credentials and user delegation.

## Related

- [Secret Management](../../architecture/secret-management.md)
- [Key Custody](../../architecture/key-custody.md)
- [Provider Credential Custody](../../architecture/provider-credential-custody.md)
- [Supplied Credential Material](../../reference/supplied-credential-material.md)
