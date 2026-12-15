import { describe, it, expect } from "vitest";
import { JsonBase64Codec, defaultCodec } from "../src/codec.js";

describe("JsonBase64Codec", () => {
  const codec = new JsonBase64Codec();

  it("encode returns a Value with a data field", () => {
    const v = codec.encode({ hello: "world" });
    expect(v).toHaveProperty("data");
    expect(typeof v.data).toBe("string");
  });

  it("encode -> decode round-trips primitive values", () => {
    const cases = [42, "hello", true, null, [1, 2, 3], { a: 1, b: "two" }];
    for (const c of cases) {
      const encoded = codec.encode(c);
      const decoded = codec.decode(encoded);
      expect(decoded).toEqual(c);
    }
  });

  it("encode produces base64url (no + or / or = chars)", () => {
    for (let i = 0; i < 20; i++) {
      const v = codec.encode({ index: i, payload: "x".repeat(i * 10) });
      expect(v.data).not.toMatch(/[+/=]/);
    }
  });

  it("decode returns undefined for empty value", () => {
    expect(codec.decode({})).toBeUndefined();
    expect(codec.decode({ data: "" })).toBeUndefined();
  });

  it("defaultCodec is an instance of JsonBase64Codec", () => {
    const v = defaultCodec.encode({ test: true });
    const d = defaultCodec.decode(v);
    expect(d).toEqual({ test: true });
  });
});
