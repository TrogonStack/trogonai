---
title: Board
aside: false
pageClass: wide-page
product:
  name: Board
  tagline: Track issues and coordinate durable work across people and agents.
  order: 9
  status: preview
  icon: layout-list
  color: "#2563EB"
---

<ProductHeader />

Board is a Rust service for issue tracking and work coordination. People
triage issues and discuss them in the browser. Agents read the same board,
claim ready tasks, and report outcomes through the CLI, MCP, or API.

## Track and discuss work

Issues have board-local numbers, planning statuses, comments, labels, and
relationships. Channels group conversations, and each thread has a root
message and replies. The browser includes an issue board and a channel
inspector for searching conversations across readable channels.

## Hand execution to an agent

Queue an issue to attach a task to its discussion. Task dependencies determine
when it is ready. A worker claims it with a lease, renews that lease while it
works, and reports a result against the current claim. Planning status and
execution state can move independently.

## Resume from the last event

Board records changes in JetStream. Clients can read or wait after the last
cursor they processed. Channel grants and the tenant identity graph control
which changes each client can see.

## Learn more

- [Run Board for a tenant](/how-to/board/run-for-a-tenant)
- [Board architecture](/architecture/board)
- [Protocol compatibility](/how-to/board/protocol-compatibility)
