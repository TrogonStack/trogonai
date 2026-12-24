// @vitest-environment-options { "url": "https://console.example/provider-settings" }
import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { RunSessionTurnRequestSchema, RunSessionTurnResponseSchema } from '@trogonai/proto';
import { afterEach, describe, expect, it, vi } from 'vitest';

import ProviderSettings from './provider-settings';
import { failure, mockSessionChange, pending, setup, stubProviderFetch } from './test-support';

const scope = { label: 'Personal provider', project: 'personal-project' };
const binding = { connectionId: 'personal-connection', revision: '9007199254740993' };
const active = { ...scope, ...binding, state: 'active' };
const prompt = 'Why is the sky blue?';
const button = (name: string) => screen.getByRole('button', { name });

async function consentForm(name = 'Connect with OAuth') {
  fireEvent.click(await screen.findByRole('button', { name }));
  return (await screen.findByRole('button', { name: 'Open link' })).closest('form')!;
}

function answer(init: RequestInit, model = 'provider/model') {
  const { parentNodeId, connectionId, expectedRevision, turnId } = fromBinary(
    RunSessionTurnRequestSchema,
    init.body as Uint8Array,
  );
  const bytes = toBinary(
    RunSessionTurnResponseSchema,
    create(RunSessionTurnResponseSchema, {
      parentNodeId,
      connectionId,
      expectedRevision,
      turnId,
      model,
      text: 'Rayleigh scattering.',
    }),
  );
  return new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } });
}

async function openAccount(reply: Response = Response.json(active)) {
  const context = await setup('bedrock');
  context.request.mockResolvedValueOnce(reply);
  await context.user.click(button('Connect or manage accounts'));
  return context;
}

async function send({ user }: Awaited<ReturnType<typeof setup>>) {
  fireEvent.change(await screen.findByRole('textbox', { name: 'Session prompt' }), { target: { value: prompt } });
  await user.click(button('Send prompt'));
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  window.history.replaceState(null, '', '/provider-settings');
});

