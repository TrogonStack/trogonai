import { readFileSync } from 'node:fs';
import { isAbsolute } from 'node:path';

import { parse } from 'smol-toml';
import { z } from 'zod';

import { deploymentSchema, type PlanDeployment } from '../plan-deployment.ts';

export const localDeployment: PlanDeployment = {
  organization: 'trogonai',
  environment: 'local',
  displayName: 'TrogonAI Local',
};

const settings = z.strictObject({
  deployment: deploymentSchema.pick({ organization: true, environment: true }),
  oauth: z.strictObject({
    application: z.strictObject({ display_name: deploymentSchema.shape.displayName }),
  }),
});

export function loadPlanDeployment(path: string | undefined): PlanDeployment {
  if (path === undefined) return localDeployment;
  if (!isAbsolute(path)) throw new Error('Expected an absolute Console settings path');
  const { deployment, oauth } = settings.parse(parse(readFileSync(path, 'utf8')));
  return { ...deployment, displayName: oauth.application.display_name };
}
