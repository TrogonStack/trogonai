import { describe, expect, it } from 'vitest';

import { populateNatsAdministrationInventory } from '../fake/seed';
import { natsServerAddressSummary, parseNatsAdministrationInventory, redactedNatsServerAddress } from './inventory';

const now = new Date('2026-12-24T12:00:00.000Z');
const fixture = populateNatsAdministrationInventory(now);
const wire = JSON.parse(JSON.stringify(fixture)) as unknown;

describe('NATS Administration inventory contract', () => {
  it('round-trips the fixture through the strict public schema', () => {
    expect(parseNatsAdministrationInventory(wire)).toEqual(fixture);
  });

  it('accepts the RPC identifier limits, composite ids, unlimited limits and unknown ownership', () => {
    const accepted = structuredClone(wire) as typeof fixture & {
      resources: { kind: string; id: string; operatorId?: string; maxBytes?: number }[];
    };
    accepted.health.environmentId = 'e'.repeat(256);
    for (const resource of accepted.resources) {
      if ('environmentId' in resource) resource.environmentId = 'e'.repeat(256);
    }
    const account = accepted.resources.find((resource) => resource.kind === 'account')!;
    account.id = 'a'.repeat(256);
    delete account.operatorId;
    for (const resource of accepted.resources) {
      if (resource.kind === 'user' || resource.kind === 'leaf_node') resource.accountId = 'a'.repeat(256);
    }
    const consumer = accepted.resources.find((resource) => resource.kind === 'consumer')!;
    consumer.id = `stream:${'s'.repeat(256)}:${'c'.repeat(256)}`;
    const bucket = accepted.resources.find((resource) => resource.kind === 'key_value_bucket')!;
    bucket.maxBytes = -1;

    expect(() => parseNatsAdministrationInventory(accepted)).not.toThrow();
  });

  it('accepts a valid stream with more than ten thousand subjects', () => {
    const accepted = structuredClone(wire) as typeof fixture;
    const stream = accepted.resources.find((resource) => resource.kind === 'stream');
    if (!stream || stream.kind !== 'stream') throw new Error('fixture stream missing');
    stream.subjects = Array.from({ length: 10_001 }, (_, index) => `events.${index}`);
    expect(() => parseNatsAdministrationInventory(accepted)).not.toThrow();
  });

  it('requires one complete section record for every inventory section', () => {
    const sections = structuredClone(wire) as typeof fixture & {
      sections: { kind: string; state: string; reason?: string }[];
    };
    sections.sections[2] = { kind: 'streams', state: 'unavailable' };
    expect(() => parseNatsAdministrationInventory(sections)).toThrow(/unavailable inventory sections require a reason/);

    sections.sections[2] = { kind: 'streams', state: 'unavailable', reason: 'connection' };
    expect(() => parseNatsAdministrationInventory(sections)).not.toThrow();
  });

  it('represents every public state without inventing a success state', () => {
    const states = fixture.resources.map((resource) => resource.state.kind).sort();
    expect(new Set(states)).toEqual(
      new Set(['configured', 'observed', 'redacted', 'stale', 'unavailable', 'validated']),
    );
  });

  it('covers every inventory resource kind with parent relationships', () => {
    const kinds = fixture.resources.map((resource) => resource.kind).sort();
    expect(kinds).toEqual([
      'account',
      'consumer',
      'credential',
      'key_value_bucket',
      'leaf_node',
      'object_store',
      'operator',
      'server',
      'server',
      'stream',
      'user',
    ]);
    const byId = new Map(fixture.resources.map((resource) => [resource.id, resource]));
    expect(byId.get('nats-consumer-archiver')?.kind).toBe('consumer');
    expect(byId.get('nats-stream-events')?.kind).toBe('stream');
    expect(byId.get('nats-leaf-edge')?.kind).toBe('leaf_node');
  });

  it('rejects unknown fields, duplicate resource ids and broken parents', () => {
    const unknown = { ...(wire as object), seed: 'not-a-real-seed' };
    expect(() => parseNatsAdministrationInventory(unknown)).toThrow();

    const duplicate = structuredClone(wire) as typeof fixture & { resources: { id: string }[] };
    duplicate.resources[1]!.id = duplicate.resources[0]!.id;
    expect(() => parseNatsAdministrationInventory(duplicate)).toThrow(/resource ids must be unique/);

    const orphan = structuredClone(wire) as typeof fixture & { resources: { accountId?: string }[] };
    orphan.resources[4]!.accountId = 'missing-account';
    expect(() => parseNatsAdministrationInventory(orphan)).toThrow(/user parent account is missing/);
  });

  it('rejects credential material in every resource shape', () => {
    const credential = structuredClone(wire) as typeof fixture & {
      resources: { kind: string; seed?: string; password?: string }[];
    };
    credential.resources[5]!.seed = 'not-a-real-seed';
    expect(() => parseNatsAdministrationInventory(credential)).toThrow();

    const emptyRedaction = structuredClone(wire) as typeof fixture & {
      resources: { state: { fields?: string[] } }[];
    };
    emptyRedaction.resources[5]!.state.fields = [];
    expect(() => parseNatsAdministrationInventory(emptyRedaction)).toThrow();
  });

  it('redacts server user information without retaining the credential', () => {
    const address = redactedNatsServerAddress('nats://operator:not-a-real-password@nats.internal:4222');
    const serialized = JSON.stringify(address);
    expect(address.userInfo).toBe('redacted');
    expect(natsServerAddressSummary(address)).toBe('nats://<redacted>@nats.internal:4222');
    expect(serialized).not.toContain('not-a-real-password');
  });

  it('preserves IPv6 host brackets in server summaries', () => {
    expect(natsServerAddressSummary(redactedNatsServerAddress('nats://[::1]:4222'))).toBe('nats://[::1]:4222');
  });
});
