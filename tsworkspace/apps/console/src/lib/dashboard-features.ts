import { isBoardPath, isDashboardPath } from './dashboard-path.ts';

const modules = [
  'board',
  'workflows',
  'provider-settings',
  'gateway',
  'worker-access',
  'request-history',
  'nats-administration',
  'setup',
  'sample-dashboard',
] as const;

export type DashboardFeature = (typeof modules)[number];
export const capabilitiesPath = '/api/capabilities';

function isFeature(value: unknown): value is DashboardFeature {
  return modules.some((name) => value === name);
}

export function parseDashboardFeatures(value: unknown): ReadonlySet<DashboardFeature> {
  if (
    typeof value !== 'object' ||
    !value ||
    Object.keys(value).length !== 2 ||
    !('kind' in value) ||
    value.kind !== 'DashboardFeatures' ||
    !('spec' in value) ||
    typeof value.spec !== 'object' ||
    !value.spec ||
    Object.keys(value.spec).length !== 1 ||
    !('enabled' in value.spec) ||
    !Array.isArray(value.spec.enabled) ||
    !value.spec.enabled.every(isFeature)
  )
    throw new Error('Invalid DashboardFeatures configuration');
  const enabled = new Set(value.spec.enabled);
  if (enabled.size !== value.spec.enabled.length) throw new Error('Repeated dashboard feature');
  if (
    !enabled.has('provider-settings') &&
    value.spec.enabled.some((feature) => feature !== 'board' && feature !== 'workflows')
  )
    throw new Error('Console modules require provider-settings');
  return enabled;
}

export function dashboardFeature(path: string): DashboardFeature | undefined {
  if (path === '/provider-settings' || path === '/provider-settings/') return 'provider-settings';
  if (path === '/workflows' || path === '/workflows/') return 'workflows';
  if (isBoardPath(path)) return 'board';
  if (!isDashboardPath(path)) return;
  if (path === '/gateway' || path === '/gateway/') return 'gateway';
  if (path === '/nats-administration' || path === '/nats-administration/') return 'nats-administration';
  if (path === '/setup' || path === '/setup/') return 'setup';
  return 'sample-dashboard';
}
