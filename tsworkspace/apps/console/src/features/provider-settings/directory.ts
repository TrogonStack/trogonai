import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { createConnectTransport } from '@connectrpc/connect-web';
import { ProviderCredentialService } from '@trogonai/proto';

import { parseSecretRefId, type SecretRefId } from '@/features/secrets/domain/secret-ref';

export const openAI = { providerId: 'openai', baseUrl: 'https://api.openai.com/v1' } as const;

const sessionFetch: typeof fetch = (url, init) =>
  fetch(url, { ...init, credentials: 'same-origin', mode: 'same-origin', redirect: 'error', cache: 'no-store' });

const directory = createClient(
  ProviderCredentialService,
  createConnectTransport({
    baseUrl: window.location.origin,
    useBinaryFormat: true,
    fetch: sessionFetch,
    defaultTimeoutMs: 15_000,
  }),
);

export async function listReferences(parentNodeId: string, signal: AbortSignal): Promise<SecretRefId[]> {
  const { secretRefs } = await directory.listEligibleCredentials({ parentNodeId, ...openAI }, { signal });
  const references = new Set<SecretRefId>();
  for (const value of secretRefs) {
    const id = parseSecretRefId(value);
    if (!id || references.has(id)) throw new ConnectError('Invalid reference list', Code.DataLoss);
    references.add(id);
  }
  return Array.from(references);
}

export async function signOut(): Promise<void> {
  const response = await sessionFetch('/auth/logout', { method: 'POST', signal: AbortSignal.timeout(15_000) });
  if (response.status !== 204) throw new Error('Sign-out could not be confirmed.');
}
