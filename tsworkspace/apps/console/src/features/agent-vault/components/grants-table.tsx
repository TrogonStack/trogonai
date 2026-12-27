import { Button } from '@/components/ui/button';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { RelativeTime } from '@/features/secrets/components/relative-time';

import { useKindLabels } from '../domain/labels';
import type { VaultUseGrantEntry } from '../domain/view';

export function GrantsTable({
  grants,
  onRevoke,
  onSimulate,
  simulating,
}: {
  grants: readonly VaultUseGrantEntry[];
  onRevoke: (grant: VaultUseGrantEntry) => void;
  onSimulate: (grant: VaultUseGrantEntry) => void;
  simulating: boolean;
}) {
  if (grants.length === 0) {
    return (
      <p className="text-muted-foreground text-[13px]">No agent can use this item yet. Grant a use to allow one.</p>
    );
  }
  return (
    <div className="border-border bg-card overflow-hidden rounded-lg border">
      <Table aria-label="Use grants">
        <TableHeader>
          <TableRow className="hover:bg-transparent">
            <TableHead>Agent</TableHead>
            <TableHead>Use</TableHead>
            <TableHead>Granted</TableHead>
            <TableHead>State</TableHead>
            <TableHead className="text-right">Actions</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {grants.map((grant) => (
            <TableRow key={grant.grantId}>
              <TableCell className="text-[13px]">{grant.agentName}</TableCell>
              <TableCell className="text-[13px]">{useKindLabels[grant.useKind]}</TableCell>
              <TableCell className="text-muted-foreground text-xs">
                {grant.grantedAt ? <RelativeTime date={grant.grantedAt} /> : '-'}
              </TableCell>
              <TableCell className="text-[13px]">
                {grant.live ? 'Live' : <span className="text-muted-foreground">Revoked</span>}
              </TableCell>
              <TableCell className="text-right">
                {grant.live ? (
                  <span className="inline-flex gap-2">
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      disabled={simulating}
                      aria-label={`Simulate use by ${grant.agentName}`}
                      onClick={() => onSimulate(grant)}
                    >
                      Simulate use
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      aria-label={`Revoke grant for ${grant.agentName}`}
                      onClick={() => onRevoke(grant)}
                    >
                      Revoke
                    </Button>
                  </span>
                ) : null}
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </div>
  );
}
