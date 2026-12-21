import { describe, expect, it } from 'vitest';

import { isAgentVaultFault } from '../domain/faults';
import type { AgentVaultFaultReason } from '../domain/faults';
import { emptyAddress } from '../domain/profile';
import { createFakeAgentVaultClient } from './index';
import { seedPlaintext } from './seed';

function fresh() {
  return createFakeAgentVaultClient({ seeded: false, latencyMs: 0, clock: () => new Date('2026-06-01T00:00:00Z') });
}

async function opened() {
  const client = fresh();
  await client.openVault();
  return client;
}

async function reason(promise: Promise<unknown>): Promise<AgentVaultFaultReason | undefined> {
  try {
    await promise;
    return undefined;
  } catch (error) {
    return isAgentVaultFault(error) ? error.reason : undefined;
  }
}

const loginInput = {
  websites: ['github.com'],
  username: 'maria@example.com',
  password: 'hunter2-plaintext',
  usageHint: '',
};

async function addCard(client: Awaited<ReturnType<typeof opened>>, number = '4242424242424242') {
  const capture = await client.captureCard({ number, expiryMonth: 4, expiryYear: 2031, securityCode: '737' });
  return client.addPaymentCard({
    capture,
    cardholderName: 'Maria Santos',
    nickname: 'Travel',
    billingAddress: '',
    usageHint: '',
  });
}

describe('vault lifecycle', () => {
  it('opens one vault per owner and project', async () => {
    const client = await opened();
    expect(await reason(client.openVault())).toBe('VAULT_ALREADY_OPEN');
  });

  it('rejects admission on a closed vault and reopens', async () => {
    const client = await opened();
    await client.closeVault();
    expect(await reason(client.addLogin(loginInput))).toBe('VAULT_NOT_OPEN');
    await client.openVault();
    await client.addLogin(loginInput);
    expect((await client.listItems()).length).toBe(1);
  });

  it('rejects close while items remain, then closes once destroyed', async () => {
    const client = await opened();
    const { itemId } = await client.addLogin(loginInput);
    expect(await reason(client.closeVault())).toBe('VAULT_HAS_LIVE_ITEMS');
    await client.disableItem(itemId);
    await client.destroyItem(itemId);
    await client.closeVault();
    expect((await client.getVault())?.open).toBe(false);
  });
});

describe('adding items', () => {
  it('adds an active login, env secret, contact and card, with counts', async () => {
    const client = await opened();
    await client.addLogin(loginInput);
    await client.addEnvironmentSecret({
      variableName: 'OPENAI_API_KEY',
      label: '',
      secretValue: 'sk-plain',
      usageHint: '',
    });
    await client.addContact({ name: 'Maria', email: 'm@example.com', phone: '', address: emptyAddress, usageHint: '' });
    await addCard(client);
    const items = await client.listItems();
    expect(items.map((item) => item.lifecycle)).toEqual(['active', 'active', 'active', 'active']);
    expect((await client.getVault())?.counts).toMatchObject({
      all: 4,
      login: 1,
      environment_secret: 1,
      contact: 1,
      payment_card: 1,
    });
  });

  it('rejects a login with no website and leaves no trace', async () => {
    const client = await opened();
    expect(await reason(client.addLogin({ ...loginInput, websites: [' '] }))).toBe('LOGIN_NEEDS_WEBSITE');
    expect(await client.listItems()).toEqual([]);
    expect((await client.history()).some((stored) => stored.stream === 'item')).toBe(false);
  });

  it('rejects a duplicate live variable name', async () => {
    const client = await opened();
    const input = { variableName: 'OPENAI_API_KEY', label: '', secretValue: 'one', usageHint: '' };
    await client.addEnvironmentSecret(input);
    expect(await reason(client.addEnvironmentSecret({ ...input, secretValue: 'two' }))).toBe('VARIABLE_NAME_TAKEN');
  });

  it('aborts and cleans up when the secret store is down, then allows a retry', async () => {
    const client = await opened();
    client.secretStore.available = false;
    expect(await reason(client.addLogin(loginInput))).toBe('SECRET_STORE_UNAVAILABLE');
    expect(await client.listItems()).toEqual([]);
    const types = (await client.history()).map((stored) => stored.event.type);
    expect(types).toContain('VaultItemWriteAborted');
    expect(types).toContain('VaultItemDestroyed');
    client.secretStore.available = true;
    await client.addLogin(loginInput);
    expect((await client.listItems()).length).toBe(1);
  });

  it('rejects a card the processor declines and keeps nothing', async () => {
    const client = await opened();
    expect(await reason(addCard(client, '4000000000000000'))).toBe('CARD_REJECTED');
    expect(await client.listItems()).toEqual([]);
    expect(client.custodyHolds('4000000000000000')).toBe(false);
  });

  it('exposes only the last four and the expiry of a card', async () => {
    const client = await opened();
    const { itemId } = await addCard(client);
    const entry = (await client.getItem(itemId))!;
    expect(entry).toMatchObject({ lastFour: '4242', expiryMonth: 4, expiryYear: 2031 });
  });
});

