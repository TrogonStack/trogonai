import { natsAdministration } from '@trogonai/proto';

import {
  NATS_ADMINISTRATION_INVENTORY_CONTRACT_VERSION,
  type NatsAdministrationEnvironmentHealthState,
  type NatsAdministrationInventory,
  type NatsAdministrationRedactedField,
  type NatsAdministrationResource,
  type NatsAdministrationResourceState,
  type NatsAdministrationUnavailableReason,
} from './domain/inventory';
import { parseNatsAdministrationInventory } from './domain/inventory';

const MAX_SAFE_INTEGER = Number.MAX_SAFE_INTEGER;

export function natsAdministrationInventoryFromProtobuf(
  response: natsAdministration.GetEnvironmentInventoryResponse,
  now: Date = new Date(),
): NatsAdministrationInventory {
  const health = required(response.health, 'health');
  const operators = required(response.operators, 'operators');
  const accounts = required(response.accounts, 'accounts');
  const streams = required(response.streams, 'streams');
  const consumers = required(response.consumers, 'consumers');
  const keyValueBuckets = required(response.keyValueBuckets, 'key value buckets');
  const objectStores = required(response.objectStores, 'object stores');
  const leafNodes = required(response.leafNodes, 'leaf nodes');
  const parentOperator = operators.operators[0]?.publicKey;

  const resources: NatsAdministrationResource[] = [
    ...operators.operators.map(
      (operator): NatsAdministrationResource => ({
        kind: 'operator',
        id: operator.publicKey,
        displayName: operator.name || operator.publicKey,
        publicKey: operator.publicKey,
        issuer: operator.issuer,
        expiresAt: unixDate(operator.expiresAtUnixSeconds),
        state: sectionState(operators.section, now, ['jwt']),
      }),
    ),
    ...accounts.accounts.map(
      (account): NatsAdministrationResource => ({
        kind: 'account',
        id: account.accountId,
        displayName: account.name || account.accountId,
        operatorId: required(parentOperator, 'account parent operator'),
        isSystem: account.isSystem,
        expired: account.expired,
        complete: account.complete,
        jetstreamEnabled: account.jetstreamEnabled,
        leafnodeConnections: count(account.leafnodeConnections),
        clientConnections: count(account.clientConnections),
        subscriptions: count(account.subscriptions),
        state: sectionState(accounts.section, now, ['jwt']),
      }),
    ),
    ...streams.streams.map(
      (stream): NatsAdministrationResource => ({
        kind: 'stream',
        id: stream.name,
        displayName: stream.name,
        environmentId: health.environmentId,
        subjects: stream.subjects,
        messages: count(stream.messages),
        bytes: count(stream.bytes),
        consumerCount: stream.consumerCount,
        storage: storage(stream.storage),
        replicas: stream.replicas,
        state: sectionState(streams.section, now, ['token']),
      }),
    ),
    ...consumers.consumers.map(
      (consumer): NatsAdministrationResource => ({
        kind: 'consumer',
        id: `${consumer.streamName}:${consumer.name}`,
        displayName: consumer.name,
        streamId: consumer.streamName,
        ackPending: count(consumer.ackPending),
        redelivered: count(consumer.redelivered),
        waiting: count(consumer.waiting),
        pending: count(consumer.pending),
        deliveredConsumerSequence: count(consumer.deliveredConsumerSequence),
        deliveredStreamSequence: count(consumer.deliveredStreamSequence),
        ackFloorConsumerSequence: count(consumer.ackFloorConsumerSequence),
        ackFloorStreamSequence: count(consumer.ackFloorStreamSequence),
        state: sectionState(consumers.section, now, ['token']),
      }),
    ),
    ...keyValueBuckets.buckets.map(
      (bucket): NatsAdministrationResource => ({
        kind: 'key_value_bucket',
        id: bucket.bucket,
        displayName: bucket.bucket,
        environmentId: health.environmentId,
        description: bucket.description,
        messages: count(bucket.messages),
        bytes: count(bucket.bytes),
        history: count(bucket.history),
        maxBytes: count(bucket.maxBytes),
        storage: storage(bucket.storage),
        replicas: bucket.replicas,
        state: sectionState(keyValueBuckets.section, now, ['token']),
      }),
    ),
    ...objectStores.objectStores.map(
      (store): NatsAdministrationResource => ({
        kind: 'object_store',
        id: store.bucket,
        displayName: store.bucket,
        environmentId: health.environmentId,
        description: store.description,
        messages: count(store.messages),
        bytes: count(store.bytes),
        maxBytes: count(store.maxBytes),
        storage: storage(store.storage),
        replicas: store.replicas,
        state: sectionState(objectStores.section, now, ['token']),
      }),
    ),
    ...leafNodes.leafNodes.map(
      (leaf): NatsAdministrationResource => ({
        kind: 'leaf_node',
        id: `${leaf.account}:${leaf.name || leaf.address || health.serverId}`,
        displayName: leaf.name || leaf.address || health.serverId,
        serverId: health.serverId,
        accountId: leaf.account,
        address: leaf.address,
        port: leaf.port,
        roundTripTime: leaf.roundTripTime,
        isSpoke: leaf.isSpoke,
        isIsolated: leaf.isIsolated,
        websocket: leaf.websocket,
        compression: leaf.compression,
        cluster: health.cluster,
        domain: health.domain,
        subscriptions: count(leaf.subscriptions),
        state: sectionState(leafNodes.section, now, ['credentials_file']),
      }),
    ),
  ];

  return parseNatsAdministrationInventory(
    JSON.parse(
      JSON.stringify({
        contractVersion: NATS_ADMINISTRATION_INVENTORY_CONTRACT_VERSION,
        mode: 'read-only',
        generatedAt: now,
        health: {
          environmentId: health.environmentId,
          state: healthState(health.state),
          serverId: health.serverId,
          serverName: health.serverName || health.serverId,
          version: health.version,
          cluster: health.cluster,
          domain: health.domain,
          jetstreamEnabled: health.jetstreamEnabled,
        },
        resources,
      }),
    ),
  );
}

