// Keep deep links and post-login destinations limited to the Console route tree.
// Accept only raw pathnames, never an encoded path, query, fragment or origin.
const sections = new Set([
  'gateway',
  'workflows',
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
  'nats-administration',
]);
const details = new Set(['environments', 'projects', 'providers', 'schedules', 'sources', 'workspaces']);
const keySections = new Set(['backends', 'keys', 'migrations']);
const boardSections = new Set([
  'issues',
  'agents',
  'inbox',
  'triage',
  'insights',
  'projects',
  'workflow',
  'automation',
  'artifacts',
  'channels',
]);

// Board routes: /boards, /boards/{board}, /boards/{board}/{section} and /boards/{board}/issues/{issue}, plus the
// /board entry URL that redirects to one of them.
export function isBoardPath(path: string): boolean {
  if (path === '/board') return true;
  if (path.length > 512 || !/^\/boards(?:\/[A-Za-z0-9_-]+){0,3}\/?$/.test(path)) return false;
  const [, , board, section, issue] = path.replace(/\/$/, '').split('/');
  if (!board || !section) return true;
  return issue ? section === 'issues' : boardSections.has(section);
}

export function isDashboardPath(path: string): boolean {
  if (isBoardPath(path)) return true;
  if (path.length > 512 || !/^\/[a-z][a-z-]*(?:\/[A-Za-z0-9_-]+){0,2}\/?$/.test(path)) return false;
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
