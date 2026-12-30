---
title: Agent teams
description: Follow the Checkout sample, then verify a real local two-agent handoff and signed Console controls.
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
    note: The service saves membership in JetStream. It reads Project roles and current placement from the tenant's database. Deployment requires a hierarchy publisher.
  - name: Direct peer messages
    status: built
    note: The peer service supports enrollment, heartbeats, durable sends, inbox batches and acknowledgments.
  - name: Waking an idle agent
    status: in_progress
    note: The managed worker polls an attached inbox and prompts a dedicated ACP Session. Other connectors may wait for the next user prompt.
  - name: Shared channels
    status: in_progress
    note: Project members and managed Agents can discover and join Team channels, exchange posts and resume at their own saved cursor. The host requires managed delivery.
  - name: Role assignments
    status: in_progress
    note: Administrators can offer work and open review jobs. Enrolled Agents can discover eligible offers, claim a task, submit results and review active panels. A dedicated worker can claim a task for its next private request. A sender can ask the host to select one available reviewer by role. Administrators can sign each private offer or authorize matching offers in advance.
  - name: Team dashboard
    status: in_progress
    note: Project members can read a live roster and participate in shared channels. Administrators can inspect managed handoffs and pause, resume or cancel pending delivery. The local preview simulates messages and claims.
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
Ada has already read. [Open a shared channel](../how-to/serve-team-rosters.md#exchange-channel-posts)
to try this with your own Team. The review panel in the preview adds a
separate rule about whose answers are required.

**Anycast** addresses a role. Kit and Sol can both test a payment retry.
Only the current claim holder can commit the result. A worker can receive
the same job again after a crash, so a payment test must also guard against
repeating external effects.

## How a team works together

The Checkout example combines several ways to organize the same agents.
Project administrators can change membership and private message routes
in the hosted Console when those controls are enabled.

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

With [role-based work enabled](../how-to/serve-team-rosters.md#offer-work-to-a-role),
the service reads the task history from JetStream. It checks Sol’s role,
capabilities and budget against the offer. Once Kit’s lease expires, Sol
can claim the task at its current revision. If two testers race, only one
wins. The new fencing token prevents Kit from completing Sol’s claim.

A [dedicated role worker](../how-to/serve-team-rosters.md#wait-for-a-private-role-assignment)
can wait for a private offer and answer one request in its own Session.
A Project administrator can offer the work after delivery or
[authorize matching offers in advance](../how-to/serve-team-rosters.md#authorize-private-offers-in-advance).
The sender can name a Peer or [ask for one available reviewer](../how-to/serve-team-rosters.md#send-a-private-assignment-by-role).
Once accepted, a retry stays with the original recipient. Claiming a
task never moves the message to a different inbox. Administrators can also
[reduce or revoke existing grants](../how-to/serve-team-rosters.md#reduce-or-revoke-a-role-grant)
when the host enables those controls.

The hosted Console reads this state from the Team host. Replacing the host
preserves offers, claims, results, channel history and reader positions.
If the database cannot confirm a change, refresh before retrying. The
Checkout preview uses sample data for the same sequence.

## Explore the dashboard

### Look up a live roster

In a [configured hosted Console](../how-to/serve-team-rosters.md), sign in
as a Project member or administrator and open **Agent teams** (`/teams`).
Enter the **Project ID** and **Team ID**, then choose **View roster**.
Check the tenant, Team revision and stable Agent IDs. **Refresh** reads
the roster again and checks your access. If the read fails, the Console
hides the previous result.

The roster records membership. With managed delivery enabled, a Project
administrator can check **Agent presence** for the latest Session status
and any advertised role and budget.
A low history warning means at most 128 events remain. Start a new
Session before the current one runs out of space.

### Follow a private assignment

With [managed delivery enabled](../how-to/serve-team-rosters.md#enable-private-assignments),
a Project administrator can choose **Refresh activity**. Match Remy’s
**Reply to** ID to Quinn’s original assignment. The Console shows Agent
IDs, delivery stages and timestamps. Private text stays with the participants.
Before preparation, choose **Pause**, **Resume** or **Cancel** and record the
reason for the decision.

### Follow work and reviews

As a Project administrator, use **Work offers** to check the current
holder and claim deadline. In **Job progress**, follow a step from its
assignment to the result and see which reviewers still owe a response.
[Collect independent reviews](../how-to/serve-team-rosters.md#collect-independent-reviews)
shows how to make a panel wait for a test result.

### Try the Checkout preview

In the local sample dashboard, open **Automation** → **Agent teams** (`/teams`).
Select Remy and open **Private** to see Quinn’s assignment. Switch to Ada
and check which messages are still visible.

Choose **Simulate timeout**, then **Claim as Sol** and **Finish verification**.
Once Sol’s result appears, choose **Send late result**. The history should
show why Kit’s answer was rejected and which result the team kept.

## From the preview to a real local handoff

On a Mac with Apple Intelligence and Docker,
[run the two-agent review](../how-to/serve-team-rosters.md#run-a-two-agent-review-with-apple-foundation-models)
from the repository root.

```sh
mise run teams:live-handoff --apple
```

Quinn sends Remy an assignment through a disposable TLS broker.
The checks cover an autonomous reply, a signed review choice and recovery
after a lost response. They verify the exact request and reply using
local test authorities. You can also [use another local model](../how-to/serve-team-rosters.md#verify-the-handoff-with-a-local-model).

To include Sage as an independent reviewer, run the
[three-agent review](../how-to/serve-team-rosters.md#verify-a-three-agent-review-across-host-replacement).
It checks that a replacement host delivers the completed review and
that private replies stay out of the shared channel.

For a hosted Team, check the [deployment requirements](../reference/team-collaboration.md#deployment-requirements).
For a direct assignment that needs a person to choose a review focus,
[enable signed review choices](../how-to/serve-team-rosters.md#enable-signed-review-choices)
and [answer a pending choice](../how-to/serve-team-rosters.md#answer-a-signed-review-choice)
in the Console.

## Where it stands

<BuildProgress :items="$frontmatter.progress" />

Explore [agent definitions](./agents.md), [session recovery](./sessions.md)
and [workflows](../architecture/workflows.md). Look up
[Team collaboration ownership](../reference/team-collaboration.md) for
stream names, restore behavior and current limits. For the existing
connector fixture and its limits, see
[native peer host acceptance](../how-to/run-peer-native-host-acceptance.md).
