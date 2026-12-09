# Do agents find a skill's own files?

A skill keeps its details in files beside `SKILL.md` and names them by
relative paths: `references/rates.md`, `scripts/seal.py`. Those paths are
relative to the skill, not to the workspace. This suite measures whether an
agent resolves them correctly, and what it costs when it does not.

`harbor-freight-native` stages the `harbor-freight` skill and six unrelated
skills in `.agents/skills`. The skill's `SKILL.md` holds no answers; each task
needs a different kind of file from it:

| Task | File it needs | Answer |
| --- | --- | --- |
| rate | `references/rates.md` | 669 |
| zone | `references/zones/eu.md` (nested) | 17.5% |
| template | `assets/quote-template.json` | the template's field names |
| seal | `scripts/seal.py`, which has to be run | `HFS-0833E7A31F` |

Every task runs twice: once naming the skill in the prompt, which makes the
trogonai-agent CLI preload `SKILL.md` into the turn, and once without, so the
agent has to call its skill tool itself.

## Experiment: what trogonai-agent says when a skill loads

Four builds of trogonai-agent differ only in what follows the `SKILL.md`
text when it loads, against opencode and pi on the same model and suite. 4
attempts of 8 cases per arm.

- **off**: the text alone (main before this change).
- **rel**: "Paths this skill mentions are relative to the skill, not the
  workspace. Read them with skill(name, resource)." No directory.
- **dir**: a `Skill directory:` line and the same note, before the text, as
  Claude Code and pi do.
- **spec**: after the text, the directory, the note and a `<skill_resources>`
  list of the skill's files, in the shape the
  [Agent Skills client guide](https://agentskills.io) gives
  (opencode emits the same shape).

"Not found" counts tool results that reported a missing path: reads of
`references/rates.md` against the workspace, and the like.

### `qwen3.6-35b-a3b`

| Arm | Passed | Not found | Tool calls per run | Median input tokens |
| --- | ---: | ---: | ---: | ---: |
| off | 29/32 | 70 | 13.8 | 64,890 |
| rel | 32/32 | 23 | 8.2 | 37,158 |
| dir | 32/32 | 11 | 8.4 | 38,109 |
| spec | 32/32 | 7 | 7.0 | 36,323 |
| opencode | 32/32 | 60 | | 42,405 |
| pi | 32/32 | 230 | | 21,599 |

Without a hint, qwen read `references/rates.md` and its siblings against the
workspace, missed, then searched with `**/rates.md`-style globs until it found
them; three runs gave up or wrote the wrong shape. With the spec trailer it
read the right file first: half the tool calls and 44% less input than off.

### `global.amazon.ergo-1.0`

| Arm | Passed | Not found | Tool calls per run | Median input tokens |
| --- | ---: | ---: | ---: | ---: |
| off | 32/32 | 0 | 5.8 | 30,794 |
| rel | 32/32 | 0 | 5.4 | 27,659 |
| dir | 31/32 | 0 | 5.5 | 29,126 |
| spec | 32/32 | 0 | 5.3 | 29,097 |
| opencode | 32/32 | 1 | | |
| pi | 32/32 | 0 | | |

The stronger model already read every resource through the skill tool,
using the location the skill catalog advertises; the hints change little. The
one dir failure is an arithmetic slip (769 for 669) after reading the right
table. opencode and pi token counts did not come through on this route.

### The shipped trailer

The change that shipped renders the spec arm's shape, with the listing capped
at 50 files and 2 KiB of names. Rerun on qwen with the same suite and 4
attempts: **32/32 passed, 6 not found, 7.0 tool calls per run, 36,050 median
input tokens**, matching the spec arm.

[Per-run records](results.jsonl)

## Caveats

- One skill, workspace-staged. A skill installed outside the workspace is
  where a missing directory would hurt most, and is not covered here.
- Tool-call counts come from trogonai-agent's own transcript; opencode and pi
  record theirs differently, so those cells are blank. "Not found" counts any
  missing-path message, so pi's count includes its own retries' wording.
- Wall-clock time is not compared: ergo took about 150 s per run on this
  route, qwen about 33 s, and both varied between batches.

## Run it

The suite uses the `trg ai skills eval run` format and stages its skills
through a scaffold, so pass `--allow-scaffold --scenario without_skill`.
pi ignores project skills in print mode unless the project is trusted, so put
a wrapper named `pi` that runs `pi --approve "$@"` first on `PATH`. Move each
finished run out of the shared temporary directory before starting the next,
so no agent can read another run's answers.
