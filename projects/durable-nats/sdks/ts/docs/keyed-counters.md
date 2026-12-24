# Update keyed counters across retries

Use a connected TypeScript client with a dedicated, stable origin namespace.
The name and key select a vector of signed 64-bit values. Every increment for
the same key competes for the same [durable object](../../../docs/durable-objects.md)
version, including increments at different indices.

```ts
import { KeyedCounters } from "@durable-nats/sdk";

const visits = new KeyedCounters(client, "visits", 10);
await visits.initialize("e-0");
await visits.increment("e-0", 3, 2n, "req-a"); // 2n
await visits.increment("e-0", 3, 4n, "req-b"); // 6n
await visits.increment("e-0", 3, 2n, "req-a"); // 2n
const current = await visits.read("e-0");      // current[3] is 6n
```

Keep the width fixed. Initialization creates a zero vector and never resets an
existing key. Reads of absent keys return zeros without creating a record.
Use decimal strings when crossing a JSON boundary. Invalid indices and int64
overflow fail before the update commits.

## Retry an increment

Use a unique request ID per key. On a transport failure or
`ObjectContentionError`, retry with the same key, index, delta and ID.
Changing the index or delta for a retained ID raises
`ObjectCommandConflictError`. The operation linearizes at the conditional
write that advances the vector and stores its latest receipt together.

Before a successor can replace that receipt, it copies the result into a
separate origin derived from the key and request ID. Any contender can finish
the copy. The successor checks that the preceding ID still matches inside
the conditional update. A lost acknowledgement at either write is safe to
retry. A failed copy prevents the next update until the copy succeeds.

The current vector holds one receipt. Retained history costs one additional
object per displaced receipt. Keep those objects as long as duplicate IDs
can arrive. Deleting an archive independently breaks deduplication. Use
a fresh namespace and storage for each isolated benchmark deployment.
This uses the same connected-client restrictions as
[workflow origins](client.md#keep-independent-workflows-in-separate-origins).
