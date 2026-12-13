import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  creditableLogins,
  parseSubject,
  previousTag,
  renderDraft,
  sectionFor,
} from '../../.config/mise/lib/release-note-draft.mjs';

test('parseSubject reads a squash-merged conventional commit', () => {
  assert.deepEqual(parseSubject('fix(board): reject gateway consumers that allow parallel deliveries (#2332)'), {
    type: 'fix',
    scope: 'board',
    breaking: false,
    description: 'reject gateway consumers that allow parallel deliveries',
    pr: 2332,
  });
});

test('parseSubject keeps a direct commit and marks a breaking change', () => {
  assert.deepEqual(parseSubject('feat(harness)!: drop the legacy session flag'), {
    type: 'feat',
    scope: 'harness',
    breaking: true,
    description: 'drop the legacy session flag',
    pr: null,
  });
  assert.deepEqual(parseSubject('Update the README (#12)'), {
    type: null,
    scope: null,
    breaking: false,
    description: 'Update the README',
    pr: 12,
  });
});

test('sectionFor maps scopes to product areas and skips housekeeping', () => {
  assert.equal(sectionFor(parseSubject('fix(board): a (#1)'), ''), 'Board');
  assert.equal(sectionFor(parseSubject('feat(credential-broker): a (#1)'), ''), 'Credential Broker');
  assert.equal(sectionFor(parseSubject('feat(wag-issuer): a (#1)'), ''), 'Other improvements');
  assert.equal(sectionFor(parseSubject('fix(wag-issuer): a (#1)'), ''), 'Other bug fixes');
  assert.equal(sectionFor(parseSubject('feat(harness)!: a (#1)'), ''), 'Breaking changes');
  assert.equal(sectionFor(parseSubject('fix(harness): a (#1)'), 'BREAKING CHANGE: the flag is gone'), 'Breaking changes');
  assert.equal(sectionFor(parseSubject('refactor(harness): a (#1)'), ''), null);
  assert.equal(sectionFor(parseSubject('chore(main): release trogonai-agent 0.2.0 (#9)'), ''), null);
});

test('creditableLogins credits people and never automation accounts', () => {
  const authors = [
    { user: { login: 'enilsen16' } },
    { user: { login: 'claude' } },
    { user: { login: 'Copilot' } },
    { user: { login: 'dependabot[bot]' } },
    { user: null },
    { user: { login: 'yordis' } },
    { user: { login: 'enilsen16' } },
  ];
  assert.deepEqual(creditableLogins(authors), ['enilsen16', 'yordis']);
});

test('previousTag picks the highest earlier release of the same component', () => {
  const tags = ['trogonai-agent@v0.1.0', 'trogonai-agent@v0.1.10', 'trogonai-agent@v0.2.0', 'acp-nats-stdio@v0.1.9', 'v0.1.11'];
  assert.equal(previousTag(tags, 'trogonai-agent', '0.2.0'), 'trogonai-agent@v0.1.10');
  assert.equal(previousTag(tags, 'trogonai-agent', '0.1.0'), null);
  assert.equal(previousTag(tags, 'trogonai-agent', '1.0.0-rc.1'), 'trogonai-agent@v0.2.0');
});

test('previousTag skips malformed versions and compares prereleases in SemVer order', () => {
  const tags = ['agent@v1.0.0-rc.2', 'agent@v1.0.0-rc.10', 'agent@v1.0.0-rc.011', 'agent@v1.0.0-rc..12'];
  assert.equal(previousTag(tags, 'agent', '1.0.0'), 'agent@v1.0.0-rc.10');
  assert.equal(previousTag(['agent@v1.0.0-Z', 'agent@v1.0.0-a'], 'agent', '1.0.0'), 'agent@v1.0.0-a');
});

test('renderDraft credits contributors and links every change to its source', () => {
  const draft = renderDraft({
    component: 'trogonai-agent',
    label: 'TrogonAI Agent',
    version: '0.2.0',
    date: '2026-12-11',
    repo: 'TrogonStack/trogonai',
    commits: [
      { sha: 'a'.repeat(40), subject: 'fix(board): reject parallel deliveries (#2332)', body: '', logins: ['enilsen16'] },
      { sha: 'b'.repeat(40), subject: 'feat(harness): journal reopened sessions (#2306)', body: '', logins: ['yordis', 'enilsen16'] },
      { sha: 'c'.repeat(40), subject: 'fix: tidy a typo', body: '', logins: ['yordis'] },
      { sha: 'd'.repeat(40), subject: 'refactor(harness): split a module (#2360)', body: '', logins: ['newcomer'] },
    ],
  });

  assert.match(draft, /^---\nrelease:\n  component: trogonai-agent\n  version: 0\.2\.0\n  date: 2026-12-11\n  summary: ""\n---\n/);
  assert.match(draft, /^# TrogonAI Agent v0\.2\.0$/m);
  assert.match(draft, /\*\*Release scale:\*\* 3 pull requests, 1 direct commit and 3 contributors\./);
  assert.match(draft, /## Harness\n\n- Journal reopened sessions\.\n/);
  assert.match(draft, /  <https:\/\/github\.com\/TrogonStack\/trogonai\/pull\/2306>\n\n  Thanks \[@yordis\]\(https:\/\/github\.com\/yordis\) and \[@enilsen16\]\(https:\/\/github\.com\/enilsen16\)\./);
  assert.match(draft, /## Other bug fixes\n\n- Tidy a typo\.[\s\S]*<https:\/\/github\.com\/TrogonStack\/trogonai\/commit\/c{40}>/);
  assert.doesNotMatch(draft, /Split a module/);
  assert.match(draft, /## Contributors\n\nThanks to everyone who worked on this release: \[@enilsen16\]\(https:\/\/github\.com\/enilsen16\), \[@newcomer\]\(https:\/\/github\.com\/newcomer\) and \[@yordis\]\(https:\/\/github\.com\/yordis\)\.\n$/);
  assert.ok(draft.indexOf('## Harness') < draft.indexOf('## Board'));
  assert.ok(draft.indexOf('## Harness') < draft.indexOf('## Other bug fixes'));
  assert.doesNotMatch(draft, /\u2014/);
});
