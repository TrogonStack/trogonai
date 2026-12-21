// Keep deep links and post-login destinations limited to the Console route tree.
// Accept only raw pathnames, never an encoded path, query, fragment or origin.
const sections = new Set([
  'gateway',
  'setup',
  'teams',
  'environments',
  'projects',
  'providers',
  'schedules',
  'secrets',
  'keys',
  'sources',
  'workspaces',
]);
const details = new Set(['environments', 'projects', 'providers', 'schedules', 'sources', 'workspaces']);
const keySections = new Set(['backends', 'keys', 'migrations']);

export function isDashboardPath(path: string): boolean {
  if (path.length > 512 || !/^\/[a-z]+(?:\/[A-Za-z0-9_-]+){0,2}\/?$/.test(path)) return false;
  const [, section, child, id] = path.replace(/\/$/, '').split('/');
  if (!child) return sections.has(section);
  if (section === 'keys') return keySections.has(child);
  if (id) {
    return (
      (section === 'secrets' && (child === 'credentials' || child === 'vaults')) ||
      (section === 'sources' && child === 'webhooks')
    );
  }
  return details.has(section) || (section === 'secrets' && child === 'new');
}
