import { create, fromBinary, isFieldSet, toBinary } from '@bufbuild/protobuf';
import { Code } from '@connectrpc/connect';
import { teamToolPermission as wire } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { sessionToolPermissionClient } from './session-tool-permission-client';

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const scope = {
  projectId: { value: 'shop' },
  teamId: { value: 'checkout' },
  handoffId: 'handoff-1',
  operationId: 'op-1',
};

const operationDigest = Uint8Array.from({ length: 32 }, (_, index) => index + 1);
const argumentsDigest = Uint8Array.from({ length: 32 }, (_, index) => 200 - index);

function reply(bytes: Uint8Array) {
  return new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } });
}

function pending(revision = 3n) {
  return create(wire.SessionToolPermissionSchema, {
    requestId: 'req-1',
    handoffId: 'handoff-1',
    operationId: 'op-1',
    revision,
    expiresAtMs: 4102444800000n,
    state: 'pending',
    operationName: 'Bash',
    operationSha256: operationDigest,
    argumentsSha256: argumentsDigest,
  });
}

it('rejects blank handoff or operation ids before calling the host', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  await expect(
    sessionToolPermissionClient('current').getSessionToolPermission({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: '',
      operationId: 'op-1',
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  await expect(
    sessionToolPermissionClient('current').getSessionToolPermission({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: 'handoff-1',
      operationId: '',
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  expect(request).not.toHaveBeenCalled();
});

it('rejects unknown decisions before calling the host', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  await expect(
    sessionToolPermissionClient('current').decideSessionToolPermission({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: 'handoff-1',
      operationId: 'op-1',
      requestId: 'req-1',
      expectedRevision: 1n,
      decision: 'allow_always' as 'deny',
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  expect(request).not.toHaveBeenCalled();
});

it('reads and decides over the signed session without browser authority or attachment fields', async () => {
  const approved = create(wire.SessionToolPermissionSchema, {
    requestId: 'req-1',
    handoffId: 'handoff-1',
    operationId: 'op-1',
    revision: 4n,
    expiresAtMs: 4102444800000n,
    state: 'approved',
    decision: 'approve_once',
    operationName: 'Bash',
    operationSha256: operationDigest,
    argumentsSha256: argumentsDigest,
  });
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.GetSessionToolPermissionResponseSchema,
          create(wire.GetSessionToolPermissionResponseSchema, { permission: pending() }),
        ),
      ),
    )
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.DecideSessionToolPermissionResponseSchema,
          create(wire.DecideSessionToolPermissionResponseSchema, { permission: approved }),
        ),
      ),
    )
    .mockResolvedValueOnce(new Response(null, { status: 409, headers: { 'TrogonAI-Session': 'mismatch' } }));
  vi.stubGlobal('fetch', request);
  const client = sessionToolPermissionClient('verified');
  await expect(
    client.getSessionToolPermission({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: 'handoff-1',
      operationId: 'op-1',
    }),
  ).resolves.toEqual({
    requestId: 'req-1',
    handoffId: 'handoff-1',
    operationId: 'op-1',
    revision: 3n,
    expiresAtMs: 4102444800000n,
    state: 'pending',
    operationName: 'Bash',
    operationSha256: operationDigest,
    argumentsSha256: argumentsDigest,
  });
  await expect(
    client.decideSessionToolPermission({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: 'handoff-1',
      operationId: 'op-1',
      requestId: 'req-1',
      expectedRevision: 3n,
      decision: 'approve_once',
    }),
  ).resolves.toEqual({
    requestId: 'req-1',
    handoffId: 'handoff-1',
    operationId: 'op-1',
    revision: 4n,
    expiresAtMs: 4102444800000n,
    state: 'approved',
    decision: 'approve_once',
    operationName: 'Bash',
    operationSha256: operationDigest,
    argumentsSha256: argumentsDigest,
  });
  await expect(
    client.getSessionToolPermission({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: 'handoff-1',
      operationId: 'op-1',
    }),
  ).rejects.toMatchObject({ code: Code.Unauthenticated });

  const getBody = fromBinary(wire.GetSessionToolPermissionRequestSchema, request.mock.calls[0][1]?.body as Uint8Array);
  expect(getBody).toEqual(create(wire.GetSessionToolPermissionRequestSchema, scope));
  expect(isFieldSet(getBody, wire.GetSessionToolPermissionRequestSchema.field.peerId)).toBe(false);
  expect(isFieldSet(getBody, wire.GetSessionToolPermissionRequestSchema.field.connectorId)).toBe(false);
  expect(isFieldSet(getBody, wire.GetSessionToolPermissionRequestSchema.field.generation)).toBe(false);

  expect(
    fromBinary(wire.DecideSessionToolPermissionRequestSchema, request.mock.calls[1][1]?.body as Uint8Array),
  ).toEqual(
    create(wire.DecideSessionToolPermissionRequestSchema, {
      ...scope,
      requestId: 'req-1',
      expectedRevision: 3n,
      decision: 'approve_once',
    }),
  );
  for (const [, init] of request.mock.calls) {
    const headers = new Headers(init?.headers);
    expect(headers.get('trogonai-session')).toBe('verified');
    expect(headers.has('authorization')).toBe(false);
  }
  expect(request.mock.calls[0][0]).toBe(
    window.location.origin + '/trogonai.teams.v1alpha1.TeamToolPermissionService/GetSessionToolPermission',
  );
  expect(request.mock.calls[1][0]).toBe(
    window.location.origin + '/trogonai.teams.v1alpha1.TeamToolPermissionService/DecideSessionToolPermission',
  );
});

it('rejects approved responses that omit decision and non-terminal replies with a decision', async () => {
  const withoutDecision = create(wire.SessionToolPermissionSchema, {
    requestId: 'req-1',
    handoffId: 'handoff-1',
    operationId: 'op-1',
    revision: 3n,
    expiresAtMs: 4102444800000n,
    state: 'approved',
    operationName: 'Bash',
    operationSha256: operationDigest,
    argumentsSha256: argumentsDigest,
  });
  expect(isFieldSet(withoutDecision, wire.SessionToolPermissionSchema.field.decision)).toBe(false);
  const withDecision = create(wire.SessionToolPermissionSchema, {
    requestId: 'req-1',
    handoffId: 'handoff-1',
    operationId: 'op-1',
    revision: 3n,
    expiresAtMs: 4102444800000n,
    state: 'pending',
    decision: 'deny',
    operationName: 'Bash',
    operationSha256: operationDigest,
    argumentsSha256: argumentsDigest,
  });
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.GetSessionToolPermissionResponseSchema,
          create(wire.GetSessionToolPermissionResponseSchema, { permission: withoutDecision }),
        ),
      ),
    )
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.GetSessionToolPermissionResponseSchema,
          create(wire.GetSessionToolPermissionResponseSchema, { permission: withDecision }),
        ),
      ),
    );
  vi.stubGlobal('fetch', request);
  const client = sessionToolPermissionClient('current');
  await expect(
    client.getSessionToolPermission({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: 'handoff-1',
      operationId: 'op-1',
    }),
  ).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(
    client.getSessionToolPermission({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: 'handoff-1',
      operationId: 'op-1',
    }),
  ).rejects.toMatchObject({ code: Code.DataLoss });
});

