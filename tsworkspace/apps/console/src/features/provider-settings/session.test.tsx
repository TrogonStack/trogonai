import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { act, fireEvent, screen, within } from '@testing-library/react';
import {
  ProviderConnectionLifecycle,
  RunSessionTurnRequestSchema,
  RunSessionTurnResponseSchema,
  type RunSessionTurnResponse,
} from '@trogonai/proto';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { failure, mockSessionChange, pending, setup, statusReply } from './test-support';

const model = 'bedrock/amazon.nova-micro-v1:0';
const prompt = '  What is a comet?\n';
const text = 'A comet is made of ice and dust.\n<b>Plain text</b>';
const revision = 9007199254740993n;
const connectionId = 'connection-a';

function answer(init?: RequestInit, changes: Partial<RunSessionTurnResponse> = {}) {
  const { parentNodeId, connectionId, expectedRevision, turnId } = fromBinary(
    RunSessionTurnRequestSchema,
    init!.body as Uint8Array,
  );
  const body = toBinary(
    RunSessionTurnResponseSchema,
    create(RunSessionTurnResponseSchema, {
      parentNodeId,
      connectionId,
      expectedRevision,
      turnId,
      model,
      text,
      ...changes,
    }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

async function checked(lifecycle = ProviderConnectionLifecycle.ACTIVE) {
  const context = await setup('bedrock');
  const connection = screen.getByRole('textbox', { name: 'Connection ID' });
  fireEvent.change(context.project, { target: { value: ' project-a ' } });
  fireEvent.change(connection, { target: { value: connectionId } });
  expect(screen.queryByRole('textbox', { name: 'Session prompt' })).not.toBeInTheDocument();
  context.request.mockResolvedValueOnce(statusReply({ lifecycle, revision }));
  const check = screen.getByRole('button', { name: 'Check connection' });
  await context.user.click(check);
  await screen.findByText(revision.toString());
  return { ...context, connection, check };
}

async function ready() {
  const context = await checked();
  const input = screen.getByRole('textbox', { name: 'Session prompt' });
  const send = screen.getByRole('button', { name: 'Send prompt' });
  const enter = (value: string) => fireEvent.change(input, { target: { value } });
  return { ...context, input, send, enter };
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('signed-in Session turn', () => {
  it('sends one exact prompt under the checked revision and renders text without interpreting markup', async () => {
    const { request, user, send, enter, check } = await ready();
    expect(send).toBeDisabled();
    expect(send).toHaveAccessibleDescription(/separate Session access.*may incur a provider charge/);
    enter(prompt);
    expect(request).toHaveBeenCalledTimes(1);
    request.mockImplementationOnce(async (_, init) => answer(init));
    await user.dblClick(send);
    const result = await screen.findByRole('region', { name: 'Session response' });
    expect(within(result).getByText(model)).toBeInTheDocument();
    expect(result.textContent).toContain(text);
    expect(result.querySelector('b')).toBeNull();
    expect(document.body.innerHTML).not.toContain('What is a comet?');
    expect(screen.queryByRole('button', { name: 'Send prompt' })).not.toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(2);
    const [url, init] = request.mock.calls[1]!;
    expect(url).toBe(
      window.location.origin +
        '/trogonai.model_access.provider_management.v1alpha1.ProviderSessionService/RunSessionTurn',
    );
    expect(init).toMatchObject({
      method: 'POST',
      credentials: 'same-origin',
      mode: 'same-origin',
      cache: 'no-store',
      redirect: 'error',
    });
    const headers = new Headers(init?.headers);
    expect(headers.get('connect-timeout-ms')).toBe('75000');
    expect(headers.get('content-type')).toBe('application/proto');
    expect(headers.has('authorization')).toBe(false);
    const command = fromBinary(RunSessionTurnRequestSchema, init!.body as Uint8Array);
    expect(command.turnId).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    expect(command).toEqual(
      create(RunSessionTurnRequestSchema, {
        parentNodeId: 'project-a',
        connectionId,
        expectedRevision: revision,
        prompt,
        turnId: command.turnId,
      }),
    );
    request.mockResolvedValueOnce(statusReply({ revision }));
    await user.click(check);
    expect(await screen.findByRole('textbox', { name: 'Session prompt' })).toHaveValue('');
    expect(screen.queryByText(model)).not.toBeInTheDocument();
  });

  it.each([ProviderConnectionLifecycle.PENDING, ProviderConnectionLifecycle.REVOKED])(
    'does not offer the form in lifecycle %s',
    async (lifecycle) => {
      await checked(lifecycle);
      expect(screen.queryByRole('textbox', { name: 'Session prompt' })).not.toBeInTheDocument();
      expect(screen.queryByRole('button', { name: 'Send prompt' })).not.toBeInTheDocument();
    },
  );

  it('checks UTF-8 bytes, nonblank content and secure ID generation before any write', async () => {
    const { send, enter, input, request, user } = await ready();
    for (const value of ['  \n', '\uD800', '🍐'.repeat(768) + 'a']) {
      enter(value);
      expect(input).toHaveAttribute('aria-invalid', 'true');
      expect(send).toBeDisabled();
      fireEvent.submit(send.closest('form')!);
      expect(request).toHaveBeenCalledTimes(1);
    }
    enter('🍐'.repeat(768));
    expect(send).toBeEnabled();
    vi.stubGlobal('crypto', {});
    await user.click(send);
    expect(await screen.findByRole('alert')).toHaveTextContent('secure browser connection');
    expect(request).toHaveBeenCalledTimes(1);
  });

  it.each([
    [403, 'permission_denied', /separate permission/],
    [400, 'failed_precondition', /Session readiness/],
    [503, 'unavailable', /may have charged/],
    [504, 'deadline_exceeded', /may have charged/],
  ] as const)('treats Session errors separately and never retries on %s', async (status, code, message) => {
    const { send, enter, request, user } = await ready();
    request.mockResolvedValueOnce(failure(status, code));
    enter(prompt);
    await user.click(send);
    expect(await screen.findByRole('alert')).toHaveTextContent(message);
    expect(screen.queryByText(/private upstream/)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /retry|send prompt/i })).not.toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(2);
  });

  it('clears the connection and prompt on authentication expiry', async () => {
    const { user, request, enter, send } = await ready();
    request.mockResolvedValueOnce(failure(401, 'unauthenticated'));
    enter(prompt);
    await user.click(send);
    expect(await screen.findByText(/Sign in to view/)).toBeInTheDocument();
    expect(screen.queryByDisplayValue(connectionId)).not.toBeInTheDocument();
    expect(screen.queryByRole('textbox', { name: 'Session prompt' })).not.toBeInTheDocument();
  });

  it.each([
    { parentNodeId: 'other' },
    { connectionId: 'other' },
    { expectedRevision: revision + 1n },
    { turnId: 'other' },
    { model: 'unqualified' },
    { model: 'bedrock/' },
    { model: 'bedrock/other/alias' },
    { model: 'bedrock/' + 'é'.repeat(253) },
    { text: '' },
    { text: '   ' },
    { text: '🍐'.repeat(16385) },
  ])('discards an invalid or mismatched Session answer %#', async (changes) => {
    const { user, request, enter, send } = await ready();
    request.mockImplementationOnce(async (_, init) => answer(init, changes));
    enter(prompt);
    await user.click(send);
    expect(await screen.findByRole('alert')).toHaveTextContent(/may have charged/);
    expect(screen.queryByRole('region', { name: 'Session response' })).not.toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(2);
  });

  it.each(['provider', 'connection', 'project', 'account', 'logout', 'pagehide'])(
    'cancels and discards delayed responses on %s change',
    async (change) => {
      const invalidate = mockSessionChange();
      const { user, request, enter, send, project, connection, check } = await ready();
      const delayed = pending();
      request.mockReturnValueOnce(delayed.response);
      enter(prompt);
      await user.click(send);
      expect(check).toBeDisabled();
      expect(screen.queryByRole('button', { name: 'Send prompt' })).not.toBeInTheDocument();
      if (change === 'provider') await user.click(screen.getByRole('button', { name: 'OpenAI Responses' }));
      if (change === 'project') await user.type(project, 'b');
      if (change === 'connection') await user.type(connection, 'b');
      if (change === 'account') act(invalidate);
      if (change === 'pagehide')
        act(() => {
          window.dispatchEvent(new PageTransitionEvent('pagehide'));
        });
      if (change === 'logout') {
        request.mockResolvedValueOnce(new Response(null, { status: 204 }));
        await user.click(screen.getByRole('button', { name: 'Sign out' }));
      }
      expect(request.mock.calls[1]![1]!.signal?.aborted).toBe(true);
      await act(async () => delayed.resolve(answer(request.mock.calls[1]![1])));
      expect(screen.queryByText(model)).not.toBeInTheDocument();
      expect(screen.queryByRole('region', { name: 'Session response' })).not.toBeInTheDocument();
      expect(screen.queryByText(/Waiting for the Session response/)).not.toBeInTheDocument();
    },
  );
});
