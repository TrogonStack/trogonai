import { AuthorizationScheme, ProviderProtocol } from '@trogonai/proto';
import { describe, expect, it } from 'vitest';

import { presets } from './presets';

// Google Cloud reads Authorization: Bearer as an OAuth access token; API keys
// belong in the x-goog-api-key header.
describe('Google provider presets', () => {
  it('sends the public Gemini key in x-goog-api-key', () => {
    const binding = presets.find((preset) => preset.key === 'gemini')?.values.binding;

    expect(binding?.authenticationKind).toBe('stored-api-key');
    expect(binding?.authorization).toBe(AuthorizationScheme.X_GOOG_API_KEY);
  });

  it('uses the reviewed Vertex bearer route for Gemini Enterprise', () => {
    const preset = presets.find((candidate) => candidate.key === 'gemini-enterprise');
    const binding = preset?.values.binding;

    expect(preset?.values.providerId).toBe('google-vertex');
    expect(preset?.values.protocols).toEqual([ProviderProtocol.GOOGLE_GENERATE_CONTENT]);
    expect(preset?.setupHint).toBe(
      'This managed route is fixed to Google Cloud project straw-hat-platform-staging in us-central1',
    );
    expect(binding?.authenticationKind).toBe('stored-api-key');
    expect(binding?.authorization).toBe(AuthorizationScheme.BEARER_TOKEN);
  });
});

// Custody inventory and the managed route match the reviewed base URL exactly.
it('points Google AI Studio at the reviewed v1beta endpoint', () => {
  const preset = presets.find((candidate) => candidate.key === 'gemini');

  expect(preset?.values.baseUrl).toBe('https://generativelanguage.googleapis.com/v1beta');
});

it('uses the managed Bedrock provider id accepted by the gateway', () => {
  const preset = presets.find((candidate) => candidate.key === 'bedrock');

  expect(preset?.values.providerId).toBe('bedrock');
});
