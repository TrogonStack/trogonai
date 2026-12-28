import { z } from "zod";
import { connection } from "../actor-demo.ts";

export const protectedAttempt = 3;
export const runLimitMs = 10 * 60_000;
export const jobs = ["build", "spec", "review", "test"] as const;
export const tasks = ["coordinator", ...jobs] as const;
export const job = z.enum(jobs);
export const task = z.enum(tasks);
export type Job = z.infer<typeof job>;
export type Task = z.infer<typeof task>;
export const kind = z.enum([
  "ready", "claimed", "planned", "dispatched", "sandbox", "generated", "published",
  "executing", "restored", "interrupted", "reported", "completed", "verified", "failed",
]);
export type Kind = z.infer<typeof kind>;
export const digest = z.string().regex(/^[a-f0-9]{64}$/);
export const checkpoint = z.strictObject({
  task, attempt: z.int().nonnegative(), kind, detail: z.string().min(1).max(512),
  invocationId: z.string().min(1).max(128).optional(),
  host: z.string().max(64).optional(), digest: digest.optional(),
});
export const event = checkpoint.extend({ seq: z.int().positive(), at: z.int().nonnegative() });
export type FactoryEvent = z.infer<typeof event>;
export type Notice = z.infer<typeof checkpoint>;

export const mode = z.enum(["offline", "model"]);
export const storage = z.enum(["tmpfs", "volume"]);
export const context = z.string().regex(/^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}$/);
const resource = z.string().startsWith("factory-").refine(s => z.uuid().safeParse(s.slice(8)).success);
export const placement = z.strictObject({
  context: context.optional(), storage, volume: resource, name: resource,
});
export const settings = z.strictObject({
  connection, task, mode, placement, host: z.string(),
});
export type Settings = z.infer<typeof settings>;

export const role = (name: Task) => "factory-" + name;
export const assignment = (run: string, name: Job) => run + "-assign-" + name;
export const report = (run: string, name: Job) => run + "-report-" + name;
export const receipt = z.strictObject({ job, digest });
export type Receipt = z.infer<typeof receipt>;
