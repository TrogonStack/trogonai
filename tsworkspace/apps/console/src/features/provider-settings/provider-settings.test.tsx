import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {
  EnrollApprovedCredentialRequestSchema,
  EnrollApprovedCredentialResponseSchema,
  GetConnectionStatusRequestSchema,
  GetConnectionStatusResponseSchema,
  ListEligibleCredentialsRequestSchema,
  ListEligibleCredentialsResponseSchema,
  ProviderConnectionLifecycle,
  RevokeConnectionRequestSchema,
  RevokeConnectionResponseSchema,
  type GetConnectionStatusResponse,
  type RevokeConnectionResponse,
} from '@trogonai/proto';
import { afterEach, describe, expect, it, vi } from 'vitest';

import ProviderSettings from './provider-settings';

const first = 'a'.repeat(43);
const second = 'b'.repeat(43);
const listPath =
  '/trogonai.model_access.provider_management.v1alpha1.ProviderCredentialService/ListEligibleCredentials';
const enrollPath =
  '/trogonai.model_access.provider_management.v1alpha1.ProviderEnrollmentService/EnrollApprovedCredential';
const statusPath =
  '/trogonai.model_access.provider_management.v1alpha1.ProviderConnectionStatusService/GetConnectionStatus';
const revokePath = '/trogonai.model_access.provider_management.v1alpha1.ProviderRevocationService/RevokeConnection';
const checkedRevision = 9007199254740993n;

