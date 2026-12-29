import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { parseArgs } from 'node:util';

import { parse } from 'smol-toml';

import { parseDashboardFeatures, type DashboardFeature } from '../lib/dashboard-features.ts';

export class DashboardConfigError extends Error {}

export function loadDashboardFeatures(
  path = resolve(import.meta.dirname, '../../dashboard.toml'),
): ReadonlySet<DashboardFeature> {
  try {
    const source = new TextDecoder('utf-8', { fatal: true }).decode(readFileSync(path));
    return parseDashboardFeatures(parse(source));
  } catch {
    throw new DashboardConfigError('Cannot read dashboard configuration. Check the TOML file and enabled modules.');
  }
}

export function dashboardOptions(args: string[], { allowMkcert = false } = {}) {
  let values;
  try {
    values = parseArgs({
      args,
      options: {
        'dashboard-config': { type: 'string', multiple: true },
        mkcert: { type: 'boolean', multiple: true },
      },
    }).values;
  } catch {
    throw new DashboardConfigError(
      'Invalid Console startup arguments. Use --dashboard-config <path> to select a TOML file.',
    );
  }
  const paths = values['dashboard-config'] ?? [];
  const development = values.mkcert ?? [];
  if (paths.length > 1 || development.length > (allowMkcert ? 1 : 0))
    throw new DashboardConfigError('Unexpected or repeated Console startup option.');
  return { features: loadDashboardFeatures(paths[0]), development: development.length === 1 };
}

// Deployment configuration can narrow what the selected backend supports.
export function consoleFeatures(
  configured: ReadonlySet<DashboardFeature>,
  backend: 'compose' | 'relay' | 'local',
  boardAvailable = false,
  workflowsAvailable = false,
  teamsAvailable = false,
): ReadonlySet<DashboardFeature> {
  const supported: DashboardFeature[] = ['provider-settings'];
  if (backend === 'relay' || (backend === 'compose' && boardAvailable)) supported.push('board');
  if (backend === 'relay' && workflowsAvailable) supported.push('workflows');
  if (backend === 'relay' && teamsAvailable) supported.push('teams', 'team-membership');
  if (backend !== 'relay') supported.push('request-history');
  if (backend === 'compose') supported.push('gateway', 'worker-access', 'setup', 'sample-dashboard');
  if (backend !== 'relay' && !configured.has('provider-settings')) return new Set();
  return new Set(supported.filter((name) => configured.has(name)));
}
