import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { Code } from '@connectrpc/connect';
import { teamWork as wire } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { workClient } from './work-client';

const input = { project: 'shop', teamId: 'checkout', taskId: 'review-pr' };
const scope = { projectId: { value: 'shop' }, teamId: { value: 'checkout' }, taskId: 'review-pr' };
const service = window.location.origin + '/trogonai.teams.v1alpha1.TeamWorkService/';
const offerFields = {
  ...scope,
  offerId: 'offer-1',
  roleId: 'reviewer',
  correlationId: 'corr-1',
  evidenceRef: 'evidence://1',
  requiredCapabilities: ['review'],
  budget: 30n,
};

function response(bytes: Uint8Array) {
  return new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } });
}

function work(status: string, revision: bigint, privateRecipientAgentId = '') {
  return create(wire.WorkViewSchema, {
    taskId: input.taskId,
    revision,
    status,
    offerId: 'offer-1',
    roleId: 'reviewer',
    correlationId: 'corr-1',
    evidenceRef: 'evidence://1',
    requiredCapabilities: ['review'],
    offerBudget: 30n,
    privateRecipientAgentId,
  });
}

afterEach(() => vi.unstubAllGlobals());

it('offers, reads and cancels work over the signed session without browser authority', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      response(
        toBinary(wire.OfferWorkResponseSchema, create(wire.OfferWorkResponseSchema, { work: work('offered', 1n) })),
      ),
    )
    .mockResolvedValueOnce(
      response(toBinary(wire.GetWorkResponseSchema, create(wire.GetWorkResponseSchema, { work: work('offered', 1n) }))),
    )
    .mockResolvedValueOnce(
      response(
        toBinary(wire.CancelWorkResponseSchema, create(wire.CancelWorkResponseSchema, { work: work('cancelled', 2n) })),
      ),
    )
    .mockResolvedValueOnce(new Response(null, { status: 409, headers: { 'TrogonAI-Session': 'mismatch' } }));
  vi.stubGlobal('fetch', request);
  const client = workClient('verified');
  await expect(
    client.offerWork({
      ...input,
      offerId: 'offer-1',
      roleId: 'reviewer',
      correlationId: 'corr-1',
      evidenceRef: 'evidence://1',
      requiredCapabilities: ['review'],
      budget: 30n,
    }),
  ).resolves.toMatchObject({
    taskId: input.taskId,
    status: 'offered',
    revision: 1n,
    privateRecipientAgentId: '',
  });
  await expect(client.getWork(input)).resolves.toMatchObject({ status: 'offered', revision: 1n });
  await expect(client.cancelWork({ ...input, expectedRevision: 1n })).resolves.toMatchObject({
    status: 'cancelled',
    revision: 2n,
  });
  await expect(client.getWork(input)).rejects.toMatchObject({ code: Code.Unauthenticated });
  expect(request.mock.calls.map(([path]) => path)).toEqual([
    service + 'OfferWork',
    service + 'GetWork',
    service + 'CancelWork',
    service + 'GetWork',
  ]);
  for (const [, init] of request.mock.calls) {
    expect(init).toMatchObject({ method: 'POST', credentials: 'same-origin', redirect: 'error', cache: 'no-store' });
    const headers = new Headers(init?.headers);
    expect(headers.get('trogonai-session')).toBe('verified');
    expect(headers.has('authorization')).toBe(false);
  }
  expect(fromBinary(wire.OfferWorkRequestSchema, request.mock.calls[0][1]!.body as Uint8Array)).toEqual(
    create(wire.OfferWorkRequestSchema, offerFields),
  );
  expect(fromBinary(wire.CancelWorkRequestSchema, request.mock.calls[2][1]!.body as Uint8Array)).toEqual(
    create(wire.CancelWorkRequestSchema, { ...scope, expectedRevision: 1n }),
  );
});

