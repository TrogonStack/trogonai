import { createFileRoute, useNavigate } from '@tanstack/react-router';

import { IssueDetail } from '@/features/board/issues/issue-detail';

export const Route = createFileRoute('/boards/$boardId/issues/$issueId')({ component: IssueRoute });

function IssueRoute() {
  const { boardId, issueId } = Route.useParams();
  const navigate = useNavigate();
  return (
    <IssueDetail
      key={`${boardId}:${issueId}`}
      boardId={boardId}
      issueId={issueId}
      onOpenIssue={(board, id) =>
        void navigate({ to: '/boards/$boardId/issues/$issueId', params: { boardId: board, issueId: id } })
      }
      onBack={() => void navigate({ to: '/boards/$boardId/issues', params: { boardId } })}
    />
  );
}
