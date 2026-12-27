import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';

import { useCurrentProjectId } from '@/features/projects/current-project';
import type { ProjectId } from '@/features/projects/domain/project-id';
import { projectKeys } from '@/features/projects/queries';

import type {
  AddContactInput,
  AddEnvironmentSecretInput,
  AddLoginInput,
  AddPaymentCardInput,
  CardCaptureInput,
  CardCaptureHandle,
  GrantUseInput,
  ReplaceSecretInput,
  RequestUseInput,
} from './client';
import { useAgentVaultClient } from './context';

const root = ['agent-vault'] as const;

export const agentVaultKeys = {
  all: root,
  vault: (project: ProjectId | undefined) => [...root, project, 'vault'] as const,
  items: (project: ProjectId | undefined) => [...root, project, 'items'] as const,
  item: (project: ProjectId | undefined, id: string) => [...root, project, 'item', id] as const,
  grants: (project: ProjectId | undefined) => [...root, project, 'grants'] as const,
  attempts: (project: ProjectId | undefined, itemId: string | undefined) =>
    [...root, project, 'attempts', itemId ?? 'all'] as const,
  identity: (project: ProjectId | undefined) => [...root, project, 'identity'] as const,
  agents: (project: ProjectId | undefined) => [...root, project, 'agents'] as const,
};

/** Who is signed in. Never retried and never cached for long, so a sign-in or sign-out shows on the next look. */
export function useIdentityQuery() {
  const client = useAgentVaultClient();
  const project = useCurrentProjectId();
  return useQuery({
    enabled: project !== undefined,
    queryKey: agentVaultKeys.identity(project),
    queryFn: () => client.whoAmI(),
    retry: false,
    staleTime: 0,
  });
}

export function useVaultQuery() {
  const client = useAgentVaultClient();
  const project = useCurrentProjectId();
  return useQuery({
    enabled: project !== undefined,
    queryKey: agentVaultKeys.vault(project),
    queryFn: async () => (await client.getVault()) ?? null,
  });
}

export function useItemsQuery() {
  const client = useAgentVaultClient();
  const project = useCurrentProjectId();
  return useQuery({
    enabled: project !== undefined,
    queryKey: agentVaultKeys.items(project),
    queryFn: () => client.listItems(),
  });
}

export function useItemQuery(itemId: string) {
  const client = useAgentVaultClient();
  const project = useCurrentProjectId();
  return useQuery({
    enabled: project !== undefined,
    queryKey: agentVaultKeys.item(project, itemId),
    queryFn: async () => (await client.getItem(itemId)) ?? null,
  });
}

export function useGrantsQuery() {
  const client = useAgentVaultClient();
  const project = useCurrentProjectId();
  return useQuery({
    enabled: project !== undefined,
    queryKey: agentVaultKeys.grants(project),
    queryFn: () => client.listGrants(),
  });
}

export function useAttemptsQuery(itemId?: string) {
  const client = useAgentVaultClient();
  const project = useCurrentProjectId();
  return useQuery({
    enabled: project !== undefined,
    queryKey: agentVaultKeys.attempts(project, itemId),
    queryFn: () => client.listAttempts(itemId),
  });
}

export function useAgentsQuery() {
  const client = useAgentVaultClient();
  const project = useCurrentProjectId();
  return useQuery({
    enabled: project !== undefined,
    queryKey: agentVaultKeys.agents(project),
    queryFn: () => client.listAgents(),
  });
}

function useInvalidatingMutation<TVariables, TResult>(mutationFn: (variables: TVariables) => Promise<TResult>) {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn,
    onSettled: () =>
      Promise.all([
        queryClient.invalidateQueries({ queryKey: agentVaultKeys.all }),
        queryClient.invalidateQueries({ queryKey: projectKeys.allResources() }),
      ]),
  });
}

export function useOpenVault() {
  const client = useAgentVaultClient();
  return useInvalidatingMutation(() => client.openVault());
}

export function useCloseVault() {
  const client = useAgentVaultClient();
  return useInvalidatingMutation(() => client.closeVault());
}

export function useAddLogin() {
  const client = useAgentVaultClient();
  return useInvalidatingMutation((input: AddLoginInput) => client.addLogin(input));
}

export function useAddContact() {
  const client = useAgentVaultClient();
  return useInvalidatingMutation((input: AddContactInput) => client.addContact(input));
}

export function useAddEnvironmentSecret() {
  const client = useAgentVaultClient();
  return useInvalidatingMutation((input: AddEnvironmentSecretInput) => client.addEnvironmentSecret(input));
}

export interface AddCardInput {
  /** Plain fields for the demo backend, or a handle already confirmed in the provider's frame. */
  readonly capture: CardCaptureInput | CardCaptureHandle;
  readonly cardholderName: string;
  readonly nickname: string;
  readonly billingAddress: string;
  readonly usageHint: string;
}

/** Capture, then tokenize and verify, then store. The plaintext leaves this call as one argument. */
export function useAddPaymentCard() {
  const client = useAgentVaultClient();
  return useInvalidatingMutation(async ({ capture, ...rest }: AddCardInput) => {
    const handle = 'handle' in capture ? capture : await client.captureCard(capture);
    const input: AddPaymentCardInput = { capture: handle, ...rest };
    return client.addPaymentCard(input);
  });
}

export function useReplaceSecret() {
  const client = useAgentVaultClient();
  return useInvalidatingMutation(
    async (input: { itemId: string } & ({ secret: string } | { card: CardCaptureInput | CardCaptureHandle })) => {
      if ('card' in input) {
        const capture = 'handle' in input.card ? input.card : await client.captureCard(input.card);
        return client.replaceSecret({ itemId: input.itemId, kind: 'capture', capture } satisfies ReplaceSecretInput);
      }
      return client.replaceSecret({ itemId: input.itemId, kind: 'secret', secret: input.secret });
    },
  );
}

export function useReviseHint() {
  const client = useAgentVaultClient();
  return useInvalidatingMutation(({ itemId, usageHint }: { itemId: string; usageHint: string }) =>
    client.reviseHint(itemId, usageHint),
  );
}

export function useDisableItem() {
  const client = useAgentVaultClient();
  return useInvalidatingMutation((itemId: string) => client.disableItem(itemId));
}

export function useEnableItem() {
  const client = useAgentVaultClient();
  return useInvalidatingMutation((itemId: string) => client.enableItem(itemId));
}

export function useDestroyItem() {
  const client = useAgentVaultClient();
  return useInvalidatingMutation((itemId: string) => client.destroyItem(itemId));
}

export function useGrantUse() {
  const client = useAgentVaultClient();
  return useInvalidatingMutation((input: GrantUseInput) => client.grantUse(input));
}

export function useRevokeGrant() {
  const client = useAgentVaultClient();
  return useInvalidatingMutation((grantId: string) => client.revokeGrant(grantId));
}

export function useRequestUse() {
  const client = useAgentVaultClient();
  return useInvalidatingMutation((input: RequestUseInput) => client.requestUse(input));
}
