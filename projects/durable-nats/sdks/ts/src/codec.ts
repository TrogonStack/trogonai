/**
 * Codec: encode/decode arbitrary values into the wire Value shape.
 *
 * Default implementation: JSON.stringify -> base64url-nopad -> value.data
 * (mirrors the Go SDK's default encoder).
 *
 * Optional Encryptor plugin: called after encoding (encrypt) and before
 * decoding (decrypt). Key management is out of scope for this layer.
 */

import type { Value } from "./wire.js";

export interface Codec {
  encode(value: unknown): Value;
  decode(v: Value): unknown;
}

/**
 * Encryption plugin for JsonBase64Codec.
 * Both methods operate on the base64url-encoded string in value.data.
 */
export interface Encryptor {
  encrypt(data: string): Promise<string>;
  decrypt(data: string): Promise<string>;
}

function toBase64UrlNopad(input: string): string {
  const bytes = new TextEncoder().encode(input);
  let binary = "";
  for (const byte of bytes) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=/g, "");
}

function fromBase64UrlNopad(input: string): string {
  const padded = input.replace(/-/g, "+").replace(/_/g, "/");
  const remainder = padded.length % 4;
  const withPad = remainder === 0 ? padded : padded + "=".repeat(4 - remainder);
  const binary = atob(withPad);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return new TextDecoder().decode(bytes);
}

/**
 * Default codec: JSON -> base64url-nopad stored in value.data.
 * This matches the durable-nats SDK's default encoding.
 *
 * Accepts an optional Encryptor. When provided, encode() returns an
 * AsyncCodec wrapper; prefer `AsyncCodec` when using encryption.
 */
export class JsonBase64Codec implements Codec {
  /** @internal */ readonly encryptor: Encryptor | undefined;

  constructor(opts: { encryptor?: Encryptor } = {}) {
    this.encryptor = opts.encryptor;
  }

  /** Synchronous encode (no encryptor). Throws if an encryptor is configured; use encodeAsync. */
  encode(value: unknown): Value {
    if (this.encryptor) {
      throw new Error("JsonBase64Codec: encryptor is configured; use encodeAsync() for encryption");
    }
    const json = JSON.stringify(value);
    return { data: toBase64UrlNopad(json) };
  }

  /** Asynchronous encode with optional encryption. */
  async encodeAsync(value: unknown): Promise<Value> {
    const json = JSON.stringify(value);
    const encoded = toBase64UrlNopad(json);
    if (this.encryptor) {
      const encrypted = await this.encryptor.encrypt(encoded);
      return { data: encrypted };
    }
    return { data: encoded };
  }

  decode(v: Value): unknown {
    if (this.encryptor) {
      throw new Error("JsonBase64Codec: encryptor is configured; use decodeAsync() for decryption");
    }
    if (v.data === undefined || v.data === "") {
      return undefined;
    }
    const json = fromBase64UrlNopad(v.data);
    return JSON.parse(json) as unknown;
  }

  /** Asynchronous decode with optional decryption. */
  async decodeAsync(v: Value): Promise<unknown> {
    if (v.data === undefined || v.data === "") {
      return undefined;
    }
    let data = v.data;
    if (this.encryptor) {
      data = await this.encryptor.decrypt(data);
    }
    const json = fromBase64UrlNopad(data);
    return JSON.parse(json) as unknown;
  }
}

export const defaultCodec: Codec = new JsonBase64Codec();
