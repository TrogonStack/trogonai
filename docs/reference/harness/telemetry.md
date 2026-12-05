# Telemetry export

The agent can send what it did to an OpenTelemetry collector as OTLP/HTTP:
one trace per turn, cumulative metrics for model requests, token usage,
tool calls and turns, and events for the project instruction files each turn
ran under. It is off unless you turn it on, and nothing a person typed leaves
the machine: no prompts, answers, tool arguments, tool results, instruction
text or absolute file paths. The one path sent is an instruction file's,
relative to the workspace (or starting with `~/` under home).

For the product measures, their rationale, and coverage gaps, see
[Harness skill metrics](/reference/harness/skill-metrics).

## Turning it on

Exporting needs the switch and a destination:

```sh
export TROGONAI_AGENT_TELEMETRY=1
export OTEL_EXPORTER_OTLP_ENDPOINT=https://collector.example
```

The switch is separate from the standard variables on purpose. They are often
set for other tools in the same shell, and an agent should not start sending
its work somewhere because a different program was configured to.

| Variable | Effect |
| --- | --- |
| `TROGONAI_AGENT_TELEMETRY` | `1` turns exporting on. Anything else leaves it off. |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | Base URL; `/v1/traces`, `/v1/metrics` and `/v1/logs` are appended. |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`, `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` | Per-signal URLs, used exactly as given. |
| `OTEL_TRACES_EXPORTER`, `OTEL_METRICS_EXPORTER`, `OTEL_LOGS_EXPORTER` | `none` turns that signal off. |
| `OTEL_EXPORTER_OTLP_PROTOCOL` (and per-signal) | Only `http/protobuf`, the default. Anything else turns exporting off with a message. |
| `OTEL_EXPORTER_OTLP_HEADERS` | `key=value,key=value`, percent-decoded; sent with every request. |
| `OTEL_EXPORTER_OTLP_TIMEOUT` | Milliseconds one export may take, retries included. Default `10000`. Traces, logs and metrics go out at the same time, so an endpoint that hangs holds back only its own signal. |
| `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES` | Resource attributes. `service.name` defaults to `trogonai`. |
| `OTEL_SDK_DISABLED` | `true` turns exporting off whatever else is set. |
| `TROGONAI_AGENT_OTLP_EXPORTER_COMPONENT` | Path to an exporter component to use instead of the one the binary carries. |

Every process also reports `service.version` and a random
`service.instance.id`, so two runs never add into one series.

## How it runs

The exporter is the `otlp-exporter` WebAssembly component
(`trogonstack:trogonai-telemetry`, see [component delivery](/reference/harness/component-delivery)).
It runs on a thread of its own and may only `POST` to the configured
endpoints' origins. Records are buffered, sent every 10 seconds, and sent once
more when the process exits, waiting at most 2 seconds for the collector. A
collector that is slow or down never delays a turn: records past the buffer
are dropped.

Retries follow the OTLP specification: only `429`, `502`, `503` and `504` are
retried, `Retry-After` in seconds is honoured, and backoff is exponential with
jitter.

## An agent running as a component

The `core` world (and so `embed`) and the `terminal` world import
`trogonstack:trogonai-telemetry/sink`.
The agent asks `sink.enabled` once per process and, when the host says yes,
hands every record to `sink.submit`; the host converts it back and gives it
to the `TelemetrySink` the application configured, so a component session is
recorded exactly as a native one is. `trogonai-harness-wasmtime-host`'s
`HostState::with_telemetry_sink` sets that sink; without one, `enabled`
answers no and the component records nothing. The component never exports:
the application chooses the exporter, as it would natively.

`trogonai-harness-wasmtime-host`, the standalone runner, reads the same
variables as `trogonai-agent` and gives the exporter it starts to the
component it runs, in every world and in `headless`. It carries no exporter
component of its own, so `TROGONAI_AGENT_OTLP_EXPORTER_COMPONENT` must name
a built `trogonai-otlp-exporter.wasm`; without one it says so on standard
error and runs without exporting.

A brokered MCP call carries the tool call's `traceparent` too:
`selected-tool.call` takes it, and the host's broker owner receives it on
`BrokerRequest::Call` to send as the request's `_meta.traceparent`.

## Continuing a client's trace

Over ACP, a client that is itself traced can make each turn part of its own
trace: it sends W3C Trace Context in the prompt request's `_meta`, under the
root keys `traceparent` and `tracestate`. These are the keys MCP reserves
(SEP-414) and ACP's `_meta` propagation proposal reserves.

```json
{"sessionId": "...", "prompt": [...],
 "_meta": {"traceparent": "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"}}
