// @vitest-environment-options { "url": "https://localhost:8443/provider-settings" }
import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import ProviderSettings from './provider-settings';

const marker = document.createElement('meta');
const deployment = { organization: 'acme', environment: 'development', displayName: 'Acme AI Dev' };
const available = { state: 'available', deployment, intent: 'reconnect' };
const authorization = {
  id: 'b'.repeat(32),
  operation: 'authorization',
  startedAt: Date.now(),
  durationMs: 731,
  error: 'workspace',
};
const pending = { state: 'pending', deployment };
const active = {
  state: 'active',
  deployment,
  connectionId: 'test-connection',
  email: 'test@example.test',
  models: ['model-one', 'model-two'],
};
const button = (name: string) => screen.getByRole('button', { name });

beforeEach(() => {
  marker.name = 'trogonai-local-oauth';
  marker.content = 'openrouter';
  document.head.append(marker);
});

afterEach(() => {
  marker.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  window.history.replaceState(null, '', '/provider-settings');
});

function open(initial: unknown) {
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(Response.json(initial));
  vi.stubGlobal('fetch', request);
  render(<ProviderSettings />);
  return request;
}

const locked = { state: 'locked', deployment, requestId: '0123456789abcdef01234567' };

function expectLocked() {
  expect(screen.getByRole('heading', { name: 'Approve this browser to manage ChatGPT' })).toBeVisible();
  expect(screen.getByText(/authorized services can still use your saved connection/i)).toBeVisible();
  expect(screen.queryByText(/(?:account|connection) is locked/i)).toBeNull();
  expect(
    screen.queryByRole('button', {
      name: /Reconnect ChatGPT|Create ChatGPT registration|Cancel ChatGPT sign-in|Disconnect ChatGPT|Send test prompt/,
    }),
  ).toBeNull();
  expect(screen.queryByRole('combobox', { name: 'Model' })).toBeNull();
  expect(screen.queryByRole('textbox', { name: 'Test prompt' })).toBeNull();
  expect(screen.queryByRole('region', { name: 'Event ledger' })).toBeNull();
  expect(screen.queryByRole('region', { name: 'ChatGPT response' })).toBeNull();
  expect(screen.queryByRole('region', { name: 'Request traces' })).toBeNull();
  expect(screen.queryByText(active.email)).toBeNull();
  expect(button('Check connection')).toBeEnabled();
}

const legacy = { ...active, requiresReconnection: true, models: [], traces: [] };

function expectLegacy() {
  expect(screen.getByRole('alert')).toHaveTextContent(
    /disconnect ChatGPT, then reconnect using the saved registration/i,
  );
  expect(screen.getByText(deployment.displayName)).toBeVisible();
  expect(screen.queryByText(/^Connected/)).toBeNull();
  expect(screen.queryByText(active.email)).toBeNull();
  expect(
    screen.queryByRole('button', {
      name: /Check connection|Send test prompt|Reconnect ChatGPT|Create ChatGPT registration/,
    }),
  ).toBeNull();
  expect(screen.queryByRole('combobox', { name: 'Model' })).toBeNull();
  expect(screen.queryByRole('textbox', { name: 'Test prompt' })).toBeNull();
  expect(screen.queryByRole('region', { name: 'ChatGPT response' })).toBeNull();
  expect(screen.queryByRole('region', { name: 'Request traces' })).toBeNull();
  expect(button('Show events')).toBeEnabled();
  expect(button('Disconnect ChatGPT')).toBeEnabled();
}

it('offers history and explicit disconnect for old connections missing service permissions', async () => {
  const request = open(legacy);
  await screen.findByRole('alert');
  expectLegacy();
  expect(request).toHaveBeenCalledTimes(1);
  request
    .mockResolvedValueOnce(Response.json({ total: 0, events: [] }))
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json(available));
  fireEvent.click(button('Show events'));
  expect(await screen.findByText(/No events recorded/)).toBeVisible();
  fireEvent.click(button('Disconnect ChatGPT'));
  expect(await screen.findByRole('button', { name: 'Reconnect ChatGPT' })).toBeVisible();
  expect(request.mock.calls.map(([url, options]) => [url, options?.body?.toString()])).toEqual([
    ['/auth/chatgpt/status', 'slot=personal'],
    ['/auth/chatgpt/ledger', 'slot=personal&connectionId=test-connection'],
    ['/auth/chatgpt/disconnect', 'slot=personal&connectionId=test-connection'],
    ['/auth/chatgpt/status', 'slot=personal'],
  ]);
});

it('removes a previous prompt and response when refreshed status requires reconnection', async () => {
  const request = open(active);
  fireEvent.change(await screen.findByRole('textbox', { name: 'Test prompt' }), { target: { value: 'draft' } });
  request
    .mockResolvedValueOnce(Response.json({ model: 'model-one', text: 'Previous answer' }))
    .mockResolvedValueOnce(Response.json({ ...active, requiresReconnection: true, traces: [authorization] }));
  fireEvent.click(button('Send test prompt'));
  expect(await screen.findByText('Previous answer')).toBeVisible();
  fireEvent.click(button('Check connection'));
  await screen.findByRole('alert');
  expectLegacy();
  expect(screen.queryByDisplayValue('draft')).toBeNull();
  expect(screen.queryByText('Previous answer')).toBeNull();
  expect(screen.queryByText(/Connection verified/)).toBeNull();
});

