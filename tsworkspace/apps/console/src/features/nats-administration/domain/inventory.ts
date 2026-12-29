import { z } from 'zod';

export const NATS_ADMINISTRATION_INVENTORY_CONTRACT_VERSION = 1;

const identifier = z.string().min(1).max(256);
const resourceId = z.string().min(1).max(1_024);
const byteLimit = z.union([z.literal(-1), z.number().int().min(0).max(Number.MAX_SAFE_INTEGER)]);
const instant = z
  .string()
  .datetime()
  .transform((value) => new Date(value));

export type NatsServerScheme = 'nats' | 'tls' | 'ws' | 'wss';
const serverSchemes = ['nats', 'tls', 'ws', 'wss'] as const satisfies readonly NatsServerScheme[];

export interface NatsServerAddress {
  readonly scheme: NatsServerScheme;
  readonly host: string;
  readonly port?: number;
  readonly userInfo: 'absent' | 'redacted';
}

const serverAddress = z.strictObject({
  scheme: z.enum(serverSchemes),
  host: z.string().min(1).max(253),
  port: z.number().int().min(1).max(65_535).optional(),
  userInfo: z.enum(['absent', 'redacted']),
});

export type NatsAdministrationUnavailableReason = 'connection' | 'authorization' | 'timeout' | 'invalid_response';

export type NatsAdministrationRedactedField = 'seed' | 'jwt' | 'token' | 'password' | 'credentials_file';

const redactedFields = z
  .array(z.enum(['seed', 'jwt', 'token', 'password', 'credentials_file']))
  .min(1)
  .max(16)
  .refine((fields) => new Set(fields).size === fields.length, { message: 'redacted fields must be unique' });

// Configured is present in platform configuration but has not been observed yet.
// Observation evidence is optional because the current RPC reports section state
// without observation timestamps. Local fixtures may still carry those values.
export const natsAdministrationResourceStateSchema = z.discriminatedUnion('kind', [
  z.strictObject({ kind: z.literal('configured'), configuredAt: instant }),
  z.strictObject({ kind: z.literal('observed'), observedAt: instant.optional() }),
  z.strictObject({ kind: z.literal('validated'), observedAt: instant.optional(), validatedAt: instant.optional() }),
  z.strictObject({ kind: z.literal('stale'), observedAt: instant.optional(), staleSince: instant.optional() }),
  z.strictObject({
    kind: z.literal('unavailable'),
    reason: z.enum(['connection', 'authorization', 'timeout', 'invalid_response']),
    lastObservedAt: instant.optional(),
  }),
  z.strictObject({ kind: z.literal('redacted'), observedAt: instant.optional(), fields: redactedFields.optional() }),
]);

export type NatsAdministrationResourceState = z.output<typeof natsAdministrationResourceStateSchema>;

const resourceState = natsAdministrationResourceStateSchema;

export type NatsAdministrationEnvironmentHealthState = 'healthy' | 'degraded' | 'unavailable';

const environmentHealth = z.strictObject({
  environmentId: identifier,
  state: z.enum(['healthy', 'degraded', 'unavailable']),
  serverId: identifier,
  serverName: identifier,
  version: z.string().min(1).max(64),
  cluster: z.string().max(256),
  domain: z.string().max(256),
  jetstreamEnabled: z.boolean(),
});

export const natsAdministrationInventorySectionKinds = [
  'operators',
  'accounts',
  'streams',
  'consumers',
  'key_value_buckets',
  'object_stores',
  'leaf_nodes',
] as const;

export type NatsAdministrationInventorySectionKind = (typeof natsAdministrationInventorySectionKinds)[number];
export type NatsAdministrationInventorySectionState =
  | 'observed'
  | 'observed_redacted'
  | 'stale'
  | 'unavailable'
  | 'unspecified';

const inventorySection = z.strictObject({
  kind: z.enum(natsAdministrationInventorySectionKinds),
  state: z.enum(['observed', 'observed_redacted', 'stale', 'unavailable', 'unspecified']),
  reason: z.enum(['connection', 'authorization', 'timeout', 'invalid_response']).optional(),
});

