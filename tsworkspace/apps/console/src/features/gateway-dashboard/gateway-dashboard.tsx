import { QueryClient, QueryClientProvider, useQuery } from '@tanstack/react-query';
import {
  ArrowRightIcon,
  BirdIcon,
  CircleCheckIcon,
  CircleHelpIcon,
  CircleOffIcon,
  RefreshCwIcon,
  TerminalIcon,
  TriangleAlertIcon,
} from 'lucide-react';
import { useState } from 'react';
import { z } from 'zod';

import { ConsoleSignOut } from '@/components/console-session';
import { CopyButton } from '@/components/copy-button';
import { useDashboardCapabilities } from '@/components/dashboard-capabilities';
import { PageHeader } from '@/components/page-header';
import { ThemeProvider } from '@/components/theme-provider';
import { Button, buttonVariants } from '@/components/ui/button';
import { Card, CardContent, CardFooter, CardHeader, CardTitle } from '@/components/ui/card';
import { TooltipProvider } from '@/components/ui/tooltip';
import { sessionFetch } from '@/lib/console-session';
import { cn } from '@/lib/utils';

const probe = z.object({
  port: z.number().int().min(1).max(65535),
  status: z.enum(['reachable', 'unreachable', 'unexpected']),
});

async function checkListener(signal: AbortSignal) {
  const response = await sessionFetch('/__console/llm-gateway', {
    signal: AbortSignal.any([signal, AbortSignal.timeout(5000)]),
  });
  if (!response.ok) throw new Error('Gateway check unavailable');
  return probe.parse(await response.json());
}

const states = {
  checking: {
    icon: CircleHelpIcon,
    color: 'text-muted-foreground',
    title: 'Checking listener…',
    detail: 'Waiting for the local Console.',
  },
  unavailable: {
    icon: CircleHelpIcon,
    color: 'text-muted-foreground',
    title: 'Status unavailable',
    detail: 'The Console could not check the gateway. Check that the local Console server is running.',
  },
  reachable: {
    icon: CircleCheckIcon,
    color: 'text-success-ink',
    title: 'Listener reachable',
    detail: 'The gateway returned HTTP 204. Provider access requires an authenticated request.',
  },
  unreachable: {
    icon: CircleOffIcon,
    color: 'text-warning-ink',
    title: 'Listener unreachable',
    detail: 'No reply from the gateway. Start it or check that the configured ports match.',
  },
  unexpected: {
    icon: TriangleAlertIcon,
    color: 'text-warning-ink',
    title: 'Unexpected response',
    detail: 'A service answered on this port without returning HTTP 204. Check which process is listening.',
  },
};

const command = 'trogonai-llm-gateway serve --settings /etc/trogonai/llm.toml';

