import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { withFeatures } from '@/test/dashboard-capabilities';

import type { LedgerEvent } from '../../event-ledger';
import { ChatGPTConnection } from './chatgpt-connection';
import { EventLedger } from './event-ledger';
import { PersonalConnection } from './personal-connection';

const account = { provider: 'chatgpt', slot: 'personal', connectionId: 'x'.repeat(43) } as const;
const personalBody = `slot=personal&connectionId=${account.connectionId}`;
const plan = {
  state: 'active',
  deployment: { organization: 'acme', environment: 'development', displayName: 'Acme AI Dev' },
  connectionId: account.connectionId,
  models: ['model-one'],
};
const first: LedgerEvent = {
  source: 'CONNECTION_AUDIT',
  position: '9007199254740993',
  occurredAt: '2026-12-17T11:05:19.123456789Z',
  event: 'ConnectionUseCompleted',
  operation: 'responses',
  httpStatus: 429,
  outcome: 'provider_response_rejected',
  correlation: 'aaaaaaaaaaaaaaaa',
  relay: 'bbbbbbbbbbbbbbbb',
  acquisition: 'cccccccccccccccc',
};
const previous: LedgerEvent = {
  source: 'ACCOUNTS',
  position: '19',
  occurredAt: '2026-12-17T11:05:18.132Z',
  event: 'ConnectionReserved',
};
const empty = { total: 0, events: [] };
const click = (name: string) => fireEvent.click(screen.getByRole('button', { name }));

afterEach(() => {
  vi.unstubAllGlobals();
});

it('shows precise positions and timestamps across streams and appends every older page in order', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json({ events: [first], total: 2, next: 'older' }))
    .mockResolvedValueOnce(Response.json({ events: [previous], total: 2 }));
  vi.stubGlobal('fetch', request);
  render(<EventLedger {...account} />);
  expect(request).not.toHaveBeenCalled();
  click('Show events');
  expect(screen.getByText('Loading events…')).toBeVisible();
  expect(await screen.findByText(/Showing 1 of 2 events/)).toBeVisible();
  expect(request).toHaveBeenCalledWith(
    '/auth/chatgpt/ledger',
    expect.objectContaining({
      method: 'POST',
      credentials: 'same-origin',
      cache: 'no-store',
      redirect: 'error',
    }),
  );
  expect(request.mock.calls[0][1]?.body?.toString()).toBe(personalBody);
  const row = screen.getByRole('listitem');
  expect(within(row).getByText('Reply blocked')).toBeVisible();
  expect(within(row).getByText('HTTP 429')).toBeVisible();
  expect(row).toHaveTextContent('could not safely forward');
  expect(within(row).getByText('CONNECTION_AUDIT')).not.toBeVisible();
  expect(within(row).getByText(first.correlation!)).not.toBeVisible();
  fireEvent.click(within(row).getByText('Reply blocked'));
  for (const value of [
    first.event,
    first.source,
    first.position,
    first.operation!,
    first.outcome!,
    first.correlation!,
    first.relay!,
    first.acquisition!,
  ]) {
    expect(within(row).getByText(value)).toBeVisible();
  }
  expect(within(row).getByText('2026-12-17 11:05:19.123456789 UTC')).toHaveAttribute('datetime', first.occurredAt);
  click('Load older events');
  expect(await screen.findByText(/Showing 2 of 2 events/)).toBeVisible();
  expect(request.mock.calls[1][1]?.body?.toString()).toBe(personalBody + '&cursor=older');
  const rows = screen.getAllByRole('listitem');
  expect(rows[0]).toHaveTextContent('Reply blocked');
  expect(rows[1]).toHaveTextContent('Connection setup started');
  expect(screen.queryByRole('button', { name: 'Load older events' })).toBeNull();
  click('Hide events');
  expect(screen.queryByRole('list')).toBeNull();
});