function revocationReply(init?: RequestInit, overrides: Partial<RevokeConnectionResponse> = {}) {
  const { parentNodeId, connectionId, commandId } = fromBinary(RevokeConnectionRequestSchema, init?.body as Uint8Array);
  const body = toBinary(
    RevokeConnectionResponseSchema,
    create(RevokeConnectionResponseSchema, {
      parentNodeId,
      connectionId,
      commandId,
      revision: checkedRevision + 2n,
      ...overrides,
    }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

function statusReply(overrides: Partial<GetConnectionStatusResponse> = {}) {
  const body = toBinary(
    GetConnectionStatusResponseSchema,
    create(GetConnectionStatusResponseSchema, {
      parentNodeId: 'project-a',
      connectionId: 'connection-a',
      lifecycle: ProviderConnectionLifecycle.ACTIVE,
      revision: 18446744073709551615n,
      ...overrides,
    }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

function confirmed(secretRef: string) {
  const body = toBinary(
    EnrollApprovedCredentialResponseSchema,
    create(EnrollApprovedCredentialResponseSchema, { secretRef }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

function success(...secretRefs: string[]) {
  const body = toBinary(
    ListEligibleCredentialsResponseSchema,
    create(ListEligibleCredentialsResponseSchema, { secretRefs }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

function failure(status: number, code: string) {
  return Response.json({ code, message: 'private upstream detail' }, { status });
}

function setup() {
  const user = userEvent.setup();
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  render(<ProviderSettings />);
  const project = screen.getByRole('textbox', { name: 'Project ID' });
  const search = async (value = 'project-a') => {
    await user.clear(project);
    await user.type(project, value);
    await user.click(screen.getByRole('button', { name: 'Find credentials' }));
  };
  return { user, request, project, search };
}

function enrollmentForm() {
  const input = screen.getByRole('textbox', { name: 'Approved custody reference' });
  const submit = screen.getByRole('button', { name: 'Enroll credential' });
  const enter = (value: string) => fireEvent.change(input, { target: { value } });
  return { input, submit, enter };
}

function statusForm() {
  const context = setup();
  const input = screen.getByRole('textbox', { name: 'Connection ID' });
  const submit = screen.getByRole('button', { name: 'Check connection' });
  const enter = (value: string) => fireEvent.change(input, { target: { value } });
  fireEvent.change(context.project, { target: { value: ' project-a ' } });
  enter('connection-a');
  return { ...context, input, submit, enter };
}

async function beginRevocation(lifecycle = ProviderConnectionLifecycle.ACTIVE) {
  const context = statusForm();
  context.request.mockResolvedValueOnce(statusReply({ lifecycle, revision: checkedRevision }));
  await context.user.click(context.submit);
  await context.user.click(await screen.findByRole('button', { name: 'Revoke connection' }));
  const confirm = screen.getByRole('button', { name: 'Confirm revocation' });
  return { ...context, confirm };
}

function pending() {
  let resolve!: (response: Response) => void;
  const response = new Promise<Response>((complete) => {
    resolve = complete;
  });
  return { response, resolve };
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  window.history.replaceState(null, '', '/');
});

describe('connection revocation', () => {
  it('does not offer revocation until status is checked or on a revoked connection', async () => {
    const { user, request, submit } = statusForm();
    expect(screen.queryByRole('button', { name: 'Revoke connection' })).not.toBeInTheDocument();
    request.mockResolvedValueOnce(statusReply({ lifecycle: ProviderConnectionLifecycle.REVOKED }));
    await user.click(submit);
    await screen.findByText('Revoked');
    expect(screen.queryByRole('button', { name: 'Revoke connection' })).not.toBeInTheDocument();
  });

  it('allows cancellation after reviewing the scope, revision and permanence without writing', async () => {
    const { user, request, confirm } = await beginRevocation();
    const review = screen.getByRole('group', { name: 'Confirm revocation' });
    expect(review).toHaveTextContent('project-a');
    expect(review).toHaveTextContent('connection-a');
    expect(review).toHaveTextContent(checkedRevision.toString());
    expect(review).toHaveTextContent(/permanent/i);
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(confirm).not.toBeInTheDocument();
    expect(screen.getByText('Active')).toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(1);
  });

  it('drops an unsubmitted confirmation after editing the connection ID', async () => {
    const { enter, request, confirm } = await beginRevocation();
    enter('connection-b');
    enter('connection-a');
    expect(confirm).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Revoke connection' })).not.toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(1);
  });

  it('does not send a revocation when secure UUID generation is unavailable', async () => {
    const { user, request, confirm } = await beginRevocation();
    vi.stubGlobal('crypto', {});
    await user.click(confirm);
    expect(await screen.findByRole('alert')).toHaveTextContent('secure browser connection');
    expect(request).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('button', { name: /revok|revocation/i })).not.toBeInTheDocument();
  });

  it.each([ProviderConnectionLifecycle.ACTIVE, ProviderConnectionLifecycle.PENDING])(
    'revokes lifecycle %s only after confirmation',
    async (lifecycle) => {
      const { user, request, confirm } = await beginRevocation(lifecycle);
      expect(request).toHaveBeenCalledTimes(1);
      request.mockImplementationOnce(async (_, init) => revocationReply(init));
      await user.click(confirm);
      expect(await screen.findByText('Revoked')).toBeInTheDocument();
      expect(screen.getByText((checkedRevision + 2n).toString())).toBeInTheDocument();
      expect(screen.queryByRole('button', { name: 'Revoke connection' })).not.toBeInTheDocument();
      const [url, init] = request.mock.calls[1]!;
      expect(url).toBe(window.location.origin + revokePath);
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
      const command = fromBinary(RevokeConnectionRequestSchema, init?.body as Uint8Array);
      expect(command.commandId).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
      expect(command).toEqual(
        create(RevokeConnectionRequestSchema, {
          parentNodeId: 'project-a',
          connectionId: 'connection-a',
          expectedRevision: checkedRevision,
          commandId: command.commandId,
        }),
      );
    },
  );

  it.each([
    'network',
    'timeout',
    { parentNodeId: 'other' },
    { connectionId: 'other' },
    { commandId: 'other' },
    { revision: checkedRevision },
    { revision: checkedRevision - 1n },
  ] as const)('retries only the same confirmed intent after an unconfirmed write %o', async (reason) => {
    const { user, request, confirm } = await beginRevocation();
    if (reason === 'network') request.mockRejectedValueOnce(new Error('private upstream detail'));
    else if (reason === 'timeout') request.mockResolvedValueOnce(failure(504, 'deadline_exceeded'));
    else request.mockImplementationOnce(async (_, init) => revocationReply(init, reason));
    request.mockImplementationOnce(async (_, init) => revocationReply(init));
    await user.click(confirm);
    expect(await screen.findByRole('alert')).toHaveTextContent('Revocation could not be confirmed');
    expect(screen.queryByText('Revoked')).not.toBeInTheDocument();
    expect(screen.queryByText('Active')).not.toBeInTheDocument();
    expect(screen.queryByText(/private upstream/)).not.toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(2);
    await user.click(screen.getByRole('button', { name: 'Retry revocation' }));
    expect(await screen.findByText('Revoked')).toBeInTheDocument();
    expect(request.mock.calls[2]?.[1]?.body).toEqual(request.mock.calls[1]?.[1]?.body);
  });

  it.each([
    [403, 'permission_denied'],
    [409, 'aborted'],
    [400, 'failed_precondition'],
    [404, 'not_found'],
  ] as const)('requires a new status check and new confirmation after %s', async (status, code) => {
    const { user, request, submit, confirm } = await beginRevocation();
    request
      .mockResolvedValueOnce(failure(status, code))
      .mockResolvedValueOnce(statusReply({ revision: checkedRevision + 1n }))
      .mockImplementationOnce(async (_, init) => revocationReply(init));
    await user.click(confirm);
    expect(await screen.findByRole('alert')).toHaveTextContent('Check the connection again');
    expect(screen.queryByText(/private upstream/)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /revok|revocation/i })).not.toBeInTheDocument();
    await user.click(submit);
    await user.click(await screen.findByRole('button', { name: 'Revoke connection' }));
    await user.click(screen.getByRole('button', { name: 'Confirm revocation' }));
    await screen.findByText('Revoked');
    const original = fromBinary(RevokeConnectionRequestSchema, request.mock.calls[1]?.[1]?.body as Uint8Array);
    const fresh = fromBinary(RevokeConnectionRequestSchema, request.mock.calls[3]?.[1]?.body as Uint8Array);
    expect(fresh.commandId).not.toEqual(original.commandId);
    expect(fresh.expectedRevision).toBe(checkedRevision + 1n);
  });

  it('requires sign-in after session expiry and drops the retry on connection edits', async () => {
    const { user, request, submit, confirm, enter } = await beginRevocation();
    request
      .mockResolvedValueOnce(failure(503, 'unavailable'))
      .mockResolvedValueOnce(statusReply({ revision: checkedRevision }))
      .mockResolvedValueOnce(failure(401, 'unauthenticated'));
    await user.click(confirm);
    await screen.findByRole('button', { name: 'Retry revocation' });
    enter('connection-b');
    enter('connection-a');
    expect(screen.queryByRole('button', { name: /revok|revocation/i })).not.toBeInTheDocument();
    await user.click(submit);
    await user.click(await screen.findByRole('button', { name: 'Revoke connection' }));
    await user.click(screen.getByRole('button', { name: 'Confirm revocation' }));
    expect(await screen.findByText(/Sign in to view/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /revok|revocation/i })).not.toBeInTheDocument();
  });

  it.each(['project', 'connection', 'logout', 'pagehide', 'account'])(
    'discards an in-flight revocation on %s change',
    async (change) => {
      const { user, request, submit, confirm, project, enter } = await beginRevocation();
      const delayed = pending();
      request.mockReturnValueOnce(delayed.response);
      await user.click(confirm);
      expect(submit).toBeDisabled();
      expect(confirm).not.toBeInTheDocument();
      expect(request).toHaveBeenCalledTimes(2);
      if (change === 'project') await user.type(project, 'b');
      if (change === 'connection') enter('connection-b');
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
      await act(async () => delayed.resolve(revocationReply(request.mock.calls[1]?.[1])));
      expect(screen.queryByText('Revoked')).not.toBeInTheDocument();
      expect(screen.queryByRole('button', { name: /revok|revocation/i })).not.toBeInTheDocument();
    },
  );
});

describe('connection status', () => {
  it.each([
    [ProviderConnectionLifecycle.ACTIVE, 'Active'],
    [ProviderConnectionLifecycle.PENDING, 'Pending'],
    [ProviderConnectionLifecycle.REVOKED, 'Revoked'],
  ] as const)('checks lifecycle %s with exact uint64 revision and project scope', async (lifecycle, label) => {
    const { request, submit, user, enter } = statusForm();
    request.mockResolvedValueOnce(statusReply({ lifecycle }));
    expect(request).not.toHaveBeenCalled();
    await user.click(submit);
    expect(await screen.findByText(label)).toBeInTheDocument();
    expect(screen.getByText('18446744073709551615')).toBeInTheDocument();
    expect(screen.getByText(/Session readiness is checked separately/)).toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(1);
    const [url, init] = request.mock.calls[0]!;
    expect(url).toBe(window.location.origin + statusPath);
    expect(init).toMatchObject({
      method: 'POST',
      credentials: 'same-origin',
      mode: 'same-origin',
      cache: 'no-store',
      redirect: 'error',
    });
    const headers = new Headers(init?.headers);
    expect(headers.get('content-type')).toBe('application/proto');
    expect(headers.has('authorization')).toBe(false);
    expect(fromBinary(GetConnectionStatusRequestSchema, init?.body as Uint8Array)).toEqual(
      create(GetConnectionStatusRequestSchema, { parentNodeId: 'project-a', connectionId: 'connection-a' }),
    );
    enter('connection-b');
    expect(screen.queryByText(label)).not.toBeInTheDocument();
  });

  it('requires a concrete connection ID and limits both identifiers by UTF-8 bytes', () => {
    const { request, project, input, enter, submit } = statusForm();
    for (const value of ['', 'a.b', 'a*', 'a>', ' a', 'a ', 'a\nb', 'a\t', 'a\u0001', 'a\u0085', 'é'.repeat(129)]) {
      enter(value);
      expect(submit).toBeDisabled();
      fireEvent.submit(input.closest('form')!);
    }
    enter('é'.repeat(128));
    expect(submit).toBeEnabled();
    for (const value of ['   ', 'é'.repeat(129), '\ud800']) {
      fireEvent.change(project, { target: { value } });
      enter('connection-a');
      expect(submit).toBeDisabled();
      fireEvent.submit(input.closest('form')!);
    }
    expect(request).not.toHaveBeenCalled();
  });

  it.each([
    { parentNodeId: 'project-b' },
    { connectionId: 'connection-b' },
    { revision: 0n },
    { lifecycle: ProviderConnectionLifecycle.UNSPECIFIED },
    { lifecycle: 99 as ProviderConnectionLifecycle },
  ])('rejects malformed or mismatched status %o', async (fields) => {
    const { request, submit, user } = statusForm();
    request.mockResolvedValueOnce(statusReply(fields));
    await user.click(submit);
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not check the connection');
    expect(screen.queryByText('Active')).not.toBeInTheDocument();
    expect(screen.queryByText('18446744073709551615')).not.toBeInTheDocument();
  });

  it.each([
    [403, 'permission_denied'],
    [404, 'not_found'],
    [503, 'unavailable'],
  ] as const)('clears the previous status and hides upstream details after %s', async (code, reason) => {
    const { request, submit, user } = statusForm();
    request.mockResolvedValueOnce(statusReply()).mockResolvedValueOnce(failure(code, reason));
    await user.click(submit);
    await screen.findByText('Active');
    await user.click(submit);
    expect(await screen.findByRole('alert')).toHaveTextContent(
      code === 503 ? 'Could not check the connection' : 'Connection unavailable for this project',
    );
    expect(screen.queryByText('Active')).not.toBeInTheDocument();
    expect(screen.queryByText(/private upstream/)).not.toBeInTheDocument();
  });

  it('clears connection and enrollment inputs when a status check detects session expiry', async () => {
    const { request, submit, user, search } = statusForm();
    enrollmentForm().enter(first);
    request.mockResolvedValueOnce(failure(401, 'unauthenticated')).mockResolvedValueOnce(success());
    await user.click(submit);
    expect(await screen.findByText(/Sign in to view/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Check connection' })).not.toBeInTheDocument();
    await search();
    await screen.findByText(/No OpenAI credentials/);
    expect(screen.getByRole('textbox', { name: 'Connection ID' })).toHaveValue('');
    expect(enrollmentForm().input).toHaveValue('');
  });

  it.each(['connection', 'project', 'logout', 'pagehide', 'account'])(
    'drops in-flight status on %s change',
    async (change) => {
      const { request, user, submit, enter, project } = statusForm();
      const previous = pending();
      request.mockReturnValueOnce(previous.response);
      await user.click(submit);
      expect(submit).toBeDisabled();
      if (change === 'connection') {
        enter('connection-b');
        request.mockResolvedValueOnce(
          statusReply({ connectionId: 'connection-b', lifecycle: ProviderConnectionLifecycle.REVOKED, revision: 1n }),
        );
        await user.click(submit);
        await screen.findByText('Revoked');
      }
      if (change === 'project') await user.type(project, 'b');
      if (change === 'logout') {
        request.mockResolvedValueOnce(new Response(null, { status: 204 }));
        await user.click(screen.getByRole('button', { name: 'Sign out' }));
      }
      if (change === 'pagehide')
        act(() => {
          window.dispatchEvent(new PageTransitionEvent('pagehide'));
        });
      if (change === 'account') fireEvent.submit(screen.getByRole('button', { name: 'Sign in' }).closest('form')!);
      expect(request.mock.calls[0]?.[1]?.signal?.aborted).toBe(true);
      await act(async () => previous.resolve(statusReply()));
      expect(screen.queryByText('Active')).not.toBeInTheDocument();
      expect(screen.queryByDisplayValue('connection-a')).not.toBeInTheDocument();
      if (change === 'connection') expect(screen.getByText('Revoked')).toBeInTheDocument();
    },
  );
});

describe('authenticated provider settings', () => {
  it('only enrolls on explicit submission, sending the project and exact reference through Connect', async () => {
    const { user, request, search } = setup();
    request
      .mockResolvedValueOnce(success(second))
      .mockResolvedValueOnce(confirmed(first))
      .mockResolvedValueOnce(success(first));
    await search(' project-a ');
    await screen.findByText(second);
    const { input, enter, submit } = enrollmentForm();
    enter(first);
    expect(request).toHaveBeenCalledTimes(1);
    await user.click(submit);
    expect(await screen.findByText(/Enrollment confirmed/)).toBeInTheDocument();
    expect(input).toHaveValue('');
    expect(screen.queryByText(second)).not.toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(2);
    const [url, init] = request.mock.calls[1]!;
    expect(url).toBe(window.location.origin + enrollPath);
    expect(init).toMatchObject({
      method: 'POST',
      credentials: 'same-origin',
      mode: 'same-origin',
      cache: 'no-store',
      redirect: 'error',
    });
    const headers = new Headers(init?.headers);
    expect(headers.get('content-type')).toBe('application/proto');
    expect(headers.get('connect-timeout-ms')).toBe('45000');
    expect(headers.has('authorization')).toBe(false);
    expect(fromBinary(EnrollApprovedCredentialRequestSchema, init?.body as Uint8Array)).toEqual(
      create(EnrollApprovedCredentialRequestSchema, { parentNodeId: 'project-a', secretRef: first }),
    );
    await user.click(screen.getByRole('button', { name: 'Find credentials' }));
    expect(await screen.findByText(first)).toBeInTheDocument();
    expect(request.mock.calls[2]?.[0]).toBe(window.location.origin + listPath);
  });

  it('rejects malformed references without trimming or truncating and enforces the project byte limit', async () => {
    const { request, project, user } = setup();
    await user.type(project, 'project-a');
    const { input, enter, submit } = enrollmentForm();
    for (const value of [' ' + first, first + '\n', first + 'a', first.slice(1), '!' + first.slice(1)]) {
      enter(value);
      expect(input).toHaveAttribute('aria-invalid', 'true');
      expect(submit).toBeDisabled();
      fireEvent.submit(input.closest('form')!);
    }
    fireEvent.change(project, { target: { value: 'é'.repeat(129) } });
    enter(first);
    expect(submit).toBeDisabled();
    fireEvent.submit(input.closest('form')!);
    expect(request).not.toHaveBeenCalled();
  });

  it.each(['mismatch', 'network', 'timeout'])(
    'requires manual retry after %s with the same project and reference',
    async (reason) => {
      const { request, project, user } = setup();
      if (reason === 'network') request.mockRejectedValueOnce(new Error('private upstream detail'));
      else request.mockResolvedValueOnce(reason === 'timeout' ? failure(504, 'deadline_exceeded') : confirmed(second));
      request.mockResolvedValueOnce(confirmed(first));
      await user.type(project, 'project-a');
      const { input, enter, submit } = enrollmentForm();
      enter(first);
      await user.click(submit);
      expect(await screen.findByRole('alert')).toHaveTextContent('same reference for the same project');
      expect(screen.queryByText(/private upstream/)).not.toBeInTheDocument();
      expect(screen.queryByText(second)).not.toBeInTheDocument();
      expect(input).toHaveValue(first);
      expect(request).toHaveBeenCalledTimes(1);
      await user.click(submit);
      expect(await screen.findByText(/Enrollment confirmed/)).toBeInTheDocument();
      expect(request.mock.calls[1]?.[1]?.body).toEqual(request.mock.calls[0]?.[1]?.body);
    },
  );

  it('distinguishes denied enrollment from expired authentication and clears the form on expiry', async () => {
    const { request, project, user, search } = setup();
    request
      .mockResolvedValueOnce(success())
      .mockResolvedValueOnce(failure(403, 'permission_denied'))
      .mockResolvedValueOnce(failure(401, 'unauthenticated'));
    await search();
    await screen.findByText(/No OpenAI credentials/);
    const { enter, submit } = enrollmentForm();
    enter(first);
    await user.click(submit);
    expect(await screen.findByRole('alert')).toHaveTextContent(/permission to enroll/);
    expect(screen.queryByText(/private upstream/)).not.toBeInTheDocument();
    await user.click(submit);
    expect(await screen.findByText(/Sign in to view/)).toBeInTheDocument();
    expect(screen.queryByDisplayValue(first)).not.toBeInTheDocument();
    await user.type(project, 'b');
    expect(screen.queryByRole('button', { name: 'Enroll credential' })).not.toBeInTheDocument();
  });

  it('checks write permission independently of read permission and clears a rejected plan on edit', async () => {
    const { request, user, search } = setup();
    request
      .mockResolvedValueOnce(failure(403, 'permission_denied'))
      .mockResolvedValueOnce(failure(400, 'failed_precondition'))
      .mockResolvedValueOnce(confirmed(second));
    await search();
    expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
    const { enter, submit } = enrollmentForm();
    enter(first);
    await user.click(submit);
    expect(await screen.findByRole('alert')).toHaveTextContent('approved enrollment plan');
    enter(second);
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    await user.click(submit);
    expect(await screen.findByText(/Enrollment confirmed/)).toBeInTheDocument();
  });

  it.each(['project', 'pagehide', 'account', 'logout'])(
    'ignores delayed enrollment after %s changes',
    async (change) => {
      const { request, project, user } = setup();
      const previous = pending();
      request.mockReturnValueOnce(previous.response).mockResolvedValueOnce(new Response(null, { status: 204 }));
      await user.type(project, 'project-a');
      const { enter, submit } = enrollmentForm();
      enter(first);
      await user.click(submit);
      expect(submit).toBeDisabled();
      expect(screen.getByRole('button', { name: 'Find credentials' })).toBeDisabled();
      if (change === 'project') await user.type(project, 'b');
      if (change === 'pagehide')
        act(() => {
          window.dispatchEvent(new PageTransitionEvent('pagehide'));
        });
      if (change === 'account') fireEvent.submit(screen.getByRole('button', { name: 'Sign in' }).closest('form')!);
      if (change === 'logout') await user.click(screen.getByRole('button', { name: 'Sign out' }));
      expect(request.mock.calls[0]?.[1]?.signal?.aborted).toBe(true);
      await act(async () => previous.resolve(confirmed(first)));
      expect(screen.queryByDisplayValue(first)).not.toBeInTheDocument();
      expect(screen.queryByText(/Enrollment confirmed/)).not.toBeInTheDocument();
    },
  );

  it('uses only the entered project and fixed OpenAI scope in a same-origin binary Connect call', async () => {
    window.history.replaceState(null, '', '/provider-settings?project=other&baseUrl=https://other.test&tenant=other');
    const { request, project, user, search } = setup();
    expect(request).not.toHaveBeenCalled();
    expect(project).toHaveValue('');
    const login = screen.getByRole('button', { name: 'Sign in' }).closest('form');
    expect(login).toHaveAttribute('action', '/auth/login');
    expect(login).toHaveAttribute('method', 'post');
    request.mockResolvedValueOnce(success(first, second));
    await search(' project-a ');
    expect(await screen.findByText(first)).toBeInTheDocument();
    expect(screen.getByText(second)).toBeInTheDocument();
    const [url, init] = request.mock.calls[0]!;
    expect(url).toBe(window.location.origin + listPath);
    expect(init).toMatchObject({
      method: 'POST',
      credentials: 'same-origin',
      mode: 'same-origin',
      cache: 'no-store',
      redirect: 'error',
    });
    const headers = new Headers(init?.headers);
    expect(headers.get('content-type')).toBe('application/proto');
    expect(headers.get('connect-protocol-version')).toBe('1');
    expect(headers.get('connect-timeout-ms')).toBe('15000');
    expect(headers.has('authorization')).toBe(false);
    expect(fromBinary(ListEligibleCredentialsRequestSchema, init?.body as Uint8Array)).toEqual(
      create(ListEligibleCredentialsRequestSchema, {
        parentNodeId: 'project-a',
        providerId: 'openai',
        baseUrl: 'https://api.openai.com/v1',
      }),
    );
    await user.click(screen.getAllByRole('button', { name: 'Copy reference' })[1]!);
    expect(await navigator.clipboard.readText()).toBe(second);
    await user.type(project, 'b');
    expect(screen.queryByText(first)).not.toBeInTheDocument();
    expect(screen.queryByText(second)).not.toBeInTheDocument();
  });

  it('clears the directory before the browser submits an empty account-switch POST', async () => {
    const { request, search, project } = setup();
    request.mockResolvedValueOnce(success(first));
    await search();
    await screen.findByText(first);
    const form = screen.getByRole('button', { name: 'Switch account' }).closest('form')!;
    expect(form.action).toBe(window.location.origin + '/auth/login');
    expect(form.method).toBe('post');
    expect(Array.from(new FormData(form).entries())).toEqual([]);
    expect(fireEvent.submit(form)).toBe(true);
    expect(project).toHaveValue('');
    expect(screen.queryByText(first)).not.toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(1);
  });

  it('ignores a superseded project reply even if the transport finishes after cancellation', async () => {
    const { request, search } = setup();
    const previous = pending();
    request.mockReturnValueOnce(previous.response).mockResolvedValueOnce(success(second));
    await search();
    await search('project-b');
    expect(request.mock.calls[0]?.[1]?.signal?.aborted).toBe(true);
    expect(await screen.findByText(second)).toBeInTheDocument();
    await act(async () => previous.resolve(success(first)));
    expect(screen.queryByText(first)).not.toBeInTheDocument();
    expect(screen.getByText(second)).toBeInTheDocument();
  });

  it('clears results for access denial, expired sessions and empty directories', async () => {
    const { request, search, user } = setup();
    request
      .mockResolvedValueOnce(success(first))
      .mockResolvedValueOnce(failure(403, 'permission_denied'))
      .mockResolvedValueOnce(failure(401, 'unauthenticated'))
      .mockResolvedValueOnce(success());
    await search();
    await screen.findByText(first);
    await user.click(screen.getByRole('button', { name: 'Find credentials' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
    expect(screen.queryByText(first)).not.toBeInTheDocument();
    expect(screen.queryByText(/private upstream/)).not.toBeInTheDocument();
    await search();
    expect(await screen.findByText(/Sign in to view/)).toBeInTheDocument();
    await search();
    expect(await screen.findByText(/No OpenAI credentials/)).toBeInTheDocument();
  });

  it.each([
    [first, 'invalid'],
    [first, first],
  ])('rejects the complete response if an entry is invalid or duplicated', async (a, b) => {
    const { request, search } = setup();
    request.mockResolvedValueOnce(success(a, b));
    await search();
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load credentials');
    expect(screen.queryByText(first)).not.toBeInTheDocument();
  });

  it('clears references on session change, page hide and back/forward restoration', async () => {
    let invalidate!: () => void;
    vi.stubGlobal(
      'BroadcastChannel',
      class {
        set onmessage(callback: () => void) {
          invalidate = callback;
        }
        postMessage() {}
        close() {}
      },
    );
    const { request, search, project } = setup();
    request.mockImplementation(async () => success(first));
    for (const reset of [
      invalidate,
      () => window.dispatchEvent(new PageTransitionEvent('pagehide', { persisted: true })),
      () => window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true })),
    ]) {
      await search();
      await screen.findByText(first);
      act(() => {
        reset();
      });
      expect(screen.queryByText(first)).not.toBeInTheDocument();
      expect(project).toHaveValue('');
    }
  });

  it('discards a delayed lookup on logout and reports sign-out only after HTTP 204', async () => {
    const { request, user, project, search } = setup();
    const previous = pending();
    request.mockReturnValueOnce(previous.response).mockResolvedValueOnce(new Response(null, { status: 204 }));
    await search();
    await user.click(screen.getByRole('button', { name: 'Sign out' }));
    expect(request).toHaveBeenLastCalledWith(
      '/auth/logout',
      expect.objectContaining({ method: 'POST', credentials: 'same-origin', redirect: 'error' }),
    );
    await screen.findByText(/Signed out/);
    expect(project).toHaveValue('');
    await act(async () => previous.resolve(success(first)));
    expect(screen.queryByText(first)).not.toBeInTheDocument();
  });

  it('removes loaded references even on failed sign-out', async () => {
    const { request, user, search } = setup();
    request.mockResolvedValueOnce(success(first)).mockResolvedValueOnce(new Response(null, { status: 200 }));
    await search();
    await screen.findByText(first);
    await user.click(screen.getByRole('button', { name: 'Sign out' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Sign-out could not be confirmed');
    expect(screen.queryByText(first)).not.toBeInTheDocument();
  });

  it('rejects project identifiers exceeding the protocol byte limit', async () => {
    const { request, project } = setup();
    fireEvent.change(project, { target: { value: 'é'.repeat(129) } });
    await waitFor(() => expect(screen.getByRole('button', { name: 'Find credentials' })).toBeDisabled());
    expect(request).not.toHaveBeenCalled();
  });
});
