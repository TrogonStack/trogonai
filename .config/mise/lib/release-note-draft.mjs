// Drafts docs/releases/<component>/v<version>/index.md from the commits a
// component version ships: one placeholder bullet per user-facing change,
// grouped by product area, each linked to its pull request and crediting the
// people who wrote it. A person still rewrites the draft before it ships.
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';
import { compareVersions, SEMVER } from '../../../docs/.vitepress/theme/releaseVersion.ts';

const SUBJECT = /^(?<type>[a-z]+)(?:\((?<scope>[^)]+)\))?(?<breaking>!)?: (?<description>.+)$/;
const PR_SUFFIX = / \(#(\d+)\)$/;
const RELEASE_COMMIT = /^chore(?:\([^)]*\))?: release\b/;
const BREAKING_FOOTER = /^BREAKING[ -]CHANGE: /m;

// Section order and the scopes that land in each, as named on the product pages.
const AREAS = [
  ['Agents', ['agents', 'agent']],
  ['Harness', ['harness']],
  ['Sessions', ['sessions', 'session']],
  ['Sandbox', ['sandbox']],
  ['Board', ['board']],
  ['Scheduler', ['scheduler']],
  ['Channels', ['channels', 'channel']],
  ['Connectors', ['connectors', 'connector']],
  ['Credential Broker', ['credential-broker']],
  ['Keys & Secrets', ['keys-and-secrets', 'secrets']],
  ['Protocols', ['protocols', 'protocol']],
  ['Security and Privacy', ['security', 'privacy']],
];
const SECTIONS = ['Breaking changes', ...AREAS.map(([name]) => name), 'Other improvements', 'Other bug fixes'];
const SCOPE_AREA = new Map(AREAS.flatMap(([name, scopes]) => scopes.map((scope) => [scope, name])));
const IMPROVEMENT_TYPES = new Set(['feat', 'perf']);
const FIX_TYPES = new Set(['fix', 'revert']);

// Accounts that commit for a tool, not a person. GitHub maps their commit
// trailers to these users, so they need excluding by name as well as by type.
const AUTOMATION_LOGINS = new Set([
  'claude',
  'copilot',
  'cursoragent',
  'codex',
  'chatgpt-codex-connector',
  'devin-ai-integration',
  'google-labs-jules',
  'gemini-code-assist',
  'coderabbitai',
  'dependabot',
  'renovate',
  'github-actions',
]);

export function parseSubject(subject) {
  const prMatch = subject.match(PR_SUFFIX);
  const pr = prMatch ? Number(prMatch[1]) : null;
  const text = prMatch ? subject.slice(0, prMatch.index) : subject;
  const match = text.match(SUBJECT);
  if (!match) return { type: null, scope: null, breaking: false, description: text, pr };
  const { type, scope, breaking, description } = match.groups;
  return { type, scope: scope ?? null, breaking: breaking === '!', description, pr };
}

// The section a commit's change belongs in, or null for changes a reader of
// the release does not see, such as housekeeping and refactors.
export function sectionFor(parsed, body) {
  if (parsed.breaking || BREAKING_FOOTER.test(body)) return 'Breaking changes';
  const fix = FIX_TYPES.has(parsed.type);
  if (parsed.type !== null && !fix && !IMPROVEMENT_TYPES.has(parsed.type)) return null;
  const area = SCOPE_AREA.get((parsed.scope ?? '').split(',')[0].trim().toLowerCase());
  if (area) return area;
  return fix ? 'Other bug fixes' : 'Other improvements';
}

// authors: Commit.authors nodes from the GitHub GraphQL API. A null user is an
// email no account claims, which is never a person to thank by handle.
export function creditableLogins(authors) {
  const logins = [];
  const seen = new Set();
  for (const author of authors) {
    const login = author.user?.login;
    if (!login || login.endsWith('[bot]')) continue;
    const key = login.toLowerCase();
    if (AUTOMATION_LOGINS.has(key) || seen.has(key)) continue;
    seen.add(key);
    logins.push(login);
  }
  return logins;
}

export function previousTag(tags, component, version) {
  const prefix = `${component}@v`;
  let previous = null;
  for (const tag of tags) {
    if (!tag.startsWith(prefix)) continue;
    const candidate = tag.slice(prefix.length);
    if (!SEMVER.test(candidate) || compareVersions(candidate, version) >= 0) continue;
    if (previous === null || compareVersions(candidate, previous) > 0) previous = candidate;
  }
  return previous === null ? null : `${prefix}${previous}`;
}

