import { ShieldAlertIcon, Trash2Icon, VaultIcon } from 'lucide-react';
import { useRef, useState } from 'react';

import { ConfirmDialog } from '@/components/confirm-dialog';
import { FieldShell, SelectField, TextField } from '@/components/field';
import { Textarea } from '@/components/ui/textarea';
import { useNotify } from '@/components/ui/toaster';
import { useOnOpen } from '@/components/use-on-open';

import { useCardCaptureMode } from '../capture/context';
import { useKindLabels } from '../domain/labels';
import { useKindOf } from '../domain/types';
import type { VaultItemDetail, VaultUseGrantEntry } from '../domain/view';
import {
  cardNumberError,
  expiryError,
  hasErrors,
  hintError,
  parseExpiry,
  requiredError,
  securityCodeError,
} from '../forms';
import {
  useAgentsQuery,
  useCloseVault,
  useDestroyItem,
  useGrantUse,
  useReplaceSecret,
  useReviseHint,
  useRevokeGrant,
} from '../queries';
import { FormDialog } from './form-dialog';
import { HostedCardField, type HostedCardController } from './hosted-card-field';
import { SecretField } from './secret-field';

interface OpenProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
}

/** Replacing a secret is a new write. The current value is never read back. */
export function ReplaceSecretDialog({ item, open, onOpenChange }: OpenProps & { item: VaultItemDetail }) {
  const replace = useReplaceSecret();
  const notify = useNotify();
  const isCard = item.kind === 'payment_card';
  const captureMode = useCardCaptureMode();
  const hosted = isCard && captureMode.kind === 'hosted';
  // Without a configured provider key a card cannot be captured through the service.
  const cardReplaceUnavailable = isCard && captureMode.kind === 'unconfigured';
  const controller = useRef<HostedCardController | undefined>(undefined);
  const [cardholderName, setCardholderName] = useState('');
  const [captureError, setCaptureError] = useState<unknown>();
  const [secret, setSecret] = useState('');
  const [number, setNumber] = useState('');
  const [expiry, setExpiry] = useState('');
  const [code, setCode] = useState('');
  const [attempted, setAttempted] = useState(false);

  const errors = isCard
    ? hosted
      ? { name: requiredError(cardholderName, 'The name on the card is required.') }
      : { number: cardNumberError(number), expiry: expiryError(expiry), code: securityCodeError(code) }
    : { secret: requiredError(secret, 'A new secret value is required.') };

  const reset = () => {
    replace.reset();
    setAttempted(false);
    setCaptureError(undefined);
    setCardholderName('');
    setSecret('');
    setNumber('');
    setExpiry('');
    setCode('');
  };
  const change = (next: boolean) => {
    if (!next) reset();
    onOpenChange(next);
  };
  const submit = async () => {
    setAttempted(true);
    setCaptureError(undefined);
    if (hasErrors(errors)) return;
    try {
      if (hosted) {
        let handle;
        try {
          // The card is confirmed inside the provider's frame; only the handle comes back.
          handle = await (controller.current?.confirm(cardholderName) ??
            Promise.reject(new Error('The card form is still loading.')));
        } catch (error) {
          setCaptureError(error);
          return;
        }
        await replace.mutateAsync({ itemId: item.itemId, card: handle });
        notify.success('Card replacement started', item.label);
        change(false);
        return;
      }
      if (isCard) {
        const parsed = parseExpiry(expiry);
        if (!parsed) return;
        const card = { number, expiryMonth: parsed.month, expiryYear: parsed.year, securityCode: code };
        setNumber('');
        setCode('');
        await replace.mutateAsync({ itemId: item.itemId, card });
      } else {
        const value = secret;
        setSecret('');
        await replace.mutateAsync({ itemId: item.itemId, secret: value });
      }
      notify.success('Secret replaced', item.label);
      change(false);
    } catch {
      return;
    }
  };
  const shown = (key: string) => (attempted ? (errors as Record<string, string | undefined>)[key] : undefined);

  return (
    <FormDialog
      open={open}
      onOpenChange={change}
      title={isCard ? 'Replace card' : 'Replace secret'}
      description={
        hosted
          ? 'The new card is captured and tokenized by the payment processor. The current card keeps working until then, and its token is forgotten afterwards.'
          : 'This writes a new value. The current value is never shown, and agents use the new one from the next use.'
      }
      submitLabel="Replace"
      pendingLabel="Replacing..."
      pending={replace.isPending}
      error={replace.error ?? captureError}
      errorTitle="The replacement was rejected"
      onSubmit={() => void submit()}
      submitDisabled={cardReplaceUnavailable}
    >
      {cardReplaceUnavailable ? (
        <p role="alert" className="text-muted-foreground text-sm">
          Card capture is not configured. Set VITE_TROGONAI_AGENT_VAULT_CARD_PUBLISHABLE_KEY to replace a card.
        </p>
      ) : hosted && captureMode.kind === 'hosted' ? (
        <>
          <HostedCardField
            id="replace-hosted"
            label="New card"
            capture={captureMode.capture}
            onController={(next) => {
              controller.current = next;
            }}
          />
          <TextField
            id="replace-name"
            label="Name on card"
            value={cardholderName}
            onChange={setCardholderName}
            error={shown('name')}
          />
        </>
      ) : isCard ? (
        <>
          <SecretField
            id="replace-number"
            label="Card number"
            value={number}
            onChange={setNumber}
            error={shown('number')}
            inputMode="numeric"
          />
          <div className="grid grid-cols-2 gap-3">
            <TextField
              id="replace-expiry"
              label="Expiry"
              value={expiry}
              onChange={setExpiry}
              error={shown('expiry')}
              placeholder="MM/YY"
            />
            <SecretField
              id="replace-code"
              label="Security code"
              value={code}
              onChange={setCode}
              error={shown('code')}
              inputMode="numeric"
            />
          </div>
        </>
      ) : (
        <SecretField
          id="replace-secret"
          label="New secret value"
          value={secret}
          onChange={setSecret}
          error={shown('secret')}
        />
      )}
    </FormDialog>
  );
}

