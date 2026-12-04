# Judge evidence contract fixtures

This suite exercises the run-history clip metadata a judge reads and the
evidence shapes it records, as [ADR#0072](../../../docs/adr/0072-agents-improve-through-recorded-candidates.md)
Decision 5 describes:
`trogonai.session.sessions.queries.v1alpha1.RunMessage` and `RunToolCall`
clips, and `trogonai.evaluation.bindings.v1alpha1` `Score` abstentions and
`Finding` citations.

## Run the suite

```sh
mise run --skip-tools proto:validate -- --suite judge_evidence
```

## Descriptor guarantees

| Contract | Local validation |
| --- | --- |
| Clips | `truncated` is set exactly when a clip is reported: `text_clip` on a message, `input_clip` or `result_clip` on a tool call. A clip cuts a non-empty span. |
| Abstention | A reason is required. Each requested piece of evidence is a location or a literal search, and a location names a positive ordinal. |
| Citation | A citation names a positive ordinal, a defined field, and a non-empty quote. Whether the quote occurs in the run is checked at dispatch, not here. |