it('preserves loaded events on a paging error and replaces them on refresh', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json({ events: [first], total: 2, next: 'older' }))
    .mockResolvedValueOnce(new Response('Raw response details', { status: 503 }))
    .mockResolvedValueOnce(Response.json(empty));
  vi.stubGlobal('fetch', request);
  render(<EventLedger {...account} />);
  click('Show events');
  fireEvent.click(await screen.findByRole('button', { name: 'Load older events' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('Could not load events');
  expect(screen.queryByText('Raw response details')).toBeNull();
  expect(screen.getByRole('listitem')).toHaveTextContent('Reply blocked');
  click('Refresh events');
  expect(await screen.findByText('No events recorded for this account.')).toBeVisible();
  expect(screen.queryByRole('listitem')).toBeNull();
  expect(screen.queryByRole('alert')).toBeNull();
  expect(request.mock.calls[2][1]?.body?.toString()).toBe(personalBody);
});

it.each([403, 409])('clears the ChatGPT view when a ledger refresh loses browser access (HTTP %i)', async (status) => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json(plan))
    .mockResolvedValueOnce(Response.json({ model: 'model-one', text: 'Previous answer' }))
    .mockResolvedValueOnce(Response.json({ events: [first], total: 1 }))
    .mockResolvedValueOnce(new Response(null, { status }))
    .mockResolvedValueOnce(Response.json(plan));
  vi.stubGlobal('fetch', request);
  render(withFeatures(<ChatGPTConnection />, 'request-history'));
  fireEvent.change(await screen.findByRole('textbox', { name: 'Test prompt' }), { target: { value: 'draft' } });
  click('Send test prompt');
  await screen.findByText('Previous answer');
  fireEvent.click(await screen.findByRole('button', { name: 'Show events' }));
  await screen.findByText('Reply blocked');
  click('Refresh events');
  expect(await screen.findByRole('alert')).toHaveTextContent(/browser access changed/i);
  expect(screen.queryByText('Reply blocked')).toBeNull();
  expect(screen.queryByText('Previous answer')).toBeNull();
  expect(screen.queryByDisplayValue('draft')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Disconnect ChatGPT' })).toBeNull();
  expect(request.mock.calls.map(([path]) => path)).toEqual([
    '/auth/chatgpt/status',
    '/auth/chatgpt/test',
    '/auth/chatgpt/ledger',
    '/auth/chatgpt/ledger',
  ]);
  click('Check connection');
  expect(await screen.findByRole('textbox', { name: 'Test prompt' })).not.toHaveValue('draft');
  expect(screen.queryByText('Previous answer')).toBeNull();
  expect(request.mock.calls.at(-1)?.[0]).toBe('/auth/chatgpt/status');
});

it('keeps the ChatGPT view on a temporary ledger failure', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json(plan))
    .mockResolvedValueOnce(Response.json({ events: [first], total: 1 }))
    .mockResolvedValueOnce(new Response(null, { status: 503 }));
  vi.stubGlobal('fetch', request);
  render(withFeatures(<ChatGPTConnection />, 'request-history'));
  fireEvent.change(await screen.findByRole('textbox', { name: 'Test prompt' }), { target: { value: 'draft' } });
  fireEvent.click(await screen.findByRole('button', { name: 'Show events' }));
  await screen.findByText('Reply blocked');
  click('Refresh events');
  expect(await screen.findByRole('alert')).toHaveTextContent('Could not load events');
  expect(screen.getByText('Reply blocked')).toBeVisible();
  expect(screen.getByDisplayValue('draft')).toBeVisible();
  expect(request).toHaveBeenCalledTimes(3);
});

it('refreshes an open ChatGPT ledger after a prompt and a model check, including rejected prompts', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json(plan))
    .mockResolvedValueOnce(Response.json(empty))
    .mockResolvedValueOnce(Response.json({ error: 'quota' }, { status: 429 }))
    .mockResolvedValueOnce(Response.json({ events: [first], total: 1 }))
    .mockResolvedValueOnce(Response.json(plan))
    .mockResolvedValueOnce(Response.json({ events: [{ ...first, operation: 'models' }, previous], total: 2 }));
  vi.stubGlobal('fetch', request);
  render(withFeatures(<ChatGPTConnection />, 'request-history'));
  fireEvent.click(await screen.findByRole('button', { name: 'Show events' }));
  await screen.findByText(/No events recorded/);
  click('Send test prompt');
  expect(await screen.findByText('Prompt ·')).toBeVisible();
  click('Check connection');
  expect(await screen.findByText('Model list ·')).toBeVisible();
  expect(request.mock.calls.map(([path]) => path)).toEqual([
    '/auth/chatgpt/status',
    '/auth/chatgpt/ledger',
    '/auth/chatgpt/test',
    '/auth/chatgpt/ledger',
    '/auth/chatgpt/models',
    '/auth/chatgpt/ledger',
  ]);
});

