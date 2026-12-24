import { Label } from '@/components/ui/label';

import type { AccountProfile, AccountSlot } from './personal-account';

type Props = {
  profiles: AccountProfile[];
  slot: AccountSlot;
  disabled: boolean;
  select: (slot: AccountSlot) => void;
};

const selectStyle =
  'border-input bg-card focus-visible:ring-ring h-9 w-full min-w-0 rounded-lg border px-2 focus-visible:ring-2';

export function PersonalPicker({ profiles, slot, disabled, select }: Props) {
  const selected = profiles.find((entry) => entry.slot === slot);
  if (!selected) return null;
  const providers = [...new Set(profiles.flatMap(({ provider }) => (provider ? [provider] : [])))];
  const accounts = profiles.filter((entry) => entry.provider === selected.provider);
  if (!providers.length && accounts.length < 2) return null;

  return (
    <div className="flex flex-col gap-3 sm:flex-row">
      {selected.provider ? (
        <div className="flex min-w-0 flex-1 flex-col gap-2">
          <Label htmlFor="personal-provider">Provider</Label>
          <select
            className={selectStyle}
            id="personal-provider"
            value={selected.provider}
            disabled={disabled || providers.length === 1}
            onChange={(event) => {
              const first = profiles.find((entry) => entry.provider === event.currentTarget.value);
              if (first) select(first.slot);
            }}
          >
            {providers.map((provider) => (
              <option key={provider} value={provider}>
                {provider}
              </option>
            ))}
          </select>
        </div>
      ) : null}
      {accounts.length > 1 ? (
        <div className="flex min-w-0 flex-1 flex-col gap-2">
          <Label htmlFor="provider-account">Provider account</Label>
          <select
            className={selectStyle}
            id="provider-account"
            value={slot}
            disabled={disabled}
            onChange={(event) => {
              const account = accounts.find((entry) => entry.slot === event.currentTarget.value);
              if (account) select(account.slot);
            }}
          >
            {accounts.map((account) => (
              <option key={account.slot} value={account.slot}>
                {account.label}
              </option>
            ))}
          </select>
        </div>
      ) : null}
    </div>
  );
}
