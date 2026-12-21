# Harness skill metrics

Use this catalog to decide what to measure for each skill, why it matters, and what evidence a dashboard needs. See the [harness telemetry export reference](/reference/harness/telemetry) for the spans, metrics, and settings the harness exposes.

See [why we measure harness skills](/architecture/harness/skill-metrics-rationale)
for the decisions each measure informs and how to interpret changes.

Use the [dashboard deployment guide](/how-to/harness/deploy-skill-dashboard) to visualize successful skill reads and their latency.

## Measures

| Measure | What to measure | Why it matters | Telemetry coverage |
| --- | --- | --- | --- |
| Usage | Per skill and calendar day, count logical invocations, distinct users, and distinct sessions. | Track usage trends and see whether newly introduced skills get used. | Successful main-file reads and distinct observed sessions are derivable from traces. Full invocation counts need coverage across entry points, and user counts need a stable user key. |
| Retention | Per skill, count users who invoked it on at least three distinct days in a rolling 28-day window. For a rate, divide by distinct eligible users who invoked that skill at least once in the same window. | Inform the recommended skill list with evidence of repeat use. | Requires a tenant-scoped, opt-in pseudonymous user key and at least 28 days of user-day activity. Label partial windows. |
| Reach | Count distinct users per plugin and invocations per team over the selected window. Use the plugin and team associated with the invocation at that time. | See which teams have adopted a plugin and where adoption is concentrated. | Requires resolved skill-to-plugin ownership and user and team identity. Show unattributed invocations separately. |
| Co-use | Count sessions containing each unordered pair of distinct skills in the selected window. Count a pair once per session, even when either skill is invoked repeatedly. | Discover workflows that combine skills. | Named skill reads and conversation IDs can show observed co-use. Full coverage needs logical invocation telemetry. |
| Cost | Report provider-billed session cost before and after each invocation, in USD. Show the intervals, missing billing, and overlap between invocations. | Compare spending before and after a skill change using comparable workloads and versions. | Model-request spans provide provider-reported cost where available. The split shows when spending occurred. Direct cost attribution needs invocation links. |
| Context | Count the input tokens that admitted skill content adds to the next model request, accounting for truncation. Use that model's tokenizer or label the value as an estimate. | Find skills that consume enough context to crowd out other input. | Provider token totals cover the request as a whole. Per-skill contributions need measurement where content is admitted to the request. |
| Latency | Report median (p50) and 90th-percentile (p90) wall time with the sample count. For the initial view, measure the elapsed time of successful main-file reads. | Find slow skills and see whether slow loads affect a minority of invocations. | Main-file read duration is available on tool spans. Logical invocation timing across entry points needs additional coverage. Measuring task completion needs its own start and end events. |
| Errors | Count failed tool calls after an invocation and report the share of observed invocations followed by a failure. Show policy refusals and skill-load failures separately. | Prioritize recurring failures and usability friction for triage. | Tool outcomes and span timing support a view of later calls. Compare calls on the same agent branch through the next invocation or turn end and report ambiguous ordering. |
| Tools and models | Record the tools a skill calls and the models that run it. Prefer the reported response model and label any fallback to the requested model. | Identify dependencies when a tool or model changes. | Tool and model spans show activity in the same observation window. Dependency claims require an explicit link to the invocation. |
| Versions | Report the resolved plugin versions seen at runtime and each version's share of observed invocations. Keep unknown versions visible. | Measure how fast a fix reaches actual use after release. | Requires the resolved plugin identity and version on the invocation. The exported service version describes the harness. |
| Agent | Count invocations by stable agent identity and retain the relationship between subagents and their parent agent. | Compare skill use across agents. | Turn spans carry an agent name. Comparisons need stable identities across runs. A process-local subagent number identifies work within one process. |
| Installs | Count plugin add and remove commands by plugin and outcome. Track effective installs and removals so failures, retries, and reinstalls can be interpreted. Compare installs with use in the same cohort and window. | See whether installed plugins are actually used. | Requires lifecycle records with the plugin identity and effective change. One generic `install_skill` span can cover multiple skills. |

## Counting rules

- Use a logical invocation for a successful skill activation, including an
  explicit prompt selection or an agent-initiated load. Count pagination and
  ancillary resource reads as part of the same activation. Count a deliberate
  repeat activation as a separate invocation.
- Label the trace-based proxy **skill reads**. Deduplicate successful named
  `skill` tool spans by trace and span ID and exclude spans with
  `gen_ai.skill.resource.name`. Prompt selections take a separate path.
- Use `gen_ai.conversation.id` to group observed sessions across turns. Report
  missing session IDs, the time window and time zone, which invocation paths
  the data covers, and any sampling or export gaps that affect the counts.
- Keep user and session identifiers out of metric labels. The catalog covers
  activity observed with telemetry enabled.
- Set dashboard targets after a representative baseline. Record the owner,
  population, denominator where applicable, measurement window, and review
  date for each target.
