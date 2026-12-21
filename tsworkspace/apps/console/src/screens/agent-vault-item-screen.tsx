import { useNavigate } from '@tanstack/react-router';
import { KeyRoundIcon, PencilIcon, PowerIcon, ShieldPlusIcon, Trash2Icon } from 'lucide-react';
import { useState } from 'react';

import { BackLink } from '@/components/back-link';
import { DetailHeader } from '@/components/detail-header';
import { FaultAlert } from '@/components/fault-alert';
import { NotFoundState } from '@/components/not-found-state';
import { Button } from '@/components/ui/button';
import { Skeleton } from '@/components/ui/skeleton';
import { useNotify } from '@/components/ui/toaster';
import { AttemptsTable } from '@/features/agent-vault/components/attempts-table';
import { ItemKindLabel, ItemLifecycleBadge } from '@/features/agent-vault/components/badges';
import { GrantsTable } from '@/features/agent-vault/components/grants-table';
import {
  DestroyItemDialog,
  GrantUseDialog,
  ReplaceSecretDialog,
  ReviseHintDialog,
  RevokeGrantDialog,
} from '@/features/agent-vault/components/item-dialogs';
import { itemKindLabels } from '@/features/agent-vault/domain/labels';
import { replacementFailureLabels } from '@/features/agent-vault/domain/labels';
import type { CardReplacement, VaultUseGrantEntry } from '@/features/agent-vault/domain/view';
import {
  useAttemptsQuery,
  useDisableItem,
  useEnableItem,
  useGrantsQuery,
  useItemQuery,
  useRequestUse,
} from '@/features/agent-vault/queries';

type Dialog = 'replace' | 'hint' | 'grant' | 'destroy';

function Section({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className="flex flex-col gap-3" aria-label={title}>
      <h2 className="text-base font-semibold">{title}</h2>
      {children}
    </section>
  );
}

