import { BotIcon, UsersRoundIcon } from 'lucide-react';
import type { ReactNode } from 'react';

import { Badge } from '@/components/ui/badge';
import { Card, CardHeader, CardTitle } from '@/components/ui/card';

import type { Roster } from './roster-client';

export function Members({ roster, action }: { roster: Roster; action?: (id: string) => ReactNode }) {
  return (
    <Card>
      <CardHeader className="flex-wrap">
        <CardTitle className="flex items-center gap-2">
          <UsersRoundIcon aria-hidden className="text-primary-ink size-4" /> Agent IDs
          <Badge variant="secondary">{roster.members.length}</Badge>
        </CardTitle>
        <span className="font-mono text-xs">Revision {roster.revision.toString()}</span>
      </CardHeader>
      <dl className="bg-muted/40 grid gap-4 border-b p-4 sm:grid-cols-3">
        {[
          ['Tenant', roster.tenant],
          ['Project', roster.project],
          ['Team', roster.teamId],
        ].map(([key, value]) => (
          <div key={key} className="flex flex-col gap-1">
            <dt className="micro text-muted-foreground">{key}</dt>
            <dd className="font-mono text-sm wrap-anywhere whitespace-pre-wrap">
              <bdi>{value}</bdi>
            </dd>
          </div>
        ))}
      </dl>
      {roster.members.length ? (
        <ul className="divide-y" aria-label="Team members">
          {roster.members.map((id) => (
            <li key={id} className="flex items-center gap-3 px-4 py-3">
              <span className="bg-primary/15 text-primary-ink grid size-8 shrink-0 place-items-center rounded-lg">
                <BotIcon aria-hidden className="size-4" />
              </span>
              <bdi className="flex-1 font-mono text-sm wrap-anywhere whitespace-pre-wrap">{id}</bdi>
              {action?.(id)}
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-muted-foreground p-6 text-center text-sm">This team has no members.</p>
      )}
    </Card>
  );
}
