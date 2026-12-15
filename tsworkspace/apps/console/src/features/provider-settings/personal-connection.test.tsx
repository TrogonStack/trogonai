import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { RunSessionTurnRequestSchema, RunSessionTurnResponseSchema } from '@trogonai/proto';
import { afterEach, describe, expect, it, vi } from 'vitest';

import ProviderSettings from './provider-settings';
import { failure, mockSessionChange, pending, setup } from './test-support';

const scope = { label: 'Personal provider', project: 'personal-project' };
const binding = { connectionId: 'personal-connection', revision: '9007199254740993' };
const active = { ...scope, ...binding, state: 'active' };
const prompt = 'Why is the sky blue?';
const button = (name: string) => screen.getByRole('button', { name });

function answer(init: RequestInit) {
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
      model: 'provider/model',
      text: 'Rayleigh scattering.',
    }),
  );
  return new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } });
}

async function openAccount(reply: Response = Response.json(active)) {
  const context = setup('bedrock');
  context.request.mockResolvedValueOnce(reply);
  await context.user.click(button('Check personal account'));
  return context;
}

async function send({ user }: ReturnType<typeof setup>) {
  fireEvent.change(await screen.findByRole('textbox', { name: 'Session prompt' }), { target: { value: prompt } });
  await user.click(button('Send prompt'));
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  window.history.replaceState(null, '', '/provider-settings');
});

describe('personal provider OAuth', () => {
  it('keeps project settings out of status and the same-origin consent form', async () => {
    const { user, request, project } = setup('bedrock');
    fireEvent.change(project, { target: { value: 'different-project' } });
    expect(request).not.toHaveBeenCalled();
    request.mockResolvedValueOnce(Response.json({ ...scope, state: 'available' }));
    await user.click(button('Check personal account'));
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
    const form = (await screen.findByRole('button', { name: 'Connect with OAuth' })).closest('form')!;
    expect(form).toHaveAttribute('action', '/auth/provider/connect');
    expect(form).toHaveAttribute('method', 'post');
    expect(Array.from(new FormData(form))).toEqual([]);
    expect(request).toHaveBeenCalledTimes(1);
    await user.click(button('Back to project credentials'));
    expect(screen.getByRole('textbox', { name: 'Project ID' })).toHaveValue('');
  });

  it('rereads status after the OAuth redirect and sends one authorized Session turn under the checked revision', async () => {
    window.history.replaceState(null, '', '/provider-settings?oauth=returned');
    const request = vi.fn<typeof fetch>().mockResolvedValueOnce(Response.json(active));
    vi.stubGlobal('fetch', request);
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
    const form = (await screen.findByRole('button', { name: 'Reconnect with OAuth' })).closest('form')!;
    expect(form).toHaveAttribute('method', 'post');
    expect(form).toHaveAttribute('action', '/auth/provider/reconnect');
    expect(Object.fromEntries(new FormData(form))).toEqual(binding);
    expect(screen.queryByRole('textbox', { name: 'Session prompt' })).not.toBeInTheDocument();
  });

  it('waits for explicit recheck while authorization is pending', async () => {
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
    expect(screen.queryByRole('button', { name: /Check personal account|Send prompt/ })).not.toBeInTheDocument();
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
    const { request, user } = setup('bedrock');
    const delayed = pending();
    request.mockReturnValueOnce(delayed.response);
    await user.click(button('Check personal account'));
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
