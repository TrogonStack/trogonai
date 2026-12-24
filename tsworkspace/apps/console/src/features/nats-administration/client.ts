import { NatsAdministrationFault } from './domain/faults';
import { parseNatsAdministrationInventory, type NatsAdministrationInventory } from './domain/inventory';

export const natsAdministrationInventoryPath = '/api/nats-administration/inventory';

export interface NatsAdministrationClient {
  loadInventory(signal?: AbortSignal): Promise<NatsAdministrationInventory>;
}

export async function fetchNatsAdministrationInventory(signal?: AbortSignal): Promise<NatsAdministrationInventory> {
  let response: Response;
  try {
    response = await fetch(natsAdministrationInventoryPath, {
      method: 'GET',
      credentials: 'same-origin',
      headers: { Accept: 'application/json' },
      signal,
    });
  } catch (error) {
    if (signal?.aborted) throw error;
    throw new NatsAdministrationFault('UNAVAILABLE');
  }
  if (response.status === 401) throw new NatsAdministrationFault('UNAUTHENTICATED');
  if (response.status === 403) throw new NatsAdministrationFault('FORBIDDEN');
  if (!response.ok) throw new NatsAdministrationFault('UNAVAILABLE');
  try {
    return parseNatsAdministrationInventory(await response.json());
  } catch (error) {
    if (error instanceof NatsAdministrationFault) throw error;
    throw new NatsAdministrationFault('INVALID_RESPONSE');
  }
}

export function createNatsAdministrationClient(): NatsAdministrationClient {
  return { loadInventory: fetchNatsAdministrationInventory };
}