export function ReviseHintDialog({ item, open, onOpenChange }: OpenProps & { item: VaultItemDetail }) {
  const revise = useReviseHint();
  const notify = useNotify();
  const [hint, setHint] = useState(item.usageHint);
  useOnOpen(open, () => setHint(item.usageHint));
  const error = hintError(hint);
  const [attempted, setAttempted] = useState(false);

  const change = (next: boolean) => {
    if (!next) {
      revise.reset();
      setAttempted(false);
    }
    onOpenChange(next);
  };
  const submit = async () => {
    setAttempted(true);
    if (error) return;
    try {
      await revise.mutateAsync({ itemId: item.itemId, usageHint: hint });
      notify.success('Hint updated', item.label);
      change(false);
    } catch {
      return;
    }
  };

  return (
    <FormDialog
      open={open}
      onOpenChange={change}
      title="Revise hint"
      description="The hint tells an agent when this item is the right one."
      submitLabel="Save hint"
      pendingLabel="Saving..."
      pending={revise.isPending}
      error={revise.error}
      errorTitle="The hint was rejected"
      onSubmit={() => void submit()}
    >
      <FieldShell id="revise-hint" label="Usage hint" error={attempted ? error : undefined}>
        <Textarea id="revise-hint" value={hint} onChange={(event) => setHint(event.target.value)} rows={3} />
      </FieldShell>
    </FormDialog>
  );
}

