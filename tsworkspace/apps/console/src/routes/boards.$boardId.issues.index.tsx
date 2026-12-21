import { createFileRoute, useNavigate } from '@tanstack/react-router';

import { IssuesBoard } from '@/features/board/issues/board-view';

export const Route = createFileRoute('/boards/$boardId/issues/')({
  validateSearch: (search: Record<string, unknown>): { deleted?: number } =>
    Number.isSafeInteger(search.deleted) && Number(search.deleted) > 0 ? { deleted: Number(search.deleted) } : {},
  component: IssuesRoute,
});

function IssuesRoute() {
  const { boardId } = Route.useParams();
  const { deleted } = Route.useSearch();
  const navigate = useNavigate();
  return (
    <IssuesBoard
      boardId={boardId}
      deleted={deleted === undefined ? undefined : String(deleted)}
      onOpenIssue={(board, issueId) =>
        void navigate({ to: '/boards/$boardId/issues/$issueId', params: { boardId: board, issueId } })
      }
    />
  );
}
