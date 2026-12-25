import { InMemoryAgentVaultClient, type InMemoryAgentVaultOptions } from './in-memory-client';
import { populateSeed } from './seed';

export function createFakeAgentVaultClient(
  options: InMemoryAgentVaultOptions & { seeded?: boolean } = {},
): InMemoryAgentVaultClient {
  const client = new InMemoryAgentVaultClient(options);
  if (options.seeded ?? true) client.seedWith(populateSeed);
  return client;
}
