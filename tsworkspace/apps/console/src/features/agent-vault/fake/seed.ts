import type { AgentVaultClient } from '../client';

export const seedPlaintext = {
  githubPassword: 'seed-github-password-9f3a',
  bankPassword: 'seed-bank-password-71bc',
  openAiKey: 'sk-seed-openai-secret-0042',
  cardNumber: '4242424242424242',
  cardSecurityCode: '737',
} as const;

const nextYear = () => new Date().getUTCFullYear() + 3;

export async function populateSeed(client: AgentVaultClient): Promise<void> {
  await client.openVault();

  const github = await client.addLogin({
    websites: ['github.com', 'gist.github.com'],
    username: 'maria@example.com',
    password: seedPlaintext.githubPassword,
    usageHint: 'Use for repository and gist work.',
  });
  await client.addLogin({
    websites: ['bank.example.com'],
    username: 'maria.santos',
    password: seedPlaintext.bankPassword,
    usageHint: '',
  });
  const openai = await client.addEnvironmentSecret({
    variableName: 'OPENAI_API_KEY',
    label: 'OpenAI key',
    secretValue: seedPlaintext.openAiKey,
    usageHint: 'Bind when a tool needs the OpenAI API.',
  });
  const contact = await client.addContact({
    name: 'Maria Santos',
    email: 'maria@example.com',
    phone: '+1 555 0100',
    address: {
      lines: ['12 Harbour Road'],
      locality: 'Lisbon',
      region: '',
      postalCode: '1100-148',
      countryCode: 'PT',
    },
    usageHint: 'Use for shipping and signup forms.',
  });
  const capture = await client.captureCard({
    number: seedPlaintext.cardNumber,
    expiryMonth: 4,
    expiryYear: nextYear(),
    securityCode: seedPlaintext.cardSecurityCode,
  });
  const card = await client.addPaymentCard({
    capture,
    cardholderName: 'Maria Santos',
    nickname: 'Travel card',
    billingAddress: '12 Harbour Road, Lisbon',
    usageHint: 'Only for travel bookings.',
  });

  await client.grantUse({ itemId: github.itemId, agentId: 'agent_research', useKind: 'login_sign_in' });
  await client.grantUse({ itemId: openai.itemId, agentId: 'agent_ops', useKind: 'environment_bind' });
  await client.grantUse({ itemId: contact.itemId, agentId: 'agent_support', useKind: 'contact_fill' });
  await client.grantUse({ itemId: card.itemId, agentId: 'agent_support', useKind: 'card_charge' });

  await client.requestUse({
    agentId: 'agent_research',
    sessionId: 'session_a1',
    itemId: github.itemId,
    useKind: 'login_sign_in',
  });
  await client.requestUse({
    agentId: 'agent_ops',
    sessionId: 'session_b7',
    itemId: openai.itemId,
    useKind: 'environment_bind',
  });
}