it.each([false, 'true'])('rejects an invalid reconnection flag in the Console', async (requiresReconnection) => {
  open({ ...active, requiresReconnection });
  expect(await screen.findByRole('alert')).toHaveTextContent(/could not check/i);
  expect(screen.queryByRole('button', { name: 'Send test prompt' })).toBeNull();
});

it('shows only the Work browser approval command and waits for manual checks', async () => {
  window.history.replaceState(null, '', '/provider-settings?chatgpt=returned&slot=work');
  const request = open(locked);
  const command = await screen.findByText('mise run provider-demo:unlock work ' + locked.requestId);
  expect(command).toHaveClass('select-all');
  expectLocked();
  vi.useFakeTimers();
  await act(() => vi.advanceTimersByTimeAsync(301_000));
  vi.useRealTimers();
  expect(request).toHaveBeenCalledTimes(1);
  const nextId = 'f'.repeat(24);
  request
    .mockResolvedValueOnce(Response.json({ ...locked, requestId: nextId }))
    .mockResolvedValueOnce(Response.json(active));
  fireEvent.click(button('Check connection'));
  expect(await screen.findByText('mise run provider-demo:unlock work ' + nextId)).toBeVisible();
  expect(command).not.toBeInTheDocument();
  expectLocked();
  fireEvent.click(button('Check connection'));
  expect(await screen.findByText(active.email)).toBeVisible();
  expect(button('Send test prompt')).toBeEnabled();
  expect(screen.queryByText(/provider-demo:unlock/)).toBeNull();
  expect(request.mock.calls.map(([url, options]) => [url, options?.body?.toString()])).toEqual(
    Array(3).fill(['/auth/chatgpt/status', 'slot=work']),
  );
});

it.each([403, 409])('clears the draft and answer across browser approval after HTTP %i', async (status) => {
  const request = open(active);
  fireEvent.change(await screen.findByRole('textbox', { name: 'Test prompt' }), { target: { value: 'draft' } });
  request
    .mockResolvedValueOnce(Response.json({ model: 'model-one', text: 'Previous answer' }))
    .mockResolvedValueOnce(Response.json({ error: 'reconnect' }, { status }))
    .mockResolvedValueOnce(Response.json(locked))
    .mockResolvedValueOnce(Response.json(active));
  fireEvent.click(button('Send test prompt'));
  expect(await screen.findByText('Previous answer')).toBeVisible();
  fireEvent.click(button('Check connection'));
  expect(await screen.findByText('mise run provider-demo:unlock personal ' + locked.requestId)).toBeVisible();
  expectLocked();
  expect(screen.queryByDisplayValue('draft')).toBeNull();
  fireEvent.click(button('Check connection'));
  expect(await screen.findByRole('textbox', { name: 'Test prompt' })).not.toHaveValue('draft');
  expect(screen.queryByText('Previous answer')).toBeNull();
  expect(request.mock.calls.map(([url]) => url)).toEqual([
    '/auth/chatgpt/status',
    '/auth/chatgpt/test',
    '/auth/chatgpt/models',
    '/auth/chatgpt/status',
    '/auth/chatgpt/status',
  ]);
});

