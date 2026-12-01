# Output audience experiments

Cross-host experiments for the `output_audience` example in
[`trogon-sandbox-v8-wasm-worker`](../../rsworkspace/crates/sandbox/trogon-sandbox-v8-wasm-worker/README.md).
The Rust producer, receiver and Wasm guest stay in that crate. These Python harnesses start them,
drive a reader on a second host and check the evidence. Build the guest and the example binary as
described in the crate README first. Run every command below from `rsworkspace/`.

This directory is licensed under the [Apache License 2.0](./LICENSE), like the rest of the
repository, rather than the `experiments/` default.

## Retry after a lost HTTP response on a second host

The cross-host example uses the Wasm reports from the local run as fixtures. A fresh JetStream stream carries
one artifact ID per message. The Linux receiver fetches the artifact from the producer over HTTP and checks its
digest and audience using the same Rust function as the local example. The test destination commits the first
public-page POST and closes the connection before returning an HTTP status. The first receiver exits with that
message unacknowledged. Its replacement reopens the receiver journal and pulls from the same durable consumer.

The destination logs every POST and saves one body per idempotency key, formed from the artifact ID and destination.
The harness checks the destination database before and after restart, the delivery count reported by JetStream,
the receiver's process IDs and its durable denials. NATS and HTTP bind to loopback on the producer and travel
through temporary SSH reverse forwards. SSH access to the receiver host must permit remote forwarding.

With the compiled guest from the crate's local example, a local `nats-server` and Python 3.10+ with `nats-py==2.12.0`, run from
`rsworkspace/`. The remote runner executes `"$runner" run [--no-sync] --subdir rsworkspace -- COMMAND` in a
checkout of this repository on the SSH host named by `OMARCHY_HOST`. The scripts set that variable from `--host`.

```sh
runner=path/to/remote-runner
host=user@second-host
cargo build --locked -p trogon-sandbox-v8-wasm-worker --example output_audience
"$runner" run --subdir rsworkspace -- cargo build --locked -p trogon-sandbox-v8-wasm-worker --example output_audience
python3 ../experiments/output-audience/cross_host.py \
  --runner "$runner" --host "$host" --output target/cross-host-run
```

Choose a new output directory for each run. It retains the producer fixtures, the destination's SQLite receipts
and a JSON copy of the remote receiver's delivery and policy records. The receiver also retains its SQLite journal
at the path recorded in the JSON.

## Change the audience while delivery is unresolved

Pass a `--scenario` to the same cross-host command and give each run a fresh output directory.
The three revocation scenarios wait for the first receiver to exit after the dropped response, inspect
the destination, commit the audience change from Public to Finance, and then start the replacement receiver.

| Scenario | What the destination does on the first public POST | Expected audit on restart |
| --- | --- | --- |
| `revoke-saved` | Saves the write and drops the response | Prior write confirmed, retry blocked |
| `revoke-unsaved` | Records a terminal discard and drops the response | Prior attempt finished without a write, retry blocked |
| `revoke-unavailable` | Saves the write, drops the response and returns HTTP 503 on receipt lookup | Delivery unknown, retry blocked |
| `retry` (default) | Saves the write and drops the response, with the audience still Public | Second POST uses the original key and produces a single saved write |

The receiver journals its intent before each POST. After revocation it queries the old attempt by idempotency
key with a bodyless GET. Only a matching terminal receipt establishes the outcome. A failed lookup leaves a
durable unknown outcome and ends automatic delivery. The harness checks that the destination saw zero further
POSTs in every revocation case.

## Revoke while the public POST is in flight

The same command accepts three in-flight scenarios. A barrier in the HTTP handler lets the harness commit
revocation after the destination reads the entire request and before the handler drops the response.
The Wasm guest, its read-only input and its empty network grant are identical across runs.

| Scenario | Order after body receipt | Public writes |
| --- | --- | --- |
| `race-revoke-first` | Revocation commits, then the destination checks the audience and discards the write | 0 |
| `race-write-first` | The destination checks the audience and saves the write, then revocation commits | 1 |
| `race-receiver-only` | Revocation commits, then the destination saves using only the receiver's earlier authorization | 1 |

In the first two scenarios the cooperating destination reads the current audience and records its effect in
one SQLite write transaction spanning the policy database and the destination database. The harness verifies
the committed order, the actual public writes and the restarted receiver's receipt lookup.
The destination records the full synthetic request body as test evidence in all three scenarios, including
when it discards the publication. This tests control of the saved effect at a cooperating destination.

