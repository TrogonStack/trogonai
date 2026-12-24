import { createFileRoute } from '@tanstack/react-router';

import { TeamsScreen } from '@/screens/teams-screen';

export const Route = createFileRoute('/teams/')({ component: TeamsScreen });
