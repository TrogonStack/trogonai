import { appendFile } from "node:fs/promises";
import { z } from "zod";

const options = z.object({
  sdk: z.url(),
  url: z.url(),
  group: z.string().min(1),
  pid: z.string().min(1),
  ttl: z.number().int().positive(),
  mode: z.enum(["stale", "replacement", "drop-reply", "unsafe"]),
  receipt: z.string().min(1),
}).parse(JSON.parse(process.argv[2]));

const { NatsNetwork, NetworkError, Worker, workerSubject } = await import(options.sdk);
const network = await NatsNetwork.connect({ url: options.url }, options.group);
const report = (event) => process.send(event);
const taskVersion = z.object({ id: z.string(), version: z.number().int() });
const acquisition = z.object({ task: taskVersion });
const rejection = z.object({ response: z.object({ head: z.object({ status: z.number() }) }) });
const proceed = Promise.withResolvers();
let stopIntake;

const worker = Worker.createLocal({
  async send(request) {
    if (request.kind === "task.heartbeat" && options.mode === "stale") {
      throw new NetworkError("fixture withheld heartbeat");
    }
    if (request.kind !== "task.fulfill") {
      const response = await network.send(request);
      if (request.kind === "task.acquire") {
        const task = acquisition.parse(response.data).task;
        if (options.mode === "stale") stopIntake?.();
        report({ event: "acquired", ...task });
      }
      return response;
    }

    const task = taskVersion.parse(request.data);
    let response;
    try {
      response = await network.send(request);
    } catch (error) {
      const failure = rejection.safeParse(error);
      if (failure.success) report({ event: "fulfill", ...task, status: failure.data.response.head.status, dropped: false });
      throw error;
    }
    const dropped = options.mode === "drop-reply";
    report({ event: "fulfill", ...task, status: response.head.status, dropped });
    if (dropped) throw new NetworkError("fixture discarded the successful fulfillment reply");
    return response;
  },
  async subscribe(subject, receive) {
    const unsubscribe = await network.subscribe(subject, receive);
    stopIntake = () => {
      stopIntake = undefined;
      unsubscribe();
    };
    return () => stopIntake?.();
  },
  publish: (subject, bytes) => network.publish(subject, bytes),
  close: () => network.close(),
}, options.group, options.pid, { ttl: options.ttl });

worker.register("recover", async () => {
  if (options.mode === "unsafe") {
    await appendFile(options.receipt, `${options.pid}\n`, { flush: true });
    report({ event: "effect" });
  }
  report({ event: "handler" });
  await proceed.promise;
  return options.pid;
}, { idempotent: options.mode !== "unsafe" });

const command = z.literal("finish");
process.on("message", (message) => {
  command.parse(message);
  proceed.resolve();
});
process.once("disconnect", () => process.exit(0));
await worker.start();
await network.publish(`${workerSubject(options.group)}.ready`, new Uint8Array());
report({ event: "ready" });
