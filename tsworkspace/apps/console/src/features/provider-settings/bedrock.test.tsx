import { create, fromBinary, toBinary, type DescMessage, type MessageInitShape } from '@bufbuild/protobuf';
import { act, screen } from '@testing-library/react';
import {
  ActivateConnectionRequestSchema,
  ActivateConnectionResponseSchema,
  EnrollApprovedCredentialRequestSchema,
  EnrollApprovedCredentialResponseSchema,
  ListEligibleCredentialsRequestSchema,
  ListEligibleCredentialsResponseSchema,
  ProviderConnectionLifecycle,
  RegisterConnectionRequestSchema,
  RegisterConnectionResponseSchema,
  ValidateConnectionRequestSchema,
  ValidateConnectionResponseSchema,
} from '@trogonai/proto';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { failure, first, mockSessionChange, pending, second, setup, statusReply } from './test-support';

const parentNodeId = 'project-a';
const connectionId = 'connection-a';
const servedModel = 'amazon.nova-micro-v1:0';
const approval = { secretRef: first, displayName: 'Operations', connectionId, servedModel };
const validationId = 'ae12'.repeat(16);

function reply<T extends DescMessage>(schema: T, fields: MessageInitShape<T>) {
  const bytes = toBinary(schema, create(schema, fields));
  return new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } });
}

function directory(secretRefs: string[] = [], credentialOptions = [approval]) {
  return reply(ListEligibleCredentialsResponseSchema, { secretRefs, credentialOptions });
}

function button(name: string) {
  return screen.getByRole('button', { name });
}

async function openBedrock(response: Response) {
  const context = await setup('bedrock');
  context.request.mockResolvedValueOnce(response);
  expect(button('Amazon Bedrock')).toHaveAttribute('aria-pressed', 'true');
  expect(screen.getByText('us-east-1')).toBeInTheDocument();
  await context.search();
  return context;
}