function Dashboard() {
  const features = useDashboardCapabilities();
  const check = useQuery({
    queryKey: ['local-llm-gateway'],
    queryFn: ({ signal }) => checkListener(signal),
    retry: false,
    networkMode: 'always',
    refetchInterval: 10_000,
  });
  // A failed refresh must never leave the previous successful check on screen.
  const result = check.isSuccess ? check.data : undefined;
  const status = result?.status ?? (check.isPending ? 'checking' : 'unavailable');
  const { icon: Icon, title, color, detail } = states[status];
  const address = result && 'http://127.0.0.1:' + result.port;
  const checkedAt = check.isError ? check.errorUpdatedAt : check.dataUpdatedAt;
  return (
    <>
      <header className="border-sidebar-border bg-sidebar/95 border-b">
        <div className="mx-auto flex min-h-14 max-w-4xl flex-wrap items-center gap-2.5 px-4 sm:px-6">
          <span className="keycap-primary flex size-8 items-center justify-center rounded-md">
            <BirdIcon className="size-4" aria-hidden="true" />
          </span>
          <div className="flex flex-1 flex-col gap-0.5 leading-none">
            <span className="text-sm font-semibold tracking-tight">TrogonAi</span>
            <span className="micro text-muted-foreground text-[9.5px]">Console</span>
          </div>
          <a className={buttonVariants({ variant: 'outline' })} href="/provider-settings" referrerPolicy="no-referrer">
            Provider settings <ArrowRightIcon aria-hidden="true" />
          </a>
          <ConsoleSignOut />
        </div>
      </header>
      <main className="mx-auto flex max-w-4xl flex-col gap-5 px-4 py-8 sm:px-6 sm:py-12">
        <PageHeader
          eyebrow="Local dashboard"
          title="LLM Gateway"
          actions={
            <Button variant="outline" disabled={check.isFetching} onClick={() => void check.refetch()}>
              <RefreshCwIcon aria-hidden="true" className={check.isFetching ? 'motion-safe:animate-spin' : ''} />{' '}
              Refresh
            </Button>
          }
        />
        <Card>
          <CardContent className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex flex-col gap-1">
              <h2 className="font-semibold">Personal accounts</h2>
              <p className="text-muted-foreground">Manage your provider connections.</p>
            </div>
            <a className={buttonVariants()} href="/provider-settings?view=personal" referrerPolicy="no-referrer">
              Connect account <ArrowRightIcon aria-hidden="true" />
            </a>
          </CardContent>
        </Card>
        <Card>
          <CardContent className="flex items-start gap-3 py-6">
            <Icon className={cn('mt-0.5 size-6 shrink-0', color)} aria-hidden="true" />
            <div className="flex min-w-0 flex-col gap-1.5">
              <h2 className={cn('text-lg font-semibold', color)}>
                <span role="status">{title}</span>
              </h2>
              <p className="text-muted-foreground text-sm">{detail}</p>
              {address && (
                <div className="mt-2 flex flex-wrap items-center gap-2">
                  <span className="micro text-muted-foreground">Base URL</span>
                  <code>{address}</code>
                  <CopyButton value={address} label="base URL" />
                </div>
              )}
            </div>
          </CardContent>
          <CardFooter className="text-muted-foreground flex-wrap justify-between text-xs">
            <code>HEAD /api/hello</code>
            <span>
              {checkedAt > 0 && <>Last check {new Date(checkedAt).toLocaleTimeString()} · </>}Every 10 seconds
            </span>
          </CardFooter>
        </Card>
        {(status === 'unreachable' || status === 'unexpected') && (
          <Card>
            <CardHeader>
              <CardTitle className="flex items-center gap-2">
                <TerminalIcon className="size-4" aria-hidden="true" />
                Start the gateway
              </CardTitle>
            </CardHeader>
            <CardContent className="flex flex-col gap-3">
              <p className="text-muted-foreground">
                Use your approved account settings file. Replace the example path with its location.
              </p>
              <div className="bg-muted flex items-center justify-between gap-2 rounded-md border px-3 py-2">
                <code className="break-all">{command}</code>
                <CopyButton value={command} label="start command" />
              </div>
              <p className="text-muted-foreground text-xs">
                To check another port, restart the Console with{' '}
                <code className="break-all">TROGONAI_LLM_GATEWAY_PORT</code> set to the port in your settings file.
              </p>
            </CardContent>
          </Card>
        )}
        <Card>
          <CardHeader className="flex-wrap">
            <CardTitle>Client endpoints</CardTitle>
            <span className="text-muted-foreground text-xs">Client authentication required</span>
          </CardHeader>
          <dl className="divide-y">
            {[
              { label: 'Messages and streaming', path: '/v1/messages' },
              { label: 'Token counting', path: '/v1/messages/count_tokens' },
            ].map(({ label, path }) => (
              <div key={path} className="flex flex-wrap items-center justify-between gap-2 px-4 py-3">
                <dt>{label}</dt>
                <dd className="flex items-center gap-2">
                  <span className="micro text-muted-foreground">POST</span>
                  <code className="text-xs break-all">{path}</code>
                </dd>
              </div>
            ))}
          </dl>
        </Card>
        {(features.has('setup') || features.has('sample-dashboard')) && (
          <footer className="text-muted-foreground flex flex-wrap gap-3 text-xs">
            {features.has('setup') && (
              <a className="underline underline-offset-4" href="/setup">
                Console setup and other deployments
              </a>
            )}
            {features.has('sample-dashboard') && (
              <a className="underline underline-offset-4" href="/providers">
                Explore the Console demo with sample data
              </a>
            )}
          </footer>
        )}
      </main>
    </>
  );
}

export default function GatewayDashboard() {
  const [client] = useState(() => new QueryClient());
  return (
    <ThemeProvider>
      <TooltipProvider>
        <QueryClientProvider client={client}>
          <Dashboard />
        </QueryClientProvider>
      </TooltipProvider>
    </ThemeProvider>
  );
}