describe('personal provider OAuth', () => {
  it('keeps project settings out of status and the same-origin consent form', async () => {
    const { user, request, project } = await setup('bedrock');
    fireEvent.change(project, { target: { value: 'different-project' } });
    expect(request).not.toHaveBeenCalled();
    request.mockResolvedValueOnce(Response.json({ ...scope, state: 'available' }));
    await user.click(button('Connect or manage accounts'));
    expect(request).toHaveBeenCalledWith(
      '/auth/provider/status',
      expect.objectContaining({
        method: 'POST',
        credentials: 'same-origin',
        mode: 'same-origin',
        cache: 'no-store',
        redirect: 'error',
        body: undefined,
      }),
    );
    expect(screen.queryByRole('textbox', { name: 'Project ID' })).not.toBeInTheDocument();
    const form = await consentForm();
    expect(form).toHaveAttribute('action', '/auth/provider/connect');
    expect(form).toHaveAttribute('method', 'post');
    expect(Array.from(new FormData(form))).toEqual([]);
    expect(request).toHaveBeenCalledTimes(1);
    await user.click(button('Close'));
    await user.click(button('Back to project credentials'));
    expect(screen.getByRole('textbox', { name: 'Project ID' })).toHaveValue('');
  });

  it('rereads status after the OAuth redirect and sends one authorized Session turn under the checked revision', async () => {
    window.history.replaceState(null, '', '/provider-settings?oauth=returned');
    const request = vi.fn<typeof fetch>().mockResolvedValueOnce(Response.json(active));
    stubProviderFetch(request);
    render(<ProviderSettings />);
    const input = await screen.findByRole('textbox', { name: 'Session prompt' });
    expect(request).toHaveBeenCalledTimes(1);
    expect(request.mock.calls[0]![0]).toBe('/auth/provider/status');
    request.mockImplementationOnce(async (_, init) => answer(init!));
    fireEvent.change(input, { target: { value: prompt } });
    fireEvent.click(button('Send prompt'));
    expect(await screen.findByText('Rayleigh scattering.')).toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(2);
    const [url, init] = request.mock.calls[1]!;
    expect(url).toBe(
      window.location.origin +
        '/trogonai.model_access.provider_management.v1alpha1.ProviderSessionService/RunSessionTurn',
    );
    expect(fromBinary(RunSessionTurnRequestSchema, init!.body as Uint8Array)).toMatchObject({
      parentNodeId: scope.project,
      connectionId: binding.connectionId,
      expectedRevision: BigInt(binding.revision),
      prompt,
      turnId: expect.any(String),
    });
    expect(screen.queryByRole('textbox', { name: 'Session prompt' })).not.toBeInTheDocument();
  });

  it('offers only the checked binding for reconnect and keeps Session disabled', async () => {
    await openAccount(Response.json({ ...active, state: 'reconnect' }));
    const form = await consentForm('Reconnect with OAuth');
    expect(form).toHaveAttribute('method', 'post');
    expect(form).toHaveAttribute('action', '/auth/provider/reconnect');
    expect(Object.fromEntries(new FormData(form))).toEqual(binding);
    expect(screen.queryByRole('textbox', { name: 'Session prompt' })).not.toBeInTheDocument();
  });

  it('allows explicit recheck while authorization is pending', async () => {
    const { user, request } = await openAccount(Response.json({ ...scope, state: 'pending' }));
    expect(await screen.findByText(/Authorization is pending/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /OAuth|Send prompt/ })).not.toBeInTheDocument();
    request.mockResolvedValueOnce(Response.json(active));
    await user.click(button('Check again'));
    expect(await screen.findByRole('textbox', { name: 'Session prompt' })).toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(2);
  });

  it.each([204, 404])('does not offer sign-in when status returns %i', async (status) => {
    await openAccount(new Response(null, { status }));
    expect(await screen.findByText(/OAuth is unavailable/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /OAuth|Send prompt/ })).not.toBeInTheDocument();
  });

  it.each([
    { revision: '0' },
    { revision: '01' },
    { revision: '18446744073709551616' },
    { revision: 12 },
    { connectionId: 'bad.id' },
    { connectionId: undefined },
    { project: '' },
    { state: 'unknown' },
    { label: 'bad\nlabel' },
    { redirect: 'unexpected-field' },
  ])('rejects invalid account data %# without exposing the reply', async (changes) => {
    await openAccount(Response.json({ ...active, ...changes }));
    expect(await screen.findByRole('alert')).toHaveTextContent(/Could not check/);
    expect(screen.queryByText(scope.label)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /OAuth|Send prompt|Disconnect account/ })).not.toBeInTheDocument();
  });

  it('requires review, supports cancellation and posts only the checked binding on confirmation', async () => {
    const { request, user } = await openAccount();
    await user.click(button('Disconnect account'));
    await user.click(button('Cancel'));
    expect(request).toHaveBeenCalledTimes(1);
    await user.click(button('Disconnect account'));
    request.mockResolvedValueOnce(new Response(null, { status: 204 }));
    await user.click(button('Confirm disconnection'));
    expect(await screen.findByText(/Disconnected\./)).toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(2);
    const [url, init] = request.mock.calls[1]!;
    expect(url).toBe('/auth/provider/disconnect');
    expect(init).toMatchObject({ method: 'POST', credentials: 'same-origin', redirect: 'error' });
    expect(Object.fromEntries(init!.body as URLSearchParams)).toEqual(binding);
    expect(button('Connect with OAuth')).toBeEnabled();
    expect(screen.queryByRole('textbox', { name: 'Session prompt' })).not.toBeInTheDocument();
  });

  it('requires a fresh check after an unconfirmed disconnection', async () => {
    const { request, user } = await openAccount();
    request.mockResolvedValueOnce(failure(409, 'aborted'));
    await user.click(button('Disconnect account'));
    await user.click(button('Confirm disconnection'));
    expect(await screen.findByRole('alert')).toHaveTextContent(/could not be confirmed/);
    expect(screen.queryByText(/private upstream/)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Disconnect account|Send prompt/ })).not.toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(2);
  });

  it.each(['status', 'send', 'disconnect'])('clears the account on %s authentication expiry', async (operation) => {
    const expired = failure(401, 'unauthenticated');
    const context = await openAccount(operation === 'status' ? expired : Response.json(active));
    context.request.mockResolvedValueOnce(expired);
    if (operation === 'send') await send(context);
    if (operation === 'disconnect') {
      await context.user.click(button('Disconnect account'));
      await context.user.click(button('Confirm disconnection'));
    }
    expect(await screen.findByText(/Sign in to view/)).toBeInTheDocument();
    expect(screen.queryByText(scope.label)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Connect or manage accounts|Send prompt/ })).not.toBeInTheDocument();
  });

  it('handles independent Session permission failure without resending', async () => {
    const context = await openAccount();
    context.request.mockResolvedValueOnce(failure(403, 'permission_denied'));
    await send(context);
    expect(await screen.findByRole('alert')).toHaveTextContent(/separate permission/);
    expect(screen.queryByText(/private upstream/)).not.toBeInTheDocument();
    expect(context.request).toHaveBeenCalledTimes(2);
  });

  it('discards status replies after returning to the project', async () => {
    const { request, user } = await setup('bedrock');
    const delayed = pending();
    request.mockReturnValueOnce(delayed.response);
    await user.click(button('Connect or manage accounts'));
    await user.click(button('Back to project credentials'));
    expect(request.mock.calls[0]![1]!.signal?.aborted).toBe(true);
    await act(async () => delayed.resolve(Response.json(active)));
    expect(screen.queryByText(scope.label)).not.toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Project ID' })).toBeInTheDocument();
  });

  it.each(['account', 'logout', 'pagehide'])('aborts an in-flight Session on %s', async (change) => {
    const invalidate = mockSessionChange();
    const context = await openAccount();
    const delayed = pending();
    context.request.mockReturnValueOnce(delayed.response);
    await send(context);
    if (change === 'account') act(invalidate);
    if (change === 'pagehide')
      act(() => {
        window.dispatchEvent(new PageTransitionEvent('pagehide'));
      });
    if (change === 'logout') {
      context.request.mockResolvedValueOnce(new Response(null, { status: 204 }));
      await context.user.click(button('Sign out'));
    }
    const init = context.request.mock.calls[1]![1]!;
    expect(init.signal?.aborted).toBe(true);
    await act(async () => delayed.resolve(answer(init)));
    expect(screen.queryByText('Rayleigh scattering.')).not.toBeInTheDocument();
    expect(screen.queryByText(scope.label)).not.toBeInTheDocument();
  });
});

