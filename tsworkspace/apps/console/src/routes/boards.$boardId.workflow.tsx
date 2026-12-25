import { createFileRoute } from '@tanstack/react-router';

import { WorkflowEditor } from '@/features/board/workflow/workflow-editor';

export const Route = createFileRoute('/boards/$boardId/workflow')({ component: WorkflowRoute });

function WorkflowRoute() {
  const { boardId } = Route.useParams();
  return <WorkflowEditor boardId={boardId} />;
}
