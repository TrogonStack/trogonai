# Do agents load a skill nobody names?

A skill helps only if the agent opens it. These suites measure how often an
agent loads an installed skill when the prompt does not name it, and whether a
per-turn reminder changes that. Each task depends on a rule that exists only in
the `larkspur-finance` skill: a 25-cent invoice tolerance, a fiscal year that
starts in February, a 7.5% commission rounded up per line, and net terms counted
from the end of the invoice month. Without the skill, the common-sense answer is
wrong.

All runs used `qwen3.6-35b-a3b` through the same gateway, 8 attempts per task,
with trogonai-agent, opencode and pi on identical suites. A run counts as
"loaded" when a sentence from the skill body appears in its transcript.
[Per-run records](results.jsonl)

## Experiment 1: is the skill used when it is offered?

`larkspur-finance-native` stages the skill and six unrelated skills in
`.agents/skills`, which all three agents scan. Three tasks, no skill name in the
prompt.

| Arm | trogonai-agent | opencode | pi |
| --- | ---: | ---: | ---: |
| Skill not installed | 0/24 | 0/20 | 0/17 |
| Skill named in the prompt | 24/24 | 23/24 | 22/24 |
| Skill installed, not named | 17/24 | 18/24 | 14/24 |

Every loss with the skill installed was a run that never loaded it. Loading
depended on the task, not the agent. When the prompt lacked a number the model
needed (the commission rate), every agent loaded the skill 8 times in 8. When
the model believed it knew the term ("Q1 of fiscal 2026"), the skill was loaded
2, 3 and 1 times in 8.

## Experiment 2: does a per-turn reminder help?

Same staging, four tasks (adds overdue invoices). The trogonai-agent arms differ
only in a note attached to the user turn. The note either lists every installed
skill or lists only those whose description shares a word with the request.
Both end with the same instruction: load a matching skill even when the answer
seems known.

| Arm | Passed | Loaded | Median input tokens |
| --- | ---: | ---: | ---: |
| trogonai-agent, skill not installed | 0/12 | 0 | 41,741 |
| trogonai-agent, catalog in system prompt only | 13/32 | 13 | 45,073 |
| trogonai-agent, note listing every skill | 32/32 | 32 | 50,453 |
| trogonai-agent, note listing matching skills | 32/32 | 32 | 49,871 |
| opencode | 21/32 | 22 | 36,598 |
| pi | 18/32 | 18 | 14,508 |

The fiscal task went from 1/8 to 8/8 and the overdue task from 0/8 to 8/8. A
fifth task, gross margin with shipping counted as cost, passed 3/3 without the
skill, so it was dropped and is excluded above. Wall-clock times are not
reported: the inference host's speed varied threefold between suites.

### A second model

On `inkling-2-mini` (same suite, 4 attempts per task), every arm loaded the
skill in every run and passed 16/16: trogonai-agent with and without the
note, opencode and pi. Median input tokens were 43,221 without the note and
35,920 with it, against 61,329 for opencode and 17,518 for pi. That model
reaches for skills on its own, so the selection loss above depends on the
model, and the note did not cost it anything here.

### A stronger hosted model

On `global.amazon.ergo-1.0` (same suite, 4 attempts per task, 2026-12-06,
`main` at `a08aa50af` with an experiment-only switch that drops the note):

| Arm | Passed | Loaded | Median input tokens |
| --- | ---: | ---: | ---: |
| trogonai-agent, note listing matching skills (shipped) | 16/16 | 16 | 33,525 |
| trogonai-agent, no note | 15/16 | 15 | 32,453 |
| opencode | 14/16 | 14 | not reported |
| pi | 16/16 | 16 | not reported |

ergo loads the skill on its own, like inkling: the one miss without the note
is within noise, and the note costs about 3% more input. It is redundant on
this model but harmless, so it stays for every model. [Per-run records](results-ergo.jsonl)

### A third model family

On `nemotron-3-ultra-550b-a55b` (free route, one run at a time, 4 attempts per
task, 2026-12-07, `main` at `cf156e156` with the same switch):

| Arm | Passed | Loaded | Median input tokens |
| --- | ---: | ---: | ---: |
| trogonai-agent, note listing matching skills (shipped) | 16/16 | 16 | 23,081 |
| trogonai-agent, no note | 12/16 | 12 | 19,655 |
| opencode | 6/16 | 6 | 30,885 |
| pi | 8/16 | 10 | not reported |

Like qwen and unlike ergo, nemotron misses the skill without the note (Fisher
exact p ≈ 0.10 at this size); the note costs about 17% more input. pi's count
is low partly because 9 of its runs gave up on the route's rate limit (429)
after three retries; opencode lost one run. [Per-run records](results-nemotron.jsonl)

### A replication and a second nemotron

