import { Link } from '@tanstack/react-router';
import { BirdIcon, KanbanIcon, PlugZapIcon, UsersRoundIcon, WorkflowIcon } from 'lucide-react';
import type { ReactNode } from 'react';

import { ThemeToggle } from '@/components/app-shell';
import { ConsoleSignOut } from '@/components/console-session';
import { useDashboardCapabilities } from '@/components/dashboard-capabilities';

const navLink =
  'text-muted-foreground hover:text-foreground focus-visible:ring-ring/70 aria-[current=page]:text-foreground data-[status=active]:text-foreground inline-flex h-8 items-center gap-2 rounded-md px-2.5 text-[13px] font-medium transition-colors outline-none focus-visible:ring-2';

export function BoardShell({ children }: { children: ReactNode }) {
  const features = useDashboardCapabilities();
  // Trusted-proxy pages render without discovering modules, so an empty set means unknown.
  const providerSettings = features.size === 0 || features.has('provider-settings');
  return (
    <div className="bg-background text-foreground flex min-h-screen flex-col">
      <a
        href="#main"
        className="bg-card sr-only z-50 rounded-md px-3 py-1.5 text-[13px] shadow-md focus:not-sr-only focus:fixed focus:top-2 focus:left-2"
      >
        Skip to content
      </a>
      <header className="border-border bg-background/80 sticky top-0 z-30 flex min-h-12 shrink-0 flex-wrap items-center gap-2 border-b px-4 py-1 backdrop-blur-md">
        <span className="flex items-center gap-2">
          <span className="keycap-primary flex size-7 shrink-0 items-center justify-center rounded-md">
            <BirdIcon className="size-4" aria-hidden="true" />
          </span>
          <span className="hidden text-sm font-semibold tracking-tight sm:inline">TrogonAi Console</span>
        </span>
        <nav aria-label="Primary" className="flex flex-wrap items-center gap-1">
          {(features.size === 0 || features.has('board')) && (
            <Link to="/boards" className={navLink}>
              <KanbanIcon className="size-4 shrink-0" aria-hidden="true" />
              Board
            </Link>
          )}
          {features.has('workflows') && (
            <Link to="/workflows" className={navLink}>
              <WorkflowIcon className="size-4 shrink-0" aria-hidden="true" />
              Workflows
            </Link>
          )}
          {features.has('teams') && (
            <a href="/teams" className={navLink}>
              <UsersRoundIcon className="size-4 shrink-0" aria-hidden="true" />
              Agent teams
            </a>
          )}
          {providerSettings && (
            <a href="/provider-settings" className={navLink}>
              <PlugZapIcon className="size-4 shrink-0" aria-hidden="true" />
              Provider settings
            </a>
          )}
        </nav>
        <div className="ml-auto flex items-center gap-1">
          <ConsoleSignOut />
          <ThemeToggle collapsed />
        </div>
      </header>
      <main id="main" className="mx-auto w-full max-w-6xl min-w-0 flex-1 px-6 py-6">
        {children}
      </main>
    </div>
  );
}
