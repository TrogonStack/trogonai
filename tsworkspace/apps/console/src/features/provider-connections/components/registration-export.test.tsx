import { fromBinary, isFieldSet, toBinary } from '@bufbuild/protobuf';
import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {
  CredentialBindingConfigurationSchema,
  ProviderConnectionConfigurationSchema,
  ProviderModelOfferingSchema,
  RegisterProviderConnectionSchema,
} from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { createFakeBackend } from '@/fake-backend';
import { renderApp } from '@/test/render-app';

import type { ProviderCredentialScope } from '../client';
import { sha256Digest } from '../domain/digest';

const scope = { parentNodeId: 'platform-team', providerId: 'openai', baseUrl: 'https://api.openai.com/v1' };
const reference = 'A'.repeat(43);

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function readBytes(blob: Blob): Promise<Uint8Array> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(new Uint8Array(reader.result as ArrayBuffer));
    reader.onerror = () => reject(reader.error);
    reader.readAsArrayBuffer(blob);
  });
}

function mockRegistrationDownload() {
  const createObjectURL = vi.fn((_blob: Blob) => 'blob:provider-registration');
  vi.stubGlobal(
    'URL',
    class extends URL {
      static override createObjectURL = createObjectURL;
      static override revokeObjectURL = vi.fn();
    },
  );
  vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {});
  return createObjectURL;
}

async function fillProviderRegistration(user: ReturnType<typeof userEvent.setup>) {
  await user.type(await screen.findByLabelText('Connection id'), 'operator-openai');
  await user.type(screen.getByLabelText('Parent node id'), scope.parentNodeId);
  await user.type(screen.getByLabelText('Binding id'), 'operator-key-1');
  const model = screen.getByLabelText('Model 1 Identifier');
  await user.clear(model);
  await user.type(model, 'gpt-4.1-2025-04-14');
  await user.type(screen.getByLabelText('Model 1 Catalog version'), '1');
  await user.type(screen.getByLabelText('Model 1 Definition digest'), 'b'.repeat(64));
  await user.click(screen.getByRole('checkbox', { name: 'OpenAI Chat Completions' }));
  await user.selectOptions(screen.getByLabelText('OpenAI output limit field'), '0');
}

function custodyReferenceJson(parentNodeId = scope.parentNodeId) {
  return JSON.stringify({
    schema_version: 1,
    parent_node_id: parentNodeId,
    provider_id: scope.providerId,
    base_url: scope.baseUrl,
    secret_ref: reference,
  });
}

function custodyReferenceFile(content: string, read = vi.fn(async () => content)): File {
  const file = new File([content], 'provider-credential-reference.json', { type: 'application/json' });
  Object.defineProperty(file, 'text', { value: read });
  return file;
}

it('exports the provider registration protobuf with the selected custody reference and leaves the demo unchanged', async () => {
  const listEligibleCredentials = vi.fn(async (request: ProviderCredentialScope) =>
    request.parentNodeId === scope.parentNodeId &&
    request.providerId === scope.providerId &&
    request.baseUrl === scope.baseUrl
      ? [
          { secretRef: reference, label: 'Enrolled platform credential' },
          { secretRef: 'invalid-reference', label: 'Invalid directory entry' },
        ]
      : [],
  );
  const backend = createFakeBackend({ latencyMs: 0 });
  Object.assign(backend.providerConnections, { listEligibleCredentials });
  const createObjectURL = mockRegistrationDownload();
  const user = userEvent.setup();

  renderApp('/providers/new?preset=openai', backend);
  await fillProviderRegistration(user);
  const credential = screen.getByRole('combobox', { name: 'Custody credential' });
  await screen.findByRole('option', { name: 'Enrolled platform credential' });
  expect(screen.queryByRole('option', { name: 'Invalid directory entry' })).not.toBeInTheDocument();
  expect(screen.queryByRole('textbox', { name: 'Secret reference' })).not.toBeInTheDocument();
  await user.selectOptions(credential, reference);

  const endpoint = screen.getByLabelText('Base URL');
  const download = screen.getByRole('button', { name: 'Download provider registration' });
  await user.clear(endpoint);
  await user.type(endpoint, 'https://other.example.com/v1');
  await user.click(download);
  expect(await screen.findByText('Select an eligible custody credential for this endpoint.')).toBeInTheDocument();
  expect(createObjectURL).not.toHaveBeenCalled();

  await user.clear(endpoint);
  await user.type(endpoint, scope.baseUrl);
  await screen.findByRole('option', { name: 'Enrolled platform credential' });
  await user.selectOptions(credential, reference);
  await user.click(download);
  await waitFor(() => expect(createObjectURL).toHaveBeenCalledOnce());

  expect(listEligibleCredentials).toHaveBeenLastCalledWith(scope);
  const bytes = await readBytes(createObjectURL.mock.calls[0]![0]);
  const registration = fromBinary(RegisterProviderConnectionSchema, bytes).registration!;
  const configuration = registration.configuration!;
  const offering = configuration.allowedModels[0]!;
  expect(offering.identifier?.value).toBe('gpt-4.1-2025-04-14');
  const revisionField = ProviderModelOfferingSchema.field.providerRevision;
  expect(isFieldSet(offering, revisionField)).toBe(false);
  expect(isFieldSet(configuration, ProviderConnectionConfigurationSchema.field.openAiOutputLimitField)).toBe(false);
  const binding = registration.initialBinding!;
  expect(binding.configuration?.authentication).toMatchObject({
    case: 'storedApiKey',
    value: { secretRef: { value: reference } },
  });
  expect(registration.configurationBytes).toEqual(
    toBinary(ProviderConnectionConfigurationSchema, registration.configuration!),
  );
  expect(binding.configurationBytes).toEqual(toBinary(CredentialBindingConfigurationSchema, binding.configuration!));
  expect(registration.configurationDigest).toEqual(await sha256Digest(registration.configurationBytes));
  expect(binding.configurationDigest).toEqual(await sha256Digest(binding.configurationBytes));
  expect(await backend.providerConnections.get('operator-openai')).toBeUndefined();
});

