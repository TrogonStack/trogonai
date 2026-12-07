# transport-spikes

Barebones spikes that try three transport ideas side by side, so we can see what each feels like
before anything is designed:

1. **Embedded NATS + leaf node** (`leaf_offline`): Rust manages `nats-server` child processes
   (the idea behind `embedded-nats.rs`). The hub is killed and restarted.
2. **loro over NATS** (`loro_over_nats`): CRDT deltas carried on a JetStream subject.
   A partition, a merge, and a late joiner that replays the stream.
3. **iroh vs NATS** (`iroh_vs_nats`): the same echo RPC over NATS (1 server, and leaf -> hub)
   and over a direct iroh QUIC connection.

This is a standalone Cargo workspace, not part of `rsworkspace`.

## Run

Needs a `nats-server` binary (results below used v2.14.2, the version in
`devops/docker/compose/sandbox`).

```sh
export NATS_SERVER_BIN=/path/to/nats-server     # or put nats-server on PATH
cargo run --release --bin leaf_offline
cargo run --release --bin leaf_disconnect -- 2 10 30 75 150   # outage lengths in seconds
HUB_RESTART=1 cargo run --release --bin leaf_disconnect -- 2 5 10 30   # restart the hub instead
ACCOUNTS=1 WATCHER=scoped cargo run --release --bin leaf_disconnect -- 30 30   # logins and permissions
cargo run --release --bin loro_over_nats
cargo run --release --bin iroh_vs_nats
# SPIKE_LOG_DIR=/some/dir keeps each server's debug log
```

## What we saw (Linux container, loopback, 2026-12-05)

### 1. Embedded hub + leaf

- Starting hub + leaf as two child processes: about 110 ms.
- After the hub is SIGKILLed, the leaf keeps answering request/reply. It also acks 10 JetStream
  writes in about 2 ms, and `Nats-Msg-Id` dedupe still works.
- **Gotcha:** after the hub restarts, its `sources` catch-up from the leaf is sometimes fast
  (about 110–160 ms) and sometimes takes **about 40 s**. The hub retries creating its source
  consumer right away, before the leaf (redialing every 1 s) has reconnected. The debug log shows
  no source traffic until its next backoff retry. This happened in 8 of 11 runs. Anyone
  embedding this needs to plan for it, e.g. trigger a source re-sync on leaf reconnect, or mirror
  from the leaf side.

### 1b. Leaf network drop, hub stays up (`leaf_disconnect`)

The leaf reaches the hub through a TCP proxy that can be cut. Replication runs both ways: the hub
sources the leaf's EVENTS, and the leaf sources the hub's CMDS. Each cycle writes 10 messages on
each side while the link is down.

| outage | leaf reconnect | leaf -> hub caught up | hub -> leaf caught up |
|---|---|---|---|
| 2 s | 1.04 s | 1.05 s | 1.05 s |
| 5 s (x10) | 23–51 ms (one run: 1.05 s) | +1 ms | +2 ms |
| 10 s | 24 ms | 184 ms | 273 ms |
| **30 s** | 45 ms | **26.9 s** | **27.0 s** |
| **75 s** | 91 ms | **35.0 s** | **35.1 s** |
| 150 s | 184 ms | 389 ms | 344 ms |

- During every cut, the leaf served its own requests and acked 20 writes in about 3–5 ms. Hub ->
  leaf requests failed fast with `NoResponders` instead of hanging.
- **Outages of 20 s or more stall replication for another ~33–35 s after the leaf reconnects**,
  in both directions. A sweep with no fix (5 runs per length) put the cutoff between 15 s and 20 s:
  every 10 s and 15 s drop caught up in 0.14–0.27 s, every 20 s drop took 32.9–33.8 s and every
  25 s drop 34.4–34.5 s. The 150 s outage above happened to catch up fast. Past the cutoff the
  source is treated as stalled and is only recreated on the server's next retry.
- **Reconnect fix (prototype, `KICK=...`).** A watcher on the leaf probes `$JS.hub.API` every
  250 ms. When the probe starts succeeding again, the watcher updates both sourced streams.
  Catch-up time after restore, with the three modes run side by side:

  | outage | `none` (stock) | `same` (re-apply identical config) | `toggle` (remove sources, re-add) |
  |---|---|---|---|
  | 5 s | 51 ms | 25 ms | 48 ms |
  | 30 s (x3) | 24.7 s / 29.4 s / 29.4 s | 24.9 s / 29.4 s / 29.5 s | **0.52 s / 0.54 s / 0.25 s** |
  | 75 s (x2) | 34.6 s / 34.6 s | 34.7 s / 34.4 s | **0.48 s / 0.52 s** |

  Re-applying an identical config does nothing. Removing the sources and adding them back makes the
  server rebuild the source consumers immediately. It resumes from where each source left off, and
  the counts were exact (no duplicates) in every run. Caveat: it briefly leaves the stream with no
  sources, and each update emits a `$JS.EVENT.ADVISORY.STREAM.UPDATED` advisory.