it('cancels in-flight reads and discards late events when switching ChatGPT accounts', async () => {
  const work = 'w'.repeat(43);
  let complete!: (response: Response) => void;
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json(plan))
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          complete = resolve;
        }),
    )
    .mockResolvedValueOnce(Response.json({ ...plan, connectionId: work }))
    .mockResolvedValueOnce(Response.json(empty));
  vi.stubGlobal('fetch', request);
  render(withFeatures(<ChatGPTConnection />, 'request-history'));
  fireEvent.click(await screen.findByRole('button', { name: 'Show events' }));
  const signal = request.mock.calls[1][1]?.signal;
  fireEvent.click(screen.getByText('Work'));
  expect(signal?.aborted).toBe(true);
  fireEvent.click(await screen.findByRole('button', { name: 'Show events' }));
  expect(await screen.findByText(/No events recorded/)).toBeVisible();
  await act(async () => complete(Response.json({ events: [first], total: 1 })));
  expect(screen.queryByRole('listitem')).toBeNull();
  expect(request.mock.calls[3][1]?.body?.toString()).toBe(`slot=work&connectionId=${work}`);
});

it('refreshes the expanded local OpenRouter ledger only for the same account', async () => {
  const router = {
    state: 'active',
    slot: 'default',
    connectionId: 'r'.repeat(43),
    project: 'local',
    label: 'Personal',
    revision: '1',
  };
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json(router))
    .mockResolvedValueOnce(Response.json(empty))
    .mockResolvedValueOnce(Response.json(router))
    .mockResolvedValueOnce(Response.json({ events: [{ ...first, operation: 'key' }], total: 1 }))
    .mockResolvedValueOnce(Response.json({ ...router, connectionId: 't'.repeat(43) }));
  vi.stubGlobal('fetch', request);
  render(withFeatures(<PersonalConnection local />, 'request-history'));
  fireEvent.click(await screen.findByRole('button', { name: 'Show events' }));
  await screen.findByText(/No events recorded/);
  click('Check again');
  expect(await screen.findByText('Key check ·')).toBeVisible();
  expect(request.mock.calls[3][0]).toBe('/auth/provider/ledger');
  expect(request.mock.calls[3][1]?.body?.toString()).toBe(`slot=default&connectionId=${router.connectionId}`);
  click('Check again');
  await screen.findByRole('button', { name: 'Show events' });
  expect(screen.queryByRole('listitem')).toBeNull();
  expect(request).toHaveBeenCalledTimes(5);
});

it('keeps every event across full pages and the final partial page', async () => {
  const sources: LedgerEvent['source'][] = [
    'ACCOUNTS',
    'GRANTS',
    'CONNECTION_AUDIT',
    'CONNECTOR_RELAY_JOURNAL',
    'BROKER_TEST_EXECUTORS',
    'SECRETS_CREDENTIAL_HISTORY',
    'SECRETS_BROKER_ACQUISITION',
    'SECRETS_BROKER_CUSTODY',
    'MODEL_PERMISSIONS',
    'PROVIDER_CLAIMS',
    'MODEL_EGRESS',
  ];
  const events = Array.from({ length: 51 }, (_, index) => ({
    ...previous,
    source: sources[index % sources.length],
    position: String(51 - index),
  }));
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json({ total: events.length, events: events.slice(0, 25), next: 'second' }))
    .mockResolvedValueOnce(Response.json({ total: events.length, events: events.slice(25, 50), next: 'third' }))
    .mockResolvedValueOnce(Response.json({ total: events.length, events: events.slice(50) }));
  vi.stubGlobal('fetch', request);
  render(<EventLedger {...account} />);
  click('Show events');
  await screen.findByText(/Showing 25 of 51/);
  click('Load all events');
  expect(await screen.findByText(/Showing 51 of 51/)).toBeVisible();
  expect(request).toHaveBeenCalledTimes(3);
  const rows = screen.getAllByRole('listitem');
  expect(rows).toHaveLength(events.length);
  events.forEach(({ source, position }, index) => {
    expect(within(rows[index]).getByText(source)).toBeInTheDocument();
    expect(within(rows[index]).getByText(position)).toBeInTheDocument();
  });
  expect(screen.queryByRole('button', { name: 'Load older events' })).toBeNull();
});

