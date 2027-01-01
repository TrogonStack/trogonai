# Sandbox providers

A sandbox lease requests a place to run work. The provider determines what runs
there, which operations the lease can use, and what survives a pause. The
entries below describe worker implementations in the public repository.
Availability in a deployment depends on which workers the operator connects
and which capabilities they advertise. [Sandbox product overview](../product/sandbox.md)

## Choose by execution environment

| Provider | What runs for a lease | What to check before choosing it |
| --- | --- | --- |
| <span id="agent37">Agent37</span> | A gVisor instance created from an Agent37 template. | The worker creates one instance per lease and runs commands and file transfers through the exec endpoint. It publishes an exposed port at a public URL that carries no authentication. Native snapshots are unsupported, and the worker refuses size requests Agent37 cannot meet instead of rounding them down. [Worker guide](../how-to/sandbox/agent37-worker.md) · [Worker source][agent37] |
| <span id="azure_container_apps">Azure Container Apps</span> | A Dynamic Sessions instance in an operator-configured pool. | The worker allocates the session and stages an empty, Git or object-store workspace. A request with environment variables or a snapshot image is refused. [Worker documentation][aca] |
| <span id="celesto">Celesto</span> | A Celesto Cloud computer created from an operator-configured template. | Request `celesto` explicitly. The worker requires an exact template and size match, runs buffered foreground commands, and preserves disk across stop and start. It supports open networking. [Worker guide](../how-to/sandbox/celesto-worker.md) |
| <span id="daytona">Daytona</span> | A Daytona v2 Linux sandbox started from a named image. | Stopping the guest preserves files and ends processes. The worker can expose preview ports and run detached commands. Native checkpoints capture the disk as an image. OCI export is unsupported. [Daytona worker guide](../how-to/sandbox/daytona-worker.md) |
| <span id="docker_sandboxes">Docker Sandboxes</span> | A Docker Cloud microVM booted from an OCI image. | Use a Docker account with Cloud Sandboxes access and a trusted process endpoint. [Worker guide](../how-to/sandbox/docker-sandboxes-worker.md) |
| <span id="e2b">E2B</span> | An E2B sandbox created from a template. | The worker handles commands, files and terminals. Its native snapshots restore through E2B templates. [Worker documentation][e2b] · [Capability profile][e2b-profile] |
| <span id="fly">Fly.io</span> | A Fly Machine. | Native volume snapshots require a configured workspace volume. A restore uses the snapshot's region and image. [Worker documentation][fly] |
| <span id="instabox">InstaBox</span> | A Linux VM created from an InstaBox template. | The worker creates one machine per lease and supports foreground commands, file reads and writes, public HTTPS ports and pause/resume. The baseline does not advertise native snapshots, terminals, file watches or general network-policy controls. [Worker guide](../how-to/sandbox/instabox-worker.md) · [Worker source][instabox] |
| <span id="modal">Modal</span> | A Modal Sandbox created through the Modal Python SDK. | The worker host needs Python, the Modal SDK and access to the Modal account. The bridge implements commands, file uploads, tunnels and filesystem snapshots. [Worker implementation][modal] |
| <span id="space">SPACE</span> | A Firecracker microVM reached through the SPACE API. | Commands stream through a separate data-plane endpoint. The worker accepts the default egress policy and refuses port exposure and volumes. [Worker documentation][space] |
| <span id="vercel">Vercel</span> | A Vercel Sandbox microVM for a supported runtime or a Vercel-native snapshot. | Team plan limits apply to CPU and lease duration. Persistence across pause and resume is an explicit option. Snapshots stay with Vercel. [Worker documentation][vercel] |
| <span id="darwin_vm">Native Darwin</span> | An ARM64 Darwin VM for each lease on an Apple Silicon Mac. | Requires a signed VM host and a compatible guest image. Operators can grant live workspace shares and enable HTTP previews or cold disk snapshots. [Darwin worker guide](../how-to/sandbox/run-a-darwin-worker.md) · [Tested capabilities](./sandbox/native-darwin-macos.md) |
| <span id="firecracker">Direct Firecracker</span> | A microVM launched on the operator's Linux host. | Requires KVM, a guest kernel and a root filesystem with the guest agent. Commands reach the guest over vsock, including when the VM has no network device. [Firecracker worker guide](../how-to/sandbox/firecracker-worker.md) |
| <span id="hyperlight">Hyperlight</span> | A Wasm component in a hypervisor-isolated guest. | The worker's Wasm backend requires a build with `trogon_hyperlight_wasm` and a host with KVM or MSHV on Linux, or WHP on Windows. Compatible snapshots use the Hyperlight OCI artifact type. [Build the worker][hyperlight] |
| <span id="k8s_micro_vm">Kubernetes</span> | A Job and pod for each lease. | The cluster's configured RuntimeClasses determine the isolation tiers the worker advertises. It supports terminals and in-place rollback. [Worker documentation][k8s] · [Capability profile][k8s-profile] |
| <span id="kube_virt">KubeVirt</span> | A full virtual machine on a KubeVirt cluster. | The worker advertises disk checkpoints and restore. Its profile declares no egress enforcement, which matters for workloads that require outbound restrictions. [Capability profile][kubevirt] |
| <span id="local_docker">Local Docker</span> | A container on the worker's local Docker daemon. | Pause and resume keep the container in place. Live checkpoints use CRIU on a compatible host and restore against the original parent image. [Worker documentation][docker] · [Capability profile][docker-profile] |
| <span id="proxmox">Proxmox</span> | An ephemeral linked clone of a Proxmox VE template VM. | Commands and file transfers use the QEMU guest agent. The default clone has no network interface. The worker's lease profile excludes snapshots and in-place rollback. [Worker documentation][proxmox] · [Capability profile][proxmox-profile] |
| <span id="subprocess">Subprocess</span> | A process on the worker host, isolated by bubblewrap on Linux, Seatbelt on macOS, or an AppContainer or network-fenced account on Windows. | Capabilities depend on the platform and backend. The Linux and macOS workers advertise terminals and structured file operations. [Worker documentation][subprocess] · [Capability profile][subprocess-profile] |
| <span id="virtax">Virtax</span> | An ephemeral full VM on a self-hosted Virtax cluster. | Request only `virtax` with the configured image. Supports foreground commands, files, pause and memory suspend. Networking requires a tenant grant. Release deletes the VM and boot disk. [Worker guide](../how-to/sandbox/virtax-worker.md) |
| <span id="substrate">Agent Substrate</span> | An actor created from a digest-pinned image. An agent inside the actor serves commands, files and terminals. | A named or persistent actor can be suspended and reused. The worker accepts at most one exposed port. [Worker documentation][substrate] |
| <span id="v8_wasm">V8 / Wasmtime</span> | JavaScript in a V8 isolate or a WebAssembly component in Wasmtime, inside the worker process. | Choose this for a guest program. Persistent JavaScript evaluation is optional. Workloads that need an operating-system shell or hardware virtualization require a different environment. [Worker documentation][v8-wasm] |
| <span id="wasmcloud">wasmCloud</span> | A `wasi:cli/run@0.3.0` component run as a workload on a wasmCloud v2 host, on Cosmonic Desktop or a `wash host`. | A lease must name the provider, because it is not eligible for tier placement. The guest imports only `wasi:cli`, `wasi:clocks` and `wasi:random` at 0.3.x, has one linear memory and no core start function, and comes from a registry that is neither loopback nor the publish registry unless the operator allowlists it. The guest never sees the run token. Output is captured as lifecycle events, and a guest that calls `wasi:cli/exit` fails the run and loses its output. The profile advertises runtime resource limits, deny-only egress at best-effort enforcement and a 1500 ms cold start, and nothing else. The worker refuses a non-registry image, a registry `pull_secret`, provider-native options, a non-empty workspace, preopens, allowed egress, mounts, drives, exposed ports, a bare boot mode, secret bindings, snapshot output, a network policy other than deny-all, platform options, `vcpu_millis`, `disk_mib`, `working_dir`, `user`, `privileged` and a filesystem policy. [Worker guide](../how-to/sandbox/wasmcloud-worker.md) · [How it works](../architecture/sandbox/wasmcloud-provider.md) · [Capability profile][wasmcloud-profile] |
| <span id="wasmkernel">wasmkernel</span> | An arm64 Alpine Linux guest under CPU emulation in WebAssembly, in a host process of its own on the operator's machine. Needs no KVM, root or container engine. | Request only `wasmkernel` with the worker's template. A lease has no network of any kind, and interpreters run about 5 to 35 times slower than natively. wasmkernel is young and has had no outside security review, so do not make it the only wall between hostile tenants. The operator supplies the GPL-2.0-only kernel files. Supports attached and detached commands, streaming, signals and structured file operations. Terminals, snapshots and images of the caller's own are not supported. [Worker guide](../how-to/sandbox/wasmkernel-worker.md) · [Capability profile][wasmkernel-profile] |

