import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { natsAdministration } from '@trogonai/proto';
import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  createNatsAdministrationClient,
  fetchNatsAdministrationInventory,
  natsAdministrationInventoryPath,
} from './client';
import { NatsAdministrationFault } from './domain/faults';

const observed = create(natsAdministration.InventorySectionSchema, {
  state: natsAdministration.InventorySectionState.OBSERVED,
});

const response = create(natsAdministration.GetEnvironmentInventoryResponseSchema, {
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
  operators: {
    section: observed,
    operators: [{ publicKey: 'operator-main', name: 'Main operator', issuer: 'operator-main' }],
  },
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
        leafnodeConnections: 1n,
        clientConnections: 24n,
        subscriptions: 312n,
      },
    ],
  },
  streams: {
    section: observed,
    streams: [
      {
        name: 'events',
        subjects: ['platform.events.>'],
        messages: 1284n,
        bytes: 2419200n,
        consumerCount: 3,
        storage: 'file',
        replicas: 3,
      },
    ],
  },
  consumers: {
    section: observed,
    consumers: [
      {
        streamName: 'events',
        name: 'archiver',
        ackPending: 4n,
        redelivered: 2n,
        waiting: 1n,
        pending: 18n,
        deliveredConsumerSequence: 1280n,
        deliveredStreamSequence: 1284n,
        ackFloorConsumerSequence: 1276n,
        ackFloorStreamSequence: 1280n,
      },
    ],
  },
  keyValueBuckets: {
    section: observed,
    buckets: [
      {
        bucket: 'settings',
        description: 'Non-secret settings',
        messages: 72n,
        bytes: 132096n,
        history: 10n,
        maxBytes: 1048576n,
        storage: 'file',
        replicas: 3,
      },
    ],
  },
  objectStores: {
    section: observed,
    objectStores: [
      {
        bucket: 'artifacts',
        description: 'Artifact metadata',
        messages: 46n,
        bytes: 18874368n,
        maxBytes: 107374182400n,
        storage: 'file',
        replicas: 3,
      },
    ],
  },
  leafNodes: {
    section: observed,
    leafNodes: [
      {
        account: 'account-platform',
        name: 'edge',
        address: 'edge.internal',
        port: 4222,
        roundTripTime: '12ms',
        isSpoke: true,
        isIsolated: false,
        websocket: false,
        compression: 'off',
        subscriptions: 412n,
        inboundMessages: 1000n,
        outboundMessages: 900n,
        inboundBytes: 2048n,
        outboundBytes: 1024n,
      },
    ],
  },
});

afterEach(() => {
  vi.unstubAllGlobals();
});

async function rejection(promise: Promise<unknown>): Promise<NatsAdministrationFault> {
  try {
    await promise;
  } catch (error) {
    if (error instanceof NatsAdministrationFault) return error;
    throw error;
  }
  throw new Error('The inventory read was accepted.');
}

function protoResponse(value: natsAdministration.GetEnvironmentInventoryResponse): Response {
  const body = toBinary(natsAdministration.GetEnvironmentInventoryResponseSchema, value);
  return new Response(Uint8Array.from(body), { status: 200, headers: { 'content-type': 'application/proto' } });
}

function connectError(status: number, code: string): Response {
  return new Response(JSON.stringify({ code, message: 'private upstream detail' }), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

describe('NATS Administration Connect client', () => {
  it('calls only the same-origin Connect RPC with the selected environment', async () => {
    const fetchMock = vi.fn().mockResolvedValue(protoResponse(response));
    vi.stubGlobal('fetch', fetchMock);

    const inventory = await fetchNatsAdministrationInventory('production');

    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(String(url)).toBe(window.location.origin + natsAdministrationInventoryPath);
    expect(init?.method).toBe('POST');
    expect(init?.credentials).toBe('same-origin');
    const request = fromBinary(natsAdministration.GetEnvironmentInventoryRequestSchema, init?.body as Uint8Array);
    expect(request.environmentId).toBe('production');

    expect(inventory.mode).toBe('read-only');
    expect(inventory.health.environmentId).toBe('production');
    expect(inventory.resources.map((resource) => resource.kind)).toEqual([
      'operator',
      'account',
      'stream',
      'consumer',
      'key_value_bucket',
      'object_store',
      'leaf_node',
    ]);
  });

  it.each([
    [401, 'unauthenticated', 'UNAUTHENTICATED'],
    [403, 'permission_denied', 'FORBIDDEN'],
    [503, 'unavailable', 'UNAVAILABLE'],
  ])('maps Connect HTTP %s to a typed fault', async (status, code, reason) => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(connectError(status, code)));
    const fault = await rejection(fetchNatsAdministrationInventory('production'));
    expect(fault.reason).toBe(reason);
  });

  it('maps malformed success and transport failures without exposing details', async () => {
    vi.stubGlobal(
      'fetch',
      vi
        .fn()
        .mockResolvedValue(new Response(Uint8Array.from([1]), { headers: { 'content-type': 'application/proto' } })),
    );
    expect((await rejection(fetchNatsAdministrationInventory('production'))).reason).toBe('INVALID_RESPONSE');

    vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new Error('upstream detail')));
    expect((await rejection(fetchNatsAdministrationInventory('production'))).reason).toBe('UNAVAILABLE');
  });

  it('maps a successful RPC with invalid inventory data to INVALID_RESPONSE', async () => {
    const invalidStorage = create(natsAdministration.GetEnvironmentInventoryResponseSchema, response);
    invalidStorage.streams!.streams[0]!.storage = 'quarantine';
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(protoResponse(invalidStorage)));

    const fault = await rejection(fetchNatsAdministrationInventory('production'));
    expect(fault.reason).toBe('INVALID_RESPONSE');
  });

  it('exposes only the read operation', () => {
    const client = createNatsAdministrationClient();
    expect(Object.keys(client)).toEqual(['loadInventory']);
  });
});