const renewal: LedgerEvent = {
  ...previous,
  source: 'GRANTS',
  event: 'ConnectionGrantRenewed',
  operation: 'models',
};

it('groups only consecutive renewals on the same local day and lets you read every record', async () => {
  const events = [
    { ...renewal, position: '4' },
    { ...renewal, position: '3', operation: 'responses' },
    first,
    { ...renewal, position: '2' },
    { ...renewal, position: '1', occurredAt: '2026-12-16T11:05:18Z' },
  ];
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(Response.json({ events, total: events.length })));
  render(<EventLedger {...account} />);
  click('Show events');
  const group = await screen.findByText('2 automatic access renewals');
  expect(group).toBeVisible();
  expect(screen.getByText('Reply blocked')).toBeVisible();
  expect(screen.getAllByText('Access renewed')).toHaveLength(4);
  expect(screen.getAllByText('Local time · Newest first')).toHaveLength(2);
  expect(screen.getAllByText('Access renewed')[0]).not.toBeVisible();
  fireEvent.click(group);
  const nested = within(screen.getByRole('list', { name: 'Access renewals' }));
  const entries = nested.getAllByText('Access renewed');
  expect(entries).toHaveLength(2);
  for (const [index, title] of entries.entries()) {
    expect(title).toBeVisible();
    fireEvent.click(title);
    expect(nested.getByText(events[index].position)).toBeVisible();
  }
});

it('checks older pages for issues and identifies the operation from a matching relay claim', async () => {
  const terminal = {
    ...first,
    source: 'CONNECTOR_RELAY_JOURNAL',
    event: 'InvocationTerminal',
    operation: undefined,
    outcome: 'completed',
  };
  const claim = {
    ...previous,
    source: 'CONNECTOR_RELAY_JOURNAL',
    event: 'InvocationClaimed',
    relay: first.relay,
    operation: 'responses',
  };
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json({ events: [renewal], total: 4, next: 'older' }))
    .mockResolvedValueOnce(Response.json({ events: [terminal, claim, previous], total: 4 }));
  vi.stubGlobal('fetch', request);
  render(<EventLedger {...account} />);
  click('Show events');
  await screen.findByText('Access renewed');
  click('Issues');
  expect(await screen.findByText('Provider limit reached')).toBeVisible();
  expect(screen.getByText('Prompt ·')).toBeVisible();
  expect(screen.getAllByRole('listitem')).toHaveLength(1);
  expect(request.mock.calls[1][1]?.body?.toString()).toBe(personalBody + '&cursor=older');
  click('Requests');
  expect(screen.getAllByRole('listitem')).toHaveLength(2);
  expect(screen.getByText('Request picked up')).toBeVisible();
  click('All');
  expect(screen.getAllByRole('listitem')).toHaveLength(4);
  expect(request).toHaveBeenCalledTimes(2);
});

it('never reports a clean ledger if the older pages failed to load', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json({ events: [renewal], total: 2, next: 'older' }))
    .mockResolvedValueOnce(new Response(null, { status: 503 }))
    .mockResolvedValueOnce(Response.json({ events: [renewal], total: 2, next: 'retry' }))
    .mockResolvedValueOnce(Response.json({ events: [previous], total: 2 }));
  vi.stubGlobal('fetch', request);
  render(<EventLedger {...account} />);
  click('Show events');
  await screen.findByText('Access renewed');
  click('Issues');
  expect(await screen.findByRole('alert')).toBeVisible();
  expect(screen.queryByText(/No warnings/)).toBeNull();
  click('Refresh events');
  expect(await screen.findByText('No warnings or errors in the ledger.')).toBeVisible();
  expect(request).toHaveBeenCalledTimes(4);
});
