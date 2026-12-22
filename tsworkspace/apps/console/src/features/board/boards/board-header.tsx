import { Button } from '@/components/ui/button';

import { useBoardQuery } from './queries';

/** Names the connected board on every board page and leads back to board selection. */
export function BoardHeader({ boardId, onDisconnect }: { boardId: string; onDisconnect: () => void }) {
  const query = useBoardQuery(boardId);
  // The id stands in until the name loads, or when the board cannot be read.
  const name = query.data?.name || boardId;
  return (
    <header aria-label="Connected board" className="flex flex-wrap items-center justify-between gap-3">
      <p className="flex min-w-0 items-baseline gap-2 text-[13px]">
        <span className="text-muted-foreground">Connected to</span>{' '}
        <span className="truncate font-semibold">{name}</span>
        {name !== boardId ? (
          <>
            {' '}
            <span className="text-muted-foreground font-mono text-xs">{boardId}</span>
          </>
        ) : null}
      </p>
      <Button type="button" variant="outline" size="sm" onClick={onDisconnect}>
        Disconnect
      </Button>
    </header>
  );
}
