import { z } from 'zod';

import { SECRET_REF_LENGTH, isOpaqueRef } from '@/features/secrets/domain/secret-ref';

import type { ProviderCredentialScope } from '../client';

const MAX_REFERENCE_FILE_BYTES = 4096;

const referenceFileSchema = z.strictObject({
  schema_version: z.literal(1),
  parent_node_id: z.string(),
  provider_id: z.string(),
  base_url: z.string(),
  secret_ref: z.string().length(SECRET_REF_LENGTH).refine(isOpaqueRef),
});

export async function readCustodyReference(file: File, scope: ProviderCredentialScope): Promise<string> {
  if (file.size > MAX_REFERENCE_FILE_BYTES) {
    throw new Error('The custody reference file exceeds 4 KiB.');
  }

  let decoded: unknown;
  try {
    decoded = JSON.parse(await file.text());
  } catch {
    throw new Error('Choose a valid custody reference JSON file.');
  }

  const parsed = referenceFileSchema.safeParse(decoded);
  if (!parsed.success) throw new Error('Choose a valid custody reference JSON file.');

  const reference = parsed.data;
  if (
    reference.parent_node_id !== scope.parentNodeId ||
    reference.provider_id !== scope.providerId ||
    reference.base_url !== scope.baseUrl
  ) {
    throw new Error('The custody reference does not match this parent, provider and endpoint.');
  }
  return reference.secret_ref;
}
