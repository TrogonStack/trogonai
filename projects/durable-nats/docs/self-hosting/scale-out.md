# Scale the engine tier under load

Use this procedure to add engines to an existing JetStream cluster while
keeping its request partition count and replica placement stable. Run each
engine against the same broker account. Keep the HTTP listener behind the
[trusted gateway](../self-hosting.md#broker-permissions).

## Choose a layout before first use

Set the partition count for the largest planned engine tier before the first
write. For example, 48 partitions allow a deployment growing from three engines
to six to retain eight partitions per engine even if an operator later chooses
disjoint assignments. Changing the count changes routing and stops startup
against the existing stream.

Start each engine with identical arguments. This example requires three
replicas on both the request stream and the state bucket.

```sh
durable-nats connect-serve --nats-url "$NATS_URL" \
  --partitions 48 --partition-concurrency 4 --replicas 3
```

- Omit `--subscribe` to pull from every partition. Each engine keeps at most
  one pull outstanding per partition. JetStream assigns deliveries to waiting
  engines. A new engine participates as soon as it issues pulls.
- `--partition-concurrency` accepts 1 through 64 and defaults to 1. Four lets
  an engine overlap independent origins while waiting for broker replies. It
  caps active and queued NATS deliveries at four per partition per process.
  The shared consumer allows twice that many unacknowledged requests across
  the entire engine fleet, leaving room for delayed retries. Adding engines
  does not increase this fleet-wide ceiling. Same-origin work can occupy all
  slots.
  Keep concurrency and `--max-deliver` identical across the fleet because
  the last consumer configuration applies to every engine.
- Each local partition loop serializes deliveries for an origin. HTTP calls
  and other engines can race. A conditional write commits one revision and
  conflicts retry against fresh state. Under contention, commit order can
  differ from submission order. See [admission limits](../admission.md).
- `--replicas` accepts 1 through 5. An explicit value sets both new resources
  and rejects a mismatch on either existing resource. Omitting the flag
  preserves existing counts and creates missing resources with one replica.
  The flag does not select availability zones. Configure zone-aware placement
  on the broker and check it independently.

## Add or remove engines

1. Check that both streams have a leader and two current followers, each on
   a different zone's server. Check every partition's durable consumer,
   including its filter, delivery cap and acknowledgement limit. Use the
   NATS CLI with a context for the intended cluster.

   ```sh
   nats stream info WORKFLOW --json
   nats stream info KV_WORKFLOW_STATE --json
   nats consumer info WORKFLOW workflow-consumer-0 --json
   ```

1. Start the additional engines with the original flags. Wait for the startup
   message before adding each HTTP listener to the load balancer. Check each
   listener directly with [engine discovery](../compatibility.md).
1. While requests continue, check the NATS transport spans on the new engines,
   per-engine HTTP request counts, consumer backlog and acknowledgement
   pressure. Require evidence of completed work on added engines. A waiting
   pull or healthy listener alone cannot show load distribution.
1. To roll back, remove each added HTTP endpoint from the load balancer, then
   send SIGTERM to that process. Keep a live subscriber on every partition.
   The server allows ten seconds to drain in-flight NATS requests. An abrupt
   loss leaves unacknowledged deliveries eligible for redelivery after the
   consumer's `ack_wait`, subject to its delivery cap. Use stable operation IDs
   when retrying. Reconcile uncertain external effects before replay.

The [shared partition test](../../tests/shared_partition_live_test.rs) checks
that two processes answer requests on one partition, retained IDs survive
contention, and a surviving engine handles an unacknowledged delivery after a
process dies. It uses one broker. Zone loss also requires a replicated cluster
and a surviving majority for both streams.

## Add JetStream capacity separately

1. Add a server with durable storage, the same cluster name and routes, and
   the correct zone tags. Verify membership, available space and zone
   eligibility before moving data. A join alone leaves existing replicas in
   place.
1. For an intentional replacement, back up the streams and confirm all
   replicas are current. Ensure the intended replacement is eligible under
   the placement rules. With a healthy quorum, use
   `nats stream cluster peer-remove WORKFLOW "$OLD_PEER"` to request
   replacement of one peer. Check the selected server, zone and catch-up
   state in stream info. Stop if the cluster cannot place a compliant replica.
1. Wait for full replication before moving any other peer. Repeat for
   `KV_WORKFLOW_STATE` only when necessary. Recheck consumer health and
   pending requests after the move. Keep the old server available until
   every affected stream has a healthy majority and all followers are current.

Record engine and broker changes separately. Growing the engine tier alone
does not distribute a single three-replica stream across six brokers.