function required<T>(value: T | undefined, name: string): T {
  if (value === undefined) throw new Error(`NATS inventory is missing ${name}.`);
  return value;
}

function sectionState(
  section: natsAdministration.InventorySection | undefined,
  now: Date,
  fields: readonly NatsAdministrationRedactedField[],
): NatsAdministrationResourceState {
  const state = section?.state ?? natsAdministration.InventorySectionState.UNSPECIFIED;
  switch (state) {
    case natsAdministration.InventorySectionState.OBSERVED:
      return { kind: 'observed', observedAt: now };
    case natsAdministration.InventorySectionState.OBSERVED_REDACTED:
      return { kind: 'redacted', observedAt: now, fields: [...fields] };
    case natsAdministration.InventorySectionState.STALE:
      return { kind: 'stale', observedAt: now, staleSince: now };
    case natsAdministration.InventorySectionState.UNAVAILABLE:
      return { kind: 'unavailable', reason: unavailableReason(section?.reason ?? ''), lastObservedAt: now };
    default:
      return { kind: 'unavailable', reason: 'invalid_response' };
  }
}

function unavailableReason(reason: string): NatsAdministrationUnavailableReason {
  if (/authorization|denied/i.test(reason)) return 'authorization';
  if (/timeout/i.test(reason)) return 'timeout';
  if (/connection|unavailable/i.test(reason)) return 'connection';
  return 'invalid_response';
}

function healthState(state: natsAdministration.EnvironmentHealthState): NatsAdministrationEnvironmentHealthState {
  switch (state) {
    case natsAdministration.EnvironmentHealthState.HEALTHY:
      return 'healthy';
    case natsAdministration.EnvironmentHealthState.DEGRADED:
      return 'degraded';
    default:
      return 'unavailable';
  }
}

function storage(value: string): 'file' | 'memory' {
  if (value === 'file' || value === 'memory') return value;
  throw new Error('NATS inventory returned an unknown storage type.');
}

function count(value: bigint): number {
  if (value < 0n || value > BigInt(MAX_SAFE_INTEGER)) {
    throw new Error('NATS inventory returned an unsafe count.');
  }
  return Number(value);
}

function unixDate(seconds: bigint): Date | undefined {
  if (seconds === 0n) return undefined;
  if (seconds < 0n || seconds > BigInt(MAX_SAFE_INTEGER)) {
    throw new Error('NATS inventory returned an unsafe expiry.');
  }
  return new Date(Number(seconds) * 1000);
}
