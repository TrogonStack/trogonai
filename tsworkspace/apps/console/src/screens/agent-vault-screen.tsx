import { VaultIcon } from 'lucide-react';
import { useState } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { PageHeader } from '@/components/page-header';
import { Button } from '@/components/ui/button';
import { useNotify } from '@/components/ui/toaster';
import { AddItemMenu } from '@/features/agent-vault/components/add-item-menu';
import { IdentityNotice } from '@/features/agent-vault/components/identity-notice';
import { CloseVaultDialog } from '@/features/agent-vault/components/item-dialogs';
import { ItemList, ItemListSkeleton } from '@/features/agent-vault/components/item-list';
import { useItemsQuery, useOpenVault, useVaultQuery } from '@/features/agent-vault/queries';

export function AgentVaultScreen() {
  const vault = useVaultQuery();
  const items = useItemsQuery();
  const open = useOpenVault();
  const notify = useNotify();
  const [closing, setClosing] = useState(false);
  const error = vault.error ?? items.error;
  const isOpen = vault.data?.open === true;

  return (
    <div className="flex flex-col gap-6">
      <PageHeader
        eyebrow="Secret management"
        title="Agent Vault"
        description="Logins, cards, contact info and environment secrets that are yours. Agents use them only where you grant it, and a value is never shown after you save it."
        actions={
          isOpen ? (
            <>
              <Button type="button" variant="outline" size="lg" onClick={() => setClosing(true)}>
                Close vault
              </Button>
              <AddItemMenu />
            </>
          ) : undefined
        }
      />
      <IdentityNotice />
      {error ? <FaultAlert error={error} title="Could not load the vault" /> : null}
      <FaultAlert error={open.error} title="The vault could not be opened" />
      {vault.isPending || items.isPending ? (
        error ? null : (
          <ItemListSkeleton />
        )
      ) : isOpen ? (
        <ItemList entries={items.data ?? []} />
      ) : (
        <div className="border-border bg-card flex flex-col items-start gap-3 rounded-lg border p-6">
          <VaultIcon className="text-muted-foreground size-5" aria-hidden="true" />
          <p className="text-[13px]">
            {vault.data
              ? 'Your vault is closed. Open it to add items again.'
              : 'You have no vault in this project yet.'}
          </p>
          <Button
            type="button"
            disabled={open.isPending}
            onClick={() => open.mutate(undefined, { onSuccess: () => notify.success('Vault opened') })}
          >
            {open.isPending ? 'Opening...' : 'Open vault'}
          </Button>
        </div>
      )}
      <CloseVaultDialog open={closing} onOpenChange={setClosing} />
    </div>
  );
}