const primary = { slot: 'default', label: scope.label };
const secondary = { slot: 'work', label: 'Work provider' };
const accounts = [primary, secondary];
const home = { ...active, ...primary, accounts };
const work = { ...active, ...secondary, accounts, connectionId: 'work-connection', revision: '19' };
const picker = () => screen.getByRole('combobox', { name: 'Provider account' });

const providers = [
  { ...primary, provider: 'North' },
  { ...primary, slot: 'south', provider: 'South' },
  { ...secondary, provider: 'South' },
];
const providerPicker = () => screen.getByRole('combobox', { name: 'Provider' });
const groupedHome = { ...home, accounts: providers };
const groupedWork = { ...work, accounts: providers };
const south = { ...scope, state: 'available', slot: 'south', accounts: providers };

describe('provider selection', () => {
  it('opens the personal settings link at a server-approved provider and posts only the selected slot', async () => {
    window.history.replaceState(null, '', '/provider-settings?view=personal');
    const request = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(Response.json(groupedHome))
      .mockResolvedValueOnce(Response.json(south));
    stubProviderFetch(request);
    render(<ProviderSettings />);
    expect(await screen.findByRole('combobox', { name: 'Provider' })).toHaveValue('North');
    expect(request.mock.calls[0]![0]).toBe('/auth/provider/status');
    fireEvent.change(providerPicker(), { target: { value: 'South' } });
    const form = await consentForm();
    expect(form).toHaveAttribute('method', 'post');
    expect(form).toHaveAttribute('action', '/auth/provider/connect');
    expect(Object.fromEntries(new FormData(form))).toEqual({ slot: 'south' });
    expect(screen.queryByText(/claude auth|serve-claude|ANTHROPIC_BASE_URL/)).not.toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(2);
  });

  it('reopens only the personal view once after Console sign-in and reads the new identity’s default account', async () => {
    window.history.replaceState(null, '', '/provider-settings?view=personal');
    const request = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(failure(401, 'unauthenticated'))
      .mockResolvedValueOnce(Response.json(groupedHome));
    stubProviderFetch(request);
    const signedOut = render(<ProviderSettings />);
    expect(await screen.findByText(/Sign in to view your personal accounts/)).toBeVisible();
    expect(screen.queryByRole('textbox', { name: 'Project ID' })).not.toBeInTheDocument();
    const form = button('Sign in').closest('form')!;
    expect(form).toHaveAttribute('action', '/auth/login');
    expect(Array.from(new FormData(form))).toEqual([]);
    expect(screen.queryByRole('button', { name: /Connect with OAuth|Send prompt/ })).not.toBeInTheDocument();
    expect(fireEvent.submit(form)).toBe(true);
    signedOut.unmount();
    window.history.replaceState(null, '', '/provider-settings');
    const signedIn = render(<ProviderSettings />);
    expect(await screen.findByRole('combobox', { name: 'Provider' })).toHaveValue('North');
    expect(request.mock.calls[1]![1]!.body).toBeUndefined();
    signedIn.unmount();
    render(<ProviderSettings />);
    expect(await screen.findByRole('button', { name: 'Connect or manage accounts' })).toBeEnabled();
    expect(request).toHaveBeenCalledTimes(2);
  });

  it('keeps Console sign-in available when tab storage is blocked', async () => {
    vi.stubGlobal('sessionStorage', undefined);
    const request = vi.fn<typeof fetch>().mockResolvedValueOnce(failure(401, 'unauthenticated'));
    stubProviderFetch(request);
    render(<ProviderSettings />);
    fireEvent.click(await screen.findByRole('button', { name: 'Connect or manage accounts' }));
    expect(await screen.findByText(/Sign in to view your personal accounts/)).toBeVisible();
    expect(fireEvent.submit(button('Sign in').closest('form')!)).toBe(true);
    expect(request).toHaveBeenCalledTimes(1);
  });

  it('rejects injected account and provider choices on the onboarding link', async () => {
    window.history.replaceState(null, '', '/provider-settings?view=personal&slot=work&provider=South');
    const request = vi.fn<typeof fetch>();
    stubProviderFetch(request);
    render(<ProviderSettings />);
    expect(await screen.findByRole('button', { name: 'Connect or manage accounts' })).toBeEnabled();
    expect(request).not.toHaveBeenCalled();
  });

  it.each(['anthropic/claude-sonnet-4-5-20250929', 'anthropic/claude-sonnet-4-6', 'openai/gpt-4.1-2025-04-14'])(
    'renders the model from the authorized personal Session response for %s',
    async (model) => {
      const context = await openAccount(Response.json(groupedHome));
      context.request.mockImplementationOnce(async (_, init) => answer(init!, model));
      await send(context);
      expect(await screen.findByRole('heading', { name: 'Response from ' + model })).toBeVisible();
      expect(screen.getByText('Rayleigh scattering.')).toBeVisible();
    },
  );

  it('checks the first account on a provider switch and uses the selected account for consent, Session and disconnect', async () => {
    const context = await openAccount(Response.json(groupedHome));
    const { user, request } = context;
    expect(providerPicker()).toHaveValue('North');
    expect(screen.queryByRole('option', { name: secondary.label })).not.toBeInTheDocument();
    request.mockResolvedValueOnce(Response.json(south));
    await user.selectOptions(providerPicker(), 'South');
    expect(providerPicker()).toHaveValue('South');
    expect(picker()).toHaveValue('south');
    expect(Object.fromEntries(request.mock.calls[1]![1]!.body as URLSearchParams)).toEqual({ slot: 'south' });
    expect(Object.fromEntries(new FormData(await consentForm()))).toEqual({ slot: 'south' });
    expect(screen.queryByRole('button', { name: 'Send prompt' })).not.toBeInTheDocument();

    await user.click(button('Close'));
    request.mockResolvedValueOnce(Response.json(groupedWork));
    await user.selectOptions(picker(), secondary.slot);
    request.mockImplementationOnce(async (_, init) => answer(init!));
    await send(context);
    expect(await screen.findByText('Rayleigh scattering.')).toBeInTheDocument();
    expect(fromBinary(RunSessionTurnRequestSchema, request.mock.calls[3]![1]!.body as Uint8Array)).toMatchObject({
      connectionId: work.connectionId,
      expectedRevision: BigInt(work.revision),
    });
    await user.click(button('Disconnect account'));
    expect(providerPicker()).toBeDisabled();
    expect(picker()).toBeDisabled();
    expect(screen.getByRole('group', { name: 'Confirm disconnection' })).toHaveTextContent('South');
    request.mockResolvedValueOnce(new Response(null, { status: 204 }));
    await user.click(button('Confirm disconnection'));
    expect(Object.fromEntries(request.mock.calls[4]![1]!.body as URLSearchParams)).toEqual({
      slot: secondary.slot,
      connectionId: work.connectionId,
      revision: work.revision,
    });
    expect(providerPicker()).toHaveValue('South');
    expect(picker()).toHaveValue(secondary.slot);
  });

  it('restores the provider after automatic return and discards an older Session answer on switch', async () => {
    window.history.replaceState(null, '', '/provider-settings?oauth=returned&slot=work');
    const request = vi.fn<typeof fetch>().mockResolvedValueOnce(Response.json(groupedWork));
    stubProviderFetch(request);
    render(<ProviderSettings />);
    expect(await screen.findByRole('combobox', { name: 'Provider' })).toHaveValue('South');
    expect(picker()).toHaveValue('work');
    const delayed = pending();
    request.mockReturnValueOnce(delayed.response);
    fireEvent.change(screen.getByRole('textbox', { name: 'Session prompt' }), { target: { value: prompt } });
    fireEvent.click(button('Send prompt'));
    const sent = request.mock.calls[1]![1]!;
    request.mockResolvedValueOnce(Response.json(groupedHome));
    fireEvent.change(providerPicker(), { target: { value: 'North' } });
    expect(sent.signal?.aborted).toBe(true);
    await act(async () => delayed.resolve(answer(sent)));
    expect(providerPicker()).toHaveValue('North');
    expect(screen.queryByText('Rayleigh scattering.')).not.toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Session prompt' })).toHaveValue('');
  });
});

