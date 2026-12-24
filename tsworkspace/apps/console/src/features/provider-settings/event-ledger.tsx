import { ChevronDownIcon, ChevronUpIcon, HistoryIcon, RefreshCwIcon } from 'lucide-react';
import { useCallback, useEffect, useId, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Segmented } from '@/components/ui/segmented';

import { readLedger, type LedgerPage } from '../../event-ledger';
import { sessionFetch } from './directory';
import { EventTimeline, type EventView } from './event-timeline';

type Account = Parameters<typeof readLedger>[0];

const views = [
  { value: 'all', label: 'All' },
  { value: 'requests', label: 'Requests' },
  { value: 'issues', label: 'Issues' },
] as const;

function progress(page: LedgerPage | undefined, view: EventView, pending: boolean) {
  if (pending && !page?.next) return 'Loading events…';
  if (!page) return 'Events unavailable';
  const count = `${page.events.length} of ${page.total} ${page.total === 1 ? 'event' : 'events'}`;
  if (pending) return `Checking ${count}…`;
  if (!page.total) return null;
  if (view === 'all') return `Showing ${count} · Select an event for details`;
  const label = view === 'issues' ? 'Warnings and errors' : 'Gateway and provider activity';
  return `${label} · ${count} checked`;
}

type HistoryOptions = { busy: boolean; onAccessChanged?: () => void };

function History({ provider, slot, connectionId, busy, onAccessChanged }: Account & HistoryOptions) {
  const current = useRef<AbortController | null>(null);
  const [view, setView] = useState<EventView>('all');
  const fullHistory = useRef(false);
  const [page, setPage] = useState<LedgerPage>();
  const [status, setStatus] = useState<'loading' | 'ready' | 'failed'>('loading');

  const load = useCallback(
    async (older?: LedgerPage, all = fullHistory.current) => {
      fullHistory.current = all;
      current.current?.abort();
      const request = new AbortController();
      current.current = request;
      setStatus('loading');
      try {
        let snapshot = older;
        do {
          const next = await readLedger({ provider, slot, connectionId }, snapshot?.next, request.signal, sessionFetch);
          if (request.signal.aborted) return;
          if (next === 'access-changed') {
            setPage(undefined);
            setStatus('failed');
            onAccessChanged?.();
            return;
          }
          const count = (snapshot?.events.length ?? 0) + next.events.length;
          if (
            (snapshot && next.total !== snapshot.total) ||
            (next.next && (!next.events.length || next.next === snapshot?.next)) ||
            (next.next ? count >= next.total : count !== next.total)
          )
            throw new Error('Incomplete event history');
          snapshot = snapshot ? { ...next, events: [...snapshot.events, ...next.events] } : next;
          setPage(snapshot);
        } while (all && snapshot.next);
        setStatus('ready');
      } catch {
        if (!request.signal.aborted) setStatus('failed');
      }
    },
    [provider, slot, connectionId, onAccessChanged],
  );

  useEffect(() => {
    if (!busy) void load();
    return () => current.current?.abort();
  }, [busy, load]);

  function changeView(selected: EventView) {
    setView(selected);
    // A filtered view can only report no matches after checking every page.
    if (selected !== 'all') {
      fullHistory.current = true;
      if (page?.next) void load(page, true);
    }
  }

  const pending = busy || status === 'loading';
  return (
    <div className="flex min-w-0 flex-col gap-2 text-xs">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <Segmented
          label="Filter events"
          size="sm"
          value={view}
          options={views}
          onChange={changeView}
          disabled={pending || !page?.total}
        />
        <div className="flex flex-wrap gap-1">
          {page?.next && (
            <Button type="button" variant="outline" size="sm" disabled={pending} onClick={() => load(page, true)}>
              Load all events
            </Button>
          )}
          <Button type="button" variant="ghost" size="sm" disabled={pending} onClick={() => load()}>
            <RefreshCwIcon aria-hidden="true" />
            Refresh events
          </Button>
        </div>
      </div>
      <p role="status" className="text-muted-foreground tabular-nums">
        {progress(page, view, pending)}
      </p>
      {!pending && status === 'failed' && (
        <p role="alert" className="text-danger-ink">
          Could not load events. Refresh to try again.
        </p>
      )}
      {!pending && page?.total === 0 && status === 'ready' && <p>No events recorded for this account.</p>}
      {page && page.events.length > 0 && (
        <EventTimeline
          key={view}
          view={view}
          events={page.events}
          complete={!pending && status === 'ready' && !page.next}
        />
      )}
      {view === 'all' && page?.next && (
        <Button
          type="button"
          variant="outline"
          className="self-center"
          disabled={pending}
          onClick={() => load(page, false)}
        >
          Load older events
        </Button>
      )}
    </div>
  );
}

type Props = Omit<Account, 'connectionId'> & { connectionId: string | undefined } & Partial<HistoryOptions>;

export function EventLedger({ provider, slot, connectionId, busy = false, onAccessChanged }: Props) {
  const id = useId();
  const [expandedId, setExpandedId] = useState<string>();
  if (!connectionId) return null;
  const expanded = expandedId === connectionId;
  return (
    <section aria-label="Event ledger" className="flex min-w-0 flex-col gap-3 border-t pt-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="flex items-center gap-2 font-medium">
          <HistoryIcon className="text-muted-foreground size-4" aria-hidden="true" />
          Event ledger
        </h3>
        <Button
          type="button"
          variant="outline"
          size="sm"
          aria-expanded={expanded}
          aria-controls={id}
          onClick={() => setExpandedId(expanded ? undefined : connectionId)}
        >
          {expanded ? <ChevronUpIcon aria-hidden="true" /> : <ChevronDownIcon aria-hidden="true" />}
          {expanded ? 'Hide events' : 'Show events'}
        </Button>
      </div>
      <div id={id} hidden={!expanded}>
        {expanded && (
          <History
            provider={provider}
            slot={slot}
            connectionId={connectionId}
            busy={busy}
            onAccessChanged={onAccessChanged}
          />
        )}
      </div>
    </section>
  );
}