const inventorySections = z
  .array(inventorySection)
  .length(natsAdministrationInventorySectionKinds.length)
  .superRefine((sections, context) => {
    const kinds = sections.map((section) => section.kind);
    if (new Set(kinds).size !== kinds.length) {
      context.addIssue({ code: 'custom', path: ['sections'], message: 'inventory section kinds must be unique' });
      return;
    }
    for (const [index, section] of sections.entries()) {
      if (section.state === 'unavailable' && section.reason === undefined) {
        context.addIssue({
          code: 'custom',
          path: ['sections', index, 'reason'],
          message: 'unavailable inventory sections require a reason',
        });
      }
      if (section.state !== 'unavailable' && section.reason !== undefined) {
        context.addIssue({
          code: 'custom',
          path: ['sections', index, 'reason'],
          message: 'only unavailable inventory sections may report a reason',
        });
      }
    }
  });

export type NatsAdministrationInventorySection = z.output<typeof inventorySection>;

const resource = z.discriminatedUnion('kind', [
  z.strictObject({
    kind: z.literal('server'),
    id: resourceId,
    displayName: identifier,
    address: serverAddress,
    state: resourceState,
  }),
  z.strictObject({
    kind: z.literal('operator'),
    id: resourceId,
    displayName: identifier,
    publicKey: z.string().min(1).max(256),
    issuer: z.string().max(256),
    expiresAt: instant.optional(),
    state: resourceState,
  }),
  z.strictObject({
    kind: z.literal('account'),
    id: resourceId,
    displayName: identifier,
    operatorId: identifier.optional(),
    isSystem: z.boolean(),
    expired: z.boolean(),
    complete: z.boolean(),
    jetstreamEnabled: z.boolean(),
    leafnodeConnections: z.number().int().nonnegative(),
    clientConnections: z.number().int().nonnegative(),
    subscriptions: z.number().int().nonnegative(),
    state: resourceState,
  }),
  z.strictObject({
    kind: z.literal('user'),
    id: resourceId,
    displayName: identifier,
    accountId: identifier,
    state: resourceState,
  }),
  z.strictObject({
    kind: z.literal('credential'),
    id: resourceId,
    displayName: identifier,
    mode: z.enum(['none', 'credentials_file', 'jwt_and_seed', 'nkey', 'token']),
    state: resourceState,
  }),
  z.strictObject({
    kind: z.literal('stream'),
    id: resourceId,
    displayName: identifier,
    environmentId: identifier,
    subjects: z.array(z.string().min(1).max(512)),
    messages: z.number().int().nonnegative(),
    bytes: z.number().int().nonnegative(),
    consumerCount: z.number().int().nonnegative(),
    storage: z.enum(['file', 'memory']),
    replicas: z.number().int().min(1).max(255),
    state: resourceState,
  }),
  z.strictObject({
    kind: z.literal('consumer'),
    id: resourceId,
    displayName: identifier,
    streamId: resourceId,
    ackPending: z.number().int().nonnegative(),
    redelivered: z.number().int().nonnegative(),
    waiting: z.number().int().nonnegative(),
    pending: z.number().int().nonnegative(),
    deliveredConsumerSequence: z.number().int().nonnegative(),
    deliveredStreamSequence: z.number().int().nonnegative(),
    ackFloorConsumerSequence: z.number().int().nonnegative(),
    ackFloorStreamSequence: z.number().int().nonnegative(),
    state: resourceState,
  }),
  z.strictObject({
    kind: z.literal('key_value_bucket'),
    id: resourceId,
    displayName: identifier,
    environmentId: identifier,
    description: z.string().max(1_024),
    messages: z.number().int().nonnegative(),
    bytes: z.number().int().nonnegative(),
    history: z.number().int().nonnegative(),
    maxBytes: byteLimit,
    storage: z.enum(['file', 'memory']),
    replicas: z.number().int().min(1).max(255),
    state: resourceState,
  }),
  z.strictObject({
    kind: z.literal('object_store'),
    id: resourceId,
    displayName: identifier,
    environmentId: identifier,
    description: z.string().max(1_024),
    messages: z.number().int().nonnegative(),
    bytes: z.number().int().nonnegative(),
    maxBytes: byteLimit,
    storage: z.enum(['file', 'memory']),
    replicas: z.number().int().min(1).max(255),
    state: resourceState,
  }),
  z.strictObject({
    kind: z.literal('leaf_node'),
    id: resourceId,
    displayName: identifier,
    serverId: identifier,
    accountId: identifier,
    address: z.string().max(256),
    port: z.number().int().min(0).max(65_535),
    roundTripTime: z.string().max(64),
    isSpoke: z.boolean(),
    isIsolated: z.boolean(),
    websocket: z.boolean(),
    compression: z.string().max(64),
    cluster: z.string().max(256),
    domain: z.string().max(256),
    subscriptions: z.number().int().nonnegative(),
    state: resourceState,
  }),
]);

