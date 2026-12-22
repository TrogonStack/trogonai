import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { RouterProvider } from '@tanstack/react-router';

import { getRouter } from './router';

const queryClient = new QueryClient();
const router = getRouter(queryClient, undefined, { boardOnly: true });

// The deployed Console: only the Board routes, each backed by the Board gateway, and no demo
// backend behind any of them.
export default function BoardConsole() {
  return (
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  );
}
