import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { act, fireEvent, screen } from '@testing-library/react';
import {
  ActivateConnectionRequestSchema,
  ActivateConnectionResponseSchema,
  ProviderConnectionLifecycle,
  ValidateConnectionRequestSchema,
  ValidateConnectionResponseSchema,
} from '@trogonai/proto';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { failure, mockSessionChange, pending, setup, statusReply } from './test-support';

const parentNodeId = 'project-a';
const connectionId = 'connection-a';
const expectedRevision = 9007199254740993n;
const validationId = 'ac91'.repeat(16);
const serviceBase = '/trogonai.model_access.provider_management.v1alpha1.';
const scope = { parentNodeId, connectionId, expectedRevision };

type Step = 'validation' | 'activation';
type Echo = Partial<{
  parentNodeId: string;
  connectionId: string;
  commandId: string;
  revision: bigint;
  validationId: string;
}>;

function reply(step: Step, init?: RequestInit, changes: Echo = {}) {
  const bytes = init?.body as Uint8Array;
  const command =
    step === 'validation'
      ? fromBinary(ValidateConnectionRequestSchema, bytes)
      : fromBinary(ActivateConnectionRequestSchema, bytes);
  const fields = {
    parentNodeId: command.parentNodeId,
    connectionId: command.connectionId,
    commandId: command.commandId,
    revision: step === 'validation' ? expectedRevision : expectedRevision + 2n,
    validationId,
    ...changes,
  };
  const body =
    step === 'validation'
      ? toBinary(ValidateConnectionResponseSchema, create(ValidateConnectionResponseSchema, fields))
      : toBinary(ActivateConnectionResponseSchema, create(ActivateConnectionResponseSchema, fields));
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

async function checked(lifecycle = ProviderConnectionLifecycle.PENDING) {
  const context = await setup();
  const connection = screen.getByRole('textbox', { name: 'Connection ID' });
  const check = screen.getByRole('button', { name: 'Check connection' });
  fireEvent.change(context.project, { target: { value: ' project-a ' } });
  fireEvent.change(connection, { target: { value: connectionId } });
  context.request.mockResolvedValueOnce(statusReply({ lifecycle, revision: expectedRevision }));
  await context.user.click(check);
  await screen.findByText(expectedRevision.toString());
  return { ...context, connection, check };
}

async function beforeStep(step: Step) {
  const context = await checked();
  const validate = screen.getByRole('button', { name: 'Validate connection' });
  if (step === 'validation') return { ...context, submit: validate };
  context.request.mockImplementationOnce(async (_, init) => reply('validation', init));
  await context.user.click(validate);
  return { ...context, submit: await screen.findByRole('button', { name: 'Activate connection' }) };
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('provider connection validation and activation', () => {
  it('requires separate explicit actions, uses the pending revision and keeps the receipt out of the page', async () => {
    const { request, user, check, submit } = await beforeStep('validation');
    expect(submit).toHaveAccessibleDescription(/one short request to the connection’s provider.*may incur a charge/i);
    expect(screen.queryByRole('button', { name: 'Activate connection' })).not.toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(1);
    request
      .mockImplementationOnce(async (_, init) => reply('validation', init))
      .mockImplementationOnce(async (_, init) => reply('activation', init))
      .mockResolvedValueOnce(statusReply({ lifecycle: ProviderConnectionLifecycle.REVOKED }));
    await user.click(submit);
    const activate = await screen.findByRole('button', { name: 'Activate connection' });
    expect(activate).toHaveAccessibleDescription(/60 seconds/);
    expect(document.body.innerHTML).not.toContain(validationId);
    expect(request).toHaveBeenCalledTimes(2);
    await user.click(activate);
    expect(await screen.findByText('Active')).toBeInTheDocument();
    expect(screen.getByText((expectedRevision + 2n).toString())).toBeInTheDocument();
    expect(screen.getByText(/Check the connection for its current status/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Revoke connection' })).not.toBeInTheDocument();
    expect(document.body.innerHTML).not.toContain(validationId);
    expect(request).toHaveBeenCalledTimes(3);
    const [validateUrl, validateInit] = request.mock.calls[1]!;
    const [activateUrl, activateInit] = request.mock.calls[2]!;
    expect(validateUrl).toBe(window.location.origin + serviceBase + 'ProviderValidationService/ValidateConnection');
    expect(activateUrl).toBe(window.location.origin + serviceBase + 'ProviderActivationService/ActivateConnection');
    for (const init of [validateInit, activateInit]) {
      expect(init).toMatchObject({
        method: 'POST',
        credentials: 'same-origin',
        mode: 'same-origin',
        redirect: 'error',
        cache: 'no-store',
      });
      const headers = new Headers(init?.headers);
      expect(headers.get('content-type')).toBe('application/proto');
      expect(headers.get('connect-timeout-ms')).toBe('45000');
      expect(headers.has('authorization')).toBe(false);
    }
    const validation = fromBinary(ValidateConnectionRequestSchema, validateInit?.body as Uint8Array);
    const activation = fromBinary(ActivateConnectionRequestSchema, activateInit?.body as Uint8Array);
    for (const command of [validation, activation]) {
      expect(command.commandId).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    }
    expect(activation.commandId).not.toBe(validation.commandId);
    expect(validation).toEqual(create(ValidateConnectionRequestSchema, { ...scope, commandId: validation.commandId }));
    expect(activation).toEqual(
      create(ActivateConnectionRequestSchema, { ...scope, commandId: activation.commandId, validationId }),
    );
    await user.click(check);
    expect(await screen.findByText('Revoked')).toBeInTheDocument();
    expect(screen.queryByText('Active')).not.toBeInTheDocument();
  });

  it.each([ProviderConnectionLifecycle.ACTIVE, ProviderConnectionLifecycle.REVOKED])(
    'never offers a validation probe or activation for lifecycle %s',
    async (lifecycle) => {
      const { request } = await checked(lifecycle);
      expect(screen.queryByRole('button', { name: /Validate connection|Activate connection/ })).not.toBeInTheDocument();
      expect(request).toHaveBeenCalledTimes(1);
    },
  );

  it('discards a validation receipt if the pending status is refreshed', async () => {
    const { request, user, check } = await beforeStep('activation');
    request.mockResolvedValueOnce(
      statusReply({ lifecycle: ProviderConnectionLifecycle.PENDING, revision: expectedRevision + 1n }),
    );
    await user.click(check);
    await screen.findByText((expectedRevision + 1n).toString());
    expect(screen.queryByRole('button', { name: 'Activate connection' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Validate connection' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Revoke connection' })).toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(3);
  });

  describe.each(['validation', 'activation'] as const)('%s', (step) => {
    it('refuses to create a command without secure UUID support', async () => {
      const { user, request, submit } = await beforeStep(step);
      const count = request.mock.calls.length;
      vi.stubGlobal('crypto', {});
      await user.click(submit);
      expect(await screen.findByRole('alert')).toHaveTextContent('secure browser connection');
      expect(request).toHaveBeenCalledTimes(count);
    });

    it('drops an uncertain command on account change before retry', async () => {
      const invalidate = mockSessionChange();
      const { user, request, submit } = await beforeStep(step);
      request.mockResolvedValueOnce(failure(503, 'unavailable'));
      await user.click(submit);
      await screen.findByRole('button', { name: 'Retry ' + step });
      act(invalidate);
      expect(
        screen.queryByRole('button', { name: /Validate connection|Activate connection|Retry/ }),
      ).not.toBeInTheDocument();
    });

    it.each([
      'network',
      'timeout',
      { parentNodeId: 'other' },
      { connectionId: 'other' },
      { commandId: 'other' },
      { revision: step === 'validation' ? expectedRevision + 1n : expectedRevision },
      { revision: expectedRevision - 1n },
      { validationId: 'A'.repeat(64) },
      { validationId: 'a'.repeat(63) },
      ...(step === 'activation' ? [{ validationId: 'a'.repeat(64) }] : []),
    ] as const)('only retries the identical command after an uncertain outcome %o', async (changes) => {
      const { user, request, submit } = await beforeStep(step);
      const index = request.mock.calls.length;
      if (changes === 'network') request.mockRejectedValueOnce(new Error('private upstream detail'));
      else if (changes === 'timeout') request.mockResolvedValueOnce(failure(504, 'deadline_exceeded'));
      else request.mockImplementationOnce(async (_, init) => reply(step, init, changes));
      request.mockImplementationOnce(async (_, init) => reply(step, init));
      await user.click(submit);
      expect(await screen.findByRole('alert')).toHaveTextContent('could not be confirmed');
      expect(request).toHaveBeenCalledTimes(index + 1);
      expect(screen.queryByText(/private upstream/)).not.toBeInTheDocument();
      expect(screen.queryByText('Active')).not.toBeInTheDocument();
      expect(screen.queryByRole('button', { name: /Validate connection|Activate connection/ })).not.toBeInTheDocument();
      await user.click(screen.getByRole('button', { name: 'Retry ' + step }));
      if (step === 'validation') await screen.findByRole('button', { name: 'Activate connection' });
      else await screen.findByText('Active');
      expect(request).toHaveBeenCalledTimes(index + 2);
      expect(request.mock.calls[index + 1]?.[1]?.body).toEqual(request.mock.calls[index]?.[1]?.body);
    });

    it.each([
      [403, 'permission_denied'],
      [409, 'aborted'],
      [400, 'failed_precondition'],
      [401, 'unauthenticated'],
    ] as const)('requires fresh status after denial, expiry or conflict %s', async (status, code) => {
      const { request, user, submit } = await beforeStep(step);
      request.mockResolvedValueOnce(failure(status, code));
      await user.click(submit);
      if (status === 401) await screen.findByText(/Sign in to view/);
      else expect(await screen.findByRole('alert')).toHaveTextContent(/Check the connection again/);
      expect(screen.queryByText(/private upstream/)).not.toBeInTheDocument();
      expect(
        screen.queryByRole('button', { name: /Validate connection|Activate connection|Retry/ }),
      ).not.toBeInTheDocument();
    });

    it.each(['connection', 'project', 'logout', 'pagehide', 'account'])(
      'ignores late replies after %s changes',
      async (change) => {
        const invalidate = mockSessionChange();
        const { request, user, submit, project, connection, check } = await beforeStep(step);
        const delayed = pending();
        const index = request.mock.calls.length;
        request.mockReturnValueOnce(delayed.response);
        await user.click(submit);
        expect(check).toBeDisabled();
        expect(submit).not.toBeInTheDocument();
        const init = request.mock.calls[index]?.[1];
        if (change === 'connection') await user.type(connection, 'b');
        if (change === 'project') await user.type(project, 'b');
        if (change === 'account') act(invalidate);
        if (change === 'pagehide')
          act(() => {
            window.dispatchEvent(new PageTransitionEvent('pagehide'));
          });
        if (change === 'logout') {
          request.mockResolvedValueOnce(new Response(null, { status: 204 }));
          await user.click(screen.getByRole('button', { name: 'Sign out' }));
        }
        expect(init?.signal?.aborted).toBe(true);
        await act(async () => delayed.resolve(reply(step, init)));
        expect(screen.queryByText('Active')).not.toBeInTheDocument();
        expect(
          screen.queryByRole('button', { name: /Validate connection|Activate connection|Retry/ }),
        ).not.toBeInTheDocument();
      },
    );
  });
});
