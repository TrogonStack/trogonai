import { createContext, useContext } from 'react';

import { capabilitiesPath, parseDashboardFeatures, type DashboardFeature } from '@/lib/dashboard-features';

export const DashboardCapabilities = createContext<ReadonlySet<DashboardFeature>>(new Set());

export function useDashboardCapabilities() {
  return useContext(DashboardCapabilities);
}

export async function readConsoleCapabilities(signal: AbortSignal) {
  const response = await fetch(capabilitiesPath, {
    credentials: 'same-origin',
    mode: 'same-origin',
    cache: 'no-store',
    redirect: 'error',
    signal,
  });
  if (response.status !== 200) throw new Error('Console capabilities unavailable');
  const features = parseDashboardFeatures(await response.json());
  if (!features.has('provider-settings')) throw new Error('Console disabled');
  return features;
}
