import { z } from 'zod';

const identifier = z.string().regex(/^[a-z][a-z0-9_-]{0,47}$/);

export const deploymentSchema = z.strictObject({
  organization: identifier,
  environment: identifier,
  displayName: z
    .string()
    .min(1)
    .max(80)
    .refine((name) => name === name.trim() && !/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/u.test(name)),
});

export type PlanDeployment = z.infer<typeof deploymentSchema>;

export function deploymentKey({ organization, environment }: PlanDeployment) {
  return organization + '.' + environment;
}