describe('personal account selection', () => {
  it('uses the selected account for Session and disconnection', async () => {
    const context = await openAccount(Response.json(home));
    const { request, user } = context;
    expect(picker()).toHaveValue(primary.slot);
    request.mockResolvedValueOnce(Response.json(work));
    await user.selectOptions(picker(), secondary.slot);
    expect(Object.fromEntries(request.mock.calls[1]![1]!.body as URLSearchParams)).toEqual({ slot: secondary.slot });
    expect(picker()).toHaveValue(secondary.slot);
    request.mockImplementationOnce(async (_, init) => answer(init!));
    await send(context);
    expect(await screen.findByText('Rayleigh scattering.')).toBeInTheDocument();
    expect(fromBinary(RunSessionTurnRequestSchema, request.mock.calls[2]![1]!.body as Uint8Array)).toMatchObject({
      connectionId: work.connectionId,
      expectedRevision: BigInt(work.revision),
    });
    await user.click(button('Disconnect account'));
    expect(picker()).toBeDisabled();
    request.mockResolvedValueOnce(new Response(null, { status: 204 }));
    await user.click(button('Confirm disconnection'));
    expect(Object.fromEntries(request.mock.calls[3]![1]!.body as URLSearchParams)).toEqual({
      slot: secondary.slot,
      connectionId: work.connectionId,
      revision: work.revision,
    });
    expect(picker()).toHaveValue(secondary.slot);
    expect(Object.fromEntries(new FormData(await consentForm()))).toEqual({
      slot: secondary.slot,
    });
  });

  it('restores the returned slot and reconnects the same account in a new tab', async () => {
    window.history.replaceState(null, '', '/provider-settings?oauth=returned&slot=work');
    const request = vi.fn<typeof fetch>().mockResolvedValueOnce(Response.json({ ...work, state: 'reconnect' }));
    stubProviderFetch(request);
    render(<ProviderSettings />);
    expect(await screen.findByRole('combobox', { name: 'Provider account' })).toHaveValue(secondary.slot);
    expect(Object.fromEntries(request.mock.calls[0]![1]!.body as URLSearchParams)).toEqual({ slot: secondary.slot });
    const form = await consentForm('Reconnect with OAuth');
    expect(form).toHaveAttribute('target', '_blank');
    expect(form).toHaveAttribute('rel', 'noopener');
    expect(form).toHaveAttribute('method', 'post');
    expect(form).toHaveAttribute('action', '/auth/provider/reconnect');
    expect(Object.fromEntries(new FormData(form))).toEqual({
      slot: secondary.slot,
      connectionId: work.connectionId,
      revision: work.revision,
    });
  });

  it('requires explicit action to recover when the returned profile has disappeared', async () => {
    window.history.replaceState(null, '', '/provider-settings?oauth=returned&slot=work');
    const request = vi.fn<typeof fetch>().mockResolvedValueOnce(Response.json(home));
    stubProviderFetch(request);
    render(<ProviderSettings />);
    expect(await screen.findByRole('alert')).toHaveTextContent(/Could not check/);
    expect(request).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('button', { name: 'Send prompt' })).not.toBeInTheDocument();
    request.mockResolvedValueOnce(Response.json(home));
    fireEvent.click(button('Check default account'));
    expect(await screen.findByRole('combobox')).toHaveValue(primary.slot);
    expect(request.mock.calls[1]![1]!.body).toBeUndefined();
  });

  it.each([
    { accounts: [] },
    { accounts: [primary, providers[2]] },
    { accounts: [providers[0], { ...secondary, provider: 'north' }] },
    { accounts: [providers[0], { ...secondary, provider: ' North' }] },
    { accounts: [providers[0], { ...secondary, provider: 'North', label: primary.label }] },
    { accounts: [providers[0], { ...secondary, provider: 'South', slot: primary.slot }] },
    { accounts: [secondary] },
    { accounts: [primary, { ...secondary, slot: primary.slot }] },
    { accounts: [primary, { ...secondary, label: primary.label }] },
    { accounts: [primary, { ...secondary, label: primary.label.toUpperCase() }] },
    { accounts: [primary, { ...secondary, slot: 'bad.slot' }] },
    { accounts: [primary, { ...secondary, label: ' bad' }] },
    { slot: secondary.slot },
    { label: secondary.label },
  ])('rejects inconsistent or malformed account metadata %#', async (data) => {
    await openAccount(Response.json({ ...home, ...data }));
    expect(await screen.findByRole('alert')).toHaveTextContent(/Could not check/);
    expect(screen.queryByRole('combobox')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Send prompt' })).not.toBeInTheDocument();
  });

  it.each(['status', 'answer'])('ignores an older %s when switching profiles', async (kind) => {
    const context = await openAccount(Response.json(home));
    const { user, request } = context;
    const delayed = pending();
    request.mockReturnValueOnce(delayed.response);
    if (kind === 'status') await user.click(button('Check again'));
    else await send(context);
    const initial = request.mock.calls[1]![1]!;
    request.mockResolvedValueOnce(Response.json(work));
    await user.selectOptions(picker(), secondary.slot);
    expect(initial.signal?.aborted).toBe(true);
    await act(async () => delayed.resolve(kind === 'status' ? Response.json(home) : answer(initial)));
    expect(picker()).toHaveValue(secondary.slot);
    expect(screen.getByRole('textbox', { name: 'Session prompt' })).toHaveValue('');
    expect(screen.queryByText('Rayleigh scattering.')).not.toBeInTheDocument();
  });
});

