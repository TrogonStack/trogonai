import { createFileRoute, useNavigate } from '@tanstack/react-router';

import { ArtifactsScreen } from '@/features/board/artifacts/artifacts-screen';
import { IssueLocationGate } from '@/features/board/issues/location';

type ArtifactsSearch = { issue?: string; artifact?: string; version?: string };

const text = (value: unknown) => (typeof value === 'string' && value !== '' ? value : undefined);

export const Route = createFileRoute('/boards/$boardId/artifacts')({
  validateSearch: (search: Record<string, unknown>): ArtifactsSearch => {
    const issue = text(search.issue);
    if (!issue) return {};
    const artifact = text(search.artifact);
    const version = artifact ? text(search.version) : undefined;
    return { issue, ...(artifact ? { artifact } : {}), ...(version ? { version } : {}) };
  },
  component: ArtifactsRoute,
});

function ArtifactsRoute() {
  const { boardId } = Route.useParams();
  const { issue, artifact, version } = Route.useSearch();
  const navigate = useNavigate({ from: Route.fullPath });
  const screen = (
    <ArtifactsScreen
      boardId={boardId}
      issueId={issue}
      artifact={artifact}
      version={version}
      onIssueChange={(next) => void navigate({ search: next ? { issue: next } : {} })}
    />
  );
  if (!issue) return screen;
  return (
    <IssueLocationGate
      key={`${boardId}:${issue}`}
      boardId={boardId}
      issueId={issue}
      onMoved={(at) =>
        void navigate({
          to: '/boards/$boardId/artifacts',
          params: { boardId: at.boardId },
          search: { issue: at.issueId, ...(artifact ? { artifact } : {}), ...(version ? { version } : {}) },
          replace: true,
        })
      }
    >
      {screen}
    </IssueLocationGate>
  );
}
