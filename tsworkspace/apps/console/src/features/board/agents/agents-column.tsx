import type { LucideIcon } from 'lucide-react';
import { useId, type ReactNode } from 'react';

import { Card } from '@/components/ui/card';
import { Skeleton } from '@/components/ui/skeleton';
import { cn } from '@/lib/utils';

import type { Group } from './model';

const tones = {
  neutral: { header: 'bg-muted text-foreground', edge: 'border-l-muted-foreground/50' },
  info: { header: 'bg-info-soft text-info-ink', edge: 'border-l-info' },
  danger: { header: 'bg-danger-soft text-danger-ink', edge: 'border-l-danger' },
  warning: { header: 'bg-warning-soft text-warning-ink', edge: 'border-l-warning' },
  success: { header: 'bg-success-soft text-success-ink', edge: 'border-l-success' },
} as const;

export type Tone = keyof typeof tones;

export function AgentsCard({ tone, children }: { tone: Tone; children: ReactNode }) {
  return (
    <li>
      <Card
        className={cn(
          'has-[a:hover]:bg-muted/40 has-[a:focus-visible]:ring-ring/70 gap-2 border-l-[3px] p-3 transition-colors has-[a:focus-visible]:ring-2',
          tones[tone].edge,
        )}
      >
        {children}
      </Card>
    </li>
  );
}

// The link in the title covers the whole card, so its name stays short for a screen reader.
export function CardTitle({ children }: { children: ReactNode }) {
  return (
    <h3 className="line-clamp-3 text-[13px] leading-[1.15rem] font-semibold wrap-anywhere [&_a]:outline-none [&_a]:after:absolute [&_a]:after:inset-0">
      {children}
    </h3>
  );
}

export function CardStatus({ tone, icon: Icon, children }: { tone: Tone; icon: LucideIcon; children: ReactNode }) {
  const ink = {
    neutral: 'text-muted-foreground',
    info: 'text-info-ink',
    danger: 'text-danger-ink',
    warning: 'text-warning-ink',
    success: 'text-success-ink',
  }[tone];
  return (
    <p className={cn('flex items-center gap-1.5 text-xs font-medium', ink)}>
      <Icon className="size-3.5 shrink-0" aria-hidden="true" />
      <span className="min-w-0">{children}</span>
    </p>
  );
}

export function AgentsColumn<Item>({
  title,
  tone,
  group,
  failed,
  empty,
  children,
}: {
  title: string;
  tone: Tone;
  group: Group<Item> | undefined;
  failed: boolean;
  empty: string;
  children: (item: Item) => ReactNode;
}) {
  const titleId = useId();
  const hidden = group ? group.total - group.items.length : 0;
  return (
    <section aria-labelledby={titleId} className="flex min-w-0 flex-col gap-2.5">
      <div className={cn('flex items-center justify-between gap-2 rounded-md px-3 py-2', tones[tone].header)}>
        <h2 id={titleId} className="text-[13px] font-semibold">
          {title}
        </h2>
        {group ? (
          <p className="font-mono text-[13px] font-semibold tabular-nums">
            <span className="sr-only">Total: </span>
            {group.total}
          </p>
        ) : null}
      </div>
      {!group ? (
        failed ? (
          <p className="text-muted-foreground px-1 text-[13px]">Not available.</p>
        ) : (
          <div aria-hidden="true" className="flex flex-col gap-2.5">
            <Skeleton className="h-24 w-full rounded-lg" />
            <Skeleton className="h-24 w-full rounded-lg" />
          </div>
        )
      ) : group.total === 0 && group.items.length === 0 ? (
        <p className="text-muted-foreground px-1 text-[13px]">{empty}</p>
      ) : (
        <ul aria-labelledby={titleId} className="flex flex-col gap-2.5">
          {group.items.map(children)}
        </ul>
      )}
      {hidden > 0 ? <p className="text-muted-foreground px-1 text-xs">{hidden} more not shown</p> : null}
    </section>
  );
}