it('removes a prompt after local session expiry and waits for a manual status check', async () => {
  const request = open(active);
  fireEvent.change(await screen.findByRole('textbox', { name: 'Test prompt' }), { target: { value: 'draft' } });
  request
    .mockResolvedValueOnce(Response.json({ error: 'reconnect' }, { status: 409 }))
    .mockResolvedValueOnce(Response.json(locked));
  fireEvent.click(button('Send test prompt'));
  expect(await screen.findByRole('alert')).toHaveTextContent(/browser access changed/i);
  expect(screen.queryByDisplayValue('draft')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Reconnect ChatGPT' })).toBeNull();
  expect(request).toHaveBeenCalledTimes(2);
  fireEvent.click(button('Check connection'));
  await screen.findByText('mise run provider-demo:unlock personal ' + locked.requestId);
  expectLocked();
  expect(request.mock.calls.map(([url]) => url)).toEqual([
    '/auth/chatgpt/status',
    '/auth/chatgpt/test',
    '/auth/chatgpt/status',
  ]);
});

it.each([
  { ...locked, requestId: 'a'.repeat(20) + ';foo' },
  { ...locked, connectionId: active.connectionId },
])('never renders a command for an invalid locked status', async (status) => {
  open(status);
  expect(await screen.findByRole('alert')).toHaveTextContent(/could not check/i);
  expect(screen.queryByText(/provider-demo:unlock/)).toBeNull();
  expect(screen.queryByRole('button', { name: 'Reconnect ChatGPT' })).toBeNull();
});

it('shows the deployment before login and includes its identity only on the connect form', async () => {
  const production = { organization: 'example', environment: 'production', displayName: 'Example AI' };
  const request = open({ ...available, deployment: production, intent: 'register' });
  await screen.findByText(production.displayName);
  expect(screen.getByText(production.organization)).toBeVisible();
  expect(screen.getByText(production.environment)).toBeVisible();
  expect(screen.getByText(/create a new ChatGPT registration for Personal/i)).toBeVisible();
  const form = button('Create ChatGPT registration').closest('form')!;
  expect(Object.fromEntries(new FormData(form))).toEqual({
    slot: 'personal',
    deployment: 'example.production',
    intent: 'register',
  });
  expect(request.mock.calls[0][1]?.body?.toString()).toBe('slot=personal');
});

it.each([undefined, { ...deployment, environment: '' }])(
  'withholds sign-in if the deployment is missing or invalid',
  async (value) => {
    open({ ...available, deployment: value });
    expect(await screen.findByRole('alert')).toHaveTextContent(/could not check/i);
    expect(screen.queryByRole('button', { name: 'Reconnect ChatGPT' })).toBeNull();
  },
);

it('opens ChatGPT in a separate tab for the returned work slot and polls only through completion', async () => {
  window.history.replaceState(null, '', '/provider-settings?chatgpt=returned&slot=work');
  const request = open(available);
  const form = (await screen.findByRole('button', { name: 'Reconnect ChatGPT' })).closest('form')!;
  expect(form).toHaveAttribute('action', '/auth/chatgpt/connect');
  expect(form).toHaveAttribute('method', 'post');
  expect(form).toHaveAttribute('target', '_blank');
  expect(form).toHaveAttribute('rel', 'noopener');
  expect(new FormData(form).get('slot')).toBe('work');
  expect(new FormData(form).get('intent')).toBe('reconnect');
  expect(screen.getByText(/original ChatGPT workspace/i)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Create ChatGPT registration' })).toBeNull();
  expect(new FormData(form).get('deployment')).toBe('acme.development');
  request.mockResolvedValueOnce(Response.json(pending)).mockResolvedValueOnce(Response.json(active));
  vi.useFakeTimers();
  fireEvent.submit(form);
  expect(button('Cancel ChatGPT sign-in')).toBeVisible();
  expect(screen.getByText(deployment.displayName)).toBeVisible();
  expect(new FormData(form).get('deployment')).toBe('acme.development');
  expect(new FormData(form).get('intent')).toBe('reconnect');
  await act(() => vi.advanceTimersByTimeAsync(12_000));
  vi.useRealTimers();
  expect(screen.getByText(active.email)).toBeVisible();
  expect(screen.getByText(deployment.displayName)).toBeVisible();
  expect(screen.getByText(deployment.organization)).toBeVisible();
  expect(screen.getByText(deployment.environment)).toBeVisible();
  expect(button('Send test prompt')).toBeVisible();
  expect(request).toHaveBeenCalledTimes(3);
  for (const [path, options] of request.mock.calls) {
    expect(path).toBe('/auth/chatgpt/status');
    expect(options).toMatchObject({
      method: 'POST',
      credentials: 'same-origin',
      mode: 'same-origin',
      redirect: 'error',
      cache: 'no-store',
    });
    expect(options?.body?.toString()).toBe('slot=work');
  }
});

it('submits one prompt to the selected model and shows the returned model and plain text', async () => {
  const request = open(active);
  const model = await screen.findByRole('combobox', { name: 'Model' });
  const prompt = screen.getByRole('textbox', { name: 'Test prompt' });
  expect(prompt).toHaveAttribute('maxlength', '2000');
  expect(screen.getByText(/counts toward your usage limits/)).toBeVisible();
  fireEvent.change(model, { target: { value: 'model-two' } });
  fireEvent.change(prompt, { target: { value: '  ' } });
  expect(button('Send test prompt')).toBeDisabled();
  fireEvent.change(prompt, { target: { value: 'say hello' } });
  let complete!: (result: Response) => void;
  request.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        complete = resolve;
      }),
  );
  fireEvent.click(button('Send test prompt'));
  expect(button('Waiting for ChatGPT…')).toBeDisabled();
  expect(model).toBeDisabled();
  expect(request).toHaveBeenCalledTimes(2);
  expect(request.mock.calls[1][0]).toBe('/auth/chatgpt/test');
  expect(request.mock.calls[1][1]?.body?.toString()).toBe(
    'slot=personal&connectionId=test-connection&model=model-two&prompt=say+hello',
  );
  complete(Response.json({ model: 'model-two-revision', text: '<em>Hello!</em>' }));
  expect(await screen.findByRole('region', { name: 'ChatGPT response' })).toHaveTextContent('model-two-revision');
  expect(screen.getByText('<em>Hello!</em>')).toBeVisible();
  expect(request).toHaveBeenCalledTimes(2);
});

it('cancels sign-in and rechecks without leaving a polling timer', async () => {
  const request = open(pending);
  await screen.findByRole('button', { name: 'Cancel ChatGPT sign-in' });
  request.mockResolvedValueOnce(new Response(null, { status: 204 })).mockResolvedValueOnce(Response.json(available));
  vi.useFakeTimers();
  fireEvent.click(button('Cancel ChatGPT sign-in'));
  await act(() => vi.advanceTimersByTimeAsync(10_000));
  vi.useRealTimers();
  expect(button('Reconnect ChatGPT')).toBeVisible();
  expect(request.mock.calls.map(([url, init]) => [url, init?.body?.toString()])).toEqual([
    ['/auth/chatgpt/status', 'slot=personal'],
    ['/auth/chatgpt/cancel', 'slot=personal'],
    ['/auth/chatgpt/status', 'slot=personal'],
  ]);
});

it('disconnects the exact active account and discards the old prompt', async () => {
  const request = open(active);
  fireEvent.change(await screen.findByRole('textbox', { name: 'Test prompt' }), { target: { value: 'draft' } });
  request.mockResolvedValueOnce(new Response(null, { status: 204 })).mockResolvedValueOnce(Response.json(available));
  fireEvent.click(button('Disconnect ChatGPT'));
  expect(await screen.findByRole('button', { name: 'Reconnect ChatGPT' })).toBeVisible();
  expect(request.mock.calls[1][0]).toBe('/auth/chatgpt/disconnect');
  expect(request.mock.calls[1][1]?.body?.toString()).toBe('slot=personal&connectionId=test-connection');
  expect(screen.queryByDisplayValue('draft')).toBeNull();
});

