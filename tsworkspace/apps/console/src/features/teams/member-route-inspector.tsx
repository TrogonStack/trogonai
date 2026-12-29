import { ArrowLeftRightIcon } from 'lucide-react';
import { useMemo, useState } from 'react';

import { NativeSelect } from '@/components/field';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';

import { handoffStatusLabel, type HandoffEntry } from './activity-client';
import type { DirectRoutes } from './direct-routes-client';
import { memberRoutes, type MemberRoute } from './member-routes';

const PAGE_SIZE = 6;

type InspectorProps = {
  routes: DirectRoutes;
  memberIds: readonly string[];
  entries: readonly HandoffEntry[];
  onSelect: (handoffId: string) => void;
};

function LatestHandoff({
  route,
  direction,
  onSelect,
}: {
  route: MemberRoute;
  direction: 'incoming' | 'outgoing';
  onSelect: InspectorProps['onSelect'];
}) {
  const traffic = route[direction];
  if (!traffic) return null;
  const { count, latest } = traffic;
  const preposition = direction === 'incoming' ? 'from' : 'to';
  return (
    <div className="flex flex-wrap items-center gap-2 text-xs">
      <span>
        {count} {direction}
      </span>
      <Button
        type="button"
        size="sm"
        variant="outline"
        aria-label={`Open latest ${direction} ${preposition} ${route.agentId}`}
        onClick={() => onSelect(latest.handoffId)}
      >
        Open latest · {handoffStatusLabel(latest.status)}
      </Button>
    </div>
  );
}

function MemberPeers({ focus, routes, memberIds, entries, onSelect }: InspectorProps & { focus: string }) {
  const rows = useMemo(() => memberRoutes(routes, memberIds, entries, focus), [routes, memberIds, entries, focus]);
  const [page, setPage] = useState(0);
  const start = page * PAGE_SIZE;
  const end = Math.min(start + PAGE_SIZE, rows.length);
  return (
    <>
      {rows.length > PAGE_SIZE && (
        <div className="flex flex-wrap items-center gap-2 text-xs">
          <span>
            {start + 1} to {end} of {rows.length}
          </span>
          <Button type="button" size="sm" variant="outline" disabled={!page} onClick={() => setPage(page - 1)}>
            Previous members
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
            disabled={end === rows.length}
            onClick={() => setPage(page + 1)}
          >
            Next members
          </Button>
        </div>
      )}
      <ul aria-label="Routes for selected member" className="grid gap-1.5">
        {rows.slice(start, end).map((route) => (
          <li key={route.agentId} className="border-border bg-card grid min-w-0 gap-2 rounded-lg border px-3 py-2">
            <div className="flex min-w-0 flex-wrap items-center gap-2 text-xs">
              <bdi className="font-mono wrap-anywhere">{focus}</bdi>
              <ArrowLeftRightIcon aria-hidden className="text-muted-foreground size-3 shrink-0" />
              <bdi className="font-mono wrap-anywhere">{route.agentId}</bdi>
              <Badge variant={route.permitted ? 'secondary' : 'outline'}>
                {route.permitted ? 'Allowed by saved routes' : 'Blocked by saved routes'}
              </Badge>
            </div>
            <div className="flex flex-wrap items-center gap-x-5 gap-y-2">
              <LatestHandoff route={route} direction="incoming" onSelect={onSelect} />
              <LatestHandoff route={route} direction="outgoing" onSelect={onSelect} />
              {!route.incoming && !route.outgoing && (
                <span className="text-muted-foreground text-xs">No handoffs on this page</span>
              )}
            </div>
          </li>
        ))}
      </ul>
    </>
  );
}

export function MemberRouteInspector(props: InspectorProps) {
  const roster = useMemo(() => [...new Set(props.memberIds.filter((id) => id.trim()))].sort(), [props.memberIds]);
  // A membership change invalidates both the selection and its page.
  return roster.length > 1 ? <MemberPicker key={JSON.stringify(roster)} {...props} memberIds={roster} /> : null;
}

function MemberPicker(props: InspectorProps) {
  const [focus, setFocus] = useState('');
  return (
    <section aria-label="Member routes" className="grid gap-2 border-t pt-3">
      <h3 className="text-sm font-medium">Member routes</h3>
      <p className="text-muted-foreground text-xs">
        Compare saved routes with handoffs on this activity page. Sessions still need a shared collaboration.
      </p>
      <Label className="grid min-w-0 gap-2 text-sm sm:max-w-sm">
        Team member
        <NativeSelect
          label="Team member"
          value={focus}
          onChange={setFocus}
          options={[
            { value: '', label: 'Select a Team member' },
            ...props.memberIds.map((id) => ({ value: id, label: id })),
          ]}
        />
      </Label>
      {focus && <MemberPeers key={focus} focus={focus} {...props} />}
    </section>
  );
}