// This is the only public NATS Administration payload. It deliberately has no
// field for private seeds, JWTs, tokens, passwords or credential-file contents.
export const natsAdministrationInventorySchema = z
  .strictObject({
    contractVersion: z.literal(NATS_ADMINISTRATION_INVENTORY_CONTRACT_VERSION),
    mode: z.literal('read-only'),
    generatedAt: instant,
    health: environmentHealth,
    sections: inventorySections,
    resources: z.array(resource).max(10_000),
  })
  .superRefine((inventory, context) => {
    const ids = inventory.resources.map((entry) => entry.id);
    if (new Set(ids).size !== ids.length) {
      context.addIssue({ code: 'custom', path: ['resources'], message: 'resource ids must be unique' });
      return;
    }
    const operators = new Set(
      inventory.resources.filter((entry) => entry.kind === 'operator').map((entry) => entry.id),
    );
    const accounts = new Set(inventory.resources.filter((entry) => entry.kind === 'account').map((entry) => entry.id));
    const servers = new Set([inventory.health.serverId]);
    const streams = new Set(inventory.resources.filter((entry) => entry.kind === 'stream').map((entry) => entry.id));
    for (const [index, entry] of inventory.resources.entries()) {
      if (entry.kind === 'account' && entry.operatorId !== undefined && !operators.has(entry.operatorId)) {
        context.addIssue({
          code: 'custom',
          path: ['resources', index, 'operatorId'],
          message: 'account parent operator is missing',
        });
      }
      if (entry.kind === 'user' && !accounts.has(entry.accountId)) {
        context.addIssue({
          code: 'custom',
          path: ['resources', index, 'accountId'],
          message: 'user parent account is missing',
        });
      }
      if (
        (entry.kind === 'stream' || entry.kind === 'key_value_bucket' || entry.kind === 'object_store') &&
        entry.environmentId !== inventory.health.environmentId
      ) {
        context.addIssue({
          code: 'custom',
          path: ['resources', index, 'environmentId'],
          message: 'resource parent environment is missing',
        });
      }
      if (entry.kind === 'consumer' && !streams.has(entry.streamId)) {
        context.addIssue({
          code: 'custom',
          path: ['resources', index, 'streamId'],
          message: 'consumer parent stream is missing',
        });
      }
      if (entry.kind === 'leaf_node' && !servers.has(entry.serverId)) {
        context.addIssue({
          code: 'custom',
          path: ['resources', index, 'serverId'],
          message: 'leaf node parent server is missing',
        });
      }
    }
  });

export type NatsAdministrationInventory = z.output<typeof natsAdministrationInventorySchema>;
export type NatsAdministrationResource = z.output<typeof resource>;
export type NatsAdministrationResourceKind = NatsAdministrationResource['kind'];

export function parseNatsAdministrationInventory(value: unknown): NatsAdministrationInventory {
  return natsAdministrationInventorySchema.parse(value);
}

export function redactedNatsServerAddress(value: string): NatsServerAddress {
  const url = new URL(value);
  const scheme = url.protocol.slice(0, -1);
  if (!serverSchemes.includes(scheme as NatsServerScheme)) {
    throw new Error('A NATS server address must use nats, tls, ws or wss.');
  }
  if ((url.pathname !== '' && url.pathname !== '/') || url.search || url.hash) {
    throw new Error('A NATS server address must not carry a path, query or fragment.');
  }
  return {
    scheme: scheme as NatsServerScheme,
    host: url.hostname,
    port: url.port ? Number(url.port) : undefined,
    userInfo: url.username || url.password ? 'redacted' : 'absent',
  };
}

export function natsServerAddressSummary(address: NatsServerAddress): string {
  const userInfo = address.userInfo === 'redacted' ? '<redacted>@' : '';
  const host =
    address.host.startsWith('[') && address.host.endsWith(']')
      ? address.host
      : address.host.includes(':')
        ? `[${address.host}]`
        : address.host;
  const port = address.port === undefined ? '' : `:${address.port}`;
  return `${address.scheme}://${userInfo}${host}${port}`;
}