## Test worker

| Provider | Public implementation |
| --- | --- |
| <span id="mock">Memory</span> | A NATS worker for integration tests. Files live in a map, commands return scripted results and terminal input is echoed. It starts no guest process. [Worker documentation][memory] |

## Check a deployment

Use the [provider option matrix](./sandbox/provider-option-matrix.md) to compare
declared support and inspect the profile a connected worker advertises.
Include required capabilities in the lease request when the workload depends
on a terminal, checkpointing a running guest, or restricting outbound traffic
to an allowlist. The broker
checks the worker's heartbeat against the request. In TypeScript,
`sandbox.supports('fork')` checks whether the lease advertises fork support.
It returns `false` when the broker omits the capability list. [Worker selection][selection] · [TypeScript client][sdk]

To verify a worker, the provider conformance suite sends requests directly to
that worker over NATS. Supply a running worker and select the checks for its
execution model and advertised features. A suite run against the memory worker
exercises the protocol. Isolation and cleanup for a native workload require
running the checks against the intended backend. [Provider conformance suite][conformance]

[aca]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-aca-worker
[agent37]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-agent37-worker
[conformance]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-conformance
[e2b]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-e2b-worker
[e2b-profile]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/trogon-sandbox-e2b-worker/src/profile.rs
[fly]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-fly-worker
[instabox]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-instabox-worker
[hyperlight]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-hyperlight-worker
[k8s]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-k8s-worker
[k8s-profile]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/trogon-sandbox-k8s-worker/src/profile.rs
[kubevirt]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/trogon-sandbox-kubevirt-worker/src/profile.rs
[memory]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-memory-worker
[modal]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-modal-worker/src
[docker]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-docker-worker
[docker-profile]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/trogon-sandbox-docker-worker/src/profile.rs
[proxmox]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-proxmox-worker
[proxmox-profile]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/trogon-sandbox-proxmox-worker/src/profile.rs
[sdk]: https://github.com/TrogonStack/trogonai/tree/main/tsworkspace/packages/sandbox-ws-client
[selection]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/trogon-sandbox-broker/src/worker_registry/heartbeat_selection.rs
[space]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-space-worker
[substrate]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-substrate-worker
[subprocess]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-subprocess-worker
[subprocess-profile]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/trogon-sandbox-subprocess-worker/src/profile.rs
[v8-wasm]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-v8-wasm-worker
[vercel]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-vercel-worker
[wasmcloud-profile]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/trogon-sandbox-wasmcloud-worker/src/profile.rs
[wasmkernel-profile]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/trogon-sandbox-wasmkernel-worker/src/profile.rs