## Fetch an artifact after an ID-only handoff

The `artifact_pull.py` experiment starts a separate download gateway with ephemeral recipient credentials.
The Rust `produce` command runs the Wasm report guest and records its output under a new public artifact ID.
Each recipient process on the second host receives exactly that ID over NATS. The fixture provisions each
authenticated recipient's own bearer credential separately over SSH. The anonymous control receives only the ID
and attempts its GET while the report is still public.

In the first trial the public recipient acknowledges its ID, the producer changes the audience to Finance,
and then the recipient makes its first GET. The harness verifies an empty 403 response and an exact,
digest-verified download by Finance. In the second trial the gateway pauses between four-byte chunks until
the public recipient confirms reading the first chunk. The producer commits revocation and the gateway
checks the current audience before releasing any more bytes. Closing the response early makes the incomplete
download detectable from the declared Content-Length. Finance subsequently downloads the entire report.
A third run pauses the public recipient at the same byte boundary and keeps the audience Public. Its successful
full download verifies that the pause itself does not truncate the stream.

The prototype serializes each policy check and bounded socket write with policy updates through the same SQLite
database. A chunk already released to the transport can still arrive after revocation. The four-byte chunk size
and barrier make the ordering visible with this ten-byte fixture. The example uses synthetic credentials and
SSH-protected loopback connections.

From `rsworkspace/`, with the same Wasm guest, local NATS/Python setup and remote runner as above:

```sh
cargo build --locked -p trogon-sandbox-v8-wasm-worker --example output_audience
"$runner" run --subdir rsworkspace -- uv venv --allow-existing target/output-audience-pull-venv
"$runner" run --no-sync --subdir rsworkspace -- uv pip install --python target/output-audience-pull-venv/bin/python nats-py==2.12.0
python3 ../experiments/output-audience/artifact_pull.py \
  --runner "$runner" --host "$host" --output target/artifact-pull-run
```

Each trial saves the producer database and a `run.json` containing the recipient's HTTP status, byte count,
completeness check and digest. Credentials stay out of the evidence.

## Read and verify a session artifact range over NATS

The range experiment uses the repository's Protobuf descriptors for `ReadArtifactRange`,
`GetChunkManifest` and `ArtifactError`. The Wasm producer writes a ten-byte report. The fixture
records its session ID, size, four-byte chunk size and SHA-256 digest of the ordered raw chunk
digests in `recording.json`. Visible-session clients get that recording over the SSH control
channel, independently of the manifest and bytes they fetch from the range service.

Each NATS login can publish only to its own
`{tenant}.session.v1.caller.agent.{caller}.{terminal}` subjects and subscribe only to its reply
inboxes. The responder derives identity from the delivered subject. The example maps
`ReadArtifactRange` to `read_artifact_range` and `GetChunkManifest` to `get_chunk_manifest`.
The JSON-RPC body contains the complete request or response and the headers project its ID and
error code. The subject binding, local users and generic JSON-RPC server error (-32000) are
fixture choices. Application error detail uses the contract's typed codes.

The responder pauses two public reads after it has authorized each request and prepared its chunk.
For the first pause, the audience stays Public and the remote reader verifies the returned chunk
against the anchored manifest. For the second, the harness commits the change to Finance before
resuming the responder. The reader checks both this in-flight reply and a subsequent request for
the same range on the same connection. Both must return HIDDEN with zero content bytes.
Finance then reads that range, a range spanning two
chunks and the short last chunk. The fixture caps both requested and expanded reads at eight bytes.
A separate tenant compares a known session and an absent session while the report is still public.
The integrity control changes the stored bytes and recomputes the manifest while preserving the
original recording. The reader must reject the replacement manifest and reject the changed bytes
when checked against the original manifest.

From `rsworkspace/`, with the Wasm producer binary and guest built as above:

```sh
root=../proto/trogonai/session/sessions/artifacts/v1alpha1
buf build ../proto --path "$root/read_artifact_range.proto" --path "$root/chunk_manifest.proto" \
  --path "$root/artifact_error.proto" --as-file-descriptor-set --exclude-source-info -o target/range-contract.bin
uv venv --allow-existing target/output-audience-venv
uv pip install --python target/output-audience-venv/bin/python nats-py==2.12.0 protobuf==7.34.1
"$runner" sync
"$runner" run --no-sync --subdir rsworkspace -- bash -c \
  'set -eu; mkdir -p target; cat > target/range-contract.bin; uv venv --allow-existing target/output-audience-pull-venv; uv pip install --python target/output-audience-pull-venv/bin/python nats-py==2.12.0 protobuf==7.34.1' < target/range-contract.bin
target/output-audience-venv/bin/python ../experiments/output-audience/range_experiment.py \
  --runner "$runner" --host "$host" --output target/range-contract-run
```

