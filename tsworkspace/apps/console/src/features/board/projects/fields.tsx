import type { ReactNode } from 'react';

import { FieldShell, describedBy } from '@/components/field';
import { Input } from '@/components/ui/input';

export function DateField({
  id,
  label,
  value,
  onChange,
  error,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
  error?: string;
}) {
  return (
    <FieldShell id={id} label={label} error={error}>
      <Input
        id={id}
        name={id}
        type="date"
        value={value}
        aria-invalid={error ? true : undefined}
        aria-describedby={describedBy(id, error, undefined)}
        onChange={(event) => onChange(event.target.value)}
      />
    </FieldShell>
  );
}

export function Disclosure({ summary, children }: { summary: string; children: ReactNode }) {
  return (
    <details className="border-border bg-card rounded-lg border p-3 text-[13px]">
      <summary className="cursor-pointer font-medium">{summary}</summary>
      <div className="mt-3 flex flex-col gap-3">{children}</div>
    </details>
  );
}
