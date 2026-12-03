---
title: LiveKit
connector:
  name: LiveKit
  summary: React to rooms, participants, tracks and egress
  category: Communication
  icon: livekit
  capabilities:
    events: available
---

<ConnectorHeader />

## Events

LiveKit delivers webhooks to the gateway, which verifies the signed token and the body hash it carries, and drops duplicate deliveries. Events land on NATS JetStream for agents to consume.
