import { createFileRoute } from '@tanstack/react-router';

import { ProjectsScreen } from '@/features/board/projects/projects-screen';

export const Route = createFileRoute('/boards/$boardId/projects')({ component: ProjectsRoute });

function ProjectsRoute() {
  const { boardId } = Route.useParams();
  // Keyed by board so a selection or an unsaved draft never carries over to another board.
  return <ProjectsScreen key={boardId} boardId={boardId} />;
}
