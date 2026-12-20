import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { act, fireEvent, screen } from '@testing-library/react';
import {
  RegisterConnectionRequestSchema,
  RegisterConnectionResponseSchema,
  type RegisterConnectionResponse,
} from '@trogonai/proto';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { failure, first, mockSessionChange, pending, second, setup, statusReply, success } from './test-support';

const registerPath =
  '/trogonai.model_access.provider_management.v1alpha1.ProviderRegistrationService/RegisterConnection';
const servedModel = 'gpt-4.1-2025-04-14';
const revision = 9007199254740993n;

function receipt(init?: RequestInit, overrides: Partial<RegisterConnectionResponse> = {}) {
  const { parentNodeId, connectionId, commandId, servedModel } = fromBinary(
    RegisterConnectionRequestSchema,
    init?.body as Uint8Array,
  );
  const body = toBinary(
    RegisterConnectionResponseSchema,
    create(RegisterConnectionResponseSchema, {
      parentNodeId,
      connectionId,
      commandId,
      servedModel,
      bindingId: 'binding-a',
      revision,
      ...overrides,
    }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

async function registrationForm() {
  const context = await setup();
  context.request.mockResolvedValueOnce(success(first, second));
  await context.search(' project-a ');
  await screen.findByText(second);
  const connection = screen.getByRole('textbox', { name: 'Connection ID' });
  const model = screen.getByRole('textbox', { name: 'Dated OpenAI model' });
  const submit = screen.getByRole('button', { name: 'Register connection' });
  const choose = () => context.user.click(screen.getByRole('radio', { name: second }));
  const enterModel = (value: string) => fireEvent.change(model, { target: { value } });
  fireEvent.change(connection, { target: { value: 'connection-a' } });
  enterModel(servedModel);
  return { ...context, connection, model, submit, choose, enterModel };
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('authenticated registration', () => {
  it('registers the chosen eligible credential only on submit and shows a historical receipt until a fresh check', async () => {
    const { user, request, submit, choose } = await registrationForm();
    expect(submit).toBeDisabled();
    await choose();
    expect(submit).toBeEnabled();
    expect(request).toHaveBeenCalledTimes(1);
    request.mockImplementationOnce(async (_, init) => receipt(init)).mockResolvedValueOnce(statusReply());
    await user.click(submit);
    expect(await screen.findByText('Pending')).toBeInTheDocument();
    expect(screen.getByText('binding-a')).toBeInTheDocument();
    expect(screen.getByText(revision.toString())).toBeInTheDocument();
    expect(screen.getByText(/Check the connection for its current status/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Validate connection|Activate connection/ })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Revoke connection' })).not.toBeInTheDocument();
    expect(screen.queryByText(second)).not.toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(2);
    const [url, init] = request.mock.calls[1]!;
    expect(url).toBe(window.location.origin + registerPath);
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
    const command = fromBinary(RegisterConnectionRequestSchema, init?.body as Uint8Array);
    expect(command.commandId).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    expect(command).toEqual(
      create(RegisterConnectionRequestSchema, {
        parentNodeId: 'project-a',
        connectionId: 'connection-a',
        secretRef: second,
        servedModel,
        commandId: command.commandId,
      }),
    );
    await user.click(screen.getByRole('button', { name: 'Check connection' }));
    expect(await screen.findByText('Active')).toBeInTheDocument();
    expect(screen.queryByText('Pending')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Revoke connection' })).toBeInTheDocument();
  });

  it('requires secure command ID generation and never submits a fallback command', async () => {
    const { request, user, submit, choose } = await registrationForm();
    await choose();
    vi.stubGlobal('crypto', {});
    await user.click(submit);
    expect(await screen.findByRole('alert')).toHaveTextContent('secure browser connection');
    expect(request).toHaveBeenCalledTimes(1);
  });

  it('forgets an unconfirmed registration when a different tab changes the session', async () => {
    const invalidate = mockSessionChange();
    const { request, user, submit, choose, connection, project } = await registrationForm();
    await choose();
    request.mockResolvedValueOnce(failure(503, 'unavailable'));
    await user.click(submit);
    await screen.findByRole('button', { name: 'Retry registration' });
    act(invalidate);
    expect(connection).toHaveValue('');
    expect(project).toHaveValue('');
    expect(screen.queryByRole('button', { name: 'Retry registration' })).not.toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(2);
  });

  it('requires a valid connection and exact dated model within 256 bytes', async () => {
    const { request, choose, enterModel, submit, model, connection } = await registrationForm();
    await choose();
    for (const value of [
      '',
      'gpt-4.1',
      'gpt-4.1-2025-02-29',
      'm-0000-01-01',
      'm-2024-04-31',
      'm-1900-02-29',
      'm-2026-13-01',
      ' ' + servedModel,
      servedModel + '\n',
      'm'.repeat(246) + '-2000-02-29',
    ]) {
      enterModel(value);
      expect(submit).toBeDisabled();
      fireEvent.submit(model.closest('form')!);
    }
    enterModel('m'.repeat(245) + '-2000-02-29');
    expect(submit).toBeEnabled();
    for (const value of ['', 'bad.id', 'a*', 'é'.repeat(129)]) {
      fireEvent.change(connection, { target: { value } });
      expect(submit).toBeDisabled();
      fireEvent.submit(model.closest('form')!);
    }
    expect(request).toHaveBeenCalledTimes(1);
  });

  it('requires a fresh selection on every search and hides registration for an empty directory', async () => {
    const { request, user, choose } = await registrationForm();
    await choose();
    request.mockResolvedValueOnce(success(second)).mockResolvedValueOnce(success());
    await user.click(screen.getByRole('button', { name: 'Find credentials' }));
    expect(await screen.findByRole('radio', { name: second })).not.toBeChecked();
    expect(screen.getByRole('textbox', { name: 'Dated OpenAI model' })).toHaveValue('');
    await user.click(screen.getByRole('button', { name: 'Find credentials' }));
    await screen.findByText(/No OpenAI credentials/);
    expect(screen.queryByRole('button', { name: 'Register connection' })).not.toBeInTheDocument();
  });

  it.each([
    'network',
    'timeout',
    { commandId: 'other' },
    { parentNodeId: 'other' },
    { connectionId: 'other' },
    { servedModel: 'other-2025-01-01' },
    { revision: 0n },
    { bindingId: '' },
    { bindingId: 'binding.*' },
    { bindingId: 'é'.repeat(129) },
  ] as const)('offers only explicit identical retries for unconfirmed registration %o', async (reason) => {
    const { request, user, choose, submit } = await registrationForm();
    await choose();
    if (reason === 'network') request.mockRejectedValueOnce(new Error('private upstream detail'));
    else if (reason === 'timeout') request.mockResolvedValueOnce(failure(504, 'deadline_exceeded'));
    else request.mockImplementationOnce(async (_, init) => receipt(init, reason));
    request.mockImplementationOnce(async (_, init) => receipt(init));
    await user.click(submit);
    expect(await screen.findByRole('alert')).toHaveTextContent('Registration could not be confirmed');
    expect(screen.queryByText('Pending')).not.toBeInTheDocument();
    expect(screen.queryByText(/private upstream/)).not.toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(2);
    await user.click(screen.getByRole('button', { name: 'Retry registration' }));
    expect(await screen.findByText('Pending')).toBeInTheDocument();
    expect(request.mock.calls[2]?.[1]?.body).toEqual(request.mock.calls[1]?.[1]?.body);
    expect(screen.queryByRole('button', { name: 'Revoke connection' })).not.toBeInTheDocument();
  });

  it.each([
    [403, 'permission_denied'],
    [409, 'already_exists'],
    [400, 'failed_precondition'],
    [404, 'not_found'],
    [401, 'unauthenticated'],
  ] as const)('drops the selection and retry after rejection %s', async (status, code) => {
    const { request, user, choose, submit } = await registrationForm();
    await choose();
    request.mockResolvedValueOnce(failure(status, code));
    await user.click(submit);
    if (status === 401) await screen.findByText(/Sign in to view/);
    else expect(await screen.findByRole('alert')).toHaveTextContent(/permission|already exists|approved/);
    expect(screen.queryByText(/private upstream/)).not.toBeInTheDocument();
    expect(screen.queryByText(second)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Retry registration|Register connection/ })).not.toBeInTheDocument();
  });

  it.each(['connection', 'project', 'logout', 'pagehide', 'account'])(
    'drops stale receipts after %s change',
    async (change) => {
      const { request, user, choose, submit, connection, project } = await registrationForm();
      await choose();
      const delayed = pending();
      request.mockReturnValueOnce(delayed.response);
      await user.click(submit);
      expect(screen.getByRole('button', { name: 'Check connection' })).toBeDisabled();
      if (change === 'project') await user.type(project, 'b');
      if (change === 'connection') await user.type(connection, 'b');
      if (change === 'logout') {
        request.mockResolvedValueOnce(new Response(null, { status: 204 }));
        await user.click(screen.getByRole('button', { name: 'Sign out' }));
      }
      if (change === 'pagehide')
        act(() => {
          window.dispatchEvent(new PageTransitionEvent('pagehide'));
        });
      if (change === 'account')
        fireEvent.submit(screen.getByRole('button', { name: 'Switch account' }).closest('form')!);
      expect(request.mock.calls[1]?.[1]?.signal?.aborted).toBe(true);
      await act(async () => delayed.resolve(receipt(request.mock.calls[1]?.[1])));
      expect(screen.queryByText('Pending')).not.toBeInTheDocument();
      expect(screen.queryByRole('button', { name: /Retry registration|Register connection/ })).not.toBeInTheDocument();
    },
  );
});
