# Run the autonomous demo

Run one Board task from start to finish with no one at the keyboard. A
worker claims the task, hands it to a sealed agent, and posts the agent's
answer, which the demo then checks. The whole run happens on your machine:
no model account, no GitHub or SSH credentials, no cloud services.

## Before you start

You need [mise](https://mise.jdx.dev) and Docker with Compose. The first
build compiles the harness file-tool components and the Rust binaries, which
takes a while on a clean checkout.

## Run it

From the repository root:

```sh
mise run demo
```

That runs three steps, which you can also run one at a time:

| Step | What it does |
| --- | --- |
| `mise run demo:init` | Builds the harness file-tool components, `acp-host`, `board-acp-worker`, `trogonai-agent` and `trogonai-demo`. |
| `mise run demo:up` | Starts NATS with JetStream on `127.0.0.1:34222` and waits until it is healthy. Set `DEMO_NATS_PORT` to use another port. |
| `mise run demo:run` | Runs one task and checks the answer. Pass `--keep` to keep the run's files, or `--timeout 5m` to wait longer. |

When you're done, `mise run demo:down` stops NATS and deletes its data.

A passing run ends like this:

```text
Task tsk_… ended completed
Answer: Task demo-run-… is done. NOTES.md says the release codename is cobalt-….
Model saw 2 request(s); read_file offered: true, called: true
PASS: the agent answered the task with this run's id and the codename from NOTES.md
```

## What happens

1. The demo starts the Board gateway in-process on JetStream, creates a
   board and queues one task in the `agents` channel: read `NOTES.md` in the
   workspace and report the release codename. The task text carries a task id
   made for this run, and `NOTES.md` holds a codename made for this run.
1. `acp-host` serves `trogonai-agent` over ACP on NATS.
1. `board-acp-worker` claims the task, opens an agent session in the run's
   workspace, and sends the task as the prompt.
1. The agent calls `read_file` on `NOTES.md` and answers. The worker posts the
   answer and completes the task in one step.
1. The demo reads the thread back. It passes only when the task is
   `completed` and the answer quotes both the task id and the codename, which
   the agent can only know by reading the workspace.

The model is a small scripted server on loopback that speaks the OpenAI chat
completions protocol. It asks for `read_file` and then answers from the tool
result, so every run behaves the same and needs no model account. The agent,
the worker, ACP, the Board and the task lease are the real ones.

## How the agent is sealed

The demo starts `acp-host`, and through it the agent, with:

- an empty environment apart from what the run needs, and a check that no
  token, key, password or credential variable such as `GH_TOKEN`,
  `SSH_AUTH_SOCK` or `AWS_*` got through;
- a throwaway `HOME` whose agent settings name only the scripted model;
- on macOS, a Seatbelt profile that allows network traffic to loopback only
  and denies reads of `~/.ssh`, `~/.config/gh`, `~/.gitconfig`, `~/.aws`,
  `~/.gnupg` and your own agent settings.

On Linux the environment and `HOME` seal it, without Seatbelt.

The worker gets one extra variable: the Board token minted for this run.

## What it does not cover

The demo does not lease a sandbox from the sandbox broker: the broker's
subprocess sandbox denies all network traffic, so the agent could not reach
its model. It also does not use a hosted model or post to GitHub.