function plural(count, word) {
  return `${count} ${word}${count === 1 ? '' : 's'}`;
}

function capitalize(text) {
  const trimmed = text.trim();
  return trimmed.charAt(0).toUpperCase() + trimmed.slice(1);
}

function sentence(text) {
  const capitalized = capitalize(text);
  return /[.!?]$/.test(capitalized) ? capitalized : `${capitalized}.`;
}

function listOf(items) {
  if (items.length <= 1) return items.join('');
  return `${items.slice(0, -1).join(', ')} and ${items.at(-1)}`;
}

function handle(login) {
  return `[@${login}](https://github.com/${login})`;
}

function sourceToggle(change, repo, indent) {
  const source = change.pr === null
    ? `https://github.com/${repo}/commit/${change.sha}`
    : `https://github.com/${repo}/pull/${change.pr}`;
  const lines = ['<details class="release-source-toggle">', '<summary>More details</summary>', '', `<${source}>`, ''];
  if (change.logins.length > 0) lines.push(`Thanks ${listOf(change.logins.map(handle))}.`, '');
  lines.push('</details>');
  return lines.map((line) => (line === '' ? '' : `${indent}${line}`)).join('\n');
}

// commits: [{sha, subject, body, logins}] in the range, newest first, where
// logins are the creditable authors from creditableLogins.
export function renderDraft({ component, label, version, date, repo, commits }) {
  const shipped = commits.filter((commit) => !RELEASE_COMMIT.test(commit.subject));
  const pullRequests = shipped.filter((commit) => PR_SUFFIX.test(commit.subject)).length;
  const direct = shipped.length - pullRequests;
  const everyone = creditableLogins(shipped.flatMap((commit) => commit.logins.map((login) => ({ user: { login } }))))
    .sort((left, right) => left.localeCompare(right, 'en', { sensitivity: 'base' }));

  const sections = new Map(SECTIONS.map((name) => [name, []]));
  for (const commit of shipped) {
    const parsed = parseSubject(commit.subject);
    const section = sectionFor(parsed, commit.body);
    if (section !== null) sections.get(section).push({ ...parsed, sha: commit.sha, logins: commit.logins });
  }

  const out = [
    '---',
    'release:',
    `  component: ${component}`,
    `  version: ${version}`,
    `  date: ${date}`,
    '  summary: ""',
    '---',
    '',
    '<!--',
    'Drafted by `mise run releases:draft-note`. Write the summary and the opening',
    'paragraph, rewrite each change for readers, move the changes worth upgrading',
    'for into Highlights, then delete this comment. The docs build fails until the',
    'summary is written.',
    '-->',
    '',
    `# ${label} v${version}`,
    '',
    '<ReleaseHeader />',
    '',
    `${label} ${version} is ...`,
    '',
    `**Release scale:** ${plural(pullRequests, 'pull request')}, ${plural(direct, 'direct commit')} and ${plural(everyone.length, 'contributor')}.`,
  ];

  for (const [name, changes] of sections) {
    if (changes.length === 0) continue;
    out.push('', `## ${name}`);
    if (name === 'Breaking changes') {
      for (const change of changes) {
        out.push(
          '',
          `### ${capitalize(change.description)}`,
          '',
          '**Breaking.** What behaves differently after the upgrade, and why.',
          '',
          'What changes:',
          '',
          '- One observable difference per bullet.',
          '',
          'Migration:',
          '',
          '- One step per bullet, in the order to run them.',
          '',
          sourceToggle(change, repo, ''),
        );
      }
      continue;
    }
    for (const change of changes) {
      out.push('', `- ${sentence(change.description)}`, '', sourceToggle(change, repo, '  '));
    }
  }

  if (everyone.length > 0) {
    out.push('', '## Contributors', '', `Thanks to everyone who worked on this release: ${listOf(everyone.map(handle))}.`);
  }
  return `${out.join('\n')}\n`;
}

function git(root, args) {
  return execFileSync('git', args, { cwd: root, encoding: 'utf8' });
}

