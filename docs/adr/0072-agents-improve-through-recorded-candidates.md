---
number: "0072"
slug: agents-improve-through-recorded-candidates
status: draft
date: 2026-10-21
---

# ADR#0072: Agents Improve by Running Recorded Candidates, Scored Blind, and Promoted Only Through Proposals

> **Proposed connector refinement:** [ADR#0096](./0096-connection-use-by-agents.md) remains a draft. Explicit relay integration checks the logical upstream against Session egress and connection permissions; transparent interception is deferred. This note does not change either ADR's status.


## Context

[ADR#0025](./0025-agent-definition-data-ownership.md) settles that an Agent's
configuration is immutable per revision and that change arrives as a proposal
that mints a new revision. [ADR#0031](./0031-agent-implementation-and-session-plan.md)
adds that a Session runs one immutable plan and that V1 has no Session override
of admitted values. Together they leave an agent that wants to improve with
only one move: propose a change and hope. There is no way to try a change on
the same work, measure it, and carry the measurement into the judgment.

The platform needs that loop, and it needs the loop to stay honest:

- **A trial must be recorded, not improvised.** If the edit that was tried is
  not a durable fact, a score cannot be tied to it and a promotion cannot point
  back at what was measured.
- **The improver must not see the yardstick.** An agent that can read its own
  rubric, its scores, or the identity of the candidate behind a run can
  optimize the measurement instead of the work.
- **A trial must not be able to reach the yardstick over the network, and
  nothing may widen what an agent may reach merely by being declared.**
- **Who may judge a change is a policy question.** The proposal verdict has a
  single immutable decision, and nothing says whether an agent may record it.

The product principle behind every decision here is event sourcing: immutable
facts in events, typed pointers pinned by digest everywhere, and temporality
reconstructed from the event history, never by mutating a record. What was true
when is answered by folding a stream up to a position, so nothing here is an
edited row.

## Decision

### 1. A candidate is its own immutable stream

`agents/candidates` holds one stream per candidate. `RecordCandidate` creates it
under a NoStream precondition and emits `CandidateRecorded`; there is no edit
command. A different edit is a different candidate.

The recorded content is a `Candidate`: a pinned `base_revision_ref`
(`AgentRevisionRef`), an optional `SettingsEdit`, `PlatformEdit`s, and
`StagedSkill`s. Staged skill bytes are not inline: each carries a `ClaimCheck
content_ref`, a locator plus the digest the bytes are verified against. Every
edit must fall inside the `EditableSurface` of the base revision's
implementation, committed by its definition digest, and within its caps; an
edit outside it is refused when the candidate is recorded.

A candidate is never a revision and is never activated. A revision is minted
only by a proposal and its activation.

Everything else points at a candidate through `CandidateRef { candidate_id,
content_digest }`. The digest pins the exact recorded bytes, so a reference can
never name different content than the one that was measured. The agents package
owns the full type. The session package keeps its own `CandidateRef` and
`CandidateId` carrying the same values, because the session package must not
import the agents package.

### 2. Sessions, workflows, and proposals point at the candidate

- The Session execution plan pins `candidate_ref` alongside `agent_revision_ref`
  ([ADR#0031](./0031-agent-implementation-and-session-plan.md) Decision 2). The
  plan is not defined in this change; the contract records only that the plan
  is where the pin lives.
- `SessionStarted`, `ForkSession`, and `SessionForked` carry `candidate_ref` as
  the projection surface, as `checkout_ref` is for the working directory: the
  plan stays authoritative, and absent means the registered revision ran
  unchanged. `FORK_REASON_PROBE` runs a different plan over the same context
  prefix.
- A workflow `AgentStep` takes `candidate_ref` as a `ValueReference` whose
  registered contract is `CandidateRef`, so an upstream step's output can feed
  the next step.
- `ProposalDefinition.origin_candidate_ref` points a promotion back at the
  candidate that was measured. A library skill promotion carries the same
  pointer next to its `ProposalId`.

### 3. Network egress is a policy binding, and absence is deny

`policy/egress_permissions` mirrors `policy/delegation_permissions`: initialize,
set, and clear commands and events, attached to a `PolicySubject`, with permits
accumulating downward through ancestor nodes
([ADR#0071](./0071-policy-bindings-on-a-subject-entitlements-ceilings-and-holds.md)
Decision 2). A Session with no permission on its Agent or any ancestor node has
no network egress at all, and a connection declaration grants nothing
([ADR#0063](./0063-agent-connection-declarations.md) Decision 5).

An `EgressDestination` is an exact identity, never a pattern: no wildcard, no
suffix, no range. No declared-connection identifier exists in the agents
contracts today, so the only arm is an exact `EgressHost { host, port }`; an
arm naming a declared connection is an additive change when one exists.
Evaluation storage and rubric storage are never permitted destinations for a
Session under evaluation, whatever the effective set says.

Egress is evaluated live on each attempt, as the authorization row of
[ADR#0031](./0031-agent-implementation-and-session-plan.md) Decision 8 already
says. What was permitted when is the policy stream's history, not a field on
the Session.

### 4. Verdict authority is a policy binding, and absence means a human

`policy/verdict_authorities` mirrors the same layout. Per subject, per
`AgentChangeClass`, a rule names the authority required to record a proposal
verdict: `HUMAN_MEMBER` or `HUMAN_MEMBER_OR_REGISTERED_AGENT`. The nearest
binding on the chain that lists a class decides it, starting at the proposal's
Agent and walking up through its ancestor nodes. No binding means human member
for every class, so the default fails closed.

The charter class may never be relaxed below human member. The policy message
states this as a CEL constraint. The issuer of a verdict is read from the event
envelope ([ADR#0069](./0069-event-envelope-records-issuer-and-times.md)); no
verdict field names its own author.

### 5. Scoring lives in evaluation streams, and rubrics are versioned

- `evaluation/rubrics`: `RegisterRubric` fixes an identity and display name;
  `AddRubricVersion` appends an immutable version whose criteria are a
  `ClaimCheck criteria_ref`, plus an optional `ClaimCheck
  withheld_vocabulary_ref` naming terms that would reveal how a run is scored,
  and rejects a repeated exact version string;
  `RetireRubric` stops new versions and bindings. A pinned reference is
  `RubricVersionRef { rubric_id, version }`. Criteria state their scope
  exactly: a criterion that stands in for a deterministic checker covers what
  that checker checks and nothing more, and the rubric names which values of
  each criterion are favorable.
- `evaluation/bindings`: an `EvaluationBinding` pins a `RubricVersionRef` and is
  immutable once bound. Rebinding is an unbind followed by a new binding under
  a new `EvaluationBindingId`.
- `RecordEvaluationResult` records an `EvaluationResultId`, the binding, an
  `evaluated_ref`, an optional `candidate_ref`, the `Score` inline (the score is
  the fact), an optional `ClaimCheck rationale_ref`, and a content digest. The
  evaluated run is a temporal pointer, `SessionPositionRef { session_id,
  through_ordinal }`: that session's log as of that ordinal.
  It may also carry up to 64 `Finding`s and a `JudgeInputCoverage`. A `Finding`
  is a rubric-defined `category`, a `FindingTarget` expressed in the terms of
  the `EditableSurface` (a settings path or a platform component, so a finding
  can only point at something a candidate could change), a `confidence` between
  0 and 1, an optional `ClaimCheck rationale_ref`, and up to 4
  `EvidenceCitation`s. `JudgeInputCoverage` records the effective ordinal,
  withheld count, and clamped count of the run-history read the judge
  received, the evidence it fetched after that read, and how many clipped
  fields it never read in full, so a score is read against what the judge did
  not see. Findings stay in the evaluation stream like scores: they
  reach a proposal only as cited `EvaluationResultRef`s, never as content.
  A judge that runs as an agent session records its own `SessionPositionRef`
  as `judge_session_ref`; its model spend is read from that session's usage
  events, so the result links to spend without copying it, and the judge's
  budget and model ceiling apply through the ordinary agent policies.
  Recurrence across runs, by category and target, is a projection over these
  results, not stored state.
  `GetFindingRecurrence` (`evaluation/queries`) reads that projection for one
  rubric version, ranked by distinct runs.
- `evaluation/comparisons`: `OpenComparison` fixes a base revision and a task by
  `ClaimCheck task_ref`; `EnrollComparisonRun` assigns a `CandidateLabel` to a
  session and optionally a `CandidateRef`; `CloseComparison` ends enrollment. A
  label is assigned once, is immutable, and is unique within its comparison.
  The label-to-session mapping lives only in this stream and is never exposed
  to the improver. `screening_rubric_refs` pins the rubric versions whose
  withheld vocabulary screens the task and every rendered run item: admission
  refuses a matching task, and a matching item renders as
  `ELISION_REASON_WITHHELD_VOCABULARY`, which never says which term or rubric
  matched.
- The session run-history query takes a `ComparisonId` and a `CandidateLabel`,
  defined locally in the queries package so the session package imports no
  evaluation type. It carries no score, rubric, verdict, candidate identity, or
  session id, and the server resolves labels through the comparison stream.

Scores, rubrics, bindings, and comparisons never enter agent, proposal, or
session streams and are never readable through their queries
([ADR#0024](./0024-agent-platform-stream-topology.md),
[ADR#0025](./0025-agent-definition-data-ownership.md)). A verdict cites
`EvaluationResultRef { evaluation_result_id, content_digest }`; the score
itself never leaves the evaluation stream.

#### Judging is triggered by a session ending

No existing workflow or scheduler message starts a judge, so this ADR fixes
the trigger. A judge runs as an ordinary agent session of the bound `judge`
`AgentId`. It starts after the evaluated session reaches `SessionClosed` or
`SessionFailed`, and never after `SessionCancelled`, because a cancelled run is
an operator's decision to stop and not an outcome to score. The starter is a
workflow node that reads the terminal event and the active bindings for the
session's agent chain; a binding added after the run does not retroactively
trigger it. The judge reads the run through the label-keyed run-history query,
so it is blind to the same things an improver is, and records its result with
`judge_session_ref` set. The evaluated session is never reopened: judging adds
nothing to its stream.

#### A judge reads clipped fields, cites what it relies on, and may abstain

A judge spike measured these rules on 148 harness benchmark runs whose
outcomes a deterministic checker had already graded.

- **The judge reads the run-history items, never a raw transcript.** The
  items are already the cleaned shape: no streaming deltas, status events, or
  reasoning. Across 1,887 benchmark runs, raw transcripts were 3 times the
  cleaned size at the median and 29 times for a harness that stores every
  streaming delta, and no cleaned run exceeded 47k tokens.
- **A shortened field keeps its head and its tail.** When the run-history
  query shortens a field, it cuts the middle, never the end, writes an in-band
  marker at the cut, and reports a `FieldClip` beside that field saying where
  the cut starts and how long it is; `truncated` stays set exactly when a clip
  is reported. A run's closing test summary sits near the end of its output: at
  the same budget, cutting only the end left the last summary visible in 76%
  of runs and cutting the middle in 98%. For a strong judge, a view clipped
  this way agreed with full reads on 95–98% of verdicts against 97% agreement
  between two full reads, at 0.74 times the tokens.
- **A finding or a criterion cites where it rests.** An `EvidenceCitation`
  names an `EvidenceLocation { ordinal, field }`, where the ordinal is the run
  item's own and the field is the message text, the tool input, or the tool
  result, and quotes it. Dispatch checks each quote against the full field
  after collapsing whitespace, and for tool input and result after decoding
  JSON string escapes, and refuses a quote the run does not contain. Tool
  output arrives JSON-escaped, so a byte-exact check rejected 16% of a strong
  judge's correct quotes; the normalized check left 0.5% unmatched. The rubric
  names which criterion values are favorable, and a reader counts a favorable
  value with no verified citation of a tool field as not judged; the value is
  still recorded, so calibration can measure how often such values were
  wrong. Verification filters a weak judge's fabrications, 9–15% of its quotes
  appearing nowhere in the run, but says little about a strong judge's
  correctness, whose errors were well cited.
- **A judge that cannot decide abstains with the evidence it needs.**
  Each `EvidenceRequest` is either one location to read in full or a literal
  search. The judge gets one fetch round for the held questions only, is asked
  again only when the fetch returned text it had not seen whole, and records
  every request in `JudgeInputCoverage.fetches`; `effective_through` alone
  cannot say whether a clipped field was read. A question still undecided
  after that round is recorded as `Score.abstained`, an `Abstention` with a
  reason and the evidence that would still be needed, never coerced into a
  number. A vector criterion left undecided is absent from the vector. A strong judge held on 4.8% of runs
  and every hold resolved on one fetch. The judge gets no unrequested second
  look after a decided verdict: in the spike one changed 0 of 228 verdicts.

#### A difference between candidates counts only above the judge's noise floor

Before scores under a rubric version are used to compare candidates, the
binding's judge scores a fixed calibration set twice, with deterministic
checker verdicts where they exist, and both rounds are ordinary results. The
noise floor of a rubric version and judge revision is the disagreement
between the two rounds on the same runs. It is a projection over results that
share a rubric version, a judge revision read from `judge_session_ref`, and an
`evaluated_ref`, not stored state. A difference
between candidates within the floor is not evidence for promotion, and a
verdict authority does not approve a proposal on it.

The floor decides whether a judge model is usable for comparisons. A strong
judge's two rounds agreed on 95.8–97.1% of verdicts, and its accuracy against
the checker moved by up to 7 points between rounds on 30 runs. A 35B
open-weight judge agreed with itself on 72.5%, more than most differences it
would be asked to detect, so it cannot compare candidates. Calibration also
shows when a rubric is broader than its checker: most of the strong judge's
measured errors were verdicts the rubric asked for and the checker did not
count, such as writes outside the output directory. The judge's model
ceiling stays an agent policy; calibration is how to tell whether the model
it allows is good enough.

### 6. Pointers are typed, and references are value objects

Under [ADR#0068](./0068-reference-fields-say-they-are-references.md), every
identifier in the new packages is a single-field id message, never a bare
string: `CandidateId`, `RubricId`, `EvaluationBindingId`, `EvaluationResultId`,
`ComparisonId`, `CandidateLabel`, `SkillId`, `MemoryId`, `ProposalId`, and
`SessionId`. Out-of-line bytes are a `ClaimCheck` under a `*_ref` name. Existing
`session_id` and `proposal_id` strings on existing messages are not migrated;
only new fields use the new types.

Two existing fields change type in place, keeping their field numbers. These
contracts are excluded from codegen and have no deployed readers, so the break
is taken directly rather than reserving the old numbers:

- `EvaluationResultRef.evaluation_result_id` becomes an `EvaluationResultId`.
- `SkillVersionRef.skill_id` becomes a `SkillId`.

`SkillId` lives in a leaf package that imports nothing from agents or from the
skills module, because the agents `SkillVersionRef` uses it while the skills
module imports agents, and a package used from both directions is an import
cycle.

### 7. Temporality is the event history

Nothing records "current" state on a fact. A candidate, a rubric version, a
binding, a result, and an enrollment are each immutable once recorded; a change
of mind is a new fact. The envelope owns issuer and time
([ADR#0069](./0069-event-envelope-records-issuer-and-times.md)), so none of
these messages carries an actor or a timestamp. A reader reconstructs what was
true at a moment by folding the relevant stream, or a session's log through a
`SessionPositionRef`, up to that point.

### 8. The library records provenance, not copies

Library skills and memories hold content by `ClaimCheck content_ref`. A skill
version event carries the agents `SkillVersionRef` as `version_ref`. Skill
provenance is either a promotion, naming the `ProposalId` that promoted it and,
when the content was measured as a candidate, the `CandidateRef`, or an
authoring Agent. A memory's provenance names the author, the
`AgentRevisionRef produced_by_revision_ref`, and the `ProposalId`.
`SupersedeMemory` carries `memory_id` and `superseded_by_id`.

### 9. Improver and selector instructions are ordinary agent configuration

The agents that propose and select candidates are ordinary Agents. Their
instructions are `PlatformHarnessConfiguration.instructions`, so changing them
is an Agent revision like any other, and they reach the platform only through
`RecordCandidate`, `OpenProposal`, and `RecordProposalVerdict` under policy.
Instruction text adapted from third-party work carries `InstructionSource {
source_uri, spdx_license_id, attribution_notice }` in the same configuration, so
the license obligation is pinned by the same digest as the text it covers.

## Alternatives Rejected

### A Session-scoped override of admitted values

Rejected. An override that exists only inside a Session's plan is not a durable
fact, so a score cannot point at it and a promotion cannot point back to it. It
also contradicts the rule that a Session runs one immutable plan.

### Minting an Agent revision per candidate

Rejected. A revision is the unit that an operator activates and reverts, and
minting one per trial would fill the revision history with configurations
nobody chose and make activation ambiguous. A candidate is a trial; a revision
is a decision.

### Scores on the proposal or session streams

Rejected. A score readable from a stream the improver can query is a yardstick
the improver can optimize. Keeping scores, rubrics, bindings, and the label
mapping in evaluation streams lets the run-history query stay score-free by
construction.

### Network egress open by default

Rejected. A declaration grants nothing, and an open default would let a
candidate under evaluation reach the stores that hold its own rubric and scores.
Absence is deny, as for delegation.

### Clipping a long field from the end only

Rejected. It hides the closing summary of a command's output, which is often
the evidence a verdict needs.

### Byte-exact quote checks

Rejected. Tool output arrives JSON-escaped, so a byte-exact check refuses
correct quotes and rewards a judge for copying escapes rather than reading
output.

### A second look after every decided verdict

Rejected. An unrequested follow-up with more of the run changed no verdict and
only adds cost. A judge reads more only when it asks.

### Letting an agent judge every class of change

Rejected. Absence of a verdict authority binding means a human member, and the
charter class cannot be relaxed, so an Agent cannot approve a change to its own
charter.

## Consequences

- Candidates, rubrics, comparisons, egress permissions, and verdict authorities
  are new streams. Until enforcement lands, each is a reviewable record without
  effect.
- An Agent with no egress permission on its chain has no network egress, and an
  Agent with no verdict authority binding on its chain has its proposals judged
  by a human member.
- Dispatch of `RecordCandidate` must resolve the base revision's editable
  surface and verify every edit against it and its caps.
- Dispatch of `RecordEvaluationResult` should verify that a finding's
  `settings_path` falls inside the `EditableSurface` of the evaluated
  revision, and must screen each finding against the comparison's withheld
  vocabulary before it can be cited anywhere an improver can read.
  The refusals are `EvaluationFindingOutsideEditableSurfaceError` and
  `EvaluationFindingMatchesWithheldVocabularyError`; neither names the term or
  rubric that matched.
- Dispatch of `RecordEvaluationResult` must check every citation against the
  evaluated run's full field after whitespace and JSON-escape normalization.
  It reads each cited field once however many citations point at it. The
  refusal is `EvaluationCitationNotFoundError`, which names no quote.
- The run-history query must render shortened fields head and tail with a
  `FieldClip`, and must serve the two reads a held judge needs: named fields
  in full, and a bounded literal search returning `(ordinal, field, window)`
  hits under a hit cap. Dispatch's citation check needs the same full-field
  read. All of them pass through the same label resolution and
  withheld-vocabulary screening as any other read. These read shapes are not
  defined in this change.
- The noise-floor projection over repeated results, and the query that reads
  it, are not defined in this change.
- Dispatch of `BindRubric` verifies the rubric version exists on a rubric that
  is not retired and that the judge differs from the subject.
- Rendering a run history must resolve the comparison's screening rubric
  versions and elide matching items before they reach the reader, and
  `OpenComparison` dispatch must screen the task.
- Library skill and memory content move out of line. Resolution fetches the
  bytes through the claim check and verifies the digest before use.
- `buf breaking` against `main` reports the type changes on
  `EvaluationResultRef` and `SkillVersionRef`. This is expected while
  `proto/trogonai/agents`, `proto/trogonai/evaluation`, and
  `proto/trogonai/library` remain excluded from codegen in `buf.gen.yaml`; no
  compiled caller observes the break.
- The Session execution plan is defined separately and must pin `candidate_ref`
  alongside `agent_revision_ref`.
- `SessionId` and `ProposalId` coexist with older messages that carry the same
  identifier as a bare string. A later migration can retire the strings.

## References

- [ADR#0024: Agent Platform Stream Topology](./0024-agent-platform-stream-topology.md)
- [ADR#0025: Agent Definition Data Ownership](./0025-agent-definition-data-ownership.md)
- [ADR#0031: Agent Implementation and Session Plan](./0031-agent-implementation-and-session-plan.md)
- [ADR#0063: An Agent Declares the Connections It Needs](./0063-agent-connection-declarations.md)
- [ADR#0068: A Reference Field Says It Is a Reference in Both Its Name and Its Type](./0068-reference-fields-say-they-are-references.md)
- [ADR#0069: Every Event Envelope Records Who Caused It and When Each Step Happened](./0069-event-envelope-records-issuer-and-times.md)
- [ADR#0071: What an Agent May Reach, How Far It May Go, and Whether It May Run at All Are Policy Bindings on a Subject](./0071-policy-bindings-on-a-subject-entitlements-ceilings-and-holds.md)