describe('remote sign-in', () => {
  const callback = 'https://console.example/auth/provider/callback?code=fixture&state=example';
  function paste(value: string) {
    fireEvent.click(screen.getByRole('button', { name: /Finish sign-in|Connect with OAuth/ }));
    const field = screen.getByLabelText('Callback URL');
    expect(field).toHaveAttribute('type', 'password');
    expect(field).not.toHaveAttribute('name');
    fireEvent.change(field, { target: { value } });
    fireEvent.click(button('Submit callback URL'));
    expect(field).toHaveValue('');
  }

  it.each([work, groupedWork])(
    'posts once and rechecks the returned account before enabling Session %#',
    async (returned) => {
      const { request } = await openAccount(Response.json({ ...scope, state: 'available' }));
      const delayed = pending();
      request.mockReturnValueOnce(delayed.response).mockResolvedValueOnce(Response.json(returned));
      paste(callback);
      expect(request.mock.calls[1]).toEqual([
        '/auth/provider/callback',
        expect.objectContaining({
          body: callback,
          headers: { 'Content-Type': 'text/plain' },
          method: 'POST',
          mode: 'same-origin',
          credentials: 'same-origin',
          cache: 'no-store',
          redirect: 'error',
        }),
      ]);
      expect(screen.queryByRole('button', { name: 'Send prompt' })).not.toBeInTheDocument();
      await act(async () =>
        delayed.resolve(
          new Response(null, {
            status: 204,
            headers: { Location: '/provider-settings?oauth=returned&slot=work' },
          }),
        ),
      );
      fireEvent.change(await screen.findByRole('textbox', { name: 'Session prompt' }), { target: { value: prompt } });
      expect(button('Send prompt')).toBeEnabled();
      expect(picker()).toHaveValue(secondary.slot);
      if (returned === groupedWork) expect(providerPicker()).toHaveValue('South');
      expect(request).toHaveBeenCalledTimes(3);
      expect(request.mock.calls[2]![0]).toBe('/auth/provider/status');
      expect(Object.fromEntries(request.mock.calls[2]![1]!.body as URLSearchParams)).toEqual({ slot: secondary.slot });
      expect(window.location.search).toBe('');
    },
  );

  it('drops a late callback confirmation after the Console identity changes', async () => {
    const invalidate = mockSessionChange();
    const { request } = await openAccount(Response.json({ ...scope, state: 'pending' }));
    const delayed = pending();
    request.mockReturnValueOnce(delayed.response);
    paste(callback);
    act(invalidate);
    expect(request.mock.calls[1]![1]!.signal?.aborted).toBe(true);
    await act(async () =>
      delayed.resolve(new Response(null, { status: 204, headers: { Location: '/provider-settings?oauth=returned' } })),
    );
    expect(request).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole('button', { name: 'Send prompt' })).not.toBeInTheDocument();
  });

  it('keeps the account pending after a successful handoff until Connections verifies it', async () => {
    const waiting = { ...scope, state: 'pending' };
    const { request } = await openAccount(Response.json(waiting));
    request
      .mockResolvedValueOnce(
        new Response(null, {
          status: 204,
          headers: { Location: '/provider-settings?oauth=returned' },
        }),
      )
      .mockResolvedValueOnce(Response.json(waiting));
    paste(callback);
    expect(await screen.findByText(/Authorization is pending/)).toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(3);
    expect(screen.queryByRole('button', { name: 'Send prompt' })).not.toBeInTheDocument();
  });

  it.each([
    callback.replace('https:', 'http:'),
    callback.replace('console.example', 'other.example'),
    callback.replace('/auth/provider/', '/auth/'),
    callback + '#fragment',
    callback + 'a'.repeat(16_384),
  ])('rejects a mismatched or oversized callback locally %#', async (value) => {
    const { request } = await openAccount(Response.json({ ...scope, state: 'pending' }));
    paste(value);
    expect(await screen.findByRole('alert')).toHaveTextContent(/Could not confirm sign-in/);
    expect(request).toHaveBeenCalledTimes(1);
  });

  it.each([
    new Response(null, { status: 204 }),
    new Response(null, {
      status: 204,
      headers: { Location: 'https://other.example/provider-settings?oauth=returned' },
    }),
    new Response(null, {
      status: 204,
      headers: { Location: '/provider-settings?oauth=returned&slot=work&slot=default' },
    }),
    failure(400, 'invalid_argument'),
  ])('does not navigate or retry on an unconfirmed callback %#', async (reply) => {
    const { request } = await openAccount(Response.json({ ...scope, state: 'pending' }));
    request.mockResolvedValueOnce(reply);
    paste(callback);
    expect(await screen.findByRole('alert')).toHaveTextContent(/Could not confirm sign-in/);
    expect(request).toHaveBeenCalledTimes(2);
    expect(document.body.textContent).not.toContain('private upstream');
    expect(document.body.textContent).not.toContain(callback);
    expect(window.location.search).toBe('');
  });
});