```

The turn's span then has the client's trace id, with the client's span as its
parent, and `tracestate` is carried through unread. A prompt without
`traceparent`, or with one the recommendation says not to continue (version
`ff`, all-zero ids, uppercase hex), starts its own trace; a bad value never
fails the prompt. Either way, each turn links to the session's previous turn.

## What is sent

Spans, one trace per turn:

- `invoke_agent trogonai`: the turn, with its outcome and the session as
  `gen_ai.conversation.id`, linked to the session's previous turn.
- `chat {model}`: each model request, retries included, with provider, usage
  the provider reported, and finish reason or error type.
- `execute_tool {tool}`: each tool call, including calls policy refused. A
  `skill` call that loaded a skill is named `execute_tool skill {skill}` and
  carries the skill's catalog name as `gen_ai.skill.name`, as the
  conventions' skill-load refinement asks. A call that read one of a skill's
  resources is named `execute_tool skill {skill} {resource}` and also
  carries the resource's skill-relative path, such as
  `references/review_policy.md`, as `gen_ai.skill.resource.name`, as the
  resource-read refinement asks. Neither carries
  `gen_ai.skill.source.uri`: a local skill's source is a path on the user's
  machine.

Events, as log records with an `event_name` and the trace and span ids of the
span they happened in. OpenTelemetry is retiring the span-event API in favour
of these (OTEP 4430); a backend that joins logs to traces shows them beside
that span. Each has a one-line body for a person reading the log, such as
`truncated AGENTS.md`. Some log backends collapse records that share a
timestamp and a body (Loki keeps one per stream, timestamp and line), so the
bodies of events written at the same moment differ: two files named
alike, such as two `AGENTS.md` outside the workspace and home, read
`AGENTS.md` and `AGENTS.md #2`.

- `trogonai.first_output`: when a model request's first output arrived,
  under that request's `chat` span.

- `trogonai.context.rule`: one per project instruction file (`AGENTS.md`) a
  turn looked at, when the turn opened (`load_reason=turn_start`) or when a
  tool call touched a path under the file's directory
  (`load_reason=tool_target`). It says what became of the file
  (`action=loaded|truncated|omitted`, with `omission_reason` when it was left
  out), its `path` (`.` for the workspace itself and `~` for home itself,
  as in `omission_reason=home_outside_workspace`), `scope` for a file shown (`global`, `ancestor`, `workspace`, `subtree`),
  `bytes` shown, `observed_bytes` when cut short, and `revision`, the SHA-256
  of what the model saw. Never the file's text. At most 32 left-out files
  are reported per selection, the same records the provider keeps; beyond
  that only the model's notice counts them.

Metrics, cumulative:

- `gen_ai.client.operation.duration`, `gen_ai.execute_tool.duration`,
  `gen_ai.invoke_agent.duration` (histograms, seconds).
- `gen_ai.client.inference.usage.input_tokens`, `.output_tokens`,
  `.cache_read.input_tokens`, `.cache_write.input_tokens`,
  `.reasoning.output_tokens` (only counts the provider reported).
- `trogonai.inference.billed` (what a provider reported billing, in millionths
  of a US dollar) and `trogonai.inference.unreported_usage` (requests whose
  usage was not reported).

No metric is labelled with a session, so the number of series stays bounded.
The `gen_ai.*` names follow the OpenTelemetry generative-AI conventions, which
are still in development and may be renamed in a later release.