async function selectStaged() {
  const context = await openBedrock(directory());
  await context.user.click(await screen.findByRole('radio', { name: /Operations.*Needs enrollment/ }));
  return context;
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('authenticated Bedrock settings', () => {
  it('registers only an approved, enrolled model and validates and activates the checked revision', async () => {
    const { user, request } = await selectStaged();
    expect(request).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('textbox', { name: 'Approved custody reference' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Register connection' })).not.toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Connection ID' })).toHaveValue(connectionId);
    expect(document.body.innerHTML).not.toContain(first);
    const lookup = fromBinary(ListEligibleCredentialsRequestSchema, request.mock.calls[0]![1]!.body as Uint8Array);
    expect(lookup).toMatchObject({
      parentNodeId,
      providerId: 'bedrock',
      baseUrl: 'https://bedrock-runtime.us-east-1.amazonaws.com',
    });
    request
      .mockResolvedValueOnce(reply(EnrollApprovedCredentialResponseSchema, { secretRef: first }))
      .mockResolvedValueOnce(directory([first]));
    await user.click(button('Enroll credential'));
    expect(await screen.findByRole('radio', { name: /Operations.*Enrolled/ })).toBeChecked();
    const enrollment = fromBinary(EnrollApprovedCredentialRequestSchema, request.mock.calls[1]![1]!.body as Uint8Array);
    expect(enrollment).toEqual(create(EnrollApprovedCredentialRequestSchema, { parentNodeId, secretRef: first }));
    expect(request.mock.calls[2]![1]!.body).toEqual(request.mock.calls[0]![1]!.body);
    const scope = { parentNodeId, connectionId };
    request
      .mockResolvedValueOnce(failure(503, 'unavailable'))
      .mockImplementationOnce(async (_, init) => {
        const { commandId } = fromBinary(RegisterConnectionRequestSchema, init!.body as Uint8Array);
        return reply(RegisterConnectionResponseSchema, {
          ...scope,
          commandId,
          servedModel,
          bindingId: 'binding-a',
          revision: 1n,
        });
      })
      .mockResolvedValueOnce(statusReply({ lifecycle: ProviderConnectionLifecycle.PENDING, revision: 1n }))
      .mockImplementationOnce(async (_, init) => {
        const { commandId } = fromBinary(ValidateConnectionRequestSchema, init!.body as Uint8Array);
        return reply(ValidateConnectionResponseSchema, { ...scope, commandId, revision: 1n, validationId });
      })
      .mockImplementationOnce(async (_, init) => {
        const { commandId } = fromBinary(ActivateConnectionRequestSchema, init!.body as Uint8Array);
        return reply(ActivateConnectionResponseSchema, { ...scope, commandId, revision: 2n, validationId });
      });
    await user.click(button('Register connection'));
    await user.click(await screen.findByRole('button', { name: 'Retry registration' }));
    expect(await screen.findByText('Pending')).toBeInTheDocument();
    expect(request.mock.calls[3]![1]!.body).toEqual(request.mock.calls[4]![1]!.body);
    const registration = fromBinary(RegisterConnectionRequestSchema, request.mock.calls[3]![1]!.body as Uint8Array);
    expect(registration).toMatchObject({ ...scope, secretRef: first, servedModel });
    await user.click(button('Check connection'));
    const validate = await screen.findByRole('button', { name: 'Validate connection' });
    expect(validate).toHaveAccessibleDescription(/may incur a charge/);
    await user.click(validate);
    await user.click(await screen.findByRole('button', { name: 'Activate connection' }));
    expect(await screen.findByText('Active')).toBeInTheDocument();
    expect(screen.getByText(/Session readiness is checked separately/)).toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(8);
  });

  it('uses the chosen approval, clearing it when the connection ID is edited', async () => {
    const other = { ...approval, secretRef: second, displayName: 'Analytics', connectionId: 'analytics' };
    const { user, request } = await openBedrock(directory([second], [approval, other]));
    await user.click(await screen.findByRole('radio', { name: /Analytics/ }));
    expect(button('Register connection')).toHaveAccessibleDescription(/Analytics.*nova-micro.*us-east-1/);
    expect(screen.queryByRole('button', { name: 'Enroll credential' })).not.toBeInTheDocument();
    await user.type(screen.getByRole('textbox', { name: 'Connection ID' }), 'b');
    expect(screen.queryByRole('button', { name: 'Register connection' })).not.toBeInTheDocument();
    expect(request).toHaveBeenCalledTimes(1);
  });

  it('recovers a lost enrollment response with one read and no second write', async () => {
    const { user, request } = await selectStaged();
    request.mockRejectedValueOnce(new Error('private upstream detail')).mockResolvedValueOnce(directory([first]));
    await user.click(button('Enroll credential'));
    expect(await screen.findByRole('button', { name: 'Register connection' })).toBeEnabled();
    expect(request).toHaveBeenCalledTimes(3);
    expect(request.mock.calls[2]![0]).toEqual(request.mock.calls[0]![0]);
    expect(screen.queryByText(/private upstream/)).not.toBeInTheDocument();
  });

  it.each([
    [[], approval],
    [[first], { ...approval, connectionId: 'other' }],
    [[first], { ...approval, servedModel: 'amazon.nova-lite-v1:0' }],
  ] as const)('requires confirmed eligibility for the same approval after enrollment %o %o', async (refs, option) => {
    const { user, request } = await selectStaged();
    request
      .mockResolvedValueOnce(reply(EnrollApprovedCredentialResponseSchema, { secretRef: first }))
      .mockResolvedValueOnce(directory([...refs], [option]));
    await user.click(button('Enroll credential'));
    expect(await screen.findByText(/Enrollment could not be confirmed/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Register connection' })).not.toBeInTheDocument();
    expect(screen.getByRole('radio')).not.toBeChecked();
  });

  it('clears the approval if the session expires while refreshing eligibility', async () => {
    const { user, request } = await selectStaged();
    request
      .mockResolvedValueOnce(reply(EnrollApprovedCredentialResponseSchema, { secretRef: first }))
      .mockResolvedValueOnce(failure(401, 'unauthenticated'));
    await user.click(button('Enroll credential'));
    expect(await screen.findByText(/Sign in to view/)).toBeInTheDocument();
    expect(screen.queryByRole('radio')).not.toBeInTheDocument();
    expect(screen.queryByText(/Operations/)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Register connection' })).not.toBeInTheDocument();
  });

  it('does not reconcile denied enrollment as success', async () => {
    const { user, request } = await selectStaged();
    request.mockResolvedValueOnce(failure(403, 'permission_denied'));
    await user.click(button('Enroll credential'));
    expect(await screen.findByRole('alert')).toHaveTextContent(/permission to enroll/);
    expect(request).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole('button', { name: 'Register connection' })).not.toBeInTheDocument();
  });

  it.each(['provider', 'account', 'project'])('drops a delayed enrollment refresh after %s changes', async (change) => {
    const invalidate = mockSessionChange();
    const { user, request, project } = await selectStaged();
    const delayed = pending();
    request
      .mockResolvedValueOnce(reply(EnrollApprovedCredentialResponseSchema, { secretRef: first }))
      .mockReturnValueOnce(delayed.response);
    await user.click(button('Enroll credential'));
    expect(request).toHaveBeenCalledTimes(3);
    if (change === 'provider') await user.click(button('OpenAI Responses'));
    if (change === 'account') act(invalidate);
    if (change === 'project') await user.type(project, 'b');
    expect(request.mock.calls[2]![1]!.signal?.aborted).toBe(true);
    await act(async () => delayed.resolve(directory([first])));
    expect(screen.queryByRole('radio')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Register connection' })).not.toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Connection ID' })).toHaveValue('');
  });

  it('ignores bare enrolled references without an approved Bedrock option', async () => {
    await openBedrock(directory([first], []));
    expect(await screen.findByText(/No approved Bedrock credentials/)).toBeInTheDocument();
    expect(document.body.innerHTML).not.toContain(first);
  });

  it.each([
    [approval, approval],
    [{ ...approval, connectionId: 'bad.*' }],
    [{ ...approval, servedModel: 'bad model' }],
    [{ ...approval, displayName: '  ' }],
    [{ ...approval, displayName: 'é'.repeat(129) }],
    [{ ...approval, secretRef: 'bad' }],
  ])('rejects a malformed or ambiguous directory %o', async (...entries) => {
    await openBedrock(directory([first], entries));
    expect(await screen.findByRole('alert')).toHaveTextContent(/Could not load credentials/);
    expect(screen.queryByRole('radio')).not.toBeInTheDocument();
  });
});
