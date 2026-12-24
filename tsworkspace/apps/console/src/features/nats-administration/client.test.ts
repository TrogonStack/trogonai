import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  createNatsAdministrationClient,
  fetchNatsAdministrationInventory,
  natsAdministrationInventoryPath,
} from './client';
import { NatsAdministrationFault } from './domain/faults';
import { populateNatsAdministrationInventory } from './fake/seed';

const inventory = populateNatsAdministrationInventory(new Date('2026-12-24T12:00:00.000Z'));
const wire = JSON.parse(JSON.stringify(inventory));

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

describe('NATS Administration fetch client', () => {
  it('reads only the same-origin Console endpoint', async () => {
    const fetchMock = vi.fn().mockResolvedValue(new Response(JSON.stringify(wire), { status: 200 }));
    vi.stubGlobal('fetch', fetchMock);

    await expect(fetchNatsAdministrationInventory()).resolves.toEqual(inventory);
    expect(fetchMock).toHaveBeenCalledExactlyOnceWith(natsAdministrationInventoryPath, {
      method: 'GET',
      credentials: 'same-origin',
      headers: { Accept: 'application/json' },
      signal: undefined,
    });
  });

  it.each([
    [401, 'UNAUTHENTICATED'],
    [403, 'FORBIDDEN'],
    [503, 'UNAVAILABLE'],
  ])('maps HTTP %s to a typed fault', async (status, reason) => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(new Response('', { status })));
    await expect(rejection(fetchNatsAdministrationInventory())).resolves.toMatchObject({ reason });
  });

  it('maps a malformed success response and transport failure without exposing details', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(new Response('{"contractVersion":2}', { status: 200 })));
    await expect(rejection(fetchNatsAdministrationInventory())).resolves.toMatchObject({
      reason: 'INVALID_RESPONSE',
    });

    vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new Error('upstream detail')));
    await expect(rejection(fetchNatsAdministrationInventory())).resolves.toMatchObject({ reason: 'UNAVAILABLE' });
  });

  it('exposes only the read operation', () => {
    const client = createNatsAdministrationClient();
    expect(Object.keys(client)).toEqual(['loadInventory']);
  });
});
