import { createFileRoute, useNavigate } from '@tanstack/react-router';

import { IssuesBoard } from '@/features/board/issues/board-view';

export const Route = createFileRoute('/boards/$boardId/issues/')({ component: IssuesRoute });

function IssuesRoute() {
  const { boardId } = Route.useParams();
  const navigate = useNavigate();
  return (
    <IssuesBoard
      boardId={boardId}
      onOpenIssue={(board, issueId) =>
        void navigate({ to: '/boards/$boardId/issues/$issueId', params: { boardId: board, issueId } })
      }
    />
  );
}
