import { fromBinary, isFieldSet, toBinary } from '@bufbuild/protobuf';
import { screen, waitFor } from '@testing-library/react';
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

it('exports the gateway protobuf with the selected custody reference and leaves the demo unchanged', async () => {
  const scope = { parentNodeId: 'platform-team', providerId: 'openai', baseUrl: 'https://api.openai.com/v1' };
  const reference = 'A'.repeat(43);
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
  const createObjectURL = vi.fn((_blob: Blob) => 'blob:provider-registration');
  vi.stubGlobal(
    'URL',
    class extends URL {
      static override createObjectURL = createObjectURL;
      static override revokeObjectURL = vi.fn();
    },
  );
  vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {});
  const user = userEvent.setup();

  renderApp('/providers/new?preset=openai', backend);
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
  const credential = screen.getByRole('combobox', { name: 'Custody credential' });
  await screen.findByRole('option', { name: 'Enrolled platform credential' });
  expect(screen.queryByRole('option', { name: 'Invalid directory entry' })).not.toBeInTheDocument();
  expect(screen.queryByRole('textbox', { name: 'Secret reference' })).not.toBeInTheDocument();
  await user.selectOptions(credential, reference);

  const endpoint = screen.getByLabelText('Base URL');
  const download = screen.getByRole('button', { name: 'Download gateway registration' });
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