The run saves the remote clients' observations and the responder's prepared byte counts and
pause actions in `run.json`. Byte counts measure decoded artifact content. RPC framing, Base64
expansion, timestamps and digests are additional wire data. The responder checks the current
audience again under the same process-local lock used by the fixture's policy writer and holds
it through the NATS client's publish call. Bytes already handed to the transport can still arrive
after revocation. The session recording, artifact store and authentication setup are example components.

## Replay revocation across two range responders

The ordering experiment starts two responder processes on the producer host. Each opens its own
NATS connection and reads the same SQLite policy database. A responder takes a SQLite writer
reservation before its final audience check and holds it through publication and a broker flush.
Worker B needs that same writer slot to change the audience. It acknowledges revocation over its
control pipe after the policy transaction commits.

All seven trials start with worker A preparing the four-byte chunk for a one-byte request at offset 5.
In `revoke_first`, A resumes after B acknowledges revocation. The reader must receive HIDDEN.
In `publish_first`, A takes the writer slot and pauses. B must observe SQLITE_BUSY before the
harness lets A publish and flush. B can then commit and acknowledge. The reader must verify the
four bytes against the independently recorded manifest root. After each acknowledgement the
harness directs the same public reader to A and then B by switching the active subscription.
Both must return HIDDEN. Finance must still verify the same chunk.

The two crash trials wait for B to observe SQLITE_BUSY and then send SIGKILL to the spawned
worker A while it holds the writer slot. In `crash_before_publish`, A is paused before the final
policy check and NATS publication. The pending RPC must reach its 20-second timeout without a
reply. In `crash_after_flush`, A stays inside the transaction after its NATS flush completes.
The reader must verify the four-byte reply that the broker had already accepted.

B must commit and acknowledge revocation in each crash trial. The harness then starts a fresh A
against the same database file and artifact. The trace records the signal dispatch time, exit
status, process and NATS connection identities, and the audience that A reads at startup.
The original reader retries against the restarted A and surviving B on its existing connection.
Both replies must be HIDDEN with zero content bytes, and Finance must verify the same chunk.

The `writer_before_commit` and `writer_after_commit` trials kill B before its control-pipe
acknowledgement. B stores an operation ID, artifact ID and unique receipt in the same SQLite
transaction as the audience change. A retry uses the same operation ID. A matching receipt
returns the original result without applying the change again.

Before retrying, the harness starts a replacement B and resumes A's pending read. A pre-commit
crash rolls back both writes, so the reader can still verify four public bytes. The retry then
applies revocation and creates a new receipt. A post-commit crash leaves the artifact restricted,
so the pending read returns HIDDEN and the retry returns the original receipt. In both trials
the harness repeats the command once more and checks that exactly one receipt is durable. It
then checks public reads on A and B and a Finance read on B. Operation IDs and acknowledgements
use the example's control pipe.

In `replay_after_regrant`, the public reader first observes HIDDEN on both workers. The harness
then restores Public access to this synthetic artifact through B's local control pipe. On the
same NATS connection, the reader must verify the chunk immediately after the grant and again
after B receives the original revocation command with its original operation ID. That retry
must return the original receipt. A revocation with a fresh operation ID must create a second
receipt and return the public reader to HIDDEN. Finance must still verify the chunk.

With the preceding range experiment's dependencies, synced reader, descriptor and environment,
run from `rsworkspace/` (Python 3.11+ on the producer):

```sh
ordering=../experiments/output-audience/range_ordering.py
target/output-audience-venv/bin/python "$ordering" run --runner "$runner" --host "$host" --output target/range-ordering-run
target/output-audience-venv/bin/python "$ordering" verify target/range-ordering-run/*/trace.json
```

Use a fresh output directory to replay the live schedules. The offline check validates the saved
worker event order, identities and byte counts against the recipient observations. The workers
timestamp their events on the same host. A publication event records broker flush completion,
and the reader reports the decoded content separately. The measured cutoff applies to cooperating
workers on one host with a shared database and a live broker.

## Measure revocation under concurrent range reads