it('offers private work with the nested recipient and rejects unbound replies', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      response(
        toBinary(
          wire.OfferPrivateWorkResponseSchema,
          create(wire.OfferPrivateWorkResponseSchema, {
            work: work('offered', 1n, 'agent:remy'),
          }),
        ),
      ),
    )
    .mockResolvedValueOnce(
      response(
        toBinary(
          wire.OfferPrivateWorkResponseSchema,
          create(wire.OfferPrivateWorkResponseSchema, { work: work('offered', 1n) }),
        ),
      ),
    )
    .mockResolvedValueOnce(
      response(
        toBinary(
          wire.OfferPrivateWorkResponseSchema,
          create(wire.OfferPrivateWorkResponseSchema, {
            work: work('offered', 1n, 'agent:other'),
          }),
        ),
      ),
    )
    .mockResolvedValueOnce(
      response(
        toBinary(
          wire.OfferWorkResponseSchema,
          create(wire.OfferWorkResponseSchema, { work: work('offered', 1n, 'agent:remy') }),
        ),
      ),
    );
  vi.stubGlobal('fetch', request);
  const client = workClient('verified');
  await expect(
    client.offerPrivateWork({
      ...input,
      offerId: 'offer-1',
      roleId: 'reviewer',
      correlationId: 'corr-1',
      evidenceRef: 'evidence://1',
      requiredCapabilities: ['review'],
      budget: 30n,
      recipientAgentId: 'agent:remy',
    }),
  ).resolves.toMatchObject({
    status: 'offered',
    privateRecipientAgentId: 'agent:remy',
  });
  await expect(
    client.offerPrivateWork({
      ...input,
      offerId: 'offer-1',
      roleId: 'reviewer',
      correlationId: 'corr-1',
      evidenceRef: 'evidence://1',
      requiredCapabilities: ['review'],
      budget: 30n,
      recipientAgentId: 'agent:remy',
    }),
  ).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(
    client.offerPrivateWork({
      ...input,
      offerId: 'offer-1',
      roleId: 'reviewer',
      correlationId: 'corr-1',
      evidenceRef: 'evidence://1',
      requiredCapabilities: ['review'],
      budget: 30n,
      recipientAgentId: 'agent:remy',
    }),
  ).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(
    client.offerWork({
      ...input,
      offerId: 'offer-1',
      roleId: 'reviewer',
      correlationId: 'corr-1',
      evidenceRef: 'evidence://1',
      requiredCapabilities: ['review'],
      budget: 30n,
    }),
  ).rejects.toMatchObject({ code: Code.DataLoss });
  expect(request.mock.calls.map(([path]) => path)).toEqual([
    service + 'OfferPrivateWork',
    service + 'OfferPrivateWork',
    service + 'OfferPrivateWork',
    service + 'OfferWork',
  ]);
  expect(fromBinary(wire.OfferPrivateWorkRequestSchema, request.mock.calls[0][1]!.body as Uint8Array)).toEqual(
    create(wire.OfferPrivateWorkRequestSchema, {
      offer: offerFields,
      recipientAgentId: 'agent:remy',
    }),
  );
});

it('rejects work replies that drift from the requested task', async () => {
  vi.stubGlobal(
    'fetch',
    vi
      .fn()
      .mockResolvedValueOnce(
        response(
          toBinary(
            wire.GetWorkResponseSchema,
            create(wire.GetWorkResponseSchema, { work: { ...work('offered', 1n), taskId: 'other' } }),
          ),
        ),
      ),
  );
  await expect(workClient('verified').getWork(input)).rejects.toMatchObject({ code: Code.DataLoss });
});

it('requires a deadline and a bounded budget before displaying an active claim', async () => {
  const claim = { ...work('claimed', 2n), holderId: 'remy', fencingToken: 1n, claimBudget: 3n };
  const read = (row: typeof claim) =>
    response(toBinary(wire.GetWorkResponseSchema, create(wire.GetWorkResponseSchema, { work: row })));
  vi.stubGlobal(
    'fetch',
    vi
      .fn()
      .mockResolvedValueOnce(read(claim))
      .mockResolvedValueOnce(read({ ...claim, claimExpiresAtMs: 1893456000000n, claimBudget: 40n }))
      .mockResolvedValueOnce(read({ ...claim, claimExpiresAtMs: 1893456000000n })),
  );
  const client = workClient('verified');
  await expect(client.getWork(input)).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(client.getWork(input)).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(client.getWork(input)).resolves.toMatchObject({
    holderId: 'remy',
    claimBudget: 3n,
    claimExpiresAtMs: 1893456000000n,
  });
});
