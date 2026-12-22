import type { QueryClient } from '@tanstack/react-query';
import { createRouter as createTanStackRouter, type RouterHistory } from '@tanstack/react-router';

import { routeTree } from './routeTree.gen';

export interface RouterOptions {
  // Serve only the Board routes, for a Console that has no backend for the other areas.
  readonly boardOnly?: boolean;
}

export function getRouter(queryClient: QueryClient, history?: RouterHistory, options: RouterOptions = {}) {
  const router = createTanStackRouter({
    routeTree,
    history,
    scrollRestoration: true,
    defaultPreload: 'intent',
    defaultPreloadStaleTime: 0,
    context: { queryClient, boardOnly: options.boardOnly ?? false },
  });

  return router;
}

declare module '@tanstack/react-router' {
  interface Register {
    router: ReturnType<typeof getRouter>;
  }
}
