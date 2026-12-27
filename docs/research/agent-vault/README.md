# Agent Vault event model

This folder records the event model for a person-owned Agent Vault: logins,
payment cards, contact info, and environment secrets that an agent may use
without receiving the secret values.

The existing project **credential vault** is a different product. It holds
machine credentials such as API tokens, OAuth tokens, and webhook secrets.
This model does not extend that vault's kinds.

- [Event model](./event-model.md): roles, events, plot, screens, commands,
  read models, streams, and command state
- [Scenarios](./scenarios.md): Given-When-Then specs
- [Validation](./validation.md): completeness check and readiness verdict

Related product constraints:

- [ADR 0023](../../adr/0023-secret-management-and-key-custody-direction.md):
  secret values stay in the secret store; event streams carry no secrets
- [ADR 0046](../../adr/0046-project-anchored-resource-hierarchy.md): project
  is the custody parent
- [ADR 0047](../../adr/0047-event-sourced-credential-metadata.md): metadata
  is event-sourced
- [ADR 0048](../../adr/0048-one-time-plaintext-exposure.md): plaintext is
  never replayed
- [ADR 0093](../../adr/0093-connection-ownership-and-delegation.md): person
  ownership with project custody

[ADR 0119](../../adr/0119-agent-vault-person-owned-items-used-without-plaintext.md)
accepts these streams and adds two vault-stream facts, `VaultItemAdmitted` and
`VaultItemReleased`, so admission, `variable_name` uniqueness and close are
decided against one stream.
