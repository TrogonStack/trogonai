import { create, fromBinary, isFieldSet, toBinary } from '@bufbuild/protobuf';
import { Code } from '@connectrpc/connect';
import { teamInput as wire } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { sessionInputClient } from './session-input-client';

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const scope = {
  projectId: { value: 'shop' },
  teamId: { value: 'checkout' },
  handoffId: 'handoff-1',
};

function reply(bytes: Uint8Array) {
  return new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } });
}

function pending(revision = 3n) {
  return create(wire.SessionInputSchema, {
    requestId: 'req-1',
    handoffId: 'handoff-1',
    revision,
    expiresAtMs: 4102444800000n,
    state: 'pending',
  });
}

it('rejects blank handoff ids before calling the host', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  await expect(
    sessionInputClient('current').getSessionInput({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: '',
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  expect(request).not.toHaveBeenCalled();
});

it('rejects unknown decisions before calling the host', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  await expect(
    sessionInputClient('current').answerSessionInput({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: 'handoff-1',
      requestId: 'req-1',
      expectedRevision: 1n,
      decision: 'maybe' as 'decline',
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  expect(request).not.toHaveBeenCalled();
});

it('reads and answers over the signed session without browser authority or attachment fields', async () => {
  const answered = create(wire.SessionInputSchema, {
    requestId: 'req-1',
    handoffId: 'handoff-1',
    revision: 4n,
    expiresAtMs: 4102444800000n,
    state: 'answered',
    choice: 'security',
  });
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      reply(
        toBinary(wire.GetSessionInputResponseSchema, create(wire.GetSessionInputResponseSchema, { input: pending() })),
      ),
    )
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.AnswerSessionInputResponseSchema,
          create(wire.AnswerSessionInputResponseSchema, { input: answered }),
        ),
      ),
    )
    .mockResolvedValueOnce(new Response(null, { status: 409, headers: { 'TrogonAI-Session': 'mismatch' } }));
  vi.stubGlobal('fetch', request);
  const client = sessionInputClient('verified');
  await expect(
    client.getSessionInput({ projectId: 'shop', teamId: 'checkout', handoffId: 'handoff-1' }),
  ).resolves.toEqual({
    requestId: 'req-1',
    handoffId: 'handoff-1',
    revision: 3n,
    expiresAtMs: 4102444800000n,
    state: 'pending',
  });
  await expect(
    client.answerSessionInput({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: 'handoff-1',
      requestId: 'req-1',
      expectedRevision: 3n,
      decision: 'security',
    }),
  ).resolves.toEqual({
    requestId: 'req-1',
    handoffId: 'handoff-1',
    revision: 4n,
    expiresAtMs: 4102444800000n,
    state: 'answered',
    choice: 'security',
  });
  await expect(
    client.getSessionInput({ projectId: 'shop', teamId: 'checkout', handoffId: 'handoff-1' }),
  ).rejects.toMatchObject({ code: Code.Unauthenticated });

  const getBody = fromBinary(wire.GetSessionInputRequestSchema, request.mock.calls[0][1]?.body as Uint8Array);
  expect(getBody).toEqual(create(wire.GetSessionInputRequestSchema, scope));
  expect(isFieldSet(getBody, wire.GetSessionInputRequestSchema.field.peerId)).toBe(false);
  expect(isFieldSet(getBody, wire.GetSessionInputRequestSchema.field.connectorId)).toBe(false);
  expect(isFieldSet(getBody, wire.GetSessionInputRequestSchema.field.generation)).toBe(false);

  expect(fromBinary(wire.AnswerSessionInputRequestSchema, request.mock.calls[1][1]?.body as Uint8Array)).toEqual(
    create(wire.AnswerSessionInputRequestSchema, {
      ...scope,
      requestId: 'req-1',
      expectedRevision: 3n,
      decision: 'security',
    }),
  );
  for (const [, init] of request.mock.calls) {
    const headers = new Headers(init?.headers);
    expect(headers.get('trogonai-session')).toBe('verified');
    expect(headers.has('authorization')).toBe(false);
  }
  expect(request.mock.calls[0][0]).toBe(
    window.location.origin + '/trogonai.teams.v1alpha1.TeamInputService/GetSessionInput',
  );
  expect(request.mock.calls[1][0]).toBe(
    window.location.origin + '/trogonai.teams.v1alpha1.TeamInputService/AnswerSessionInput',
  );
});

it('rejects answered responses that omit choice and non-pending replies with a choice', async () => {
  const withoutChoice = create(wire.SessionInputSchema, {
    requestId: 'req-1',
    handoffId: 'handoff-1',
    revision: 3n,
    expiresAtMs: 4102444800000n,
    state: 'answered',
  });
  expect(isFieldSet(withoutChoice, wire.SessionInputSchema.field.choice)).toBe(false);
  const withChoice = create(wire.SessionInputSchema, {
    requestId: 'req-1',
    handoffId: 'handoff-1',
    revision: 3n,
    expiresAtMs: 4102444800000n,
    state: 'declined',
    choice: 'correctness',
  });
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.GetSessionInputResponseSchema,
          create(wire.GetSessionInputResponseSchema, { input: withoutChoice }),
        ),
      ),
    )
    .mockResolvedValueOnce(
      reply(
        toBinary(wire.GetSessionInputResponseSchema, create(wire.GetSessionInputResponseSchema, { input: withChoice })),
      ),
    );
  vi.stubGlobal('fetch', request);
  const client = sessionInputClient('current');
  await expect(
    client.getSessionInput({ projectId: 'shop', teamId: 'checkout', handoffId: 'handoff-1' }),
  ).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(
    client.getSessionInput({ projectId: 'shop', teamId: 'checkout', handoffId: 'handoff-1' }),
  ).rejects.toMatchObject({ code: Code.DataLoss });
});

it('rejects stale answer revisions that do not advance', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.AnswerSessionInputResponseSchema,
          create(wire.AnswerSessionInputResponseSchema, { input: pending(3n) }),
        ),
      ),
    );
  vi.stubGlobal('fetch', request);
  await expect(
    sessionInputClient('current').answerSessionInput({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: 'handoff-1',
      requestId: 'req-1',
      expectedRevision: 3n,
      decision: 'decline',
    }),
  ).rejects.toMatchObject({ code: Code.Aborted });
});
