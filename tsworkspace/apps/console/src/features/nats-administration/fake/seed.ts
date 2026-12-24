import {
  NATS_ADMINISTRATION_INVENTORY_CONTRACT_VERSION,
  redactedNatsServerAddress,
  type NatsAdministrationInventory,
} from '../domain/inventory';

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

export function populateNatsAdministrationInventory(now: Date = new Date()): NatsAdministrationInventory {
  return {
    contractVersion: NATS_ADMINISTRATION_INVENTORY_CONTRACT_VERSION,
    mode: 'read-only',
    generatedAt: now,
    resources: [
      {
        kind: 'server',
        id: 'nats-server-primary',
        displayName: 'Primary NATS server',
        address: redactedNatsServerAddress('nats://nats-primary.internal:4222'),
        state: { kind: 'configured', configuredAt: new Date(now.getTime() - 3 * DAY) },
      },
      {
        kind: 'server',
        id: 'nats-server-secondary',
        displayName: 'Secondary NATS server',
        address: redactedNatsServerAddress('nats://operator:credential@nats-secondary.internal:4222'),
        state: {
          kind: 'redacted',
          observedAt: new Date(now.getTime() - 2 * MINUTE),
          fields: ['password'],
        },
      },
      {
        kind: 'operator',
        id: 'nats-operator-main',
        displayName: 'Main operator',
        state: {
          kind: 'validated',
          observedAt: new Date(now.getTime() - 5 * MINUTE),
          validatedAt: new Date(now.getTime() - 4 * MINUTE),
        },
      },
      {
        kind: 'account',
        id: 'nats-account-platform',
        displayName: 'Platform account',
        operatorId: 'nats-operator-main',
        state: {
          kind: 'stale',
          observedAt: new Date(now.getTime() - 2 * HOUR),
          staleSince: new Date(now.getTime() - 30 * MINUTE),
        },
      },
      {
        kind: 'user',
        id: 'nats-user-console',
        displayName: 'Console reader',
        accountId: 'nats-account-platform',
        state: {
          kind: 'unavailable',
          reason: 'connection',
          lastObservedAt: new Date(now.getTime() - 8 * MINUTE),
        },
      },
      {
        kind: 'credential',
        id: 'nats-credential-console',
        displayName: 'Console credential',
        mode: 'credentials_file',
        state: {
          kind: 'redacted',
          observedAt: new Date(now.getTime() - 6 * MINUTE),
          fields: ['seed', 'jwt'],
        },
      },
      {
        kind: 'stream',
        id: 'nats-stream-events',
        displayName: 'Platform events',
        accountId: 'nats-account-platform',
        subjects: ['platform.events.>'],
        messages: 1_284,
        bytes: 2_419_200,
        consumerCount: 3,
        storage: 'file',
        replicas: 3,
        state: { kind: 'observed', observedAt: new Date(now.getTime() - 90_000) },
      },
      {
        kind: 'consumer',
        id: 'nats-consumer-archiver',
        displayName: 'Event archiver',
        streamId: 'nats-stream-events',
        ackPending: 4,
        redelivered: 2,
        waiting: 1,
        pending: 18,
        deliveredConsumerSequence: 1_280,
        deliveredStreamSequence: 1_284,
        ackFloorConsumerSequence: 1_276,
        ackFloorStreamSequence: 1_280,
        state: {
          kind: 'validated',
          observedAt: new Date(now.getTime() - 80_000),
          validatedAt: new Date(now.getTime() - 75_000),
        },
      },
      {
        kind: 'key_value_bucket',
        id: 'nats-kv-platform-settings',
        displayName: 'Platform settings',
        accountId: 'nats-account-platform',
        messages: 72,
        bytes: 132_096,
        history: 10,
        maxBytes: 1_048_576,
        storage: 'file',
        replicas: 3,
        state: {
          kind: 'stale',
          observedAt: new Date(now.getTime() - 75 * MINUTE),
          staleSince: new Date(now.getTime() - 15 * MINUTE),
        },
      },
      {
        kind: 'object_store',
        id: 'nats-object-artifacts',
        displayName: 'Artifact store',
        accountId: 'nats-account-platform',
        messages: 46,
        bytes: 18_874_368,
        maxBytes: 107_374_182_400,
        storage: 'file',
        replicas: 3,
        state: { kind: 'observed', observedAt: new Date(now.getTime() - 4 * MINUTE) },
      },
      {
        kind: 'leaf_node',
        id: 'nats-leaf-edge',
        displayName: 'Edge leaf node',
        serverId: 'nats-server-primary',
        cluster: 'platform-edge',
        domain: 'edge',
        connections: 38,
        subscriptions: 412,
        state: {
          kind: 'unavailable',
          reason: 'timeout',
          lastObservedAt: new Date(now.getTime() - 11 * MINUTE),
        },
      },
    ],
  };
}