export function GrantUseDialog({ item, open, onOpenChange }: OpenProps & { item: VaultItemDetail }) {
  const grant = useGrantUse();
  const agents = useAgentsQuery();
  const notify = useNotify();
  const [chosen, setChosen] = useState<string | undefined>();
  const useKind = useKindOf[item.kind];
  const useLabel = useKindLabels[useKind];
  const options = (agents.data ?? []).map((agent) => ({ value: agent.agentId, label: agent.name }));
  const agentId = chosen ?? options[0]?.value;

  const change = (next: boolean) => {
    if (!next) {
      grant.reset();
      setChosen(undefined);
    }
    onOpenChange(next);
  };
  const submit = async () => {
    if (agentId === undefined) return;
    try {
      await grant.mutateAsync({ itemId: item.itemId, agentId, useKind });
      notify.success('Use granted', `${options.find((o) => o.value === agentId)?.label ?? agentId}: ${useLabel}`);
      change(false);
    } catch {
      return;
    }
  };

  return (
    <FormDialog
      open={open}
      onOpenChange={change}
      title="Grant use"
      description="The agent can ask to use this item in a session. The grant covers one kind of use, and you can revoke it at any time."
      submitLabel="Grant use"
      pendingLabel="Granting..."
      pending={grant.isPending || agentId === undefined}
      error={grant.error}
      errorTitle="The grant was rejected"
      onSubmit={() => void submit()}
    >
      <SelectField
        id="grant-agent"
        label="Agent"
        value={agentId ?? ''}
        options={options}
        onChange={setChosen}
        disabled={options.length === 0}
      />
      <div className="flex flex-col gap-1.5">
        <span className="text-sm font-medium">Kind of use</span>
        <p className="text-[13px]">{useLabel}</p>
      </div>
    </FormDialog>
  );
}

export function RevokeGrantDialog({ grant, open, onOpenChange }: OpenProps & { grant: VaultUseGrantEntry }) {
  const revoke = useRevokeGrant();
  const notify = useNotify();
  return (
    <ConfirmDialog
      open={open}
      onOpenChange={onOpenChange}
      icon={<ShieldAlertIcon />}
      title={`Revoke ${grant.agentName}?`}
      description="The agent can no longer use this item for this kind of use. A use already started is re-checked and ends as failed."
      confirmLabel="Revoke grant"
      onConfirm={() => {
        revoke.mutate(grant.grantId, {
          onSuccess: () => notify.success('Grant revoked', grant.agentName),
          onError: (error) => notify.failure('Revoke failed', error.message),
        });
        onOpenChange(false);
      }}
    />
  );
}

export function DestroyItemDialog({
  item,
  open,
  onOpenChange,
  onDestroyed,
}: OpenProps & { item: VaultItemDetail; onDestroyed: () => void }) {
  const destroy = useDestroyItem();
  const notify = useNotify();
  return (
    <ConfirmDialog
      open={open}
      onOpenChange={onOpenChange}
      icon={<Trash2Icon />}
      title={`Destroy ${item.label}?`}
      description="The secret material is destroyed and every grant on it is revoked. This cannot be undone."
      confirmLabel="Destroy item"
      onConfirm={() => {
        destroy.mutate(item.itemId, {
          onSuccess: () => {
            notify.success('Item destroyed', item.label);
            onDestroyed();
          },
          onError: (error) => notify.failure('Destroy failed', error.message),
        });
        onOpenChange(false);
      }}
    />
  );
}

export function CloseVaultDialog({ open, onOpenChange }: OpenProps) {
  const close = useCloseVault();
  const notify = useNotify();
  return (
    <ConfirmDialog
      open={open}
      onOpenChange={onOpenChange}
      icon={<VaultIcon />}
      title="Close the vault?"
      description="A vault closes only when it holds no items. Destroy or disable and destroy every item first."
      confirmLabel="Close vault"
      onConfirm={() => {
        close.mutate(undefined, {
          onSuccess: () => notify.success('Vault closed'),
          onError: (error) => notify.failure('Close failed', error.message),
        });
        onOpenChange(false);
      }}
    />
  );
}
