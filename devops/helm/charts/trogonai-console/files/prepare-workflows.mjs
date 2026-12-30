import { chmodSync, lstatSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const [input, settings, runtime, state] = process.argv.slice(1);
const identity = JSON.parse(process.env.WORKFLOW_IDENTITY);
const config = readObject(join(input, 'workflows.json'));

function readObject(path, bytes = readFileSync(path, 'utf8')) {
  try {
    const value = JSON.parse(bytes);
    if (value && typeof value === 'object' && !Array.isArray(value)) return value;
  } catch {
    // A parser error may include Secret data.
  }
  throw new Error('Expected a JSON object in ' + path);
}

function privateDirectory(path) {
  if (!lstatSync(path, { throwIfNoEntry: false })) mkdirSync(path, { mode: 0o700 });
  if (!lstatSync(path).isDirectory()) throw new Error('Expected a directory at ' + path);
  chmodSync(path, 0o700);
  return path;
}

for (const [key, value] of Object.entries({ ...identity, state })) {
  if (Object.hasOwn(config, key) && config[key] !== value) {
    throw new Error('Workflow setting conflicts with the Console deployment: ' + key);
  }
  config[key] = value;
}
if ((config.subscription || config.schedule_subscription) && process.env.WORKFLOW_NATS !== 'true') {
  throw new Error('Workflow subscriptions require dedicated NATS credentials');
}
if (config.github) {
  const token = join(runtime, 'github-token');
  if (typeof config.github !== 'object' || Array.isArray(config.github)) {
    throw new Error('Expected a GitHub configuration object');
  }
  if (Object.hasOwn(config.github, 'token_file') && config.github.token_file !== token) {
    throw new Error('Use the mounted github-token for the workflow connector');
  }
  config.github.token_file = token;
  writeFileSync(token, readFileSync(join(input, 'github-token')), { mode: 0o600 });
}

// Preserve the private Session directory on the PVC. Only the settings file is mounted from memory.
const tenant = privateDirectory(join(state, identity.tenant));
const agent = privateDirectory(join(tenant, 'agent'));
const home = privateDirectory(join(agent, '.trogonai-agent'));
const destination = lstatSync(join(home, 'settings.json'), { throwIfNoEntry: false });
if (destination && !destination.isFile()) throw new Error('Unsafe agent settings mount point');
const agentSettings = readFileSync(settings, 'utf8');
readObject(settings, agentSettings);
writeFileSync(join(runtime, 'settings.json'), agentSettings, { mode: 0o600 });
writeFileSync(join(runtime, 'workflows.json'), JSON.stringify(config), { mode: 0o600 });
