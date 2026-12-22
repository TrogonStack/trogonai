import { Link, Outlet, createFileRoute } from '@tanstack/react-router';

import { InboxBadge } from '@/features/board/inbox/inbox-badge';
import { boardSlices } from '@/features/board/slices';

export const Route = createFileRoute('/boards/$boardId')({ component: BoardLayout });

function BoardLayout() {
  const { boardId } = Route.useParams();
  return (
    <div className="flex flex-col gap-6">
      <nav aria-label="Board" className="border-border flex flex-wrap gap-1 border-b pb-2">
        {boardSlices.map((slice) => (
          <span key={slice.key} className="flex items-center gap-1">
            <Link
              to={slice.to}
              params={{ boardId }}
              className="text-muted-foreground hover:text-foreground data-[status=active]:bg-sidebar-accent data-[status=active]:text-sidebar-accent-foreground rounded-md px-2.5 py-1.5 text-[13px] font-medium transition-colors"
            >
              {slice.label}
            </Link>
            {slice.key === 'inbox' ? <InboxBadge boardId={boardId} /> : null}
          </span>
        ))}
      </nav>
      <Outlet />
    </div>
  );
}
