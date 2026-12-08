---
title: Credential Broker
description: Trace the grant, token and issue data through a Linear lookup. See how a trusted relay recovers after a lost credential reply.
aside: false
pageClass: wide-page
product:
  name: Credential Broker
  tagline: Give an agent access to a connected account while the trusted relay handles its token.
  order: 11
  status: in_progress
  icon: key-square
  color: "#9D3869"
---

<script setup>
import CredentialBrokerTrace from '../.vitepress/theme/CredentialBrokerTrace.vue'
import CredentialBrokerRecovery from '../.vitepress/theme/CredentialBrokerRecovery.vue'
</script>

<ProductHeader />

<CredentialBrokerTrace id="follow-a-linear-issue-lookup" />

[Read a credential acquisition](../get-started/credential-broker/read-an-acquisition.md) · [Inspect the Linear profile](../reference/connector-linear-profile.md)

## When the reply goes missing

<CredentialBrokerRecovery />

An authorized retry can recover the outcome. Repeating the request cannot
issue another token or replay the GraphQL call.
[Acquisition states](../reference/credential-broker.md#acquisition-identity-and-durability) · [Relay recovery](../reference/connector-relay-recovery.md)

## Where it stands

The secrets service implements acquisition over NATS and records outcomes in
JetStream. An OAuth integration test exercises refresh and retry. The standalone
service disables the broker by default and refuses acquisition until an
integration supplies the required authority checks. The reviewed Linear profile still needs a
deployed call, refresh and recovery test.
[Broker startup](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/credential/trogon-secrets-service/src/broker/startup.rs) · [OAuth integration test](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/credential/trogon-secrets-service/tests/broker_oauth_refresh.rs)

## What grants access to the account?

A project administrator connects the account. Each lookup needs a current
Session grant, an admitted invocation and a registered relay. The reviewed
profile restricts calls to `api.linear.app/graphql`.
[Connect a provider](../how-to/connect-a-provider.md) · [Keys & Secrets](./keys-and-secrets.md) · [MCP executor authorization](../reference/connector-mcp-authorization.md)

## Build with the broker

[Integrate Connector HTTP](../how-to/integrate-connector-http.md) · [Broker API](../reference/credential-broker.md#runtime-service-operations) · [Sandbox lease credentials](./sandbox.md#how-credentials-reach-an-upstream-service)