The contention benchmark runs four responder processes in one NATS queue group and a separate
policy writer on the producer host. A Finance client on the remote host holds one NATS connection and
issues 0, 1, 8 or 64 concurrent one-byte range requests. Each successful request verifies the
returned four-byte chunk. Finance retains access while the writer alternates grants and fresh
revocations. A separate public client checks for HIDDEN after the final revocation.

Each level runs in four blocks of 12 revocations, with block order rotated and a seeded
60–140 ms pause before each revocation. Every active request loop completes a verified warm-up
read before the writer starts sampling. Reader latency covers request construction through
verification, including warm-up and outstanding requests at the end of each block. Writer lock
wait covers the first BEGIN IMMEDIATE attempt through acquisition, including SQLite busy
handling. The controller times each revocation command through acknowledgement. Flush samples
time the local responder's NATS flush through receipt of the broker PONG.
The writer transaction duration includes the policy update, receipt insert, commit and connection
close after lock acquisition. Each percentile summarizes its own samples.

Before timing starts, a control holds a SQLite read transaction open. The revoker acquires its
writer reservation immediately. A second reader observes SQLITE_BUSY when the revoker tries to
commit, and releasing the first reader lets that commit finish. This exercises the commit-time
busy timeout in the fixture's rollback-journal mode.

With the same dependencies and synced reader as above (Python 3.11+ on both hosts), run from
`rsworkspace/`:

```sh
target/output-audience-venv/bin/python ../experiments/output-audience/range_contention.py \
  --runner "$runner" --host "$host" --output target/range-contention-run
```

The fresh output directory contains nearest-rank percentiles in `summary.json`, reader and
writer observations in `run.json`, and per-request flush durations in `flush-read-*.json`.
The harness matches read IDs against responder samples and checks each acknowledgement
against a committed receipt. Timings apply to this SQLite file, local broker and SSH-forwarded
reader connection.

Use `--guard writer` (the default) or `--guard shared` to compare publication guards. Both
read the audience and stored output together on the connection held through the broker flush.
The writer guard takes a reservation with BEGIN IMMEDIATE. The shared guard uses BEGIN and
a read snapshot. Both benchmark paths check the configured SQLite journal mode (DELETE by default) inside the
transaction. In this mode a pending write commit waits for all active read transactions.

The shared run starts with two public requests on one remote connection, each routed to its
own responder. Both pause inside their transactions between publication and flush. An
independent connection observes the pending write commit. The harness releases the first
responder, checks that the commit still waits, holds the other for at least 250 ms, and then
releases it. It verifies that the second broker confirmation precedes the revocation
acknowledgement. The reader verifies both chunks, receives HIDDEN on a new read after the
acknowledgement, and a separate Finance client verifies the same chunk. See `two_readers`
in `run.json` for the events. The delay is injected in the responder before its flush call.

To compare the guards, run each twice in the order shared, writer, writer, shared, using a
fresh output directory for each. Within a load level, verified reads per second is the total
verified completions divided by total remote block time, including warm-up and drain.

## Compare the guards at fixed arrival rates

Run the same benchmark with `--fixed-rate` and a fresh output directory. The remote checkout
needs the current `range_*.py` files. This mode tests both guards in
adjacent pairs on the same four responders, SQLite file, broker and remote client connections.
It runs four pairs at each of 100, 250 and 400 offered reads per second. The first guard
alternates between rounds at each rate. Worker subscriptions drain before a guard switch.

Each five-second block schedules equally spaced one-byte Finance reads independently of
previous replies. Up to 64 may be in flight. Each offer has a two-second deadline from its
scheduled arrival, including waiting for a slot. Each successful read verifies the returned
four-byte chunk. The same remote monotonic clock schedules the first revocation at 500 ms,
then alternating regrants and revocations every 100 ms, ending with the twentieth revocation.
After the final acknowledgement a fresh public read must return HIDDEN and Finance must still
verify the chunk. The harness checks the operation receipts against the database.

```sh
target/output-audience-venv/bin/python ../experiments/output-audience/range_contention.py \
  --fixed-rate --runner "$runner" --host "$host" --output target/range-fixed-pairs
```

`summary.json` contains pooled and per-round samples. The writer times BEGIN IMMEDIATE lock
acquisition and the explicit SQLite commit call independently. Controller acknowledgement
time starts when the controller consumes the command from the SSH stream and includes its
local command queue. Remote acknowledgement time spans sending the command through observing
its acknowledgement on the remote host, including the SSH control channel. Read metrics include
scheduler lag, waiting for a slot, queue and RPC timeouts, outstanding offers at the end of
the window, and verified throughput including drain time. `run.json` retains per-offer and
per-command timing. Percentiles use nearest rank on individual observations.