describe('item management', () => {
  it('replaces a secret as a new version without revealing it', async () => {
    const client = await opened();
    const { itemId } = await client.addLogin(loginInput);
    expect((await client.getItem(itemId))?.secretVersion).toBe(1);
    await client.replaceSecret({ itemId, kind: 'secret', secret: 'second-plaintext' });
    expect((await client.getItem(itemId))?.secretVersion).toBe(2);
  });

  it('keeps a card unchanged when a recapture is rejected', async () => {
    const client = await opened();
    const { itemId } = await addCard(client);
    const capture = await client.captureCard({
      number: '4000000000000000',
      expiryMonth: 1,
      expiryYear: 2032,
      securityCode: '111',
    });
    expect(await reason(client.replaceSecret({ itemId, kind: 'capture', capture }))).toBe('CARD_REJECTED');
    expect((await client.getItem(itemId))?.lastFour).toBe('4242');
  });

  it('allows destroy only after disable and removes the item', async () => {
    const client = await opened();
    const { itemId } = await client.addLogin(loginInput);
    expect(await reason(client.destroyItem(itemId))).toBe('ITEM_NOT_DISABLED');
    await client.disableItem(itemId);
    await client.destroyItem(itemId);
    expect(await client.getItem(itemId)).toBeUndefined();
    expect(client.custodyHolds(loginInput.password)).toBe(false);
  });

  it('revises the hint', async () => {
    const client = await opened();
    const { itemId } = await client.addLogin(loginInput);
    await client.reviseHint(itemId, 'Only for repos');
    expect((await client.getItem(itemId))?.usageHint).toBe('Only for repos');
  });
});

describe('grants and use', () => {
  async function granted() {
    const client = await opened();
    const { itemId } = await client.addLogin(loginInput);
    const grant = await client.grantUse({ itemId, agentId: 'agent_research', useKind: 'login_sign_in' });
    return { client, itemId, grant };
  }

  it('rejects a use kind that does not match the item', async () => {
    const client = await opened();
    const { itemId } = await client.addLogin(loginInput);
    expect(await reason(client.grantUse({ itemId, agentId: 'agent_research', useKind: 'card_charge' }))).toBe(
      'USE_KIND_MISMATCH',
    );
  });

  it('rejects a duplicate live grant', async () => {
    const { client, itemId } = await granted();
    expect(await reason(client.grantUse({ itemId, agentId: 'agent_research', useKind: 'login_sign_in' }))).toBe(
      'GRANT_ALREADY_LIVE',
    );
  });

  it('signs in for a granted agent and records the outcome without a value', async () => {
    const { client, itemId } = await granted();
    const attempt = await client.requestUse({
      agentId: 'agent_research',
      sessionId: 's1',
      itemId,
      useKind: 'login_sign_in',
    });
    expect(attempt).toMatchObject({ status: 'succeeded', detail: expect.stringContaining('github.com') });
    expect((await client.listAttempts(itemId)).length).toBe(1);
  });

  it('refuses use without a grant', async () => {
    const client = await opened();
    const { itemId } = await client.addLogin(loginInput);
    expect(
      await reason(client.requestUse({ agentId: 'agent_ops', sessionId: 's1', itemId, useKind: 'login_sign_in' })),
    ).toBe('GRANT_NOT_ACTIVE');
  });

  it('refuses use of a disabled item', async () => {
    const { client, itemId } = await granted();
    await client.disableItem(itemId);
    expect(
      await reason(client.requestUse({ agentId: 'agent_research', sessionId: 's1', itemId, useKind: 'login_sign_in' })),
    ).toBe('ITEM_NOT_ACTIVE');
  });

  it('ends a started use as failed when the grant is revoked before the processor runs', async () => {
    let raceRevoke: () => Promise<void> = async () => {};
    const raced = createFakeAgentVaultClient({
      seeded: false,
      latencyMs: 0,
      afterUseStarted: () => raceRevoke(),
    });
    await raced.openVault();
    const item = await raced.addLogin(loginInput);
    const racedGrant = await raced.grantUse({
      itemId: item.itemId,
      agentId: 'agent_research',
      useKind: 'login_sign_in',
    });
    raceRevoke = () => raced.revokeGrant(racedGrant.grantId);
    const attempt = await raced.requestUse({
      agentId: 'agent_research',
      sessionId: 's1',
      itemId: item.itemId,
      useKind: 'login_sign_in',
    });
    expect(attempt).toMatchObject({ status: 'failed', reason: 'grant_revoked' });
  });

  it('records a site rejection', async () => {
    const { client, itemId } = await granted();
    client.useProcessors.failNext('credentials_rejected');
    const attempt = await client.requestUse({
      agentId: 'agent_research',
      sessionId: 's1',
      itemId,
      useKind: 'login_sign_in',
    });
    expect(attempt).toMatchObject({ status: 'failed', reason: 'credentials_rejected' });
  });

  it('binds an env secret, fills a contact and charges a card', async () => {
    const client = await opened();
    const env = await client.addEnvironmentSecret({ variableName: 'KEY', label: '', secretValue: 'v', usageHint: '' });
    const contact = await client.addContact({ name: 'M', email: '', phone: '', address: emptyAddress, usageHint: '' });
    const card = await addCard(client);
    const cases = [
      { itemId: env.itemId, useKind: 'environment_bind' as const },
      { itemId: contact.itemId, useKind: 'contact_fill' as const },
      { itemId: card.itemId, useKind: 'card_charge' as const },
    ];
    for (const { itemId, useKind } of cases) {
      await client.grantUse({ itemId, agentId: 'agent_ops', useKind });
      const attempt = await client.requestUse({ agentId: 'agent_ops', sessionId: 's1', itemId, useKind });
      expect(attempt.status).toBe('succeeded');
    }
  });

  it('records the submit flag on a contact fill and refuses it elsewhere', async () => {
    const client = await opened();
    const contact = await client.addContact({
      name: 'M',
      email: '',
      phone: '',
      address: { lines: [' 1 Main St ', ''], locality: 'Lisbon', region: '', postalCode: '1100', countryCode: 'pt' },
      usageHint: '',
    });
    const env = await client.addEnvironmentSecret({ variableName: 'KEY', label: '', secretValue: 'v', usageHint: '' });
    await client.grantUse({ itemId: contact.itemId, agentId: 'agent_ops', useKind: 'contact_fill' });
    await client.grantUse({ itemId: env.itemId, agentId: 'agent_ops', useKind: 'environment_bind' });
    const filled = await client.requestUse({
      agentId: 'agent_ops',
      sessionId: 's1',
      itemId: contact.itemId,
      useKind: 'contact_fill',
      submit: true,
    });
    expect(filled).toMatchObject({ status: 'succeeded', submit: true });
    const plain = await client.requestUse({
      agentId: 'agent_ops',
      sessionId: 's2',
      itemId: contact.itemId,
      useKind: 'contact_fill',
    });
    expect(plain.submit).toBeUndefined();
    await expect(
      client.requestUse({
        agentId: 'agent_ops',
        sessionId: 's3',
        itemId: env.itemId,
        useKind: 'environment_bind',
        submit: true,
      }),
    ).rejects.toMatchObject({ reason: 'COMMAND_INVALID' });
  });

  it('revokes a live grant and revokes remaining grants on destroy', async () => {
    const { client, itemId, grant } = await granted();
    await client.revokeGrant(grant.grantId);
    expect((await client.listGrants())[0]?.live).toBe(false);
    await client.grantUse({ itemId, agentId: 'agent_research', useKind: 'login_sign_in' });
    await client.disableItem(itemId);
    await client.destroyItem(itemId);
    expect((await client.listGrants()).every((entry) => !entry.live)).toBe(true);
  });
});

