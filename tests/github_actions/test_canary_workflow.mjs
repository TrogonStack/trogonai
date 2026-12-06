import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';
import yaml from 'js-yaml';

const root = fileURLToPath(new URL('../../', import.meta.url));
const load = (name) => yaml.load(
  fs.readFileSync(path.join(root, '.github/workflows', name), 'utf8'),
);

const canary = load('canary-container-images.yml');
const artifacts = load('container-artifacts.yml');
const preview = load('pr-preview-container-images.yml');

function checkout(job) {
  return job.steps.find((step) => step.uses?.startsWith('actions/checkout@'));
}

test('canary runs only on the ten-minute schedule or manual dispatch', () => {
  assert.deepEqual(Object.keys(canary.on).sort(), ['schedule', 'workflow_dispatch']);
  assert.deepEqual(canary.on.schedule, [{ cron: '*/10 * * * *' }]);
});

test('canary resolves the main tip once and skips an already published commit', () => {
  const resolve = canary.jobs.resolve;
  assert.equal(resolve.if, "github.ref == 'refs/heads/main'");
  assert.deepEqual(resolve.permissions, { contents: 'read', statuses: 'read' });
  assert.equal(resolve.outputs.sha, '${{ steps.resolve.outputs.sha }}');
  assert.equal(resolve.outputs.published, '${{ steps.resolve.outputs.published }}');
  assert.equal(
    resolve.steps.at(-1).run,
    'mise run --skip-tools github:workflows:canary-container-images:resolve-canary-target',
  );
});

test('canary delegates only the resolved main SHA to the reusable publisher', () => {
  const publish = canary.jobs.publish;
  assert.equal(publish.uses, './.github/workflows/container-artifacts.yml');
  assert.equal(publish.secrets, 'inherit');
  assert.equal(publish.needs, 'resolve');
  assert.match(publish.if, /needs\.resolve\.result == 'success'/);
  assert.match(publish.if, /needs\.resolve\.outputs\.published == 'false'/);
  assert.deepEqual(publish.with, {
    ref: '${{ needs.resolve.outputs.sha }}',
    image_tag: '${{ needs.resolve.outputs.sha }}',
    image_tags: 'type=raw,value=canary\ntype=raw,value=${{ needs.resolve.outputs.sha }}\n',
    chart_version: '0.0.0-sha-${{ needs.resolve.outputs.sha }}',
    chart_image_tag: '${{ needs.resolve.outputs.sha }}',
    cache_scope: 'canary',
  });
  assert.equal(publish.permissions.statuses, undefined);
});

test('only the canary mark job writes the publication status, after publish succeeds', () => {
  for (const [id, job] of Object.entries(canary.jobs)) {
    if (id === 'mark') continue;
    assert.notEqual(job.permissions?.statuses, 'write', id);
  }

  const mark = canary.jobs.mark;
  assert.deepEqual(mark.needs, ['resolve', 'publish']);
  assert.match(mark.if, /needs\.publish\.result == 'success'/);
  assert.deepEqual(mark.permissions, { contents: 'read', statuses: 'write' });
  assert.equal(checkout(mark).with.ref, '${{ needs.resolve.outputs.sha }}');
  assert.equal(
    mark.steps.at(-1).run,
    'mise run --skip-tools github:workflows:canary-container-images:mark-canary-published',
  );
  assert.equal(mark.steps.at(-1).env.CANARY_SHA, '${{ needs.resolve.outputs.sha }}');
  assert.equal(mark.steps.at(-1).env.GITHUB_SHA, undefined);
});

test('the reusable publisher is workflow_call only with explicit artifact inputs', () => {
  assert.deepEqual(Object.keys(artifacts.on), ['workflow_call']);
  assert.deepEqual(Object.keys(artifacts.on.workflow_call.inputs).sort(), [
    'cache_scope',
    'chart_image_tag',
    'chart_version',
    'image_tag',
    'image_tags',
    'ref',
  ]);
});

test('the reusable publisher checks out and builds only its input ref', () => {
  for (const id of ['binary', 'build-and-push', 'publish-charts']) {
    const job = artifacts.jobs[id];
    assert.equal(checkout(job).with.ref, '${{ inputs.ref }}', id);
  }

  const metadata = artifacts.jobs['build-and-push'].steps.find((step) => step.id === 'meta');
  assert.equal(metadata.with.tags, '${{ inputs.image_tags }}');
  assert.match(metadata.with.labels, /org\.opencontainers\.image\.revision=\$\{\{ inputs\.ref \}\}/);
  assert.match(metadata.with.annotations, /org\.opencontainers\.image\.revision=\$\{\{ inputs\.ref \}\}/);

  for (const id of ['binary', 'build-and-push']) {
    const published = artifacts.jobs[id].steps.find((step) => step.id === 'published');
    assert.equal(published.env.IMAGE_REF, '${{ env.IMAGE }}:${{ inputs.image_tag }}', id);
  }
});

