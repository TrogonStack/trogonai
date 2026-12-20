import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { RelativeTime } from '@/features/secrets/components/relative-time';

import { useFailureLabels, useKindLabels } from '../domain/labels';
import type { VaultUseAttemptView } from '../domain/view';

const statusLabels = { started: 'In progress', succeeded: 'Succeeded', failed: 'Failed' } as const;

export function AttemptsTable({ attempts }: { attempts: readonly VaultUseAttemptView[] }) {
  if (attempts.length === 0) {
    return <p className="text-muted-foreground text-[13px]">No agent has used this item yet.</p>;
  }
  return (
    <div className="border-border bg-card overflow-hidden rounded-lg border">
      <Table aria-label="Use attempts">
        <TableHeader>
          <TableRow className="hover:bg-transparent">
            <TableHead>Started</TableHead>
            <TableHead>Session</TableHead>
            <TableHead>Use</TableHead>
            <TableHead>Outcome</TableHead>
            <TableHead>Detail</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {attempts.map((attempt) => (
            <TableRow key={attempt.attemptId}>
              <TableCell className="text-muted-foreground text-xs">
                <RelativeTime date={attempt.startedAt} />
              </TableCell>
              <TableCell className="font-mono text-xs">
                {attempt.agentName ?? attempt.agentId ?? attempt.sessionId ?? '-'}
              </TableCell>
              <TableCell className="text-[13px]">{useKindLabels[attempt.useKind]}</TableCell>
              <TableCell className="text-[13px]">{statusLabels[attempt.status]}</TableCell>
              <TableCell className="text-muted-foreground text-[13px]">
                {attempt.reason ? useFailureLabels[attempt.reason] : attempt.detail || '-'}
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </div>
  );
}