describe('browser sign-in dialog', () => {
  const available = { ...south, authorizationOrigin: 'https://identity.example.org' };

  it('displays the approved origin and waits for a verified account even after closing the dialog', async () => {
    const { request } = await openAccount(Response.json({ ...available, slot: 'default' }));
    const form = await consentForm();
    expect(screen.getByRole('dialog', { name: 'North OAuth' })).toBeVisible();
    expect(screen.getByText(available.authorizationOrigin)).toBeVisible();
    expect(request.mock.calls[0]![1]?.headers).toEqual({ Accept: 'application/json' });
    expect(request).toHaveBeenCalledTimes(1);
    request
      .mockResolvedValueOnce(Response.json({ ...available, slot: 'default', state: 'pending' }))
      .mockResolvedValueOnce(Response.json(groupedHome));
    vi.useFakeTimers();
    expect(fireEvent.submit(form)).toBe(true);
    expect(form.isConnected).toBe(true);
    expect(screen.getByText(/Waiting for authentication/)).toBeVisible();
    const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(true);
    fireEvent(document, new Event('visibilitychange'));
    hidden.mockReturnValue(false);
    fireEvent(document, new Event('visibilitychange'));
    fireEvent.click(button('Close'));
    await act(() => vi.advanceTimersByTimeAsync(3000));
    expect(screen.queryByRole('textbox', { name: 'Session prompt' })).not.toBeInTheDocument();
    await act(() => vi.advanceTimersByTimeAsync(3000));
    expect(screen.getByRole('textbox', { name: 'Session prompt' })).toBeVisible();
    await act(() => vi.advanceTimersByTimeAsync(6000));
    expect(request).toHaveBeenCalledTimes(3);
  });

  it('aborts a pending poll on identity change', async () => {
    const invalidate = mockSessionChange();
    const { request } = await openAccount(Response.json({ ...scope, state: 'available' }));
    const form = await consentForm();
    const delayed = pending();
    request.mockReturnValueOnce(delayed.response);
    vi.useFakeTimers();
    fireEvent.submit(form);
    await act(() => vi.advanceTimersByTimeAsync(3000));
    expect(request).toHaveBeenCalledTimes(2);
    act(invalidate);
    expect(request.mock.calls[1]![1]!.signal?.aborted).toBe(true);
    await act(async () => delayed.resolve(Response.json(active)));
    expect(screen.queryByRole('textbox', { name: 'Session prompt' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Finish sign-in' })).not.toBeInTheDocument();
  });

  it.each(['http://example.org', 'https://identity.example.org/authorize?state=hidden', 'https://user@example.org'])(
    'does not display untrusted sign-in metadata %#',
    async (authorizationOrigin) => {
      await openAccount(Response.json({ ...scope, state: 'available', authorizationOrigin }));
      expect(await screen.findByRole('alert')).toHaveTextContent(/Could not check/);
      expect(screen.queryByText(authorizationOrigin)).not.toBeInTheDocument();
    },
  );
});