it('exports an imported custody reference and clears it after the route changes', async () => {
  const createObjectURL = mockRegistrationDownload();
  const user = userEvent.setup();
  const { client } = renderApp('/providers/new?preset=openai');
  await fillProviderRegistration(user);

  const importInput = screen.getByLabelText('Import custody reference');
  const secretRef = screen.getByRole('textbox', { name: 'Secret reference' });
  const download = screen.getByRole('button', { name: 'Download provider registration' });
  await user.upload(importInput, custodyReferenceFile(custodyReferenceJson()));
  await waitFor(() => expect(secretRef).toHaveValue(reference));
  expect(importInput).toHaveValue('');
  await user.click(screen.getByRole('button', { name: 'Register connection' }));
  expect(
    await screen.findByText('Download the provider registration to use the imported custody reference.'),
  ).toBeInTheDocument();
  expect(await client.get('operator-openai')).toBeUndefined();
  await user.click(download);
  await waitFor(() => expect(createObjectURL).toHaveBeenCalledOnce());

  const bytes = await readBytes(createObjectURL.mock.calls[0]![0]);
  const registration = fromBinary(RegisterProviderConnectionSchema, bytes).registration;
  expect(registration?.initialBinding?.configuration?.authentication).toMatchObject({
    case: 'storedApiKey',
    value: { secretRef: { value: reference } },
  });

  const parent = screen.getByLabelText('Parent node id');
  await user.clear(parent);
  await user.type(parent, 'different-team');
  expect(secretRef).toHaveValue('');
  await user.click(download);
  expect(createObjectURL).toHaveBeenCalledOnce();
});

it('rejects the wrong scope, invalid references and oversized files before selecting a credential', async () => {
  const user = userEvent.setup();
  renderApp('/providers/new?preset=openai');
  await user.type(await screen.findByLabelText('Parent node id'), scope.parentNodeId);

  const input = screen.getByLabelText('Import custody reference');
  const secretRef = screen.getByRole('textbox', { name: 'Secret reference' });
  await user.upload(input, custodyReferenceFile(custodyReferenceJson('different-team')));
  expect(
    await screen.findByText('The custody reference does not match this parent, provider and endpoint.'),
  ).toBeInTheDocument();
  expect(secretRef).toHaveValue('');
  await user.upload(input, custodyReferenceFile(custodyReferenceJson().replace(reference, 'invalid-reference')));
  expect(await screen.findByText('Choose a valid custody reference JSON file.')).toBeInTheDocument();
  expect(secretRef).toHaveValue('');

  const oversized = ' '.repeat(4097);
  const read = vi.fn(async () => oversized);
  await user.upload(input, custodyReferenceFile(oversized, read));
  expect(await screen.findByText('The custody reference file exceeds 4 KiB.')).toBeInTheDocument();
  expect(read).not.toHaveBeenCalled();
  expect(secretRef).toHaveValue('');
});

it('ignores a pending import when a route change is reverted before the file finishes reading', async () => {
  const user = userEvent.setup();
  renderApp('/providers/new?preset=openai');
  const parent = await screen.findByLabelText('Parent node id');
  await user.type(parent, scope.parentNodeId);

  const content = custodyReferenceJson();
  let finishRead!: (content: string) => void;
  const result = new Promise<string>((resolve) => {
    finishRead = resolve;
  });
  const read = vi.fn(() => result);
  await user.upload(screen.getByLabelText('Import custody reference'), custodyReferenceFile(content, read));
  expect(read).toHaveBeenCalledOnce();
  await user.clear(parent);
  await user.type(parent, scope.parentNodeId);
  await act(async () => finishRead(content));

  expect(screen.getByRole('textbox', { name: 'Secret reference' })).toHaveValue('');
  expect(screen.queryByText('Imported custody reference selected for provider registration.')).not.toBeInTheDocument();
});