it('rejects stale decide revisions that do not advance', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.DecideSessionToolPermissionResponseSchema,
          create(wire.DecideSessionToolPermissionResponseSchema, { permission: pending(3n) }),
        ),
      ),
    );
  vi.stubGlobal('fetch', request);
  await expect(
    sessionToolPermissionClient('current').decideSessionToolPermission({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: 'handoff-1',
      operationId: 'op-1',
      requestId: 'req-1',
      expectedRevision: 3n,
      decision: 'deny',
    }),
  ).rejects.toMatchObject({ code: Code.Aborted });
});

it('rejects responses whose handoff or operation id does not match the requested scope', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.GetSessionToolPermissionResponseSchema,
          create(wire.GetSessionToolPermissionResponseSchema, {
            permission: create(wire.SessionToolPermissionSchema, {
              ...pending(),
              handoffId: 'handoff-other',
            }),
          }),
        ),
      ),
    )
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.GetSessionToolPermissionResponseSchema,
          create(wire.GetSessionToolPermissionResponseSchema, {
            permission: create(wire.SessionToolPermissionSchema, {
              ...pending(),
              operationId: 'op-other',
            }),
          }),
        ),
      ),
    );
  vi.stubGlobal('fetch', request);
  const client = sessionToolPermissionClient('current');
  await expect(
    client.getSessionToolPermission({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: 'handoff-1',
      operationId: 'op-1',
    }),
  ).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(
    client.getSessionToolPermission({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: 'handoff-1',
      operationId: 'op-1',
    }),
  ).rejects.toMatchObject({ code: Code.DataLoss });
});

it('rejects free text in the trusted operation name', async () => {
  const permission = pending();
  permission.operationName = 'display this as trusted';
  vi.stubGlobal(
    'fetch',
    vi.fn(async () =>
      reply(
        toBinary(
          wire.GetSessionToolPermissionResponseSchema,
          create(wire.GetSessionToolPermissionResponseSchema, { permission }),
        ),
      ),
    ),
  );
  await expect(
    sessionToolPermissionClient('current').getSessionToolPermission({
      projectId: 'shop',
      teamId: 'checkout',
      handoffId: 'handoff-1',
      operationId: 'op-1',
    }),
  ).rejects.toMatchObject({ code: Code.DataLoss });
});
