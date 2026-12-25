import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { createConnectTransport } from '@connectrpc/connect-web';
import { natsAdministration } from '@trogonai/proto';

import { sessionFetch } from '@/lib/console-session';

import { NatsAdministrationFault } from './domain/faults';
import type { NatsAdministrationInventory } from './domain/inventory';
import { natsAdministrationInventoryFromProtobuf } from './protobuf';

export const natsAdministrationInventoryPath =
  '/trogonai.nats.administration.v1alpha1.NatsAdministrationService/GetEnvironmentInventory';

export interface NatsAdministrationClient {
  loadInventory(environmentId: string, signal?: AbortSignal): Promise<NatsAdministrationInventory>;
}

const transport = createConnectTransport({
  baseUrl: window.location.origin,
  useBinaryFormat: true,
  fetch: sessionFetch,
  defaultTimeoutMs: 15_000,
});
const inventoryClient = createClient(natsAdministration.NatsAdministrationService, transport);

export async function fetchNatsAdministrationInventory(
  environmentId: string,
  signal?: AbortSignal,
): Promise<NatsAdministrationInventory> {
  let response: Awaited<ReturnType<typeof inventoryClient.getEnvironmentInventory>>;
  try {
    response = await inventoryClient.getEnvironmentInventory({ environmentId }, { signal, timeoutMs: 15_000 });
  } catch (error) {
    if (signal?.aborted) throw error;
    if (error instanceof NatsAdministrationFault) throw error;
    throw new NatsAdministrationFault(connectFault(error));
  }
  try {
    return natsAdministrationInventoryFromProtobuf(response);
  } catch {
    throw new NatsAdministrationFault('INVALID_RESPONSE');
  }
}

export function createNatsAdministrationClient(): NatsAdministrationClient {
  return { loadInventory: fetchNatsAdministrationInventory };
}

function connectFault(error: unknown): 'UNAUTHENTICATED' | 'FORBIDDEN' | 'UNAVAILABLE' | 'INVALID_RESPONSE' {
  if (!(error instanceof ConnectError)) return 'UNAVAILABLE';
  switch (error.code) {
    case Code.Unauthenticated:
      return 'UNAUTHENTICATED';
    case Code.PermissionDenied:
      return 'FORBIDDEN';
    case Code.Canceled:
    case Code.DeadlineExceeded:
    case Code.Unavailable:
    case Code.Unknown:
      return 'UNAVAILABLE';
    case Code.InvalidArgument:
    case Code.DataLoss:
    case Code.Internal:
      return 'INVALID_RESPONSE';
    default:
      return 'UNAVAILABLE';
  }
}