- **The same watcher fixes hub restarts (`HUB_RESTART=1`).** The hub is SIGKILLed and restarted
  on the same port and store; the leaf writes while it is down, the hub writes once it is back.
  10 restarts per mode, hub outages of 2 / 5 / 10 / 30 s, exact counts in every run:

  | hub outage | `none`: leaf -> hub | `none`: hub -> leaf | `toggle`: both directions |
  |---|---|---|---|
  | 2 s (x3) | 40.3–40.4 s | 17.3–18.1 s | 1.25–1.41 s |
  | 5 s (x3) | 40.2–40.3 s | 11.4–12.2 s | 3.15–3.16 s |
  | 10 s (x2) | 2.15–2.16 s | 2.15–2.16 s | 2.16 s |
  | 30 s (x2) | 2.12 s | 28.2–28.7 s | 2.16–2.17 s |

  With no fix, which direction stalls depends on how long the hub was down; with the watcher,
  neither does. The 1–3 s floor in the `toggle` column is the test's own hub client reconnecting
  after the restart, not replication: the watcher's kick lands 0.2–1.3 s after restore, and the
  counts are already complete the first time the hub client can read them.
- **Permissions (`ACCOUNTS=1`).** Both servers run a real `APP` account with logins. The leaf joins
  the hub as user `leaf`, and the watcher connects to the leaf as its own user `watcher`. 30 s
  drops, 2 runs each, exact counts in every run:

  | case | leaf -> hub | hub -> leaf |
  |---|---|---|
  | no watcher | 27.3–29.4 s | 27.3–29.5 s |
  | `WATCHER=scoped`: may publish only `$JS.hub.API.INFO`, `$JS.hub.API.STREAM.UPDATE.HUB_EVENTS`, `$JS.API.STREAM.UPDATE.LEAF_CMDS`; subscribe `_INBOX.>` | **0.40–0.43 s** | **0.49–0.52 s** |
  | `WATCHER=probe`: may publish only `$JS.hub.API.INFO` | 26.5–27.3 s | 26.5–27.3 s |
  | `LINK=no-update`: the hub denies the `leaf` login `$JS.hub.API.STREAM.UPDATE.>` | 26.4–27.3 s | **0.39–0.41 s** |

  So the watcher works with a login scoped to updating exactly the sourced streams; the scoped
  login was refused an update to `CMDS`. But the hub authorizes the hub-side update by the
  **leaf's link login**, not the watcher's: the hub cannot tell who on the leaf sent it. Any leaf
  user allowed to publish `$JS.hub.API.STREAM.UPDATE.<name>` can rewrite that hub stream's whole
  config (subjects, retention, limits), bounded only by what the link login allows. A denied
  request is not an error the client sees: it times out (5 s) or reports "jetstream unavailable",
  so a real watcher should treat repeated refusals as fatal rather than retrying every 250 ms as
  the spike does. Auth callout was not tested; it issues the same publish/subscribe permissions,
  so the watcher side should carry over, but whether callout also governs the leaf link login is
  unverified.
- **Why it stalls (nats-server v2.14.2 source; unchanged through v2.14.10).** A source counts as
  stalled after 10 s without messages (`sourceHealthCheckInterval`, checked every 10 s). The server
  then sends a consumer-create request, which is lost while the link is down, and waits 30 s for
  a reply (`srcConsumerWaitTime`) before retrying with backoff. When the leaf link comes back, the
  server does try to re-sync sources (`checkInternalSyncConsumers` in `leafnode.go`), but
  `retryDisconnectedSyncConsumers` skips any source with a create request still in flight
  (`!si.sip`), so that source waits out the 30 s. That fits both the 15–20 s cutoff and the
  ~27–40 s stall. No option or API resets a source directly; the timers are constants, and a
  leader step-down needs a clustered stream. An update that leaves a source's identity
  unchanged (name, API prefix, filter, transforms) is a no-op, which is why `same` did nothing;
  removing and re-adding it is the lever, and it resumes from the last stored sequence.
- **Gotcha: the leaf goes around a proxy unless the hub advertises the proxy address.** After the
  first drop, the leaf reconnected straight to the hub's real leafnode port, which it had learned
  from the hub. `no_advertise: true` did not stop it. `advertise: <proxy addr>` did.
  Any load balancer or NAT in front of a hub needs this.

### 2. loro over NATS

```
partition:   A "Hello world"        B "Big Hello!"
reconnect:   A "Big Hello world!"   B "Big Hello world!"   (deltas: 90 B / 102 B)
late joiner: C replays 3 deltas -> "Big Hello world!"  (snapshot would be 352 B)
KV CAS:      A ok rev 2;  B Err(WrongLastRevision)
```

The CRDT merges both offline edits with no extra code. KV CAS picks one winner instead, and the
loser has to redo its edit. JetStream works fine as a dumb, durable, replayable log of deltas.

### 3. Echo RPC, 64 bytes, sequential, n=3000

| path | p50 | p99 |
|---|---|---|
| NATS, 1 embedded server | ~170 µs | ~300 µs |
| NATS, leaf -> hub (2 hops) | ~270 µs | ~400 µs |
| iroh, direct QUIC (relay off) | ~95 µs | ~145 µs |

Connection setup: NATS about 1.6 ms, iroh connect + handshake about 2.3 ms. On loopback, a
direct link is about 2x faster than going through a broker. On real networks the gap is mostly
whatever extra round trip the broker adds. iroh gives you none of what NATS adds on top:
subjects, queue groups, durability, acks, auth.
