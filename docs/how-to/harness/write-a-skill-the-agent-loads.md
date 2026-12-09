# Write a skill the agent loads

A skill helps only when the agent opens it. Before a request, the agent sees
each installed skill's name and description, never its body. If neither names
what the request is about, the agent answers from what it already believes,
even when the skill says something different. Write the description so it
names the topics the skill's rules cover.

## Where skills live

A skill is a directory holding a `SKILL.md` file. The harness reads skills from
`.trogonai-agent/skills`, `skills`, `.agents/skills`, `.claude/skills`,
`.codex/skills`, `.opencode/skills` and `.claw/skills` in the workspace and its
parent directories, and from the matching directories under your home
directory.

`SKILL.md` starts with a frontmatter header:

```markdown
---
name: larkspur-finance
description: >-
  Larkspur's finance rules for invoice review, the fiscal calendar, sales
  commission and payment terms. Use for any question about Larkspur invoices,
  revenue periods, commission payouts or when an invoice is due or overdue.
---

# Larkspur finance rules
...
```

The name may hold no `/` or `\` and is at most 256 bytes. Give it the same
name as the directory, because other tools that read the same directories
require it. The description may be a plain value or a `>`, `>-` or `|` block,
and is at most 4 KiB once decoded.

## How the agent picks a skill

Every turn, the harness compares the words in the request with the words in
each skill's name and description. It ignores case, words shorter than three
letters and common words such as "the" or "should", and treats "invoices" as
"invoice". A note beside the request names the skills sharing the most words
with it, up to six, and tells the agent to load one that covers the request
even when it thinks it already knows the answer.

That note is the only nudge the agent gets beyond the catalog. A skill whose
description shares no word with a request is never named in it, and the
agent loads it only if it decides to on its own. When several skills share
words with the request, those sharing the most come first, so a generic skill
with a broad description can push a specific one down or out.

## Write the description

- **Name every topic the rules cover**, in the words a person asking would use.
  If the body defines payment terms, write "payment terms" and "due or
  overdue" in the description, not only "invoices".
- **Name the terms the skill redefines.** A model that thinks it knows "Q1" or
  "Net 30" will not look them up unless the description says the skill
  covers the fiscal calendar or payment terms.
- **Say when to use it**: "Use for any question about …" followed by the kinds
  of request it answers.
- **Keep it to what the skill answers.** Words that appear in every request,
  such as a file type every task uses, match everything and tell the agent
  nothing.

## What this changed in a test

In the [look-alike skills experiment](https://github.com/TrogonStack/trogonai/blob/main/experiments/harness-benchmarks/skill-triggering/README.md#experiment-3-skills-that-look-alike),
a finance skill sat beside generic accounting skills that shared more words
with the requests. Its first description, "invoice review, the fiscal
calendar and sales commission", never mentioned payment terms. Every agent
answered the overdue-invoice task from a generic collections skill instead,
and failed it in every run.

Changing only the description to the one shown above got the skill loaded on
every run, and trogonai-agent passed 16 of 16 tasks, against 11 of 16 with the
old description. A richer description also shares more words with the
requests, so the skill ranks near the top of the note instead of depending on
how many skills the note can hold.