function gh(root, args) {
  return execFileSync('gh', args, { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
}

function componentDirectory(root, component) {
  const config = JSON.parse(fs.readFileSync(path.join(root, '.github/release-please-config.json'), 'utf8'));
  const entry = Object.entries(config.packages).find(([, settings]) => settings.component === component);
  if (!entry) throw new Error(`${component} is not a component in .github/release-please-config.json`);
  return entry[0];
}

function tagExists(root, tag) {
  try {
    git(root, ['rev-parse', '--verify', '--quiet', `refs/tags/${tag}`]);
    return true;
  } catch {
    return false;
  }
}

function rangeCommits(root, range, directory) {
  const separator = '\x1f';
  const terminator = '\x1e';
  const output = git(root, ['log', '--no-merges', `--format=%H${separator}%s${separator}%b${terminator}`, ...range, '--', directory]);
  return output
    .split(terminator)
    .map((record) => record.replace(/^\n/, ''))
    .filter((record) => record.length > 0)
    .map((record) => {
      const [sha, subject, body] = record.split(separator);
      return { sha, subject, body: body ?? '' };
    });
}

function commitAuthors(root, repo, shas) {
  const [owner, name] = repo.split('/');
  const authors = new Map();
  for (let start = 0; start < shas.length; start += 50) {
    const batch = shas.slice(start, start + 50);
    const fields = batch
      .map((sha, index) => `c${index}: object(oid: "${sha}") { ... on Commit { authors(first: 25) { nodes { user { login } } } } }`)
      .join(' ');
    const query = `query($owner: String!, $name: String!) { repository(owner: $owner, name: $name) { ${fields} } }`;
    const response = JSON.parse(gh(root, ['api', 'graphql', '-f', `query=${query}`, '-f', `owner=${owner}`, '-f', `name=${name}`]));
    batch.forEach((sha, index) => {
      authors.set(sha, response.data.repository[`c${index}`]?.authors.nodes ?? []);
    });
  }
  return authors;
}

function releaseDate(root, tag) {
  try {
    return gh(root, ['release', 'view', tag, '--json', 'publishedAt', '--jq', '.publishedAt']).trim().slice(0, 10);
  } catch {
    return new Date().toISOString().slice(0, 10);
  }
}

async function main() {
  const { values, positionals } = parseArgs({
    allowPositionals: true,
    options: { from: { type: 'string' }, to: { type: 'string' }, print: { type: 'boolean', default: false } },
  });
  const [component, version] = positionals;
  if (!component || !version) throw new Error('usage: release-note-draft.mjs <component> <version> [--from <ref>] [--to <ref>] [--print]');
  if (!SEMVER.test(version)) throw new Error(`${version} is not a semantic version without a leading v or build metadata`);

  const root = git(process.cwd(), ['rev-parse', '--show-toplevel']).trim();
  const { RELEASE_COMPONENT_LABELS } = await import(pathToFileURL(path.join(root, 'docs/.vitepress/theme/releaseComponents.ts')).href);
  const label = RELEASE_COMPONENT_LABELS[component];
  if (!label) throw new Error(`${component} is not listed in docs/.vitepress/theme/releaseComponents.ts`);

  const directory = componentDirectory(root, component);
  const tag = `${component}@v${version}`;
  let to = values.to;
  if (to === undefined) {
    to = tagExists(root, tag) ? tag : 'HEAD';
    if (to === 'HEAD') process.stderr.write(`${tag} is not a local tag, so the draft runs to HEAD. Run git fetch --tags to draft from the tag.\n`);
  }
  const from = values.from ?? previousTag(git(root, ['tag', '--list', `${component}@v*`]).split('\n'), component, version);
  const range = from === null ? [to] : [`${from}..${to}`];

  const repo = gh(root, ['repo', 'view', '--json', 'nameWithOwner', '--jq', '.nameWithOwner']).trim();
  const commits = rangeCommits(root, range, directory);
  const authors = commitAuthors(root, repo, commits.map((commit) => commit.sha));
  const draft = renderDraft({
    component,
    label,
    version,
    date: releaseDate(root, tag),
    repo,
    commits: commits.map((commit) => ({ ...commit, logins: creditableLogins(authors.get(commit.sha) ?? []) })),
  });

  if (values.print) {
    process.stdout.write(draft);
    return;
  }
  const target = path.join(root, 'docs/releases', component, `v${version}`, 'index.md');
  if (fs.existsSync(target)) throw new Error(`${path.relative(root, target)} exists. Use --print to compare against it.`);
  fs.mkdirSync(path.dirname(target), { recursive: true });
  fs.writeFileSync(target, draft, { flag: 'wx' });
  process.stdout.write(`Wrote ${path.relative(root, target)} from ${range.join(' ')} in ${directory}.\n`);
}

if (process.argv[1] && fs.realpathSync(process.argv[1]) === fs.realpathSync(fileURLToPath(import.meta.url))) {
  main().catch((error) => {
    process.stderr.write(`${error.message}\n`);
    process.exit(1);
  });
}
