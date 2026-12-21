# Sandbox egress proxy

`trogon-sandbox-egress-proxy` is the egress proxy that sits between a sandboxed process and the network. It
takes a `trogon_sandbox_contract::NetworkPolicy` and decides, per connection and per request, whether to allow
it, deny it, or rewrite it.

- Ingress accepts HTTP proxy `CONNECT`, plain HTTP, and SOCKS5 connections behind a proxy token, and sniffs the
  protocol when the client does not say.
- A destination matched by a pass-through rule is spliced byte for byte to the vetted upstream address. The
  resolver refuses loopback, private and link-local ranges unless the policy allows them.
- A destination matched by a transform rule has its TLS terminated with a per-process certificate authority and
  re-encrypted upstream. Each HTTP/1.1 request is parsed, checked against the rule's match rules, and has the
  credential for its binding substituted for the sentinel the sandbox holds.
- Credentials come from the credential broker through `BrokerCredentialSource`, which wraps
  `trogon-sandbox-credential-client`. AWS requests are re-signed with SigV4 and OIDC tokens are minted for the
  sandbox identity.
- On a host where the proxy injects a credential, the sandbox cannot authenticate as an identity it brings (see
  below).
- Refused requests are reported to a `ViolationSink`, allowed ones to an `EgressRecorder` (see below), and a
  `Decider` can judge requests the static policy leaves open, over NATS or in process. A decider can be shown
  what the lease did recently and can hold a request to settle it later (see below).
- `ProxyServer` embeds the proxy in a process. The `trogon-sandbox-egress-proxyd` binary runs it as a daemon
  configured from the environment.

TLS uses `rustls` with the `aws-lc-rs` provider.

## Credentials the sandbox brings

An allowed host is a capability: a sandbox that can reach it can also log in there as an account it controls and
upload to it. Where the proxy injects a credential, it keeps the sandbox from doing that:

