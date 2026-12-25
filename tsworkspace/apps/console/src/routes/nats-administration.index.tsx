import { createFileRoute } from '@tanstack/react-router';

import { NatsAdministrationScreen } from '@/screens/nats-administration-screen';

function NatsAdministrationRoute() {
  const { environmentId } = Route.useSearch();
  return <NatsAdministrationScreen environmentId={environmentId} />;
}

export const Route = createFileRoute('/nats-administration/')({
  validateSearch: (search: Record<string, unknown>): { environmentId: string } => ({
    environmentId:
      typeof search.environmentId === 'string' && search.environmentId.trim() !== ''
        ? search.environmentId
        : 'production',
  }),
  component: NatsAdministrationRoute,
});
