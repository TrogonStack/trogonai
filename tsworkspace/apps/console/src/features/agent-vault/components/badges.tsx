import { CreditCardIcon, KeyRoundIcon, TerminalIcon, UserRoundIcon, type LucideIcon } from 'lucide-react';

import { StatusPill, type Tone } from '@/components/lifecycle-badge';

import { itemKindLabels, lifecycleLabels } from '../domain/labels';
import type { ItemKind, ItemLifecycle } from '../domain/types';

export const itemKindIcons: Record<ItemKind, LucideIcon> = {
  login: KeyRoundIcon,
  payment_card: CreditCardIcon,
  contact: UserRoundIcon,
  environment_secret: TerminalIcon,
};

const lifecycleTones: Record<ItemLifecycle, Tone> = {
  reserved: 'info',
  secret_stored: 'info',
  active: 'success',
  disabled: 'neutral',
  write_aborted: 'danger',
  destruction_scheduled: 'warning',
  destroyed: 'neutral',
};

export function ItemLifecycleBadge({ lifecycle }: { lifecycle: ItemLifecycle }) {
  return <StatusPill tone={lifecycleTones[lifecycle]} label={lifecycleLabels[lifecycle]} />;
}

export function ItemKindLabel({ kind }: { kind: ItemKind }) {
  const Icon = itemKindIcons[kind];
  return (
    <span className="text-muted-foreground inline-flex items-center gap-1.5 text-[13px]">
      <Icon className="size-3.5" aria-hidden="true" />
      {itemKindLabels[kind]}
    </span>
  );
}
