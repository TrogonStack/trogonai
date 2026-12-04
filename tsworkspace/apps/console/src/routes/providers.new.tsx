import { createFileRoute } from '@tanstack/react-router';

import { presets } from '@/features/provider-connections/forms/presets';
import { NewProviderScreen } from '@/screens/new-provider-screen';

export const Route = createFileRoute('/providers/new')({
  validateSearch: (search: Record<string, unknown>): { preset?: string } => ({
    preset:
      typeof search.preset === 'string' && presets.some((preset) => preset.key === search.preset)
        ? search.preset
        : undefined,
  }),
  component: NewProviderRoute,
});

function NewProviderRoute() {
  const { preset } = Route.useSearch();
  return <NewProviderScreen key={preset ?? 'custom'} initialPreset={presets.find((entry) => entry.key === preset)} />;
}
