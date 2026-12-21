// @vitest-environment-options { "url": "https://console.example/provider-settings" }
import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { withFeatures } from '@/test/dashboard-capabilities';

import ProviderSettings from './provider-settings';
import { pending, stubProviderFetch } from './test-support';

const profiles = [
  { slot: 'default', label: 'Personal' },
  { slot: 'work', label: 'Work' },
];
const account = {
  ...profiles[1],
  accounts: profiles,
  project: 'personal-project',
  state: 'active',
  connectionId: 'account-work',
  revision: '9007199254740993',
  gatewayModel: 'example-model',
};
const trace = {
  id: 'a'.repeat(32),
  operation: 'responses',
  model: account.gatewayModel,
  httpStatus: 200,
  startedAt: 1,
  durationMs: 750,
};
const prompt = 'A prompt with + & ? and 日本語';

function open(status = account) {
  window.history.replaceState(null, '', '/provider-settings?oauth=returned&slot=work');
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(Response.json(status));
  stubProviderFetch(request);
  render(withFeatures(<ProviderSettings />, 'request-history'));
  return request;
}

async function send() {
  fireEvent.change(await screen.findByRole('textbox', { name: 'Test prompt' }), { target: { value: prompt } });
  fireEvent.click(screen.getByRole('button', { name: 'Send test prompt' }));
}

afterEach(() => {
  vi.unstubAllGlobals();
  window.history.replaceState(null, '', '/provider-settings');
});

it('shows a neutral completion when there is no text output', async () => {
  const request = open();
  request.mockResolvedValueOnce(Response.json({ model: account.gatewayModel, text: null, trace }));
  await send();
  expect(await screen.findByRole('region', { name: 'LLM Gateway response' })).toHaveTextContent(
    /completed without text/i,
  );
  expect(screen.queryByRole('alert')).toBeNull();
  expect(request).toHaveBeenCalledTimes(2);
});

it('uses the signed-in gateway with the exact checked revision and only the selected account and prompt', async () => {
  const request = open();
  request.mockResolvedValueOnce(Response.json({ model: account.gatewayModel, text: 'Ready.', trace }));
  await send();
  expect(await screen.findByText('Ready.')).toBeVisible();
  expect(await screen.findByRole('region', { name: 'Request traces' })).toHaveTextContent('HTTP 200');
  expect(screen.queryByRole('textbox', { name: 'Session prompt' })).not.toBeInTheDocument();
  expect(request).toHaveBeenCalledTimes(2);
  const [url, init] = request.mock.calls[1]!;
  expect(url).toBe('/auth/provider/test');
  expect(init).toMatchObject({
    method: 'POST',
    credentials: 'same-origin',
    mode: 'same-origin',
    redirect: 'error',
    cache: 'no-store',
  });
  expect(Object.fromEntries(init!.body as URLSearchParams)).toEqual({
    slot: 'work',
    connectionId: account.connectionId,
    revision: account.revision,
    expectedModel: account.gatewayModel,
    prompt,
  });
  fireEvent.click(screen.getByRole('button', { name: 'Disconnect account' }));
  expect(screen.getByRole('group', { name: 'Confirm disconnection' })).toHaveTextContent(/LLM Gateway/);
});

it.each([
  { gatewayModel: '' },
  { gatewayModel: 'with spaces' },
  { gatewayModel: 'x'.repeat(257) },
  { state: 'reconnect' },
  { state: 'pending' },
])('rejects invalid gateway account information %#', async (changes) => {
  const request = open({ ...account, ...changes });
  expect(await screen.findByRole('alert')).toHaveTextContent(/could not check/i);
  expect(screen.queryByRole('button', { name: 'Send test prompt' })).not.toBeInTheDocument();
  expect(request).toHaveBeenCalledTimes(1);
});

it('shows an explicit quota error alongside its trace without resending', async () => {
  const request = open();
  request.mockResolvedValueOnce(
    Response.json({ error: 'quota', trace: { ...trace, error: 'quota' } }, { status: 502 }),
  );
  await send();
  expect(await screen.findByRole('alert')).toHaveTextContent(/quota/i);
  expect(await screen.findByRole('region', { name: 'Request traces' })).toHaveTextContent(/quota/i);
  expect(screen.queryByText(/ChatGPT/)).not.toBeInTheDocument();
  expect(request).toHaveBeenCalledTimes(2);
});

