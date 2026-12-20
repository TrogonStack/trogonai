import { createFileRoute } from '@tanstack/react-router';

import { AutomationScreen } from '@/features/board/automation/automation-screen';

export const Route = createFileRoute('/boards/$boardId/automation')({
  validateSearch: (search: Record<string, unknown>): { issue?: string } =>
    typeof search.issue === 'string' && search.issue !== '' ? { issue: search.issue } : {},
  component: AutomationRoute,
});

function AutomationRoute() {
  const { boardId } = Route.useParams();
  const { issue } = Route.useSearch();
  return <AutomationScreen boardId={boardId} issueId={issue} />;
}
