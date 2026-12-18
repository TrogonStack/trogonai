import { CheckIcon, ChevronRightIcon, CircleAlertIcon, InfoIcon, Repeat2Icon, TriangleAlertIcon } from 'lucide-react';

import { cn } from '@/lib/utils';

import type { LedgerEvent } from '../../event-ledger';
import { describeEvent } from './event-description';

const operationLabels = { responses: 'Prompt', models: 'Model list', key: 'Key check' };
const date = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium' });
const clock = new Intl.DateTimeFormat(undefined, { timeStyle: 'medium' });
const tones = {
  neutral: { icon: InfoIcon, style: 'bg-info-soft text-info-ink' },
  positive: { icon: CheckIcon, style: 'bg-success-soft text-success-ink' },
  warning: { icon: TriangleAlertIcon, style: 'bg-warning-soft text-warning-ink' },
  negative: { icon: CircleAlertIcon, style: 'bg-danger-soft text-danger-ink' },
};

export type EventView = 'all' | 'requests' | 'issues';

type Item = ReturnType<typeof describeEvent> & {
  entry: LedgerEvent;
  operation?: LedgerEvent['operation'];
  day: string;
  time: string;
};

function batches(events: LedgerEvent[], view: EventView) {
  // A relay's terminal record only has the reference shared with its claim.
  const operations = new Map<string, NonNullable<LedgerEvent['operation']>>();
  for (const event of events) {
    if (event.relay && event.operation) operations.set(event.relay, event.operation);
  }

  const groups: Item[][] = [];
  for (const entry of events) {
    if (view === 'requests' && entry.source !== 'CONNECTION_AUDIT' && entry.source !== 'CONNECTOR_RELAY_JOURNAL')
      continue;
    const operation = entry.operation ?? (entry.relay ? operations.get(entry.relay) : undefined);
    const description = describeEvent({ ...entry, operation });
    const issue = description.tone === 'negative' || description.tone === 'warning';
    if (view === 'issues' && !issue) continue;
    const at = new Date(entry.occurredAt);
    const item = {
      ...description,
      entry,
      operation,
      day: date.format(at),
      time: clock.format(at),
    };
    const last = groups.at(-1);
    if (
      !issue &&
      entry.event === 'ConnectionGrantRenewed' &&
      last?.[0].entry.event === entry.event &&
      last[0].tone === item.tone &&
      last[0].day === item.day
    ) {
      last.push(item);
    } else {
      groups.push([item]);
    }
  }
  return groups;
}

function TechnicalDetails({ entry }: { entry: LedgerEvent }) {
  const fields = {
    Event: entry.event,
    Stream: entry.source,
    Sequence: entry.position,
    Operation: entry.operation,
    Outcome: entry.outcome,
    Correlation: entry.correlation,
    Relay: entry.relay,
    Acquisition: entry.acquisition,
  };
  return (
    <dl className="bg-muted/45 grid gap-1.5 border-t px-3 py-3 text-xs sm:pl-11">
      <div className="grid gap-x-3 gap-y-0.5 sm:grid-cols-[6rem_minmax(0,1fr)]">
        <dt className="text-muted-foreground">Recorded</dt>
        <dd>
          <time dateTime={entry.occurredAt} className="font-mono wrap-anywhere select-all">
            {entry.occurredAt.replace('T', ' ').replace(/Z$/, ' UTC')}
          </time>
        </dd>
      </div>
      {Object.entries(fields).map(([label, value]) =>
        value ? (
          <div key={label} className="grid gap-x-3 gap-y-0.5 sm:grid-cols-[6rem_minmax(0,1fr)]">
            <dt className="text-muted-foreground">{label}</dt>
            <dd className="font-mono wrap-anywhere select-all">{value}</dd>
          </div>
        ) : null,
      )}
    </dl>
  );
}

const summaryStyle =
  'flex cursor-pointer list-none items-start gap-2.5 px-3 py-3 hover:bg-muted/50 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring [&::-webkit-details-marker]:hidden';

