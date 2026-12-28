import { ArrowRightIcon, GitForkIcon } from 'lucide-react';
import { useMemo } from 'react';

import { Badge } from '@/components/ui/badge';

import type { DirectRoutesMode } from './direct-routes-client';

/** Hard cap so dense mesh teams stay compact beside the editor controls. */
export const MAX_VISIBLE_AUTHORIZED_ROUTES = 8;

type DirectedRoute = {
  from: string;
  to: string;
};

// Compute the full count without allocating every pair in a dense mesh.
export function authorizedDirectedRoutes(
  mode: DirectRoutesMode,
  supervisorAgentId: string,
  memberIds: readonly string[],
) {
  const members = [...new Set(memberIds.filter((id) => id.trim().length > 0))].sort();
  const visible: DirectedRoute[] = [];
  const others = Math.max(0, members.length - 1);
  if (mode === 'mesh') {
    for (const from of members) {
      for (const to of members) {
        if (from !== to) visible.push({ from, to });
        if (visible.length === MAX_VISIBLE_AUTHORIZED_ROUTES) break;
      }
      if (visible.length === MAX_VISIBLE_AUTHORIZED_ROUTES) break;
    }
    return { visible, total: members.length * others };
  }

  if (!members.includes(supervisorAgentId)) return { visible, total: 0 };
  for (const member of members) {
    if (member === supervisorAgentId) continue;
    visible.push({ from: member, to: supervisorAgentId }, { from: supervisorAgentId, to: member });
    if (visible.length >= MAX_VISIBLE_AUTHORIZED_ROUTES) break;
  }
  return { visible, total: 2 * others };
}

function emptyMessage(mode: DirectRoutesMode, supervisorAgentId: string, memberIds: readonly string[]): string {
  const members = [...new Set(memberIds.filter((id) => id.trim().length > 0))];
  if (members.length === 0) {
    return 'No current Team members.';
  }
  if (mode === 'supervisor' && (!supervisorAgentId.trim() || !members.includes(supervisorAgentId))) {
    return 'The supervisor is outside current membership. Workers cannot message one another.';
  }
  return 'Direct messages need at least two Team members.';
}

export function DirectRouteTopology({
  mode,
  supervisorAgentId,
  memberIds,
}: {
  mode: DirectRoutesMode;
  supervisorAgentId: string;
  memberIds: readonly string[];
}) {
  const { visible, total } = useMemo(
    () => authorizedDirectedRoutes(mode, supervisorAgentId, memberIds),
    [mode, supervisorAgentId, memberIds],
  );
  const hidden = total - visible.length;

  return (
    <section aria-label="Authorized routes" className="grid gap-2 border-t pt-3">
      <div className="flex flex-wrap items-center gap-2">
        <GitForkIcon aria-hidden className="text-primary-ink size-3.5 shrink-0" />
        <h3 className="text-sm font-medium">Authorized routes</h3>
        <Badge variant="secondary">{total}</Badge>
        <span className="text-muted-foreground text-xs">
          Sessions must also share a collaboration. See Observed paths for actual traffic.
        </span>
      </div>
      {total === 0 ? (
        <p role="status" className="text-muted-foreground text-xs">
          {emptyMessage(mode, supervisorAgentId, memberIds)}
        </p>
      ) : (
        <>
          <ul className="grid gap-1.5 sm:grid-cols-2">
            {visible.map((route) => {
              const label = `${route.from} to ${route.to}, authorized`;
              return (
                <li
                  key={JSON.stringify([route.from, route.to])}
                  aria-label={label}
                  className="border-border bg-card grid min-w-0 gap-1 rounded-lg border px-3 py-2 shadow-[inset_0_1px_0_0_var(--highlight)]"
                >
                  <span className="flex min-w-0 flex-wrap items-center gap-1.5 font-mono text-xs">
                    <bdi className="max-w-full wrap-anywhere">{route.from}</bdi>
                    <ArrowRightIcon aria-hidden className="text-muted-foreground size-3 shrink-0" />
                    <bdi className="max-w-full wrap-anywhere">{route.to}</bdi>
                  </span>
                  <Badge variant="outline">Authorized</Badge>
                </li>
              );
            })}
          </ul>
          {hidden > 0 && (
            <p className="text-muted-foreground text-xs" role="note">
              Showing {visible.length} of {total} permitted routes.
            </p>
          )}
        </>
      )}
    </section>
  );
}
