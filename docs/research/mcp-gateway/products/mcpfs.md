# MCPFS shell access to MCP tools and resources

Evidence snapshot retrieved 2026-12-04. The upstream README calls MCPFS a
"developer demo" and recommends trusted MCP servers. Its interface is a
reference for shell-based workloads that use connectors.
[MCPFS repository snapshot](https://github.com/openai/mcpfs/tree/48b359f59fb58b7d679594d42dadaa205fd2e62c)

## Shell workflow

MCPFS mounts MCP servers with Linux FUSE or serves them to a Linux guest over
vhost-user virtio-fs. Search matches the names and descriptions in the mount's
catalog snapshot and returns paths. A caller can inspect one executable with
`--help`, invoke it with named arguments or JSON, and pipe its output into
another command. Resources and skills appear as readable files. The mount
discovers names and schemas at startup and refreshes them on remount.
[Filesystem layout and search](https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/README.md#files-and-names)

A read-only mount protects the filesystem namespace from writes. Executing a
mounted tool still acts with the backend's MCP credentials and can change
upstream state. The mounted executable delivers the request to its daemon
through a Linux ioctl interface.
[Guest credential boundary](https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/README.md#serve-a-virtio-fs-share) ·
[Invocation ABI](https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/README.md#invocation-abi)

## Application to TrogonAI

The Wasm agent already imports the host MCP client, and its script runtime
already provides discovery, schema inspection, and invocation. A shell process
in a leased sandbox would need its own admitted route. For example, a Python
script could find a support-ticket lookup tool, inspect the query schema, and
consume the response as JSON while the host uses the session's connection.
[Harness WIT worlds](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/wit/worlds.wit) ·
[Script host contract](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/wit/deps/trogonstack-trogonai-script-0.3.0/sandbox.wit)

When a shell workload needs a managed connector, evaluate a CLI with `search`,
`describe`, and `call` over the session broker. Start with one read-only tool
on one sandbox provider. Verify that excluded tools stay hidden and blocked,
revocation blocks the next call, and the host retains provider credentials.
This follows the draft managed MCP design, which gives the trusted caller
responsibility for the upstream session and tool allowlists. Consider projecting
resources and skills into files when a consumer needs path-based access.
[Draft trusted MCP boundary](../../../adr/0096-connection-use-by-agents.md#_7-trusted-mcp-use-retains-its-protocol-aware-session-boundary)
