// The disposable backend can reuse public client metadata from the local
// installation. This pipe never accepts authorization codes or token sets.
import { homedir } from 'node:os';
import { join } from 'node:path';

import { loadPlanDeployment } from './plan-config.ts';
import { openPlanInstallation } from './plan-registrations.ts';

try {
  const slot = process.env.TROGONAI_CHATGPT_SLOT ?? 'personal';
  if (slot !== 'personal' && slot !== 'work') throw new Error();
  const deployment = loadPlanDeployment(process.env.TROGONAI_CONSOLE_CONFIG_FILE);
  const root = join(homedir(), '.local', 'share', 'trogonai', 'console');
  const { hostId, registrations } = openPlanInstallation(root, deployment);
  let input = '';
  for await (const chunk of process.stdin) {
    input += chunk;
    if (input.length > 4096) throw new Error();
  }
  const update = JSON.parse(input);
  if (update !== null) {
    if (!Array.isArray(update) || update.length !== 2 || update[0] !== hostId) throw new Error();
    registrations.save(slot, update[1]);
  }
  const registration = registrations.get(slot);
  process.stdout.write(JSON.stringify({ ...deployment, hostId, slot, registration }));
} catch {
  console.error('Cannot read or pin the selected local registration.');
  process.exitCode = 1;
}
