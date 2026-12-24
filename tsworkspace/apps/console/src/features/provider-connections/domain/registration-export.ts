import { toBinary } from '@bufbuild/protobuf';
import {
  AuthorizationScheme,
  ProviderAccessScope,
  ProviderProtocol,
  ProviderRoutingEligibility,
  RegisterProviderConnectionSchema,
} from '@trogonai/proto';

import { isOpaqueRef } from '@/features/secrets/domain/secret-ref';

import { buildRegistration, type RegistrationDraft } from './draft';

export function providerRegistrationIssue(draft: RegistrationDraft): string | undefined {
  if (draft.accessScope !== ProviderAccessScope.MANAGED || draft.endpoint.kind !== 'network') {
    return 'Provider registration requires a managed network endpoint.';
  }
  if (draft.providerId !== 'openai' || draft.endpoint.baseUrl !== 'https://api.openai.com/v1') {
    return 'Provider validation requires the official OpenAI API endpoint.';
  }
  if (draft.protocols.length !== 1 || draft.protocols[0] !== ProviderProtocol.OPENAI_RESPONSES) {
    return 'Select OpenAI Responses as the only protocol for this provider registration.';
  }
  if (draft.models.length !== 1 || !draft.models[0]?.catalogPin) {
    return 'Select exactly one model with a catalog pin for this provider registration.';
  }
  if (draft.routingPolicy.eligibility !== ProviderRoutingEligibility.ENABLED) {
    return 'Enable routing eligibility for this provider registration.';
  }
  const model = draft.models[0];
  if (!model || !/^[A-Za-z0-9._-]+-\d{4}-\d{2}-\d{2}$/.test(model.identifier)) {
    return 'Enter the exact dated OpenAI model identifier.';
  }
  if (model.providerRevision && model.providerRevision !== model.identifier) {
    return 'Use the same dated identifier for the provider revision.';
  }
  const binding = draft.binding.authentication;
  if (binding.kind !== 'stored-api-key' || binding.authorization !== AuthorizationScheme.BEARER_TOKEN) {
    return 'Select a stored API key with bearer authorization.';
  }
  if (!isOpaqueRef(binding.secretRef)) {
    return 'Enter the 43-character reference issued by custody.';
  }
  return undefined;
}

export async function encodeProviderRegistration(draft: RegistrationDraft): Promise<Uint8Array> {
  const issue = providerRegistrationIssue(draft);
  if (issue) throw new Error(issue);
  return toBinary(RegisterProviderConnectionSchema, await buildRegistration(draft));
}
