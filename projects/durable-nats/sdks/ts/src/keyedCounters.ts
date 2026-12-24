import { Client } from "./client.js";
import {
  object, ObjectCommandConflictError, ObjectContentionError, validateIdentifier,
} from "./objects.js";

interface Increment {
  id: string;
  index: number;
  delta: string;
}

interface Receipt extends Increment {
  result: string;
}

interface Counters {
  values: string[];
  last: Receipt | null;
}

class HeadChanged extends Error {}

const receipts = object({
  name: "counter-receipt-v1",
  initialState: null as Receipt | null,
  handlers: {
    save(ctx, receipt: Receipt) {
      if (ctx.state !== null) {
        const same = ctx.state.id === receipt.id
          && ctx.state.index === receipt.index
          && ctx.state.delta === receipt.delta
          && ctx.state.result === receipt.result;
        if (!same) throw new ObjectCommandConflictError();
        return ctx.state;
      }
      ctx.state = receipt;
    },
  },
  views: { read(ctx) { return ctx.state; } },
});

function counters(width: number) {
  return object({
    name: "keyed-counters-v1",
    initialState: { values: Array<string>(width).fill("0"), last: null } as Counters,
    handlers: {
      initialize(ctx) {
        if (ctx.state.values.length !== width) throw new RangeError("Counter width changed");
      },
      increment(ctx, input: { previous: string | null; request: Increment }) {
        const { request, previous } = input;
        if ((ctx.state.last?.id ?? null) !== previous) throw new HeadChanged();
        const result = BigInt(ctx.state.values[request.index]!) + BigInt(request.delta);
        if (BigInt.asIntN(64, result) !== result) throw new RangeError("Counter overflow");
        ctx.state.values[request.index] = result.toString();
        ctx.state.last = { ...request, result: result.toString() };
        return result.toString();
      },
    },
    views: {
      read(ctx) {
        if (ctx.state.values.length !== width) throw new RangeError("Counter width changed");
        return ctx.state;
      },
    },
  });
}

/** Signed 64-bit counters sharing a serialized update order for each key. */
export class KeyedCounters {
  private readonly definition: ReturnType<typeof counters>;

  constructor(
    private readonly client: Client,
    private readonly name: string,
    private readonly width: number,
  ) {
    validateIdentifier(name, "name");
    if (!client.origin || client.origin.includes("\0") || Buffer.byteLength(client.origin) > 4096) {
      throw new TypeError("Invalid workflow origin namespace");
    }
    if (!Number.isInteger(width) || width < 1 || width > 1024) {
      throw new RangeError("Expected 1 to 1024 counters");
    }
    this.definition = counters(width);
  }

  private scope(key: string, requestId?: string) {
    validateIdentifier(key, "key");
    const id = Client.workflowId(JSON.stringify(["counters-v1", this.name, key, requestId ?? null]));
    return this.client.forWorkflow(id);
  }

  private head(key: string) {
    return this.scope(key).object(this.definition, "head");
  }

  async initialize(key: string): Promise<void> {
    await this.head(key).call("initialize");
  }

  async read(key: string): Promise<bigint[]> {
    return (await this.head(key).view("read")).values.map(value => BigInt(value));
  }

  async increment(key: string, index: number, delta: bigint, requestId: string): Promise<bigint> {
    validateIdentifier(requestId, "requestId");
    if (!Number.isInteger(index) || index < 0 || index >= this.width) {
      throw new RangeError("Invalid counter index");
    }
    if (typeof delta !== "bigint" || BigInt.asIntN(64, delta) !== delta) {
      throw new RangeError("Expected a signed 64-bit delta");
    }
    const request = { id: requestId, index, delta: delta.toString() };
    const head = this.head(key);
    const archive = (id: string) => this.scope(key, id).object(receipts, "receipt");
    for (let attempt = 0; attempt < 32; attempt++) {
      const { last } = await head.view("read");
      const known = last?.id === requestId ? last : await archive(requestId).view("read");
      if (known) {
        if (known.id !== requestId || known.index !== index || known.delta !== request.delta) {
          throw new ObjectCommandConflictError();
        }
        return BigInt(known.result);
      }
      // A successor may replace the head only after its predecessor is durable
      // elsewhere. Every contender can finish this copy after a lost reply.
      if (last) await archive(last.id).call("save", last, { commandId: "save" });
      try {
        return BigInt(await head.call("increment", { previous: last?.id ?? null, request }));
      } catch (error) {
        if (!(error instanceof HeadChanged || error instanceof ObjectContentionError)) throw error;
      }
    }
    throw new ObjectContentionError();
  }
}
