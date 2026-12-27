import { lazy, Suspense, type ComponentProps } from 'react';

import { useDashboardCapabilities } from '@/components/dashboard-capabilities';

const Workers = lazy(() => import('./worker-access').then(({ WorkerAccessPanel }) => ({ default: WorkerAccessPanel })));
const Ledger = lazy(() => import('./event-ledger').then(({ EventLedger }) => ({ default: EventLedger })));
const Traces = lazy(() => import('./request-traces').then(({ RequestTraces }) => ({ default: RequestTraces })));

export function WorkerAccessPanel(props: ComponentProps<typeof Workers>) {
  if (!useDashboardCapabilities().has('worker-access')) return null;
  return (
    <Suspense fallback={null}>
      <Workers {...props} />
    </Suspense>
  );
}

export function EventLedger(props: ComponentProps<typeof Ledger>) {
  if (!useDashboardCapabilities().has('request-history')) return null;
  return (
    <Suspense fallback={null}>
      <Ledger {...props} />
    </Suspense>
  );
}

export function RequestTraces(props: ComponentProps<typeof Traces>) {
  if (!useDashboardCapabilities().has('request-history')) return null;
  return (
    <Suspense fallback={null}>
      <Traces {...props} />
    </Suspense>
  );
}