describe('secret handling', () => {
  it('never puts a submitted secret in an event or a view', async () => {
    const client = await opened();
    const secrets = ['login-pass-AAA111', 'env-secret-BBB222', '5555555555554444', '9876'];
    const login = await client.addLogin({ ...loginInput, password: secrets[0]! });
    const env = await client.addEnvironmentSecret({
      variableName: 'K',
      label: '',
      secretValue: secrets[1]!,
      usageHint: '',
    });
    const capture = await client.captureCard({
      number: secrets[2]!,
      expiryMonth: 4,
      expiryYear: 2031,
      securityCode: secrets[3]!,
    });
    const card = await client.addPaymentCard({
      capture,
      cardholderName: 'M',
      nickname: '',
      billingAddress: '',
      usageHint: '',
    });
    await client.replaceSecret({ itemId: login.itemId, kind: 'secret', secret: 'replacement-CCC333' });
    await client.grantUse({ itemId: env.itemId, agentId: 'agent_ops', useKind: 'environment_bind' });
    await client.requestUse({ agentId: 'agent_ops', sessionId: 's', itemId: env.itemId, useKind: 'environment_bind' });
    const everything = JSON.stringify([
      await client.history(),
      await client.listItems(),
      await client.getItem(login.itemId),
      await client.getItem(card.itemId),
      await client.listGrants(),
      await client.listAttempts(),
      await client.getVault(),
    ]);
    for (const secret of [...secrets, 'replacement-CCC333']) expect(everything).not.toContain(secret);
    // The card number is held by the processor only, and the PAN never reaches the secret store.
    expect(client.secretStore.holds(secrets[2]!)).toBe(false);
  });

  it('keeps the seed plaintext out of every event and view', async () => {
    const client = createFakeAgentVaultClient({ latencyMs: 0 });
    const everything = JSON.stringify([
      await client.history(),
      await client.listItems(),
      await client.listGrants(),
      await client.listAttempts(),
      await client.getVault(),
    ]);
    for (const secret of Object.values(seedPlaintext)) expect(everything).not.toContain(secret);
    expect((await client.listItems()).length).toBeGreaterThan(0);
    expect(client.secretStore.holds(seedPlaintext.githubPassword)).toBe(true);
  });
});