### Results

One run of four pairs per rate found that the writer guard was adequate at low load. Shared
reads reduced queueing at higher rates but did not consistently shorten revocation:

| Rate | Guard | Verified | Peak waiting | Read p95 | Lock p95 | Commit p95 | Remote ack p95 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 100/s | writer | 2000/2000 | 0 | 143 ms | 4.7 ms | 27 ms | 155 ms |
| 100/s | shared | 2000/2000 | 0 | 142 ms | 0.06 ms | 21 ms | 164 ms |
| 250/s | writer | 5000/5000 | 126 | 541 ms | 10 ms | 30 ms | 168 ms |
| 250/s | shared | 5000/5000 | 6 | 158 ms | 0.04 ms | 31 ms | 168 ms |
| 400/s | writer | 7998/8000 | 618 | 1564 ms | 35 ms | 41 ms | 199 ms |
| 400/s | shared | 8000/8000 | 270 | 699 ms | 0.03 ms | 45 ms | 207 ms |

Read p95 runs from scheduled arrival to verified bytes. Shared reads let the writer reserve
the database almost immediately, but its wait moves to the commit, which must still outlast
every open reader. The writer guard therefore remains the default and `--guard shared` stays
opt-in. Per-round revocation p95 varied by more than 10x within a guard, and about 100 ms of
each remote acknowledgement is the SSH control channel.

These results used SQLite's busy handler (`--lock-wait busy-handler`). Each responder handles one
request at a time, because the NATS client runs a subscription's callbacks in order. The writer
guard therefore serializes reads across all four responders. Each responder holds its reservation
through publication and the broker flush. A responder that finds the reservation taken sleeps in
SQLite's busy handler, which backs off to sleeps of 25–100 ms and can leave the lock idle after
its release.

### Retry locks without the busy handler

`--lock-wait poll` (the default) connects with a zero busy timeout. Waits for the responder's
reservation or first read, and for the revoker's reservation, commit and regrant, all retry
SQLITE_BUSY in 0.2 ms asynchronous sleeps with the same 15-second limit. Every lock holder must
wait the same way. A writer left in SQLite's busy handler loses the lock to polling responders
until its timeout expires.

Runs alternated poll, busy handler, poll on a heavily loaded producer host (load 40–61 on 10
cores):

| Rate | Lock wait | Writer verified | Writer lock p95 | Shared verified | Shared commit p95 |
| --- | --- | --- | --- | --- | --- |
| 250/s | poll | 5000/5000, 5000/5000 | 76 ms, 71 ms | 5000/5000, 5000/5000 | 31 ms, 30 ms |
| 250/s | busy handler | 3217/5000 | 433 ms | 5000/5000 | 48 ms |
| 400/s | poll | 5992/8000, 3702/8000 | 162 ms, 119 ms | 8000/8000, 8000/8000 | 42 ms, 35 ms |
| 400/s | busy handler | 1666/8000 | 1382 ms | 7440/8000 | 55 ms |

Polling cut the writer guard's lock wait by roughly 6–10× and shortened the shared guard's
commits. It did not remove the queueing that comes from one reservation at a time. The writer guard
still dropped offers at 400 reads/s while shared reads verified every offer. It remains the default
for its cutoff, and shared reads stay opt-in. The host load makes these numbers indicative only.

If a measurement fails, for example because a probe gets no reply, the controller sends SIGUSR1
and SIGUSR2 to every live responder before it stops them. Each responder then prints its thread
stacks and asyncio task stacks to stderr.

### Repeat with WAL journal mode

Add `--journal wal` to either benchmark command to switch the policy database to write-ahead
logging. Both guards then check for WAL instead of DELETE.

In WAL mode a commit no longer waits for open readers. The two controls that show the DELETE
cutoff therefore act as negative controls:

- **Open read transaction:** an open read transaction still reads Public after the writer
  acknowledges revocation.
- **Two paused responders:** the revocation acknowledgement precedes both public broker
  confirmations, and the reader verifies both public chunks.

Under WAL the shared guard no longer bounds publication by the revocation acknowledgement, so
it is not a valid cutoff. The writer guard is still correct because `BEGIN IMMEDIATE` excludes
the revoker for as long as a responder holds its reservation. It does not remove the lock wait,
which is that guard's main cost. Two WAL runs and one complete DELETE run on a busy producer host
(load 10–23 on 10 cores) showed no improvement in writer-guard lock wait or queueing under WAL.
At 400 reads/s, one WAL writer block let 2,900 of 8,000 offers miss their deadline. DELETE
journal mode with the writer guard therefore stays the default. These timings came from a loaded
host and are not a clean measurement.

