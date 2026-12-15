import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ListEligibleCredentialsRequestSchema, ListEligibleCredentialsResponseSchema } from '@trogonai/proto';
import { afterEach, describe, expect, it, vi } from 'vitest';

import ProviderSettings from './provider-settings';

const first = 'a'.repeat(43);
const second = 'b'.repeat(43);
const listPath =
  '/trogonai.model_access.provider_management.v1alpha1.ProviderCredentialService/ListEligibleCredentials';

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

describe('authenticated provider settings', () => {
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