test('both publisher matrices come from one read-only catalog job', () => {
  const plan = artifacts.jobs.plan;
  assert.deepEqual(plan.permissions, { contents: 'read' });
  assert.equal(checkout(plan).with.ref, '${{ github.workflow_sha }}');
  assert.equal(checkout(plan).with['persist-credentials'], false);
  assert.deepEqual(plan.outputs, {
    binary: '${{ steps.matrix.outputs.binary }}',
    images: '${{ steps.matrix.outputs.images }}',
  });
  assert.equal(plan.steps.at(-1).run, 'mise run --skip-tools github:workflows:container-artifacts:image-matrices');
  assert.equal(artifacts.jobs.binary.needs, 'plan');
  assert.equal(artifacts.jobs.binary.strategy.matrix, '${{ fromJSON(needs.plan.outputs.binary) }}');
  const publish = artifacts.jobs['build-and-push'];
  assert.deepEqual(publish.needs, ['plan', 'binary']);
  assert.equal(publish.if, "${{ !cancelled() && needs.plan.result == 'success' }}");
  assert.equal(publish.strategy.matrix, '${{ fromJSON(needs.plan.outputs.images) }}');
});

test('the reusable publisher parameterizes caches and chart image versions', () => {
  const steps = artifacts.jobs['build-and-push'].steps;
  for (const step of steps) {
    for (const key of ['cache-from', 'cache-to']) {
      if (step.with?.[key]) {
        assert.match(step.with[key], /scope=\$\{\{ matrix\.service \}\}-\$\{\{ inputs\.cache_scope \}\}/);
      }
    }
  }

  const publish = artifacts.jobs['publish-charts'];
  assert.equal(publish.permissions.statuses, undefined);
  const step = publish.steps.find((candidate) => candidate.run?.endsWith(':publish-charts'));
  assert.equal(step.env.COMMIT, '${{ inputs.ref }}');
  assert.equal(step.env.CHART_VERSION, '${{ inputs.chart_version }}');
  assert.equal(step.env.CHART_IMAGE_TAG, '${{ inputs.chart_image_tag }}');
});

test('the reusable publisher owns its tasks and never writes canary status', () => {
  for (const [id, job] of Object.entries(artifacts.jobs)) {
    assert.notEqual(job.permissions?.statuses, 'write', id);
    for (const step of job.steps ?? []) {
      if (step.run === undefined) continue;
      assert.match(step.run, /^mise run --skip-tools github:workflows:container-artifacts:[a-z0-9-]+$/, `${id}: ${step.run}`);
      assert.doesNotMatch(step.run, /mark-canary-published/);
    }
  }
  assert.doesNotMatch(JSON.stringify(artifacts), /canary\/published/);
});

test('PR preview runs only for pull request label and update events', () => {
  assert.deepEqual(Object.keys(preview.on), ['pull_request']);
  assert.deepEqual(preview.on.pull_request.types, ['labeled', 'synchronize', 'reopened']);
});

test('PR preview is same-repository, preview-labeled, and uses the PR head SHA', () => {
  const job = preview.jobs.preview;
  assert.match(job.if, /github\.event\.pull_request\.head\.repo\.full_name == github\.repository/);
  assert.match(job.if, /github\.event\.pull_request\.state == 'open'/);
  assert.match(job.if, /contains\(github\.event\.pull_request\.labels\.\*\.name, 'preview'\)/);
  assert.match(job.if, /github\.event\.action != 'labeled' \|\| github\.event\.label\.name == 'preview'/);
  assert.equal(job.uses, './.github/workflows/container-artifacts.yml');
  assert.equal(job.secrets, 'inherit');
  assert.equal(job.with.ref, '${{ github.event.pull_request.head.sha }}');
});

test('PR preview publishes only immutable tags containing the PR number and head SHA', () => {
  const job = preview.jobs.preview;
  const number = '${{ github.event.pull_request.number }}';
  const sha = '${{ github.event.pull_request.head.sha }}';
  const imageTag = `pr-${number}-${sha}`;
  assert.equal(job.with.image_tag, imageTag);
  assert.equal(job.with.image_tags, `type=raw,value=${imageTag}`);
  assert.equal(job.with.chart_version, `0.0.0-${imageTag}`);
  assert.equal(job.with.chart_image_tag, imageTag);
  assert.equal(job.with.cache_scope, `pr-${number}`);
  assert.doesNotMatch(JSON.stringify(job.with), /value=canary|0\.0\.0-sha-/);
});

test('PR preview serializes publication for the same PR and head without cancelling an active run', () => {
  assert.equal(preview.concurrency, undefined);
  assert.deepEqual(preview.jobs.preview.concurrency, {
    group: 'pr-preview-container-images-${{ github.event.pull_request.number }}-${{ github.event.pull_request.head.sha }}',
    'cancel-in-progress': false,
  });
  assert.equal(preview.permissions.statuses, undefined);
  assert.deepEqual(preview.jobs.preview.permissions, {
    actions: 'write',
    contents: 'read',
    'id-token': 'write',
    packages: 'write',
  });
  for (const job of Object.values(preview.jobs)) {
    assert.equal(job.permissions?.statuses, undefined);
    for (const step of job.steps ?? []) assert.equal(step.run, undefined);
  }
  assert.doesNotMatch(JSON.stringify(preview), /canary\/published/);
});
