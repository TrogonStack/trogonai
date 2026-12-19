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

// The request selector appears in a local shell command. Validate it at both web boundaries.
export const lockedPlanSchema = z.strictObject({
  state: z.literal('locked'),
  requestId: z.string().regex(/^[0-9a-f]{24}$/),
});

export type PlanDeployment = z.infer<typeof deploymentSchema>;

export function deploymentKey({ organization, environment }: PlanDeployment) {
  return organization + '.' + environment;
}