it.each([
  ['timeout', /still finishing/],
  ['failed', /Could not confirm the change/],
])('explains a disconnect that ended with %s', async (error, message) => {
  const timeout = vi.spyOn(AbortSignal, 'timeout');
  const request = open(active);
  request.mockResolvedValueOnce(Response.json({ error }, { status: 503 }));
  fireEvent.click(await screen.findByRole('button', { name: 'Disconnect ChatGPT' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(message);
  // The browser must outlast the 45 seconds that the Console allows.
  expect(timeout).toHaveBeenLastCalledWith(50_000);
  timeout.mockRestore();
});

it('ignores late status responses when switching accounts', async () => {
  let finish!: (response: Response) => void;
  const request = vi
    .fn<typeof fetch>()
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    )
    .mockResolvedValueOnce(Response.json(available));
  vi.stubGlobal('fetch', request);
  render(<ProviderSettings />);
  fireEvent.click(screen.getByText('Work'));
  expect(await screen.findByRole('button', { name: 'Reconnect ChatGPT' })).toBeVisible();
  expect(request.mock.calls[0][1]?.signal?.aborted).toBe(true);
  await act(async () => finish(Response.json(active)));
  expect(screen.queryByText(active.email)).toBeNull();
  expect(request.mock.calls[1][1]?.body?.toString()).toBe('slot=work');
});

it.each([
  'denied',
  'expired',
  'failed',
  'scope',
  'unavailable',
  'registration',
  'mismatch',
  'busy',
  'cancelled',
  'changed',
])('stops polling after %s and permits another sign-in', async (error) => {
  vi.useFakeTimers();
  const request = open(pending);
  request.mockResolvedValueOnce(Response.json({ ...available, error }));
  await act(() => vi.advanceTimersByTimeAsync(20_000));
  vi.useRealTimers();
  expect(screen.getByRole('alert')).toBeVisible();
  expect(button('Reconnect ChatGPT')).toBeVisible();
  expect(request).toHaveBeenCalledTimes(2);
});

it.each(['reconnect', 'unavailable', 'rejected', 'incomplete', 'busy', 'invalid'])(
  'never automatically resends a prompt on %s',
  async (error) => {
    const request = open(active);
    request.mockResolvedValueOnce(Response.json({ error }, { status: 409 }));
    fireEvent.click(await screen.findByRole('button', { name: 'Send test prompt' }));
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(request).toHaveBeenCalledTimes(2);
  },
);

it.each([
  ['auth-recovered', /access was restored.*send.*again/i, 'Access restored'],
  ['auth-unavailable', /could not verify.*try again later/i, 'Access check unavailable'],
  ['auth-rejected', /declined.*check the connection/i, 'Access declined'],
  ['reconnect', /sign in again/i, 'Sign-in required'],
] as const)('explains a prompt 401 (%s) without automatically resending it', async (error, message, outcome) => {
  const request = open(active);
  const trace = {
    id: 'c'.repeat(32),
    operation: 'responses',
    via: 'llm-gateway',
    model: 'model-one',
    startedAt: Date.now(),
    durationMs: 200,
    httpStatus: 401,
    error,
  };
  request.mockResolvedValueOnce(Response.json({ error, trace }, { status: 401 }));
  fireEvent.change(await screen.findByRole('textbox', { name: 'Test prompt' }), { target: { value: 'My draft' } });
  fireEvent.click(button('Send test prompt'));
  expect(await screen.findByRole('alert')).toHaveTextContent(message);
  const traces = screen.getByRole('region', { name: 'Request traces' });
  expect(traces).toHaveTextContent(outcome);
  expect(traces).toHaveTextContent('HTTP 401');
  if (error === 'reconnect') {
    expect(button('Reconnect ChatGPT')).toBeEnabled();
    expect(screen.queryByDisplayValue('My draft')).toBeNull();
  } else {
    expect(screen.getByDisplayValue('My draft')).toBeVisible();
    expect(button('Send test prompt')).toBeEnabled();
    expect(button('Disconnect ChatGPT')).toBeEnabled();
  }
  expect(request).toHaveBeenCalledTimes(2);
});

it('rejects unexpected account fields and incomplete responses', async () => {
  const request = open({ ...active, unexpected: 'unexpected' });
  expect(await screen.findByRole('alert')).toHaveTextContent(/Could not check/);
  request.mockResolvedValueOnce(Response.json(active)).mockResolvedValueOnce(Response.json({ text: 'Partial' }));
  fireEvent.click(button('Check connection'));
  fireEvent.click(await screen.findByRole('button', { name: 'Send test prompt' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(/did not finish/);
  expect(screen.queryByText('Partial')).toBeNull();
  expect(request).toHaveBeenCalledTimes(3);
});

it.each([
  ['auth-recovered', /access was restored.*check the connection/i],
  ['auth-unavailable', /could not verify.*try again later/i],
  ['auth-rejected', /declined.*check the connection/i],
  ['unavailable', /could not load the model list/i],
  ['rejected', /declined access to the model list/i],
  ['invalid', /unrecognized model list/i],
  ['quota', /credits or quota/i],
  ['rate-limit', /limiting requests/i],
] as const)(
  'keeps the connected account when model discovery is %s and retries only on request',
  async (modelError, message) => {
    window.history.replaceState(null, '', '/provider-settings?chatgpt=returned&slot=work');
    const request = open({ ...active, models: [], modelError });
    expect(await screen.findByRole('alert')).toHaveTextContent(message);
    expect(screen.getByText(active.email)).toBeVisible();
    expect(button('Check connection')).toBeEnabled();
    expect(button('Disconnect ChatGPT')).toBeEnabled();
    expect(screen.queryByRole('button', { name: 'Send test prompt' })).toBeNull();
    expect(request).toHaveBeenCalledOnce();
    request.mockResolvedValueOnce(Response.json(active));
    fireEvent.click(button('Check connection'));
    expect(await screen.findByRole('combobox', { name: 'Model' })).toHaveValue('model-one');
    expect(request.mock.calls.map(([url, init]) => [url, init?.method, init?.body?.toString()])).toEqual([
      ['/auth/chatgpt/status', 'POST', 'slot=work'],
      ['/auth/chatgpt/models', 'POST', 'slot=work&connectionId=test-connection'],
    ]);
  },
);

it('retains an empty account after a failed retry and handles expired access on a later retry', async () => {
  const request = open({ ...active, models: [] });
  expect(await screen.findByText('No models are available for this account.')).toBeVisible();
  request.mockResolvedValueOnce(new Response(null, { status: 503 }));
  fireEvent.click(button('Check connection'));
  expect(await screen.findByRole('alert')).toHaveTextContent(/could not refresh/i);
  expect(screen.getByText(active.email)).toBeVisible();
  expect(button('Check connection')).toBeEnabled();
  expect(button('Disconnect ChatGPT')).toBeEnabled();
  request.mockResolvedValueOnce(Response.json({ ...available, error: 'expired' }));
  fireEvent.click(button('Check connection'));
  expect(await screen.findByRole('button', { name: 'Reconnect ChatGPT' })).toBeEnabled();
  expect(screen.getByRole('alert')).toHaveTextContent(/expired/);
  expect(screen.queryByText(active.email)).toBeNull();
  expect(request).toHaveBeenCalledTimes(3);
});

const promptTrace = {
  id: 'b'.repeat(32),
  operation: 'responses',
  via: 'llm-gateway',
  model: 'model-one',
  startedAt: Date.now(),
  durationMs: 700,
  httpStatus: 200,
};

it.each([
  ['text', 'Text response', 'Ready'],
  ['non_text', 'Non-text output', null],
  ['empty', 'Empty response', null],
] as const)('shows completed %s output and reported usage without a retry', async (outputKind, label, text) => {
  const request = open(active);
  const trace = { ...promptTrace, outputKind, inputTokens: 1, outputTokens: 0 };
  request.mockResolvedValueOnce(Response.json({ model: 'model-one', text, trace }));
  fireEvent.click(await screen.findByRole('button', { name: 'Send test prompt' }));
  const response = await screen.findByRole('region', { name: 'ChatGPT response' });
  expect(response).toHaveTextContent(text ?? /completed without text/i);
  expect(screen.queryByRole('alert')).toBeNull();
  const traces = screen.getByRole('region', { name: 'Request traces' });
  expect(traces).toHaveTextContent('Succeeded');
  expect(traces).toHaveTextContent(label);
  expect(traces).toHaveTextContent('1 input token');
  expect(traces).toHaveTextContent('0 output tokens');
  expect(traces).toHaveTextContent('LLM Gateway');
  expect(traces).toHaveTextContent(trace.id);
  expect(traces).not.toHaveTextContent('Ready');
  expect(request).toHaveBeenCalledTimes(2);
});

it('shows partial usage without inventing input counts or completed output', async () => {
  const request = open(active);
  const trace = { ...promptTrace, error: 'incomplete', reason: 'provider', outputTokens: 7 };
  request.mockResolvedValueOnce(Response.json({ error: 'incomplete', reason: 'provider', trace }, { status: 502 }));
  fireEvent.click(await screen.findByRole('button', { name: 'Send test prompt' }));
  const traces = await screen.findByRole('region', { name: 'Request traces' });
  expect(traces).toHaveTextContent(/ChatGPT stopped/i);
  expect(traces).toHaveTextContent('Partial usage');
  expect(traces).toHaveTextContent('7 output tokens');
  expect(traces).not.toHaveTextContent(/input tokens|Succeeded|Empty response/i);
});

it('retains counts on a status read alongside older traces without output metadata', async () => {
  open({
    ...active,
    traces: [
      { ...promptTrace, outputKind: 'text', inputTokens: 0 },
      { ...promptTrace, id: 'c'.repeat(32) },
    ],
  });
  const traces = await screen.findByRole('region', { name: 'Request traces' });
  expect(traces).toHaveTextContent('0 input tokens');
  expect(traces).not.toHaveTextContent('output tokens');
  expect(traces).toHaveTextContent('c'.repeat(32));
  expect(screen.getByText('Succeeded')).toBeVisible();
});

it.each([
  { outputKind: 'private' },
  { inputTokens: -1 },
  { outputTokens: 1.5 },
  { inputTokens: Number.MAX_SAFE_INTEGER + 1 },
  { outputTokens: '0' },
  { operation: 'models', outputKind: 'text' },
  { operation: 'models', inputTokens: 1 },
  { error: 'incomplete', outputKind: 'text' },
  { error: 'quota', outputTokens: 3 },
  { inputTokens: 1, content: 'private' },
])('rejects invalid or misplaced output metadata in history %#', async (fields) => {
  open({ ...active, traces: [{ ...promptTrace, ...fields }] });
  expect(await screen.findByRole('alert')).toHaveTextContent(/Could not check/);
  expect(screen.queryByRole('region', { name: 'Request traces' })).toBeNull();
  expect(screen.queryByText(/private/)).toBeNull();
});

it.each([
  [200, { model: 'model-one', text: 'private' }, { outputKind: 'empty' }],
  [200, { model: 'model-one', text: null }, { outputKind: 'text' }],
  [502, { error: 'quota' }, { outputKind: 'text' }],
] as const)('discards output metadata conflicting with the answer %#', async (status, reply, metadata) => {
  const request = open(active);
  request.mockResolvedValueOnce(Response.json({ ...reply, trace: { ...promptTrace, ...metadata } }, { status }));
  fireEvent.click(await screen.findByRole('button', { name: 'Send test prompt' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(/did not finish/i);
  expect(screen.queryByRole('region', { name: 'Request traces' })).toBeNull();
  expect(screen.queryByText('private')).toBeNull();
});

it('labels a completed answer with the requested model when the provider omitted its model', async () => {
  const request = open(active);
  request.mockResolvedValueOnce(Response.json({ model: 'model-one', modelSource: 'requested', text: 'Ready' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Send test prompt' }));
  await screen.findByText('Ready');
  expect(screen.getByRole('region', { name: 'ChatGPT response' })).toHaveTextContent('Requested model model-one');
  expect(screen.queryByText(/Response from/)).toBeNull();
  expect(request).toHaveBeenCalledTimes(2);
});

it.each([
  ['provider', /ChatGPT stopped/i],
  ['format', /could not read/i],
  ['media-type', /unexpected content type/i],
  ['missing-type', /no content type/i],
  ['unsupported-type', /unsupported content type/i],
  ['json', /invalid JSON/i],
  ['event', /unrecognized stream event/i],
  ['output', /unexpected response fields/i],
  ['too-large', /exceeded the Console’s size limit/i],
  ['encoding', /invalid UTF-8/i],
  ['truncated', /stream ended/i],
  ['no-text', /without a text answer/i],
  ['timeout', /timed out/i],
  ['mismatch', /different request/i],
] as const)('explains an incomplete %s response without resending', async (reason, message) => {
  const request = open(active);
  const trace = {
    id: 'b'.repeat(32),
    operation: 'responses',
    model: 'model-one',
    startedAt: Date.now(),
    durationMs: 750,
    httpStatus: 200,
    error: 'incomplete',
    reason,
  };
  request.mockResolvedValueOnce(Response.json({ error: 'incomplete', reason, trace }, { status: 502 }));
  fireEvent.click(await screen.findByRole('button', { name: 'Send test prompt' }));
  const alert = await screen.findByRole('alert');
  expect(alert).toHaveTextContent(message);
  expect(alert).toHaveTextContent(/may count toward your plan/i);
  const traces = screen.getByRole('region', { name: 'Request traces' });
  expect(traces).toHaveTextContent(message);
  expect(traces).toHaveTextContent('HTTP 200');
  expect(request).toHaveBeenCalledTimes(2);
});

it('never displays an unknown provider error reason', async () => {
  const request = open(active);
  request.mockResolvedValueOnce(Response.json({ error: 'incomplete', reason: 'provider diagnostic' }, { status: 502 }));
  fireEvent.click(await screen.findByRole('button', { name: 'Send test prompt' }));
  const alert = await screen.findByRole('alert');
  expect(alert).toHaveTextContent(/did not finish/i);
  expect(alert).not.toHaveTextContent('provider diagnostic');
});

it('checks the active connection with ChatGPT without sending or resetting the draft', async () => {
  const request = open(active);
  const model = await screen.findByRole('combobox', { name: 'Model' });
  const prompt = screen.getByRole('textbox', { name: 'Test prompt' });
  fireEvent.change(model, { target: { value: 'model-two' } });
  fireEvent.change(prompt, { target: { value: 'draft' } });
  let complete!: (result: Response) => void;
  request.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        complete = resolve;
      }),
  );
  fireEvent.click(button('Check connection'));
  expect(request.mock.calls.map(([url, init]) => [url, init?.method, init?.body?.toString()])).toEqual([
    ['/auth/chatgpt/status', 'POST', 'slot=personal'],
    ['/auth/chatgpt/models', 'POST', 'slot=personal&connectionId=test-connection'],
  ]);
  expect(button('Checking connection…')).toBeDisabled();
  expect(button('Send test prompt')).toBeDisabled();
  expect(button('Disconnect ChatGPT')).toBeDisabled();
  complete(Response.json({ ...active, models: ['model-three', 'model-two'] }));
  expect(await screen.findByText(/Connection verified with ChatGPT. 2 models available/)).toBeVisible();
  expect(model).toHaveValue('model-two');
  expect(prompt).toHaveValue('draft');
  expect(button('Send test prompt')).toBeEnabled();
  expect(request).toHaveBeenCalledTimes(2);

  request.mockResolvedValueOnce(Response.json({ ...active, models: [], modelError: 'rejected' }));
  fireEvent.click(button('Check connection'));
  expect(await screen.findByRole('alert')).toHaveTextContent(/declined access/i);
  expect(screen.queryByText(/Connection verified/)).toBeNull();
  expect(screen.queryByRole('button', { name: 'Send test prompt' })).toBeNull();
});

it('keeps the previous answer through a successful check and clears it on expiry', async () => {
  const request = open(active);
  request.mockResolvedValueOnce(Response.json({ model: 'model-one', text: 'Ready' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Send test prompt' }));
  await screen.findByText('Ready');
  request.mockResolvedValueOnce(Response.json({ ...active, models: ['model-one'] }));
  fireEvent.click(button('Check connection'));
  expect(await screen.findByText(/Connection verified with ChatGPT. 1 model available/)).toBeVisible();
  expect(screen.getByText('Ready')).toBeVisible();
  request.mockResolvedValueOnce(Response.json({ ...available, error: 'expired' }));
  fireEvent.click(button('Check connection'));
  expect(await screen.findByRole('alert')).toHaveTextContent(/expired/);
  expect(screen.queryByText(/Connection verified/)).toBeNull();
  expect(screen.queryByText('Ready')).toBeNull();
});

it('reloads a changed account without verifying it or carrying over a draft', async () => {
  const request = open(active);
  fireEvent.change(await screen.findByRole('textbox', { name: 'Test prompt' }), { target: { value: 'draft' } });
  request
    .mockResolvedValueOnce(Response.json({ error: 'reconnect' }, { status: 409 }))
    .mockResolvedValueOnce(Response.json({ ...active, connectionId: 'replacement', email: 'other@example.test' }));
  fireEvent.click(button('Check connection'));
  expect(await screen.findByText('other@example.test')).toBeVisible();
  expect(screen.queryByDisplayValue('draft')).toBeNull();
  expect(screen.queryByText(/Connection verified/)).toBeNull();
  expect(request.mock.calls.map(([url]) => url)).toEqual([
    '/auth/chatgpt/status',
    '/auth/chatgpt/models',
    '/auth/chatgpt/status',
  ]);
});

it('requires a new selection if the checked catalog no longer offers the chosen model', async () => {
  const request = open(active);
  const model = await screen.findByRole('combobox', { name: 'Model' });
  fireEvent.change(model, { target: { value: 'model-two' } });
  request.mockResolvedValueOnce(Response.json({ ...active, models: ['model-one'] }));
  fireEvent.click(button('Check connection'));
  await screen.findByText(/Connection verified/);
  expect(model).toHaveValue('');
  expect(button('Send test prompt')).toBeDisabled();
  fireEvent.change(model, { target: { value: 'model-one' } });
  expect(button('Send test prompt')).toBeEnabled();
});

it('distinguishes an empty catalog from a busy or failed check', async () => {
  const request = open(active);
  request
    .mockResolvedValueOnce(Response.json({ error: 'busy' }, { status: 409 }))
    .mockResolvedValueOnce(Response.json({ ...active, models: [] }));
  fireEvent.click(await screen.findByRole('button', { name: 'Check connection' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(/Another request/);
  expect(screen.queryByText(/Connection verified/)).toBeNull();
  fireEvent.click(button('Check connection'));
  expect(await screen.findByText(/Connection verified with ChatGPT. No models available/)).toBeVisible();
  expect(screen.queryByRole('alert')).toBeNull();
  expect(request).toHaveBeenCalledTimes(3);
});

it('distinguishes a relay rejection from a provider outage while staying connected', async () => {
  const request = open(active);
  const trace = {
    id: 'a'.repeat(32),
    operation: 'responses',
    model: 'model-one',
    startedAt: Date.now(),
    durationMs: 43,
    httpStatus: 200,
    error: 'incomplete',
    reason: 'relay',
  };
  request.mockResolvedValueOnce(Response.json({ error: 'incomplete', reason: 'relay', trace }, { status: 502 }));
  fireEvent.click(await screen.findByRole('button', { name: 'Send test prompt' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(/TrogonAI.*response.*may count toward your plan/i);
  const traces = screen.getByRole('region', { name: 'Request traces' });
  expect(traces).toHaveTextContent('HTTP 200');
  expect(traces).toHaveTextContent(/TrogonAI/);
  expect(button('Check connection')).toBeEnabled();
  expect(request).toHaveBeenCalledTimes(2);
});

it('shows a quota trace even without text or usage and retains it after editing the prompt', async () => {
  const request = open(active);
  const trace = {
    id: 'a'.repeat(32),
    operation: 'responses',
    model: 'model-one',
    startedAt: Date.now(),
    durationMs: 43,
    httpStatus: 429,
    error: 'quota',
  };
  request.mockResolvedValueOnce(Response.json({ error: 'quota', trace }, { status: 502 }));
  fireEvent.click(await screen.findByRole('button', { name: 'Send test prompt' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(/credits or quota/i);
  fireEvent.change(screen.getByRole('textbox', { name: 'Test prompt' }), { target: { value: 'changed' } });
  const traces = screen.getByRole('region', { name: 'Request traces' });
  expect(traces).toHaveTextContent('HTTP 429');
  expect(traces).toHaveTextContent('43 ms');
  expect(traces).toHaveTextContent('Insufficient credits or quota');
  expect(traces).toHaveTextContent(trace.id);
  expect(request).toHaveBeenCalledTimes(2);
});

it.each([undefined, 'other'])('withholds the connect form for intent %s until the user rechecks', async (intent) => {
  const request = open({ ...available, intent });
  expect(await screen.findByRole('alert')).toBeVisible();
  expect(document.querySelector('form[action="/auth/chatgpt/connect"]')).toBeNull();
  request.mockResolvedValueOnce(Response.json(available));
  fireEvent.click(button('Check connection'));
  expect(await screen.findByRole('button', { name: 'Reconnect ChatGPT' })).toBeVisible();
  expect(request).toHaveBeenCalledTimes(2);
});

it('keeps the saved registration after a workspace denial and only switches slots on request', async () => {
  const request = open({ ...available, error: 'workspace', traces: [authorization] });
  expect(await screen.findByRole('alert')).toHaveTextContent(/ChatGPT denied access to this workspace/i);
  const traces = screen.getByRole('region', { name: 'Request traces' });
  expect(traces).toHaveTextContent('ChatGPT sign-in');
  expect(traces).toHaveTextContent('Workspace access denied');
  expect(traces).toHaveTextContent('731 ms');
  expect(traces).toHaveTextContent(authorization.id);
  expect(new FormData(button('Reconnect ChatGPT').closest('form')!).get('intent')).toBe('reconnect');
  expect(screen.queryByRole('button', { name: 'Create ChatGPT registration' })).toBeNull();
  expect(request).toHaveBeenCalledOnce();
  request.mockResolvedValueOnce(Response.json({ ...available, intent: 'register' }));
  fireEvent.click(screen.getByText('Work'));
  const register = await screen.findByRole('button', { name: 'Create ChatGPT registration' });
  expect(new FormData(register.closest('form')!).get('slot')).toBe('work');
  expect(screen.queryByRole('region', { name: 'Request traces' })).toBeNull();
  expect(request.mock.calls.map(([url]) => url)).toEqual(['/auth/chatgpt/status', '/auth/chatgpt/status']);
});

it('waits past the server deadline for a sign-in timeout without claiming a denial', async () => {
  vi.useFakeTimers();
  const request = open(pending);
  const deadline = Date.now() + 600_000;
  request.mockImplementation(async () =>
    Response.json(
      Date.now() <= deadline
        ? pending
        : {
            ...available,
            error: 'timeout',
            traces: [{ ...authorization, error: 'timeout' }],
          },
    ),
  );
  await act(() => vi.advanceTimersByTimeAsync(620_000));
  vi.useRealTimers();
  expect(screen.getByRole('alert')).toHaveTextContent(
    'ChatGPT sign-in did not finish in time. Check the sign-in tab for details.',
  );
  expect(screen.getByRole('region', { name: 'Request traces' })).toHaveTextContent('Sign-in timed out');
  expect(screen.queryByText(/denied|declined/i)).toBeNull();
  expect(button('Reconnect ChatGPT')).toBeVisible();
  expect(request.mock.calls.every(([url]) => url === '/auth/chatgpt/status')).toBe(true);
});

it('stops automatic checks when sign-in stays pending without assuming the provider outcome', async () => {
  vi.useFakeTimers();
  const request = open(pending);
  request.mockImplementation(async () => Response.json(pending));
  await act(() => vi.advanceTimersByTimeAsync(660_000));
  const calls = request.mock.calls.length;
  await act(() => vi.advanceTimersByTimeAsync(30_000));
  vi.useRealTimers();
  expect(request).toHaveBeenCalledTimes(calls);
  expect(screen.getByRole('alert')).toHaveTextContent('Automatic checks stopped');
  expect(screen.queryByText(/denied|declined|no callback/i)).toBeNull();
  expect(button('Check connection')).toBeVisible();
  expect(button('Cancel ChatGPT sign-in')).toBeVisible();
});

it.each([{ error: 'unknown-provider-detail' }, { model: 'unknown-provider-detail' }, { error: undefined }])(
  'rejects authorization trace data outside the allowlist',
  async (extra) => {
    open({ ...available, traces: [{ ...authorization, ...extra }] });
    expect(await screen.findByRole('alert')).toHaveTextContent(/could not check/i);
    expect(document.querySelector('form[action="/auth/chatgpt/connect"]')).toBeNull();
    expect(screen.queryByText(/unknown-provider-detail/i)).toBeNull();
  },
);

it('shows a registration read error and its safe trace without offering a new registration', async () => {
  const request = open({
    state: 'available',
    deployment,
    error: 'registration',
    traces: [{ ...authorization, error: 'registration' }],
  });
  expect(await screen.findByRole('alert')).toHaveTextContent(/could not read or save/i);
  expect(screen.getByRole('region', { name: 'Request traces' })).toHaveTextContent('Registration unavailable');
  expect(document.querySelector('form[action="/auth/chatgpt/connect"]')).toBeNull();
  expect(button('Check connection')).toBeVisible();
  expect(request).toHaveBeenCalledOnce();
});

it('keeps the current account and its request history alongside an earlier sign-in failure', async () => {
  const request = open({
    ...active,
    traces: [
      { ...authorization, error: 'changed' },
      { id: 'c'.repeat(32), operation: 'models', startedAt: Date.now(), durationMs: 33, httpStatus: 200 },
    ],
  });
  expect(await screen.findByText(active.email)).toBeVisible();
  const traces = screen.getByRole('region', { name: 'Request traces' });
  expect(traces).toHaveTextContent('Registration changed');
  expect(traces).toHaveTextContent('List models');
  expect(traces).toHaveTextContent('HTTP 200');
  expect(button('Send test prompt')).toBeEnabled();
  expect(request).toHaveBeenCalledOnce();
});
