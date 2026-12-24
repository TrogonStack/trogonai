import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { acceptanceInputSchema, acceptanceReportSchema, runAcceptance } from '../scripts/acceptance.ts';

test('default acceptance CLI stdout is exactly one validated JSON report', () => {
  const output = execFileSync(
    process.execPath,
    [
      fileURLToPath(new URL('../scripts/acceptance.ts', import.meta.url)),
      '--source-revision',
      '0'.repeat(40),
      '--source-dirty',
      'true',
    ],
    { encoding: 'utf8' },
  );
  const report = acceptanceReportSchema.parse(JSON.parse(output));
  assert.equal(report.status, 'passed');
  assert.equal(report.scenarios.length, 11);
  assert.ok(
    report.scenarios
      .find(({ id }) => id === 'slack_provider_normalization')
      ?.assertions.includes('real_slack_adapter_refused_bad_signature'),
  );
});

test('mock acceptance runs the compiled mount and SDK worker and qualifies simulated boundaries', async () => {
  const report = await runAcceptance({ source: { revision: '0'.repeat(40), dirty: true } });
  assert.equal(report.status, 'passed', JSON.stringify(report.scenarios.filter(({ status }) => status === 'failed')));
  assert.equal(report.mode, 'mock');
  assert.equal(report.source.dirty, true);
  assert.ok(report.actual.includes('backend_runWatchers'));
  assert.ok(report.simulated.includes('JetStream_journal'));
  assert.ok(report.simulated.includes('OIDC_identity_verification'));
  assert.equal(report.scenarios.length, 11);
  assert.ok(
    report.scenarios
      .find(({ id }) => id === 'retry_after_import')
      ?.assertions.includes('injected_failure_was_observed'),
  );
  assert.ok(
    report.scenarios
      .find(({ id }) => id === 'slack_provider_normalization')
      ?.assertions.includes('actual_slack_file_delivery_preserved_bytes'),
  );
  assert.equal(acceptanceReportSchema.safeParse({ ...report, scenarios: [] }).success, false);
  assert.equal(acceptanceReportSchema.safeParse({ ...report, status: 'failed' }).success, false);
  assert.equal(acceptanceReportSchema.safeParse({ ...report, mode: 'live' }).success, false);
  assert.equal(acceptanceReportSchema.safeParse({ ...report, simulated: [] }).success, false);
  assert.equal(acceptanceReportSchema.safeParse({ ...report, simulated: undefined }).success, false);
  assert.equal(
    acceptanceReportSchema.safeParse({ ...report, actual: [...report.actual, 'native_gateway_live'] }).success,
    false,
  );
  assert.equal(
    acceptanceReportSchema.safeParse({
      ...report,
      fingerprints: { ...report.fingerprints, runnerSha256: 'z'.repeat(64) },
    }).success,
    false,
  );
  assert.equal(
    acceptanceReportSchema.safeParse({
      ...report,
      fingerprints: { ...report.fingerprints, hostingDistSha256: '0'.repeat(63) },
    }).success,
    false,
  );
  assert.equal(
    acceptanceReportSchema.safeParse({
      ...report,
      scenarios: report.scenarios.map((scenario) => ({ ...scenario, assertions: [] })),
    }).success,
    false,
  );
  assert.equal(
    acceptanceReportSchema.safeParse({
      ...report,
      scenarios: report.scenarios.map((scenario) => ({ ...scenario, failure: 'ignored_failure' })),
    }).success,
    false,
  );
});

test('acceptance refuses missing dirty-source provenance and invalid source identity', () => {
  assert.equal(acceptanceInputSchema.safeParse({ source: { revision: '0'.repeat(40) } }).success, false);
  assert.equal(acceptanceInputSchema.safeParse({ source: { revision: 'unknown', dirty: true } }).success, false);
});
