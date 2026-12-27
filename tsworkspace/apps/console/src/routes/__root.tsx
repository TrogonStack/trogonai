import { TanStackDevtools } from '@tanstack/react-devtools';
import type { QueryClient } from '@tanstack/react-query';
import { Outlet, createRootRouteWithContext, redirect, retainSearchParams } from '@tanstack/react-router';
import { TanStackRouterDevtoolsPanel } from '@tanstack/react-router-devtools';

import { AppShell } from '@/components/app-shell';
import { BoardShell } from '@/components/board-shell';
import { ThemeProvider } from '@/components/theme-provider';
import { ToastProvider } from '@/components/ui/toaster';
import { TooltipProvider } from '@/components/ui/tooltip';

import '../styles.css';

interface RouterContext {
  queryClient: QueryClient;
  hosted: boolean;
}

function isBoardPath(pathname: string) {
  return pathname === '/boards' || pathname.startsWith('/boards/');
}

export const Route = createRootRouteWithContext<RouterContext>()({
  validateSearch: (search: Record<string, unknown>): { project?: string } =>
    typeof search.project === 'string' && search.project !== '' ? { project: search.project } : {},
  search: { middlewares: [retainSearchParams(['project'])] },
  beforeLoad: ({ context, location }) => {
    if (context.hosted && !isBoardPath(location.pathname) && !/^\/workflows\/?$/.test(location.pathname))
      throw redirect({ to: '/boards', replace: true });
  },
  component: RootComponent,
});

function RootComponent() {
  const { hosted } = Route.useRouteContext();
  const Shell = hosted ? BoardShell : AppShell;
  return (
    <ThemeProvider>
      <TooltipProvider delay={300}>
        <ToastProvider>
          <Shell>
            <Outlet />
          </Shell>
        </ToastProvider>
      </TooltipProvider>
      {import.meta.env.MODE === 'development' ? (
        <TanStackDevtools
          config={{
            position: 'bottom-right',
          }}
          plugins={[
            {
              name: 'TanStack Router',
              render: <TanStackRouterDevtoolsPanel />,
            },
          ]}
        />
      ) : null}
    </ThemeProvider>
  );
}