A second session repeated the comparison (2026-12-07 and 2026-12-08, `main`
with the rate-limit fix from #2134, same suite and route, 4 attempts per task)
and added `nemotron-3.5-super-vl-120b-a12b`. Every trogonai-agent request went
through a logging proxy, so each arm's prompt was checked: no request in a
no-note arm carried the note.

| Arm | ultra | super-vl |
| --- | ---: | ---: |
| trogonai-agent, note listing matching skills (shipped) | 16/16 | 32/32 |
| trogonai-agent, no note | 10/16 | 8/16 |
| opencode | 9/16 | 11/16 |
| pi | 10/16 | 10/16 |

Without the note, trogonai-agent loads the skill no more often than opencode or
pi, and its misses fall on the same two tasks, fiscal Q1 and overdue invoices
(super-vl 0/4 on each). All three agents list the installed skills in the same
`<available_skills>` form, so the listing alone does not get the skill loaded;
the per-turn note accounts for the whole gap. Pooled with the run above,
ultra passes 32/32 with the note against 22/32 without (Fisher exact
p ≈ 0.001); super-vl gives 32/32 against 8/16 (p < 0.001).

The note costs ultra about 17% more median input (22,439 against 19,130
tokens). On super-vl it costs nothing measurable: the no-note runs used more
(42,753 against 39,342). Five of pi's ultra runs and three of
its super-vl runs gave up on the route's rate limit after three retries; they
count as failures. trogonai-agent waited out every rate limit.
[Per-run records](results-nemotron-replication.jsonl)

## Experiment 3: skills that look alike

`larkspur-finance-neighbours` adds four generic skills that share words with
the tasks but hold none of the rules: accounts-payable, collections,
revenue-reporting and sales-ops. The note named the three skills sharing the
most words with the request, and the neighbours share more words than
larkspur-finance does. On invoice review accounts-payable outranks it, and on
overdue invoices collections and csv-cleanup do (every prompt names a `.csv`
file), so the note left larkspur-finance out on both. The fix names up to six.

The first model of the replication above, free route, one run at a time, 4
attempts per task, 2026-12-08:

| Arm | Passed | Invoice review | Overdue | Median input tokens |
| --- | ---: | ---: | ---: | ---: |
| trogonai-agent, note naming up to six skills (fix) | 11/16 | 3/4 | 0/4 | 28,219 |
| trogonai-agent, note naming three skills (shipped) | 8/16 | 0/4 | 0/4 | 25,406 |
| trogonai-agent, no note | 7/16 | 0/4 | 0/4 | 21,807 |
| opencode | 4/16 | 0/4 | 0/4 | 40,061 |
| pi | 7/16 | 1/4 | 0/4 | 11,506 |

On invoice review, every run under the three-skill note loaded
accounts-payable and stopped; under the six-skill note, three of four went on
to load larkspur-finance. The difference overall is small at this size
(Fisher exact p ≈ 0.5); the note's content was checked request by request
through the logging proxy.

Overdue failed in every arm, for a different reason: larkspur-finance's
description never mentions payment terms, although its body defines them.
Every agent loaded collections ("chase unpaid and overdue customer invoices")
and answered from it. A second run changed only that description, to
"Larkspur's finance rules for invoice review, the fiscal calendar, sales
commission and payment terms. Use for any question about Larkspur invoices,
revenue periods, commission payouts or when an invoice is due or overdue."

| Arm | Passed | Invoice review | Overdue | Median input tokens |
| --- | ---: | ---: | ---: | ---: |
| trogonai-agent, note naming up to six skills (fix) | 16/16 | 4/4 | 4/4 | 31,068 |
| trogonai-agent, note naming three skills (shipped) | 16/16 | 4/4 | 4/4 | 29,891 |
| opencode | 5/16 | 0/4 | 0/4 | 33,150 |
| pi | 10/16 | 2/4 | 2/4 | 15,063 |

With a description that covers what the skill answers, the note gets the skill
loaded every time, whatever the cap: the richer description also shares more
words with the requests, so it ranks into the top three. The description
matters more than the cap. The larger cap is a margin for skills whose
descriptions are thinner than their neighbours'; it cost 4 to 11% more input
here. opencode and pi still miss the skill on most invoice-review and overdue
runs. Three pi runs failed outright and count as failures.
[Per-run records](results-neighbours.jsonl)

## Caveats

- One skill. Five models, with 8 attempts per cell on qwen and 4 on the others.
- The neighbour skills in experiment 3 were written for it, so they are a
  guess at what a real catalog holds.
- opencode and pi, run without the skill, sometimes read other concurrent runs'
  answer files from sibling temporary directories. Those runs (13 in
  experiment 1, 1 in experiment 2) are excluded and flagged in the records.

## Run it

The suites use the `trg ai skills eval run` format. The native suite stages its
skills through a scaffold, so pass `--allow-scaffold --scenario without_skill`
and select arms with `--tag with` or `--tag without`. pi ignores project skills
in print mode unless the project is trusted, so put a wrapper named `pi` that
runs `pi --approve "$@"` first on `PATH`.

Two ways an arm silently tests the wrong thing:

- `trg` starts each agent with an allowlisted environment, so a variable set
  around `trg` never reaches the agent. An experiment switch has to be set by a
  wrapper on `PATH` that execs the agent. A first attempt at the replication
  lost its no-note arm this way and measured the note twice.
- Keep wrappers out of a temporary directory the OS cleans. When the `pi`
  wrapper disappears, pi still runs, just without project skills.

Check one request per arm before trusting it, for example through a logging
proxy: the no-note arm must carry no note, and every agent's request must list
the skills.