function EventRow({ item }: { item: Item }) {
  const { entry, title, detail, tone, time, operation } = item;
  const { icon: Icon, style } = tones[tone];
  return (
    <details className="group/event">
      <summary className={summaryStyle}>
        <span className={cn('grid size-6 shrink-0 place-items-center rounded-full', style)}>
          <Icon aria-hidden="true" className="size-3.5" />
        </span>
        <span className="flex min-w-0 flex-1 flex-col gap-1">
          <span className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
            <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
              <span className="text-sm font-medium">{title}</span>
              {entry.httpStatus !== undefined && (
                <span className={cn('rounded px-1.5 py-0.5 font-mono text-[11px] font-medium', style)}>
                  HTTP {entry.httpStatus}
                </span>
              )}
            </span>
            <time dateTime={entry.occurredAt} className="text-muted-foreground text-xs whitespace-nowrap tabular-nums">
              {time}
            </time>
          </span>
          <span className="text-muted-foreground text-[13px] leading-5">
            {operation && <span className="text-foreground/80 font-medium">{operationLabels[operation]} · </span>}
            {detail}
          </span>
        </span>
        <ChevronRightIcon
          aria-hidden="true"
          className="text-muted-foreground size-4 shrink-0 self-center group-open/event:rotate-90"
        />
      </summary>
      <TechnicalDetails entry={entry} />
    </details>
  );
}

function Renewals({ items }: { items: Item[] }) {
  const oldest = items[items.length - 1];
  return (
    <details className="group/renewals">
      <summary className={summaryStyle}>
        <span className="bg-muted text-muted-foreground grid size-6 shrink-0 place-items-center rounded-full">
          <Repeat2Icon className="size-3.5" aria-hidden="true" />
        </span>
        <span className="flex min-w-0 flex-1 flex-col gap-1">
          <span className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
            <span className="text-sm font-medium">{items.length} automatic access renewals</span>
            <span className="text-muted-foreground text-xs tabular-nums">
              {oldest.time === items[0].time ? oldest.time : `${oldest.time} to ${items[0].time}`}
            </span>
          </span>
          <span className="text-muted-foreground text-[13px] leading-5">
            The gateway kept your connection active in the background.
          </span>
        </span>
        <ChevronRightIcon
          aria-hidden="true"
          className="text-muted-foreground size-4 shrink-0 self-center group-open/renewals:rotate-90"
        />
      </summary>
      <ol aria-label="Access renewals" className="bg-muted/20 divide-y border-t pl-3">
        {items.map((item) => (
          <li key={item.entry.position}>
            <EventRow item={item} />
          </li>
        ))}
      </ol>
    </details>
  );
}

export function EventTimeline({
  events,
  view,
  complete,
}: {
  events: LedgerEvent[];
  view: EventView;
  complete: boolean;
}) {
  const groups = batches(events, view);
  if (!groups.length) {
    if (!complete) return null;
    return (
      <p className="text-muted-foreground rounded-lg border px-3 py-5 text-center text-sm">
        {view === 'issues' ? 'No warnings or errors in the ledger.' : 'No gateway requests recorded yet.'}
      </p>
    );
  }
  return (
    <ol aria-label="Account events" className="max-h-[60vh] divide-y overflow-y-auto rounded-lg border" tabIndex={0}>
      {groups.map((items, index) => {
        const first = items[0];
        return (
          <li key={first.entry.source + ':' + first.entry.position}>
            {first.day !== groups[index - 1]?.[0].day && (
              <div className="bg-muted/60 text-muted-foreground flex flex-wrap items-center justify-between gap-1 border-b px-3 py-1.5 text-xs">
                <span className="font-medium">{first.day}</span>
                <span>Local time · Newest first</span>
              </div>
            )}
            {items.length > 1 ? <Renewals items={items} /> : <EventRow item={first} />}
          </li>
        );
      })}
    </ol>
  );
}
