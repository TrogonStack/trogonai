import { useQuery } from '@tanstack/react-query';

import { SelectField } from '@/components/field';
import { isOpaqueRef } from '@/features/secrets/domain/secret-ref';

import type { ProviderCredentialScope } from '../client';
import { useProviderConnectionsClient } from '../context';
import { isValidBaseUrl } from '../domain/validation';

export function credentialScope(
  parentNodeId: string,
  providerId: string,
  baseUrl: string,
): ProviderCredentialScope | undefined {
  const scope = { parentNodeId: parentNodeId.trim(), providerId: providerId.trim(), baseUrl: baseUrl.trim() };
  return scope.parentNodeId && scope.providerId && isValidBaseUrl(scope.baseUrl) ? scope : undefined;
}

export function CustodyCredentialPicker({
  id,
  scope,
  value,
  importedReference,
  onChange,
  error,
}: {
  id: string;
  scope: ProviderCredentialScope | undefined;
  value: string;
  importedReference?: string;
  onChange: (reference: string) => void;
  error?: string;
}) {
  const client = useProviderConnectionsClient();
  const credentials = useQuery({
    queryKey: ['provider-connections', 'eligible-credentials', scope],
    enabled: scope !== undefined && client.listEligibleCredentials !== undefined,
    gcTime: 0,
    queryFn: async () => {
      if (!scope || !client.listEligibleCredentials) return [];
      return client.listEligibleCredentials(scope);
    },
  });
  const listed = (credentials.data ?? []).filter(
    (entry) => isOpaqueRef(entry.secretRef) && Boolean(entry.label.trim()),
  );
  const eligible = importedReference
    ? [{ secretRef: importedReference, label: 'Imported custody reference' }, ...listed]
    : listed;
  const options = [
    { value: '', label: 'Select an enrolled credential' },
    ...Array.from(new Map(eligible.map(({ secretRef, label }) => [secretRef, { value: secretRef, label }])).values()),
  ];
  const selected = eligible.some((entry) => entry.secretRef === value) ? value : '';
  const hint = !scope
    ? 'Enter the parent, provider and HTTPS endpoint to find eligible credentials.'
    : credentials.isLoading
      ? 'Loading eligible credentials.'
      : credentials.isError
        ? 'Eligible credentials are unavailable.'
        : eligible.length === 0
          ? 'No credentials are eligible for this connection.'
          : 'The key remains in custody.';

  return (
    <SelectField
      id={id}
      label="Custody credential"
      value={selected}
      options={options}
      onChange={onChange}
      disabled={
        !scope || eligible.length === 0 || (!importedReference && (credentials.isFetching || credentials.isError))
      }
      error={error}
      hint={hint}
      className="md:col-span-2"
    />
  );
}
