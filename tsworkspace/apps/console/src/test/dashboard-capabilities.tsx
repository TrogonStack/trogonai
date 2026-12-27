import type { ReactNode } from 'react';

import { DashboardCapabilities } from '@/components/dashboard-capabilities';
import type { DashboardFeature } from '@/lib/dashboard-features';

export function withFeatures(children: ReactNode, ...features: DashboardFeature[]) {
  return <DashboardCapabilities value={new Set(['provider-settings', ...features])}>{children}</DashboardCapabilities>;
}

export function capabilities(...features: DashboardFeature[]) {
  return Response.json({ kind: 'DashboardFeatures', spec: { enabled: ['provider-settings', ...features] } });
}
