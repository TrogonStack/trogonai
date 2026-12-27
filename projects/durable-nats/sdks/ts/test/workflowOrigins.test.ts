import { describe, expect, it } from "vitest";
import { Client } from "../src/client.js";
import { defaultCodec } from "../src/codec.js";
import { LocalNetwork, workerSubject } from "../src/network.js";
import { Worker } from "../src/worker.js";

const options = {
  group: "checkout",
  origin: "company",
  natsUrl: "nats://127.0.0.1:1",
  httpUrl: "http://127.0.0.1:1",
};

describe("workflow origin boundaries", () => {
  it("keeps the same physical origin across connections and target groups", async () => {
    const base = await Client.connect(options);
    const other = await Client.connect({ ...options, group: "shipping" });
    const separate = await Client.connect({ ...options, origin: "another-company" });
    try {
      const key = "invoice.東京.0";
      const id = Client.workflowId(key);
      expect(id).toBe("id1-tdLDnNwo3TSGA3nt4GpcCXeOuI1nTDvmEqbQ3wx3VYI");
      expect(Worker.workflowSubject("company", "checkout"))
        .toBe("workers.wg1-__aIuWS4O67ryGiXbNlWx6CkGvmPQeglN8XFiLYs16Y");
      expect(id).not.toBe(Client.workflowId(key + "0"));
      const scoped = base.forWorkflow(id);
      expect(scoped.origin).toBe("wf1-qwfXj4o8sIwqRFjdZfPZ03kl87XcmCHRbHVoAJQ6giM");
      expect(scoped.origin).toBe(other.forWorkflow(Client.workflowId(key)).origin);
      expect(scoped.origin).not.toBe(separate.forWorkflow(id).origin);
      expect(scoped.origin).not.toBe(base.forWorkflow("another").origin);
      expect(scoped.pid).toBe(base.pid);
      expect(scoped.group).toBe(base.group);
      expect(() => scoped.forWorkflow(id)).toThrow(/unscoped/);
      await expect(scoped.workflows.start("another", "process")).rejects.toThrow(/match/);
      await scoped.close();
      expect(base.resourceCountsForTest().network).toMatchObject({ httpRequests: 0, nats: undefined });
    } finally {
      await Promise.all([base.close(), other.close(), separate.close()]);
    }
  });

  it("rejects ambiguous roots and clients without a transport origin", async () => {
    const client = await Client.connect(options);
    try {
      for (const id of ["", "root.0", "bad\0id"]) {
        expect(() => client.forWorkflow(id)).toThrow(/root ID/);
      }
      expect(() => Client.workflowId("")).toThrow(/key/);
      expect(() => Client.local().forWorkflow("root")).toThrow(/connected/);
      await expect(Worker.connect({
        url: options.natsUrl, group: options.group, origin: "", pid: "one", workflowOrigins: true,
      })).rejects.toThrow(/namespace/);
    } finally {
      await client.close();
    }
  });

  it("never reuses a protected codec in a different origin", async () => {
    const codec = {
      protected: true,
      encode: (value: unknown) => defaultCodec.encode(value),
      decode: defaultCodec.decode.bind(defaultCodec),
    };
    const client = await Client.connect({ ...options, codec });
    try {
      expect(() => client.forWorkflow("root")).toThrow(/protected/);
      await expect(Worker.connect({
        url: options.natsUrl, group: options.group, pid: "one", codec, workflowOrigins: true,
      })).rejects.toThrow(/protected/);
    } finally {
      await client.close();
    }
  });

  it("opts unversioned replicas into one queue without changing versioned routing", async () => {
    const group = "worker/group";
    const worker = Worker.createLocal(new LocalNetwork(), group, "one", { unversionedQueue: true });
    worker.register("invoice", () => "ok");
    worker.register("receipt", () => "ok", { version: "v1" });
    try {
      await worker.start();
      const subject = workerSubject(group);
      expect(worker.subscriptionSubjectsForTest()).toEqual([
        { subject, queueGroup: subject },
        { subject: `${subject}.v1`, queueGroup: "receipt.v1" },
      ]);
    } finally {
      await worker.stop();
    }
  });
});