export function AgentVaultItemScreen({ itemId }: { itemId: string }) {
  const query = useItemQuery(itemId);
  const grantsQuery = useGrantsQuery();
  const attemptsQuery = useAttemptsQuery(itemId);
  const disable = useDisableItem();
  const enable = useEnableItem();
  const requestUse = useRequestUse();
  const notify = useNotify();
  const navigate = useNavigate();
  const [dialog, setDialog] = useState<Dialog | undefined>();
  const [revoking, setRevoking] = useState<VaultUseGrantEntry | undefined>();

  const back = <BackLink to="/agent-vault">Agent Vault</BackLink>;

  if (query.isPending) {
    return (
      <div role="status" aria-busy="true" className="flex flex-col gap-3">
        <span className="sr-only">Loading item</span>
        <Skeleton className="h-6 w-64" />
        <Skeleton className="h-3 w-40" />
      </div>
    );
  }
  if (query.isError) return <FaultAlert error={query.error} title="Could not load the item" />;
  const item = query.data;
  if (!item) {
    return (
      <NotFoundState back={back} title="Item not found">
        No vault item has the id <span className="font-mono">{itemId}</span>.
      </NotFoundState>
    );
  }

  const grants = (grantsQuery.data ?? []).filter((grant) => grant.itemId === item.itemId);
  const canDestroy = item.lifecycle === 'disabled' || item.lifecycle === 'write_aborted';
  const toggling = disable.isPending || enable.isPending;

  const toggle = () => {
    const mutation = item.lifecycle === 'active' ? disable : enable;
    mutation.mutate(item.itemId, {
      onSuccess: () => notify.success(item.lifecycle === 'active' ? 'Item disabled' : 'Item enabled', item.label),
      onError: (error) => notify.failure('Update failed', error.message),
    });
  };

  const simulate = (grant: VaultUseGrantEntry) => {
    requestUse.mutate(
      { agentId: grant.agentId, sessionId: 'console_demo', itemId: item.itemId, useKind: grant.useKind },
      {
        onSuccess: (attempt) =>
          attempt.status === 'succeeded'
            ? notify.success('Use succeeded', grant.agentName)
            : notify.failure('Use failed', grant.agentName),
        onError: (error) => notify.failure('Use rejected', error.message),
      },
    );
  };

  return (
    <div className="flex flex-col gap-6">
      <div>{back}</div>
      <DetailHeader
        title={item.label}
        status={<ItemLifecycleBadge lifecycle={item.lifecycle} />}
        titleAside={<ItemKindLabel kind={item.kind} />}
        identifier={<span className="font-mono">{item.itemId}</span>}
        copyValue={item.itemId}
        copyLabel="Copy item id"
        facts={[itemKindLabels[item.kind]]}
        actions={
          <div className="flex flex-wrap items-center gap-2">
            {item.lifecycle === 'active' || item.lifecycle === 'disabled' ? (
              <Button type="button" variant="outline" disabled={toggling} onClick={toggle}>
                <PowerIcon data-icon="inline-start" />
                {item.lifecycle === 'active' ? 'Disable' : 'Enable'}
              </Button>
            ) : null}
            {item.lifecycle === 'active' && item.kind !== 'contact' ? (
              <Button type="button" variant="outline" onClick={() => setDialog('replace')}>
                <KeyRoundIcon data-icon="inline-start" />
                {item.kind === 'payment_card' ? 'Replace card' : 'Replace secret'}
              </Button>
            ) : null}
            {item.lifecycle === 'active' || item.lifecycle === 'disabled' ? (
              <Button type="button" variant="outline" onClick={() => setDialog('hint')}>
                <PencilIcon data-icon="inline-start" />
                Revise hint
              </Button>
            ) : null}
            {item.lifecycle === 'active' ? (
              <Button type="button" onClick={() => setDialog('grant')}>
                <ShieldPlusIcon data-icon="inline-start" />
                Grant use
              </Button>
            ) : null}
            {canDestroy ? (
              <Button type="button" variant="outline" onClick={() => setDialog('destroy')}>
                <Trash2Icon data-icon="inline-start" />
                Destroy
              </Button>
            ) : null}
          </div>
        }
      />
      <Section title="Details">
        <dl className="border-border bg-card grid gap-x-6 gap-y-3 rounded-lg border p-4 text-[13px] sm:grid-cols-2">
          {item.profile.map((field) => (
            <div key={field.label} className="flex flex-col gap-0.5">
              <dt className="text-muted-foreground text-xs">{field.label}</dt>
              <dd>{field.value || '-'}</dd>
            </div>
          ))}
          {item.replacement ? (
            <div className="flex flex-col gap-0.5">
              <dt className="text-muted-foreground text-xs">Card replacement</dt>
              <dd>{replacementText(item.replacement)}</dd>
            </div>
          ) : null}
          {item.websites.length > 0 ? (
            <div className="flex flex-col gap-0.5">
              <dt className="text-muted-foreground text-xs">Websites</dt>
              <dd>{item.websites.join(', ')}</dd>
            </div>
          ) : null}
          {item.variableName ? (
            <div className="flex flex-col gap-0.5">
              <dt className="text-muted-foreground text-xs">Variable</dt>
              <dd className="font-mono text-xs">{item.variableName}</dd>
            </div>
          ) : null}
          {item.lastFour ? (
            <div className="flex flex-col gap-0.5">
              <dt className="text-muted-foreground text-xs">Card</dt>
              <dd>{item.secondary}</dd>
            </div>
          ) : null}
          {item.secretVersion === undefined ? null : (
            <div className="flex flex-col gap-0.5">
              <dt className="text-muted-foreground text-xs">Secret</dt>
              <dd className="font-mono text-xs">Stored, version {item.secretVersion}. Write-only.</dd>
            </div>
          )}
          <div className="flex flex-col gap-0.5 sm:col-span-2">
            <dt className="text-muted-foreground text-xs">Usage hint</dt>
            <dd>{item.usageHint || 'No hint.'}</dd>
          </div>
        </dl>
      </Section>
      <Section title="Grants">
        {grantsQuery.error ? <FaultAlert error={grantsQuery.error} title="Could not load grants" /> : null}
        <GrantsTable grants={grants} onRevoke={setRevoking} onSimulate={simulate} simulating={requestUse.isPending} />
      </Section>
      <Section title="Attempts">
        {attemptsQuery.error ? <FaultAlert error={attemptsQuery.error} title="Could not load attempts" /> : null}
        <AttemptsTable attempts={attemptsQuery.data ?? []} />
      </Section>
      <ReplaceSecretDialog
        item={item}
        open={dialog === 'replace'}
        onOpenChange={(open) => !open && setDialog(undefined)}
      />
      <ReviseHintDialog item={item} open={dialog === 'hint'} onOpenChange={(open) => !open && setDialog(undefined)} />
      <GrantUseDialog item={item} open={dialog === 'grant'} onOpenChange={(open) => !open && setDialog(undefined)} />
      <DestroyItemDialog
        item={item}
        open={dialog === 'destroy'}
        onOpenChange={(open) => !open && setDialog(undefined)}
        onDestroyed={() => void navigate({ to: '/agent-vault' })}
      />
      {revoking ? (
        <RevokeGrantDialog grant={revoking} open onOpenChange={(open) => !open && setRevoking(undefined)} />
      ) : null}
    </div>
  );
}

function replacementText(replacement: CardReplacement): string {
  if (replacement.status === 'in_progress')
    return 'Verifying the new card. The current card stays in use until it is approved.';
  const reason = replacementFailureLabels[replacement.reason] ?? replacement.reason;
  return `The new card was not accepted (${reason}). The previous card is still in use.`;
}
