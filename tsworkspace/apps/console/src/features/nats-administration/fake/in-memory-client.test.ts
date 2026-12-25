import { describe, expect, it } from 'vitest';

import { NatsAdministrationFault } from '../domain/faults';
import { InMemoryNatsAdministrationClient } from './in-memory-client';
import { populateNatsAdministrationInventory } from './seed';

const now = new Date('2026-12-24T12:00:00.000Z');
async function rejection(promise: Promise<unknown>): Promise<NatsAdministrationFault> {
  try {
    await promise;
  } catch (error) {
    if (error instanceof NatsAdministrationFault) return error;
    throw error;
  }
  throw new Error('The inventory read was accepted.');
}

describe('in-memory NATS Administration client', () => {
  it('returns a detached read-only inventory for an allowed principal', async () => {
    const client = new InMemoryNatsAdministrationClient({ clock: () => now });
    const first = await client.loadInventory('production');
    expect(first).toEqual(populateNatsAdministrationInventory(now));

    first.resources[0]!.displayName = 'changed by a consumer';
    expect(await client.loadInventory('production')).toEqual(populateNatsAdministrationInventory(now));
  });

  it.each([{ kind: 'denied', reason: 'unauthenticated' } as const, { kind: 'denied', reason: 'forbidden' } as const])(
    'rejects %s before returning inventory',
    async (authorization) => {
      const client = new InMemoryNatsAdministrationClient({ clock: () => now, authorization });
      const fault = await rejection(client.loadInventory('production'));
      expect(fault.reason).toBe(authorization.reason === 'forbidden' ? 'FORBIDDEN' : 'UNAUTHENTICATED');
    },
  );

  it('rejects an environment that the fake backend is not configured to serve', async () => {
    const client = new InMemoryNatsAdministrationClient({ clock: () => now });
    const fault = await rejection(client.loadInventory('staging'));
    expect(fault.reason).toBe('FORBIDDEN');
  });

  it('exposes only the read operation', () => {
    const client = new InMemoryNatsAdministrationClient();
    const methods = Object.getOwnPropertyNames(Object.getPrototypeOf(client)).filter((name) => name !== 'constructor');
    expect(methods).toEqual(['loadInventory']);
  });
});
