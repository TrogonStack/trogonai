import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, readFileSync, readdirSync, statSync, symlinkSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const root = process.argv[2];
const json = (path) => JSON.parse(readFileSync(path, 'utf8'));
const mode = (path) => statSync(path).mode & 0o777;
const named = (entries, name) => entries.find((entry) => entry.name === name);
const variables = (container) => Object.fromEntries((container.env ?? []).map(({ name, value }) => [name, value]));

for (const [name, tenant, audience, port, subscribed] of [
  ['workflows', 'render-only-tenant', 'console-render', 8789, false],
  ['scheduled', 'TENANT_ACCOUNT', 'console', 8931, true],
]) {
  const manifest = json(join(root, name + '.json'));
  const resource = (kind) => manifest.find((entry) => entry.kind === kind);
  const deployment = resource('Deployment').spec;
  const pod = deployment.template.spec;
  const prepare = named(pod.initContainers, 'prepare-workflows');
  const server = named(pod.containers, 'workflows');
  assert.equal(deployment.replicas, 1);
  assert.equal(deployment.strategy.type, 'Recreate');
  assert.equal(pod.securityContext.runAsUser, 65532);
  assert.equal(pod.securityContext.fsGroupChangePolicy, 'OnRootMismatch');
  assert.equal(resource('Service').spec.ports.length, 1);
  assert.equal(resource('Service').spec.ports[0].targetPort, 'https');
  assert.equal(server.ports, undefined);
  assert.equal(prepare.image, named(pod.containers, 'console').image);
  assert.match(server.image, /\/trogon-workflow-server:[0-9a-f]{40}@sha256:[0-9a-f]{64}$/);
  assert.deepEqual(server.command, ['/opt/trogon/bin/trogon-workflow-server']);
  assert.deepEqual(server.args, ['--config', '/var/run/workflows/workflows.json']);
  const endpoint = 'http://127.0.0.1:' + port;
  assert.equal(resource('ConfigMap').data.TROGONAI_WORKFLOWS_UPSTREAM_URL, endpoint);
  assert.equal(server.readinessProbe.exec.command.at(-1), endpoint + '/healthz');
  for (const container of [prepare, server]) {
    assert.equal(container.securityContext.allowPrivilegeEscalation, false);
    assert.equal(container.securityContext.readOnlyRootFilesystem, true);
    assert.deepEqual(container.securityContext.capabilities.drop, ['ALL']);
    assert.equal(container.envFrom, undefined);
    assert.equal(named(container.volumeMounts, 'workflow-state').mountPath, '/var/lib/trogon-workflows');
  }
  for (const container of pod.containers.filter((entry) => entry !== server)) {
    assert(!container.volumeMounts.some(({ name }) => name.startsWith('workflow-')));
  }
  assert.equal(named(pod.volumes, 'workflow-state').persistentVolumeClaim.claimName, 'workflow-state');
  assert.equal(named(pod.volumes, 'workflow-runtime').emptyDir.medium, 'Memory');
  assert.equal(named(pod.volumes, 'workflow-config').secret.secretName, 'workflow-config');
  assert.equal(named(pod.volumes, 'workflow-agent').secret.secretName, 'workflow-agent');
  const settingsMount = server.volumeMounts.find((mount) => mount.subPath === 'settings.json');
  assert.equal(settingsMount.mountPath, '/var/lib/trogon-workflows/' + tenant + '/agent/.trogonai-agent/settings.json');
  assert.equal(settingsMount.readOnly, true);
  assert.equal(settingsMount.name, 'workflow-runtime');
  if (subscribed) {
    assert.equal(named(pod.volumes, 'workflow-nats').secret.secretName, 'workflow-subscription');
    assert.equal(variables(server).NATS_CREDS, '/var/run/workflow-nats/credentials.creds');
  } else {
    assert.equal(named(pod.volumes, 'workflow-nats'), undefined);
    assert.equal(variables(server).NATS_CREDS, undefined);
  }

  // Run the pod's actual init command with disposable volume paths.
  const input = join(root, name + '-input');
  const settings = join(input, 'settings.json');
  const runtime = join(root, name + '-runtime');
  const state = join(root, name + '-state');
  const home = join(state, tenant, 'agent/.trogonai-agent');
  for (const path of [input, runtime, state]) mkdirSync(path);
  writeFileSync(settings, '{}');
  assert.deepEqual(prepare.command, ['node', '--input-type=module', '--eval']);
  assert.deepEqual(prepare.args.slice(1), [
    '/input/config', '/input/agent/settings.json', '/var/run/workflows', '/var/lib/trogon-workflows',
  ]);
  function run(config) {
    writeFileSync(join(input, 'workflows.json'), JSON.stringify(config));
    return spawnSync(process.execPath, [...prepare.command.slice(1), prepare.args[0], input, settings, runtime, state],
      { env: variables(prepare), encoding: 'utf8' });
  }
  const config = { members: { owner: 'admin' }, agents: {} };
  if (subscribed) {
    config.schedule_subscription = { subject: 'events.scheduled' };
    config.github = { repository: 'example/project', repository_id: 1 };
    writeFileSync(join(input, 'github-token'), '');
  }
  const first = run(config);
  assert.equal(first.status, 0, first.stderr);
  const prepared = json(join(runtime, 'workflows.json'));
  assert.equal(prepared.tenant, tenant);
  assert.equal(prepared.audience, audience);
  assert.equal(prepared.issuer, subscribed ? 'https://identity.example.com' : 'https://id.example.invalid');
  assert.equal(prepared.origin, subscribed ? 'https://console.example.com' : 'https://console.example.invalid');
  assert.equal(prepared.agent_binary, '/opt/trogon/bin/trogonai-agent');
  assert.equal(prepared.listen, '127.0.0.1:' + port);
  assert.equal(prepared.state, state);
  assert.deepEqual(prepared.members, config.members);
  if (subscribed) {
    assert.equal(prepared.github.token_file, join(runtime, 'github-token'));
    assert.equal(mode(prepared.github.token_file), 0o600);
  } else {
    assert.notEqual(run({ ...config, schedule_subscription: {} }).status, 0);
    assert.notEqual(run({ ...config, subscription: {} }).status, 0);
  }
  assert.equal(mode(join(runtime, 'workflows.json')), 0o600);
  assert.equal(mode(join(runtime, 'settings.json')), 0o600);
  assert.equal(mode(join(state, tenant)), 0o700);
  assert.equal(mode(home), 0o700);
  assert.deepEqual(readdirSync(home), []);
  writeFileSync(join(home, 'session'), 'saved');
  chmodSync(join(state, tenant), 0o770);
  assert.equal(run(config).status, 0);
  assert.equal(mode(join(state, tenant)), 0o700);
  assert.equal(readFileSync(join(home, 'session'), 'utf8'), 'saved');
  for (const conflict of [{ tenant: 'other' }, { listen: '0.0.0.0:8789' }, { github: { token_file: '/other' } }]) {
    assert.notEqual(run({ ...config, ...conflict }).status, 0);
  }
  symlinkSync(settings, join(home, 'settings.json'));
  assert.notEqual(run(config).status, 0);
}
