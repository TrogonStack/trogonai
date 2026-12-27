---
title: Agent teams
description: Follow a checkout fix across a private conversation, a shared review and a tester handoff in this interactive design preview.
aside: false
pageClass: wide-page
product:
  name: Agent teams
  tagline: Give a task to one agent, ask a group to review it or let an available specialist take it.
  order: 12
  status: in_progress
  icon: network
  color: "#7955E8"
progress:
  - name: Team membership
    status: in_progress
    note: The Rust service saves membership in JetStream and checks Project roles. The integration tests supply the Project hierarchy.
  - name: Direct peer messages
    status: built
    note: The peer service supports enrollment, heartbeats, durable sends, inbox batches and acknowledgments.
  - name: Waking an idle agent
    status: in_progress
    note: The harness can signal pending context. A benchmark client starts the next turn in the recorded example.
  - name: Shared channels and role assignments
    status: designed
    note: The walkthrough illustrates proposed access rules, review collection and claim recovery.
  - name: Team dashboard
    status: in_progress
    note: The Console preview uses sample data. Connecting it to authorized team queries and commands is future work.
---

<script setup>
import TeamWalkthrough from '../.vitepress/theme/TeamWalkthrough.vue'
</script>

<ProductHeader />

A customer taps **Pay** again after a timeout. Both requests go through.
Follow the Checkout team as it fixes the duplicate charge and tests the retry.
This interactive preview uses sample data. No agents run and no payments move.

<TeamWalkthrough />

## Who gets the message?

**Unicast** addresses a named peer. Quinn can send Remy a private assignment
while Remy is busy. The inbox holds it until the next eligible turn. The
sender can see that the message arrived before the work is complete.

**Multicast** addresses a channel. Each authorized reader has a place in its
history. If Sol reconnects tomorrow, Sol can catch up without changing what
Ada has already read. The review policy decides whose answers are required.

**Anycast** addresses a role. Kit and Sol can both test a payment retry.
Only the current claim holder can commit the result. A worker can receive
the same job again after a crash, so a payment test must also guard against
repeating external effects.

## How a team works together

The Checkout example combines several ways to organize the same agents.
In the proposed Console, an operator would choose members and permissions
through the team editor. Each change would go through the service API.

| Team shape | What it means for Checkout |
| --- | --- |
| Supervisor | Quinn assigns work and collects replies. Workers can be restricted to speaking with Quinn. |
| Peer group | Remy asks Ada a question directly. Only the answer they post to the channel reaches the group. |
| Pipeline | Verification waits for the fix and the required reviews. Replaying a review cannot start another test. |
| Review panel | Ada checks concurrent requests and Sol checks timeout recovery. Two replies from Ada still leave Sol's review open. |
| Worker pool | The next eligible tester takes the job. If nobody qualifies, the request waits. |
| Hybrid | Quinn delegates privately, the panel reviews together and one tester returns the result. |

## Which Agent is on the team?

In the [membership model](../adr/0116-team-membership-and-agent-identity.md),
Checkout refers to Sol by Agent ID. Each Session pins the Agent revision it
runs. The team can keep Sol as a member across revisions and reconnects.
The label `r17` identifies the checkout change under review.

The membership API uses a **database-backed Decider**. An administrator
calls `CreateTeam` to create Checkout at revision 1, then `AddMember` to
add Sol at revision 2. A Project member can call `GetTeam` after the service
restarts and see Sol at revision 2. If someone removes Sol and adds Sol
back, a delayed `RemoveMember` request for revision 2 fails. The new
membership stays intact.

## What survives a restart?

Suppose Kit loses connectivity after starting the test. A missing heartbeat
changes what the roster shows. The work stays with Kit until the claim expires
or the service revokes it.

The walkthrough illustrates a proposed handoff. When Sol asks to take
over, the task service loads the task history and checks eligibility and
the current claim. If the handoff is valid, it appends the decision at the
expected revision. If two testers race, the loser must read the newer state
before trying again.

The dashboard preview simulates this sequence. The goal is for a replacement
host to recover channel history, reader positions and pending work from the
database, just as the membership service recovers the roster. A service
that loses database access must leave the assignment unconfirmed.

## Explore the dashboard

In the TrogonAI Console, open **Automation** → **Agent teams** (`/teams`).
Select Remy and open **Private** to see Quinn’s assignment. Switch to Ada
and check which messages are still visible.

Choose **Simulate timeout**, then **Claim as Sol** and **Finish verification**.
Once Sol’s result appears, choose **Send late result**. The history should
show why Kit’s answer was rejected and which result the team kept.

## Where it stands

<BuildProgress :items="$frontmatter.progress" />

Explore [agent definitions](./agents.md), [session recovery](./sessions.md)
and [workflows](../architecture/workflows.md). For the existing connector
test and its limits, see [native peer host acceptance](../how-to/run-peer-native-host-acceptance.md).
