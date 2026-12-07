# Run your first Harness turn

Ask the command-line agent to explain a failing test. Then start a second
process and use the session ID from the first answer to ask for a regression
test. This exercise uses a short test report as input and needs no file tools.

## Before you start

You'll need `jq`, the `trogonai-agent` binary, and access to a model provider.
The commands below select the built-in Anthropic route for these turns. Make
`ANTHROPIC_API_KEY` available to the process, or set `model_provider` below
to a provider already configured in your profile.
[Provider settings and credentials](../../reference/harness/formats.md#configured-providers)

If you're building the CLI from source, run this from the repository root.

```sh
mise exec -- cargo build --locked --manifest-path rsworkspace/Cargo.toml \
  -p trogonai-harness-cli --bin trogonai-agent
export PATH="$PWD/rsworkspace/target/debug:$PATH"
```

## Ask about a failing test

Start in a temporary directory so the exercise has its own workspace.

```sh
work_dir=$(mktemp -d)
cd "$work_dir"
model_provider=anthropic

trogonai-agent ask --provider "$model_provider" --json -- \
  'A calendar test expected 28 days for February 1900 and got 29. Explain the likely bug in one sentence. Use only this report.' \
  > first-turn.json

jq '{exit_code, final_output, session_id}' first-turn.json
```

On a successful turn, `exit_code` is `0` and `final_output` contains the
answer. Look for the century exception in the explanation. A year divisible
by 100 is a leap year only if it is also divisible by 400.
If the command fails, inspect `jq '{exit_code, error}' first-turn.json`.
Exit code 3 means the credential is missing or was refused.
[Headless exit codes](../../reference/harness/headless-output.md#exit-codes)

## Continue the same conversation

```sh
session_id=$(jq -er '.session_id' first-turn.json)
trogonai-agent ask --provider "$model_provider" --resume-id "$session_id" --json -- \
  'Give me a February test case that exercises the other side of that century rule. Include the expected number of days.' \
  > follow-up.json

jq '{session_id, final_output}' follow-up.json
```

The session ID should match across both result files. A year such as 2000
with an expected 29 days exercises the other side of the rule. You supplied
only the follow-up question to the new process. The Harness loaded the
earlier turn from the saved session.

The JSON results are in the temporary directory. The CLI also keeps the
conversation in its session store. To see the agent edit the function and
verify the repair, explore the [calendar task contract](../../product/harness.md#give-the-agent-a-definition-of-done).
