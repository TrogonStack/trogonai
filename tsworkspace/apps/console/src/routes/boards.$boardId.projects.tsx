import { createFileRoute } from '@tanstack/react-router';

import { ProjectsScreen } from '@/features/board/projects/projects-screen';

export const Route = createFileRoute('/boards/$boardId/projects')({ component: ProjectsRoute });

function ProjectsRoute() {
  const { boardId } = Route.useParams();
  return <ProjectsScreen boardId={boardId} />;
}
