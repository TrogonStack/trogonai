import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, beforeEach, expect, it } from 'vitest';

import { loadPlanDeployment } from './plan-config';

const settings = `[deployment]
organization = "acme"
environment = "staging"

[oauth.application]
display_name = "Acme AI Staging"`;

let root: string;
let file: string;
beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), 'console-config-'));
  file = join(root, 'console.toml');
});
afterEach(() => rmSync(root, { recursive: true, force: true }));

it('uses local identity only when the settings path is omitted', () => {
  expect(loadPlanDeployment(undefined)).toEqual({
    organization: 'trogonai',
    environment: 'local',
    displayName: 'TrogonAI Local',
  });
  expect(() => loadPlanDeployment('')).toThrow();
  expect(() => loadPlanDeployment('relative.toml')).toThrow();
  expect(() => loadPlanDeployment(file)).toThrow();
  writeFileSync(file, settings);
  expect(loadPlanDeployment(file)).toEqual({
    organization: 'acme',
    environment: 'staging',
    displayName: 'Acme AI Staging',
  });
});

it.each([
  settings.replace('organization', 'org'),
  settings.replace('environment = "staging"', ''),
  settings.replace('staging', '../other'),
  settings.replace('staging', 'Prod'),
  settings.replace('acme', 'acme.dev'),
  settings.replace('Acme AI Staging', ''),
  settings.replace('Acme AI Staging', 'Acme\\nTest'),
  settings.replace('Acme AI Staging', 'Acme\\u202ETest'),
  settings + '\nclient_id = "unexpected"',
  settings + '\n[deployment]',
])('rejects invalid deployment settings without reverting to local (case $#)', (source) => {
  writeFileSync(file, source);
  expect(() => loadPlanDeployment(file)).toThrow();
});
