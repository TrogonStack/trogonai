import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { RouterProvider } from '@tanstack/react-router';

import { getRouter } from './router';

const queryClient = new QueryClient();
const router = getRouter(queryClient, undefined, { hosted: true });

export default function BoardConsole() {
  return (
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  );
}
