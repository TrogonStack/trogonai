import { createFileRoute, useNavigate } from '@tanstack/react-router';

import { IssueDetail } from '@/features/board/issues/issue-detail';

export const Route = createFileRoute('/boards/$boardId/issues/$issueId')({
  validateSearch: (search: Record<string, unknown>): { comment?: string } =>
    typeof search.comment === 'string' && search.comment !== '' ? { comment: search.comment } : {},
  component: IssueRoute,
});

function IssueRoute() {
  const { boardId, issueId } = Route.useParams();
  const { comment } = Route.useSearch();
  const navigate = useNavigate();
  return (
    <IssueDetail
      key={`${boardId}:${issueId}`}
      boardId={boardId}
      issueId={issueId}
      commentId={comment}
      onOpenIssue={(board, id) =>
        void navigate({ to: '/boards/$boardId/issues/$issueId', params: { boardId: board, issueId: id } })
      }
      onOpenSlice={(slice, id) => {
        const params = { boardId };
        switch (slice) {
          case 'projects':
            return void navigate({ to: '/boards/$boardId/projects', params });
          case 'workflow':
            return void navigate({ to: '/boards/$boardId/workflow', params });
          case 'insights':
            return void navigate({ to: '/boards/$boardId/insights', params });
          case 'inbox':
            return void navigate({ to: '/boards/$boardId/inbox', params });
          case 'automation':
            return void navigate({ to: '/boards/$boardId/automation', params, search: { issue: id } });
          case 'artifacts':
            return void navigate({ to: '/boards/$boardId/artifacts', params, search: { issue: id } });
        }
      }}
      onBack={() => void navigate({ to: '/boards/$boardId/issues', params: { boardId } })}
    />
  );
}