- A transform rule's host gets no `Authorization`, `Proxy-Authorization`, `Cookie` or `X-Api-Key` header from the
  sandbox on any request, matched by the rule or not, and no copy of the rule's own injection header or query key.
  A header made only of sentinels the proxy substituted (plus a cookie's `name=` or an `Authorization` scheme) is
  kept, since that credential is the operator's; one that mixes a sentinel with anything else is dropped.
- A request an AWS pair injects into (its host, within the pair's path and method scope when it has one) is refused
  when signed in its headers (plain, streaming or SigV4A) with any access key other than the pair's sentinel, with
  the `secret_sigv4_foreign_key` violation. A request outside that scope is not checked.

What it does not stop: credentials in other headers, in other query parameters or in the body;
presigned URLs signed elsewhere, which stay allowed so downloads keep working; and any host where the sandbox's
placeholder is substituted without a transform rule, since the proxy cannot tell which value there is a credential.
Allow only the hosts a task needs, and use a `Decider` to judge uploads on hosts that accept arbitrary accounts.

## Bindings added while a lease runs

A lease's secrets normally come from its spec when the proxy starts. `RuntimeBindings` adds a masked binding to the
registry of a proxy that is already running, which is how the Agent Vault attaches a secret to a live sandbox:

- The registry sits behind a swappable snapshot. A connection or request keeps the snapshot it started with, so a
  binding applies to connections opened and requests made after it, not to ones in flight.
- A binding is named `vault.<variable>` and masked: the sandbox sees a sentinel and the proxy substitutes the real value
  only at the inject hosts the lease owner configured. A name the lease spec declared is never overwritten.
- It is idempotent on a caller key. A repeat with the same key, variable and secret returns the same binding without
  reading the secret again; the same key for another variable or secret is refused. A new key for a bound variable
  keeps the sentinel and takes the new value. At most 256 runtime bindings are held.
- With the `vault-binding` feature, `vault_binding::VaultBindingResponder` answers the Agent Vault's request on
  `agent_vault.processor.sandbox_binding.Bind`. It reads the value through a `SecretValueSource`
  (`CredentialStoreSource` reads the vault's secrets from the secret store), replies with the lease id and stays
  silent for a session another proxy serves. The value is held in zeroizing types and never logged.

### Serving it from the daemon

`trogon-sandbox-egress-proxyd` serves the responder only when `EGRESS_PROXY_VAULT_BINDING_NATS_URL` is set. Then every
other variable it needs must be set too, and any failure to start (a missing variable, a refused connection, a bad
secret store address) stops the daemon; it never skips the feature silently. A variable set without the URL is an error.

| Variable | Holds |
| --- | --- |
| `EGRESS_PROXY_VAULT_BINDING_NATS_URL` | NATS server for bind requests and runtime environment requests. Its own connection, since the vault's account can differ from the violation events'. |
| `EGRESS_PROXY_VAULT_BINDING_NATS_CREDS_FILE` | Optional credentials file for that connection. |
| `EGRESS_PROXY_VAULT_BINDING_SESSION_ID` | The Agent Vault session this proxy serves. |
| `EGRESS_PROXY_VAULT_BINDING_LEASE_ID` | The lease it serves. Falls back to `EGRESS_PROXY_LEASE_ID`. |
| `EGRESS_PROXY_VAULT_BINDING_INJECT_HOSTS` | Comma-separated domain patterns a bound value may be substituted at. Required and not empty. |
| `EGRESS_PROXY_VAULT_BINDING_OPENBAO_ADDR` | Address of the OpenBao the vault service writes to. |
| `EGRESS_PROXY_VAULT_BINDING_OPENBAO_TOKEN` | Its token. Read by name when the responder starts; never held in the configuration or printed. |
| `EGRESS_PROXY_VAULT_BINDING_OPENBAO_ALLOW_PLAINTEXT` | `true` allows a plaintext address; TLS is required otherwise. |

The binary builds the responder only with the `vault-binding` cargo feature, which is off by default because it links
the Agent Vault contract and the secret store client (an HTTP and TLS stack) into every library crate that depends on
this one. A build without the feature that is given the URL exits with an error. The stock images (the egress proxy
image and the subprocess worker image) and the prebuilt Bazel binaries build the daemon with the feature, and it stays
inactive until `EGRESS_PROXY_VAULT_BINDING_NATS_URL` is set; vault variables without the URL are refused. Any other
build of the daemon passes `--features vault-binding`. A bind request names the exact secret version to read, so a
rotated secret never changes what an earlier bind resolves to. Without a secrets handoff the registry starts empty and
bindings fill it.

### Terminating TLS at the inject hosts

The proxy substitutes into HTTPS only, and only at the inject hosts. Once a binding is registered, the proxy terminates
TLS for a connection whose server name matches an inject host, even under a `PassThrough` rule, and replaces the
sentinel in the decrypted request. Every other host is relayed as before, so it receives the sentinel and the upstream's
own certificate. Plaintext HTTP is never substituted (`plaintext_inject` stays off in the daemon). The decision is made
from the TLS server name, so an inject host must be a domain name: a connection to an IP literal has no server name and
is always relayed untouched. The inject host must also be covered by a rule of the lease's network policy, because the
per-lease CA is name-constrained to the policy's domains.

The command must trust that CA, so every worker that starts a lease with `TROGON_VAULT_SESSION_ID` or
`TROGON_VAULT_INJECT_HOSTS` exposes the CA to it, whether or not a rule transforms traffic: the Docker worker mounts the
CA and sets the usual trust variables, the subprocess worker passes the CA file and trust variables, and the Windows
worker installs the fence CA.

An upstream with a private CA is trusted by listing the CA's PEM file in `EGRESS_PROXY_UPSTREAM_CA_FILES`
(comma-separated; an unreadable file stops the daemon). The platform roots stay trusted.

### Getting the sentinel into a command

A process only uses a sentinel it can find, so the proxy also answers `sandbox.egress.runtime_env.{lease_id}`
(`RuntimeEnvironmentResponder`, always built) with the variable and sentinel of every runtime binding. A worker asks on
that subject each time it starts a command in a lease and layers the answer over the lease's start environment and under
the command's own, so a command started after a bind sees `<variable>=<sentinel>`. A process that was already running
keeps the environment it started with and never sees the binding; start a new command. The reply type
(`trogon_sandbox_protocol::RuntimeEnvironment`) is built from sentinels and refuses any value that is not sentinel-shaped
when decoded, so a real value can neither be put on the channel nor accepted from it. If the proxy does not answer in
time the command starts without the variable, which cannot leak anything.

Workers share one helper, `trogon_sandbox_protocol::RuntimeEnvironmentSource` (`NatsRuntimeEnvironment` in production),
and the two layering functions `layer_over_lease_env` and `layer_under_command_env`.

| Path | Asks for runtime bindings | Why |
| --- | --- | --- |
| Subprocess worker terminal | Yes | |
| Docker worker synchronous command | Yes | |
| Docker worker detached or process command, including the native-supervised and controlled paths | Yes | The supervised path layers the sentinels between the supervisor's environment and the command's. |
| Docker worker terminal | Yes | |
| Subprocess worker lease agent | No | It starts with the lease, before any binding exists. The subprocess worker has no separate per-command exec; commands go through terminals. |
| Windows worker lease agent | No | The Windows worker starts only the lease agent, with the lease, before any binding exists, and has no terminal path. See the paths that cannot carry a binding. |

### Paths that cannot carry a binding

A path where no proxy daemon answers `sandbox.egress.runtime_env.{lease_id}`, or where no command is started after the
bind, cannot get a sentinel into a command. It refuses a lease that asks for a binding (either reserved key, even with
an empty value) with a typed error instead of running it without one. The error names the provider and the reason and
never carries a key value.

| Path | What happens to a lease with `TROGON_VAULT_SESSION_ID` or `TROGON_VAULT_INJECT_HOSTS` | Why |
| --- | --- | --- |
| Policy exec | `RuntimeError::VaultBindingUnsupported` from `run`, `spawn` and the Windows `run`, before anything starts. | A library with no message bus. Its proxy runs in process and answers no NATS subject. |
| Actor agent | `422` from the bind endpoint, so the agent stays unbound and every command is denied. | An in-guest HTTP agent with no NATS connection and no proxy. |
| Proxmox | `ProxmoxProviderError::VaultBindingUnsupported`, before any backend call. | The proxy runs inside the worker with no daemon, so nothing serves the subject. |
| Firecracker | `ProviderError::VaultBindingUnsupported`, before any VM starts. | Commands run through the guest agent over vsock, and the in-process proxy answers no runtime environment. |
| Kubernetes, Modal, Daytona, E2B, Vercel, Fly, Azure Container Apps, KubeVirt, Hyperlight, V8 Wasm, wasmCloud, Docker Sandboxes | `ProviderError::VaultBindingUnsupported` from `lease`, because none advertises secret substitution. | The provider runs the command through its own API and the worker spawns no proxy daemon that serves the subject. |
| Agent37, Celesto, Darwin, Instabox, Memory, Space, Substrate | The typed refusal (`ProviderError::VaultBindingUnsupported`, or the crate's own variant for a dispatch-only worker), before any backend call, on both the lease and the targeted dispatch path. | None advertises secret substitution and none runs a proxy daemon that serves the subject. |
| Targeted dispatch of Azure Container Apps, KubeVirt, wasmCloud | The same refusal, before the attempt is recorded where the path allows. | The targeted path skips the broker's capability check. |

The broker refuses these earlier: a lease with either reserved key needs secret substitution and TLS interception, so
only a worker that advertises both is offered it, and a lease no worker can satisfy fails with
`NoWorkerSatisfiesCapabilities`. The per-worker refusals above are the second line, for a broker that does not enforce
the worker registry or a targeted dispatch that skips it. Every targeted dispatch path now refuses it too.

### The Windows worker

The Windows worker accepts the same vault flags as the Unix worker (`--vault-binding-nats-url` and the flags that
need it) and, for a lease with a fenced `UserDefined` network policy, starts the lease's `trogon-sandbox-egress-proxyd`
with the vault responder, so the proxy holds the binding and substitutes it on the allowed hosts. A lease that asks for
a binding on a worker with no vault configuration, or without a fenced proxy (no network fence installed, or a policy
that is not `UserDefined`), is refused. The Windows worker has no terminal path, so no sentinel is injected into a
command, and its profile does not advertise secret substitution, so the broker does not route a vault lease to it.

The Docker worker asks on every start, but the egress sidecar the Docker provider launches is not given vault binding
configuration yet, so its commands receive nothing until it is.

### Starting the daemon with the vault responder

The subprocess worker starts one `trogon-sandbox-egress-proxyd` per lease. It passes the vault responder settings
through when it is configured with `--vault-binding-nats-url` (`SANDBOX_VAULT_BINDING_NATS_URL`), which also needs
`--vault-binding-openbao-addr` and `--vault-binding-openbao-token-env`, and optionally
`--vault-binding-nats-creds-file` and `--vault-binding-openbao-allow-plaintext`. `--vault-binding-openbao-token-env`
names the worker environment variable holding the OpenBao token. The worker reads the token from that variable when it
starts a proxy and hands it to the daemon in its environment only, never in argv, a flag or a log, and it refuses to
start when the variable is unset.

A lease opts in with two keys of its spec environment: `TROGON_VAULT_SESSION_ID` and `TROGON_VAULT_INJECT_HOSTS`
(comma-separated domain patterns). Without a session id the lease's proxy runs no responder. Either key alone, or either
key on a worker with no vault binding configured, or on an egress policy that runs no proxy, fails the lease instead of
starting it without the binding. The daemon must be built with the `vault-binding` feature.

## Records of allowed traffic

Violations say what a sandbox tried and was refused. An `EgressRecorder`
records what it was let through, as one JSON `EgressRecord` per allowed
connection and per request the proxy read, on `sandbox.egress.record.{lease_id}`.
That subject is apart from `sandbox.egress.violation.{lease_id}`, so violation
subscribers and their rate limits do not change. The daemon publishes records
whenever it publishes violations.

| Field | Holds |
| --- | --- |
| `lease_id` | The lease the proxy serves. |
| `host`, `port` | The sniffed SNI or proxy target, and the port. `host` is absent when there was none. |
| `dest_ip` | The address dialed, absent when the proxy did not resolve the name itself. |
| `allowed_by` | What let the connection through, tagged by `kind`: `domain_rule` with the first matching `domain`, `allow_range` with the `range`, `allow_all`, or `decider`. |
| `carried` | `spliced` (relayed unread), `terminated` (TLS ended at the proxy) or `plain` (plain HTTP). |
| `request` | On a request record: the `method` and the `target` with its query and fragment cut off. |
| `bindings` | The names of the secret bindings whose sentinel was swapped for the real value in the request, including the AWS binding a request was re-signed with. |
| `credential` | The credential a rule added: `transform` with its `pull_secret_id`, or `oidc_token` for a forward rule. |
| `dropped_before` | How many records the rate limit dropped since the previous one published. |
| `at` | When it was recorded, as serde's `SystemTime` (`secs_since_epoch`, `nanos_since_epoch`). |

A spliced or terminated connection gets a connection record when it is carried,
and each request read on a terminated one gets a request record once its
exchange ends. Plain HTTP requests are admitted one by one and get only request
records.

What a record does not promise:

- It never holds a secret value, a sentinel, or a query string. Names only.
- It is not signed or chained, and delivery is best effort: a record that fails
  to publish is logged and dropped.
- Records with no credential share a per-lease limit of 100 every 10 seconds.
  The rest are counted in the next record's `dropped_before`, not sent. A
  request that carried a binding or a rule's credential is always recorded.
- A request record says what was sent, not that the upstream accepted it.
- Bindings substituted in a streamed body are listed only when the exchange
  finished; a request that failed midway lists the ones in its head.
- Refusals stay on the violation subject and are not recorded here.

## Call limits

A request rule whose action is `allow_up_to` lets through at most `maximum`
matching requests in each window of `window_seconds`. The window opens with the
first matching request, and the request past the limit is answered `429` with
the limit in the body and reported as a `call_limit_reached` violation. Only
requests the proxy can read are counted: plain HTTP, and HTTPS it terminates. A
request the rule does not match, or that an earlier rule decides, is not
counted. Neither is one a later check refuses: the request filter supplied by
the embedding process, a header edit the request cannot carry, or a header
mutator that fails. A request counts once every check has let it through, so
one whose upstream then cannot be reached, or whose secret substitution is
refused, still counts.

The counts live in the proxy process, which serves one lease:

- A proxy that restarts opens every window afresh, so each restart can let up to
  one more window of requests through. Keeping the counts in NATS would cost a
  round trip on every capped request.
- A rule is counted by what it says, not by its place in the list. A policy
  replacement that keeps a rule keeps its count; one that changes the rule, its
  limit included, starts a new count.

## What a decider sees, and requests it holds

A decider answers questions one at a time, so on its own it cannot tell an
upload that follows a read of untrusted content from an ordinary one. Hand a
decider the log `ProxyServerBuilder::activity_log` returns and each
`DecideRequest` and `RequestDecideRequest` carries an `activity` summary of what
the lease did recently, per destination:

| Field | Holds |
| --- | --- |
| `host`, `port` | The name the lease used, or the address when it used none. |
| `connections`, `requests` | Tunnels let through, and requests read on them. Plain HTTP is admitted request by request, so it adds requests, not connections. |
| `denied` | Connections and requests refused. |
| `bytes_sent` | Bytes sent upstream on connections that finished. |
| `bindings` | Up to 8 secret binding names substituted into requests, never values. |
| `last_at` | When the destination was last seen. |

The summary lists the 32 destinations seen most recently, first to last, and
counts the rest in `omitted`. The log itself is in memory, keeps at most 256
destinations and forgets the one seen longest ago. The daemon keeps one for
whichever deciders it runs, and `trogon-sandbox-policy-exec` keeps one for its
request decider.

A `RequestDecider` given `HeldRequests` offers a `hold` ticket with each
question while it has room:

1. The decider answers `{"verdict":"hold"}` instead of a verdict. A `hold` the
   proxy did not offer is a malformed verdict and refuses the request.
2. The request waits; the agent's other connections go on.
3. The decider, a person or a slower model, sends a `RequestDecideResponse` to
   `sandbox.egress.held.{lease_id}.{hold_id}` as a NATS request.
   `HeldRequests::serve_nats` takes those verdicts and answers each with
   `applied`, `unknown` (nothing is held under that id any more) or `malformed`
   (the verdict did not parse and the request was refused). A verdict published
   with no reply subject still settles the request; it just gets no answer.
4. An `allow` sends the request on, with the same header edits a direct answer
   may make. A `deny` refuses it with the status and reason given.
5. A request with no verdict when its ticket expires gets `503`, marked
   `hold_expired`.

`HoldLimits` bounds the holds: 60 seconds by default and 10 minutes at most,
8 requests at once, and 8 MiB of request body kept in memory across them. With
every hold taken, a question offers none and the decider must answer at once.
A body past the byte limit is refused instead of held. A verdict settles only
the request it names and cannot change the policy. An upstream connection the
proxy opened before the request may time out while the request is held; the
request then fails rather than reaching the upstream.

The daemon runs a request decider, and holds, when its environment asks for
them. Both use the NATS server and lease of `EGRESS_PROXY_VIOLATION_NATS_URL`
and `EGRESS_PROXY_LEASE_ID`.

| Variable | Sets |
| --- | --- |
| `EGRESS_PROXY_REQUEST_DECIDER_TIMEOUT_MS` | Turns the request decider on, and how long to wait for its answer. |
| `EGRESS_PROXY_REQUEST_DECIDER_MAX_IN_FLIGHT` | How many requests may await it at once (16 unless set). |
| `EGRESS_PROXY_HOLD_TIMEOUT_MS` | Turns holds on, and how long a held request waits for its verdict. Needs the request decider. |
| `EGRESS_PROXY_MAX_HELD` | How many requests may be held at once (8 unless set). |
| `EGRESS_PROXY_MAX_HELD_BYTES` | How many body bytes the held requests may keep in memory together (8 MiB unless set). |

The `fuzzing` feature exposes `fuzz_support`, entry points that feed untrusted bytes to the HTTP request
parsers. It is for fuzz targets and is not meant for production builds.

The cargo-fuzz targets live in `fuzz/`, outside the Cargo workspace, and need a nightly toolchain:
`cargo +nightly fuzz run proxied_head` or `cargo +nightly fuzz run chunked_body` from this directory.
`.github/workflows/sandbox-fuzz.yml` runs both targets every week and on demand, and uploads any crashing input as an
artifact.
