import { expect, it } from 'vitest';

import type { LedgerEvent } from '../../event-ledger';
import { describeEvent } from './event-description';

function describe(partial: Pick<LedgerEvent, 'source' | 'event'> & Partial<LedgerEvent>) {
  return describeEvent({ position: '1', occurredAt: '2026-12-17T11:00:00Z', ...partial });
}

it.each([
  ['ACCOUNTS', 'ConnectionReserved', 'Connection setup started', 'neutral'],
  ['ACCOUNTS', 'ConnectionActivated', 'Account connected', 'positive'],
  ['ACCOUNTS', 'ConnectorReleasePublished', 'Connector version published', 'neutral'],
  ['PROVIDER_CLAIMS', 'ProviderAccountHeld', 'Account reserved', 'neutral'],
  ['PROVIDER_CLAIMS', 'ProviderAccountBound', 'Account linked', 'positive'],
  ['PROVIDER_CLAIMS', 'ProviderAccountReleased', 'Account released', 'neutral'],
  ['PROVIDER_CLAIMS', 'ProvisionedAccountHeld', 'Account reserved', 'neutral'],
  ['MODEL_EGRESS', 'EgressPermissionInitialized', 'Provider destination approved', 'neutral'],
  ['MODEL_EGRESS', 'EgressPermissionSet', 'Provider destination updated', 'neutral'],
  ['MODEL_EGRESS', 'EgressPermissionCleared', 'Provider destination removed', 'warning'],
  ['MODEL_PERMISSIONS', 'ConnectionPermissionInitialized', 'Connection policy created', 'neutral'],
  ['MODEL_PERMISSIONS', 'ConnectionPermissionSet', 'Connection policy updated', 'neutral'],
  ['MODEL_PERMISSIONS', 'ConnectionPermissionCleared', 'Connection permission removed', 'warning'],
  ['GRANTS', 'ConnectionGrantActivated', 'Access granted', 'positive'],
  ['CONNECTION_AUDIT', 'ConnectionUseAccepted', 'Request approved', 'neutral'],
  ['CONNECTOR_RELAY_JOURNAL', 'SendIntent', 'Preparing to send', 'neutral'],
  ['BROKER_TEST_EXECUTORS', 'ExecutorRegistrationIssued', 'Gateway authorized', 'positive'],
  ['SECRETS_CREDENTIAL_HISTORY', 'CredentialRefreshCommitted', 'Sign-in refreshed', 'positive'],
  ['SECRETS_CREDENTIAL_HISTORY', 'CredentialRefreshRejected', 'Sign-in refresh failed', 'negative'],
  ['SECRETS_BROKER_ACQUISITION', 'ModelAcquisitionAccepted', 'Credential request accepted', 'neutral'],
  ['SECRETS_BROKER_ACQUISITION', 'AcquisitionReplyWithheld', 'Secure reply withheld', 'warning'],
  ['SECRETS_BROKER_CUSTODY', 'CustodyOperationClaimed', 'Credential check started', 'neutral'],
  ['SECRETS_BROKER_CUSTODY', 'CustodyFailed', 'Credential check failed', 'negative'],
] as const)('explains %s / %s', (source, event, title, tone) => {
  expect(describe({ source, event })).toMatchObject({ title, tone });
});

it.each(['AcquisitionAccepted', 'ModelAcquisitionAccepted'])(
  'distinguishes %s recovery from ordinary credential requests',
  (name) => {
    const event = { source: 'SECRETS_BROKER_ACQUISITION', event: name } as const;
    expect(describe(event).title).toBe('Credential request accepted');
    expect(describe({ ...event, outcome: 'replacement' })).toEqual({
      title: 'Checking access again',
      detail: 'The provider rejected access. The gateway requested a fresh model list to check the connection.',
      tone: 'neutral',
    });
  },
);

it.each([
  ['models', 'the model list'],
  ['responses', 'model requests'],
  ['key', 'key verification'],
  [undefined, 'this action'],
] as const)('distinguishes renewal of %s permission from a provider sign-in refresh', (operation, action) => {
  expect(describe({ source: 'GRANTS', event: 'ConnectionGrantRenewed', operation })).toEqual({
    title: 'Access renewed',
    detail: 'The gateway extended access to ' + action + '.',
    tone: 'positive',
  });
});

it.each([
  ['completed', 200, 'Provider replied', 'neutral'],
  ['provider_response_rejected', 200, 'Reply blocked', 'negative'],
  ['credential_response_rejected', 200, 'Credential reply blocked', 'negative'],
  ['response_too_large', 200, 'Reply too large', 'negative'],
  ['completed', 429, 'Provider limit reached', 'warning'],
  ['completed', 401, 'Sign-in rejected', 'negative'],
  ['completed', 403, 'Access denied', 'negative'],
  ['completed', 503, 'Provider error', 'negative'],
  ['unknown', 200, 'Result unknown', 'warning'],
  ['provider_outcome_unknown', undefined, 'Result unknown', 'warning'],
  ['not_sent', undefined, 'Request stopped', 'warning'],
] as const)(
  'explains %s with HTTP %s without assuming a model answer or billable outcome',
  (outcome, httpStatus, title, tone) => {
    for (const [source, event] of [
      ['CONNECTOR_RELAY_JOURNAL', 'InvocationTerminal'],
      ['CONNECTION_AUDIT', 'ConnectionUseCompleted'],
    ] as const) {
      const description = describe({ source, event, outcome, httpStatus });
      expect(description).toMatchObject({ title, tone });
      expect(description.detail).not.toMatch(/success|quota|credit|charged/i);
    }
  },
);

it('does not blame the provider for a limit with no recorded source', () => {
  const result = describe({
    source: 'CONNECTION_AUDIT',
    event: 'ConnectionUseDenied',
    outcome: 'provider_rate_limited',
  });
  expect(result).toMatchObject({ title: 'Request limit reached', tone: 'warning' });
});

it('reports an unknown denial as a denial and never displays server identifiers as copy', () => {
  const entry = {
    source: 'CONNECTION_AUDIT',
    event: 'ConnectionUseDenied',
    outcome: 'constructor',
    correlation: 'aaaaaaaaaaaaaaaa',
    acquisition: 'bbbbbbbbbbbbbbbb',
    relay: 'cccccccccccccccc',
  } as const;
  expect(describe(entry)).toMatchObject({ title: 'Request denied', tone: 'negative' });
  const unknown = describe({ ...entry, event: 'FuturePrivateEvent' });
  expect(unknown).toMatchObject({ title: 'Unrecognized event', tone: 'warning' });
  expect(JSON.stringify(unknown)).not.toMatch(/private|constructor|aaaa|bbbb|cccc/i);
});

it('requires provider confirmation before calling access removal successful', () => {
  const entry = { source: 'SECRETS_CREDENTIAL_HISTORY', event: 'CredentialProviderRevokeSettled' } as const;
  expect(describe({ ...entry, outcome: 'confirmed' }).tone).toBe('positive');
  for (const outcome of ['unknown', 'unsupported', 'unavailable', 'rejected', 'constructor'])
    expect(describe({ ...entry, outcome }).tone).not.toBe('positive');
});
