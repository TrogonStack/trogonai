import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { userEvent } from '@testing-library/user-event';
import { afterEach, expect, it, vi } from 'vitest';

import { withFeatures } from '@/test/dashboard-capabilities';

import type { WorkerAccess, WorkerPage } from '../../worker-access';
import { ChatGPTConnection } from './chatgpt-connection';

const plan = {
  state: 'active',
  deployment: { organization: 'example', environment: 'dev', displayName: 'Example' },
  connectionId: 'x'.repeat(43),
  models: ['one', 'two'],
};
const off = { agent: 'worker-a', access: 'off', revision: '0' } as const;
const granted = { ...off, access: 'responses', revision: '9007199254740993', model: 'two' } as const;
const external = { agent: 'worker-c', access: 'elsewhere', revision: '0' } as const;

function workers(first: WorkerAccess = off, activity: WorkerPage['activity'] = []) {
  return Response.json({
    workers: [first, { agent: 'worker-b', access: 'models', revision: '4' }, external],
    activity,
  });
}

const button = (name: string) => screen.getByRole('button', { name });
const click = (name: string) => fireEvent.click(button(name));
const change = (name: string, value: string) =>
  fireEvent.change(screen.getByRole('combobox', { name }), { target: { value } });

function deferredResponse() {
  let resolve!: (response: Response) => void;
  const promise = new Promise<Response>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

function open(initial: unknown = plan, enabled = true) {
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(Response.json(initial));
  vi.stubGlobal('fetch', request);
  render(enabled ? withFeatures(<ChatGPTConnection />, 'worker-access', 'request-history') : <ChatGPTConnection />);
  return request;
}

async function manage(first: WorkerAccess = off, activity: WorkerPage['activity'] = [], models = plan.models) {
  const request = open({ ...plan, models }).mockResolvedValueOnce(workers(first, activity));
  await screen.findByRole('button', { name: 'Manage workers' });
  expect(request).toHaveBeenCalledTimes(1);
  click('Manage workers');
  await screen.findByRole('heading', { name: 'worker-a' });
  return request;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

it.each([
  [plan, false, 'Disconnect ChatGPT'],
  [{ ...plan, requiresReconnection: true }, true, 'Disconnect ChatGPT'],
])('only offers management for a current Compose connection', async (status, compose, visible) => {
  const request = open(status, compose);
  await screen.findByRole('button', { name: visible });
  expect(screen.queryByRole('region', { name: 'Worker access' })).toBeNull();
  expect(request).toHaveBeenCalledTimes(1);
});

it('loads on demand, confirms one exact grant and waits for readback before showing a Codex command', async () => {
  const user = userEvent.setup();
  const request = await manage();
  expect(screen.getByText('Assigned elsewhere')).toBeVisible();
  expect(screen.queryByRole('button', { name: /for worker-c/ })).toBeNull();
  expect(screen.queryByText(/provider-demo:codex/)).toBeNull();
  const readback = deferredResponse();
  request.mockResolvedValueOnce(new Response(null, { status: 204 })).mockReturnValueOnce(readback.promise);
  await user.click(button('Grant access for worker-a'));
  expect(await screen.findByRole('dialog')).toHaveTextContent('Personal account');
  expect(screen.getByText('GET /v1/models')).toBeVisible();
  change('Permissions', 'responses');
  expect(screen.queryByText('GET /v1/models')).toBeNull();
  expect(screen.getByText('POST /v1/responses')).toBeVisible();
  expect(button('Save access')).toBeDisabled();
  change('Allowed model', 'two');
  click('Save access');
  expect(await screen.findByText('Saving worker access…')).toBeVisible();
  expect(button('Disconnect ChatGPT')).toBeDisabled();
  expect(button('Work')).toBeDisabled();
  expect(screen.queryByText(/provider-demo:codex/)).toBeNull();
  await act(async () => readback.resolve(workers(granted)));
  expect(await screen.findByText('Saved access for worker-a.')).toBeVisible();
  expect(button('Work')).toBeEnabled();
  expect(request.mock.calls.map(([url]) => url)).toEqual([
    '/auth/chatgpt/status',
    '/auth/chatgpt/workers',
    '/auth/chatgpt/worker-access',
    '/auth/chatgpt/workers',
  ]);
  expect(Object.fromEntries(request.mock.calls[2][1]?.body as URLSearchParams)).toEqual({
    slot: 'personal',
    connectionId: plan.connectionId,
    agent: 'worker-a',
    access: 'responses',
    revision: '0',
    model: 'two',
  });
  const command = 'mise run provider-demo:codex worker-a two';
  expect(screen.getByText(command)).toBeVisible();
  await user.click(button('Copy Codex command for worker-a'));
  expect(await navigator.clipboard.readText()).toBe(command);
  expect(request).toHaveBeenCalledTimes(4);
});

it('changes a model, drops the model when narrowing to discovery, and confirms revocation separately', async () => {
  const request = await manage(granted);
  const updated = { ...granted, access: 'both', model: 'one', revision: '9007199254740995' } as const;
  const discovery = { ...off, access: 'models', revision: '9007199254740997' } as const;
  for (const row of [updated, discovery, off]) {
    request.mockResolvedValueOnce(new Response(null, { status: 204 })).mockResolvedValueOnce(workers(row));
  }
  click('Edit for worker-a');
  expect(button('Save access')).toBeDisabled();
  expect(screen.getByRole('combobox', { name: 'Allowed model' })).toHaveValue('two');
  change('Permissions', 'both');
  change('Allowed model', 'one');
  click('Save access');
  await screen.findByText('mise run provider-demo:codex worker-a one');
  click('Edit for worker-a');
  change('Permissions', 'models');
  expect(screen.queryByRole('combobox', { name: 'Allowed model' })).toBeNull();
  click('Save access');
  await screen.findByText('Saved access for worker-a.');
  expect(screen.queryByText(/provider-demo:codex/)).toBeNull();
  click('Revoke for worker-a');
  click('Cancel');
  expect(request).toHaveBeenCalledTimes(6);
  click('Revoke for worker-a');
  click('Confirm revocation');
  expect(await screen.findByText('Revoked access for worker-a.')).toBeVisible();
  const target = { agent: 'worker-a', slot: 'personal', connectionId: plan.connectionId };
  const writes = request.mock.calls.filter(([url]) => url === '/auth/chatgpt/worker-access');
  expect(writes.map(([, options]) => Object.fromEntries(options?.body as URLSearchParams))).toEqual([
    { ...target, revision: granted.revision, access: 'both', model: 'one' },
    { ...target, revision: updated.revision, access: 'models' },
    { ...target, revision: discovery.revision, access: 'off' },
  ]);
});

it.each([412, 204])(
  'shows a conflicting change on readback instead of reporting success after HTTP %i',
  async (status) => {
    const request = await manage(granted);
    request
      .mockResolvedValueOnce(new Response(null, { status }))
      .mockResolvedValueOnce(workers({ ...off, access: 'elsewhere' }));
    click('Revoke for worker-a');
    click('Confirm revocation');
    expect(await screen.findByRole('alert')).toHaveTextContent('Access changed elsewhere');
    expect(screen.queryByRole('button', { name: /for worker-a/ })).toBeNull();
    expect(screen.queryByText(/Revoked access|provider-demo:codex/)).toBeNull();
    expect(request).toHaveBeenCalledTimes(4);
  },
);

it('hides stale actions after a lost write reply until a fresh read succeeds', async () => {
  const request = await manage(granted);
  request.mockRejectedValueOnce(new Error('untrusted details')).mockResolvedValueOnce(workers());
  click('Revoke for worker-a');
  click('Confirm revocation');
  expect(await screen.findByRole('alert')).toHaveTextContent('Could not confirm the change');
  expect(screen.queryByText(/untrusted details|provider-demo:codex/)).toBeNull();
  expect(screen.queryByRole('button', { name: /for worker-a/ })).toBeNull();
  click('Refresh worker access');
  expect(await screen.findByRole('button', { name: 'Grant access for worker-a' })).toBeEnabled();
  expect(request).toHaveBeenCalledTimes(4);
});

it('abandons a stale Personal read when switching accounts and saves only to Work', async () => {
  const read = deferredResponse();
  const work = { ...plan, connectionId: 'w'.repeat(43) };
  const request = open()
    .mockReturnValueOnce(read.promise)
    .mockResolvedValueOnce(Response.json(work))
    .mockResolvedValueOnce(workers())
    .mockResolvedValueOnce(new Response(null, { status: 409 }));
  await screen.findByRole('button', { name: 'Manage workers' });
  click('Manage workers');
  click('Work');
  await screen.findByRole('button', { name: 'Manage workers' });
  expect(request.mock.calls[1][1]?.signal?.aborted).toBe(true);
  await act(async () => read.resolve(workers(granted)));
  expect(screen.queryByText(/provider-demo:codex/)).toBeNull();
  click('Manage workers');
  await screen.findByText('No access');
  click('Grant access for worker-a');
  expect(screen.getByRole('dialog')).toHaveTextContent('Work account');
  click('Save access');
  expect(await screen.findByRole('alert')).toHaveTextContent('Browser access changed');
  expect(screen.queryByRole('region', { name: 'Worker access' })).toBeNull();
  expect(Object.fromEntries(request.mock.calls[4][1]?.body as URLSearchParams)).toEqual({
    slot: 'work',
    connectionId: work.connectionId,
    agent: 'worker-a',
    access: 'models',
    revision: '0',
  });
  expect(request).toHaveBeenCalledTimes(5);
});

it('keeps revocation available when the model list and audit are unavailable and omits unsafe CLI text', async () => {
  const request = await manage({ ...granted, model: 'unquoted;argument' }, null, []);
  expect(screen.getByText(/activity is temporarily unavailable/)).toBeVisible();
  expect(screen.queryByText(/provider-demo:codex/)).toBeNull();
  expect(button('Revoke for worker-a')).toBeEnabled();
  click('Edit for worker-a');
  expect(screen.getByRole('combobox', { name: 'Allowed model' })).toBeDisabled();
  expect(button('Save access')).toBeDisabled();
  change('Permissions', 'models');
  expect(button('Save access')).toBeEnabled();
  expect(request).toHaveBeenCalledTimes(2);
});

it('distinguishes worker authorization and outcomes, preserves zero counts and copies a trace lookup', async () => {
  const user = userEvent.setup();
  const trace = '0123456789abcdef';
  const occurredAt = '2026-12-17T11:05:19.123Z';
  const request = await manage(off, [
    { agent: 'worker-a', decision: 'allow', operation: 'responses', occurredAt, trace, outcome: 'quota' },
    { agent: 'worker-b', decision: 'deny', operation: 'models', occurredAt },
    {
      agent: 'worker-a',
      decision: 'allow',
      operation: 'responses',
      occurredAt,
      outcome: 'completed',
      inputTokens: 1,
      outputTokens: 0,
    },
  ]);
  const activity = within(screen.getByRole('region', { name: 'Recent authorization decisions' }));
  const [quota, denied, completed] = activity.getAllByRole('listitem');
  expect(quota).toHaveTextContent('Allowed');
  expect(quota).toHaveTextContent('Quota exhausted');
  expect(quota).not.toHaveTextContent('tokens');
  expect(denied).toHaveTextContent('Denied');
  expect(completed).toHaveTextContent('1 input token');
  expect(completed).toHaveTextContent('0 output tokens');
  await user.click(button('Copy trace command for ' + trace));
  expect(await navigator.clipboard.readText()).toBe('mise run provider-demo:traces -- --json ' + trace);
  expect(request).toHaveBeenCalledTimes(2);
});

it('discards an older refresh after collapse and clears visible grants on lost account access', async () => {
  const request = await manage(granted);
  const stale = deferredResponse();
  request
    .mockReturnValueOnce(stale.promise)
    .mockResolvedValueOnce(workers())
    .mockResolvedValueOnce(new Response(null, { status: 403 }));
  click('Refresh worker access');
  click('Hide workers');
  expect(request.mock.calls[2][1]?.signal?.aborted).toBe(true);
  click('Manage workers');
  await screen.findByText('No access');
  await act(async () => stale.resolve(workers(granted)));
  expect(screen.queryByText(/provider-demo:codex/)).toBeNull();
  click('Refresh worker access');
  expect(await screen.findByRole('alert')).toHaveTextContent('Browser access changed');
  expect(screen.queryByRole('region', { name: 'Worker access' })).toBeNull();
  expect(request).toHaveBeenCalledTimes(5);
});

it('offers worker controls without exposing activity when history is disabled', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json(plan))
    .mockResolvedValueOnce(workers(granted, null));
  vi.stubGlobal('fetch', request);
  render(withFeatures(<ChatGPTConnection />, 'worker-access'));
  fireEvent.click(await screen.findByRole('button', { name: 'Manage workers' }));
  expect(await screen.findByRole('button', { name: 'Revoke for worker-a' })).toBeEnabled();
  expect(screen.queryByRole('region', { name: 'Recent authorization decisions' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Show events' })).toBeNull();
  expect(request).toHaveBeenCalledTimes(2);
});
