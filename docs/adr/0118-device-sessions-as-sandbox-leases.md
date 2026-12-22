---
number: "0118"
slug: device-sessions-as-sandbox-leases
status: draft
date: 2026-12-22
---

# ADR#0118: A Device Session Is a Sandbox Lease, Driven by a Signed Verb and Watched over Core NATS

## Context

An agent that builds a mobile app needs to install it on an iOS Simulator or
an Android Emulator, drive it, and read what is on screen. A person needs to
watch that device live and take it over. Coding agent products already ship
this. [T3 Code's Devices feature](https://github.com/pingdotgg/t3code/blob/main/docs/user/devices.md)
lets a user choose where devices come from: simulators installed on the
machine the agent runs on, a remote Mac reached over SSH, or
[Expo Simulators](https://docs.expo.dev/eas/simulators/introduction/), a
hosted service that bills each session by the minute and takes a concurrency
limit, a session length, and an idle limit.

Sandbox has no device or display concept. This ADR decides how a device fits
the existing lease, capability, and NATS model, and records the constraints
that shaped the decision.

### What Sandbox has today

- A lease is the unit of admission, quota, placement, signed dispatch, and
  release. Workers dial out to NATS and need no inbound port.
- A worker advertises a `ProviderCapabilityProfile` in a heartbeat on
  `sandbox.worker.heartbeat.<provider>.<worker>`, by default every 10 seconds.
  The broker keeps profiles in memory and evicts a worker it has not heard
  from within the heartbeat TTL.
- The browser capability is the closest precedent for a surface that needs
  host software. The Docker worker earns `supports_browser` only after a
  startup probe on an operator-pinned image, and no other worker claims it.
- The terminal is the closest precedent for a live stream. Each input is a
  signed request on `sandbox.lease.terminal.<lease_id>`. Output is published
  on Core NATS to `sandbox.terminal.out.<terminal_id>` as JSON with base64
  data, in chunks of at most 16 KiB, and is never stored.
- The terminal output subject carries no tenant or lease token.
  [Client NATS permissions](../reference/sandbox/client-nats-permissions.md)
  records that the terminal id is a bearer capability and that NATS
  permissions, not the broker, are the isolation boundary between tenants.
- The WebSocket gateway relays terminal output as JSON text frames and
  ignores binary frames. It binds a terminal to a tenant, account, and lease
  in a KV record, and allows one writer per terminal.
- HTTP preview answers a WebSocket upgrade with `501`. The broker-routed
  preview path buffers bodies and caps them at 192 KiB.
- Only file verbs use the chunked transfer (`Sandbox-Transfer: chunks-v1`),
  which sends a payload inline up to 64 KiB and otherwise lets the receiver
  pull 64 KiB chunks, up to 128 MiB.
- `NativeHandle` already carries an optional vendor URL, and only one worker
  fills it in.
- Hosted vendor workers read their vendor API key from an operator
  environment variable. No tenant brings its own vendor account.
- Quotas are CPU seconds and wall seconds for each tenant and month, plus a
  broker-wide active lease cap and each worker's `max_concurrent_sandboxes`.
  No limit is scoped to a provider or a capability.
- Extending a lease checks the broker's lifetime cap, not the lifetime the
  worker advertises in its profile.
- No worker is bound to a tenant. Any worker of a kind can receive any
  tenant's lease.
- The native Darwin guest boots through `VZLinuxBootLoader` with no graphics
  device, so it cannot run Xcode or a simulator.
- No worker passes `/dev/kvm` or another host device into a lease, and the
  Docker worker rejects privileged containers.
- The macOS subprocess worker runs commands under a deny-by-default Seatbelt
  profile whose Mach service allowlist does not include CoreSimulator.
- `IsolationTier` has no value for code that runs as host processes with no
  boundary.
- Sandbox payloads are serde JSON and sandbox subjects carry no version
  token. Callers authenticate with a bearer API key in a NATS header.

### What Apple allows

- The iOS Simulator runs only on a Mac with Xcode, and a simulator build of
  an app is compiled there. A Linux lease can hold a prebuilt simulator app
  and cannot produce one.
- The [macOS license](https://www.apple.com/legal/sla/docs/macOSTahoe.pdf)
  permits up to two additional virtual instances on an Apple-branded computer
  for development and testing, and states that this grant does not permit use
  "in connection with service bureau, time-sharing, terminal sharing, relay
  service or other similar types of services" except as its leasing section
  allows.
- The leasing section permits leasing a Mac for "Permitted Developer
  Services" only when "each lease period must be for a minimum period of
  twenty-four (24) consecutive hours" and the lessee has "sole and exclusive
  use and control" of the software and hardware.
- Nested virtualization in Virtualization.framework needs macOS 15 and an M3
  or later chip, and
  [Tart reports](https://tart.run/faq/) that it works for Linux guests only.
- Published figures for simulator density vary from about 1 GB to about 4 GB
  of memory for each simulator, and no Apple guidance exists.

### What Android allows

- The emulator needs hardware acceleration that matches the host CPU: KVM on
  Linux and Hypervisor.framework on macOS. Google's
  [acceleration guide](https://developer.android.com/studio/run/emulator-acceleration)
  says a VM-accelerated emulator cannot run inside another VM or Docker,
  while Google's
  [container scripts](https://github.com/google/android-emulator-container-scripts)
  document exactly that with KVM exposed on bare metal or a cloud VM that
  offers nested virtualization.
- Firecracker's
  [host setup guide](https://github.com/firecracker-microvm/firecracker/blob/main/docs/prod-host-setup.md)
  advises disabling nested virtualization, so an emulator inside a
  Firecracker guest is not a supported path.
- System images fall under the Android SDK license, whose grant is not
  sublicensable. No source confirms a right to redistribute Google APIs or
  Play Store images.
- The emulator exposes a gRPC control service with screenshot streaming and
  input, and [scrcpy](https://github.com/Genymobile/scrcpy/blob/master/doc/video.md)
  streams H.264 at a default 8 Mbps with a stated latency of 35 to 70 ms and
  sends a frame only when the screen changes.

### What hosted simulator services offer

Expo Simulators is the service the reference product integrates, and its
[REST API](https://docs.expo.dev/eas/simulators/reference/rest-api/) is the
shape a vendor worker must fit:

- `POST /v2/device-run-sessions` creates a session for an Expo project
  (`appId`) and a platform, and returns before the device is ready. A caller
  polls until `status` is `in-progress` and `remoteConfig` is present.
- Authentication is an Expo access token as a bearer token. A robot user
  needs the Runner role. Only paid plans can start sessions, and the session
  bills the account that owns the project.
- `maxDurationMinutes` is at most 115. `maxIdleTimeMinutes` is optional.
  Watching the preview does not count as activity.
- At the plan's concurrency limit, a new session queues.
- A session provisions one controller, chosen by `type`: `agent-device`,
  `argent`, `appium`, or `web-preview-only`. For `agent-device`,
  `remoteConfig` returns a controller URL and token.
- `remoteConfig` also returns `webPreviewUrl` and `webPreviewToken`. Anyone
  holding the token can view and control the device without an Expo login.
  `frameAncestors` and `corsOrigins` name the origins allowed to embed the
  preview and call its API, and are set when the session is created.
- Artifacts and logs are kept for 30 days. The CLI commands are marked
  experimental.

Other vendors sell the same shape with different prices and limits, among
them Limrun, Revyl, Appetize, and Genymotion. Each has session create, a
controller, and a browser stream.

### What a self-hosted device farm offers

[Simlock](https://github.com/callstackincubator/simlock) is an MIT-licensed
project from Callstack that leases iOS Simulators, Android Emulators, and
enrolled phones to agents on machines the operator owns:

- A worker owns devices and
  [connects out to a gateway](https://incubator.callstack.com/simlock/docs/concepts/workers-and-gateways),
  which queues requests and places them by installed runtime, warm devices,
  and capacity. A worker needs no inbound port.
- A [lease](https://incubator.callstack.com/simlock/docs/concepts/leases) has
  a time to live and an optional idle limit. Watching the screen stream does
  not count as use. A simulator serves one lease and is then deleted, and
  release returns before the deletion finishes.
- Its HTTP API runs `simctl` and `adb` commands, moves files, opens tunnels,
  and serves screen and input. A handover credential limits a caller to one
  lease and denies raw commands.
- Its [token documentation](https://incubator.callstack.com/simlock/docs/concepts/tokens-and-roles)
  says to treat an agent token "like shell access to your workers" and that
  "Agents that do not trust each other need workers of their own."
- Its optional [iOS sandbox](https://incubator.callstack.com/simlock/docs/worker/ios-sandbox)
  is described as "weaker than a virtual machine". It leaves open the Mac
  services that CoreSimulator shares between simulators and every outbound
  connection.
- An iOS Simulator has no network of its own, so a
  [reverse tunnel](https://incubator.callstack.com/simlock/docs/using-devices/tunnels)
  for a dev server listens on the worker's loopback, and two leases on one
  worker cannot use the same port.

### Capture and control tooling

- [agent-device](https://github.com/callstack/agent-device) is an open-source
  CLI and Node API that drives iOS through an accessibility bridge and
  XCTest, and Android through ADB. It returns accessibility snapshots whose
  element references are valid only until the next snapshot, and it can
  target a remote controller by URL and token.
- [Expo Device Hub](https://github.com/expo/expo-device-hub) streams the iOS
  Simulator as MJPEG or H.264 and the Android Emulator as H.264 decoded with
  WebCodecs, and takes touch input from the browser.
- Tools that stream the iOS Simulator with low latency read its framebuffer
  through private Xcode frameworks and encode it with the hardware H.264
  encoder. `simctl io recordVideo` writes a file and is not a stream. `idb
  video-stream` emits H.264, and its users report a keyframe interval of
  several seconds with no way to request a keyframe.
- Hardware encoding is reported to fail inside a macOS guest VM, which
  leaves software H.264.

### Transport facts

- NATS `max_payload` defaults to 1 MiB. Values above 8 MiB are not
  recommended, and exceeding the limit closes the connection.
- A Core NATS subscriber that falls behind drops messages or is disconnected.
  Nothing is redelivered.
- At 8 Mbps and 30 frames a second an average frame is about 33 KB. Keyframes
  are larger, and no source gives a size for a phone screen.
- WebCodecs `VideoDecoder` needs a secure context and is not available in
  every browser.
- No published precedent was found for carrying video frames over NATS or
  for using NATS as WebRTC signaling, so the transport choice below rests on
  measurement that has not been done yet.

## Decision

### A device session is a lease

A device session is a sandbox lease whose spec carries a `DeviceSpec`:
platform (`ios` or `android`), device model, runtime version, and an optional
application source. A lease holds exactly one device. `CapabilityRequirements`
gains `needs_device`, and `SdkFeature` gains `Device`.

Session length is `ttl_seconds`, the idle limit is `idle_timeout_seconds`,
and release shuts the device down and erases it. Admission, wall-second
quota, the lease state machine, signed dispatch, and fencing apply unchanged.

A device lease does not also run commands. An agent that needs a shell and a
device holds one lease of each kind.

### Device hosts and hosted vendors are separate provider kinds

- `device_host` is a worker that runs on the machine that owns the devices
  and dials out to NATS. On a Mac it serves iOS Simulators and Android
  Emulators. On a Linux host with KVM it serves Android Emulators. This one
  kind covers both "simulators on this machine" and "a remote Mac". The
  platform never opens SSH to a host and never holds a host's SSH key. A host
  connects to NATS directly, as every other worker does. A
  [leaf node](https://docs.nats.io/running-a-nats-service/configuration/leafnodes)
  on the host is an operator's choice that this design does not depend on.
- `expo_simulators` is a vendor worker that calls the Expo REST API. Each
  further vendor is its own kind and goes through the
  [sandbox provider integration skill](https://github.com/TrogonStack/trogonai/blob/main/.agents/skills/sandbox-provider-integration/SKILL.md).

A device does not run inside an existing lease. The Darwin guest has no
display, no worker exposes KVM to a guest, and nested virtualization inside
Firecracker is unsupported.

`ProviderKind` is a closed enum repeated by hand in the subject token table,
broker selection, the gateway, the MCP server, and the TypeScript client.
Adding these kinds changes every one of those lists.

### A device host serves one tenant

A simulator's apps run as processes of the host user with no boundary between
simulators, and the macOS license restricts shared and short-term use.
Simlock tells its operators the same about agents that do not trust each
other. A device host is therefore enrolled for exactly one tenant, and the
broker places a device lease only on a host enrolled for the lease's tenant.

Sandbox has no tenant-bound worker today, so this adds a placement
constraint: a worker's enrollment names its tenant, the heartbeat carries
it, and the broker rejects a mismatch before dispatch. A worker credential
is issued for that enrollment under
[ADR#0081](./0081-nats-tls-by-default-and-operator-mode-admission.md).

A platform-operated Mac pool shared between tenants is out of scope until a
license review settles whether per-session use qualifies under the leasing
terms. Hosted iOS comes from a vendor that carries that obligation.

The host worker advertises an isolation tier that says what is true.
`IsolationTier` gains a value for unconfined host processes, and no existing
tier is reused for it.

The operator installs Xcode, simulator runtimes, the Android SDK, and system
images. The project does not redistribute them.

### The capability is proven at startup and advertised in the heartbeat

`ProviderCapabilityProfile` gains a `DeviceCapability` section: the platforms
served, the runtime versions installed, the device models offered, whether a
screen stream, recording, and a vendor viewer are available, and how many
devices can run at once.

A host worker claims a platform only after a startup probe boots a device,
captures a frame, takes one controller snapshot, and shuts the device down.
A failed probe leaves the platform unadvertised, the same rule the browser
capability follows. The default profile declares no device support.

The device lists in the heartbeat are bounded. A host with more runtimes or
models than the bound advertises the newest and reports the rest through the
`describe` operation.

### A device source is a project resource

A device source is named `projects/{project}/deviceSources/{device_source}`
under [ADR#0046](./0046-project-anchored-resource-hierarchy.md). Environment
is an attribute, not a level. The broker stores sources in a tenant-scoped KV
bucket that follows the sandbox
[KV key layout](../architecture/sandbox/kv-key-layout.md).

- A host source names the enrolled device hosts it may use.
- A vendor source names the vendor, the vendor's project id, a credential
  reference, a concurrency limit, and default session and idle limits.

A lease request names a source or lets the broker choose among the project's
sources that satisfy the `DeviceSpec`.

Limits come from these places:

- A vendor source's concurrency limit is enforced by the broker with a KV
  compare-and-swap counter keyed by the source. This is the first limit
  scoped below a tenant.
- A host source is bounded by each host's advertised device capacity.
- The vendor worker advertises the vendor's session cap as
  `max_lease_lifetime_seconds`, 6,900 for Expo. Lease extension is changed to
  honor the lower of the broker cap and the worker's advertised lifetime.
- Device leases are denied for a tenant until an operator enables them,
  with the same deny-by-default tenant policy shape as native passthrough and
  hardening overrides.

### A vendor credential belongs to the tenant

Expo bills the account that owns the project and requires that project's id,
so an operator-wide key cannot serve tenants. A vendor source stores a
reference to a tenant-owned secret. The vendor worker obtains it for one
lease from the credential broker with `CredentialScope::ApiKey` for the
vendor's API host.

The token never appears in a lease spec, a heartbeat, an evidence event, a
log line, or a reply to a tenant. Validating a source makes one read-only
vendor call and reports the vendor's answer.

### Release reclaims the device, and a vendor session is bounded at create

- A host worker deletes the device on release and publishes the reclaimed
  event only after the deletion finishes. On startup it deletes every device
  it created that has no running lease.
- The vendor worker sets the vendor's duration and idle limits from the lease
  on every create and advertises `supports_native_auto_stop`, so a session
  ends at the vendor even when no worker is alive to stop it.
- The vendor worker records the vendor session id durably before it waits
  for the device, stops the session on release, and after a restart stops
  every recorded session whose lease has ended.
- The vendor worker never stops a session it did not record. A tenant's
  vendor account can hold sessions that other tools started.
- A create whose reply is lost leaves a session the worker cannot name. The
  limits set at create bound what it costs.

### One signed verb carries every device operation

Callers send device operations to `sandbox.lease.device.<lease_id>`. The
broker authenticates the caller, checks that the lease is running and was
admitted with `needs_device`, records activity, and forwards a signed
dispatch to `sandbox.provider.<kind>.device.<lease_id>`. The payload is a
tagged `DeviceOp`, the shape `TerminalOp` and the file operations already
use.

The first version defines these operations:

| Operation | Purpose |
| --- | --- |
| `describe` | Report the device model, runtime, screen size, and state |
| `snapshot` | Return the accessibility tree with element references |
| `tap`, `swipe`, `type_text`, `press_button` | Act on the device |
| `open_url`, `install_app`, `launch_app`, `terminate_app` | Manage the app under test |
| `screenshot` | Return one still image |
| `start_recording`, `stop_recording` | Record the screen to an artifact |
| `attach_viewer`, `renew_viewer`, `detach_viewer` | Start, keep, and stop a screen stream |
| `request_keyframe` | Ask the encoder for a keyframe |
| `take_control`, `release_control` | Move input authority between principals |

Rules for the verb:

- Element references from `snapshot` are valid until the next `snapshot`.
- An operation that changes the device is never retried automatically. A
  timeout has an unknown outcome, and the caller inspects state before
  acting again. Read operations may be retried.
- `screenshot` replies use the chunked transfer, so the device verb joins the
  subjects that transfer applies to. A screenshot is capped at the harness
  image limit of 5 MiB.
- The worker adapts operations to a controller and keeps the controller's
  credentials. The host worker runs a local controller. The Expo worker
  creates sessions of type `agent-device` and forwards operations to the
  controller URL in `remoteConfig`.

Adding the verb touches the lease verb list and filter, the subject
builders, the broker's client verb table and lease routes, the broker and
worker handlers, the gateway tools, and the Rust and TypeScript clients.

### Screen frames travel on Core NATS and are never stored

A host worker publishes the screen to:

```text
sandbox.device.screen.<tenant_id>.<lease_id>
```

The tenant token lets a tenant credential be limited to its own screens by
subject permission. The terminal output subject has no such token, and this
ADR does not repeat that.

- The worker encodes and publishes only while a viewer is attached.
  `attach_viewer` returns a viewer lease that `renew_viewer` extends, and
  the worker stops the encoder when the last viewer lease expires.
- Each message is one H.264 access unit in Annex B form as raw bytes, with
  no B-frames. Sequence number, presentation time, and a keyframe flag
  travel in `Sandbox-Device-*` headers. Keyframes carry the parameter sets
  inline.
- An access unit larger than 64 KiB is split into ordered fragments that
  share a sequence number, which keeps every message far below the default
  `max_payload`.
- A viewer that sees a sequence gap discards frames until the next keyframe
  and sends `request_keyframe`. Nothing is replayed, and an attach always
  starts at a keyframe. A capture path that cannot produce a keyframe on
  demand is not eligible.
- Publishing a frame is not lease activity. Device operations are. A device
  that is only watched reaches its idle limit, the rule Expo and Simlock
  apply.
- No JetStream stream captures `sandbox.device.screen.>`.
- The encoder starts at 30 frames a second, a 4 Mbps ceiling, and a longest
  side of 1,280 pixels. These are starting values and are replaced by the
  measurement described under Open Questions.

A client that cannot decode the stream polls `screenshot` instead.

### Viewers reach the screen through the gateway

A browser never connects to NATS, as
[ADR#0018](./0018-connectrpc-gateway-for-browser-product-surfaces.md)
requires. The sandbox WebSocket gateway subscribes to one lease's screen
subject after it checks the caller's tenant and the lease binding, and relays
each fragment as a binary WebSocket frame. The gateway gains binary frames
for this, since it sends only JSON text today.

The gateway keeps a bounded queue for each viewer. When a viewer falls
behind, the gateway drops queued frames, forwards from the next keyframe, and
requests one. It never buffers without bound and never slows the publisher.

Console shows the device through its server-side WebSocket proxy, the path
the Board terminal panel already uses, so the sandbox credential stays on
the server. The browser decodes with WebCodecs.

A vendor session's screen does not cross NATS in the first version. The Expo
worker creates the session with `frameAncestors` and `corsOrigins` set to the
configured Console origin, and `attach_viewer` returns a viewer grant that
holds the vendor's preview URL and token. That token lets its holder control
the device, so a vendor viewer grant is issued only to a principal allowed to
control, expires with the lease, and is never logged or written to evidence.

### One principal controls a device at a time

Viewing and controlling are separate grants, and both are denied by default,
following [ADR#0115](./0115-rex-nats-binding.md). A lease has one control
holder, initially the principal that created it. `take_control` moves
control to a principal that holds the control grant, and operations from
anyone else that change the device fail with a typed `ControlHeld` error
until `release_control`. Every change of holder is an evidence event.

On a vendor session a viewer grant implies control, because the vendor's
preview does not separate them. Console states this where it offers the
viewer.

### Events are evidence, and pixels and keystrokes are not

The worker publishes normalized events to `sandbox.evidence.<lease_id>.device`:
device booted, app installed, viewer attached and detached, control changed,
recording started and stopped, and artifact available.

Frame bytes, screenshots, typed text, accessibility text, and vendor tokens
never enter a stream, a log, a trace, or an error detail.

Recording is off until `start_recording`. The worker writes the recording
locally and, on `stop_recording`, stores it through a claim check and
publishes an event that carries the reference. A recording never travels as
a NATS message. The owner of that storage is an open question below.

### Agents use devices through sandbox tools

`trogon-sandbox-mcp` gains device tools that map to the verb. `snapshot` is
the default way for an agent to read the screen, because text costs less than
an image. `screenshot` returns MCP image content, which the sandbox MCP
server does not produce today, within the harness limits of 5 MiB for an
image and eight images for a result.

Whether an agent may use devices is a Harness decision: a host grant exposes
the device tools and a session rule can require approval. The tenant policy
in Sandbox decides whether device leases exist at all. The decisions are
independent, and each must allow the call.

### The verb follows the sandbox wire contract as it stands

The device verb uses the existing sandbox grammar, serde JSON envelopes, and
bearer authentication, so signed dispatch, fencing, and quota apply without
a second code path. That grammar predates
[ADR#0009](./0009-protocol-buffers-wire-contracts.md),
[ADR#0055](./0055-nats-subject-design-jsonrpc-bindings.md), and
[ADR#0082](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md),
and this ADR does not move one verb ahead of the rest of the family.

The new subjects still honor the rules that do not depend on the envelope:
tokens are lower snake case, cardinality is bounded by tenants and leases, no
subject names a request or a message, and every subject stays under 16
tokens. The channel list, payload references, and headers are documented as
[ADR#0054](./0054-nats-protocol-binding-documentation.md) requires.

## Alternatives Considered

### Open SSH from the platform to a device host

Rejected. The platform would hold host SSH keys and need a route into the
tenant's network. A worker that dials out to NATS gives the same reach with a
credential scoped to one enrollment.

### Run the device inside an existing lease

Rejected. The Darwin guest is headless, no worker exposes KVM or a host
device to a guest, and nested virtualization is unsupported or untested on
the microVM path.

### Run a shared Mac pool with macOS guest VMs

Deferred. The license allows two additional instances on a Mac, restricts
time-sharing use, and sets a 24-hour minimum on leases. Hardware encoding is
also unreliable inside a guest.

### Extend the subprocess worker on macOS

Rejected. Its Seatbelt profile denies the Mach services CoreSimulator needs,
and widening a profile built to confine commands would weaken it for every
lease.

### Put screen frames on JetStream

Rejected. Stored frames are a replay path for everything a person saw or
typed, and retention would cost storage for data nobody replays.

### Send frames as base64 JSON like terminal output

Rejected. Base64 adds a third to every frame and JSON parsing adds work for
each one. Terminal chunks are small and bursty, and video is neither.

### Use WebRTC for media and NATS for signaling

Deferred. WebRTC adds TURN servers, open UDP paths, and a media route that
bypasses the gateway's authorization. It becomes the transport if the
measurement shows the NATS relay cannot meet the latency or cost target.

### Stream MJPEG

Rejected as the primary transport because of bandwidth. Polling `screenshot`
covers clients that cannot decode H.264.

### Carry the vendor's viewer through HTTP preview

Rejected. Preview refuses WebSocket upgrades and buffers small bodies on the
broker-routed path.

### Accept input on an unsigned subject

Rejected. Terminal output shows what a subject without a broker check costs,
and injected input is worse than leaked output.

### Give the controller URL and token to the agent

Rejected as the default. The token would sit where agent-run code can read
it, and agents would drive vendor devices through a different contract than
host devices.

### Use one operator-wide vendor key

Rejected. The vendor bills the account behind the key and needs the tenant's
project id.

### Run Android in a container instead of the emulator

Deferred. Redroid and Waydroid need a privileged container and host kernel
modules, and they share the host kernel.

### Build a device service outside Sandbox

Rejected. It would rebuild admission, quota, worker heartbeats, signed
dispatch, and release.

### Put a Simlock gateway in front of the device hosts

Rejected. The gateway would be another queue, placement engine, and lease
clock beside the broker, with its own tokens, and an agent token on it is
shell access to the worker that holds the lease. A Simlock worker on one
device host, driven by a device host worker that keeps its token, remains a
candidate under the controller choice in Open Questions.

## Consequences

- An agent drives every device through one contract, whatever the source.
- iOS needs a Mac the tenant controls or a vendor account the tenant pays
  for. The platform does not offer hosted iOS of its own.
- Sandbox gains its first tenant-bound worker, its first tenant-owned vendor
  credential, and its first limit scoped to a resource below the tenant.
  Each is a broker change that other features can reuse.
- The gateway carries binary frames and a drop policy, and its NATS
  credential can read every tenant's screens. That credential is as
  sensitive as the one that reads terminal output.
- Live video uses broker-independent Core NATS fan-out, so NATS server and
  gateway egress grow with viewers and bitrate. The cost is unmeasured.
- A person watching a vendor session can also control it.
- A watched but idle device is released at its idle limit.
- Capture on iOS depends on private Xcode frameworks, so an Xcode release
  can break a host worker until the capture path is updated.
- Extending a lease past a vendor's session cap fails, where today the
  broker would allow it.
- `ProviderKind`, `IsolationTier`, the capability matrix, and the conformance
  declarations change together.

## Open Questions

- Measurement. Before this ADR is accepted, a controlled experiment under
  the [run controlled experiments skill](https://github.com/TrogonStack/trogonai/blob/main/.agents/skills/run-controlled-experiments/SKILL.md)
  compares the NATS relay with a WebRTC baseline on glass-to-glass latency,
  frame loss, keyframe size, and server and gateway load as viewers increase.
  Its results replace the starting encoder values.
- License review. Whether a tenant-owned Mac driven by an agent and watched
  by its owner needs anything beyond the tenant's own macOS license, and
  whether any shared pool is possible.
- Artifact owner. Whether recordings and screenshots belong to session
  artifacts or to the Files domain of
  [ADR#0108](./0108-files-domain-owns-provider-file-import-and-storage.md),
  and what retention applies.
- Controller choice. Whether the host worker embeds agent-device, runs a
  local Simlock worker for device creation, warm devices, and crash recovery,
  or implements the operations directly, and which capture path it uses on
  iOS.
- Build location. Where a simulator build is produced and how it reaches the
  device, since a device lease runs no commands, no macOS worker is
  qualified to run Xcode, and the chunked transfer stops at 128 MiB.
- Dev server reach. How an app on a device loads from a dev server in a
  workspace lease, since preview refuses WebSocket upgrades and a simulator
  shares its host's loopback.
- Source validation. Which read-only vendor call proves that a token can
  start a session, since Expo reports a missing paid plan only at create.
- Vendor screen parity. Whether a vendor session's screen should be relayed
  through the gateway so that viewing and controlling can be separated.
- Android acceleration. Which hosts are supported for Linux device hosts,
  given that Google's documents disagree about emulators inside VMs.
- Usage unit. How device minutes on a vendor source are reported, since
  Sandbox accounts in CPU and wall seconds and carries no price.
- Input rate. Whether a live drag sent as signed requests through the broker
  is responsive enough, or whether input needs a signed session with a
  direct stream to the worker.

## References

- [ADR#0009: Protocol Buffers Wire Contracts](./0009-protocol-buffers-wire-contracts.md)
- [ADR#0018: ConnectRPC Gateway for Browser Product Surfaces](./0018-connectrpc-gateway-for-browser-product-surfaces.md)
- [ADR#0046: Project-Anchored Resource Hierarchy for the Credential Platform](./0046-project-anchored-resource-hierarchy.md)
- [ADR#0054: NATS Protocol Binding Documentation](./0054-nats-protocol-binding-documentation.md)
- [ADR#0055: NATS Subject Design for JSON-RPC Protocol Bindings](./0055-nats-subject-design-jsonrpc-bindings.md)
- [ADR#0081: Every NATS Connection Uses TLS Unless Explicitly Disabled, and Clients Enter Operator-Mode Accounts Only Through Platform Credentials or the Auth Callout](./0081-nats-tls-by-default-and-operator-mode-admission.md)
- [ADR#0082: Inside the Bus the Principal Is Derived from the Subject, and Proof of Possession Is Enforced Only at the External Edge](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md)
- [ADR#0108: A Files Domain Imports and Stores Provider Files Through the Connector Relay, and Board Keeps Only a Provider Reference and Its Availability](./0108-files-domain-owns-provider-file-import-and-storage.md)
- [ADR#0115: Rex Terminal Server NATS Binding](./0115-rex-nats-binding.md)
- [Sandbox product overview](../product/sandbox.md)
- [Sandbox capability profiles](../architecture/sandbox/capability-profiles.md)
- [Client NATS permissions](../reference/sandbox/client-nats-permissions.md)
- [Run a headless browser](../how-to/sandbox/run-a-headless-browser.md)
- [Expose sandbox ports](../how-to/sandbox/expose-sandbox-ports.md)
- [Native Darwin on macOS](../reference/sandbox/native-darwin-macos.md)
- [T3 Code devices](https://github.com/pingdotgg/t3code/blob/main/docs/user/devices.md)
- [Expo Simulators introduction](https://docs.expo.dev/eas/simulators/introduction/)
- [Expo Simulators REST API](https://docs.expo.dev/eas/simulators/reference/rest-api/)
- [Expo Simulators limitations](https://docs.expo.dev/eas/simulators/limitations/)
- [Expo Simulators: hand off a session](https://docs.expo.dev/eas/simulators/how-to/hand-off-a-session/)
- [Expo Device Hub](https://github.com/expo/expo-device-hub)
- [agent-device](https://github.com/callstack/agent-device)
- [Simlock](https://github.com/callstackincubator/simlock)
- [Simlock workers and gateways](https://incubator.callstack.com/simlock/docs/concepts/workers-and-gateways)
- [Simlock leases and requesters](https://incubator.callstack.com/simlock/docs/concepts/leases)
- [Simlock tokens and roles](https://incubator.callstack.com/simlock/docs/concepts/tokens-and-roles)
- [Simlock iOS sandbox](https://incubator.callstack.com/simlock/docs/worker/ios-sandbox)
- [Simlock tunnels](https://incubator.callstack.com/simlock/docs/using-devices/tunnels)
- [macOS software license agreement](https://www.apple.com/legal/sla/docs/macOSTahoe.pdf)
- [Nested virtualization in Virtualization.framework](https://developer.apple.com/documentation/virtualization/vzgenericplatformconfiguration/isnestedvirtualizationsupported)
- [Android Emulator hardware acceleration](https://developer.android.com/studio/run/emulator-acceleration)
- [Android Emulator container scripts](https://github.com/google/android-emulator-container-scripts)
- [Android Emulator gRPC controller](https://android.googlesource.com/platform/external/qemu/+/refs/heads/emu-master-dev/android/android-grpc/services/emulator-controller/proto/emulator_controller.proto)
- [Firecracker production host setup](https://github.com/firecracker-microvm/firecracker/blob/main/docs/prod-host-setup.md)
- [scrcpy video](https://github.com/Genymobile/scrcpy/blob/master/doc/video.md)
- [NATS max_payload](https://docs.nats.io/reference/config/max_payload)
- [NATS leaf nodes](https://docs.nats.io/running-a-nats-service/configuration/leafnodes)
- [WebCodecs VideoDecoder](https://developer.mozilla.org/en-US/docs/Web/API/VideoDecoder)
