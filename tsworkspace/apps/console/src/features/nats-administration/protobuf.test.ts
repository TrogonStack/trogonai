import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { natsAdministration } from '@trogonai/proto';
import { describe, expect, it } from 'vitest';

import { natsAdministrationInventoryFromProtobuf } from './protobuf';

const observed = create(natsAdministration.InventorySectionSchema, {
  state: natsAdministration.InventorySectionState.OBSERVED,
});

type ResponseInit = MessageInitShape<typeof natsAdministration.GetEnvironmentInventoryResponseSchema>;

function response(overrides: Record<string, unknown> = {}) {
  return create(natsAdministration.GetEnvironmentInventoryResponseSchema, {
    health: {
      environmentId: 'production',
      state: natsAdministration.EnvironmentHealthState.HEALTHY,
      serverId: 'server-primary',
      serverName: 'Primary NATS server',
      version: '2.14.10',
      cluster: 'platform',
      domain: 'platform',
      jetstreamEnabled: true,
    },
    operators: { section: observed, operators: [] },
    accounts: { section: observed, accounts: [] },
    streams: { section: observed, streams: [] },
    consumers: { section: observed, consumers: [] },
    keyValueBuckets: { section: observed, buckets: [] },
    objectStores: { section: observed, objectStores: [] },
    leafNodes: { section: observed, leafNodes: [] },
    ...overrides,
  } as ResponseInit);
}

describe('NATS Administration protobuf conversion', () => {
  it('scopes resource ids by kind and links consumers to the scoped stream', () => {
    const inventory = natsAdministrationInventoryFromProtobuf(
      response({
        streams: {
          section: observed,
          streams: [
            {
              name: 'settings',
              subjects: ['settings.>'],
              messages: 1n,
              bytes: 1n,
              consumerCount: 1,
              storage: 'file',
              replicas: 1,
            },
          ],
        },
        consumers: {
          section: observed,
          consumers: [
            {
              streamName: 'settings',
              name: 'reader',
              ackPending: 0n,
              redelivered: 0n,
              waiting: 0n,
              pending: 0n,
              deliveredConsumerSequence: 0n,
              deliveredStreamSequence: 0n,
              ackFloorConsumerSequence: 0n,
              ackFloorStreamSequence: 0n,
            },
          ],
        },
        keyValueBuckets: {
          section: observed,
          buckets: [
            {
              bucket: 'settings',
              description: 'KV settings',
              messages: 1n,
              bytes: 1n,
              history: 1n,
              maxBytes: -1n,
              storage: 'file',
              replicas: 1,
            },
          ],
        },
        objectStores: {
          section: observed,
          objectStores: [
            {
              bucket: 'settings',
              description: 'Object settings',
              messages: 1n,
              bytes: 1n,
              maxBytes: -1n,
              storage: 'file',
              replicas: 1,
            },
          ],
        },
      }),
    );

    expect(inventory.resources.map((resource) => [resource.kind, resource.id])).toEqual([
      ['stream', 'stream:settings'],
      ['consumer', 'consumer:8:settings:6:reader'],
      ['key_value_bucket', 'kv:settings'],
      ['object_store', 'object-store:settings'],
    ]);
    expect(inventory.resources.find((resource) => resource.kind === 'consumer')).toMatchObject({
      streamId: 'stream:settings',
    });
    expect(inventory.resources.find((resource) => resource.kind === 'key_value_bucket')).toMatchObject({
      maxBytes: -1,
    });
    expect(inventory.resources.find((resource) => resource.kind === 'object_store')).toMatchObject({
      maxBytes: -1,
    });
  });

  it('keeps consumer ids unique when stream and consumer names contain colons', () => {
    const inventory = natsAdministrationInventoryFromProtobuf(
      response({
        streams: {
          section: observed,
          streams: [
            { name: 'a:b', subjects: ['a.>'], messages: 0n, bytes: 0n, consumerCount: 1, storage: 'file', replicas: 1 },
            { name: 'a', subjects: ['a.>'], messages: 0n, bytes: 0n, consumerCount: 1, storage: 'file', replicas: 1 },
          ],
        },
        consumers: {
          section: observed,
          consumers: [
            {
              streamName: 'a:b',
              name: 'c',
              ackPending: 0n,
              redelivered: 0n,
              waiting: 0n,
              pending: 0n,
              deliveredConsumerSequence: 0n,
              deliveredStreamSequence: 0n,
              ackFloorConsumerSequence: 0n,
              ackFloorStreamSequence: 0n,
            },
            {
              streamName: 'a',
              name: 'b:c',
              ackPending: 0n,
              redelivered: 0n,
              waiting: 0n,
              pending: 0n,
              deliveredConsumerSequence: 0n,
              deliveredStreamSequence: 0n,
              ackFloorConsumerSequence: 0n,
              ackFloorStreamSequence: 0n,
            },
          ],
        },
      }),
    );
    const ids = inventory.resources.filter((resource) => resource.kind === 'consumer').map((resource) => resource.id);
    expect(new Set(ids).size).toBe(2);
  });

  it('keeps accounts when the operator relationship is unavailable', () => {
    const inventory = natsAdministrationInventoryFromProtobuf(
      response({
        accounts: {
          section: observed,
          accounts: [
            {
              accountId: 'account-platform',
              name: 'Platform account',
              isSystem: false,
              expired: false,
              complete: true,
              jetstreamEnabled: true,
              leafnodeConnections: 0n,
              clientConnections: 0n,
              subscriptions: 0n,
            },
          ],
        },
      }),
    );

    const account = inventory.resources.find((resource) => resource.kind === 'account');
    expect(account).toMatchObject({ kind: 'account', id: 'account-platform' });
    expect(account).not.toHaveProperty('operatorId');
  });

  it('retains unavailable section state independently of resource rows', () => {
    const inventory = natsAdministrationInventoryFromProtobuf(
      response({
        streams: {
          section: create(natsAdministration.InventorySectionSchema, {
            state: natsAdministration.InventorySectionState.UNAVAILABLE,
            reason: 'monitoring timed out',
          }),
          streams: [],
        },
      }),
    );

    expect(inventory.sections.find((section) => section.kind === 'streams')).toEqual({
      kind: 'streams',
      state: 'unavailable',
      reason: 'timeout',
    });
    expect(inventory.resources).toHaveLength(0);
  });

  it('maps backend deadline exhaustion to an unavailable timeout', () => {
    const inventory = natsAdministrationInventoryFromProtobuf(
      response({
        accounts: {
          section: create(natsAdministration.InventorySectionSchema, {
            state: natsAdministration.InventorySectionState.UNAVAILABLE,
            reason: 'account detail collection exceeded its deadline',
          }),
          accounts: [],
        },
      }),
    );

    expect(inventory.sections.find((section) => section.kind === 'accounts')).toEqual({
      kind: 'accounts',
      state: 'unavailable',
      reason: 'timeout',
    });
  });

  it('does not invent observation evidence or redacted fields', () => {
    const inventory = natsAdministrationInventoryFromProtobuf(
      response({
        operators: {
          section: create(natsAdministration.InventorySectionSchema, {
            state: natsAdministration.InventorySectionState.OBSERVED_REDACTED,
          }),
          operators: [{ publicKey: 'operator-main', name: 'Main operator', issuer: 'operator-main' }],
        },
      }),
    );

    expect(inventory.resources[0]?.state).toEqual({ kind: 'redacted' });
  });
});
