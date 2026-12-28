# Sandbox offerings

An offering says what a lease request that targets one provider can rely on. It is built
from the capability profiles in worker heartbeats. A request can name a provider but not a
worker, so each value holds for every live worker of the provider.

| Source | Where the offering is |
| --- | --- |
| Broker, `sandbox.capability.list` | `offerings[]`, one entry per provider with a live worker, with `provider` and `live_workers`. A reply without the field comes from an older broker. |
| WebSocket gateway, `sandbox_list_capabilities` | `offering` on each provider entry, `null` with no live worker. A gateway that omits the field predates offerings. |
| `sandbox describe` | `offerings[]`, read from the gateway. |

The broker's `offerings` leave cordoned and draining workers out, because no new lease
lands on them. `profiles` in the same reply still includes both. The gateway does not see
cordons or drains.

## Fields

| Field | Value over the live workers |
| --- | --- |
| `display_name` | The platform's name for the provider. |
| `isolation_tier` | The weakest default tier. |
| `image.kinds` | The image kinds every worker states. Empty when any worker states none or the workers share no kind. An empty list never means any kind. |
| `image.default` | The image every worker is configured with: its template, pinned boot image or default image. `null` when they differ or advertise none. Some providers do not advertise a configured image yet. |
| `network.deny_all` | Whether every worker can deny all egress. |
| `network.enforcement` | The weakest egress enforcement level. |
| `create_spec` | The provider-specific part of a `SandboxSpec`: `image`, `cpu_seconds`, `memory_mib`, `boot_mode` and, for a pinned guest, `platform`. A client adds `network_policy`, `workspace` and `env` last. `null` without an advertised image or when workers need different values. |
| `limits.max_lifetime_seconds` | The shortest lease cap. `null` when no worker states one. |

## Actions

| Action | True when every live worker |
| --- | --- |
| `shell` | states that it boots a container or provider image, so `sandbox exec` reaches an operating system. |
| `files` | supports structured file operations (`sandbox fs workspace-op`). |
| `terminal` | supports gateway terminals. |
| `pause` | supports `sandbox pause` and `resume`. |
| `snapshot` | can capture a running lease. A provider-native capture needs `snapshots create --accept-native`. |
| `expose_ports` | resolves declared ports and publishes at least one. |

A worker counts while its latest heartbeat is fresh: 30 seconds for the gateway, the
broker's heartbeat TTL for the broker. A process that has just started knows only the
workers it has heard from.
