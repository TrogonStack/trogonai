# Deploy the harness skill dashboard

The portable dashboard lives at `devops/grafana/dashboards/harness-skills.json`
under the [operational assets ADR](https://github.com/straw-hat-team/adr/blob/main/src/adrs/2078011537/README.md).
It shows successful skill-tool main-file reads by skill and their p50 and p90
read latency per chart interval. The read-panel legend sums the latency samples
in the selected time range. See the [skill metrics catalog](/reference/harness/skill-metrics) for
the counting rules and the data needed for the other measures.

## Connect the datasource

1. Send harness traces to a collector that writes to Tempo. See
   [Configure telemetry export](/reference/harness/telemetry#turning-it-on).
1. Use a Grafana Tempo datasource that supports TraceQL metrics and a Tempo
   backend that serves the [TraceQL metrics range query API](https://grafana.com/docs/tempo/latest/api_docs/#traceql-metrics).
   The dashboard defaults to six hours. Keep the selected range within the
   backend's metrics query limit and retained trace window.
1. If Tempo serves recent TraceQL metrics from the metrics-generator
   `local-blocks` processor, enable that processor and set
   `metrics_generator.processor.local_blocks.filter_server_spans: false`.
   The harness emits skill tool calls as internal child spans. The default
   `true` keeps only server and root spans, so recent skill reads never reach
   the dashboard queries.
1. To try the dashboard in Grafana, import the JSON and select the **Tempo**
   datasource. Set **Service** to the exported `service.name` if you override
   the harness default `trogonai`.

## Promote a revision through GitOps

1. From a TrogonAI checkout that contains the dashboard commit, render a
   ConfigMap. Use an exact commit SHA for a deployment.

   ```sh
   mise run grafana:render-harness-skills --revision "$dashboard_commit" --tempo-uid tempo > harness-skills.yaml
   ```

   The manifest records the full dashboard source SHA and defaults to the
   `monitoring` namespace and **AI Tools** folder. Use `--namespace` and
   `--folder` if your Grafana sidecar watches a different location. Run
   `mise run check:grafana` to render and validate the working-tree dashboard.
1. In the repository that owns the cluster, put the manifest in its existing
   dashboard provisioning directory under
   `devops/infra/gitops/clusters/<cluster>/configs/<unit>/app/` and add it
   to that unit's `kustomization.yaml`. The
   [live infrastructure ADR](https://github.com/straw-hat-team/adr/blob/main/src/adrs/6561361204/README.md)
   governs this GitOps change.
1. Render the consuming Kustomization and review its diff before merging the
   deployment change. After Flux reconciles, open **TrogonAI harness skills**
   in the **AI Tools** folder in Grafana and confirm the default datasource
   resolves.

## Verify and roll back

1. Select a time window around a controlled run and a service name with no
   unrelated traffic. Read skill A twice, skill B once, and one of A's ancillary
   resources. Read A again in a second session. Wait for telemetry export and
   ingestion.
1. Verify Grafana shows three reads for A and one for B. The ancillary read
   adds no sample. Check p50 and p90 against the observed span durations for
   the same chart interval. Tempo estimates these quantiles from buckets, so
   the plotted values can differ from the original durations.
1. To roll back a dashboard update, revert its deployment change in the cluster
   repository and let Flux reconcile the prior ConfigMap. The dashboard UID
   stays the same across revisions.