it.each([
  [401, /sign in to view/i],
  [409, /account changed/i],
  [500, /could not confirm/i],
] as const)('discards the previous account after HTTP %i and does not retry', async (status, message) => {
  const request = open();
  request.mockResolvedValueOnce(Response.json({ unknown: 'private diagnostic' }, { status }));
  await send();
  expect(await screen.findByText(message)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Send test prompt' })).not.toBeInTheDocument();
  expect(screen.queryByText(/private diagnostic/)).not.toBeInTheDocument();
  expect(request).toHaveBeenCalledTimes(2);
});

it('aborts a pending gateway request and discards its late reply on account switch', async () => {
  const request = open();
  const delayed = pending();
  request.mockReturnValueOnce(delayed.response);
  await send();
  request.mockResolvedValueOnce(
    Response.json({ ...account, ...profiles[0], connectionId: 'other', gatewayModel: undefined }),
  );
  fireEvent.change(screen.getByRole('combobox', { name: 'Provider account' }), { target: { value: 'default' } });
  expect(request.mock.calls[1]![1]!.signal?.aborted).toBe(true);
  await act(async () =>
    delayed.resolve(Response.json({ model: account.gatewayModel, text: 'Previous answer', trace })),
  );
  expect(await screen.findByRole('textbox', { name: 'Session prompt' })).toBeVisible();
  expect(screen.queryByText('Previous answer')).not.toBeInTheDocument();
  expect(screen.queryByRole('region', { name: 'Request traces' })).not.toBeInTheDocument();
});

it('rejects oversized prompts in UTF-8 bytes before sending', async () => {
  const request = open();
  const input = await screen.findByRole('textbox', { name: 'Test prompt' });
  expect(screen.getByText(account.gatewayModel)).toBeVisible();
  fireEvent.change(input, { target: { value: 'あ'.repeat(1025) } });
  expect(screen.getByRole('button', { name: 'Send test prompt' })).toBeDisabled();
  expect(request).toHaveBeenCalledTimes(1);
});

it.each([
  { model: 'unexpected', trace },
  { model: account.gatewayModel, trace: { ...trace, model: 'unexpected' } },
  { model: account.gatewayModel, trace: { ...trace, operation: 'models' } },
  { model: account.gatewayModel, trace: { ...trace, error: 'rejected' } },
])('discards inconsistent gateway results without displaying or replaying the prompt %#', async (result) => {
  const request = open();
  request.mockResolvedValueOnce(Response.json({ ...result, text: 'Unexpected answer' }));
  await send();
  expect(await screen.findByRole('alert')).toHaveTextContent(/could not confirm/i);
  expect(screen.queryByText('Unexpected answer')).not.toBeInTheDocument();
  expect(screen.queryByRole('region', { name: 'Request traces' })).not.toBeInTheDocument();
  expect(request).toHaveBeenCalledTimes(2);
});

it('reloads the managed connection after Console login and only requests consent again after disconnect', async () => {
  window.history.replaceState(null, '', '/provider-settings?view=personal');
  const active = { ...account, ...profiles[0], connectionId: 'account-personal' };
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(new Response(null, { status: 401 }));
  stubProviderFetch(request);
  const signedOut = render(withFeatures(<ProviderSettings />, 'request-history'));
  await screen.findByText(/sign in to view your personal accounts/i);
  const login = screen.getByRole('button', { name: 'Sign in' }).closest('form')!;
  expect(login).toHaveAttribute('action', '/auth/login');
  expect(login).toHaveAttribute('method', 'post');
  fireEvent.submit(login);
  signedOut.unmount();

  request.mockResolvedValueOnce(Response.json(active));
  window.history.replaceState(null, '', '/provider-settings');
  const signedIn = render(withFeatures(<ProviderSettings />, 'request-history'));
  expect(await screen.findByRole('button', { name: 'Send test prompt' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Connect with OAuth' })).not.toBeInTheDocument();
  request.mockResolvedValueOnce(new Response(null, { status: 204 }));
  fireEvent.click(screen.getByRole('button', { name: 'Sign out' }));
  expect(await screen.findByText(/signed out\./i)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Send test prompt' })).not.toBeInTheDocument();
  signedIn.unmount();

  request.mockResolvedValueOnce(Response.json(active));
  window.history.replaceState(null, '', '/provider-settings?view=personal');
  render(withFeatures(<ProviderSettings />, 'request-history'));
  fireEvent.click(await screen.findByRole('button', { name: 'Disconnect account' }));
  request.mockResolvedValueOnce(new Response(null, { status: 204 }));
  fireEvent.click(screen.getByRole('button', { name: 'Confirm disconnection' }));
  expect(await screen.findByRole('button', { name: 'Connect with OAuth' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Send test prompt' })).not.toBeInTheDocument();
  expect(request.mock.calls.map(([path]) => path)).toEqual([
    '/auth/provider/status',
    '/auth/provider/status',
    '/auth/logout',
    '/auth/provider/status',
    '/auth/provider/disconnect',
  ]);
  expect(Object.fromEntries(request.mock.calls[4]![1]!.body as URLSearchParams)).toEqual({
    connectionId: active.connectionId,
    revision: active.revision,
  });
});