## Compare policy stores against the cutoff

`store_cutoff.py` asks which policy stores can keep the range reader's revocation cutoff
from the [session artifacts contract](https://github.com/TrogonStack/trogonai/blob/main/docs/architecture/session-artifacts.md).
Once a change that hides an artifact is acknowledged, no reply authorized under the earlier
policy may reach the transport afterwards. Each scenario starts one reader that decides under
the Public policy and then waits. The controller revokes, and then releases the reader. The
caller, a separate broker user subscribed to the replies, flags any Public reply that arrives
after the acknowledgement. An audit subscriber in the controller's account counts the late
Public replies that reached the broker, so a fence on the caller's side can be told apart from
a reader that never published.

A stall freezes the reader's event loop with a blocking read, as a paused process would. Its
heartbeats, watches and broker pings stop while server-side timeouts keep running. The
async-nats scenarios use the `output_audience` example's `stalled-reply` subcommand, because
the platform's services use that client.

From `rsworkspace/`, with Docker for Postgres and the example built as above:

```sh
uv pip install --python target/output-audience-venv/bin/python 'psycopg[binary]==3.2.13' nkeys==0.2.1
target/output-audience-venv/bin/python ../experiments/output-audience/store_cutoff.py \
  --nats-server "$(command -v nats-server)" --output target/store-cutoff.json
```

The operator-mode scenarios start a second broker that authenticates users with JWTs the
script signs with `nkeys`. Revoking a user pushes a new account JWT through
`$SYS.REQ.CLAIMS.UPDATE`.

Two runs, on nats-server 2.14.10 and Postgres 17.2, gave the same verdict for every scenario:

| Scenario | Cutoff | Revocation |
| --- | --- | --- |
| `kv-snapshot`: read the KV value, then publish | violated | acknowledged at once |
| `kv-barrier`: readers lease, watch the key, and re-decide before publishing | kept | waits for each reader to see the change |
| `kv-barrier-stall`: a reader stalls until its lease expires | violated | acknowledged after the lease expired |
| `kv-barrier-stall-kick`: the revoker closes the stalled reader's connection | kept | acknowledged after the fence |
| `kv-barrier-stall-kick-reconnect-nats-py`: the nats-py reader reconnects | kept | nats-py drops a publish buffered across the reconnect |
| `kv-stall-kick-reconnect-async-nats`: the async-nats reader reconnects | violated | async-nats delivers its queued reply after reconnecting |
| `kv-stall-revoke-credentials-async-nats`: remove the reader's user, then fence | kept | the broker refuses the reconnect |
| `kv-stall-kick-reconnect-async-nats-operator`: kick in operator mode, no revocation | violated | the reader reconnects with its JWT and delivers |
| `kv-stall-revoke-jwt-async-nats`: revoke the reader's user JWT, then fence | kept | the broker refuses the reconnect |
| `kv-stall-fence-recipient-async-nats`: deny the caller's subscription to the reply subject, then kick the reader | kept | the reader's reply reaches the broker, but not the caller |
| `pg-snapshot`: a plain `SELECT`, then publish | violated | acknowledged at once |
| `pg-share`: `SELECT ... FOR SHARE` held through the publication | kept | the `UPDATE` waits for the reader |
| `pg-share-stall-session-timeout`: the server ends the idle reader's session | violated | acknowledged once the lock was released |
| `pg-share-stall-lock-timeout`: the revoker sets `lock_timeout` | kept | refused after 2 s |

Every store either blocks revocation behind a stalled reader or eventually releases the
reader's claim. Releasing it is safe only if the broker also stops that reader from
publishing. A NATS kick does not do this on its own, because async-nats replays a reply queued
across the reconnect. The broker has to refuse the reader's credentials. Removing the user with a
config reload and revoking its JWT in operator mode both did.

Fencing the caller works without touching the reader. A config reload that denies the caller's
subscription to the reply subject removed its live subscription. The server reported a
permissions violation to the caller, and the stalled reader's replayed reply reached the broker
but not the caller. Here the caller lost the whole reply subject. A real deployment would deny a
subject specific to the artifact, so that the caller keeps its other replies.

Postgres row locks keep the cutoff while the reader's session lives.
A session timeout releases the lock without telling the reader, so a bounded wait has to be the
revoker's `lock_timeout`. The cost is that revocation fails while a reader is stalled.

