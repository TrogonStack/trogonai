# Why measure harness skills

Skill maintainers need evidence to decide which skills to recommend, where to
improve them, and whether a release reached the people who use it. The
[skill metrics catalog](/reference/harness/skill-metrics) defines each measure
and identifies the telemetry it needs.

## Usage

Daily invocations show how often a skill gets called. Daily users and sessions
show whether that activity is spreading. A new skill with more invocations
and the same number of users may have become part of one team's routine.
Growth across users and sessions gives a maintainer a reason to look for
broader adoption. Compare the same invocation paths over time so an
instrumentation change does not look like a change in demand.

## Retention

Use on separate days indicates whether people come back after their first
experience. The three-days-in-28 measure gives maintainers a signal for the
recommended skill list that is less sensitive to a single heavy session.
Read repeat use alongside the size of the eligible cohort and the skill's
expected cadence. A skill for a monthly release may be valuable even if few
users run it on three separate days.

## Reach

Distinct users per plugin show how far a package has spread. Invocations per
team show where the work happens. If one team accounts for most activity,
maintainers can ask that team what made the plugin useful and investigate
whether other teams have different needs or trouble discovering it. A team
with no observed activity may have a coverage gap, so compare reach with
known membership and telemetry coverage.

## Co-use

Skills that repeatedly appear in the same session can reveal a workflow
worth documenting. For example, if a release-check skill and a release-notes
skill often appear together, maintainers can investigate whether a shared
guide would help. Popular skills may co-occur simply because many sessions
use them. Consider how often each skill appears on its own before drawing
conclusions about the pair.

## Cost

Session spending before and after invocation helps maintainers investigate
the cost of a skill change. Added instructions might reduce model retries,
or a newly suggested tool might trigger more inference. Compare similar tasks
across skill versions and look at the actual model requests. A change in
provider, model, workload or billing coverage can explain a change in the
same comparison.

## Context

Skill content competes with conversation history, project instructions and
tool output for the model's input budget. Added input tokens highlight
skills that may benefit from a shorter main file or from loading reference
material only when needed. Measure what reaches the model so the signal
reflects truncation and prior loads.

## Latency

The median describes a typical skill read. The 90th percentile shows delays
that affect a smaller share of reads and can still interrupt a workflow.
When the median holds steady and p90 rises, inspect the slow reads before
tuning the common path. Check the sample count and the measured boundary.
The initial dashboard times skill-tool reads, so its results guide work on
loading the skill.

## Errors

Failures after a skill invocation help prioritize recurring friction. A
cluster of failures involving the same tool can lead to a reproduction of
an unclear instruction, missing prerequisite or tool issue. Follow the
trace to establish which action failed and whether it was related to the
skill. Separate policy refusals so expected enforcement stays visible.

## Tools and models

Knowing which tools and models support a skill helps maintainers decide
what to retest when a tool changes, a model is upgraded, or a provider
retires a model. Use work explicitly linked to the invocation to establish
dependencies. Activity observed later in the same turn can help form a
hypothesis for investigation.

## Versions

A published fix helps users once the updated plugin runs in their sessions.
Runtime version share shows how quickly the fixed release reaches them.
Use it when evaluating a fix and when deciding whether to investigate
updates that have stalled. Compare each version over the same observation
window, keeping unknown versions visible.

## Agent

Invocation counts by agent help distinguish a generally useful skill from
one serving a particular workflow. If one agent uses a skill heavily and
another rarely invokes it, investigate their tasks, skill access and
invocation paths before standardizing how the skill is used. Comparing
agents requires stable identities and comparable coverage.

## Installs

Install and removal activity shows how plugins are distributed. Comparing
installs with use in the same cohort helps reveal where follow-through
breaks. Successful installs with little subsequent use can prompt a check
of discoverability, onboarding or whether users needed the skill in that
window. Reinstalls and failed commands help explain changes in command
volume without a matching change in adoption.
