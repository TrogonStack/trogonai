import { ChevronDownIcon, PlusIcon } from 'lucide-react';
import { useState } from 'react';

import { buttonVariants } from '@/components/ui/button';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { cn } from '@/lib/utils';

import type { ItemKind } from '../domain/types';
import { AddCardDialog, AddContactDialog, AddEnvironmentSecretDialog, AddLoginDialog } from './add-dialogs';
import { itemKindIcons } from './badges';

const entries: readonly { kind: ItemKind; label: string }[] = [
  { kind: 'login', label: 'Login' },
  { kind: 'payment_card', label: 'Card' },
  { kind: 'contact', label: 'Contact info' },
  { kind: 'environment_secret', label: 'Environment secret' },
];

export function AddItemMenu() {
  const [adding, setAdding] = useState<ItemKind | undefined>();
  const onOpenChange = (next: boolean) => {
    if (!next) setAdding(undefined);
  };
  return (
    <>
      <DropdownMenu>
        <DropdownMenuTrigger className={cn(buttonVariants({ size: 'lg' }))}>
          <PlusIcon data-icon="inline-start" />
          Add item
          <ChevronDownIcon data-icon="inline-end" />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-52">
          {entries.map(({ kind, label }) => {
            const Icon = itemKindIcons[kind];
            return (
              <DropdownMenuItem key={kind} onClick={() => setAdding(kind)}>
                <Icon aria-hidden="true" />
                {label}
              </DropdownMenuItem>
            );
          })}
        </DropdownMenuContent>
      </DropdownMenu>
      <AddLoginDialog open={adding === 'login'} onOpenChange={onOpenChange} />
      <AddCardDialog open={adding === 'payment_card'} onOpenChange={onOpenChange} />
      <AddContactDialog open={adding === 'contact'} onOpenChange={onOpenChange} />
      <AddEnvironmentSecretDialog open={adding === 'environment_secret'} onOpenChange={onOpenChange} />
    </>
  );
}
